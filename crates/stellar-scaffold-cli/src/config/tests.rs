//! End-to-end tests through [`super::load`] and [`super::resolved_view`].

use std::path::{Path, PathBuf};

use clap::{CommandFactory, Parser};

use super::{
    Code, Format, Loaded, VersionError, Workspace, WorkspaceArgs, find_root, load, project,
    resolved_view,
};

const CONTRACT: &str = "CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC";

fn load_str(yaml: &str, selected: Option<&str>) -> (tempfile::TempDir, Loaded) {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join(super::CONFIG_FILE), yaml).unwrap();
    let crates = vec![(
        "fungible_token".to_string(),
        dir.path().join("contracts/fungible_token"),
    )];
    let mut loaded = load(dir.path(), Some(&crates));
    if let Some(network) = selected {
        loaded.require_network(network);
    }
    (dir, loaded)
}

fn codes(loaded: &Loaded) -> Vec<Code> {
    loaded.diagnostics.iter().map(|d| d.code).collect()
}

fn show(yaml: &str, network: &str, env: &dyn Fn(&str) -> Option<String>) -> serde_json::Value {
    let (_dir, loaded) = load_str(yaml, None);
    assert!(!loaded.has_errors(), "{}", loaded.render());
    resolved_view(loaded.config.as_ref().unwrap(), network, env).unwrap()
}

fn no_env(_: &str) -> Option<String> {
    None
}

#[test]
fn full_example_is_clean() {
    let yaml = format!(
        r#"version: 2
project:
  contracts-dir: contracts
extensions:
  reporter: {{ warn-size-kb: 128 }}
networks:
  local:
    accounts: [me, admin]
    default-account: admin
  testnet:
    accounts: [deployer]
  preview:
    extends: testnet
    accounts: [ci]
    allow-deploy: true
contracts:
  token:
    type: workspace
    source: fungible_token
    args: {{ owner: "${{account.admin}}" }}
    networks:
      local: {{}}
      preview:
        args: {{ owner: "${{account.ci}}" }}
      testnet:
        type: contract
        source: {CONTRACT}
"#
    );
    let (_dir, loaded) = load_str(&yaml, Some("local"));
    assert!(loaded.diagnostics.is_empty(), "{}", loaded.render());
}

#[test]
fn version_1_is_reported_once() {
    let (_dir, loaded) = load_str("version: 1\nconfig:\n  contracts_dir: contracts\n", None);
    assert_eq!(codes(&loaded), vec![Code::SchemaVersion]);
    assert!(loaded.config.is_none());
}

#[test]
fn unknown_keys_suggest_the_kebab_case_name() {
    let (_dir, loaded) = load_str(
        "version: 2\nnetworks:\n  local:\n    rpc_url: http://x\n",
        None,
    );
    let d = &loaded.diagnostics[0];
    assert_eq!(d.code, Code::UnknownKey);
    assert_eq!(d.help.as_deref(), Some("did you mean `rpc-url`?"));
}

#[test]
fn extends_inherits_builtin_defaults_and_policy() {
    let yaml = "version: 2\nnetworks:\n  testnet: {}\n  preview:\n    extends: testnet\n";
    let view = show(yaml, "preview", &no_env);
    let net = &view["network"];
    assert_eq!(net["rpc-url"], "https://soroban-testnet.stellar.org");
    assert_eq!(net["allow-deploy"], false);
    assert_eq!(net["extends"][0], "testnet");
}

#[test]
fn client_defaults_to_true_and_can_be_disabled() {
    let yaml = "version: 2\nnetworks:\n  local: {}\ncontracts:\n  on:\n    type: contract\n    source: CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC\n    networks: { local: }\n  off:\n    type: contract\n    source: CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC\n    client: false\n    networks: { local: }\n";
    let view = show(yaml, "local", &no_env);
    assert_eq!(view["contracts"]["on"]["client"], true);
    assert_eq!(view["contracts"]["off"]["client"], false);
}

#[test]
fn client_per_network_is_an_error() {
    let yaml = "version: 2\nnetworks:\n  local: {}\ncontracts:\n  c:\n    type: contract\n    source: CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC\n    networks:\n      local:\n        client: false\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert!(loaded.has_errors());
    assert!(codes(&loaded).contains(&Code::UnknownKey));
}

#[test]
fn package_manager_must_be_known() {
    let (_dir, ok) = load_str("version: 2\nproject:\n  package-manager: pnpm\n", None);
    assert!(!ok.has_errors(), "{}", ok.render());
    let (_dir, bad) = load_str("version: 2\nproject:\n  package-manager: cargo\n", None);
    assert!(bad.has_errors());
}

#[test]
fn package_manager_may_pin_a_version() {
    let (_dir, ok) = load_str(
        "version: 2\nproject:\n  package-manager: pnpm@9.6.0\n",
        None,
    );
    assert!(!ok.has_errors(), "{}", ok.render());
    let (_dir, bad) = load_str("version: 2\nproject:\n  package-manager: pnpm@\n", None);
    assert!(bad.has_errors());
}

#[test]
fn allow_http_defaults_to_local_only() {
    let yaml = "version: 2\nnetworks:\n  local: {}\n  testnet: {}\n";
    assert_eq!(show(yaml, "local", &no_env)["network"]["allow-http"], true);
    assert_eq!(
        show(yaml, "testnet", &no_env)["network"]["allow-http"],
        false
    );
}

#[test]
fn allow_http_is_recomputed_for_a_public_child() {
    let yaml = "version: 2\nnetworks:\n  local: {}\n  remote:\n    extends: local\n    rpc-url: https://rpc.example\n    network-passphrase: Test SDF Network ; September 2015\n";
    assert_eq!(
        show(yaml, "remote", &no_env)["network"]["allow-http"],
        false
    );
}

#[test]
fn allow_http_on_public_network_warns() {
    let yaml = "version: 2\nnetworks:\n  testnet:\n    allow-http: true\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert_eq!(codes(&loaded), vec![Code::AllowHttpOnPublic]);
    assert!(!loaded.has_errors());
}

#[test]
fn derived_defaults_follow_the_childs_passphrase() {
    // Inheriting `local`'s derived start-container/allow-deploy would be
    // wrong once the child points at mainnet.
    let yaml = "version: 2\nnetworks:\n  local: {}\n  fork:\n    extends: local\n    rpc-url: https://rpc.example\n    network-passphrase: Public Global Stellar Network ; September 2015\n";
    let view = show(yaml, "fork", &no_env);
    assert_eq!(view["network"]["start-container"], false);
    assert_eq!(view["network"]["allow-deploy"], false);
}

#[test]
fn replacing_accounts_orphans_inherited_default_account() {
    let yaml = "version: 2\nnetworks:\n  local:\n    accounts: [me, admin]\n    default-account: admin\n  other:\n    extends: local\n    accounts: [ci, bot]\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert_eq!(codes(&loaded), vec![Code::DefaultAccount]);
    assert!(loaded.diagnostics[0].message.contains("inherited"));
}

#[test]
fn default_account_falls_back_to_first() {
    let yaml = "version: 2\nnetworks:\n  local:\n    accounts: [me, admin]\n";
    let view = show(yaml, "local", &no_env);
    assert_eq!(view["network"]["default-account"], "me");
}

#[test]
fn extends_cycles_and_depth() {
    let cycle = "version: 2\nnetworks:\n  a: { extends: b }\n  b: { extends: a }\n";
    let (_dir, loaded) = load_str(cycle, None);
    assert_eq!(codes(&loaded), vec![Code::ExtendsChain]);

    let deep = "version: 2\nnetworks:\n  a: { extends: b }\n  b: { extends: c }\n  c: { extends: d }\n  d: { extends: local }\n  local: {}\n";
    let (_dir, loaded) = load_str(deep, None);
    assert_eq!(codes(&loaded), vec![Code::ExtendsChain]);

    let ok = "version: 2\nnetworks:\n  a: { extends: b }\n  b: { extends: c }\n  c: { extends: local }\n  local: {}\n";
    let (_dir, loaded) = load_str(ok, None);
    assert!(loaded.diagnostics.is_empty(), "{}", loaded.render());
}

#[test]
fn extends_requires_a_declared_network() {
    let yaml = "version: 2\nnetworks:\n  preview: { extends: testnet }\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert_eq!(codes(&loaded), vec![Code::UnknownNetwork]);
    assert_eq!(
        loaded.diagnostics[0].help.as_deref(),
        Some("add `testnet: {}` under `networks:`")
    );
}

#[test]
fn inherited_deploy_keys_are_ignored_where_nothing_deploys() {
    let yaml = format!(
        "version: 2\nnetworks:\n  local: {{ accounts: [me] }}\n  mainnet: {{ rpc-url: https://x }}\ncontracts:\n  c:\n    type: workspace\n    source: fungible_token\n    after-deploy: [init]\n    networks:\n      local: {{}}\n      mainnet: {{ type: contract, source: {CONTRACT} }}\n"
    );
    let view = show(&yaml, "mainnet", &no_env);
    let c = &view["contracts"]["c"];
    assert_eq!(c["deploy"], false);
    assert!(c.get("after-deploy").is_none());
}

#[test]
fn deploy_keys_on_a_non_deploying_entry_are_errors() {
    let yaml = format!(
        "version: 2\nnetworks:\n  mainnet: {{ rpc-url: https://x }}\ncontracts:\n  c:\n    networks:\n      mainnet: {{ type: contract, source: {CONTRACT}, after-deploy: [init] }}\n"
    );
    let (_dir, loaded) = load_str(&yaml, None);
    assert_eq!(codes(&loaded), vec![Code::DeployKeyNotAllowed]);
}

#[test]
fn workspace_contract_on_public_network_is_an_error() {
    let yaml = "version: 2\nnetworks:\n  testnet: { accounts: [me] }\ncontracts:\n  c:\n    type: workspace\n    source: fungible_token\n    networks: { testnet: }\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert_eq!(codes(&loaded), vec![Code::DeployNotAllowed]);
}

#[test]
fn registry_sources_on_a_network_without_a_registry_are_errors() {
    for (ty, source) in [("registry", "hello"), ("wasm-registry", "hello@1.0.0")] {
        let yaml = format!(
            "version: 2\nnetworks:\n  local: {{}}\n  testnet: {{}}\ncontracts:\n  c:\n    type: {ty}\n    source: {source}\n    networks: {{ local:, testnet: }}\n"
        );
        let (_dir, loaded) = load_str(&yaml, None);
        assert_eq!(codes(&loaded), vec![Code::NoRegistry], "{ty}");
        let d = &loaded.diagnostics[0];
        assert!(d.is_error());
        assert!(d.message.contains("`local`"), "{}", d.message);
    }
}

#[test]
fn futurenet_has_no_registry() {
    let yaml = "version: 2\nnetworks:\n  futurenet: {}\ncontracts:\n  c:\n    type: registry\n    source: hello\n    networks: { futurenet: }\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert_eq!(codes(&loaded), vec![Code::NoRegistry]);
}

#[test]
fn registry_source_overridden_on_a_network_without_a_registry_is_clean() {
    let yaml = format!(
        "version: 2\nnetworks:\n  local: {{}}\n  testnet: {{}}\ncontracts:\n  c:\n    type: registry\n    source: hello\n    networks:\n      testnet:\n      local: {{ type: contract, source: {CONTRACT} }}\n"
    );
    let (_dir, loaded) = load_str(&yaml, None);
    assert!(loaded.diagnostics.is_empty(), "{}", loaded.render());
}

#[test]
fn registry_source_from_another_network_needs_no_local_registry() {
    let yaml = "version: 2\nnetworks:\n  local: { accounts: [me] }\n  testnet: {}\ncontracts:\n  c:\n    type: registry\n    source: hello\n    networks:\n      testnet:\n      local: { from-network: testnet }\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert!(loaded.diagnostics.is_empty(), "{}", loaded.render());
}

#[test]
fn registry_check_skips_passphrases_set_from_the_environment() {
    let yaml = "version: 2\nnetworks:\n  custom: { rpc-url: https://x, network-passphrase: \"${env.PASSPHRASE}\" }\ncontracts:\n  c:\n    type: registry\n    source: hello\n    networks: { custom: }\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert!(
        !codes(&loaded).contains(&Code::NoRegistry),
        "{}",
        loaded.render()
    );
}

#[test]
fn contracts_may_omit_the_selected_network() {
    let yaml = "version: 2\nnetworks:\n  local: { accounts: [me] }\n  testnet: {}\ncontracts:\n  c:\n    type: workspace\n    source: fungible_token\n    networks: { local: }\n";
    let (_dir, loaded) = load_str(yaml, Some("testnet"));
    assert!(loaded.diagnostics.is_empty());
}

#[test]
fn args_merge_and_interpolate() {
    let yaml = "version: 2\nnetworks:\n  local: { accounts: [me] }\ncontracts:\n  c:\n    type: workspace\n    source: fungible_token\n    args: { a: 1, b: \"${env.B:-dflt}\" }\n    networks:\n      local:\n        args: { c: \"${network.name}\", n: 170141183460469231731687303715884105727 }\n";
    let view = show(yaml, "local", &no_env);
    let args = &view["contracts"]["c"]["args"];
    assert_eq!(args["a"], 1);
    assert_eq!(args["b"], "dflt");
    assert_eq!(args["c"], "local");
    assert_eq!(args["n"], "170141183460469231731687303715884105727");
}

#[test]
fn missing_env_fails_show_but_not_check() {
    let yaml =
        "version: 2\nnetworks:\n  local:\n    rpc-headers: { Authorization: \"${env.TOKEN}\" }\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert!(loaded.diagnostics.is_empty());
    let err = resolved_view(loaded.config.as_ref().unwrap(), "local", &no_env).unwrap_err();
    assert_eq!(err[0].code, Code::Interpolation);
    let token = |n: &str| (n == "TOKEN").then(|| "t".to_string());
    let view = resolved_view(loaded.config.as_ref().unwrap(), "local", &token).unwrap();
    assert_eq!(view["network"]["rpc-headers"]["Authorization"], "t");
}

#[test]
fn crate_names_match_across_dash_and_underscore() {
    let yaml = "version: 2\nnetworks:\n  local: { accounts: [me] }\ncontracts:\n  c:\n    type: workspace\n    source: fungible-token\n    networks: { local: }\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert!(loaded.diagnostics.is_empty(), "{}", loaded.render());
}

#[test]
fn crate_check_is_scoped_to_contracts_dir() {
    let yaml = "version: 2\nproject: { contracts-dir: elsewhere }\nnetworks:\n  local: { accounts: [me] }\ncontracts:\n  c:\n    type: workspace\n    source: fungible_token\n    networks: { local: }\n";
    let (_dir, loaded) = load_str(yaml, None);
    assert_eq!(codes(&loaded), vec![Code::CrateNotFound]);
}

#[test]
fn missing_file_is_a_single_error() {
    let dir = tempfile::TempDir::new().unwrap();
    let loaded = load(dir.path(), Some(&Vec::<(String, PathBuf)>::new()));
    assert_eq!(codes(&loaded), vec![Code::SchemaVersion]);
}

#[test]
fn workspace_holds_its_loaded_config() {
    let dir = write_config("version: 2\nnetworks:\n  preview: { extends: testnet }\n");
    let ws = Workspace::at(dir.path(), None);
    assert_eq!(codes(&ws.loaded), vec![Code::UnknownNetwork]);
    assert!(ws.loaded.config.is_some());
}

#[test]
fn require_network_reports_only_an_undeclared_network() {
    let required = |network: &str| {
        let (_dir, mut loaded) = load_str("version: 2\nnetworks:\n  local: {}\n", None);
        loaded.require_network(network);
        loaded.diagnostics
    };
    assert!(required("local").is_empty());
    let missing = required("testnet");
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].code, Code::UnknownNetwork);
    assert_eq!(
        missing[0].help.as_deref(),
        Some("add `testnet: {}` under `networks:`")
    );
    assert_eq!(
        required("locl")[0].help.as_deref(),
        Some("did you mean `local`?")
    );
}

#[test]
fn require_network_is_a_no_op_without_a_config() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut loaded = load(dir.path(), None);
    let before = codes(&loaded);
    loaded.require_network("testnet");
    assert_eq!(codes(&loaded), before);
}

#[test]
fn extensions_come_from_either_format() {
    use crate::commands::build::clients::ScaffoldEnv;
    let names = |ws: &Workspace| -> Vec<String> {
        let entries = ws.extensions(&ScaffoldEnv::Development).unwrap();
        entries.into_iter().map(|e| e.name).collect()
    };

    let v2 = write_config(
        "version: 2\nnetworks:\n  local: {}\nextensions:\n  reporter:\n  indexer: { storage: sqlite }\n",
    );
    let ws = Workspace::at(v2.path(), None);
    assert_eq!(names(&ws), vec!["reporter", "indexer"]);
    let entries = ws.extensions(&ScaffoldEnv::Development).unwrap();
    assert_eq!(
        entries[1].config,
        Some(serde_json::json!({ "storage": "sqlite" }))
    );

    let legacy = tempfile::TempDir::new().unwrap();
    std::fs::write(
        legacy.path().join("environments.toml"),
        "[development]\nnetwork = { name = \"local\" }\nextensions = [\"reporter\"]\n",
    )
    .unwrap();
    assert_eq!(names(&Workspace::at(legacy.path(), None)), vec!["reporter"]);

    let none = tempfile::TempDir::new().unwrap();
    assert!(names(&Workspace::at(none.path(), None)).is_empty());
}

#[test]
fn without_cargo_only_workspace_contracts_warn() {
    let unavailable = |yaml: &str| {
        let dir = write_config(yaml);
        codes(&load(dir.path(), None)).contains(&Code::WorkspaceUnavailable)
    };
    let head = "version: 2\nnetworks:\n  local: {}\ncontracts:\n";
    assert!(!unavailable("version: 2\n"));
    assert!(!unavailable(&format!(
        "{head}  xlm:\n    type: asset\n    source: native\n"
    )));
    assert!(unavailable(&format!(
        "{head}  c:\n    type: workspace\n    source: counter\n"
    )));
    assert!(unavailable(&format!(
        "{head}  c:\n    networks:\n      local: {{ type: workspace, source: counter }}\n"
    )));
}

fn write_config(yaml: &str) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join(super::CONFIG_FILE), yaml).unwrap();
    dir
}

#[test]
fn workspace_reads_project_dirs_from_either_format() {
    let custom = PathBuf::from("web/clients");
    let v2 = write_config("version: 2\nproject:\n  clients-dir: web/clients\n");
    assert_eq!(Workspace::at(v2.path(), None).project.clients_dir, custom);

    let legacy = write_config("version: 1\nconfig:\n  clients_dir: web/clients\n");
    std::fs::write(legacy.path().join("environments.toml"), "").unwrap();
    assert_eq!(
        Workspace::at(legacy.path(), None).project.clients_dir,
        custom
    );

    let none = tempfile::TempDir::new().unwrap();
    let ws = Workspace::discover(none.path(), None);
    assert_eq!(ws.project.clients_dir, PathBuf::from("app-lib/clients"));
}

/// The version errors must give advice that works and links that resolve
/// (#607): adding the line `MissingVersion` suggests to a version-less
/// `scaffold.yml` makes it load without errors, and the docs link in
/// each message points at a page that exists in `docs/site/docs/`.
#[test]
fn version_errors_give_working_advice_and_live_links() {
    let missing = VersionError::MissingVersion.to_string();
    let line = missing
        .split('\'')
        .find(|s| s.starts_with("version: "))
        .expect("MissingVersion names the line to add");
    // A project with no scaffold.yml at all, and one whose file lacks `version`.
    for rest in ["", "networks:\n  local: {}\n"] {
        let (_dir, loaded) = load_str(&format!("{line}\n{rest}"), None);
        assert!(
            !loaded.has_errors(),
            "following `{missing}` must give a valid scaffold.yml:\n{}",
            loaded.render()
        );
    }

    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/site/docs");
    for message in [
        missing,
        VersionError::UnsupportedVersion { found: 1 }.to_string(),
    ] {
        let url = message
            .split_whitespace()
            .find_map(|w| w.strip_prefix("https://stellarscaffold.org/docs/"))
            .expect("the message links to the docs site")
            .trim_end_matches('.');
        let (page, anchor) = url.split_once('#').expect("the link names a section");
        let file = docs.join(page).with_extension("md");
        let source = std::fs::read_to_string(&file).unwrap_or_else(|e| {
            panic!(
                "`{url}` linked from `{message}` has no page at `{}`: {e}",
                file.display()
            )
        });
        // An explicit heading ID keeps the anchor stable if the heading is reworded.
        let id = format!("{{#{anchor}}}");
        assert!(
            source
                .lines()
                .any(|l| l.starts_with('#') && l.trim_end().ends_with(&id)),
            "`{url}` linked from `{message}` needs a heading ending in `{id}` in `{}`",
            file.display()
        );
    }
}

#[test]
fn project_reads_version_2_and_defaults_otherwise() {
    let v2 =
        write_config("version: 2\nproject:\n  contracts-dir: rust\n  clients-dir: web/clients\n");
    let p = project(v2.path());
    assert_eq!(p.contracts_dir, PathBuf::from("rust"));
    assert_eq!(p.clients_dir, PathBuf::from("web/clients"));

    let legacy = write_config("version: 1\nconfig:\n  contracts_dir: rust\n");
    assert_eq!(
        project(legacy.path()).contracts_dir,
        PathBuf::from("contracts")
    );

    let empty = tempfile::TempDir::new().unwrap();
    assert_eq!(
        project(empty.path()).clients_dir,
        PathBuf::from("app-lib/clients")
    );
}

#[test]
fn project_reads_version_1_dirs_beside_environments_toml() {
    let legacy =
        write_config("version: 1\nconfig:\n  contracts_dir: rust\n  clients_dir: web/clients\n");
    std::fs::write(legacy.path().join("environments.toml"), "").unwrap();
    let p = project(legacy.path());
    assert_eq!(p.contracts_dir, PathBuf::from("rust"));
    assert_eq!(p.clients_dir, PathBuf::from("web/clients"));

    let partial = write_config("version: 1\nconfig:\n  clients_dir: web/clients\n");
    std::fs::write(partial.path().join("environments.toml"), "").unwrap();
    let p = project(partial.path());
    assert_eq!(p.contracts_dir, PathBuf::from("contracts"));
    assert_eq!(p.clients_dir, PathBuf::from("web/clients"));

    let v2 = write_config("version: 2\nproject:\n  clients-dir: v2/clients\n");
    std::fs::write(v2.path().join("environments.toml"), "").unwrap();
    assert_eq!(project(v2.path()).clients_dir, PathBuf::from("v2/clients"));
}

#[test]
fn find_root_walks_up_to_the_nearest_config() {
    let dir = write_config("version: 2\n");
    let nested = dir.path().join("contracts/foo/src");
    std::fs::create_dir_all(&nested).unwrap();
    assert_eq!(find_root(&nested), Some(dir.path().to_path_buf()));
    assert_eq!(find_root(dir.path()), Some(dir.path().to_path_buf()));
}

#[test]
fn find_root_prefers_the_nearest_of_nested_configs() {
    let outer = write_config("version: 2\n");
    let web = outer.path().join("apps/web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join(super::CONFIG_FILE), "version: 2\n").unwrap();
    assert_eq!(find_root(&web.join("src")), Some(web));
}

#[test]
fn find_root_recognizes_environments_toml_alone() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("environments.toml"), "").unwrap();
    assert_eq!(find_root(dir.path()), Some(dir.path().to_path_buf()));
}

#[test]
fn find_root_is_none_without_a_config() {
    let dir = tempfile::TempDir::new().unwrap();
    assert_eq!(find_root(dir.path()), None);
}

#[test]
fn format_detects_v2_even_beside_environments_toml() {
    let v2 = write_config("version: 2\n");
    assert!(matches!(Format::detect(v2.path()), Ok(Format::V2)));
    std::fs::write(v2.path().join("environments.toml"), "").unwrap();
    assert!(matches!(Format::detect(v2.path()), Ok(Format::V2)));
}

#[test]
fn format_detects_environments_toml_with_or_without_v1() {
    let bare = tempfile::TempDir::new().unwrap();
    std::fs::write(bare.path().join("environments.toml"), "").unwrap();
    assert!(matches!(Format::detect(bare.path()), Ok(Format::EnvToml)));

    let with_v1 = write_config("version: 1\n");
    std::fs::write(with_v1.path().join("environments.toml"), "").unwrap();
    assert!(matches!(
        Format::detect(with_v1.path()),
        Ok(Format::EnvToml)
    ));
}

#[test]
fn format_rejects_v1_alone_and_missing_versions() {
    assert!(matches!(
        Format::detect(write_config("version: 1\n").path()),
        Err(VersionError::UnsupportedVersion { found: 1 })
    ));
    assert!(matches!(
        Format::detect(write_config("networks: {}\n").path()),
        Err(VersionError::MissingVersion)
    ));
    let empty = tempfile::TempDir::new().unwrap();
    assert!(matches!(
        Format::detect(empty.path()),
        Err(VersionError::MissingVersion)
    ));
}

/// A one-crate cdylib package at `dir`, enough for `cargo metadata`.
fn write_crate(dir: &std::path::Path, name: &str) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "").unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n\
             [lib]\ncrate-type = [\"cdylib\"]\n"
        ),
    )
    .unwrap();
}

/// A version 2 project at `dir` with a cargo workspace of one contract.
fn write_contract_project(dir: &std::path::Path) {
    std::fs::write(dir.join(super::CONFIG_FILE), "version: 2\n").unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"contracts/*\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    write_crate(&dir.join("contracts/counter"), "counter");
}

#[test]
fn discover_frontend_only_project_has_no_crates() {
    let dir = write_config("version: 2\n");
    let ws = Workspace::discover(&dir.path().join("src"), None);
    assert_eq!(ws.root, dir.path());
    assert!(ws.crates.is_none());
    assert!(matches!(ws.format, Ok(Format::V2)));
}

#[test]
fn discover_from_a_contract_dir_finds_the_project_root() {
    let dir = tempfile::TempDir::new().unwrap();
    write_contract_project(dir.path());
    let ws = Workspace::discover(&dir.path().join("contracts/counter"), None);
    assert_eq!(ws.root, dir.path());
    assert_eq!(ws.crates.unwrap().len(), 1);
}

#[test]
fn discover_searches_from_the_manifest_path() {
    let dir = tempfile::TempDir::new().unwrap();
    write_contract_project(dir.path());
    let elsewhere = tempfile::TempDir::new().unwrap();
    let manifest = dir.path().join("contracts/counter/Cargo.toml");
    let ws = Workspace::discover(elsewhere.path(), Some(&manifest));
    assert_eq!(ws.root, dir.path());
    assert_eq!(ws.crates.unwrap().len(), 1);
}

#[test]
fn discover_config_in_a_subdir_of_a_cargo_workspace() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"contracts/*\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    write_crate(&dir.path().join("contracts/counter"), "counter");
    let web = dir.path().join("apps/web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(
        web.join(super::CONFIG_FILE),
        "version: 2\nproject:\n  contracts-dir: ../../contracts\n",
    )
    .unwrap();
    let ws = Workspace::discover(&web, None);
    assert_eq!(ws.root, web);
    assert_eq!(ws.crates.unwrap().len(), 1);
}

#[test]
fn discover_falls_back_to_the_cargo_root_without_a_config() {
    let dir = tempfile::TempDir::new().unwrap();
    write_crate(dir.path(), "counter");
    let ws = Workspace::discover(&dir.path().join("src"), None);
    assert_eq!(ws.root, dir.path());
    assert!(matches!(ws.format, Err(VersionError::MissingVersion)));
}

#[test]
fn discover_finds_crates_through_contracts_dir_in_a_sibling_layout() {
    let dir = tempfile::TempDir::new().unwrap();
    let rust = dir.path().join("rust");
    std::fs::create_dir_all(&rust).unwrap();
    std::fs::write(
        rust.join("Cargo.toml"),
        "[workspace]\nmembers = [\"contracts/*\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    write_crate(&rust.join("contracts/counter"), "counter");
    let web = dir.path().join("web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(
        web.join(super::CONFIG_FILE),
        "version: 2\nproject:\n  contracts-dir: ../rust/contracts\n\
         networks:\n  local: { accounts: [me] }\n\
         contracts:\n  counter:\n    type: workspace\n    source: counter\n    networks: { local: }\n",
    )
    .unwrap();

    let ws = Workspace::discover(&web, None);
    assert_eq!(ws.root, web);
    assert_eq!(ws.crates.as_ref().unwrap().len(), 1);
    // The crate check must see crates outside the root, through `..`
    assert_eq!(codes(&ws.loaded), vec![]);
}

#[test]
fn discover_ignores_an_unrelated_cargo_workspace_above_a_frontend() {
    let dir = tempfile::TempDir::new().unwrap();
    write_contract_project(dir.path());
    std::fs::remove_file(dir.path().join(super::CONFIG_FILE)).unwrap();
    let web = dir.path().join("apps/web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join(super::CONFIG_FILE), "version: 2\n").unwrap();

    let ws = Workspace::discover(&web, None);
    assert_eq!(ws.root, web);
    assert!(ws.crates.is_none());
}

#[test]
fn at_uses_the_given_root_without_walking_up() {
    let dir = write_config("version: 2\n");
    let inner = dir.path().join("apps/web");
    std::fs::create_dir_all(&inner).unwrap();
    let ws = Workspace::at(&inner, None);
    assert_eq!(ws.root, inner);
    assert!(matches!(ws.format, Err(VersionError::MissingVersion)));
}

#[test]
fn at_finds_crates_through_contracts_dir() {
    let dir = tempfile::TempDir::new().unwrap();
    write_contract_project(dir.path());
    let ws = Workspace::at(dir.path(), None);
    assert_eq!(ws.root, dir.path());
    assert_eq!(ws.crates.unwrap().len(), 1);
}

/// A command with only the shared project flags.
#[derive(Parser)]
struct ProjectCmd {
    #[command(flatten)]
    workspace: WorkspaceArgs,
}

fn workspace_from(args: &[&str], start: &std::path::Path) -> Workspace {
    let cmd =
        ProjectCmd::try_parse_from(std::iter::once("cmd").chain(args.iter().copied())).unwrap();
    cmd.workspace
        .workspace(start, &stellar_cli::print::Print::new(true))
}

#[test]
fn project_dir_is_relative_to_the_start_and_not_searched() {
    let dir = write_config("version: 2\n");
    let web = dir.path().join("web");
    std::fs::create_dir_all(&web).unwrap();
    let ws = workspace_from(&["--project-dir", "web"], dir.path());
    assert_eq!(ws.root, web);
}

#[test]
fn without_project_dir_the_root_is_discovered() {
    let dir = write_config("version: 2\n");
    let nested = dir.path().join("src");
    std::fs::create_dir_all(&nested).unwrap();
    let ws = workspace_from(&[], &nested);
    assert_eq!(ws.root, dir.path());
}

#[test]
fn deprecated_manifest_path_still_works_but_is_hidden() {
    let dir = tempfile::TempDir::new().unwrap();
    write_contract_project(dir.path());
    let elsewhere = tempfile::TempDir::new().unwrap();
    let manifest = dir.path().join("Cargo.toml");
    let ws = workspace_from(
        &["--manifest-path", manifest.to_str().unwrap()],
        elsewhere.path(),
    );
    assert_eq!(ws.root, dir.path());

    let help = ProjectCmd::command().render_help().to_string();
    assert!(help.contains("--project-dir"));
    assert!(!help.contains("--manifest-path"));
}

#[test]
fn relative_manifest_path_is_relative_to_the_start() {
    let dir = tempfile::TempDir::new().unwrap();
    write_contract_project(dir.path());
    let ws = workspace_from(&["--manifest-path", "Cargo.toml"], dir.path());
    assert_eq!(ws.root, dir.path());
    assert_eq!(ws.crates.map(|c| c.len()), Some(1));
}

#[test]
fn at_without_a_config_reads_cargo_from_the_root() {
    let dir = tempfile::TempDir::new().unwrap();
    write_crate(dir.path(), "counter");
    let ws = Workspace::at(dir.path(), None);
    assert_eq!(ws.crates.map(|c| c.len()), Some(1));
    assert_eq!(ws.target_dir, Some(dir.path().join("target")));
}

#[test]
fn frontend_only_workspace_has_no_target_dir() {
    let dir = write_config("version: 2\n");
    let ws = Workspace::at(dir.path(), None);
    assert_eq!(ws.target_dir, None);
}

#[test]
fn a_config_or_a_cargo_workspace_makes_a_project() {
    let config_only = write_config("version: 2\n");
    assert!(Workspace::at(config_only.path(), None).is_project());

    let cargo_only = tempfile::TempDir::new().unwrap();
    write_crate(cargo_only.path(), "counter");
    assert!(Workspace::at(cargo_only.path(), None).is_project());

    let neither = tempfile::TempDir::new().unwrap();
    assert!(!Workspace::at(neither.path(), None).is_project());
}
