//! Where a project lives, which crates it has, and which file configures it.

use std::path::{Path, PathBuf};

use super::{CONFIG_FILE, Loaded, SCHEMA_VERSION, VersionError, load, project, schema};
use crate::commands::build::clients::ScaffoldEnv;
use crate::commands::build::env_toml::{self, ExtensionEntry};
use crate::commands::build::v2;

/// Where a project lives, how it is configured, and which contract crates it
/// has.
pub struct Workspace {
    pub root: PathBuf,
    /// Project directories, from whichever file configures the project, or
    /// the defaults without one.
    pub project: schema::Project,
    /// How the project at `root` is configured, or why it isn't.
    pub format: Result<Format, VersionError>,
    /// `(package name, directory)` of every `cdylib` crate, or `None`
    /// without a readable cargo workspace.
    pub crates: Option<Vec<(String, PathBuf)>>,
    /// Cargo's target directory, or `None` without a readable cargo
    /// workspace.
    pub target_dir: Option<PathBuf>,
    /// The cargo workspace found from [`Self::cargo_dir`], or cargo's reason
    /// it couldn't be read.
    pub metadata: Result<cargo_metadata::Metadata, String>,
    /// `scaffold.yml` loaded and validated against `crates`, without a
    /// selected network. Outside a version 2 project its diagnostics say why
    /// the file can't be used.
    pub loaded: Loaded,
}

impl Workspace {
    /// Locate the project from `start`, or from `manifest_path`'s directory
    /// when given. The nearest config file marks the root, and its
    /// `contracts-dir` is where the cargo workspace is looked for. Without a
    /// config, the cargo workspace above `start` marks the root, then `start`
    /// itself. Cargo is optional: without it, crate checks are skipped.
    pub fn discover(start: &Path, manifest_path: Option<&Path>) -> Self {
        let start = manifest_path.and_then(Path::parent).unwrap_or(start);
        // A bare `Cargo.toml` has an empty parent, which `ancestors` can't walk
        let start = std::path::absolute(start).unwrap_or_else(|_| start.to_path_buf());
        if let Some(root) = find_root(&start) {
            return Self::at(&root, manifest_path);
        }
        let metadata = cargo_metadata(&start, manifest_path);
        let root = metadata
            .as_ref()
            .map_or(start, |m| m.workspace_root.clone().into_std_path_buf());
        Self::with_metadata(root, schema::Project::default(), metadata)
    }

    /// The project from `project_dir` exactly, else discovered from `start`.
    /// Relative paths are resolved against `start`, normally the current
    /// directory.
    pub fn locate(start: &Path, project_dir: Option<&Path>, manifest_path: Option<&Path>) -> Self {
        // cargo runs from `contracts-dir`, so a relative manifest would
        // otherwise resolve against that instead
        let manifest_path = manifest_path.map(|p| start.join(p));
        match project_dir {
            Some(dir) => Self::at(&start.join(dir), manifest_path.as_deref()),
            None => Self::discover(start, manifest_path.as_deref()),
        }
    }

    /// The project rooted exactly at `root`, without searching above it. The
    /// cargo workspace is looked for from its config's `contracts-dir`, from
    /// `root` itself without a config, or read from `manifest_path` when
    /// given.
    pub fn at(root: &Path, manifest_path: Option<&Path>) -> Self {
        let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        let project = project(&root);
        // A missing contracts directory fails the spawn, leaving a
        // frontend-only project without crates
        let metadata = cargo_metadata(&cargo_dir(&root, &project), manifest_path);
        Self::with_metadata(root, project, metadata)
    }

    fn with_metadata(
        root: PathBuf,
        project: schema::Project,
        metadata: Result<cargo_metadata::Metadata, String>,
    ) -> Self {
        let found = metadata.as_ref().ok();
        let crates = found.map(cdylib_crates);
        let target_dir = found.map(|m| m.target_directory.clone().into_std_path_buf());
        Self {
            metadata,
            ..Self::new(root, project, crates, target_dir)
        }
    }

    /// A workspace from parts already found, without running cargo: detects
    /// the config format at `root` and loads `scaffold.yml` against `crates`.
    /// It has no [`Self::metadata`].
    pub fn new(
        root: PathBuf,
        project: schema::Project,
        crates: Option<Vec<(String, PathBuf)>>,
        target_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            project,
            format: Format::detect(&root),
            loaded: load(&root, crates.as_deref(), None),
            crates,
            target_dir,
            metadata: Err("cargo was not run".to_string()),
            root,
        }
    }

    /// Where the cargo workspace is looked for: the config's `contracts-dir`,
    /// or `root` itself without a config.
    pub fn cargo_dir(&self) -> PathBuf {
        cargo_dir(&self.root, &self.project)
    }

    /// Extensions the project runs, in order: `extensions:` in a version 2
    /// `scaffold.yml`, or `env`'s list in the deprecated `environments.toml`.
    /// Empty without either, or when `scaffold.yml` didn't parse.
    pub fn extensions(&self, env: &ScaffoldEnv) -> Result<Vec<ExtensionEntry>, env_toml::Error> {
        Ok(match self.format {
            Ok(Format::V2) => self
                .loaded
                .config
                .as_ref()
                .map(v2::extension_entries)
                .unwrap_or_default(),
            Ok(Format::EnvToml) => env_toml::Environment::get(&self.root, env)?
                .map(|e| e.extensions)
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        })
    }

    /// Whether the project is configured by a version 2 `scaffold.yml`.
    pub fn is_v2(&self) -> bool {
        matches!(self.format, Ok(Format::V2))
    }

    /// Whether a project was found: `root` holds a config, or a cargo
    /// workspace was read. Otherwise `root` is only where the search started.
    pub fn is_project(&self) -> bool {
        has_config(&self.root) || self.target_dir.is_some()
    }
}

/// Flags every command that needs a project shares.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct WorkspaceArgs {
    /// Project directory, holding scaffold.yml. Defaults to the nearest one at
    /// or above the current directory
    #[arg(long)]
    pub project_dir: Option<PathBuf>,

    /// Deprecated: the cargo workspace is found from the project's
    /// `contracts-dir`. Use --project-dir to choose the project
    #[arg(long, hide = true)]
    pub manifest_path: Option<PathBuf>,
}

impl WorkspaceArgs {
    /// The workspace these flags select. Relative paths are resolved against
    /// `start`, normally the current directory.
    pub fn workspace(&self, start: &Path, printer: &stellar_cli::print::Print) -> Workspace {
        if self.manifest_path.is_some() {
            printer.warnln(
                "--manifest-path is deprecated here: the cargo workspace is found from \
                 the project's `contracts-dir`. Use --project-dir to choose the project.",
            );
        }
        Workspace::locate(
            start,
            self.project_dir.as_deref(),
            self.manifest_path.as_deref(),
        )
    }
}

/// Cargo metadata for the workspace at or above `dir`, or `manifest_path`'s,
/// or cargo's reason it couldn't be read.
fn cargo_metadata(
    dir: &Path,
    manifest_path: Option<&Path>,
) -> Result<cargo_metadata::Metadata, String> {
    // Spawning in a missing directory reads as cargo itself being missing
    if !dir.is_dir() {
        return Err("the directory does not exist".to_string());
    }
    let mut cmd = cargo_metadata::MetadataCommand::new();
    cmd.no_deps().current_dir(dir);
    if let Some(path) = manifest_path {
        cmd.manifest_path(path);
    }
    cmd.exec().map_err(|e| e.to_string())
}

/// See [`Workspace::cargo_dir`].
fn cargo_dir(root: &Path, project: &schema::Project) -> PathBuf {
    if has_config(root) {
        root.join(&project.contracts_dir)
    } else {
        root.to_path_buf()
    }
}

/// Nearest directory at or above `start` holding a project config: a
/// `scaffold.yml` of any version, or the deprecated `environments.toml` alone.
/// `start` should be absolute; a relative path stops walking at its first
/// component.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| has_config(dir))
        .map(Path::to_path_buf)
}

/// Whether `dir` holds a project config: a `scaffold.yml` of any version, or
/// the deprecated `environments.toml`.
fn has_config(dir: &Path) -> bool {
    dir.join(CONFIG_FILE).is_file() || uses_env_toml(dir)
}

/// `(package name, directory)` of every `cdylib` crate in the workspace.
pub fn cdylib_crates(metadata: &cargo_metadata::Metadata) -> Vec<(String, PathBuf)> {
    metadata
        .packages
        .iter()
        .filter(|p| {
            p.targets
                .iter()
                .any(|t| t.crate_types.iter().any(|c| c == "cdylib"))
        })
        .filter_map(|p| {
            let dir = p.manifest_path.parent()?.as_std_path().to_path_buf();
            Some((p.name.clone(), dir))
        })
        .collect()
}

/// The `version` declared by `scaffold.yml` in `root`, if any.
pub fn declared_version(root: &Path) -> Option<u64> {
    let source = std::fs::read_to_string(root.join(CONFIG_FILE)).ok()?;
    schema::declared_version(&source)
}

/// Which file configures a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// A version 2 `scaffold.yml`; wins over `environments.toml`.
    V2,
    /// The deprecated `environments.toml`, beside an optional version 1
    /// `scaffold.yml` that only sets directories.
    EnvToml,
}

impl Format {
    /// Detect the format at `root`, or why no supported format applies.
    pub fn detect(root: &Path) -> Result<Self, VersionError> {
        match declared_version(root) {
            Some(v) if v == u64::from(SCHEMA_VERSION) => Ok(Self::V2),
            _ if uses_env_toml(root) => Ok(Self::EnvToml),
            None => Err(VersionError::MissingVersion),
            Some(found) => Err(VersionError::UnsupportedVersion { found }),
        }
    }
}

/// Check that `scaffold.yml` in `root` declares [`SCHEMA_VERSION`]. A project
/// configured by the deprecated `environments.toml` passes whatever its
/// `scaffold.yml` says, or without one.
pub fn check_version(root: &Path) -> Result<(), VersionError> {
    Format::detect(root).map(|_| ())
}

/// Whether `root` has the deprecated `environments.toml`. A version 2
/// `scaffold.yml` takes precedence when both exist.
pub fn uses_env_toml(root: &Path) -> bool {
    root.join(crate::commands::build::env_toml::ENV_FILE)
        .is_file()
}
