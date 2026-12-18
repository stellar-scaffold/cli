use std::fs;
use stellar_cli::commands::global;
use stellar_scaffold_cli::commands::generate::contract::Cmd;

#[tokio::test]
async fn oz_example_existing_dest_requires_force() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("cache");
    let project = root.path().join("project");

    // Pre-populate the examples cache so no network access is needed.
    let cli_cache = cache.join("stellar-scaffold-cli");
    let oz_example = cli_cache.join("openzeppelin-stellar-contracts/v0.8.0/examples/ex");
    fs::create_dir_all(oz_example.join("src")).unwrap();
    fs::write(
        oz_example.join("Cargo.toml"),
        "[package]\nname = \"ex\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    fs::write(oz_example.join("src/lib.rs"), "// EXAMPLE CODE\n").unwrap();
    fs::create_dir_all(cli_cache.join("soroban_examples/testref")).unwrap();

    // User's existing contract with edits.
    let user_contract = project.join("contracts/ex");
    fs::create_dir_all(user_contract.join("src")).unwrap();
    fs::write(user_contract.join("src/lib.rs"), "// USER EDITS\n").unwrap();

    unsafe {
        std::env::set_var("XDG_CACHE_HOME", &cache);
        std::env::set_var("STELLAR_SCAFFOLD_EXAMPLES_REF", "testref");
    }
    std::env::set_current_dir(&project).unwrap();

    let cmd = Cmd {
        from: Some("oz/ex".to_string()),
        ls: false,
        from_wizard: false,
        output: None,
        force: false,
    };
    let result = cmd.run(&global::Args::default()).await;

    let contents = fs::read_to_string(user_contract.join("src/lib.rs")).unwrap();
    assert_eq!(
        contents, "// USER EDITS\n",
        "user's src/lib.rs was silently overwritten without --force"
    );
    assert!(
        result.is_err(),
        "expected PathExists error without --force, got Ok"
    );
}
