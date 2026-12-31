#![allow(clippy::struct_excessive_bools)]
use super::env_toml::Network;
use crate::arg_parsing;
use crate::arg_parsing::ArgParser;
use crate::commands::build::clients::Error::UpgradeArgsError;
use crate::commands::build::env_toml::{self, Environment, FromNetwork, TypesOnly, WasmRef};
use crate::commands::{PackageManager, PackageManagerSpec};
use crate::config::schema::Project;
use crate::config::source::same_crate;
use crate::extension::{self, ResolvedExtension};
use crate::state::{self, ContractState, State};
use indexmap::IndexMap;
use regex::Regex;
use serde_json;
use sha2::{Digest, Sha256};
use shlex::split;
use std::hash::Hash;
use std::path::Path;
use std::process::Command;
use std::{
    fmt::{Debug, Write as _},
    path::PathBuf,
};
use stellar_cli::{
    CommandParser, commands as cli,
    commands::contract::info::shared::{
        self as contract_spec, Args as FetchArgs, Error as FetchError, fetch,
    },
    config::{UnresolvedMuxedAccount, network, sign_with},
    print::Print,
    utils::contract_hash,
    utils::contract_spec::Spec,
};
use stellar_scaffold_ext_types::{
    CodegenContext, CompileContext, DeployContext, DeployKind, HookName, NetworkConfig,
};
use stellar_strkey::{self, Contract};
use stellar_xdr::ScSpecEntry::FunctionV0;
use stellar_xdr::{Error as xdrError, ScSpecEntry, ScSpecTypeBytesN, ScSpecTypeDef};

/// Internal decision about what deploy action to take for a contract.
/// Resolved before `pre-deploy` fires so the hook always has a clean execution context.
enum DeployDecision {
    /// Nothing recorded for this checkout, or the recorded contract is gone or
    /// not upgradeable — create a new instance.
    Fresh,
    /// Existing contract upgraded in-place; the returned ID is unchanged.
    Upgraded(Contract),
    /// Existing contract already has the target WASM hash — no on-chain action needed.
    Unchanged(Contract),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, clap::ValueEnum)]
pub enum ScaffoldEnv {
    Development,
    Testing,
    Staging,
    Production,
}
impl ScaffoldEnv {
    pub fn testing_or_development(&self) -> bool {
        matches!(self, ScaffoldEnv::Testing | ScaffoldEnv::Development)
    }
}

impl std::fmt::Display for ScaffoldEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", format!("{self:?}").to_lowercase())
    }
}

#[derive(clap::Args, Clone, Debug)]
pub struct ClientsArgs {
    #[arg(env = "STELLAR_SCAFFOLD_ENV", value_enum)]
    pub env: Option<ScaffoldEnv>,
    /// Network to build for, as named under `networks:` in a version 2
    /// scaffold.yml. Defaults to stellar-cli's `stellar network use`
    /// setting, then `local`. Ignored by projects using environments.toml.
    #[arg(long, env = crate::config::NETWORK_ENV)]
    pub network: Option<String>,
    /// Resolved version 2 config, prepared by `build` before compiling.
    #[arg(skip)]
    pub plan: Option<Environment>,
    #[arg(skip)]
    pub workspace_root: Option<std::path::PathBuf>,
    /// Cargo's target directory, where built Wasm is found. `None` for a
    /// project built without cargo.
    #[arg(skip)]
    pub target_dir: Option<std::path::PathBuf>,
    /// Directory where wasm files are located
    #[arg(skip)]
    pub out_dir: Option<std::path::PathBuf>,
    #[arg(skip)]
    pub global_args: Option<stellar_cli::commands::global::Args>,
    #[arg(skip)]
    pub extensions: Vec<ResolvedExtension>,
    #[arg(skip)]
    pub compile_ctx: Option<CompileContext>,
}

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error(transparent)]
    EnvironmentsToml(#[from] env_toml::Error),
    #[error(
        "⛔ ️invalid network: must either specify a network name or both network_passphrase and rpc_url"
    )]
    MalformedNetwork,
    #[error(transparent)]
    ParsingNetwork(#[from] cli::network::Error),
    #[error(transparent)]
    GeneratingKey(#[from] cli::keys::generate::Error),
    #[error("⛔ ️can only have one default account; marked as default: {0:?}")]
    OnlyOneDefaultAccount(Vec<String>),
    #[error(transparent)]
    InvalidPublicKey(#[from] cli::keys::public_key::Error),
    #[error(transparent)]
    AddressParsing(#[from] stellar_cli::config::address::Error),
    #[error(
        "⛔ ️you need to provide at least one account, to use as the source account for contract deployment and other operations"
    )]
    NeedAtLeastOneAccount,
    #[error("⛔ ️No contract named {0:?}")]
    BadContractName(String),
    #[error("⛔ ️Invalid contract ID: {0:?}")]
    InvalidContractID(String),
    #[error("⛔ ️An ID must be set for a contract in production or staging. E.g. <name>.id = C...")]
    MissingContractID(String),
    #[error("⛔ ️Unable to parse script: {0:?}")]
    ScriptParseFailure(String),
    #[error(transparent)]
    RpcClient(#[from] soroban_rpc::Error),
    #[error("⛔ ️Failed to execute subcommand: {0:?}\n{1:?}")]
    SubCommandExecutionFailure(String, String),
    #[error(transparent)]
    ContractInstall(#[from] cli::contract::upload::Error),
    #[error(transparent)]
    ContractDeploy(#[from] cli::contract::deploy::wasm::Error),
    #[error(transparent)]
    ContractBindings(#[from] cli::contract::bindings::typescript::Error),
    #[error(transparent)]
    ContractFetch(#[from] cli::contract::fetch::Error),
    #[error(transparent)]
    ConfigLocator(#[from] stellar_cli::config::locator::Error),
    #[error(transparent)]
    ConfigNetwork(#[from] stellar_cli::config::network::Error),
    #[error(transparent)]
    ContractInvoke(#[from] cli::contract::invoke::Error),
    #[error(transparent)]
    ContractInfo(#[from] cli::contract::info::interface::Error),
    #[error(transparent)]
    Clap(#[from] clap::Error),
    #[error(transparent)]
    WasmHash(#[from] xdrError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("⛔ ️failed to record the deployment in {}: {source}", path.display())]
    State { path: PathBuf, source: state::Error },
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("⛔ ️Failed to run package manager command in {0:?}: {1}")]
    PackageManagerCommandFailure(std::path::PathBuf, String),
    #[error("⛔ ️Codegen step for {0:?} failed: {1}")]
    CodegenStepFailed(String, String),
    #[error(transparent)]
    AccountFund(#[from] cli::keys::fund::Error),
    #[error("Failed to get upgrade operator: {0:?}")]
    UpgradeArgsError(arg_parsing::Error),
    #[error(transparent)]
    FetchError(#[from] FetchError),
    #[error(transparent)]
    SpecError(#[from] stellar_cli::get_spec::contract_spec::Error),
    #[error(transparent)]
    Strkey(#[from] stellar_strkey::DecodeError),
    #[error("⛔ ️{0}")]
    TypesOnlySource(String),
    #[error("⛔ ️could not deploy the Stellar Asset Contract: {0}")]
    AssetDeploy(String),
    #[error("Missing Workspace")]
    MissingWorkspace,
    #[error("⛔ ️failed to deploy or generate clients for: {}", .0.join(", "))]
    ContractsFailed(Vec<String>),
    #[error(
        "⛔ ️account {0:?} does not exist; Scaffold never creates mainnet keys. Add it with `stellar keys add {0}`"
    )]
    MissingMainnetAccount(String),
}

pub struct Builder {
    pub global_args: stellar_cli::commands::global::Args,
    pub network: network::Network,
    pub source_account: UnresolvedMuxedAccount,
    pub workspace_root: PathBuf,
    /// Cargo's target directory, which may be outside `workspace_root`.
    /// `None` without cargo, when no contract has Wasm of its own.
    target_dir: Option<PathBuf>,
    scaffold_env: ScaffoldEnv,
    printer: Print,
    pub(crate) out_dir: Option<PathBuf>,
    env: Environment,
    pkg_manager: PackageManager,
    extensions: Vec<ResolvedExtension>,
    compile_ctx: Option<CompileContext>,
    project: Project,
    /// Name reported to extensions as the environment: the `ScaffoldEnv`
    /// for environments.toml projects, the network name for version 2.
    env_label: String,
}

impl Builder {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        global_args: stellar_cli::commands::global::Args,
        network: network::Network,
        source_account: UnresolvedMuxedAccount,
        workspace_root: PathBuf,
        target_dir: Option<PathBuf>,
        scaffold_env: ScaffoldEnv,
        out_dir: Option<PathBuf>,
        env: Environment,
        pkg_manager: PackageManager,
        extensions: Vec<ResolvedExtension>,
        compile_ctx: Option<CompileContext>,
        project: Project,
    ) -> Self {
        let env_label = if env.from_scaffold_yml {
            env.network.name.clone().unwrap_or_default()
        } else {
            scaffold_env.to_string()
        };
        Self {
            printer: Print::new(global_args.quiet),
            global_args,
            network,
            source_account,
            env_label,
            scaffold_env,
            workspace_root,
            target_dir,
            out_dir,
            env,
            pkg_manager,
            extensions,
            compile_ctx,
            project,
        }
    }

    fn config(&self) -> stellar_cli::config::Args {
        stellar_cli::config::Args {
            locator: self.global_args.locator.clone(),
            network: to_args(&self.network),
            sign_with: sign_with::Args::default(),
            source_account: self.source_account.clone(),
            fee: None,
            inclusion_fee: None,
        }
    }

    /// Like [`Self::config`], signing as `signer` instead of the default
    /// account, plus that account as a `--source-account` value.
    ///
    /// stellar-cli signs with the config's source account and ignores any
    /// `--source` in a command's own arguments; its parsers still require the
    /// flag, so the returned string fills it (and shows in printed commands).
    fn signing_as(
        &self,
        signer: Option<&str>,
    ) -> Result<(stellar_cli::config::Args, String), Error> {
        let mut config = self.config();
        if let Some(signer) = signer {
            config.source_account = signer.parse()?;
        }
        let source = config.source_account.to_string();
        Ok((config, source))
    }

    fn stellar_scaffold_env(&self) -> ScaffoldEnv {
        self.scaffold_env
    }

    fn get_config_locator(&self) -> &stellar_cli::config::locator::Args {
        &self.global_args.locator
    }

    fn get_config_dir(&self) -> Result<PathBuf, Error> {
        Ok(self.get_config_locator().config_dir()?)
    }

    fn printer(&self) -> &Print {
        &self.printer
    }

    fn network_config(&self) -> NetworkConfig {
        NetworkConfig {
            rpc_url: self.network.rpc_url.clone(),
            network_passphrase: self.network.network_passphrase.clone(),
            network_name: self.env.network.name.clone(),
        }
    }

    fn base_compile_ctx(&self) -> CompileContext {
        self.compile_ctx.clone().unwrap_or_else(|| CompileContext {
            config: None,
            project_root: self.workspace_root.clone(),
            env: self.env_label.clone(),
            wasm_out_dir: stellar_build::deps::stellar_wasm_out_dir(&self.cargo_target_dir()),
            source_dirs: vec![],
            wasm_paths: std::collections::BTreeMap::new(),
        })
    }

    fn deploy_ctx(
        &self,
        name: &str,
        wasm_path: PathBuf,
        wasm_hash: &str,
        contract_id: Option<String>,
        deploy_kind: Option<DeployKind>,
    ) -> DeployContext {
        DeployContext {
            compile: self.base_compile_ctx(),
            network: self.network_config(),
            contract_name: name.to_string(),
            wasm_path,
            wasm_hash: wasm_hash.to_string(),
            contract_id,
            deploy_kind,
        }
    }

    fn codegen_ctx(
        &self,
        name: &str,
        contract_id: Option<&str>,
        wasm_hash: Option<&str>,
        ts_package_dir: PathBuf,
        src_template_path: PathBuf,
    ) -> CodegenContext {
        CodegenContext {
            deploy: self.deploy_ctx(
                name,
                self.get_wasm_path(name),
                wasm_hash.unwrap_or(""),
                contract_id.map(str::to_string),
                None,
            ),
            ts_package_dir,
            src_template_path,
        }
    }

    /// This checkout's `.scaffold/state.json`. An unreadable file is reported
    /// and treated as empty, so its contracts are deployed fresh and the file
    /// is rewritten.
    fn load_state(&self) -> State {
        State::load(&self.workspace_root).unwrap_or_else(|e| {
            self.printer.warnln(format!(
                "Ignoring {}: {e}",
                State::path(&self.workspace_root).display()
            ));
            State::default()
        })
    }

    /// The contract this checkout last deployed as `name` on the current
    /// network. stellar-cli's aliases are machine-wide, so another project's
    /// contract of the same name is never mistaken for this one.
    fn recorded_contract(&self, name: &str) -> Option<Contract> {
        let state = self.load_state();
        let recorded = state.contract(&self.env_label, &self.network.network_passphrase, name)?;
        Contract::from_string(&recorded.contract_id).ok()
    }

    async fn get_contract_hash(
        &self,
        contract_id: &Contract,
        network: &network::Network,
    ) -> Result<Option<String>, Error> {
        let fetch_cmd = cli::contract::fetch::Cmd {
            contract_id: Some(stellar_cli::config::UnresolvedContract::Resolved(
                *contract_id,
            )),
            out_file: None,
            locator: self.get_config_locator().clone(),
            network: to_args(network),
            wasm_hash: None,
        };
        let result = fetch_cmd.execute(&self.config()).await;

        match result {
            Ok(result) => {
                let ctrct_hash = contract_hash(&result)?;
                Ok(Some(hex::encode(ctrct_hash)))
            }
            Err(e) => {
                if e.to_string().contains("Contract not found") {
                    Ok(None)
                } else {
                    Err(Error::ContractFetch(e))
                }
            }
        }
    }

    /// Record `contract_id` as this checkout's deployment of `name`, and point
    /// a stellar-cli alias (see [`state::alias_name`]) at it for running
    /// `stellar` by hand. The alias is only written when it's free or already
    /// Scaffold's, so an alias someone made by hand is never overwritten.
    fn record_deployment(&self, name: &str, contract_id: &Contract) -> Result<(), Error> {
        let root = &self.workspace_root;
        let passphrase = &self.network.network_passphrase;
        let mut state = self.load_state();
        let previous = state.contract(&self.env_label, passphrase, name).cloned();
        let previous_id = previous.as_ref().map(|p| p.contract_id.as_str());

        let alias = state::alias_name(root, name)
            .filter(|alias| self.may_write_alias(alias, contract_id, previous_id));
        if let Some(alias) = &alias {
            self.get_config_locator()
                .save_contract_id(passphrase, contract_id, alias)?;
            self.printer
                .infoln(format!("Saved alias {alias:?} for {name:?}"));
        }
        // An alias saved under an earlier directory name is no longer ours to keep.
        if let Some(old) = previous.as_ref().and_then(|p| p.alias.as_deref())
            && alias.as_deref() != Some(old)
            && self.alias_target(old).as_deref() == previous_id
        {
            let _ = self
                .get_config_locator()
                .remove_contract_id(passphrase, old);
        }

        let recorded = ContractState {
            contract_id: format!("{contract_id}"),
            alias,
        };
        state.record(&self.env_label, passphrase, name, recorded);
        state.save(root).map_err(|source| Error::State {
            path: State::path(root),
            source,
        })
    }

    /// The contract `alias` points at on the current network, if any.
    fn alias_target(&self, alias: &str) -> Option<String> {
        self.get_config_locator()
            .get_contract_id(alias, &self.network.network_passphrase)
            .ok()
            .flatten()
            .map(|c| format!("{c}"))
    }

    /// Whether Scaffold may point `alias` at `contract_id`, warning if not.
    fn may_write_alias(
        &self,
        alias: &str,
        contract_id: &Contract,
        previous_id: Option<&str>,
    ) -> bool {
        let existing = self.alias_target(alias);
        let ours = alias_is_ours(existing.as_deref(), &format!("{contract_id}"), previous_id);
        if !ours {
            self.printer.warnln(format!(
                "Not saving alias {alias:?}: it points at a contract this checkout didn't deploy. Run `stellar contract alias remove {alias}` to let Scaffold manage it"
            ));
        }
        ours
    }

    /// Resolve the on-chain contract id baked into a Client: a pinned `id` from
    /// the environment config takes precedence, otherwise the contract this
    /// checkout deployed on the current network.
    fn resolve_contract_id(&self, name: &str) -> Option<String> {
        if let Some(contracts) = self.env.contracts.as_ref()
            && let Some(contract) = contracts.get(name)
            && let Some(id) = &contract.id
        {
            return Some(id.clone());
        }
        self.recorded_contract(name).map(|c| format!("{c}"))
    }

    /// Regenerate the single flattened Clients file `clients_dir/index.ts` from
    /// every Binding package currently present in `clients_dir`. Each Client is
    /// exported as a camelCase const built from one shared `options` object, with
    /// the network passphrase, rpcUrl, and `allowHttp` written at build time and
    /// a `contractId` per contract. Idempotent, safe to call after every build,
    /// including incremental `watch` rebuilds of a single contract.
    fn regenerate_clients_index(&self) -> Result<(), Error> {
        let clients_dir = self.workspace_root.join(&self.project.clients_dir);
        if !clients_dir.exists() {
            return Ok(());
        }

        // A Binding package is a subdirectory of clients_dir holding a package.json.
        let present: Vec<String> = std::fs::read_dir(&clients_dir)?
            .filter_map(Result::ok)
            .filter(|entry| entry.path().join("package.json").is_file())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        let names = Self::maintain_user_ordering(&present, self.env.contracts.as_ref());

        let mut clients = Vec::new();
        for name in &names {
            // Honor `<contract>.client = false` (per-contract, per-environment):
            // never export a Client for a contract whose client generation is
            // disabled in this environment, even if a stale Binding package from
            // a previous build/environment is still on disk.
            if let Some(contracts) = self.env.contracts.as_ref()
                && let Some(contract) = contracts.get(name.as_str())
                && !contract.client
            {
                continue;
            }
            // Version 2 exports exactly the contracts listed for this network;
            // a client left on disk by an earlier config is ignored.
            if self.env.from_scaffold_yml
                && !self
                    .env
                    .contracts
                    .as_ref()
                    .is_some_and(|contracts| contracts.contains_key(name.as_str()))
            {
                continue;
            }
            let types_only = self
                .env
                .contracts
                .as_ref()
                .and_then(|contracts| contracts.get(name.as_str()))
                .is_some_and(|contract| contract.types_only().is_some());
            if types_only {
                clients.push((name.clone(), None));
                continue;
            }
            let Some(contract_id) = self.resolve_contract_id(name) else {
                continue;
            };
            clients.push((name.clone(), Some(contract_id)));
        }

        // Plain HTTP default only for the local network, or if the network opts in
        let allow_http = self
            .env
            .network
            .allow_http
            .unwrap_or(self.network.network_passphrase == network::passphrase::LOCAL);

        let contents = render_clients_index(
            &clients,
            &self.network.network_passphrase,
            &self.network.rpc_url,
            allow_http,
        );

        std::fs::write(clients_dir.join("index.ts"), contents)?;
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    async fn generate_contract_bindings(
        &self,
        name: &str,
        source: BindingSource<'_>,
        wasm_hash: Option<&str>,
        rebuild: bool,
    ) -> Result<(), Error> {
        let contract_id = match source {
            BindingSource::Contract(id) => Some(id),
            BindingSource::Wasm(_) | BindingSource::WasmHash(_) => None,
        };
        let network = &self.network;
        let printer = self.printer();
        let workspace_root = &self.workspace_root;
        let final_output_dir = workspace_root.join(&self.project.clients_dir).join(name);
        // The generated Client now lives in the shared flattened index, not a
        // per-contract file; hooks see the index path as the codegen target.
        let src_template_path = workspace_root
            .join(&self.project.clients_dir)
            .join("index.ts");

        extension::run_hook(
            &self.extensions,
            HookName::PreCodegen,
            &self.codegen_ctx(
                name,
                contract_id,
                wasm_hash,
                final_output_dir.clone(),
                src_template_path.clone(),
            ),
            printer,
        )
        .await;

        let pm_label = self.pkg_manager.as_str();

        // Convert any inner error to a String *before* the PostCodegen await:
        // `Error` is not `Send` (some upstream variants wrap non-Send types),
        // and futures spawned via `tokio::spawn` (see commands/watch/mod.rs)
        // require everything held across an await to be Send.
        let codegen_failure: Option<String> = async {
            if rebuild {
                if self.target_dir.is_none() {
                    crate::state::create_dir(workspace_root)?;
                }
                let temp_dir =
                    bindings_scratch_dir(self.target_dir.as_deref(), workspace_root, name);
                let temp_dir_display = temp_dir.display();
                let config_dir = self.get_config_dir()?;

                // Built directly rather than parsed, so env fallbacks such as
                // `STELLAR_CONTRACT_ID` can't add a second, conflicting source.
                let mut fetch = FetchArgs {
                    network: to_args(network),
                    locator: stellar_cli::config::locator::Args {
                        config_dir: Some(config_dir.clone()),
                    },
                    ..FetchArgs::default()
                };
                match source {
                    BindingSource::Contract(id) => {
                        let id = Contract::from_string(id)
                            .map_err(|_| Error::InvalidContractID(id.to_string()))?;
                        fetch.contract_id =
                            Some(stellar_cli::config::UnresolvedContract::Resolved(id));
                    }
                    BindingSource::Wasm(path) => fetch.wasm = Some(path.to_path_buf()),
                    BindingSource::WasmHash(hash) => fetch.wasm_hash = Some(hash.to_string()),
                }
                let bindings_cmd = cli::contract::bindings::typescript::Cmd {
                    wasm_or_hash_or_contract_id: fetch,
                    output_dir: temp_dir.clone(),
                    overwrite: true,
                };
                bindings_cmd.execute(true).await?;

                printer.infoln(format!(
                    "Running '{pm_label} install' in {temp_dir_display:?}"
                ));
                let output = self.pkg_manager.install_no_workspace(&temp_dir)?;

                if !output.status.success() {
                    let _ = std::fs::remove_dir_all(&temp_dir);
                    return Err(Error::PackageManagerCommandFailure(
                        temp_dir.clone(),
                        format!(
                            "{pm_label} install failed with status: {:?}\nError: {}",
                            output.status.code(),
                            String::from_utf8_lossy(&output.stderr)
                        ),
                    ));
                }
                printer.checkln(format!(
                    "'{pm_label} install' succeeded in {temp_dir_display}"
                ));

                printer.infoln(format!(
                    "Running '{pm_label} run build' in {temp_dir_display}"
                ));
                let output = self.pkg_manager.build(&temp_dir)?;

                if !output.status.success() {
                    let _ = std::fs::remove_dir_all(&temp_dir);
                    return Err(Error::PackageManagerCommandFailure(
                        temp_dir.clone(),
                        format!(
                            "{pm_label} run build failed with status: {:?}\nError: {}",
                            output.status.code(),
                            String::from_utf8_lossy(&output.stderr)
                        ),
                    ));
                }
                printer.checkln(format!(
                    "'{pm_label} run build' succeeded in {temp_dir_display}"
                ));

                if final_output_dir.exists() {
                    for p in ["dist/index.d.ts", "dist/index.js", "src/index.ts"]
                        .iter()
                        .map(Path::new)
                    {
                        std::fs::copy(temp_dir.join(p), final_output_dir.join(p))?;
                    }
                    printer.checkln(format!("Client {name:?} updated successfully"));
                } else {
                    std::fs::create_dir_all(&final_output_dir)?;
                    std::fs::rename(&temp_dir, &final_output_dir)?;
                    printer.checkln(format!("Client {name:?} created successfully"));
                    let output = self.pkg_manager.install_silent(&final_output_dir)?;

                    if !output.status.success() {
                        return Err(Error::PackageManagerCommandFailure(
                            final_output_dir.clone(),
                            format!(
                                "{pm_label} install in final directory failed with status: {:?}\nError: {}",
                                output.status.code(),
                                String::from_utf8_lossy(&output.stderr)
                            ),
                        ));
                    }
                }
            }
            Ok::<(), Error>(())
        }
        .await
        .err()
        .map(|e| e.to_string());

        // Fire PostCodegen unconditionally so hook consumers see a consistent
        // lifecycle even when an inner step errored.
        extension::run_hook(
            &self.extensions,
            HookName::PostCodegen,
            &self.codegen_ctx(
                name,
                contract_id,
                wasm_hash,
                final_output_dir,
                src_template_path,
            ),
            printer,
        )
        .await;

        if let Some(msg) = codegen_failure {
            return Err(Error::CodegenStepFailed(name.to_string(), msg));
        }
        Ok(())
    }

    async fn handle_accounts(&self) -> Result<(), Error> {
        let printer = self.printer();
        let network = &self.network;
        let accounts = self.env.accounts.as_deref();
        let Some(accounts) = accounts else {
            return Err(Error::NeedAtLeastOneAccount);
        };

        let config = self.get_config_locator();
        let args = &self.global_args;
        // Never create keys for mainnet: a generated key would hold nothing
        // and nobody would have backed it up.
        if self.env.from_scaffold_yml && network.network_passphrase == network::passphrase::MAINNET
        {
            for account in accounts {
                if config.read_identity(&account.name).is_err() {
                    return Err(Error::MissingMainnetAccount(account.name.clone()));
                }
            }
            return Ok(());
        }
        for account in accounts {
            printer.infoln(format!("Creating keys for {:?}", account.name));
            // Use provided global args or create default

            let generate_cmd = cli::keys::generate::Cmd {
                name: account.name.clone().parse()?,
                fund: true,
                config_locator: config.clone(),
                network: to_args(network),
                seed: None,
                hd_path: None,
                as_secret: false,
                secure_store: false,
                overwrite: false,
            };

            match generate_cmd.run(args).await {
                Err(e) if e.to_string().contains("already exists") => {
                    printer.blankln(e);
                    // Check if account exists on chain
                    let rpc_client = soroban_rpc::Client::new(&network.rpc_url)?;

                    let public_key_cmd = cli::keys::public_key::Cmd {
                        name: Some(account.name.parse()?),
                        locator: config.clone(),
                        hd_path: None,
                        ledger: false,
                    };
                    let address = public_key_cmd.public_key().await?;

                    if (rpc_client.get_account(&address.to_string()).await).is_err() {
                        printer.infoln("Account not found on chain, funding...");
                        let fund_cmd = cli::keys::fund::Cmd {
                            network: to_args(network),
                            address: public_key_cmd,
                        };
                        fund_cmd.run(args).await?;
                    }
                }
                other_result => other_result?,
            }
        }
        Ok(())
    }

    fn maintain_user_ordering(
        package_names: &[String],
        contracts: Option<&IndexMap<Box<str>, env_toml::Contract>>,
    ) -> Vec<String> {
        contracts.map_or_else(
            || package_names.to_vec(),
            |contracts| {
                let mut reordered: Vec<String> = contracts
                    .keys()
                    .filter_map(|contract_name| {
                        package_names
                            .iter()
                            .find(|&name| name == contract_name.as_ref())
                            .cloned()
                    })
                    .collect();

                reordered.extend(
                    package_names
                        .iter()
                        .filter(|name| !contracts.contains_key(name.as_str()))
                        .cloned(),
                );

                reordered
            },
        )
    }

    /// Version 2: build exactly the contracts listed in `scaffold.yml`, in the
    /// order written. Crates that aren't listed are compiled but not deployed.
    /// Every contract is attempted; any failure fails the build afterwards.
    async fn handle_listed_contracts(&self, package_names: &[String]) -> Result<(), Error> {
        let printer = self.printer();
        let mut failed = Vec::new();
        let Some(contracts) = self.env.contracts.as_ref() else {
            return Ok(());
        };
        for (name, settings) in contracts {
            if let Some(source) = settings.types_only() {
                if !settings.client {
                    continue;
                }
                match self.generate_types_only(name, source).await {
                    Ok(()) => {}
                    Err(e) => {
                        printer.errorln(format!("Failed to generate client for: {name}: {e}"));
                        failed.push(name.to_string());
                    }
                }
                continue;
            }
            // Skipped when this build compiled a subset, e.g. `--package`.
            if settings
                .crate_name()
                .is_some_and(|c| !package_names.iter().any(|p| same_crate(p, c)))
            {
                continue;
            }
            if let Some(id) = &settings.id {
                // Checked before the up-to-date skip: a restarted local
                // network loses its asset contracts but keeps the client.
                if let Some(asset) = settings.deploy_asset()
                    && let Err(e) = self.ensure_asset_contract(name, asset, id).await
                {
                    printer.errorln(format!(
                        "Failed to deploy the asset contract for: {name}: {e}"
                    ));
                    failed.push(name.to_string());
                    continue;
                }
                // A referenced contract without a client has nothing to build.
                if !settings.client {
                    continue;
                }
                if self.client_has_contract_id(name, id) {
                    printer.checkln(format!("Client {name:?} is up to date"));
                    continue;
                }
            }
            match self
                .process_single_contract(name, settings.clone(), &self.network, self.scaffold_env)
                .await
            {
                Ok(()) if settings.client => {
                    printer.checkln(format!("Successfully generated client for: {name}"));
                }
                // Deployed for other contracts to use; the deploy step reported it.
                Ok(()) => {}
                Err(e) => {
                    printer.errorln(format!("Failed to generate client for: {name}: {e}"));
                    failed.push(name.to_string());
                }
            }
        }
        if failed.is_empty() {
            return Ok(());
        }
        // Export the clients that did succeed before failing the build.
        self.regenerate_clients_index()?;
        Err(Error::ContractsFailed(failed))
    }

    /// Whether the generated client for `name` already targets `contract_id`,
    /// so a referenced contract's client isn't regenerated on every build.
    fn client_has_contract_id(&self, name: &str, contract_id: &str) -> bool {
        let index = self
            .workspace_root
            .join(&self.project.clients_dir)
            .join(name)
            .join("src/index.ts");
        std::fs::read_to_string(index).is_ok_and(|s| binding_targets(&s, contract_id))
    }

    async fn handle_production_contracts(
        &self,
        contracts: &IndexMap<Box<str>, env_toml::Contract>,
    ) -> Result<(), Error> {
        for (name, contract) in contracts.iter().filter(|(_, settings)| settings.client) {
            if let Some(id) = &contract.id {
                if stellar_strkey::Contract::from_string(id).is_err() {
                    return Err(Error::InvalidContractID(id.clone()));
                }
                self.generate_contract_bindings(name, BindingSource::Contract(id), None, true)
                    .await?;
            } else {
                return Err(Error::MissingContractID(name.to_string()));
            }
        }
        Ok(())
    }

    async fn handle_contracts(&self, package_names: Vec<String>) -> Result<(), Error> {
        let printer = self.printer();
        // scaffold.yml lists every contract, including ones with no crate
        if self.env.from_scaffold_yml {
            return self.handle_listed_contracts(&package_names).await;
        }
        if package_names.is_empty() {
            return Ok(());
        }
        let contracts = self.env.contracts.as_ref();
        let network = &self.network;
        let env = self.stellar_scaffold_env();
        if matches!(env, ScaffoldEnv::Production | ScaffoldEnv::Staging) {
            if let Some(contracts) = contracts {
                self.handle_production_contracts(contracts).await?;
            }
            return Ok(());
        }

        self.validate_contract_names(contracts)?;

        let names = Self::maintain_user_ordering(&package_names, contracts);

        for name in names {
            let settings = contracts
                .and_then(|contracts| contracts.get(name.as_str()))
                .cloned()
                .unwrap_or_default();

            // Skip if client generation is disabled
            if !settings.client {
                continue;
            }

            match self
                .process_single_contract(&name, settings, network, env)
                .await
            {
                Ok(()) => {
                    printer.checkln(format!("Successfully generated client for: {name}"));
                }
                Err(e) => {
                    printer.errorln(format!("Failed to generate client for: {name}: {e}"));
                }
            }
        }

        Ok(())
    }

    /// The built Wasm for a contract. Version 2 contracts name their crate;
    /// Wasm files use the crate name with `-` replaced by `_`. A
    /// `from-network` contract's Wasm is fetched into `.scaffold/` instead.
    fn get_wasm_path(&self, name: &str) -> std::path::PathBuf {
        let contract = self.env.contracts.as_ref().and_then(|c| c.get(name));
        if contract.is_some_and(|c| c.from_network().is_some()) {
            return self
                .workspace_root
                .join(state::DIR)
                .join("from-network")
                .join(format!("{name}.wasm"));
        }
        let crate_name = contract
            .and_then(env_toml::Contract::crate_name)
            .map(|c| c.replace('-', "_"));
        let contract_name = crate_name.as_deref().unwrap_or(name);
        wasm_path(
            self.out_dir.as_deref(),
            &self.cargo_target_dir(),
            contract_name,
        )
    }

    /// Cargo's target directory, or where it would be at the project root.
    /// Only contracts built by cargo read Wasm from it.
    fn cargo_target_dir(&self) -> PathBuf {
        self.target_dir
            .clone()
            .unwrap_or_else(|| self.workspace_root.join("target"))
    }

    fn validate_contract_names(
        &self,
        contracts: Option<&IndexMap<Box<str>, env_toml::Contract>>,
    ) -> Result<(), Error> {
        let Some(contracts) = contracts else {
            return Ok(());
        };
        for (name, _) in contracts.iter().filter(|(_, settings)| settings.client) {
            let wasm_path = self.get_wasm_path(name);
            if !wasm_path.exists() {
                return Err(Error::BadContractName(name.to_string()));
            }
        }
        Ok(())
    }

    async fn process_single_contract(
        &self,
        name: &str,
        settings: env_toml::Contract,
        network: &network::Network,
        env: ScaffoldEnv,
    ) -> Result<(), Error> {
        let printer = self.printer();
        // Returns (contract_id, wasm_hash, needs_rebuild).
        // wasm_hash is None for pinned-ID contracts; needs_rebuild is always true for them.
        let (contract_id, wasm_hash, needs_rebuild) = if let Some(id) = &settings.id {
            let contract_id =
                Contract::from_string(id).map_err(|_| Error::InvalidContractID(id.clone()))?;
            (contract_id, None::<String>, true)
        } else {
            let wasm_path = self.wasm_to_deploy(name, &settings).await?;
            let new_hash = self.upload_contract_wasm(name, &wasm_path).await?;

            // Determine what deploy action is needed before firing any hooks.
            let decision = if let Some(existing_id) = self.recorded_contract(name) {
                let hash = self.get_contract_hash(&existing_id, network).await?;
                if let Some(current_hash) = hash {
                    if current_hash == new_hash {
                        printer.checkln(format!("Contract {name:?} is up to date"));
                        DeployDecision::Unchanged(existing_id)
                    } else {
                        match self
                            .try_upgrade_contract(
                                name,
                                existing_id,
                                &current_hash,
                                &new_hash,
                                network,
                                settings.signer(),
                            )
                            .await?
                        {
                            Some(upgraded_id) => DeployDecision::Upgraded(upgraded_id),
                            None => DeployDecision::Fresh,
                        }
                    }
                } else {
                    DeployDecision::Fresh
                }
            } else {
                DeployDecision::Fresh
            };

            extension::run_hook(
                &self.extensions,
                HookName::PreDeploy,
                &self.deploy_ctx(name, wasm_path.clone(), &new_hash, None, None),
                printer,
            )
            .await;

            let (contract_id, deploy_kind) = match decision {
                DeployDecision::Unchanged(id) => (id, DeployKind::Unchanged),
                DeployDecision::Upgraded(id) => (id, DeployKind::Upgraded),
                DeployDecision::Fresh => {
                    let id = self.deploy_contract(name, &new_hash, &settings).await?;
                    (id, DeployKind::Fresh)
                }
            };

            // Run after_deploy and record the deployment only when something changed on-chain.
            if deploy_kind != DeployKind::Unchanged {
                if let Some(resolved) = &settings.resolved {
                    self.run_after_deploy_methods(name, &contract_id, resolved)
                        .await?;
                } else if let Some(after_deploy) = settings.after_deploy.as_deref()
                    && (env == ScaffoldEnv::Development || env == ScaffoldEnv::Testing)
                {
                    printer.infoln(format!("Running after_deploy script for {name:?}"));
                    self.run_after_deploy_script(name, &contract_id, after_deploy)
                        .await?;
                }
                self.record_deployment(name, &contract_id)?;
            }

            extension::run_hook(
                &self.extensions,
                HookName::PostDeploy,
                &self.deploy_ctx(
                    name,
                    wasm_path,
                    &new_hash,
                    Some(format!("{contract_id}")),
                    Some(deploy_kind.clone()),
                ),
                printer,
            )
            .await;

            let needs_rebuild = deploy_kind != DeployKind::Unchanged
                || !self
                    .workspace_root
                    .join(&self.project.clients_dir)
                    .join(name)
                    .exists();
            (contract_id, Some(new_hash), needs_rebuild)
        };

        // Without a client, the contract is only deployed for other contracts to depend on.
        if settings.client {
            self.generate_contract_bindings(
                name,
                BindingSource::Contract(&contract_id.to_string()),
                wasm_hash.as_deref(),
                needs_rebuild,
            )
            .await?;
        }

        Ok(())
    }

    /// Generate a types-only client from `source`, unless the client on disk
    /// was already generated from the same Wasm.
    async fn generate_types_only(&self, name: &str, source: &TypesOnly) -> Result<(), Error> {
        let printer = self.printer();
        let file;
        let (binding, hash) = match source {
            TypesOnly::File(path) => {
                file = self.workspace_root.join(path);
                let wasm = std::fs::read(&file).map_err(|e| {
                    Error::TypesOnlySource(format!("could not read {}: {e}", file.display()))
                })?;
                (
                    BindingSource::Wasm(&file),
                    hex::encode(Sha256::digest(&wasm)),
                )
            }
            TypesOnly::Hash(hash) => (BindingSource::WasmHash(hash), hash.clone()),
        };
        let stamp = self
            .workspace_root
            .join(state::DIR)
            .join("types-only")
            .join(format!("{name}.hash"));
        let client_dir = self
            .workspace_root
            .join(&self.project.clients_dir)
            .join(name);
        if client_dir.exists() && std::fs::read_to_string(&stamp).is_ok_and(|s| s == hash) {
            printer.checkln(format!("Client {name:?} is up to date"));
            return Ok(());
        }
        self.generate_contract_bindings(name, binding, Some(&hash), true)
            .await?;
        if let Some(dir) = stamp.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&stamp, &hash)?;
        printer.checkln(format!(
            "Successfully generated types-only client for: {name}"
        ));
        Ok(())
    }

    /// Deploy `asset`'s Stellar Asset Contract (at `contract_id`) unless the
    /// network already has it.
    async fn ensure_asset_contract(
        &self,
        name: &str,
        asset: &str,
        contract_id: &str,
    ) -> Result<(), Error> {
        let id = Contract::from_string(contract_id)
            .map_err(|_| Error::InvalidContractID(contract_id.to_string()))?;
        match self
            .network
            .rpc_client()?
            .get_contract_instance(&id.0)
            .await
        {
            Ok(_) => return Ok(()),
            Err(soroban_rpc::Error::NotFound(..)) => {}
            Err(e) => return Err(e.into()),
        }
        let cmd = cli::contract::deploy::asset::Cmd {
            asset: asset
                .parse()
                .map_err(|e| Error::AssetDeploy(format!("`{asset}`: {e}")))?,
            config: self.config(),
            resources: stellar_cli::resources::Args::default(),
            alias: None,
            build_only: false,
        };
        cmd.execute(
            &cmd.config,
            self.global_args.quiet,
            self.global_args.no_cache,
        )
        .await
        .map_err(|e| Error::AssetDeploy(e.to_string()))?;
        self.printer().checkln(format!(
            "Deployed the Stellar Asset Contract for {name:?} ({asset})"
        ));
        Ok(())
    }

    /// The Wasm to deploy as `name`, fetched first for `from-network`
    /// contracts.
    async fn wasm_to_deploy(
        &self,
        name: &str,
        settings: &env_toml::Contract,
    ) -> Result<PathBuf, Error> {
        let wasm_path = self.get_wasm_path(name);
        if let Some(from) = settings.from_network() {
            self.fetch_from_network(name, from, &wasm_path).await?;
        }
        if !wasm_path.exists() {
            return Err(Error::BadContractName(name.to_string()));
        }
        Ok(wasm_path)
    }

    /// Copy the Wasm `from` names into `wasm_path`. Fetched on every build,
    /// so a changed source flows through the usual hash check and upgrade.
    async fn fetch_from_network(
        &self,
        name: &str,
        from: &FromNetwork,
        wasm_path: &Path,
    ) -> Result<(), Error> {
        let (contract_id, wasm_hash) = match &from.wasm {
            WasmRef::Contract(id) => {
                let id =
                    Contract::from_string(id).map_err(|_| Error::InvalidContractID(id.clone()))?;
                (
                    Some(stellar_cli::config::UnresolvedContract::Resolved(id)),
                    None,
                )
            }
            WasmRef::Hash(hash) => (None, Some(hash.clone())),
        };
        let network = to_args(&network::Network {
            rpc_url: from.network.rpc_url.clone(),
            rpc_headers: from.network.rpc_headers.clone(),
            network_passphrase: from.network.passphrase.clone(),
        });
        // `execute` reads the network from the config, not the command.
        let config = stellar_cli::config::Args {
            network: network.clone(),
            ..self.config()
        };
        let fetch_cmd = cli::contract::fetch::Cmd {
            contract_id,
            wasm_hash,
            out_file: None,
            locator: self.get_config_locator().clone(),
            network,
        };
        self.printer().infoln(format!(
            "Fetching the Wasm for {name:?} from network {:?}",
            from.network.name
        ));
        let wasm = fetch_cmd.execute(&config).await?;
        if let Some(dir) = wasm_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(wasm_path, wasm)?;
        Ok(())
    }

    async fn upload_contract_wasm(
        &self,
        _name: &str,
        wasm_path: &std::path::Path,
    ) -> Result<String, Error> {
        let cmd = cli::contract::upload::Cmd {
            config: self.config(),
            resources: stellar_cli::resources::Args::default(),
            auth_mode: stellar_cli::auth_mode::Args::default(),
            wasm: Some(wasm_path.to_path_buf()),
            ignore_checks: false,
            build_only: false,
            package: None,
            build_args: cli::contract::build::BuildArgs::default(),
        };
        let hash = cmd
            .execute(
                &cmd.config,
                self.global_args.quiet,
                self.global_args.no_cache,
            )
            .await?
            .into_result()
            .expect("no hash returned by 'contract upload'")
            .to_string();
        Ok(hash)
    }

    fn parse_script_line(line: &str) -> Result<(Option<String>, Vec<String>), Error> {
        let re = Regex::new(r"\$\((.*?)\)").expect("Invalid regex pattern");
        let (shell, flag) = if cfg!(windows) {
            ("cmd", "/C")
        } else {
            ("sh", "-c")
        };

        let resolved_line = Self::resolve_line(&re, line, shell, flag)?;
        let parts = split(&resolved_line)
            .ok_or_else(|| Error::ScriptParseFailure(resolved_line.clone()))?;

        let (source_account, command_parts): (Vec<_>, Vec<_>) = parts
            .into_iter()
            .partition(|part| part.starts_with("STELLAR_ACCOUNT="));

        let source = source_account.first().map(|account: &String| {
            account
                .strip_prefix("STELLAR_ACCOUNT=")
                .unwrap()
                .to_string()
        });

        Ok((source, command_parts))
    }

    async fn deploy_contract(
        &self,
        _name: &str,
        hash: &str,
        settings: &env_toml::Contract,
    ) -> Result<Contract, Error> {
        let mut deploy_args = vec![
            format!("--wasm-hash={hash}"),
            "--config-dir".to_string(),
            self.get_config_dir()?
                .to_str()
                .expect("we do not support non-utf8 paths")
                .to_string(),
        ];
        // The account that signs the deploy: a version 2 `signer`, or a
        // `STELLAR_ACCOUNT=` prefix in `constructor_args`; else the default.
        let (signer, constructor_args) = if let Some(resolved) = &settings.resolved {
            (resolved.signer.clone(), resolved.constructor_args.clone())
        } else if let Some(constructor_script) = &settings.constructor_args {
            Self::parse_script_line(constructor_script)?
        } else {
            (None, Vec::new())
        };
        let (config, source) = self.signing_as(signer.as_deref())?;
        deploy_args.extend(["--source-account".to_string(), source]);
        if !constructor_args.is_empty() {
            deploy_args.push("--".to_string());
            deploy_args.extend(constructor_args);
        }

        let deploy_arg_refs: Vec<&str> = deploy_args
            .iter()
            .map(std::string::String::as_str)
            .collect();
        let deploy_cmd = cli::contract::deploy::wasm::Cmd::parse_arg_vec(&deploy_arg_refs)?;
        let contract_id = deploy_cmd
            .execute(&config, self.global_args.quiet, self.global_args.no_cache)
            .await?
            .into_result()
            .expect("no contract id returned by 'contract deploy'");

        Ok(contract_id)
    }

    async fn try_upgrade_contract(
        &self,
        name: &str,
        existing_contract_id: Contract,
        existing_hash: &str,
        hash: &str,
        network: &network::Network,
        signer: Option<&str>,
    ) -> Result<Option<Contract>, Error> {
        let printer = self.printer();
        let existing_spec = fetch_contract_spec(existing_hash, network).await?;
        let spec_to_upgrade = fetch_contract_spec(hash, network).await?;
        let Some(legacy_upgradeable) = Self::is_legacy_upgradeable(&existing_spec) else {
            return Ok(None);
        };

        if Self::is_legacy_upgradeable(&spec_to_upgrade).is_none() {
            printer.warnln("New WASM is not upgradable. Contract will be redeployed instead of being upgraded.");
            return Ok(None);
        }

        let existing_contract_id_str = existing_contract_id.to_string();
        let (config, source) = self.signing_as(signer)?;
        let mut redeploy_args = vec![
            "--source",
            source.as_str(),
            "--id",
            existing_contract_id_str.as_str(),
            "--",
            "upgrade",
            "--new_wasm_hash",
            hash,
        ];
        let invoke_cmd = if legacy_upgradeable {
            let upgrade_operator = ArgParser::get_upgrade_args(name).map_err(UpgradeArgsError)?;
            redeploy_args.push("--operator");
            redeploy_args.push(&upgrade_operator);
            cli::contract::invoke::Cmd::parse_arg_vec(&redeploy_args)
        } else {
            cli::contract::invoke::Cmd::parse_arg_vec(&redeploy_args)
        }?;
        invoke_cmd
            .execute(&config, self.global_args.quiet, self.global_args.no_cache)
            .await?
            .into_result()
            .expect("no result returned by 'contract invoke'");

        Ok(Some(existing_contract_id))
    }

    /// Returns: none if not upgradable, Some(true) if legacy upgradeable, Some(false) if new upgradeable
    fn is_legacy_upgradeable(spec: &[ScSpecEntry]) -> Option<bool> {
        spec.iter()
            .filter_map(|x| if let FunctionV0(e) = x { Some(e) } else { None })
            .filter(|x| x.name.to_string() == "upgrade")
            .find(|x| {
                x.inputs
                    .iter()
                    .any(|y| matches!(y.type_, ScSpecTypeDef::BytesN(ScSpecTypeBytesN { n: 32 })))
            })
            .map(|x| x.inputs.iter().any(|y| y.type_ == ScSpecTypeDef::Address))
    }

    fn resolve_line(re: &Regex, line: &str, shell: &str, flag: &str) -> Result<String, Error> {
        let mut result = String::new();
        let mut last_match = 0;
        for cap in re.captures_iter(line) {
            let whole_match = cap.get(0).unwrap();
            result.push_str(&line[last_match..whole_match.start()]);
            let cmd = &cap[1];
            let output = Self::execute_subcommand(shell, flag, cmd)?;
            result.push_str(&output);
            last_match = whole_match.end();
        }
        result.push_str(&line[last_match..]);
        Ok(result)
    }

    fn execute_subcommand(shell: &str, flag: &str, cmd: &str) -> Result<String, Error> {
        match Command::new(shell).arg(flag).arg(cmd).output() {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

                if output.status.success() {
                    Ok(stdout)
                } else {
                    Err(Error::SubCommandExecutionFailure(cmd.to_string(), stderr))
                }
            }
            Err(e) => Err(Error::SubCommandExecutionFailure(
                cmd.to_string(),
                e.to_string(),
            )),
        }
    }

    /// Version 2 `after-deploy`: invoke each method, with no arguments, as the
    /// contract's signer.
    async fn run_after_deploy_methods(
        &self,
        name: &str,
        contract_id: &Contract,
        resolved: &env_toml::ResolvedDeploy,
    ) -> Result<(), Error> {
        if resolved.after_deploy.is_empty() {
            return Ok(());
        }
        let printer = self.printer();
        let (config, signer) = self.signing_as(resolved.signer.as_deref())?;
        let contract_id = contract_id.to_string();
        for method in &resolved.after_deploy {
            printer.infoln(format!("  ↳ Calling {method} on {name:?}"));
            let invoke_cmd = cli::contract::invoke::Cmd::parse_arg_vec(&[
                "--id",
                &contract_id,
                "--source-account",
                &signer,
                "--",
                method,
            ])?;
            invoke_cmd
                .execute(&config, self.global_args.quiet, self.global_args.no_cache)
                .await?;
        }
        printer.checkln(format!("After deploy calls for {name:?} completed"));
        Ok(())
    }

    async fn run_after_deploy_script(
        &self,
        name: &str,
        contract_id: &Contract,
        after_deploy_script: &str,
    ) -> Result<(), Error> {
        let printer = self.printer();
        let config_dir_path = self.get_config_dir()?;
        let config_dir = config_dir_path.to_str().unwrap();
        for line in after_deploy_script.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            let (source_account, command_parts) = Self::parse_script_line(line)?;
            let (config, signer) = self.signing_as(source_account.as_deref())?;

            let contract_id_arg = contract_id.to_string();
            let mut args = vec![
                "--id",
                &contract_id_arg,
                "--config-dir",
                config_dir,
                "--source-account",
                &signer,
                "--",
            ];
            args.extend(command_parts.iter().map(std::string::String::as_str));

            printer.infoln(format!(
                "  ↳ Executing: stellar contract invoke {}",
                args.join(" ")
            ));
            let invoke_cmd = cli::contract::invoke::Cmd::parse_arg_vec(&args)?;
            let result = invoke_cmd
                .execute(&config, self.global_args.quiet, self.global_args.no_cache)
                .await?;
            printer.infoln(format!("  ↳ Result: {result:?}"));
        }
        printer.checkln(format!(
            "After deploy script for {name:?} completed successfully"
        ));
        Ok(())
    }
}

impl ClientsArgs {
    fn printer(&self) -> Print {
        Print::new(self.global_args.as_ref().is_some_and(|args| args.quiet))
    }

    pub fn builder(&self) -> Result<Builder, Error> {
        let workspace_root = self
            .workspace_root
            .as_ref()
            .expect("workspace_root must be set before running");
        let global_args = self.global_args.clone().unwrap_or_default();

        // A version 2 plan is already the resolved environment; `env` only
        // selects among environments.toml environments.
        let env = self.env.unwrap_or(ScaffoldEnv::Development);
        let current_env = if let Some(plan) = &self.plan {
            plan.clone()
        } else if let Some(current_env) = env_toml::Environment::get(workspace_root, &env)? {
            current_env
        } else {
            return Err(Error::MissingWorkspace);
        };

        let network = to_network(&global_args, current_env.network.clone())?;
        self.printer()
            .infoln(format!("Using network at {}\n", network.rpc_url));
        let accounts = current_env.accounts.clone().unwrap_or_default();
        let default_account_candidates = accounts
            .iter()
            .filter(|&account| account.default)
            .map(|account| account.name.clone())
            .collect::<Vec<_>>();

        let source_account = match (default_account_candidates.as_slice(), accounts.as_slice()) {
            // Generating clients for contracts that are already deployed signs
            // nothing, so a version 2 network may list no accounts.
            ([], [])
                if current_env.from_scaffold_yml
                    && current_env.workspace_contracts().is_empty() =>
            {
                UnresolvedMuxedAccount::default()
            }
            ([], []) => return Err(Error::NeedAtLeastOneAccount),
            ([], [env_toml::Account { name, .. }, ..]) => name.parse()?,
            ([candidate], _) => candidate.parse()?,
            _ => return Err(Error::OnlyOneDefaultAccount(default_account_candidates)),
        };

        let pkg_manager_spec = PackageManagerSpec::for_project(workspace_root);

        let project = crate::config::project(workspace_root);

        let builder = Builder::new(
            global_args,
            network,
            source_account,
            workspace_root.clone(),
            self.target_dir.clone(),
            env,
            self.out_dir.clone(),
            current_env,
            pkg_manager_spec.kind,
            self.extensions.clone(),
            self.compile_ctx.clone(),
            project,
        );
        Ok(builder)
    }

    pub async fn run(&self, package_names: Vec<String>) -> Result<(), Error> {
        let builder = match self.builder() {
            Ok(builder) => builder,
            Err(Error::MissingWorkspace) => {
                return Ok(());
            }
            Err(e) => {
                return Err(e);
            }
        };
        builder.handle_accounts().await?;
        builder.handle_contracts(package_names).await?;
        // Regenerate the flattened Clients index from whatever Bindings are now
        // present, so it reflects the full set of contracts (and honors
        // per-contract `client = false`) after every build, including watch.
        builder.regenerate_clients_index()?;
        Ok(())
    }
}

/// Whether an alias currently pointing at `existing` belongs to Scaffold and
/// may be pointed at `new`: it's unset, already `new`, or still the contract
/// this checkout recorded before (`previous`).
fn alias_is_ours(existing: Option<&str>, new: &str, previous: Option<&str>) -> bool {
    existing.is_none_or(|existing| existing == new || Some(existing) == previous)
}

/// Whether generated binding source is bound to `contract_id`. Matches the
/// `contractId: "C…"` field the bindings generator writes, not the address
/// appearing anywhere in the file.
fn binding_targets(source: &str, contract_id: &str) -> bool {
    source.contains(&format!("contractId: \"{contract_id}\""))
}

/// Render the flattened Clients `index.ts` from `(binding name, contract ID)`
/// pairs in export order. Each Binding package is imported by relative paths so
/// the file works from any `clients_dir`, and network values are written as
/// JSON string literals so any passphrase or URL is escaped.
/// What a Binding package is generated from.
#[derive(Clone, Copy)]
enum BindingSource<'a> {
    /// A deployed contract, by `C…` address.
    Contract(&'a str),
    /// A local `.wasm` file, for a types-only client.
    Wasm(&'a Path),
    /// A Wasm installed on the network, for a types-only client.
    WasmHash(&'a str),
}

/// `clients` pairs each Binding package with its contract ID, or `None` for
/// a types-only client, whose class is exported for the app to bind itself.
fn render_clients_index(
    clients: &[(String, Option<String>)],
    passphrase: &str,
    rpc_url: &str,
    allow_http: bool,
) -> String {
    let mut imports = String::new();
    let mut exports = String::new();
    for (name, contract_id) in clients {
        let pascal = to_pascal_case(name);
        let Some(contract_id) = contract_id else {
            let _ = writeln!(
                imports,
                "export {{ Client as {pascal} }} from \"./{name}/dist/index.js\""
            );
            continue;
        };
        let camel = to_camel_case(name);
        // Writing to String is infallible.
        let _ = writeln!(
            imports,
            "import {{ Client as {pascal} }} from \"./{name}/dist/index.js\""
        );
        let _ = write!(
            exports,
            "\nexport const {camel} = new {pascal}({{\n\t...options,\n\tcontractId: \"{contract_id}\",\n}})\n"
        );
    }

    // Serializing a string to JSON can't fail.
    let passphrase = serde_json::to_string(passphrase).expect("string serializes");
    let rpc_url = serde_json::to_string(rpc_url).expect("string serializes");

    format!(
        "// AUTO-GENERATED by `stellar scaffold` - DO NOT EDIT.\n\
         // Regenerated on every build/redeploy from your deployed contracts.\n\
         // To customize a client, import it into your own code instead.\n\n\
         {imports}\n\
         export const options = {{\n\tnetworkPassphrase: {passphrase},\n\trpcUrl: {rpc_url},\n\tallowHttp: {allow_http},\n\tpublicKey: undefined,\n}}\n\
         {exports}"
    )
}

/// `snake_case` or `kebab-case` contract/package name → `PascalCase`, used
/// as the imported binding `Client` alias (e.g. `guess_the_number` →
/// `GuessTheNumber`).
fn to_pascal_case(name: &str) -> String {
    name.split(['_', '-'])
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            let mut chars = segment.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().collect::<String>() + chars.as_str()
            })
        })
        .collect()
}

/// `snake_case` contract/package name → `camelCase`, used as the exported
/// Client const name (e.g. `guess_the_number` → `guessTheNumber`).
fn to_camel_case(name: &str) -> String {
    let pascal = to_pascal_case(name);
    let mut chars = pascal.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().collect::<String>() + chars.as_str()
    })
}

/// Where `build` left `contract_name`'s Wasm: in `out_dir` when given, else
/// in Scaffold's Wasm directory inside cargo's `target_dir`.
fn wasm_path(out_dir: Option<&Path>, target_dir: &Path, contract_name: &str) -> PathBuf {
    match out_dir {
        Some(out_dir) => out_dir.join(format!("{contract_name}.wasm")),
        None => stellar_build::stellar_wasm_out_file(target_dir, contract_name),
    }
}

/// Scratch directory where `name`'s bindings are generated and built before
/// replacing the real client. Kept in cargo's `target_dir` with other build
/// output, whatever `clients-dir` is; without cargo, in Scaffold's own
/// git-ignored directory at `root`.
fn bindings_scratch_dir(target_dir: Option<&Path>, root: &Path, name: &str) -> PathBuf {
    match target_dir {
        Some(target_dir) => target_dir.join("stellar-scaffold").join("clients"),
        None => root.join(crate::state::DIR).join("clients"),
    }
    .join(name)
}

fn to_network(
    global: &stellar_cli::commands::global::Args,
    Network {
        name,
        rpc_url,
        network_passphrase,
        rpc_headers,
        ..
    }: env_toml::Network,
) -> Result<network::Network, network::Error> {
    network::Args {
        network: name,
        rpc_url,
        network_passphrase,
        rpc_headers: rpc_headers
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect(),
    }
    .get(&global.locator)
}

fn to_args(
    network::Network {
        rpc_url,
        rpc_headers,
        network_passphrase,
    }: &network::Network,
) -> network::Args {
    network::Args {
        network: None,
        network_passphrase: Some(network_passphrase.clone()),
        rpc_headers: rpc_headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect(),
        rpc_url: Some(rpc_url.clone()),
    }
}

async fn fetch_contract_spec(
    wasm_hash: &str,
    network: &network::Network,
) -> Result<Vec<ScSpecEntry>, Error> {
    let fetched = fetch(
        &FetchArgs {
            wasm_hash: Some(wasm_hash.to_string()),
            network: to_args(network),
            ..Default::default()
        },
        // Quiets the output of the fetch command
        &Print::new(true),
    )
    .await?;

    match fetched.contract {
        contract_spec::Contract::Wasm { wasm_bytes } => Ok(Spec::new(&wasm_bytes)?.spec),
        contract_spec::Contract::StellarAssetContract => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ClientsArgs, Error, alias_is_ours, binding_targets, bindings_scratch_dir,
        render_clients_index, to_camel_case, to_pascal_case, wasm_path,
    };
    use crate::commands::build::env_toml::{self, Environment, ResolvedDeploy};
    use clap::Parser;
    use std::path::Path;
    use stellar_cli::config::network::passphrase;

    /// A version 2 plan for testnet with no accounts and one contract,
    /// either built from a crate or referenced by its ID.
    fn plan_without_accounts(workspace: bool) -> Environment {
        let contract = env_toml::Contract {
            id: (!workspace)
                .then(|| "CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC".into()),
            resolved: Some(ResolvedDeploy {
                crate_name: workspace.then(|| "hello".into()),
                ..ResolvedDeploy::default()
            }),
            ..env_toml::Contract::default()
        };
        Environment {
            accounts: Some(vec![]),
            network: env_toml::Network {
                name: Some("testnet".into()),
                rpc_url: Some("https://soroban-testnet.stellar.org".into()),
                network_passphrase: Some(passphrase::TESTNET.into()),
                rpc_headers: None,
                run_locally: false,
                allow_http: None,
            },
            contracts: Some([("hello".into(), contract)].into_iter().collect()),
            extensions: vec![],
            from_scaffold_yml: true,
        }
    }

    fn builder_for(plan: Environment) -> Result<super::Builder, Error> {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: ClientsArgs,
        }
        let dir = tempfile::tempdir().unwrap();
        let mut args = Wrapper::parse_from(["build"]).args;
        args.workspace_root = Some(dir.path().to_path_buf());
        args.plan = Some(plan);
        args.builder()
    }

    #[test]
    fn referenced_contracts_need_no_account() {
        assert!(builder_for(plan_without_accounts(false)).is_ok());
    }

    #[test]
    fn workspace_contracts_need_an_account() {
        assert!(matches!(
            builder_for(plan_without_accounts(true)),
            Err(Error::NeedAtLeastOneAccount)
        ));
    }

    #[test]
    fn scaffold_only_moves_aliases_it_owns() {
        // free, or already pointing at the new deployment
        assert!(alias_is_ours(None, "C2", None));
        assert!(alias_is_ours(Some("C2"), "C2", None));
        // still this checkout's previous deployment, e.g. after a redeploy
        assert!(alias_is_ours(Some("C1"), "C2", Some("C1")));
        // made by hand, or by another checkout with the same directory name
        assert!(!alias_is_ours(Some("C9"), "C2", None));
        assert!(!alias_is_ours(Some("C9"), "C2", Some("C1")));
    }

    #[test]
    fn binding_target_matches_the_contract_id_field() {
        let id = "CBXH2G4SOWFSN5HUUJHKG34MZKMPQNL3QGZEBJLMEDINSZYJ5V3P64LH";
        let source = format!("  local: {{\n    contractId: \"{id}\",\n  }}");
        assert!(binding_targets(&source, id));
        assert!(!binding_targets(&format!("// see {id}"), id));
        assert!(!binding_targets(
            &source,
            "CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC"
        ));
    }

    #[test]
    fn export_names_handle_snake_and_kebab_case() {
        assert_eq!(to_pascal_case("guess_the_number"), "GuessTheNumber");
        assert_eq!(to_pascal_case("my-token"), "MyToken");
        assert_eq!(to_camel_case("my-token"), "myToken");
        assert_eq!(
            to_camel_case("nft_enumerable-example"),
            "nftEnumerableExample"
        );
    }

    #[test]
    fn clients_index_imports_bindings_relatively() {
        let clients = [("guess_the_number".to_string(), Some("CABC".to_string()))];
        let index =
            render_clients_index(&clients, passphrase::TESTNET, "https://rpc.example", false);
        assert!(index.contains(
            "import { Client as GuessTheNumber } from \"./guess_the_number/dist/index.js\""
        ));
        assert!(index.contains("export const guessTheNumber = new GuessTheNumber({"));
        assert!(index.contains("contractId: \"CABC\""));
        assert!(!index.contains("@stellar-scaffold/app-lib"));
    }

    #[test]
    fn types_only_clients_export_their_class() {
        let clients = [("hello".to_string(), None)];
        let index =
            render_clients_index(&clients, passphrase::TESTNET, "https://rpc.example", false);
        assert!(
            index.contains("export { Client as Hello } from \"./hello/dist/index.js\""),
            "{index}"
        );
        assert!(!index.contains("export const hello"), "{index}");
    }

    #[test]
    fn clients_index_writes_escaped_network_values() {
        let index = render_clients_index(&[], "Say \"hi\"", "http://localhost:8000/rpc", true);
        assert!(index.contains(r#"networkPassphrase: "Say \"hi\"","#));
        assert!(index.contains(r#"rpcUrl: "http://localhost:8000/rpc","#));
        assert!(index.contains("allowHttp: true,"));
    }

    #[test]
    fn wasm_comes_from_cargos_target_dir_unless_out_dir_is_set() {
        let target = Path::new("/elsewhere/rust/target");
        assert_eq!(
            wasm_path(None, target, "counter"),
            stellar_build::stellar_wasm_out_file(target, "counter")
        );
        assert_eq!(
            wasm_path(Some(Path::new("/out")), target, "counter"),
            Path::new("/out/counter.wasm")
        );
    }

    #[test]
    fn bindings_are_generated_inside_the_target_dir() {
        let (root, target) = (Path::new("/web"), Path::new("/elsewhere/rust/target"));
        let scratch = bindings_scratch_dir(Some(target), root, "counter");
        assert!(scratch.starts_with(target), "{}", scratch.display());
        assert!(scratch.ends_with("counter"));
    }

    #[test]
    fn without_cargo_bindings_are_generated_in_scaffolds_own_dir() {
        let root = Path::new("/web");
        assert_eq!(
            bindings_scratch_dir(None, root, "counter"),
            root.join(crate::state::DIR).join("clients/counter")
        );
    }
}
