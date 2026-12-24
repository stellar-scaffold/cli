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
use crate::config::WorkspaceArgs;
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
        let workspace = workspace.is_project().then_some(workspace);

        let environment = workspace.as_ref().map_or_else(
            || Ok(None),
            |w| env_toml::Environment::get(&w.root, &self.env),
        );

        let ctx = Context {
            workspace,
            commands: &SystemCommands,
            env: self.env,
            environment,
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
