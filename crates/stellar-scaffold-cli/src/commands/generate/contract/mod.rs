use cargo_toml::Dependency::Simple;
use cargo_toml::Inheritable::{Inherited, Set};
use cargo_toml::{
    Dependency, DepsSet, InheritedDependencyDetail, Manifest, Product, Publish, Workspace,
};
use clap::Parser;
use flate2::read::GzDecoder;
use reqwest;
use std::collections::HashSet;
use std::num::ParseIntError;
use std::path::PathBuf;
use std::{fs, path::Path};
use stellar_cli::commands::global;
use stellar_cli::print::Print;
use tar::Archive;
use toml::Value::Table;

// Source of the `stellar/<name>` example contracts: upstream
// `stellar/soroban-examples`, pinned to current supported protocol version.
// Both the repo slug and the ref are overridable via env for CI/tests.
// NOTE: upstream stopped tagging releases, so we need to pin commit hash
const SOROBAN_EXAMPLES_SLUG: &str = "stellar/soroban-examples";
const SOROBAN_EXAMPLES_REF: &str = "03d42aa6b973dcf3a453a99d0c6a6e8d25a196e2";
const SOROBAN_EXAMPLES_REPO_ENV: &str = "STELLAR_SCAFFOLD_EXAMPLES_REPO";
const SOROBAN_EXAMPLES_REF_ENV: &str = "STELLAR_SCAFFOLD_EXAMPLES_REF";
const STELLAR_PREFIX: &str = "stellar/";
const OZ_EXAMPLES_REPO: &str = "https://github.com/OpenZeppelin/stellar-contracts/examples";
const OZ_PREFIX: &str = "oz/";
// Keep in step with the `stellar-*` versions in the `stellar-scaffold/ui`
// template's Cargo.toml (checked in CI), or generated examples won't compile.
const LATEST_SUPPORTED_OZ_RELEASE: &str = "v0.8.0";

#[derive(Parser, Debug)]
pub struct Cmd {
    /// Clone contract from `OpenZeppelin` examples or `soroban-examples`
    #[arg(long, conflicts_with_all = ["ls", "from_wizard"])]
    pub from: Option<String>,

    /// List available contract examples
    #[arg(long, conflicts_with_all = ["from", "from_wizard"])]
    pub ls: bool,

    /// Open contract generation wizard in browser
    #[arg(long, conflicts_with_all = ["from", "ls"])]
    pub from_wizard: bool,

    /// Output directory for the generated contract (defaults to contracts/<example-name>)
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Force add contract to existing project (ignoring some errors)
    #[arg(long, conflicts_with_all = ["ls", "from_wizard"])]
    pub force: bool,
}

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Reqwest(#[from] reqwest::Error),
    #[error(transparent)]
    CargoToml(#[from] cargo_toml::Error),
    #[error(transparent)]
    TomlDeserialize(#[from] toml::de::Error),
    #[error(transparent)]
    TomlSerialize(#[from] toml::ser::Error),
    #[error("Git command failed: {0}")]
    GitCloneFailed(String),
    #[error("Example '{0}' not found")]
    ExampleNotFound(String),
    #[error("Example '{0}' not found in OpenZeppelin stellar-contracts")]
    OzExampleNotFound(String),
    #[error("Example '{0}' not found in Stellar soroban-examples")]
    StellarExampleNotFound(String),
    #[error(
        "Invalid Cargo toml file for soroban-example {0}: missing [package] or [dependencies] sections"
    )]
    InvalidCargoToml(String),
    #[error(
        "Invalid workspace toml file in the root of the current directory: missing {0} section\nPlease make sure to run this command from the root of a Scaffold project."
    )]
    InvalidWorkspaceCargoToml(String),
    #[error("Failed to open browser: {0}")]
    BrowserFailed(String),
    #[error("No action specified. Use --from, --ls, or --from-wizard")]
    NoActionSpecified,
    #[error("Destination path {0} already exists. Use --force to overwrite it")]
    PathExists(PathBuf),
    #[error("Failed to update examples cache")]
    UpdateExamplesCache,
    #[error("Failed to fetch workspace Cargo.toml")]
    CargoError,
    #[error(
        "Dependency version mismatch for {0}: example version {1} doesn't match manifest version {2}. Use --force to add it anyway (it may not compile)"
    )]
    DependencyVersionMismatch(String, u32, u32),
    #[error("Missing workspace package")]
    MissingWorkspacePackage,
}

impl Cmd {
    pub async fn run(&self, global_args: &global::Args) -> Result<(), Error> {
        match (&self.from, self.ls, self.from_wizard) {
            (Some(example_name), _, _) => self.clone_example(example_name, global_args).await,
            (_, true, _) => self.list_examples(global_args).await,
            (_, _, true) => open_wizard(global_args),
            _ => Err(Error::NoActionSpecified),
        }
    }

    async fn clone_example(
        &self,
        example_name: &str,
        global_args: &global::Args,
    ) -> Result<(), Error> {
        let printer = Print::new(global_args.quiet);

        printer.infoln(format!("Downloading example '{example_name}'..."));

        let examples_info = self.ensure_cache_updated().await?;

        if example_name.starts_with(OZ_PREFIX) {
            let (_, example_name) = example_name.split_at(3);
            let dest_path = self.output_dir(example_name);
            Self::generate_oz_example(
                example_name,
                &examples_info.oz_examples_path,
                &examples_info.oz_version_tag,
                &dest_path,
                global_args,
                &printer,
            )
        } else if example_name.starts_with(STELLAR_PREFIX) {
            let (_, example_name) = example_name.split_at(8);
            let dest_path = self.output_dir(example_name);
            self.generate_soroban_example(
                example_name,
                &examples_info.soroban_examples_path,
                &dest_path,
                &printer,
            )
        } else {
            Err(Error::ExampleNotFound(example_name.to_owned()))
        }
    }

    fn generate_oz_example(
        example_name: &str,
        repo_cache_path: &Path,
        tag_name: &str,
        dest_path: &Path,
        global_args: &global::Args,
        printer: &Print,
    ) -> Result<(), Error> {
        // Check if the example exists
        let example_source_path = repo_cache_path.join(format!("examples/{example_name}"));
        if !example_source_path.exists() {
            return Err(Error::OzExampleNotFound(example_name.to_string()));
        }

        // Copying merges into an existing directory, which isn't ours to remove
        if dest_path.exists() {
            return Self::copy_oz_example(
                &example_source_path,
                tag_name,
                dest_path,
                global_args,
                printer,
            );
        }
        remove_on_error(
            dest_path,
            Self::copy_oz_example(
                &example_source_path,
                tag_name,
                dest_path,
                global_args,
                printer,
            ),
        )?;

        printer.checkln(format!(
            "Successfully downloaded example '{example_name}' to {}",
            dest_path.display()
        ));
        Self::print_scaffold_yml_hint(dest_path, printer);
        Ok(())
    }

    /// Copy the example into `dest_path` and add its dependencies to the
    /// workspace.
    fn copy_oz_example(
        example_source_path: &Path,
        tag_name: &str,
        dest_path: &Path,
        global_args: &global::Args,
        printer: &Print,
    ) -> Result<(), Error> {
        fs::create_dir_all(dest_path)?;
        Self::copy_directory_contents(example_source_path, dest_path)?;

        // Read and update workspace Cargo.toml
        // Use dest_path (the project's contract directory) rather than
        // example_source_path (the cache) so that `cargo locate-project
        // --workspace` finds the project's Cargo.toml, not the cached
        // OZ repo's workspace.
        let workspace_cargo_path = Self::get_workspace_root(&dest_path.join("Cargo.toml"));
        if let Ok(workspace_cargo_path) = workspace_cargo_path {
            Self::update_workspace_dependencies(
                &workspace_cargo_path,
                example_source_path,
                tag_name,
                global_args,
            )?;
        } else {
            printer.warnln("Warning: No workspace Cargo.toml found in current directory.");
            printer
                .println("   You'll need to manually add required dependencies to your workspace.");
        }
        Ok(())
    }

    fn generate_soroban_example(
        &self,
        example_name: &str,
        repo_cache_path: &Path,
        dest_path: &Path,
        printer: &Print,
    ) -> Result<(), Error> {
        // Check if the example exists
        let example_source_path = repo_cache_path.join(example_name);
        if !example_source_path.exists() {
            return Err(Error::StellarExampleNotFound(example_name.to_string()));
        }
        if dest_path.exists() {
            if self.force {
                printer.warnln(format!(
                    "Overwriting existing directory {}...",
                    dest_path.display()
                ));
                fs::remove_dir_all(dest_path)?;
            } else {
                return Err(Error::PathExists(dest_path.to_owned()));
            }
        }

        remove_on_error(
            dest_path,
            self.copy_soroban_example(&example_source_path, example_name, dest_path, printer),
        )
    }

    /// Copy the example into `dest_path` and adapt its manifest to the
    /// workspace.
    fn copy_soroban_example(
        &self,
        example_source_path: &Path,
        example_name: &str,
        dest_path: &Path,
        printer: &Print,
    ) -> Result<(), Error> {
        fs::create_dir_all(dest_path)?;
        Self::copy_directory_contents(example_source_path, dest_path)?;

        match fs::remove_file(dest_path.join("Cargo.lock")) {
            Ok(..) => {}
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    printer.errorln(format!("Failed to remove Cargo.lock: {e}"));
                }
            }
        }
        match fs::remove_file(dest_path.join("Makefile")) {
            Ok(..) => {}
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    printer.errorln(format!("Failed to remove Makefile: {e}"));
                }
            }
        }

        let example_toml_path = dest_path.join("Cargo.toml");

        let workspace_cargo_path = Self::get_workspace_root(&example_toml_path);
        let Ok(workspace_cargo_path) = workspace_cargo_path else {
            printer.warnln("Warning: No workspace Cargo.toml found in current directory.");
            printer.println("You'll need to manually add contracts to your workspace.");
            return Ok(());
        };

        self.write_new_manifest(
            &workspace_cargo_path,
            &example_toml_path,
            example_name,
            printer,
        )?;

        printer.checkln(format!(
            "Successfully downloaded example '{example_name}' to {}",
            dest_path.display()
        ));
        Self::print_scaffold_yml_hint(dest_path, printer);
        Ok(())
    }

    /// `generate` doesn't touch scaffold.yml, so tell the user how to deploy
    /// the new contract.
    fn print_scaffold_yml_hint(dest_path: &Path, printer: &Print) {
        let package = fs::read_to_string(dest_path.join("Cargo.toml"))
            .ok()
            .and_then(|content| content.parse::<toml::Table>().ok())
            .and_then(|table| {
                table
                    .get("package")?
                    .get("name")?
                    .as_str()
                    .map(String::from)
            });
        let source = package.as_deref().unwrap_or("<package name>");
        printer.infoln(format!(
            "To deploy it, add it under `contracts:` in scaffold.yml with `type: workspace`, \
             `source: {source}` and any constructor `args`."
        ));
    }

    fn write_new_manifest(
        &self,
        workspace_toml_path: &Path,
        example_toml_path: &Path,
        example_name: &str,
        printer: &Print,
    ) -> Result<(), Error> {
        let workspace_manifest = Manifest::from_path(workspace_toml_path)?;
        let Some(workspace) = workspace_manifest.workspace.as_ref() else {
            return Err(Error::InvalidWorkspaceCargoToml(
                "[workspace.package]".to_string(),
            ));
        };
        let Some(workspace_package) = &workspace.package else {
            return Err(Error::MissingWorkspacePackage);
        };

        // Parse the Cargo.toml
        let manifest = cargo_toml::Manifest::from_path(example_toml_path)?;

        let package = manifest
            .package
            .ok_or(Error::InvalidCargoToml(example_name.to_string()))?;
        let name = package.name;

        let mut new_manifest = cargo_toml::Manifest::from_str(
            format!(
                "[package]
        name = \"{name}\""
            )
            .as_str(),
        )?;

        // Create new package metadata
        let mut new_package = new_manifest.package.unwrap();
        new_package.description = package.description;
        if workspace_package.version.is_some() {
            new_package.version = Inherited;
        } else {
            new_package.version = package.version;
        }
        if workspace_package.edition.is_none() {
            return Err(Error::InvalidWorkspaceCargoToml(
                "[workspace.package.edition]".to_string(),
            ));
        }
        new_package.edition = Inherited;
        if workspace_package.license.is_some() {
            new_package.license = Some(Inherited);
        }
        if workspace_package.repository.is_some() {
            new_package.repository = Some(Inherited);
        }
        new_package.publish = Set(Publish::Flag(false));

        let mut table = toml::Table::new();
        table.insert("cargo_inherit".to_string(), toml::Value::Boolean(true));
        new_package.metadata = Some(Table(table));

        // Copy over a lib section
        let lib = Product {
            crate_type: vec!["cdylib".to_string()],
            doctest: false,
            ..Default::default()
        };

        new_manifest.lib = Some(lib);

        // TODO: We might want to check rust version here as well, but it's not very trivial.
        // Someone may use a nightly version and we always fail the check because technically the versions aren't the same
        // We could just print a warning if there's a version mismatch

        let mut dependencies = manifest.dependencies;
        let mut new_workspace_dependencies = workspace.dependencies.clone();
        self.inherit_dependencies(printer, &mut new_workspace_dependencies, &mut dependencies)?;
        new_manifest.dependencies = dependencies;

        let mut dev_dependencies = manifest.dev_dependencies;
        self.inherit_dependencies(
            printer,
            &mut new_workspace_dependencies,
            &mut dev_dependencies,
        )?;
        new_manifest.dev_dependencies = dev_dependencies;

        new_manifest.package = Some(new_package);

        let toml_string = toml::to_string_pretty(&new_manifest)?;
        fs::write(example_toml_path, toml_string)?;

        let new_workspace = Workspace {
            dependencies: new_workspace_dependencies,
            ..workspace.clone()
        };
        let new_workspace_manifest = Manifest {
            workspace: Some(new_workspace),
            ..workspace_manifest
        };
        let toml_string = toml::to_string_pretty(&new_workspace_manifest)?;
        fs::write(workspace_toml_path, toml_string)?;

        Ok(())
    }

    fn inherit_dependencies(
        &self,
        printer: &Print,
        workspace_dependencies: &mut DepsSet,
        dependencies: &mut DepsSet,
    ) -> Result<(), Error> {
        let mut new_dependencies = vec![];
        for (dependency_name, example_dep) in dependencies.iter() {
            // This nested if statement gets the major dependency version from the workspace Cargo.toml
            // and from the example Cargo.toml and checks that they are equal.
            // If it fails, it simply prints a warning. But a mismatch is detected,
            // it exits with an error (overridable by --force)
            if let Some(manifest_dep) = workspace_dependencies.get(dependency_name) {
                if let Some(example_major) = Self::try_get_major_version(example_dep)
                    && let Some(manifest_major) = Self::try_get_major_version(manifest_dep)
                {
                    // Check major versions are equal
                    if example_major != manifest_major {
                        if self.force {
                            printer.warnln(format!("Example {dependency_name} dependency version doesn't match manifest version (example might not compile)"));
                        } else {
                            return Err(Error::DependencyVersionMismatch(
                                dependency_name.clone(),
                                example_major,
                                manifest_major,
                            ));
                        }
                    }
                } else {
                    printer.warnln(format!("Workspace or an example Cargo.toml's {dependency_name} dependency version couldn't be parsed, skipping example version validation (if there's a mismatch it might not compile)"));
                }
            } else {
                workspace_dependencies.insert(dependency_name.clone(), example_dep.clone());

                printer.infoln(format!(
                    "Updating workspace Cargo.toml with new dependency {dependency_name}."
                ));
            }

            let mut optional = false;
            let mut features = vec![];

            // Copy details from the example dependency
            if let Dependency::Detailed(detail) = example_dep {
                optional = detail.optional;
                features.clone_from(&detail.features);
            }

            new_dependencies.push((
                dependency_name.clone(),
                Dependency::Inherited(InheritedDependencyDetail {
                    workspace: true,
                    optional,
                    features,
                }),
            ));
        }
        dependencies.extend(new_dependencies);
        Ok(())
    }

    fn try_get_major_version(dependency: &Dependency) -> Option<u32> {
        match dependency {
            Simple(version) => {
                if let Some(Ok(example_version)) = Self::manifest_version_to_major(version) {
                    return Some(example_version);
                }
            }
            Dependency::Inherited(_) => {}
            Dependency::Detailed(detail) => {
                if let Some(version) = &detail.version
                    && let Some(Ok(example_version)) = Self::manifest_version_to_major(version)
                {
                    return Some(example_version);
                }
            }
        }
        None
    }

    fn manifest_version_to_major(manifest_dep: &str) -> Option<Result<u32, ParseIntError>> {
        manifest_dep
            .split('.')
            .next()
            .map(|s| s.chars().filter(char::is_ascii_digit).collect::<String>())
            .map(|s| s.parse::<u32>())
    }

    fn update_workspace_dependencies(
        workspace_path: &Path,
        example_path: &Path,
        tag: &str,
        global_args: &global::Args,
    ) -> Result<(), Error> {
        let printer = Print::new(global_args.quiet);

        let example_cargo_content = fs::read_to_string(example_path.join("Cargo.toml"))?;
        let deps = Self::extract_workspace_dependencies(&example_cargo_content)?;
        if deps.is_empty() {
            return Ok(());
        }
        let oz_deps = Self::oz_workspace_dependencies(example_path);

        // Parse the workspace Cargo.toml
        let mut manifest = cargo_toml::Manifest::from_path(workspace_path)?;

        // Ensure workspace.dependencies exists
        if manifest.workspace.is_none() {
            // Create a minimal workspace with just what we need
            let workspace_toml = r"
[workspace]
members = []

[workspace.dependencies]
";
            let workspace: cargo_toml::Workspace<toml::Value> = toml::from_str(workspace_toml)?;
            manifest.workspace = Some(workspace);
        }
        let workspace = manifest.workspace.as_mut().unwrap();

        let mut workspace_deps = workspace.dependencies.clone();

        // OZ publishes its packages to crates.io under the release version, so
        // depend on that rather than on the git tag. This matches how the UI
        // template declares them and avoids mixing git and registry sources.
        let version = tag.trim_start_matches('v');

        let mut added_deps = Vec::new();
        let mut updated_deps = Vec::new();

        for dep in deps {
            // What the example was written against: the OZ release for its
            // own packages, otherwise the OZ workspace's declaration.
            let expected = if dep.starts_with("stellar-") {
                Simple(version.to_string())
            } else if let Some(oz_dep) = oz_deps.get(&dep) {
                oz_dep.clone()
            } else {
                continue;
            };

            match workspace_deps.get(&dep) {
                None => {
                    workspace_deps.insert(dep.clone(), expected);
                    added_deps.push(dep);
                }
                // Git dependency on another OZ tag, as written by older CLI versions
                Some(Dependency::Detailed(detail))
                    if detail.git.is_some()
                        && detail.tag.as_ref().is_some_and(|existing| existing != tag) =>
                {
                    let old_tag = detail.tag.clone().unwrap_or_default();
                    workspace_deps.insert(dep.clone(), expected);
                    updated_deps.push((dep, old_tag));
                }
                Some(existing) => {
                    if let Some(expected_version) = expected.req().split(',').next()
                        && Self::is_incompatible_version(existing, expected_version.trim())
                    {
                        printer.warnln(format!(
                            "Workspace {dep} version doesn't match the example's {expected_version} (example might not compile)."
                        ));
                        printer.println(format!(
                            "   Set {dep} = \"{expected_version}\" in [workspace.dependencies] to use this example."
                        ));
                    }
                }
            }
        }

        if !added_deps.is_empty() || !updated_deps.is_empty() {
            workspace.dependencies = workspace_deps;
            // Write the updated manifest back to file
            let toml_string = toml::to_string_pretty(&manifest)?;
            fs::write(workspace_path, toml_string)?;

            if !added_deps.is_empty() {
                printer.infoln("Added the following dependencies to workspace:");
                for dep in added_deps {
                    printer.println(format!("   • {dep}"));
                }
            }

            if !updated_deps.is_empty() {
                printer.infoln("Updated the following dependencies:");
                for (dep, old_tag) in updated_deps {
                    printer.println(format!("   • {dep}: {old_tag} -> {version}"));
                }
            }
        }

        Ok(())
    }

    /// Whether a workspace dependency's version requirement excludes the OZ
    /// release `version`. Unparseable or version-less (path/git) dependencies
    /// are left to the user and never reported.
    fn is_incompatible_version(dependency: &Dependency, version: &str) -> bool {
        let requirement = match dependency {
            Simple(requirement) => Some(requirement),
            Dependency::Detailed(detail) if detail.git.is_none() && detail.path.is_none() => {
                detail.version.as_ref()
            }
            _ => None,
        };
        let (Some(requirement), Ok(version)) = (requirement, semver::Version::parse(version))
        else {
            return false;
        };
        semver::VersionReq::parse(requirement).is_ok_and(|req| !req.matches(&version))
    }

    /// Names of the dependencies (including dev-dependencies) the example
    /// inherits from its workspace.
    fn extract_workspace_dependencies(cargo_toml_content: &str) -> Result<Vec<String>, Error> {
        let manifest: cargo_toml::Manifest = toml::from_str(cargo_toml_content)?;

        let mut deps: Vec<String> = manifest
            .dependencies
            .iter()
            .chain(&manifest.dev_dependencies)
            .filter(|(_, dep)| match dep {
                Dependency::Inherited(_) => true,
                Dependency::Detailed(detail) => detail.inherited,
                Simple(_) => false,
            })
            .map(|(name, _)| name.clone())
            .collect();
        deps.sort();
        deps.dedup();
        Ok(deps)
    }

    /// `[workspace.dependencies]` of the OZ repository the example came from.
    fn oz_workspace_dependencies(example_path: &Path) -> DepsSet {
        let Some(root) = example_path.ancestors().nth(2) else {
            return DepsSet::new();
        };
        fs::read_to_string(root.join("Cargo.toml"))
            .ok()
            .and_then(|content| content.parse::<toml::Table>().ok())
            .and_then(|mut table| table.remove("workspace"))
            .and_then(|mut workspace| workspace.as_table_mut()?.remove("dependencies"))
            .and_then(|deps| deps.try_into().ok())
            .unwrap_or_default()
    }

    fn examples_list(examples_path: PathBuf) -> Result<Vec<String>, Error> {
        let mut examples: Vec<String> = if examples_path.exists() {
            fs::read_dir(examples_path)?
                .filter_map(std::result::Result::ok)
                .filter(|entry| entry.path().is_dir())
                .filter_map(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .map(std::string::ToString::to_string)
                })
                .collect()
        } else {
            Vec::new()
        };

        examples.sort();

        Ok(examples)
    }

    async fn list_examples(&self, global_args: &global::Args) -> Result<(), Error> {
        let printer = Print::new(global_args.quiet);

        let examples_info = self.ensure_cache_updated().await?;

        printer.infoln("Fetching available contract examples...");

        let oz_examples_path = examples_info.oz_examples_path.join("examples");

        let oz_examples = Self::examples_list(oz_examples_path)?;
        let soroban_examples = Self::examples_list(examples_info.soroban_examples_path)?;

        printer.println("\nAvailable contract examples:");
        printer.println("────────────────────────────────");
        printer.println(format!(
            "From https://github.com/{}:",
            Self::soroban_examples_slug()
        ));

        for example in &soroban_examples {
            printer.println(format!("  📁 {STELLAR_PREFIX}{example}"));
        }

        printer.println("────────────────────────────────");
        printer.println(format!("From {OZ_EXAMPLES_REPO}"));

        for example in &oz_examples {
            printer.println(format!("  📁 {OZ_PREFIX}{example}"));
        }

        printer.println("\nUsage:");
        printer.println("   stellar scaffold generate contract --from <example-name>");
        printer.println(
            "   Example (soroban-examples): stellar scaffold generate contract --from stellar/hello_world",
        );
        printer.println("   Example (OpenZeppelin examples): stellar scaffold generate contract --from oz/nft-royalties");

        Ok(())
    }

    /// `org/repo` slug for the soroban examples source, overridable via env.
    fn soroban_examples_slug() -> String {
        std::env::var(SOROBAN_EXAMPLES_REPO_ENV)
            .unwrap_or_else(|_| SOROBAN_EXAMPLES_SLUG.to_string())
    }

    /// Git ref (tag) of the soroban examples to fetch, overridable via env.
    fn soroban_examples_ref() -> String {
        std::env::var(SOROBAN_EXAMPLES_REF_ENV).unwrap_or_else(|_| SOROBAN_EXAMPLES_REF.to_string())
    }

    async fn cache_oz_repository(repo_cache_path: &Path, tag_name: &str) -> Result<(), Error> {
        Self::cache_repository("OpenZeppelin/stellar-contracts", repo_cache_path, tag_name).await
    }

    async fn cache_soroban_examples_repository(
        repo_cache_path: &Path,
        tag_name: &str,
    ) -> Result<(), Error> {
        Self::cache_repository(&Self::soroban_examples_slug(), repo_cache_path, tag_name).await
    }

    fn filter_soroban_examples_repository(repo_cache_path: &Path) -> Result<(), Error> {
        // Examples `generate contract` can't scaffold: `workspace` and
        // `atomic_multiswap` import other contracts; `groth16_verifier` is a
        // nested multi-contract workspace (no top-level package), which this
        // command doesn't support.
        let ignore_list = HashSet::from(["workspace", "atomic_multiswap", "groth16_verifier"]);
        let rd = repo_cache_path.read_dir()?;
        for path in rd {
            let path = path?.path();
            if !path.is_dir() {
                fs::remove_file(path)?;
            } else if path.is_dir() {
                // Remove ignored files and directories
                if let Some(path_file_name) = path.file_name()
                    && let Some(path_file_name) = path_file_name.to_str()
                    && ignore_list.contains(path_file_name)
                {
                    fs::remove_dir_all(path)?;
                    continue;
                }

                // Remove hidden directories (e.g. .git)
                if path.starts_with(".") {
                    fs::remove_dir_all(path)?;
                } else {
                    // Only allow simple examples for now (where Cargo.toml exists in the root)
                    let rd = path.read_dir()?;
                    let mut is_simple_example = false;
                    for entry in rd {
                        let entry = entry?;
                        if entry.path().is_file() && entry.file_name() == "Cargo.toml" {
                            is_simple_example = true;
                        }
                    }
                    if !is_simple_example {
                        fs::remove_dir_all(path)?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn cache_repository(
        repo: &str,
        repo_cache_path: &Path,
        tag_name: &str,
    ) -> Result<(), Error> {
        // Download and extract the specific tag directly
        Self::download_and_extract_tag(repo, repo_cache_path, tag_name).await?;

        if repo_cache_path.read_dir()?.next().is_none() {
            return Err(Error::GitCloneFailed(format!(
                "Failed to download repository release {tag_name} to cache"
            )));
        }

        Ok(())
    }

    async fn download_and_extract_tag(
        repo: &str,
        dest_path: &Path,
        tag_name: &str,
    ) -> Result<(), Error> {
        let url = format!("https://github.com/{repo}/archive/{tag_name}.tar.gz",);

        // Download the tar.gz file
        let client = reqwest::Client::new();
        let response = client
            .get(&url)
            .header("User-Agent", "stellar-scaffold-cli")
            .send()
            .await?;

        if !response.status().is_success() {
            return Err(Error::GitCloneFailed(format!(
                "Failed to download release {tag_name} from {url}: HTTP {}",
                response.status()
            )));
        }

        // Get the response bytes
        let bytes = response.bytes().await?;

        // Extract next to the destination and move it into place once complete,
        // so an interrupted download never leaves a cache entry that looks valid.
        let final_path = dest_path.to_path_buf();
        let dest_path = dest_path.with_extension("partial");
        if dest_path.exists() {
            fs::remove_dir_all(&dest_path)?;
        }
        fs::create_dir_all(&dest_path)?;

        // Extract the tar.gz in a blocking task to avoid blocking the async runtime
        let extract_path = dest_path.clone();
        tokio::task::spawn_blocking(move || {
            let dest_path = extract_path;
            let tar = GzDecoder::new(std::io::Cursor::new(bytes));
            let mut archive = Archive::new(tar);

            for entry in archive.entries()? {
                let mut entry = entry?;
                let path = entry.path()?;

                // Strip the root directory (stellar-contracts-{tag}/)
                let stripped_path = path.components().skip(1).collect::<std::path::PathBuf>();

                if stripped_path.as_os_str().is_empty() {
                    continue;
                }

                let dest_file_path = dest_path.join(&stripped_path);

                if entry.header().entry_type().is_dir() {
                    std::fs::create_dir_all(&dest_file_path)?;
                } else {
                    if let Some(parent) = dest_file_path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    entry.unpack(&dest_file_path)?;
                }
            }

            Ok::<(), std::io::Error>(())
        })
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?
        .map_err(Error::Io)?;

        fs::rename(&dest_path, &final_path)?;
        Ok(())
    }

    async fn ensure_cache_updated(&self) -> Result<ExamplesInfo, Error> {
        let cache_dir = dirs::cache_dir().ok_or_else(|| {
            Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Cache directory not found",
            ))
        })?;

        let cli_cache_path = cache_dir.join("stellar-scaffold-cli");

        let oz_cache_path = cli_cache_path.join("openzeppelin-stellar-contracts");
        let soroban_examples_cache_path = cli_cache_path.join("soroban_examples");

        // No fallback to other cached versions: examples from an older OZ
        // release don't compile against the versions the CLI adds.
        Self::update_cache(&oz_cache_path, &soroban_examples_cache_path).await
    }

    /// Make sure the pinned OZ release and soroban-examples ref are in the
    /// cache. Both refs are fixed, so nothing is fetched once they're cached.
    async fn update_cache(
        oz_cache_path: &Path,
        soroban_examples_cache_path: &Path,
    ) -> Result<ExamplesInfo, Error> {
        let oz_tag_name = LATEST_SUPPORTED_OZ_RELEASE.to_string();
        let oz_repo_cache_path = oz_cache_path.join(&oz_tag_name);
        if !oz_repo_cache_path.exists() {
            Self::cache_oz_repository(&oz_repo_cache_path, &oz_tag_name).await?;
        }

        let tag_name = Self::soroban_examples_ref();
        let soroban_examples_cache_path = soroban_examples_cache_path.join(&tag_name);
        if !soroban_examples_cache_path.exists() {
            Self::cache_soroban_examples_repository(&soroban_examples_cache_path, &tag_name)
                .await?;
            Self::filter_soroban_examples_repository(&soroban_examples_cache_path)?;
        }

        Ok(ExamplesInfo {
            oz_examples_path: oz_repo_cache_path,
            oz_version_tag: oz_tag_name,
            soroban_examples_path: soroban_examples_cache_path,
            soroban_version_tag: tag_name,
        })
    }

    fn copy_directory_contents(source: &Path, dest: &Path) -> Result<(), Error> {
        let copy_options = fs_extra::dir::CopyOptions::new()
            .overwrite(true)
            .content_only(true);

        fs_extra::dir::copy(source, dest, &copy_options)
            .map_err(|e| Error::Io(std::io::Error::other(e)))?;

        Ok(())
    }

    /// Find the workspace root manifest for the package at `path` the way
    /// cargo does: the nearest ancestor `Cargo.toml` with a `[workspace]`
    /// table. This deliberately avoids `cargo locate-project`, which parses
    /// the new package's manifest and fails while the workspace is still
    /// missing the dependencies it inherits.
    fn get_workspace_root(path: &Path) -> Result<PathBuf, Error> {
        path.parent()
            .into_iter()
            .flat_map(Path::ancestors)
            .map(|dir| dir.join("Cargo.toml"))
            .find(|manifest| {
                fs::read_to_string(manifest)
                    .ok()
                    .and_then(|content| content.parse::<toml::Table>().ok())
                    .is_some_and(|table| table.contains_key("workspace"))
            })
            .ok_or(Error::CargoError)
    }

    fn output_dir(&self, example_name: &str) -> PathBuf {
        PathBuf::from("contracts").join(
            self.output
                .as_deref()
                .unwrap_or_else(|| Path::new(example_name)),
        )
    }
}

/// Remove `dest_path` if `result` failed, so cargo, which globs
/// `contracts/*` into the workspace, never builds a half-integrated example.
fn remove_on_error(dest_path: &Path, result: Result<(), Error>) -> Result<(), Error> {
    if result.is_err() {
        let _ = fs::remove_dir_all(dest_path);
    }
    result
}

struct ExamplesInfo {
    oz_examples_path: PathBuf,
    oz_version_tag: String,
    soroban_examples_path: PathBuf,
    #[allow(dead_code)] // TODO: remove if not used
    soroban_version_tag: String,
}

fn open_wizard(global_args: &global::Args) -> Result<(), Error> {
    let printer = Print::new(global_args.quiet);

    printer.infoln("Opening OpenZeppelin Contract Wizard...");

    let url = "https://wizard.openzeppelin.com/stellar";

    webbrowser::open(url)
        .map_err(|e| Error::BrowserFailed(format!("Failed to open browser: {e}")))?;

    printer.checkln("Opened Contract Wizard in your default browser");
    printer.println("\nInstructions:");
    printer.println("   1. Configure your contract in the wizard");
    printer.println("   2. Click 'Download' to get your contract files");
    printer.println("   3. Extract the downloaded ZIP file");
    printer.println("   4. Move the contract folder to your contracts/ directory");
    printer.println("   5. Add the contract to your workspace Cargo.toml if needed");
    printer.println(
        "   6. Add it under `contracts:` in scaffold.yml (type: workspace) with any constructor args",
    );
    printer.infoln(
        "The wizard will generate a complete Soroban contract with your selected features!",
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::mock;

    fn create_test_cmd(from: Option<String>, ls: bool, from_wizard: bool) -> Cmd {
        Cmd {
            from,
            ls,
            from_wizard,
            output: None,
            force: false,
        }
    }

    #[tokio::test]
    #[ignore = "requires additional setup beyond HTTP mock"]
    async fn test_ls_command() {
        let cmd = create_test_cmd(None, true, false);
        let global_args = global::Args::default();

        let _m = mock(
            "GET",
            "/repos/OpenZeppelin/stellar-contracts/contents/examples",
        )
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"[{"name": "example1", "type": "dir"}, {"name": "example2", "type": "dir"}]"#)
        .create();

        let result = cmd.run(&global_args).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_cached_pinned_release_used_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let oz = dir.path().join("oz");
        let soroban = dir.path().join("soroban");
        // A stale release from an older CLI must be ignored.
        fs::create_dir_all(oz.join("v0.6.0")).unwrap();
        fs::create_dir_all(oz.join(LATEST_SUPPORTED_OZ_RELEASE)).unwrap();
        fs::create_dir_all(soroban.join(Cmd::soroban_examples_ref())).unwrap();

        let info = Cmd::update_cache(&oz, &soroban).await.unwrap();
        assert_eq!(info.oz_version_tag, LATEST_SUPPORTED_OZ_RELEASE);
        assert_eq!(info.oz_examples_path, oz.join(LATEST_SUPPORTED_OZ_RELEASE));
    }

    #[tokio::test]
    async fn test_no_action_specified() {
        let cmd = create_test_cmd(None, false, false);
        let global_args = global::Args::default();
        let result = cmd.run(&global_args).await;
        assert!(matches!(result, Err(Error::NoActionSpecified)));
    }

    // A project workspace at the root, plus a cached OZ repository with one
    // example at `oz/examples/ex`.
    fn write_oz_fixture(workspace_deps: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            format!(
                "[workspace]\nmembers = [\"contracts/*\"]\n\n[workspace.dependencies]\n{workspace_deps}"
            ),
        )
        .unwrap();
        let oz = dir.path().join("oz");
        let example = oz.join("examples/ex");
        fs::create_dir_all(&example).unwrap();
        fs::write(
            oz.join("Cargo.toml"),
            "[workspace]\nmembers = [\"examples/*\"]\n\n[workspace.dependencies]\n\
             soroban-sdk = \"28.0.0\"\n\
             hex-literal = \"1.0.0\"\n\
             stellar-tokens = { path = \"packages/tokens\", version = \"0.8.0\" }\n",
        )
        .unwrap();
        fs::write(
            example.join("Cargo.toml"),
            "[package]\nname = \"ex\"\nversion = \"0.0.0\"\n\n[dependencies]\n\
             soroban-sdk = { workspace = true }\n\
             stellar-macros = { workspace = true }\n\
             stellar-tokens = { workspace = true }\n\n\
             [dev-dependencies]\n\
             hex-literal = { workspace = true }\n\
             soroban-sdk = { workspace = true, features = [\"testutils\"] }\n",
        )
        .unwrap();
        dir
    }

    fn workspace_deps_after_update(workspace_deps: &str) -> DepsSet {
        let dir = write_oz_fixture(workspace_deps);
        let workspace_path = dir.path().join("Cargo.toml");
        Cmd::update_workspace_dependencies(
            &workspace_path,
            &dir.path().join("oz/examples/ex"),
            "v0.8.0",
            &global::Args::default(),
        )
        .unwrap();
        Manifest::from_path(&workspace_path)
            .unwrap()
            .workspace
            .unwrap()
            .dependencies
    }

    #[test]
    fn test_oz_example_dev_dependencies_added_from_oz_workspace() {
        let deps = workspace_deps_after_update("soroban-sdk = \"28.0.0\"\n");
        assert_eq!(deps["hex-literal"], Simple("1.0.0".to_string()));
    }

    #[test]
    fn test_workspace_root_found_before_dependencies_exist() {
        let dir = write_oz_fixture("");
        let contract = dir.path().join("contracts/ex");
        fs::create_dir_all(&contract).unwrap();
        fs::copy(
            dir.path().join("oz/examples/ex/Cargo.toml"),
            contract.join("Cargo.toml"),
        )
        .unwrap();
        assert_eq!(
            Cmd::get_workspace_root(&contract.join("Cargo.toml")).unwrap(),
            dir.path().join("Cargo.toml")
        );
    }

    #[test]
    fn test_oz_deps_added_as_crates_io_versions() {
        let deps = workspace_deps_after_update("soroban-sdk = \"28.0.0\"\n");
        assert_eq!(deps["stellar-tokens"], Simple("0.8.0".to_string()));
        assert_eq!(deps["stellar-macros"], Simple("0.8.0".to_string()));
    }

    #[test]
    fn test_oz_git_tag_deps_updated_to_release_version() {
        let deps = workspace_deps_after_update(
            "stellar-tokens = { git = \"https://github.com/OpenZeppelin/stellar-contracts\", tag = \"v0.6.0\" }\n",
        );
        assert_eq!(deps["stellar-tokens"], Simple("0.8.0".to_string()));
    }

    #[test]
    fn test_oz_existing_version_deps_left_alone() {
        let deps = workspace_deps_after_update("stellar-tokens = \"0.7.2\"\n");
        assert_eq!(deps["stellar-tokens"], Simple("0.7.2".to_string()));
    }

    #[test]
    fn test_soroban_example_removed_when_dependencies_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"contracts/*\"]\n\n[workspace.package]\nedition = \"2024\"\n\n\
             [workspace.dependencies]\nsoroban-sdk = \"27.0.0\"\n",
        )
        .unwrap();
        let example = dir.path().join("cache/hello_world");
        fs::create_dir_all(example.join("src")).unwrap();
        fs::write(example.join("src/lib.rs"), "").unwrap();
        fs::write(
            example.join("Cargo.toml"),
            "[package]\nname = \"hello\"\nversion = \"0.0.0\"\n\n[dependencies]\nsoroban-sdk = \"28.0.0\"\n",
        )
        .unwrap();

        let dest = dir.path().join("contracts/hello_world");
        let result = create_test_cmd(None, false, false).generate_soroban_example(
            "hello_world",
            &dir.path().join("cache"),
            &dest,
            &Print::new(true),
        );
        assert!(matches!(
            result,
            Err(Error::DependencyVersionMismatch(_, 28, 27))
        ));
        assert!(!dest.exists());
    }

    #[test]
    fn test_is_incompatible_version() {
        let incompatible =
            |req: &str| Cmd::is_incompatible_version(&Simple(req.to_string()), "0.8.0");
        assert!(!incompatible("0.8.0"));
        assert!(!incompatible("0.8"));
        assert!(incompatible("0.7.2"));
        assert!(incompatible("0.6.0"));
        assert!(!incompatible("not a version"));
    }
}
