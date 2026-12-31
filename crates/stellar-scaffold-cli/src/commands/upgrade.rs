use crate::arg_parsing::{ArgParser, ConstructorArg};
use crate::config::{CONFIG_FILE, edit};
use clap::Parser;
use degit::degit;
use std::fmt::Write as _;
use std::fs;
use std::fs::{metadata, read_dir, write};
use std::io;
use std::path::{Path, PathBuf};
use stellar_cli::commands::global::Args;

use crate::{arg_parsing, commands::build, commands::init::instantiate, commands::init::ui_repo};
use stellar_cli::print::Print;

/// A command to upgrade an existing Soroban workspace to a scaffold project
#[derive(Parser, Debug, Clone)]
pub struct Cmd {
    /// The path to the existing workspace (defaults to current directory)
    #[arg(default_value = ".")]
    pub workspace_path: PathBuf,
    /// Skip the prompt to fill in constructor arguments
    #[arg(long)]
    pub skip_prompt: bool,
    /// Framework for the frontend (e.g. `react`). Omit to choose interactively.
    #[arg(long)]
    pub template: Option<String>,
}

/// Errors that can occur during upgrade
#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("Failed to clone template: {0}")]
    DegitError(String),
    #[error("Workspace path contains invalid UTF-8 characters and cannot be converted to a string")]
    InvalidWorkspacePathEncoding,
    #[error("IO error: {0}")]
    IoError(#[from] io::Error),
    #[error("No Cargo.toml found in workspace path")]
    NoCargoToml,
    #[error("No contracts/ directory found in workspace path")]
    NoContractsDirectory,
    #[error("Invalid package name in Cargo.toml")]
    InvalidPackageName,
    #[error("Failed to deserialize TOML: {0}")]
    TomlDeserializeError(#[from] toml::de::Error),
    #[error(transparent)]
    BuildError(#[from] build::Error),
    #[error("Failed to get constructor arguments: {0:?}")]
    ConstructorArgsError(arg_parsing::Error),
    #[error("WASM file not found for contract '{0}'. Please build the contract first.")]
    WasmFileNotFound(String),
    #[error(transparent)]
    Clap(#[from] clap::Error),
    #[error(transparent)]
    SorobanSpecTools(#[from] soroban_spec_tools::contract::Error),
    #[error(transparent)]
    CopyError(#[from] fs_extra::error::Error),
    #[error(transparent)]
    Instantiate(#[from] instantiate::Error),
    #[error("Framework selection cancelled")]
    Cancelled,
    #[error("Couldn't add contracts to the template's {CONFIG_FILE}")]
    ScaffoldYmlEdit,
}

impl Cmd {
    /// Run the upgrade command
    ///
    /// # Example:
    ///
    /// ```
    /// /// From the command line
    /// stellar scaffold upgrade /path/to/workspace
    /// ```
    pub async fn run(
        &self,
        global_args: &stellar_cli::commands::global::Args,
    ) -> Result<(), Error> {
        let printer = Print::new(global_args.quiet);

        printer.infoln(format!(
            "Upgrading Soroban workspace to scaffold project in {}",
            self.workspace_path.display()
        ));

        // Validate workspace
        self.validate_workspace()?;

        // Create temporary directory for frontend template
        let temp_dir = tempfile::tempdir().map_err(Error::IoError)?;
        let temp_path = temp_dir.path();

        printer.infoln("Downloading frontend template...");
        Self::clone_frontend_template(temp_path).await?;

        // Collapse the UI monorepo to a single chosen framework before copying:
        // `instantiate` promotes `templates/<fw>` to `app/`, drops the rest, and
        // rewrites the root workspaces.
        let framework = self.select_framework(temp_path)?;
        printer.infoln(format!("Using {framework} template..."));
        instantiate::instantiate(temp_path, &framework)?;

        printer.infoln("Copying frontend files...");
        self.copy_frontend_files(temp_path)?;

        printer.infoln("Setting up environment file...");
        self.setup_env_file()?;

        self.create_scaffold_yml(temp_path, global_args, &printer)
            .await?;

        printer.checkln(format!(
            "Workspace successfully upgraded to scaffold project at {}",
            self.workspace_path.display()
        ));

        Ok(())
    }

    fn validate_workspace(&self) -> Result<(), Error> {
        // Check for Cargo.toml
        let cargo_toml = self.workspace_path.join("Cargo.toml");
        if !cargo_toml.exists() {
            return Err(Error::NoCargoToml);
        }

        // Check for contracts/ directory
        let contracts_dir = self.workspace_path.join("contracts");
        if !contracts_dir.exists() {
            return Err(Error::NoContractsDirectory);
        }

        Ok(())
    }

    /// Resolve the framework: explicit `--template`, the only one available, or
    /// an interactive pick (falls back to the first when `--skip-prompt`).
    fn select_framework(&self, temp_path: &Path) -> Result<String, Error> {
        if let Some(template) = &self.template {
            return Ok(template.clone());
        }
        let available = instantiate::enumerate_templates(temp_path)?;
        if self.skip_prompt || available.len() <= 1 {
            return available.into_iter().next().ok_or(Error::Cancelled);
        }
        let index = dialoguer::Select::with_theme(&dialoguer::theme::ColorfulTheme::default())
            .with_prompt("Pick a framework")
            .items(&available)
            .default(0)
            .interact()
            .map_err(|_| Error::Cancelled)?;
        available.into_iter().nth(index).ok_or(Error::Cancelled)
    }

    async fn clone_frontend_template(temp_path: &Path) -> Result<(), Error> {
        let temp_str = temp_path
            .to_str()
            .ok_or(Error::InvalidWorkspacePathEncoding)?
            .to_owned();

        // degit runs its own runtime, which panics if dropped inside ours
        let dest = temp_str.clone();
        tokio::task::spawn_blocking(move || degit(&ui_repo(), &dest))
            .await
            .expect("Blocking task panicked");

        if metadata(temp_path).is_err() || read_dir(temp_path)?.next().is_none() {
            return Err(Error::DegitError(format!(
                "Failed to clone template into {temp_str}: directory is empty or missing",
            )));
        }

        Ok(())
    }

    fn copy_frontend_files(&self, temp_path: &Path) -> Result<(), Error> {
        // Files and directories to skip (don't copy from template)
        // `scaffold.yml` lists the template's contracts; it's written separately
        let skip_items = ["contracts", "environments.toml", CONFIG_FILE, "Cargo.toml"];

        // Copy all items from template except the ones we want to skip
        for entry in read_dir(temp_path)? {
            let entry = entry?;
            let item_name = entry.file_name();

            // Skip items that shouldn't be copied
            if let Some(name_str) = item_name.to_str()
                && skip_items.contains(&name_str)
            {
                continue;
            }

            let src = entry.path();
            let dest = self.workspace_path.join(&item_name);

            // Don't overwrite existing files/directories
            if dest.exists() {
                continue;
            }

            if src.is_dir() {
                let copy_options = fs_extra::dir::CopyOptions::new()
                    .overwrite(false) // Don't overwrite existing files
                    .skip_exist(true); // Skip files that already exist

                fs_extra::dir::copy(&src, &self.workspace_path, &copy_options)?;
            } else {
                let copy_options = fs_extra::file::CopyOptions::new().overwrite(false); // Don't overwrite existing files

                fs_extra::file::copy(&src, &dest, &copy_options)?;
            }
        }

        Ok(())
    }

    /// Write `scaffold.yml` from the template's, with its contracts replaced
    /// by the workspace's own crates. A project that already has a config is
    /// left alone.
    async fn create_scaffold_yml(
        &self,
        temp_path: &Path,
        global_args: &stellar_cli::commands::global::Args,
        printer: &Print,
    ) -> Result<(), Error> {
        let config_path = self.workspace_path.join(CONFIG_FILE);
        for existing in [CONFIG_FILE, "environments.toml"] {
            if self.workspace_path.join(existing).exists() {
                printer.infoln(format!("Keeping existing {existing}"));
                return Ok(());
            }
        }

        printer.infoln(format!("Creating {CONFIG_FILE}..."));
        let contracts = self.discover_contracts(global_args)?;

        // Build contracts to get WASM files for constructor arg analysis
        self.build_contracts(global_args).await?;

        let contracts = contracts
            .into_iter()
            .map(|name| {
                let args = self.get_constructor_args(&name)?;
                Ok((name, args))
            })
            .collect::<Result<Vec<_>, Error>>()?;

        let template = fs::read_to_string(temp_path.join(CONFIG_FILE))
            .unwrap_or_else(|_| DEFAULT_SCAFFOLD_YML.to_string());
        let contents = edit::replace_contracts(&template, &contracts_yaml(&contracts))
            .ok_or(Error::ScaffoldYmlEdit)?;
        write(&config_path, contents)?;

        Ok(())
    }

    fn discover_contracts(&self, global_args: &Args) -> Result<Vec<String>, Error> {
        let contracts_dir = self.workspace_path.join("contracts");
        let printer = Print::new(global_args.quiet);

        let contracts = std::fs::read_dir(&contracts_dir)?
            .map(|entry_res| -> Result<Option<String>, Error> {
                let entry = entry_res?;
                let path = entry.path();

                // skip non-directories or dirs without Cargo.toml
                let cargo_toml = path.join("Cargo.toml");
                if !path.is_dir() || !cargo_toml.exists() {
                    return Ok(None);
                }

                let mut content = fs::read_to_string(&cargo_toml)?;
                if !content.contains("cdylib") {
                    return Ok(None);
                }

                // parse and extract package.name, propagating any toml errors
                let tv = content.parse::<toml::Table>()?;
                let name = tv
                    .get("package")
                    .and_then(|p| p.get("name"))
                    .and_then(|n| n.as_str())
                    .ok_or_else(|| Error::InvalidPackageName)?;

                // Update cargo toml to include metadata
                if content.contains("[package.metadata.stellar]") {
                    printer.infoln("Found metadata section [package.metadata.stellar]");
                } else {
                    content.push_str("\n[package.metadata.stellar]\ncargo_inherit = true\n");

                    let res = write(path.join("Cargo.toml"), content);
                    if let Err(e) = res {
                        printer.errorln(format!("Failed to write Cargo.toml file {e}"));
                    }
                }

                Ok(Some(name.to_string()))
            })
            .collect::<Result<Vec<Option<String>>, Error>>()? // bubbles up any Err
            .into_iter()
            .flatten()
            .collect();

        Ok(contracts)
    }

    async fn build_contracts(
        &self,
        global_args: &stellar_cli::commands::global::Args,
    ) -> Result<(), Error> {
        // Run scaffold build to generate WASM files.
        // The container arg fields of soroban-cli's build::Cmd are pub(crate)
        // types we can't name, so they must be `Default::default()` (resolved by
        // inference) rather than an explicit type as clippy would prefer.
        #[allow(clippy::default_trait_access)]
        let build_cmd = build::Command {
            build_clients_args: build::clients::ClientsArgs {
                network: None,
                plan: None,
                env: Some(build::clients::ScaffoldEnv::Development),
                workspace_root: Some(self.workspace_path.clone()),
                target_dir: None,
                out_dir: None,
                global_args: Some(global_args.clone()),
                extensions: vec![],
                compile_ctx: None,
            },
            project_dir: Some(self.workspace_path.clone()),
            build: stellar_cli::commands::contract::build::Cmd {
                manifest_path: None,
                package: None,
                profile: "release".to_string(),
                features: None,
                all_features: false,
                no_default_features: false,
                out_dir: None,
                locked: false,
                print_commands_only: false,
                image: None,
                pull: false,
                container_args: Default::default(),
                run_args: Default::default(),
                command: None,
                build_args: stellar_cli::commands::contract::build::BuildArgs::default(),
            },
            list: false,
            build_clients: false,
            // Don't deploy or build clients, just contracts
            compile_only: true,
        };

        build_cmd.run(global_args).await?;
        Ok(())
    }

    fn get_constructor_args(&self, contract_name: &str) -> Result<Vec<ConstructorArg>, Error> {
        let wasm_path = wasm_file(&self.workspace_path, contract_name);

        if !wasm_path.exists() {
            return Err(Error::WasmFileNotFound(contract_name.to_string()));
        }

        // Read the WASM file and get spec entries
        let raw_wasm = fs::read(&wasm_path)?;
        ArgParser::get_constructor_args(self.skip_prompt, contract_name, &raw_wasm)
            .map_err(Error::ConstructorArgsError)
    }

    fn setup_env_file(&self) -> Result<(), Error> {
        let env_example_path = self.workspace_path.join(".env.example");
        let env_path = self.workspace_path.join(".env");

        // Only copy if .env.example exists and .env doesn't exist
        if env_example_path.exists() && !env_path.exists() {
            let copy_options = fs_extra::file::CopyOptions::new();
            fs_extra::file::copy(&env_example_path, &env_path, &copy_options)?;
        }

        Ok(())
    }
}

/// Fallback config when the template has no `scaffold.yml`: one local
/// network whose first account signs deploys.
const DEFAULT_SCAFFOLD_YML: &str = "version: 2\n\nnetworks:\n  local:\n    accounts: [me]\n";

/// The `contracts:` block deploying each workspace crate to the local
/// network. Blank constructor args are written as `~` with a TODO, which
/// `build` omits, so required ones fail until filled in.
fn contracts_yaml(contracts: &[(String, Vec<ConstructorArg>)]) -> String {
    if contracts.is_empty() {
        return "contracts: {}\n".to_string();
    }
    let mut out = "contracts:\n".to_string();
    for (name, args) in contracts {
        let _ = write!(
            out,
            "  {name}:\n    networks:\n      local:\n        type: workspace\n        source: {name}\n"
        );
        if !args.is_empty() {
            out.push_str("        args:\n");
        }
        for (arg, value) in args {
            let value = value
                .as_deref()
                .map_or_else(|| "~ # TODO: fill in".to_string(), yaml_value);
            let _ = writeln!(out, "          {arg}: {value}");
        }
    }
    out
}

/// A typed value as YAML: JSON (numbers, bools, lists, objects, quoted
/// strings) is valid YAML as written; anything else is quoted as a string.
fn yaml_value(raw: &str) -> String {
    if serde_json::from_str::<serde_json::Value>(raw).is_ok() {
        raw.to_string()
    } else {
        serde_json::Value::from(raw).to_string()
    }
}

/// Where `build` left `contract_name`'s Wasm: in cargo's target directory,
/// which `.cargo/config.toml` or `CARGO_TARGET_DIR` may move out of
/// `workspace_path`.
fn wasm_file(workspace_path: &Path, contract_name: &str) -> PathBuf {
    let target_dir = crate::config::Workspace::at(workspace_path, None)
        .target_dir
        .unwrap_or_else(|| workspace_path.join("target"));
    stellar_build::stellar_wasm_out_file(&target_dir, contract_name)
}

#[cfg(test)]
mod tests {
    use super::{contracts_yaml, wasm_file, yaml_value};
    use crate::config::{edit, schema};

    #[test]
    fn contracts_yaml_deploys_each_crate_locally() {
        let contracts = vec![
            ("counter".to_string(), vec![]),
            (
                "token".to_string(),
                vec![
                    ("name".to_string(), Some("My Token".to_string())),
                    (
                        "supply".to_string(),
                        Some("1000000000000000000000000".to_string()),
                    ),
                    ("admin".to_string(), None),
                ],
            ),
        ];
        assert_eq!(
            contracts_yaml(&contracts),
            "contracts:
  counter:
    networks:
      local:
        type: workspace
        source: counter
  token:
    networks:
      local:
        type: workspace
        source: token
        args:
          name: \"My Token\"
          supply: 1000000000000000000000000
          admin: ~ # TODO: fill in
"
        );
    }

    #[test]
    fn contracts_yaml_parses_as_version_2() {
        let contracts = vec![(
            "token".to_string(),
            vec![
                ("owner".to_string(), Some("GABC: #1".to_string())),
                ("meta".to_string(), Some(r#"{"a":[1,2]}"#.to_string())),
            ],
        )];
        let yaml = edit::replace_contracts(
            "version: 2\nnetworks:\n  local: {}\n",
            &contracts_yaml(&contracts),
        )
        .unwrap();
        let config = schema::parse(&yaml).unwrap();
        assert!(config.contracts.get("token").is_some());
    }

    #[test]
    fn yaml_value_quotes_only_non_json() {
        assert_eq!(yaml_value("42"), "42");
        assert_eq!(yaml_value("true"), "true");
        assert_eq!(yaml_value(r#""hi""#), r#""hi""#);
        assert_eq!(yaml_value("GABC"), r#""GABC""#);
        assert_eq!(yaml_value("a: b # c"), r#""a: b # c""#);
    }

    #[test]
    fn wasm_is_read_from_cargos_configured_target_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".cargo")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"counter\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".cargo/config.toml"),
            "[build]\ntarget-dir = \"out\"\n",
        )
        .unwrap();

        assert_eq!(
            wasm_file(&root, "counter"),
            stellar_build::stellar_wasm_out_file(&root.join("out"), "counter")
        );
    }
}
