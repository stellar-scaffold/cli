//! Where a project lives, which crates it has, and which file configures it.

use std::path::{Path, PathBuf};

use super::{CONFIG_FILE, Loaded, SCHEMA_VERSION, VersionError, load, project, schema};

/// Where a project lives, how it is configured, and which contract crates it
/// has.
pub struct Workspace {
    pub root: PathBuf,
    /// How the project at `root` is configured, or why it isn't.
    pub format: Result<Format, VersionError>,
    /// `(package name, directory)` of every `cdylib` crate, or `None`
    /// without a readable cargo workspace.
    pub crates: Option<Vec<(String, PathBuf)>>,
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
        let config_root = find_root(&start);

        let mut cmd = cargo_metadata::MetadataCommand::new();
        // The config says where contracts live; a missing directory fails
        // the spawn, leaving a frontend-only project without crates
        let cargo_dir = config_root.as_ref().map_or_else(
            || start.clone(),
            |root| root.join(project(root).contracts_dir),
        );
        cmd.no_deps().current_dir(cargo_dir);
        if let Some(path) = manifest_path {
            cmd.manifest_path(path);
        }
        let metadata = cmd.exec().ok();

        let root = config_root
            .or_else(|| {
                metadata
                    .as_ref()
                    .map(|m| m.workspace_root.clone().into_std_path_buf())
            })
            .unwrap_or(start);
        Self {
            format: Format::detect(&root),
            crates: metadata.as_ref().map(cdylib_crates),
            root,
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
