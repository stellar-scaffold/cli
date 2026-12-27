use stellar_cli::print::Print;
use stellar_scaffold_cli::commands::build::clients::ScaffoldEnv;
use stellar_scaffold_cli::commands::doctor::checks::toolchain::NodeToolchain;
use stellar_scaffold_cli::commands::doctor::diagnosis::{
    Check, CommandOutput, CommandRunner, Context, Severity,
};

struct Fake;

impl CommandRunner for Fake {
    fn run(&self, program: &str, _args: &[&str]) -> CommandOutput {
        match program {
            "node" => CommandOutput::Success("v24.16.0".to_string()),
            "pnpm" => CommandOutput::Success("9.6.0".to_string()),
            _ => CommandOutput::NotFound,
        }
    }
}

#[tokio::test]
async fn corepack_hashed_pin_matches_installed_version() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"packageManager": "pnpm@9.6.0+sha512.abc"}"#,
    )
    .unwrap();

    let printer = Print::new(true);
    let ctx = Context {
        workspace_root: Some(dir.path()),
        commands: &Fake,
        env: ScaffoldEnv::Development,
        environment: Ok(None),
        package_names: Vec::new(),
        config: None,
        printer: &printer,
    };

    let findings = NodeToolchain.run(&ctx).await;
    let pm = findings
        .iter()
        .find(|d| d.name == "package-manager")
        .expect("package-manager diagnosis");
    assert_eq!(
        pm.severity,
        Severity::Ok,
        "message: {}, fix: {:?}",
        pm.message,
        pm.fix
    );
}
