//! `build --build-clients` with a version 2 `scaffold.yml`.

use stellar_scaffold_test::{TestEnv, rpc_url};

/// A version 2 `scaffold.yml` with one network, `test`, pointing at the test
/// RPC, and the given `contracts:` section (indented two spaces).
fn scaffold_yml(accounts: &str, contracts: &str) -> String {
    format!(
        r"version: 2
networks:
  test:
    rpc-url: {}
    network-passphrase: Standalone Network ; February 2017
    start-container: false
    accounts: [{accounts}]
contracts:
{contracts}",
        rpc_url()
    )
}

/// Run `build --build-clients --network test`.
fn build(env: &TestEnv) -> std::process::Output {
    env.scaffold_build("development", true)
        .args(["--network", "test"])
        .output()
        .expect("Failed to execute command")
}

fn index_ts(env: &TestEnv) -> String {
    std::fs::read_to_string(env.cwd.join("app-lib/clients/index.ts")).unwrap_or_default()
}

/// A contract that fails to deploy fails the build, after the others are
/// deployed and exported.
#[test]
fn failed_deploy_fails_the_build() {
    TestEnv::from("soroban-init-boilerplate", |env| {
        env.modify_file(
            "scaffold.yml",
            &scaffold_yml(
                "me",
                r#"  hello:
    type: workspace
    source: soroban-hello-world-contract
    networks: { test: }
  token:
    type: workspace
    source: soroban-token-contract
    # The constructor panics when decimal > 18.
    args: { admin: "${account.me}", decimal: 19, name: Bad, symbol: BAD }
    networks: { test: }
"#,
            ),
        );
        let output = build(env);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains("failed to deploy or generate clients for: token"),
            "{stderr}"
        );
        assert!(index_ts(env).contains("export const hello = "));
    });
}

/// A contract's `signer` signs its deploy and `after-deploy` calls, not the
/// network's default account.
#[test]
fn signer_signs_deploy_and_after_deploy() {
    TestEnv::from("soroban-init-boilerplate", |env| {
        crate::util::fund(env, "bob");
        let before = crate::util::sequence(env, "bob");
        env.modify_file(
            "scaffold.yml",
            &scaffold_yml(
                "me, bob",
                "  counter:
    type: workspace
    source: soroban-increment-contract
    signer: bob
    after-deploy: [increment]
    networks: { test: }
",
            ),
        );
        let output = build(env);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // me (the default) uploads the Wasm; bob deploys and calls increment.
        assert_eq!(crate::util::sequence(env, "bob") - before, 2);
    });
}

/// A client removed from scaffold.yml is no longer exported from index.ts,
/// even though its generated package is still on disk.
#[test]
fn removed_client_is_not_exported() {
    TestEnv::from("soroban-init-boilerplate", |env| {
        let hello = "  hello:
    type: workspace
    source: soroban-hello-world-contract
    networks: { test: }
";
        let counter = "  counter:
    type: workspace
    source: soroban-increment-contract
    networks: { test: }
";
        env.modify_file(
            "scaffold.yml",
            &scaffold_yml("me", &format!("{hello}{counter}")),
        );
        assert!(build(env).status.success());
        assert!(index_ts(env).contains("export const counter = "));

        env.modify_file("scaffold.yml", &scaffold_yml("me", hello));
        assert!(build(env).status.success());
        assert!(env.cwd.join("app-lib/clients/counter").exists());
        let index = index_ts(env);
        assert!(index.contains("export const hello = "));
        assert!(!index.contains("export const counter = "), "{index}");
    });
}

/// A TypeScript-only project, with no `Cargo.toml`, gets a client for a
/// contract another project deployed, without compiling anything.
#[test]
fn client_for_a_deployed_contract_builds_without_cargo() {
    TestEnv::from("soroban-init-boilerplate", |env| {
        env.modify_file(
            "scaffold.yml",
            &scaffold_yml(
                "me",
                "  hello:
    type: workspace
    source: soroban-hello-world-contract
    networks: { test: }
",
            ),
        );
        let output = build(env);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let index = index_ts(env);
        let id = index
            .lines()
            .find_map(|l| l.trim().strip_prefix("contractId: \""))
            .and_then(|l| l.strip_suffix("\","))
            .expect("hello's contract ID in index.ts")
            .to_string();

        let app = env.temp_dir.path().join("ts-only");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(
            app.join("scaffold.yml"),
            scaffold_yml(
                "",
                &format!(
                    "  hello:\n    type: contract\n    source: {id}\n    networks: {{ test: }}\n"
                ),
            ),
        )
        .unwrap();
        let output = env
            .stellar_scaffold_custom_dir("build", &["--network", "test"], &app)
            .env("PATH", TestEnv::stellar_path())
            .output()
            .expect("Failed to execute command");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(stderr.contains("No Cargo workspace found"), "{stderr}");
        assert!(!app.join("Cargo.toml").exists());
        let index = std::fs::read_to_string(app.join("app-lib/clients/index.ts")).unwrap();
        assert!(index.contains("export const hello = "), "{index}");
        assert!(index.contains(&id), "{index}");
        assert!(app.join("app-lib/clients/hello/dist/index.js").exists());
    });
}

/// A `registry` source gets a client bound to the address the Registry CLI
/// looks up, on the network being built. The CLI is faked so the test needs
/// no Registry on the local network.
#[cfg(unix)]
#[test]
fn registry_source_binds_the_looked_up_address() {
    use std::os::unix::fs::PermissionsExt;

    TestEnv::from("soroban-init-boilerplate", |env| {
        env.modify_file(
            "scaffold.yml",
            &scaffold_yml(
                "me",
                "  hello:
    type: workspace
    source: soroban-hello-world-contract
    networks: { test: }
",
            ),
        );
        let output = build(env);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let id = index_ts(env)
            .lines()
            .find_map(|l| l.trim().strip_prefix("contractId: \""))
            .and_then(|l| l.strip_suffix("\","))
            .expect("hello's contract ID in index.ts")
            .to_string();

        let bin = env.temp_dir.path().join("fake-bin");
        std::fs::create_dir(&bin).unwrap();
        let args_file = env.temp_dir.path().join("registry-args");
        let script = bin.join("stellar-registry");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho {id}\n",
                args_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let app = env.temp_dir.path().join("ts-only");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(
            app.join("scaffold.yml"),
            scaffold_yml(
                "",
                "  hello:\n    type: registry\n    source: unverified/hello\n    networks: { test: }\n",
            ),
        )
        .unwrap();
        let output = env
            .stellar_scaffold_custom_dir("build", &["--network", "test"], &app)
            .env(
                "PATH",
                format!("{}:{}", bin.display(), TestEnv::stellar_path()),
            )
            // Any address: the standalone network has no verified Registry.
            .env("STELLAR_REGISTRY_CONTRACT_ID", &id)
            .output()
            .expect("Failed to execute command");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");

        let args = std::fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(args[..2], ["fetch-contract-id", "unverified/hello"]);
        assert!(
            args.windows(2).any(|w| w == ["--rpc-url", &rpc_url()]),
            "{args:?}"
        );
        let index = std::fs::read_to_string(app.join("app-lib/clients/index.ts")).unwrap();
        assert!(index.contains("export const hello = "), "{index}");
        assert!(index.contains(&id), "{index}");
    });
}

/// The Wasm that building the boilerplate's hello contract produced.
fn hello_wasm(env: &TestEnv) -> std::path::PathBuf {
    walkdir::WalkDir::new(env.cwd.join("target"))
        .into_iter()
        .filter_map(Result::ok)
        .find(|e| e.file_name() == "soroban_hello_world_contract.wasm")
        .expect("hello's built Wasm")
        .into_path()
}

fn wasm_hash(path: &std::path::Path) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
}

/// A directory holding a fake `stellar-registry` that prints `output` for
/// any lookup, standing in for the Registry the standalone network lacks.
#[cfg(unix)]
fn fake_registry(env: &TestEnv, output: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = env.temp_dir.path().join("fake-bin");
    std::fs::create_dir(&bin).unwrap();
    let script = bin.join("stellar-registry");
    std::fs::write(&script, format!("#!/bin/sh\necho {output}\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// The `contractId` that `index.ts` binds client `name` to.
fn contract_id_of(index: &str, name: &str) -> String {
    index
        .split(&format!("export const {name} = "))
        .nth(1)
        .and_then(|rest| {
            rest.lines()
                .find_map(|l| l.trim().strip_prefix("contractId: \""))
        })
        .and_then(|l| l.strip_suffix("\","))
        .unwrap_or_else(|| panic!("{name}'s contract ID in index.ts:\n{index}"))
        .to_string()
}

/// `from-network` deploys a fresh copy of a contract that lives on another
/// network, found by address, by Wasm hash, or by Registry name. Both
/// networks here are the test RPC under different names.
#[cfg(unix)]
#[test]
fn from_network_deploys_a_copy() {
    TestEnv::from("soroban-init-boilerplate", |env| {
        env.modify_file(
            "scaffold.yml",
            &scaffold_yml(
                "me",
                "  hello:
    type: workspace
    source: soroban-hello-world-contract
    networks: { test: }
",
            ),
        );
        let output = build(env);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let original = contract_id_of(&index_ts(env), "hello");
        let hash = wasm_hash(&hello_wasm(env));
        let bin = fake_registry(env, &original);

        let app = env.temp_dir.path().join("copy");
        std::fs::create_dir(&app).unwrap();
        let rpc = rpc_url();
        std::fs::write(
            app.join("scaffold.yml"),
            format!(
                r"version: 2
networks:
  test:
    rpc-url: {rpc}
    network-passphrase: Standalone Network ; February 2017
    start-container: false
  copy:
    extends: test
    accounts: [me]
contracts:
  by_address:
    type: contract
    source: {original}
    networks:
      test:
      copy: {{ from-network: test }}
  by_hash:
    type: wasm-hash
    source: {hash}
    networks:
      copy: {{ from-network: test }}
  by_name:
    type: registry
    source: hello
    networks:
      copy: {{ from-network: test }}
"
            ),
        )
        .unwrap();
        let build_copy = || {
            env.stellar_scaffold_custom_dir("build", &["--network", "copy"], &app)
                .env(
                    "PATH",
                    format!("{}:{}", bin.display(), TestEnv::stellar_path()),
                )
                // Any address: the standalone network has no verified Registry.
                .env("STELLAR_REGISTRY_CONTRACT_ID", &original)
                .output()
                .expect("Failed to execute command")
        };
        // Client names, and the camelCase consts `index.ts` exports them as.
        let names = ["by_address", "by_hash", "by_name"];
        let consts = ["byAddress", "byHash", "byName"];

        let output = build_copy();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(
            stderr.matches("from network \"test\"").count(),
            3,
            "{stderr}"
        );
        let index = std::fs::read_to_string(app.join("app-lib/clients/index.ts")).unwrap();
        let copies: Vec<String> = consts.iter().map(|n| contract_id_of(&index, n)).collect();
        for (name, copy) in names.iter().zip(&copies) {
            assert_ne!(copy, &original, "{name} is a new deployment");
        }
        assert!(
            copies[0] != copies[1] && copies[1] != copies[2] && copies[0] != copies[2],
            "each copy is its own deployment: {copies:?}"
        );

        let output = build_copy();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        for name in names {
            assert!(
                stderr.contains(&format!("Contract \"{name}\" is up to date")),
                "{stderr}"
            );
        }
        let index = std::fs::read_to_string(app.join("app-lib/clients/index.ts")).unwrap();
        let rebuilt: Vec<String> = consts.iter().map(|n| contract_id_of(&index, n)).collect();
        assert_eq!(rebuilt, copies);
    });
}

/// An `asset` source gets a client bound to its Stellar Asset Contract,
/// which is deployed first where the network allows deploys.
#[test]
fn asset_source_deploys_and_binds_its_contract() {
    TestEnv::from("soroban-init-boilerplate", |env| {
        env.modify_file(
            "scaffold.yml",
            &scaffold_yml(
                "me",
                "  xlm:
    type: asset
    source: native
    networks: { test: }
",
            ),
        );
        let output = build(env);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let index = index_ts(env);
        assert!(index.contains("export const xlm = "), "{index}");
        // `stellar contract id asset --asset native` on the standalone network
        assert!(
            index.contains("CDMLFMKMMD7MWZP3FKUBZPVHTUEDLSX4BYGYKH4GCESXYHS3IHQ4EIG4"),
            "{index}"
        );

        let output = build(env);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(
            !stderr.contains("Deployed the Stellar Asset Contract"),
            "{stderr}"
        );
    });
}

/// `wasm-file`, `wasm-hash` and `wasm-registry` sources each get a
/// types-only client: a Binding package whose class `index.ts` exports for
/// the app to bind to an address itself.
#[cfg(unix)]
#[test]
fn types_only_sources_export_their_client_class() {
    TestEnv::from("soroban-init-boilerplate", |env| {
        env.modify_file(
            "scaffold.yml",
            &scaffold_yml(
                "me",
                "  hello:
    type: workspace
    source: soroban-hello-world-contract
    networks: { test: }
",
            ),
        );
        let output = build(env);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // Deploying `hello` installed this Wasm on the test network.
        let wasm = hello_wasm(env);
        let hash = wasm_hash(&wasm);

        let app = env.temp_dir.path().join("types-only");
        std::fs::create_dir(&app).unwrap();
        std::fs::copy(&wasm, app.join("hello.wasm")).unwrap();
        let bin = fake_registry(env, &hash);
        std::fs::write(
            app.join("scaffold.yml"),
            scaffold_yml(
                "",
                &format!(
                    "  from_file:\n    type: wasm-file\n    source: hello.wasm\n    networks: {{ test: }}\n  \
                     from_hash:\n    type: wasm-hash\n    source: {hash}\n    networks: {{ test: }}\n  \
                     from_registry:\n    type: wasm-registry\n    source: hello@0.0.1\n    networks: {{ test: }}\n"
                ),
            ),
        )
        .unwrap();
        let build_app = || {
            env.stellar_scaffold_custom_dir("build", &["--network", "test"], &app)
                .env(
                    "PATH",
                    format!("{}:{}", bin.display(), TestEnv::stellar_path()),
                )
                // Any address: the standalone network has no verified Registry.
                .env(
                    "STELLAR_REGISTRY_CONTRACT_ID",
                    "CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC",
                )
                .output()
                .expect("Failed to execute command")
        };

        let output = build_app();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let index = std::fs::read_to_string(app.join("app-lib/clients/index.ts")).unwrap();
        for (name, class) in [
            ("from_file", "FromFile"),
            ("from_hash", "FromHash"),
            ("from_registry", "FromRegistry"),
        ] {
            assert!(
                index.contains(&format!(
                    "export {{ Client as {class} }} from \"./{name}/dist/index.js\""
                )),
                "{index}"
            );
            assert!(
                app.join(format!("app-lib/clients/{name}/dist/index.js"))
                    .exists()
            );
        }
        assert!(!index.contains("contractId"), "{index}");

        let output = build_app();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(stderr.matches("is up to date").count(), 3, "{stderr}");
    });
}
