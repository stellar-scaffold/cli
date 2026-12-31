//! Build input from a version 2 `scaffold.yml`.
//!
//! Resolves the config for one network and translates it into the
//! `Environment` the clients pipeline already consumes, so projects on either
//! config format share one deploy path until `environments.toml` is retired.

use indexmap::IndexMap;
use stellar_cli::print::Print;

use super::env_toml::{
    self, Account, Endpoint, Environment, ExtensionEntry, FromNetwork, ResolvedDeploy, TypesOnly,
    WasmRef,
};
use super::registry;
use crate::config::{self, cli_args, interpolate, resolve, source::SourceType};

#[derive(thiserror::Error, Debug)]
pub enum Error {
    /// Rendered diagnostics from `scaffold.yml`.
    #[error("{0}")]
    Invalid(String),
    #[error("⛔ ️{0}")]
    Resolve(String),
    #[error("⛔ ️contract `{name}` uses {feature}, which `build` does not support yet")]
    Unsupported { name: String, feature: String },
}

/// Finds the contract address a Registry name points to on a network.
pub type RegistryLookup = dyn Fn(&str, &registry::Network) -> Result<String, String>;

/// Stellar Registry lookups: a deployed contract's address by name, and a
/// published Wasm's hash by `name[@version]`.
pub struct Registry<'a> {
    pub contract_id: &'a RegistryLookup,
    pub wasm_hash: &'a RegistryLookup,
}

/// Set by stellar-cli to `use` when it filled [`config::NETWORK_ENV`] from
/// its `stellar network use` default before running this plugin.
const NETWORK_SOURCE_ENV: &str = "STELLAR_NETWORK_SOURCE";

/// The network to build for, and where the choice came from: `--network` or
/// `STELLAR_NETWORK` (passed in as `flag`), else stellar-cli's default from
/// `stellar network use`, else `local`.
pub fn select_network(flag: Option<&str>) -> (String, &'static str) {
    let stellar_default = stellar_cli::config::Config::new()
        .ok()
        .and_then(|c| c.defaults.network);
    let injected = std::env::var(NETWORK_SOURCE_ENV)
        .is_ok_and(|source| source == "use")
        .then(|| std::env::var(config::NETWORK_ENV).ok())
        .flatten();
    pick_network(flag, stellar_default, injected.as_deref())
}

/// `injected` is the `STELLAR_NETWORK` value stellar-cli copied from
/// `stellar network use`. It only affects the reported source: run as
/// `stellar scaffold`, the default arrives through `flag` like a user's value.
fn pick_network(
    flag: Option<&str>,
    stellar_default: Option<String>,
    injected: Option<&str>,
) -> (String, &'static str) {
    match (flag, stellar_default) {
        (Some(name), _) if Some(name) == injected => (name.to_string(), "`stellar network use`"),
        (Some(name), _) => (name.to_string(), "--network or STELLAR_NETWORK"),
        (None, Some(name)) => (name, "`stellar network use`"),
        (None, None) => (config::DEFAULT_NETWORK.to_string(), "default"),
    }
}

/// Check a loaded `scaffold.yml` without selecting a network. Warnings are
/// printed; errors are returned rendered.
pub fn validate(loaded: config::Loaded, printer: &Print) -> Result<config::Config, Error> {
    loaded_config(loaded, printer)
}

/// Check a loaded `scaffold.yml` for `network_name`, which must be declared,
/// and translate it into the `Environment` the clients pipeline consumes.
/// Contracts that don't list the network are left out.
pub fn plan(
    mut loaded: config::Loaded,
    network_name: &str,
    printer: &Print,
) -> Result<Environment, Error> {
    loaded.require_network(network_name);
    let config = loaded_config(loaded, printer)?;
    translate(
        &config,
        network_name,
        &|name| std::env::var(name).ok(),
        &Registry {
            contract_id: &registry::fetch_contract_id,
            wasm_hash: &registry::fetch_wasm_hash,
        },
    )
}

fn loaded_config(mut loaded: config::Loaded, printer: &Print) -> Result<config::Config, Error> {
    if loaded.has_errors() {
        loaded.diagnostics.retain(config::Diagnostic::is_error);
        return Err(Error::Invalid(loaded.render()));
    }
    if !loaded.diagnostics.is_empty() {
        printer.warnln(format!("{} has warnings:", config::CONFIG_FILE));
        eprint!("{}", loaded.render());
    }
    Ok(loaded
        .config
        .expect("a config without errors is always present"))
}

fn translate(
    config: &config::Config,
    network_name: &str,
    env: &dyn Fn(&str) -> Option<String>,
    registry: &Registry,
) -> Result<Environment, Error> {
    let mut resolver = resolve::Resolver::new(config);
    let (net, endpoint) = resolve_network(&mut resolver, network_name, env)?;

    let args_ctx = interpolate::Context {
        env,
        network: Some((&net.name, &endpoint.rpc_url, &endpoint.passphrase)),
        mode: interpolate::Mode::Final,
    };
    let mut contracts = IndexMap::new();
    for name in config.contracts.keys() {
        // A contract only exists on the networks it lists; elsewhere it is
        // neither built nor exported.
        let Some(c) = resolver.contract(name, network_name) else {
            continue;
        };
        let from = match &c.from_network {
            Some(from) => Some(resolve_network(&mut resolver, from, env)?.1),
            None => None,
        };
        contracts.insert(
            name.into(),
            pipeline_entry(&c, &args_ctx, &endpoint, net.allow_deploy(), from, registry)?,
        );
    }

    let default_account = net.default_account().map(str::to_string);
    Ok(Environment {
        accounts: Some(
            net.accounts
                .iter()
                .map(|name| Account {
                    default: Some(name) == default_account.as_ref(),
                    name: name.clone(),
                })
                .collect(),
        ),
        network: env_toml::Network {
            name: Some(net.name.clone()),
            rpc_url: Some(endpoint.rpc_url),
            network_passphrase: Some(endpoint.passphrase),
            rpc_headers: Some(endpoint.rpc_headers),
            run_locally: net.start_container(),
            allow_http: Some(net.allow_http()),
        },
        contracts: Some(contracts),
        extensions: extension_entries(config),
        from_scaffold_yml: true,
    })
}

/// Resolve network `name` and its `${env.…}` references.
fn resolve_network(
    resolver: &mut resolve::Resolver,
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(resolve::Network, Endpoint), Error> {
    let net = resolver
        .network(name)
        .ok_or_else(|| Error::Resolve(format!("network `{name}` could not be resolved")))?;
    let ctx = interpolate::Context {
        env,
        network: None,
        mode: interpolate::Mode::Final,
    };
    let resolve =
        |t: &resolve::Template| interpolate::resolve(&t.segments, &ctx).map_err(Error::Resolve);
    let endpoint = Endpoint {
        name: net.name.clone(),
        rpc_url: resolve(net.rpc_url.as_ref().expect("validated"))?,
        passphrase: resolve(net.passphrase.as_ref().expect("validated"))?,
        rpc_headers: net
            .rpc_headers
            .iter()
            .map(|(k, t)| Ok((k.clone(), resolve(t)?)))
            .collect::<Result<_, Error>>()?,
    };
    Ok((net, endpoint))
}

/// Packages built this run that no contract in `environment` names as its
/// crate. They are compiled but not deployed.
pub fn unlisted_crates<'a>(
    packages: impl IntoIterator<Item = &'a str>,
    environment: &Environment,
) -> Vec<&'a str> {
    let listed: Vec<&str> = environment
        .contracts
        .iter()
        .flat_map(|contracts| contracts.values())
        .filter_map(env_toml::Contract::crate_name)
        .collect();
    packages
        .into_iter()
        .filter(|p| !listed.iter().any(|c| config::source::same_crate(p, c)))
        .collect()
}

/// Extensions and the hook `env` label for a version 2 project that isn't
/// building clients: validates `scaffold.yml` without resolving a network.
pub fn hook_inputs(
    loaded: config::Loaded,
    network_flag: Option<&str>,
    printer: &Print,
) -> Result<(Vec<ExtensionEntry>, String), Error> {
    let config = validate(loaded, printer)?;
    let (network, _) = select_network(network_flag);
    Ok((extension_entries(&config), network))
}

/// Extensions in run order, with their config as JSON.
pub fn extension_entries(config: &config::Config) -> Vec<ExtensionEntry> {
    config
        .extensions
        .iter()
        .map(|(name, value)| ExtensionEntry {
            name: name.value.clone(),
            config: value.as_ref().map(config::schema::Value::to_json),
        })
        .collect()
}

/// A resolved contract as a pipeline entry: `workspace` sources deploy their
/// crate, and `from-network` ones a copy of the Wasm found on `from`.
/// `contract` sources reuse the pinned-`id` path, as do `registry` sources
/// once the Registry finds their address on `net`, and `asset` sources bound
/// to their Stellar Asset Contract, deployed if missing where `allow_deploy`.
fn pipeline_entry(
    c: &resolve::Contract,
    ctx: &interpolate::Context,
    net: &Endpoint,
    allow_deploy: bool,
    from: Option<Endpoint>,
    registry: &Registry,
) -> Result<env_toml::Contract, Error> {
    let unsupported = |feature: String| Error::Unsupported {
        name: c.name.clone(),
        feature,
    };
    if c.after_deploy_script.is_some() {
        return Err(unsupported("`after-deploy-script`".to_string()));
    }
    let lookup =
        |on: &Endpoint| (registry.contract_id)(&c.source, &on.into()).map_err(Error::Resolve);
    let types_only = |source| ResolvedDeploy {
        types_only: Some(source),
        ..ResolvedDeploy::default()
    };
    let deploy = |crate_name, from_network| -> Result<ResolvedDeploy, Error> {
        Ok(ResolvedDeploy {
            crate_name,
            signer: c.signer.clone(),
            constructor_args: cli_args::constructor_args(&c.args, ctx).map_err(Error::Resolve)?,
            after_deploy: c.after_deploy.clone(),
            from_network,
            deploy_asset: None,
            types_only: None,
        })
    };
    let mut entry = env_toml::Contract {
        client: c.client,
        ..env_toml::Contract::default()
    };
    if let Some(from) = from {
        let wasm = match c.ty {
            SourceType::Contract => WasmRef::Contract(c.source.clone()),
            SourceType::Registry => WasmRef::Contract(lookup(&from)?),
            SourceType::WasmHash => WasmRef::Hash(c.source.clone()),
            // Rejected by `config check`.
            other => {
                return Err(unsupported(format!(
                    "`from-network` with `type: {}`",
                    other.as_str()
                )));
            }
        };
        entry.resolved = Some(deploy(
            None,
            Some(FromNetwork {
                network: from,
                wasm,
            }),
        )?);
        return Ok(entry);
    }
    match c.ty {
        SourceType::Workspace => {
            entry.resolved = Some(deploy(Some(c.source.clone()), None)?);
        }
        SourceType::Contract => {
            entry.id = Some(c.source.clone());
            entry.resolved = Some(ResolvedDeploy::default());
        }
        SourceType::Registry => {
            entry.id = Some(lookup(net)?);
            entry.resolved = Some(ResolvedDeploy::default());
        }
        SourceType::Asset => {
            entry.id = Some(asset_contract_id(&c.source, &net.passphrase)?);
            entry.resolved = Some(ResolvedDeploy {
                deploy_asset: allow_deploy.then(|| c.source.clone()),
                ..ResolvedDeploy::default()
            });
        }
        SourceType::WasmFile => {
            entry.resolved = Some(types_only(TypesOnly::File(c.source.clone())));
        }
        SourceType::WasmHash => {
            entry.resolved = Some(types_only(TypesOnly::Hash(c.source.clone())));
        }
        SourceType::WasmRegistry => {
            let hash = (registry.wasm_hash)(&c.source, &net.into()).map_err(Error::Resolve)?;
            entry.resolved = Some(types_only(TypesOnly::Hash(hash)));
        }
    }
    Ok(entry)
}

/// The address of `asset`'s Stellar Asset Contract on the network with
/// `passphrase`. Derived offline: it depends only on the two.
fn asset_contract_id(asset: &str, passphrase: &str) -> Result<String, Error> {
    let invalid = |e: &dyn std::fmt::Display| Error::Resolve(format!("`{asset}`: {e}"));
    let asset: stellar_cli::tx::builder::Asset = asset.parse().map_err(|e| invalid(&e))?;
    // Issuers are `G…` keys (checked by `config check`), so nothing is looked up.
    let asset = asset
        .resolve(&stellar_cli::config::locator::Args::default())
        .map_err(|e| invalid(&e))?;
    Ok(format!(
        "{}",
        stellar_cli::utils::contract_id_hash_from_asset(&asset, passphrase)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTRACT: &str = "CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC";

    fn translate_yaml(yaml: &str, network: &str) -> Result<Environment, Error> {
        translate_with_registry(yaml, network, &|name, _| unexpected(name))
    }

    fn unexpected(what: &str) -> Result<String, String> {
        Err(format!("unexpected Registry lookup of `{what}`"))
    }

    fn translate_with_registry(
        yaml: &str,
        network: &str,
        contract_id: &RegistryLookup,
    ) -> Result<Environment, Error> {
        let registry = Registry {
            contract_id,
            wasm_hash: &|name, _| unexpected(name),
        };
        translate_with(yaml, network, &registry)
    }

    fn translate_with(
        yaml: &str,
        network: &str,
        registry: &Registry,
    ) -> Result<Environment, Error> {
        let config = config::schema::parse(yaml).unwrap();
        let env = |name: &str| (name == "TOKEN").then(|| "t".to_string());
        translate(&config, network, &env, registry)
    }

    /// The types-only source of contract `c`, which has no contract ID.
    fn types_only_of(env: Environment) -> TypesOnly {
        let c = env.contracts.unwrap().shift_remove("c").unwrap();
        assert!(c.id.is_none(), "a types-only client has no contract ID");
        c.types_only().cloned().expect("a types-only source")
    }

    fn types_only_yaml(entry: &str) -> String {
        format!(
            "version: 2\nnetworks:\n  testnet: {{}}\ncontracts:\n  c:\n{entry}    networks: {{ testnet: }}\n"
        )
    }

    #[test]
    fn wasm_file_is_a_types_only_client() {
        let yaml = types_only_yaml("    type: wasm-file\n    source: wasm/hello.wasm\n");
        let source = types_only_of(translate_yaml(&yaml, "testnet").unwrap());
        assert_eq!(source, TypesOnly::File("wasm/hello.wasm".into()));
    }

    #[test]
    fn wasm_hash_is_a_types_only_client() {
        let hash = "ab".repeat(32);
        let yaml = types_only_yaml(&format!("    type: wasm-hash\n    source: {hash}\n"));
        let source = types_only_of(translate_yaml(&yaml, "testnet").unwrap());
        assert_eq!(source, TypesOnly::Hash(hash));
    }

    #[test]
    fn wasm_registry_looks_up_the_published_hash() {
        let yaml = types_only_yaml("    type: wasm-registry\n    source: oz/token@0.8.0\n");
        let hash = "cd".repeat(32);
        let registry = Registry {
            contract_id: &|name, _| unexpected(name),
            wasm_hash: &|name, net| {
                assert_eq!(name, "oz/token@0.8.0");
                assert_eq!(
                    net.passphrase,
                    stellar_cli::config::network::passphrase::TESTNET
                );
                Ok("cd".repeat(32))
            },
        };
        let source = types_only_of(translate_with(&yaml, "testnet", &registry).unwrap());
        assert_eq!(source, TypesOnly::Hash(hash));
    }

    /// `local` deploys a copy of something on `testnet`, given `entry`.
    fn from_testnet_yaml(entry: &str) -> String {
        format!(
            "version: 2\nnetworks:\n  local: {{ accounts: [me] }}\n  testnet:\n    rpc-url: https://rpc.example\n    rpc-headers: {{ X-Api-Key: abc }}\ncontracts:\n  c:\n{entry}    args: {{ admin: \"${{account.me}}\" }}\n    after-deploy: [init]\n    networks:\n      testnet:\n      local: {{ from-network: testnet }}\n"
        )
    }

    fn from_network_of(env: Environment) -> FromNetwork {
        let c = env.contracts.unwrap().shift_remove("c").unwrap();
        assert!(
            c.id.is_none(),
            "a from-network contract is deployed, not referenced"
        );
        let resolved = c.resolved.unwrap();
        assert!(resolved.crate_name.is_none());
        assert_eq!(resolved.constructor_args, ["--admin", "me"]);
        assert_eq!(resolved.after_deploy, ["init"]);
        resolved.from_network.expect("from-network is kept")
    }

    #[test]
    fn from_network_contract_fetches_its_wasm_from_that_network() {
        let yaml = from_testnet_yaml(&format!("    type: contract\n    source: {CONTRACT}\n"));
        let from = from_network_of(translate_yaml(&yaml, "local").unwrap());
        assert_eq!(from.network.name, "testnet");
        assert_eq!(from.network.rpc_url, "https://rpc.example");
        assert_eq!(
            from.network.passphrase,
            stellar_cli::config::network::passphrase::TESTNET
        );
        assert_eq!(
            from.network.rpc_headers,
            [("X-Api-Key".into(), "abc".into())]
        );
        assert_eq!(from.wasm, WasmRef::Contract(CONTRACT.into()));
    }

    #[test]
    fn from_network_registry_name_is_looked_up_on_that_network() {
        let yaml = from_testnet_yaml("    type: registry\n    source: hello\n");
        let lookup = |name: &str, net: &registry::Network| {
            assert_eq!(name, "hello");
            assert_eq!(net.rpc_url, "https://rpc.example");
            Ok(CONTRACT.to_string())
        };
        let from = from_network_of(translate_with_registry(&yaml, "local", &lookup).unwrap());
        assert_eq!(from.wasm, WasmRef::Contract(CONTRACT.into()));
    }

    #[test]
    fn from_network_wasm_hash_is_fetched_by_hash() {
        let hash = "ab".repeat(32);
        let yaml = from_testnet_yaml(&format!("    type: wasm-hash\n    source: {hash}\n"));
        let from = from_network_of(translate_yaml(&yaml, "local").unwrap());
        assert_eq!(from.wasm, WasmRef::Hash(hash));
    }

    #[test]
    fn asset_binds_its_stellar_asset_contract() {
        let yaml = "version: 2\nnetworks:\n  testnet: {}\ncontracts:\n  usdc:\n    type: asset\n    source: USDC:GBBD47IF6LWK7P7MDEVSCWR7DPUWV3NY3DTQEVFL4NAT4AQH3ZLLFLA5\n    networks: { testnet: }\n";
        let usdc = translate_yaml(yaml, "testnet").unwrap().contracts.unwrap()["usdc"].clone();
        // `stellar contract id asset --asset USDC:GBBD…LFLA5` on testnet
        assert_eq!(
            usdc.id.as_deref(),
            Some("CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA")
        );
        // Deploys are off on testnet, so the asset contract must already exist.
        assert!(usdc.deploy_asset().is_none());
    }

    #[test]
    fn asset_contract_is_deployed_where_deploys_are_allowed() {
        let yaml = "version: 2\nnetworks:\n  local: { accounts: [me] }\ncontracts:\n  xlm:\n    type: asset\n    source: native\n    networks: { local: }\n";
        let xlm = translate_yaml(yaml, "local").unwrap().contracts.unwrap()["xlm"].clone();
        assert_eq!(
            xlm.id.as_deref(),
            Some("CDMLFMKMMD7MWZP3FKUBZPVHTUEDLSX4BYGYKH4GCESXYHS3IHQ4EIG4")
        );
        assert_eq!(xlm.deploy_asset(), Some("native"));
    }

    #[test]
    fn registry_sources_bind_the_looked_up_address() {
        let yaml = "version: 2\nnetworks:\n  testnet:\n    rpc-url: https://rpc.example\n    rpc-headers: { X-Api-Key: abc }\ncontracts:\n  hello:\n    type: registry\n    source: unverified/hello\n    networks: { testnet: }\n";
        let lookup = |name: &str, net: &registry::Network| {
            assert_eq!(name, "unverified/hello");
            assert_eq!(net.rpc_url, "https://rpc.example");
            assert_eq!(
                net.passphrase,
                stellar_cli::config::network::passphrase::TESTNET
            );
            assert_eq!(
                net.rpc_headers,
                [("X-Api-Key".to_string(), "abc".to_string())]
            );
            Ok(CONTRACT.to_string())
        };
        let env = translate_with_registry(yaml, "testnet", &lookup).unwrap();
        let hello = &env.contracts.unwrap()["hello"];
        assert_eq!(hello.id.as_deref(), Some(CONTRACT));
        assert!(hello.crate_name().is_none());
    }

    #[test]
    fn failed_registry_lookups_are_errors() {
        let yaml = "version: 2\nnetworks:\n  testnet: {}\ncontracts:\n  hello:\n    type: registry\n    source: hello\n    networks: { testnet: }\n";
        let lookup = |_: &str, _: &registry::Network| Err("not registered".to_string());
        let Err(Error::Resolve(e)) = translate_with_registry(yaml, "testnet", &lookup) else {
            panic!("a failed lookup should be an error");
        };
        assert!(e.contains("not registered"), "{e}");
    }

    #[test]
    fn network_precedence() {
        assert_eq!(
            pick_network(Some("preview"), Some("testnet".into()), None).0,
            "preview"
        );
        assert_eq!(
            pick_network(None, Some("testnet".into()), None).0,
            "testnet"
        );
        assert_eq!(pick_network(None, None, None).0, "local");
    }

    #[test]
    fn network_injected_by_stellar_cli_reports_network_use() {
        let default = || Some("testnet".to_string());
        // `stellar scaffold build` after `stellar network use testnet`
        assert_eq!(
            pick_network(Some("testnet"), default(), Some("testnet")),
            ("testnet".into(), "`stellar network use`")
        );
        // `--network local` wins over the injected default
        assert_eq!(
            pick_network(Some("local"), default(), Some("testnet")),
            ("local".into(), "--network or STELLAR_NETWORK")
        );
    }

    #[test]
    fn translates_network_accounts_and_contracts() {
        let yaml = format!(
            r#"version: 2
networks:
  local:
    accounts: [me, admin]
    default-account: admin
    rpc-headers: {{ Authorization: "Bearer ${{env.TOKEN}}" }}
extensions:
  reporter: {{ warn-size-kb: 128 }}
contracts:
  my-token:
    type: workspace
    source: fungible-token
    signer: me
    args: {{ owner: "${{account.admin}}", supply: 1000000000000000000000000 }}
    after-deploy: [init]
    networks: {{ local: }}
  dex:
    type: contract
    source: {CONTRACT}
    networks: {{ local: }}
"#
        );
        let env = translate_yaml(&yaml, "local").unwrap();
        assert_eq!(env.network.name.as_deref(), Some("local"));
        assert_eq!(
            env.network.rpc_url.as_deref(),
            Some("http://localhost:8000/rpc")
        );
        assert_eq!(
            env.network.rpc_headers,
            Some(vec![("Authorization".into(), "Bearer t".into())])
        );
        assert!(env.network.run_locally);

        assert!(env.from_scaffold_yml);
        let accounts = env.accounts.as_ref().unwrap();
        assert_eq!(
            accounts
                .iter()
                .filter(|a| a.default)
                .map(|a| &a.name)
                .collect::<Vec<_>>(),
            vec!["admin"]
        );
        assert_eq!(
            env.extensions[0].config,
            Some(serde_json::json!({ "warn-size-kb": 128 }))
        );

        let contracts = env.contracts.as_ref().unwrap();
        let token = contracts
            .get("my-token")
            .unwrap()
            .resolved
            .as_ref()
            .unwrap();
        assert_eq!(token.crate_name.as_deref(), Some("fungible-token"));
        assert_eq!(token.signer.as_deref(), Some("me"));
        assert_eq!(
            token.constructor_args,
            vec!["--owner", "admin", "--supply", "1000000000000000000000000"]
        );
        assert_eq!(token.after_deploy, vec!["init"]);
        assert_eq!(contracts.get("dex").unwrap().id.as_deref(), Some(CONTRACT));
    }

    #[test]
    fn translates_client_and_allow_http() {
        let yaml = format!(
            "version: 2\nnetworks:\n  local: {{}}\ncontracts:\n  a:\n    type: contract\n    source: {CONTRACT}\n    client: false\n    networks: {{ local: }}\n  b:\n    type: contract\n    source: {CONTRACT}\n    networks: {{ local: }}\n"
        );
        let env = translate_yaml(&yaml, "local").unwrap();
        assert_eq!(env.network.allow_http, Some(true));
        let contracts = env.contracts.unwrap();
        assert!(!contracts["a"].client);
        assert!(contracts["b"].client);
    }

    #[test]
    fn contracts_not_listing_the_selected_network_are_skipped() {
        let yaml = format!(
            "version: 2\nnetworks:\n  local: {{}}\n  testnet: {{}}\ncontracts:\n  a:\n    type: contract\n    source: {CONTRACT}\n    networks: {{ local:, testnet: }}\n  b:\n    type: contract\n    source: {CONTRACT}\n    networks: {{ testnet: }}\n"
        );
        let contracts = translate_yaml(&yaml, "local").unwrap().contracts.unwrap();
        assert_eq!(contracts.keys().map(|k| &**k).collect::<Vec<_>>(), ["a"]);
    }

    #[test]
    fn contracts_listing_no_networks_are_skipped() {
        let yaml = "version: 2\nnetworks:\n  local: {}\ncontracts:\n  c:\n    type: contract\n    source: CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC\n";
        let env = translate_yaml(yaml, "local").unwrap();
        assert!(env.contracts.unwrap().is_empty());
    }

    #[test]
    fn unlisted_crates_keep_their_package_names() {
        let yaml = "version: 2\nnetworks:\n  local: { accounts: [me] }\ncontracts:\n  token:\n    type: workspace\n    source: fungible_token\n    networks: { local: }\n";
        let env = translate_yaml(yaml, "local").unwrap();
        let packages = ["fungible-token", "nft-enumerable-example"];
        assert_eq!(
            unlisted_crates(packages, &env),
            vec!["nft-enumerable-example"]
        );
    }

    #[test]
    fn unsupported_sources_are_errors() {
        let yaml = "version: 2\nnetworks:\n  local: { accounts: [me] }\ncontracts:\n  r:\n    type: workspace\n    source: thing\n    after-deploy-script: ./setup.sh\n    networks: { local: }\n";
        assert!(matches!(
            translate_yaml(yaml, "local"),
            Err(Error::Unsupported { .. })
        ));
    }

    #[test]
    fn missing_env_is_an_error() {
        let yaml = "version: 2\nnetworks:\n  local:\n    rpc-headers: { A: \"${env.NOPE}\" }\n";
        assert!(matches!(
            translate_yaml(yaml, "local"),
            Err(Error::Resolve(_))
        ));
    }

    #[test]
    fn plan_requires_the_selected_network_to_be_declared() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join(config::CONFIG_FILE),
            "version: 2\nnetworks:\n  local: {}\n",
        )
        .unwrap();
        let loaded = config::load(dir.path(), Some(&[]));
        let Err(Error::Invalid(rendered)) = plan(loaded, "testnet", &Print::new(true)) else {
            panic!("expected testnet to be rejected");
        };
        assert!(rendered.contains("unknown-network"), "{rendered}");
    }
}
