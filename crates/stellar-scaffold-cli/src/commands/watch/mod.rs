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

/// Which file changes rebuild the project, and which directories must be
/// watched to see them.
#[derive(Clone)]
pub struct Watcher {
    /// Holds `scaffold.yml` or `environments.toml`.
    project_root: Arc<PathBuf>,
    /// Holds the workspace `Cargo.toml`; often `project_root` itself.
    cargo_root: Arc<PathBuf>,
    /// Contract crate directories, watched with everything below them.
    packages: Arc<Vec<PathBuf>>,
    /// The `.gitignore` of each watched directory, shallowest first.
    ignores: Arc<Vec<Gitignore>>,
}

impl Watcher {
    pub fn new(project_root: &Path, cargo_root: &Path, packages: &[PathBuf]) -> Self {
        let mut watcher = Self {
            project_root: Arc::new(canonicalize_path(project_root)),
            cargo_root: Arc::new(canonicalize_path(cargo_root)),
            packages: Arc::new(packages.iter().map(|p| canonicalize_path(p)).collect()),
            ignores: Arc::default(),
        };
        // One matcher per directory, so each file's patterns are anchored to
        // the directory holding it
        let mut ignores: Vec<Gitignore> = watcher
            .watches()
            .into_iter()
            .map(|(dir, _)| {
                let mut builder = GitignoreBuilder::new(&dir);
                // A directory without a `.gitignore` gets an empty matcher
                builder.add(dir.join(".gitignore"));
                builder.build().unwrap_or_else(|_| Gitignore::empty())
            })
            .collect();
        ignores.sort_by_key(|ignore| ignore.path().components().count());
        watcher.ignores = Arc::new(ignores);
        watcher
    }

    /// Directories to watch: each root for its own files only, so build
    /// output in `target/` and frontend sources stay quiet, then every
    /// package with its subdirectories.
    pub fn watches(&self) -> Vec<(PathBuf, RecursiveMode)> {
        let mut roots = vec![self.project_root.to_path_buf()];
        if self.cargo_root != self.project_root {
            roots.push(self.cargo_root.to_path_buf());
        }
        roots
            .into_iter()
            .map(|root| (root, RecursiveMode::NonRecursive))
            .chain(
                self.packages
                    .iter()
                    .map(|p| (p.clone(), RecursiveMode::Recursive)),
            )
            .collect()
    }

    /// Whether [`Self::watches`] covers `path`, so events the platform
    /// reports from elsewhere are ignored.
    pub fn covers(&self, path: &Path) -> bool {
        let path = canonicalize_path(path);
        self.watches().iter().any(|(dir, mode)| match mode {
            RecursiveMode::Recursive => path.starts_with(dir),
            RecursiveMode::NonRecursive => path.parent() == Some(dir.as_path()),
        })
    }

    /// Whether a change to `path` should rebuild: [`Self::covers`] includes
    /// it and no `.gitignore` excludes it, such as a file a build script
    /// writes into a crate.
    pub fn is_watched(&self, path: &Path) -> bool {
        self.covers(path) && !self.is_ignored(&canonicalize_path(path))
    }

    /// Whether the deepest `.gitignore` with a rule for `path` ignores it, so
    /// a crate's rules override the root's, as in git.
    fn is_ignored(&self, path: &Path) -> bool {
        self.ignores
            .iter()
            .rev()
            .filter(|ignore| path.starts_with(ignore.path()))
            .map(|ignore| ignore.matched_path_or_any_parents(path, path.is_dir()))
            .find(|m| !m.is_none())
            .is_some_and(|m| m.is_ignore())
    }

    pub fn is_env_toml(&self, path: &Path) -> bool {
        canonicalize_path(path) == self.project_root.join(ENV_FILE)
    }

    /// Whether `path` is the project's `scaffold.yml`. Canonicalized like
    /// other watched paths, since event paths may go through symlinks.
    pub fn is_scaffold_yml(&self, path: &Path) -> bool {
        canonicalize_path(path) == self.project_root.join(crate::config::CONFIG_FILE)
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
                    if stem.eq_ignore_ascii_case("environments") {
                        return self.is_env_toml(path);
                    }
                    if stem.eq_ignore_ascii_case("cargo") {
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
        let workspace = self.build_cmd.workspace(&env::current_dir()?)?;
        // Without cargo only `scaffold.yml` is watched
        let metadata = workspace.metadata.as_ref().ok();
        let workspace_root = workspace.root.as_path();

        workspace.format.clone()?;
        super::check_engine_constraint(workspace_root)?;

        // Extensions for pre/post-dev hooks, and the label they see as `env`.
        // The build pipeline hooks (compile/deploy/codegen) are handled inside
        // build::Command::run(), which also resolves the network.
        let Some(inputs) = self
            .build_cmd
            .inputs(&workspace, &[], &printer, false)
            .await?
        else {
            return Ok(());
        };
        let env_label = inputs.env_label;
        let extensions = extension::discover(&inputs.extensions, &printer);
        let all_packages = match metadata {
            Some(metadata) => self.build_cmd.list_packages(metadata)?,
            None => Vec::new(),
        };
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

        let cargo_root = metadata.map_or(workspace_root, |m| m.workspace_root.as_std_path());
        let watcher = Watcher::new(workspace_root, cargo_root, &packages);
        let watch_dirs = watcher.watches();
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

        for (dir, mode) in &watch_dirs {
            notify_watcher.watch(dir, *mode)?;
        }

        // Build a ProjectContext for pre/post-dev hooks. Both hooks receive the
        // same context: per-contract wasm/deploy fields are not available at
        // this level (extensions that need them should use compile/deploy/codegen
        // hooks instead).
        let target_dir = workspace
            .target_dir
            .clone()
            .unwrap_or_else(|| workspace_root.join("target"));
        let watch_paths: Vec<PathBuf> = std::iter::once(workspace_root.to_path_buf())
            .chain(packages.iter().cloned())
            .collect();
        let project_ctx = ProjectContext {
            config: None,
            project_root: workspace_root.to_path_buf(),
            env: env_label,
            wasm_out_dir: stellar_build::deps::stellar_wasm_out_dir(&target_dir),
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

        let watcher = Watcher::new(&real, &real, &[]);
        assert!(watcher.is_scaffold_yml(&link.join(crate::config::CONFIG_FILE)));
        assert!(watcher.is_scaffold_yml(&real.join(crate::config::CONFIG_FILE)));
        assert!(!watcher.is_scaffold_yml(&real.join("other.yml")));
    }

    #[test]
    fn rename_over_a_source_file_is_a_change() {
        let dir = tempfile::TempDir::new().unwrap();
        let lib = dir.path().join("lib.rs");
        std::fs::write(&lib, "").unwrap();
        let watcher = Watcher::new(dir.path(), dir.path(), &[]);
        let (tx, mut rx) = mpsc::channel(1);

        // What inotify reports when an editor renames `lib.rs.tmp` over `lib.rs`
        let event = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Name(
            notify::event::RenameMode::To,
        )))
        .add_path(lib);
        watcher.handle_event(&event, &tx);

        assert!(matches!(rx.try_recv(), Ok(Message::FileChanged)));
    }

    /// A frontend at `web/` whose contracts live in a sibling `rust/` cargo
    /// workspace, with each path the tests touch created on disk.
    fn split_layout() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for file in [
            "web/scaffold.yml",
            "web/src/main.rs",
            "rust/Cargo.toml",
            "rust/counter/Cargo.toml",
            "rust/counter/src/lib.rs",
            "rust/target/debug/build/counter/out/gen.rs",
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        (dir, root)
    }

    /// Whether a content change to `path` asks for a rebuild.
    fn triggers(watcher: &Watcher, path: PathBuf) -> bool {
        let (tx, mut rx) = mpsc::channel(1);
        let event = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Data(
            notify::event::DataChange::Content,
        )))
        .add_path(path);
        watcher.handle_event(&event, &tx);
        rx.try_recv().is_ok()
    }

    #[test]
    fn split_layout_rebuilds_on_contract_and_config_changes() {
        let (_dir, root) = split_layout();
        let watcher = Watcher::new(
            &root.join("web"),
            &root.join("rust"),
            &[root.join("rust/counter")],
        );
        for file in [
            "rust/counter/src/lib.rs",
            "rust/counter/Cargo.toml",
            "rust/Cargo.toml",
            "web/scaffold.yml",
        ] {
            assert!(triggers(&watcher, root.join(file)), "{file}");
        }
    }

    #[test]
    fn split_layout_ignores_build_output_and_frontend_sources() {
        let (_dir, root) = split_layout();
        let watcher = Watcher::new(
            &root.join("web"),
            &root.join("rust"),
            &[root.join("rust/counter")],
        );
        for file in [
            "rust/target/debug/build/counter/out/gen.rs",
            "web/src/main.rs",
        ] {
            assert!(!triggers(&watcher, root.join(file)), "{file}");
        }
    }

    #[test]
    fn watches_each_root_once_and_packages_recursively() {
        let (_dir, root) = split_layout();
        let (web, rust, counter) = (
            root.join("web"),
            root.join("rust"),
            root.join("rust/counter"),
        );

        let split = Watcher::new(&web, &rust, std::slice::from_ref(&counter));
        assert_eq!(
            split.watches(),
            vec![
                (web, RecursiveMode::NonRecursive),
                (rust.clone(), RecursiveMode::NonRecursive),
                (counter.clone(), RecursiveMode::Recursive),
            ]
        );

        let together = Watcher::new(&rust, &rust, std::slice::from_ref(&counter));
        assert_eq!(
            together.watches(),
            vec![
                (rust, RecursiveMode::NonRecursive),
                (counter, RecursiveMode::Recursive),
            ]
        );
    }

    #[test]
    fn split_layout_honours_the_cargo_roots_gitignore() {
        let (_dir, root) = split_layout();
        fs::write(root.join("rust/.gitignore"), "gen.rs\n").unwrap();
        fs::write(root.join("rust/counter/src/gen.rs"), "").unwrap();
        let watcher = Watcher::new(
            &root.join("web"),
            &root.join("rust"),
            &[root.join("rust/counter")],
        );

        assert!(!triggers(&watcher, root.join("rust/counter/src/gen.rs")));
        assert!(triggers(&watcher, root.join("rust/counter/src/lib.rs")));
    }

    #[test]
    fn a_crates_gitignore_overrides_the_roots() {
        let (_dir, root) = split_layout();
        fs::write(root.join("rust/.gitignore"), "*.gen.rs\n").unwrap();
        fs::write(root.join("rust/counter/.gitignore"), "!keep.gen.rs\n").unwrap();
        for file in [
            "rust/counter/src/keep.gen.rs",
            "rust/counter/src/drop.gen.rs",
        ] {
            fs::write(root.join(file), "").unwrap();
        }
        let watcher = Watcher::new(
            &root.join("web"),
            &root.join("rust"),
            &[root.join("rust/counter")],
        );

        assert!(triggers(
            &watcher,
            root.join("rust/counter/src/keep.gen.rs")
        ));
        assert!(!triggers(
            &watcher,
            root.join("rust/counter/src/drop.gen.rs")
        ));
    }
}
