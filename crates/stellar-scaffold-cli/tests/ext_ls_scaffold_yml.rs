use assert_cmd::Command;

#[test]
fn ext_ls_lists_extensions_from_scaffold_yml() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"v2proj\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "").unwrap();
    std::fs::write(
        root.join("scaffold.yml"),
        "version: 2\nextensions:\n  reporter:\n",
    )
    .unwrap();

    let output = Command::cargo_bin("stellar-scaffold")
        .unwrap()
        .current_dir(root)
        .env_remove("STELLAR_SCAFFOLD_ENV")
        .args(["ext", "ls"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stdout.contains("reporter"),
        "expected `reporter` listed from scaffold.yml.\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
}
