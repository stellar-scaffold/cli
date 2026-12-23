//! `stellar scaffold doctor` — diagnose environment and configuration problems.
//!
//! - `diagnosis.rs` :: Severity, Diagnosis, Category, Context, Check
//! - `report.rs`    :: human + JSON rendering
//! - `checks/`      :: the checks themselves, registered in `checks::registry()`

pub mod checks;
pub mod diagnosis;
pub mod report;

use clap::Parser;
use stellar_cli::{commands::global, print::Print};

use crate::commands::build::clients::ScaffoldEnv;
use crate::commands::build::env_toml;
use crate::config::{self, WorkspaceArgs};
use diagnosis::{Context, Severity, SystemCommands};

#[derive(Parser, Debug, Clone)]
pub struct Cmd {
    /// Scaffold environment to diagnose
    #[arg(
        long,
        env = "STELLAR_SCAFFOLD_ENV",
        value_enum,
        default_value = "development"
    )]
    pub env: ScaffoldEnv,

    #[command(flatten)]
    pub workspace: WorkspaceArgs,

    /// Emit findings as JSON
    #[arg(long)]
    pub json: bool,

    /// Treat warnings as failures
    #[arg(long)]
    pub strict: bool,
}

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("doctor found {errors} problem(s); see the report above")]
    ProblemsFound { errors: usize },
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl Cmd {
    pub async fn run(&self, global_args: &global::Args) -> Result<(), Error> {
        let printer = Print::new(global_args.quiet);

        let workspace = self
            .workspace
            .workspace(&std::env::current_dir().unwrap_or_default(), &printer);
        // Outside any project isn't fatal: toolchain checks still apply, and
        // the rest report Skipped.
        let workspace_root = workspace.is_project().then_some(workspace.root.as_path());

        let environment = workspace_root.map_or_else(
            || Ok(None),
            |root| env_toml::Environment::get(root, &self.env),
        );

        let package_names = workspace
            .crates
            .iter()
            .flatten()
            .map(|(name, _)| name.clone())
            .collect();

        // Only version 2 files go through the new validator; version 1 is
        // still checked by `ScaffoldYml`'s legacy path.
        let config = workspace_root
            .filter(|_| matches!(workspace.format, Ok(config::Format::V2)))
            .map(|_| workspace.load(None));

        let ctx = Context {
            workspace_root,
            commands: &SystemCommands,
            env: self.env,
            environment,
            package_names,
            config,
            printer: &printer,
        };

        let mut findings = Vec::new();
        for check in checks::registry() {
            findings.extend(check.run(&ctx).await);
        }

        if self.json {
            println!("{}", report::json(&findings)?);
        } else {
            report::human(&printer, &findings);
        }

        let mut errors = report::count(&findings, Severity::Error);
        if self.strict {
            errors += report::count(&findings, Severity::Warn);
        }
        if errors > 0 {
            return Err(Error::ProblemsFound { errors });
        }

        Ok(())
    }
}
