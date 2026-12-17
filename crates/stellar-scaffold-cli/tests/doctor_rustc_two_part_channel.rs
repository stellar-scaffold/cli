use stellar_cli::print::Print;
use stellar_scaffold_cli::commands::build::clients::ScaffoldEnv;
use stellar_scaffold_cli::commands::doctor::checks::toolchain::Rustc;
use stellar_scaffold_cli::commands::doctor::diagnosis::{
    Check, CommandOutput, CommandRunner, Context, Severity,
};

struct FakeRustc;

impl CommandRunner for FakeRustc {
    fn run(&self, program: &str, _args: &[&str]) -> CommandOutput {
        if program == "rustc" {
            CommandOutput::Success("rustc 1.93.0 (254b59607 2026-01-19)".to_string())
        } else {
            CommandOutput::NotFound
        }
    }
}

#[tokio::test]
async fn rustc_ok_for_two_part_channel_pin() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.93\"\n",
    )
    .unwrap();

    let commands = FakeRustc;
    let printer = Print::new(true);
    let ctx = Context {
        workspace_root: Some(dir.path()),
        commands: &commands,
        env: ScaffoldEnv::Development,
        environment: Ok(None),
        package_names: Vec::new(),
        config: None,
        printer: &printer,
    };

    let findings = Rustc.run(&ctx).await;
    assert_eq!(findings.len(), 1);
    let finding = &findings[0];
    assert_eq!(
        finding.severity,
        Severity::Ok,
        "1.93.0 satisfies channel 1.93, got: {}",
        finding.message
    );
}
