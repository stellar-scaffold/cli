use clap::Parser;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use notify::{self, RecursiveMode, Watcher as _};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use stellar_cli::print::Print;
use tokio::sync::Mutex;
use tokio::sync::mpsc;
use tokio::time;

use crate::commands::build::{self, env_toml};
use crate::extension;
use stellar_scaffold_ext_types::{HookName, ProjectContext, ProjectContractInfo};

use super::build::clients::ScaffoldEnv;
use super::build::env_toml::ENV_FILE;

pub enum Message {
    FileChanged,
}

#[derive(Parser, Debug, Clone)]
#[group(skip)]
pub struct Cmd {
    #[command(flatten)]
    pub build_cmd: build::Command,
}

// `Build` wraps soroban-cli's build::Error, which grew past the other variants
// after the protocol-29 dep bump. Boxing it would need a manual `From` (thiserror
// `#[from]` + `Box` don't compose); not worth it for this internal error type.
#[allow(clippy::large_enum_variant)]
#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error(transparent)]
    Watcher(#[from] notify::Error),
    #[error(transparent)]
    Build(#[from] build::Error),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Env(#[from] env_toml::Error),
    #[error("Failed to start docker container. {hint}", hint = super::DOCTOR_HINT)]
    DockerStart,
    #[error(transparent)]
    Manifest(#[from] cargo_metadata::Error),
    #[error(transparent)]
    SchemaVersion(#[from] crate::config::VersionError),
    #[error(transparent)]
    EngineConstraint(#[from] super::EngineConstraintError),
}

fn canonicalize_path(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else if path.components().count() == 1 {
        // Path is a single component, assuming it's a filename
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    } else {
        fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }
}

#[derive(Clone)]
pub struct Watcher {
    env_toml_dir: Arc<PathBuf>,
    packages: Arc<Vec<PathBuf>>,
    ignores: Arc<Vec<Gitignore>>,
}

impl Watcher {
    pub fn new(env_toml_dir: &Path, packages: &[PathBuf]) -> Self {
        let env_toml_dir: Arc<PathBuf> = Arc::new(canonicalize_path(env_toml_dir));
        let packages: Arc<Vec<PathBuf>> =
            Arc::new(packages.iter().map(|p| canonicalize_path(p)).collect());

        // `GitignoreBuilder::add` expects a gitignore file, not a directory.
        // Build one matcher per directory so that each file's patterns are
        // anchored to the directory that contains it.
        let ignores = Arc::new(
            std::iter::once(&*env_toml_dir)
                .chain(packages.iter())
                .map(|dir| {
                    let mut builder = GitignoreBuilder::new(dir);
                    builder.add(dir.join(".gitignore"));
                    builder.build().expect("Failed to build GitIgnore")
                })
                .collect(),
        );

        Self {
            env_toml_dir,
            packages,
            ignores,
        }
    }

    pub fn is_watched(&self, path: &Path) -> bool {
        let path = canonicalize_path(path);
        // Later (more specific) gitignores take precedence over the root one.
        !self
            .ignores
            .iter()
            .rev()
            .filter(|ignores| path.starts_with(ignores.path()))
            .map(|ignores| ignores.matched_path_or_any_parents(&path, path.is_dir()))
            .find(|m| !m.is_none())
            .is_some_and(|m| m.is_ignore())
    }

    pub fn is_env_toml(&self, path: &Path) -> bool {
        path == self.env_toml_dir.join(ENV_FILE)
    }

    /// Whether `path` is the project's `scaffold.yml`. Canonicalized like
    /// other watched paths, since event paths may go through symlinks.
    pub fn is_scaffold_yml(&self, path: &Path) -> bool {
        canonicalize_path(path) == self.env_toml_dir.join(crate::config::CONFIG_FILE)
    }

    pub fn handle_event(&self, event: &notify::Event, tx: &mpsc::Sender<Message>) {
        if matches!(
            event.kind,
            notify::EventKind::Create(notify::event::CreateKind::File)
                | notify::EventKind::Modify(
                    notify::event::ModifyKind::Data(_)
                    // Editors that save by writing a temporary file and
                    // renaming it over the original report a rename instead.
                    | notify::event::ModifyKind::Name(_)
                )
                | notify::EventKind::Remove(notify::event::RemoveKind::File)
        ) {
            let watched_file = event.paths.iter().find(|path| {
                let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                    return false;
                };
                if ext.eq_ignore_ascii_case("yml") {
                    return self.is_scaffold_yml(path);
                } else if ext.eq_ignore_ascii_case("toml") {
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                        return false;
                    };
                    if stem.eq_ignore_ascii_case("environments")
                        || stem.eq_ignore_ascii_case("cargo")
                    {
                        return self.is_watched(path);
                    }
                } else if ext.eq_ignore_ascii_case("rs") {
                    return self.is_watched(path);
                }
                false
            });

            if let Some(path) = watched_file {
                eprintln!("File changed: {}", path.display());
                if let Err(e) = tx.blocking_send(Message::FileChanged) {
                    eprintln!("Error sending through channel: {e:?}");
                }
            }
        }
    }
}

impl Cmd {
    #[allow(clippy::too_many_lines)]
    pub async fn run(
        &mut self,
        global_args: &stellar_cli::commands::global::Args,
    ) -> Result<(), Error> {
        let printer = Print::new(global_args.quiet);
        let (tx, mut rx) = mpsc::channel::<Message>(100);
        let rebuild_state = Arc::new(Mutex::new(false));
        let metadata = &self.build_cmd.metadata()?;
        let workspace_root = metadata.workspace_root.as_std_path();

        crate::config::check_version(workspace_root)?;
        super::check_engine_constraint(workspace_root)?;

        // Extensions for pre/post-dev hooks, and the label they see as `env`.
        // The build pipeline hooks (compile/deploy/codegen) are handled inside
        // build::Command::run(), which also resolves the network.
        let Some(inputs) = self
            .build_cmd
            .inputs(workspace_root, metadata, &[], &printer, false)
            .await?
        else {
            return Ok(());
        };
        let env_label = inputs.env_label;
        let extensions = extension::discover(&inputs.extensions, &printer);
        let all_packages = self.build_cmd.list_packages(metadata)?;
        let packages: Vec<PathBuf> = all_packages
            .iter()
            .map(|p| {
                p.manifest_path
                    .parent()
                    .unwrap()
                    .to_path_buf()
                    .into_std_path_buf()
            })
            .collect();

        let watcher = Watcher::new(workspace_root, &packages);

        for package_path in watcher.packages.iter() {
            printer.infoln(format!("Watching {}", package_path.display()));
        }

        let mut notify_watcher =
            notify::recommended_watcher(move |res: Result<notify::Event, notify::Error>| {
                if let Ok(event) = res {
                    watcher.handle_event(&event, &tx);
                }
            })
            .unwrap();

        notify_watcher.watch(
            &canonicalize_path(workspace_root),
            RecursiveMode::NonRecursive,
        )?;
        for package_path in &packages {
            notify_watcher.watch(&canonicalize_path(package_path), RecursiveMode::Recursive)?;
        }

        // Build a ProjectContext for pre/post-dev hooks. Both hooks receive the
        // same context: per-contract wasm/deploy fields are not available at
        // this level (extensions that need them should use compile/deploy/codegen
        // hooks instead).
        let target_dir = metadata.target_directory.as_std_path();
        let watch_paths: Vec<PathBuf> = std::iter::once(workspace_root.to_path_buf())
            .chain(packages.iter().cloned())
            .collect();
        let project_ctx = ProjectContext {
            config: None,
            project_root: workspace_root.to_path_buf(),
            env: env_label,
            wasm_out_dir: stellar_build::deps::stellar_wasm_out_dir(target_dir),
            source_dirs: packages.clone(),
            network: None,
            contracts: all_packages
                .iter()
                .map(|p| ProjectContractInfo {
                    name: p.name.replace('-', "_"),
                    source_dir: p
                        .manifest_path
                        .parent()
                        .unwrap()
                        .as_std_path()
                        .to_path_buf(),
                    wasm_path: None,
                    wasm_hash: None,
                    contract_id: None,
                    ts_package_dir: None,
                    src_template_path: None,
                })
                .collect(),
            watch_paths,
        };

        // Fire pre-dev once before any build work begins.
        extension::run_hook(&extensions, HookName::PreDev, &project_ctx, &printer).await;

        let build_command = self.cloned_build_command(global_args);
        if let Err(e) = build_command.0.run(&build_command.1).await {
            printer.errorln(format!("Build error: {e}"));
        }
        printer.infoln("Watching for changes. Press Ctrl+C to stop.");

        // Set up SIGTERM handler so graceful shutdown fires post-dev on both
        // Ctrl+C (SIGINT) and SIGTERM.
        #[cfg(unix)]
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

        let rebuild_state_clone = rebuild_state.clone();
        let printer_clone = printer.clone();
        loop {
            // `tokio::select!` doesn't support `#[cfg]` on arms, so the SIGTERM
            // future is expressed as an async block whose body is platform-gated.
            // On non-Unix it becomes `pending()` and never resolves.
            let stop = async {
                #[cfg(unix)]
                {
                    sigterm.recv().await;
                }
                #[cfg(not(unix))]
                {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                _ = rx.recv() => {
                    let mut state = rebuild_state_clone.lock().await;
                    let build_command_inner = build_command.clone();
                    if !*state {
                        *state = true;
                        tokio::spawn(Self::debounced_rebuild(build_command_inner, Arc::clone(&rebuild_state_clone), printer_clone.clone()));
                    }
                }
                _ = tokio::signal::ctrl_c() => {
                    printer.infoln("Stopping dev mode.");
                    break;
                }
                () = stop => {
                    printer.infoln("Stopping dev mode.");
                    break;
                }
            }
        }

        // Fire post-dev after the loop — guaranteed to run for both Ctrl+C and
        // SIGTERM shutdowns.
        extension::run_hook(&extensions, HookName::PostDev, &project_ctx, &printer).await;

        Ok(())
    }

    async fn debounced_rebuild(
        build_command: Arc<(build::Command, stellar_cli::commands::global::Args)>,
        rebuild_state: Arc<Mutex<bool>>,
        printer: Print,
    ) {
        // Debounce to avoid multiple rapid rebuilds
        time::sleep(std::time::Duration::from_secs(1)).await;

        printer.infoln("Changes detected. Rebuilding...");
        if let Err(e) = build_command.0.run(&build_command.1).await {
            printer.errorln(format!("Build error: {e}"));
        }
        printer.infoln("Watching for changes. Press Ctrl+C to stop.");

        let mut state = rebuild_state.lock().await;
        *state = false;
    }

    fn cloned_build_command(
        &mut self,
        global_args: &stellar_cli::commands::global::Args,
    ) -> Arc<(build::Command, stellar_cli::commands::global::Args)> {
        self.build_cmd
            .build_clients_args
            .env
            .get_or_insert(ScaffoldEnv::Development);
        Arc::new((self.build_cmd.clone(), global_args.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn scaffold_yml_matches_through_symlinked_paths() {
        let dir = tempfile::TempDir::new().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join(crate::config::CONFIG_FILE), "version: 2\n").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let watcher = Watcher::new(&real, &[]);
        assert!(watcher.is_scaffold_yml(&link.join(crate::config::CONFIG_FILE)));
        assert!(watcher.is_scaffold_yml(&real.join(crate::config::CONFIG_FILE)));
        assert!(!watcher.is_scaffold_yml(&real.join("other.yml")));
    }

    #[test]
    fn rename_over_a_source_file_is_a_change() {
        let dir = tempfile::TempDir::new().unwrap();
        let lib = dir.path().join("lib.rs");
        std::fs::write(&lib, "").unwrap();
        let watcher = Watcher::new(dir.path(), &[]);
        let (tx, mut rx) = mpsc::channel(1);

        // What inotify reports when an editor renames `lib.rs.tmp` over `lib.rs`
        let event = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Name(
            notify::event::RenameMode::To,
        )))
        .add_path(lib);
        watcher.handle_event(&event, &tx);

        assert!(matches!(rx.try_recv(), Ok(Message::FileChanged)));
    }
}
