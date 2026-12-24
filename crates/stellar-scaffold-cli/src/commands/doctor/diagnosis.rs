use std::path::Path;
use stellar_cli::print::Print;

use crate::commands::build::clients::ScaffoldEnv;
use crate::commands::build::env_toml;
use crate::config::{Format, Loaded, Workspace};

/// Outcome of a single diagnostic. `Skipped` means the check did not apply
/// here (e.g. network isn't running locally), not that it passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Ok,
    Warn,
    Error,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    Toolchain,
    Project,
    Network,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::Toolchain => "Toolchain",
            Self::Project => "Project",
            Self::Network => "Network",
        }
    }
}

/// One result. Optional `fix` is a one line copy-paste remedy, omitted when
/// result is `Ok` or if there is no single command to resolve it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Diagnosis {
    pub name: &'static str,
    pub category: Category,
    pub severity: Severity,
    pub message: String,
    pub fix: Option<String>,
}

impl Diagnosis {
    fn new(
        name: &'static str,
        category: Category,
        severity: Severity,
        message: impl Into<String>,
    ) -> Self {
        Self {
            name,
            category,
            severity,
            message: message.into(),
            fix: None,
        }
    }

    pub fn ok(name: &'static str, category: Category, message: impl Into<String>) -> Self {
        Self::new(name, category, Severity::Ok, message)
    }

    pub fn warn(name: &'static str, category: Category, message: impl Into<String>) -> Self {
        Self::new(name, category, Severity::Warn, message)
    }

    pub fn error(name: &'static str, category: Category, message: impl Into<String>) -> Self {
        Self::new(name, category, Severity::Error, message)
    }

    pub fn skipped(name: &'static str, category: Category, message: impl Into<String>) -> Self {
        Self::new(name, category, Severity::Skipped, message)
    }

    /// Attach a remedy. Chained onto a warn/error constructor.
    #[must_use]
    pub fn with_fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

/// Outcome of running an external command. `Failed` and `NotFound` are kept
/// apart because a tool that is installed but erroring needs a different fix
/// than one that is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutput {
    /// Exited zero; carries trimmed stdout.
    Success(String),
    /// Ran but exited non-zero.
    Failed,
    /// Could not be run at all.
    NotFound,
}

impl CommandOutput {
    /// Stdout if the command succeeded.
    pub fn stdout(&self) -> Option<&str> {
        match self {
            Self::Success(out) => Some(out),
            _ => None,
        }
    }
}

pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[&str]) -> CommandOutput;
}

/// Runs commands for real. Swapped for a fake in tests.
pub struct SystemCommands;

impl CommandRunner for SystemCommands {
    fn run(&self, program: &str, args: &[&str]) -> CommandOutput {
        match std::process::Command::new(program).args(args).output() {
            Ok(output) if output.status.success() => {
                CommandOutput::Success(String::from_utf8_lossy(&output.stdout).trim().to_string())
            }
            Ok(_) => CommandOutput::Failed,
            Err(_) => CommandOutput::NotFound,
        }
    }
}

/// A [`CommandRunner`] returning canned output, keyed by program name.
#[cfg(test)]
#[derive(Default)]
pub struct FakeCommands(std::collections::HashMap<String, CommandOutput>);

#[cfg(test)]
impl FakeCommands {
    /// Every program not otherwise registered reports as missing.
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with(mut self, program: &str, output: CommandOutput) -> Self {
        self.0.insert(program.to_string(), output);
        self
    }

    /// Shorthand for a program that exits zero with `stdout`.
    #[must_use]
    pub fn succeeding(self, program: &str, stdout: &str) -> Self {
        self.with(program, CommandOutput::Success(stdout.to_string()))
    }
}

#[cfg(test)]
impl CommandRunner for FakeCommands {
    fn run(&self, program: &str, _args: &[&str]) -> CommandOutput {
        self.0
            .get(program)
            .cloned()
            .unwrap_or(CommandOutput::NotFound)
    }
}

/// A workspace at `root` whose cargo workspace holds `crates`, built without
/// running cargo. Write the project's files first: its config is loaded here.
#[cfg(test)]
pub fn test_workspace(root: &Path, crates: &[&str]) -> Workspace {
    let crates = crates
        .iter()
        .map(|name| ((*name).to_string(), root.join(name)))
        .collect();
    Workspace::new(
        root.to_path_buf(),
        crate::config::project(root),
        Some(crates),
        None,
    )
}

/// Shared fake for tests whose checks never shell out.
#[cfg(test)]
pub static NO_COMMANDS: std::sync::LazyLock<FakeCommands> =
    std::sync::LazyLock::new(FakeCommands::new);

/// Everything the checks read, resolved once before running so we don't need to
/// re-read/parse mid checks. `workspace` is `None` when `doctor` is called
/// outside any project, with neither a config nor a cargo workspace (i.e. only
/// checking toolchain), so project and network checks report `Skipped`.
pub struct Context<'a> {
    pub workspace: Option<Workspace>,
    /// How checks shell out, injected so they are testable without the real
    /// binaries on PATH.
    pub commands: &'a dyn CommandRunner,
    pub env: ScaffoldEnv,
    /// Parse outcome of `environments.toml`. `Ok(None)` means the file is
    /// absent; the error is kept so a check can report a malformed file.
    pub environment: Result<Option<env_toml::Environment>, env_toml::Error>,
    pub printer: &'a Print,
}

impl Context<'_> {
    /// The project root, or `None` outside any project.
    pub fn root(&self) -> Option<&Path> {
        self.workspace.as_ref().map(|w| w.root.as_path())
    }

    /// The loaded `scaffold.yml` of a version 2 project. `None` outside a
    /// project, or when the file is absent or declares another version.
    pub fn config(&self) -> Option<&Loaded> {
        self.workspace
            .as_ref()
            .filter(|w| matches!(w.format, Ok(Format::V2)))
            .map(|w| &w.loaded)
    }

    /// Contract (`cdylib`) crate names in the workspace, for validating
    /// contract keys. Empty without a readable cargo workspace.
    pub fn crate_names(&self) -> Vec<String> {
        self.workspace
            .iter()
            .flat_map(|w| w.crates.iter().flatten())
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The parsed environment, or `None` if absent or malformed.
    pub fn environment(&self) -> Option<&env_toml::Environment> {
        self.environment.as_ref().ok().and_then(Option::as_ref)
    }
}

#[async_trait::async_trait]
pub trait Check: Send + Sync {
    /// Stable identifier used as JSON key and human-readable label
    fn name(&self) -> &'static str;
    fn category(&self) -> Category;
    /// A check yields several results
    async fn run(&self, ctx: &Context<'_>) -> Vec<Diagnosis>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CONFIG_FILE;

    fn context_at<'a>(root: &Path, printer: &'a Print) -> Context<'a> {
        Context {
            workspace: Some(test_workspace(root, &["counter"])),
            commands: &*NO_COMMANDS,
            env: ScaffoldEnv::Development,
            environment: Ok(None),
            printer,
        }
    }

    #[test]
    fn context_reads_the_project_from_its_workspace() {
        let printer = Print::new(true);
        let v2 = tempfile::TempDir::new().unwrap();
        std::fs::write(v2.path().join(CONFIG_FILE), "version: 2\n").unwrap();
        let ctx = context_at(v2.path(), &printer);
        assert_eq!(ctx.root(), Some(v2.path()));
        assert!(ctx.config().is_some());
        assert_eq!(ctx.crate_names(), vec!["counter".to_string()]);

        let legacy = tempfile::TempDir::new().unwrap();
        std::fs::write(legacy.path().join(env_toml::ENV_FILE), "").unwrap();
        assert!(context_at(legacy.path(), &printer).config().is_none());
    }
}
