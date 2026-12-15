use std::{fs, process::Command};
use stellar_cli::commands::global;
use stellar_scaffold_cli::commands::clean::Cmd;

#[test]
fn clean_keeps_git_tracked_file_inside_clients_subdir() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"clean-tracked\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n[lib]\npath = \"src/lib.rs\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();

    let custom = root.join("app-lib/clients/custom");
    fs::create_dir_all(&custom).unwrap();
    let helper = custom.join("helper.ts");
    fs::write(&helper, "export const x = 1;\n").unwrap();

    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "app-lib/clients/custom/helper.ts"]);

    let cmd = Cmd {
        manifest_path: Some(root.join("Cargo.toml")),
    };
    cmd.run(&global::Args::default()).unwrap();

    assert!(
        helper.exists(),
        "git-tracked app-lib/clients/custom/helper.ts was deleted by clean"
    );
}
