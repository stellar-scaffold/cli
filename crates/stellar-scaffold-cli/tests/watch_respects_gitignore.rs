use stellar_scaffold_cli::commands::watch::Watcher;

#[test]
fn watcher_ignores_gitignored_files_in_package() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let pkg = root.join("contracts").join("hello");
    std::fs::create_dir_all(pkg.join("src")).unwrap();
    std::fs::write(pkg.join(".gitignore"), "generated.rs\n").unwrap();
    std::fs::write(pkg.join("src/generated.rs"), "").unwrap();
    std::fs::write(pkg.join("src/lib.rs"), "").unwrap();

    let watcher = Watcher::new(&root, &root, std::slice::from_ref(&pkg));

    assert!(watcher.is_watched(&pkg.join("src/lib.rs")));
    assert!(
        !watcher.is_watched(&pkg.join("src/generated.rs")),
        "gitignored src/generated.rs should not be watched"
    );
}
