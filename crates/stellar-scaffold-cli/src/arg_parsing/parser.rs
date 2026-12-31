use dialoguer::{Confirm, Input, Select};

use super::Error;

/// A constructor parameter's name and the value given for it, if any.
pub type ConstructorArg = (String, Option<String>);

pub struct ArgParser {
    skip_prompt: bool,
}

impl ArgParser {
    /// Prompt for each `__constructor` parameter of `wasm`, in spec order.
    /// Values are returned as typed, `None` where the user left one blank or
    /// `skip_prompt` is set. Empty when the contract has no constructor
    /// parameters.
    pub fn get_constructor_args(
        skip_prompt: bool,
        contract_name: &str,
        wasm: &[u8],
    ) -> Result<Vec<ConstructorArg>, Error> {
        let entries = soroban_spec_tools::contract::Spec::new(wasm)?.spec;
        let spec = soroban_spec_tools::Spec::new(&entries);

        let Ok(func) = spec.find_function("__constructor") else {
            return Ok(vec![]);
        };
        if func.inputs.is_empty() {
            return Ok(vec![]);
        }

        let cmd = super::build_custom_cmd("__constructor", &spec)?;
        let parser = Self { skip_prompt };

        println!("\n📋 Contract '{contract_name}' requires constructor arguments:");
        cmd.get_arguments()
            .filter(|arg| !arg.get_id().as_str().ends_with("-file-path"))
            .map(|arg| {
                let value = parser.handle_constructor_argument(arg)?;
                Ok((arg.get_id().to_string(), value))
            })
            .collect()
    }

    fn handle_constructor_argument(&self, arg: &clap::Arg) -> Result<Option<String>, Error> {
        let arg_name = arg.get_id().as_str();

        let help_text = arg.get_long_help().or(arg.get_help()).map_or_else(
            || "No description available".to_string(),
            ToString::to_string,
        );

        let value_name = arg
            .get_value_names()
            .map_or_else(|| "VALUE".to_string(), |names| names.join(" "));

        // Display help text before the prompt
        println!("\n  --{arg_name}");
        if value_name != "bool" && !help_text.is_empty() {
            println!("   {help_text}");
        }

        if self.skip_prompt {
            Ok(None)
        } else if value_name == "bool" {
            Self::handle_bool_argument(arg_name).map(Some)
        } else if value_name.contains('|') && is_simple_enum(&value_name) {
            Self::handle_simple_enum_argument(arg_name, &value_name)
        } else {
            // For all other types (complex enums, structs, strings), use string input
            self.prompt_value(arg_name)
        }
    }

    /// The trimmed value typed for `arg_name`, `None` when left blank.
    fn prompt_value(&self, arg_name: &str) -> Result<Option<String>, Error> {
        if self.skip_prompt {
            return Ok(None);
        }
        let input: String = Input::new()
            .with_prompt(format!("Enter value for --{arg_name}"))
            .allow_empty(true)
            .interact()?;
        let value = input.trim();
        Ok((!value.is_empty()).then(|| value.to_string()))
    }

    fn handle_simple_enum_argument(
        arg_name: &str,
        value_name: &str,
    ) -> Result<Option<String>, Error> {
        let values: Vec<_> = value_name.split('|').map(str::trim).collect();

        let mut select = Select::new()
            .with_prompt(format!("Select value for --{arg_name}"))
            .default(0); // This will show the cursor on the first option initially

        select = select.item("(Skip - leave blank)");
        for value in &values {
            select = select.item(format!("Value: {value}"));
        }

        let selection = select.interact()?;
        Ok((selection > 0).then(|| values[selection - 1].to_string()))
    }

    fn handle_bool_argument(arg_name: &str) -> Result<String, Error> {
        let bool_value = Confirm::new()
            .with_prompt(format!("Set --{arg_name} to true?"))
            .default(false)
            .interact()?;
        Ok(bool_value.to_string())
    }

    pub fn get_upgrade_args(contract_name: &str) -> Result<String, Error> {
        println!("\n📋 Contract '{contract_name}' requires upgrade arguments:");
        let parser = Self { skip_prompt: false };
        Ok(parser
            .prompt_value("operator")?
            .unwrap_or_else(|| "# TODO: <Fill in value>".to_string()))
    }
}

fn is_simple_enum(value_name: &str) -> bool {
    value_name.split('|').all(|part| {
        let trimmed = part.trim();
        trimmed.parse::<i32>().is_ok() || trimmed.chars().all(|c| c.is_alphabetic() || c == '_')
    })
}
