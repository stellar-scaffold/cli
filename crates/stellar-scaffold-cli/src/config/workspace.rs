//! Where a project lives, which crates it has, and which file configures it.

use std::path::{Path, PathBuf};

use super::{CONFIG_FILE, Loaded, SCHEMA_VERSION, VersionError, load, schema};

/// Where a project lives and which contract crates it has.
pub struct Workspace {
    pub root: PathBuf,
    /// `(package name, directory)` of every `cdylib` crate, or `None` if
    /// cargo metadata could not be read.
    pub crates: Option<Vec<(String, PathBuf)>>,
}

impl Workspace {
    /// Locate the cargo workspace from `manifest_path` or the current
    /// directory. Without cargo metadata, the manifest's directory (or the
    /// current directory) is the root and crate checks are skipped.
    pub fn discover(manifest_path: Option<&Path>) -> Self {
        let mut cmd = cargo_metadata::MetadataCommand::new();
        cmd.no_deps();
        if let Some(path) = manifest_path {
            cmd.manifest_path(path);
        }
        let Ok(metadata) = cmd.exec() else {
            let root = manifest_path
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_default();
            return Self { root, crates: None };
        };
        Self {
            crates: Some(cdylib_crates(&metadata)),
            root: metadata.workspace_root.into_std_path_buf(),
        }
    }

    /// Load and validate this workspace's `scaffold.yml`. See [`load`].
    pub fn load(&self, selected: Option<&str>) -> Loaded {
        load(&self.root, self.crates.as_deref(), selected)
    }
}

/// Nearest directory at or above `start` holding a project config: a
/// `scaffold.yml` of any version, or the deprecated `environments.toml` alone.
/// `start` should be absolute; a relative path stops walking at its first
/// component.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(CONFIG_FILE).is_file() || uses_env_toml(dir))
        .map(Path::to_path_buf)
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
