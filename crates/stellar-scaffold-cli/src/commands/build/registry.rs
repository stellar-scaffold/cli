//! Stellar Registry lookups for `registry` contract sources, delegated to the
//! `stellar registry` CLI plugin so Scaffold resolves names exactly as it does.

use std::io::ErrorKind;
use std::process::Command;

use super::env_toml::Endpoint;

/// The Registry CLI plugin's binary. Called directly rather than through
/// `stellar registry`, so a missing plugin is a clear "not found".
const PROGRAM: &str = "stellar-registry";

/// Set in the child by stellar-cli's argument parser. Cleared so the lookup
/// only sees the network passed on the command line.
const NETWORK_ENV: [&str; 4] = [
    "STELLAR_NETWORK",
    "STELLAR_RPC_URL",
    "STELLAR_NETWORK_PASSPHRASE",
    "STELLAR_RPC_HEADERS",
];

/// Source account for the lookup, which the Registry CLI requires though it
/// only simulates. Any valid public key works, funded or not; the all-zeros
/// key makes plain that it never signs, and keeps the user's identities and
/// `STELLAR_ACCOUNT` out of it.
const SIMULATION_SOURCE: &str = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

/// The resolved network a name is looked up on.
pub struct Network<'a> {
    pub rpc_url: &'a str,
    pub passphrase: &'a str,
    pub rpc_headers: &'a [(String, String)],
}

impl<'a> From<&'a Endpoint> for Network<'a> {
    fn from(e: &'a Endpoint) -> Self {
        Self {
            rpc_url: &e.rpc_url,
            passphrase: &e.passphrase,
            rpc_headers: &e.rpc_headers,
        }
    }
}

/// The contract address `name` (`[namespace/]name`) is registered to on
/// `network`, from `stellar registry fetch-contract-id`.
pub fn fetch_contract_id(name: &str, network: &Network) -> Result<String, String> {
    let stdout = run(
        PROGRAM,
        &args("fetch-contract-id", name, &[], network),
        name,
    )?;
    parse_contract_id(&stdout, name)
}

/// The hash of the Wasm published as `source` (`[namespace/]name[@version]`,
/// the latest version without one) on `network`, from
/// `stellar registry fetch-hash`.
pub fn fetch_wasm_hash(source: &str, network: &Network) -> Result<String, String> {
    let (name, extra) = match source.split_once('@') {
        Some((name, version)) => (name, vec!["--version", version]),
        None => (source, vec![]),
    };
    let stdout = run(PROGRAM, &args("fetch-hash", name, &extra, network), source)?;
    parse_wasm_hash(&stdout, source)
}

/// Arguments for a lookup of `name`. The network is always passed
/// explicitly, so the lookup can't drift to `stellar network use`.
fn args(subcommand: &str, name: &str, extra: &[&str], network: &Network) -> Vec<String> {
    let mut args: Vec<String> = [subcommand, name]
        .iter()
        .chain(extra)
        .map(ToString::to_string)
        .collect();
    args.extend([
        "--rpc-url".to_string(),
        network.rpc_url.to_string(),
        "--network-passphrase".to_string(),
        network.passphrase.to_string(),
        "--source-account".to_string(),
        SIMULATION_SOURCE.to_string(),
    ]);
    for (key, value) in network.rpc_headers {
        args.push("--rpc-header".to_string());
        args.push(format!("{key}: {value}"));
    }
    args
}

/// Run a lookup of `name`, returning its stdout.
fn run(program: &str, args: &[String], name: &str) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    for var in NETWORK_ENV {
        cmd.env_remove(var);
    }
    let output = cmd.output().map_err(|e| match e.kind() {
        ErrorKind::NotFound => format!(
            "looking up `{name}` needs the Stellar Registry CLI, but `{program}` was not found; install it with `cargo install --locked stellar-registry-cli`"
        ),
        _ => format!("could not run `{program}`: {e}"),
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "could not look up `{name}` in the Stellar Registry: {}\n   check it is published on this network (browse https://rgstry.xyz); names in a subregistry need its prefix, like `unverified/`",
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The printed ID, checked so a changed output format fails here rather
/// than as a confusing client-generation error.
fn parse_contract_id(stdout: &str, name: &str) -> Result<String, String> {
    let id = stdout.trim().trim_matches('"');
    stellar_strkey::Contract::from_string(id)
        .map(|_| id.to_string())
        .map_err(|_| unexpected_output(id, name, "a contract address"))
}

/// The printed hash, checked like [`parse_contract_id`].
fn parse_wasm_hash(stdout: &str, source: &str) -> Result<String, String> {
    let hash = stdout.trim().trim_matches('"');
    if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(hash.to_string())
    } else {
        Err(unexpected_output(hash, source, "a Wasm hash"))
    }
}

fn unexpected_output(got: &str, name: &str, expected: &str) -> String {
    format!("the Stellar Registry returned `{got}` for `{name}`, which is not {expected}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTRACT: &str = "CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC";

    #[test]
    fn args_pass_the_network_explicitly() {
        let headers = [("X-Api-Key".to_string(), "abc".to_string())];
        let network = Network {
            rpc_url: "https://rpc.example",
            passphrase: "Test SDF Network ; September 2015",
            rpc_headers: &headers,
        };
        assert_eq!(
            args("fetch-contract-id", "unverified/hello", &[], &network),
            [
                "fetch-contract-id",
                "unverified/hello",
                "--rpc-url",
                "https://rpc.example",
                "--network-passphrase",
                "Test SDF Network ; September 2015",
                "--source-account",
                SIMULATION_SOURCE,
                "--rpc-header",
                "X-Api-Key: abc",
            ]
        );
    }

    #[test]
    fn output_is_a_contract_id() {
        assert_eq!(
            parse_contract_id(&format!("{CONTRACT}\n"), "hello").unwrap(),
            CONTRACT
        );
        assert_eq!(
            parse_contract_id(&format!("\"{CONTRACT}\""), "hello").unwrap(),
            CONTRACT
        );
        assert!(parse_contract_id("oops", "hello").is_err());
    }

    #[test]
    fn wasm_hash_args_pin_the_version() {
        let network = Network {
            rpc_url: "https://rpc.example",
            passphrase: "Test SDF Network ; September 2015",
            rpc_headers: &[],
        };
        assert_eq!(
            args("fetch-hash", "oz/token", &["--version", "0.8.0"], &network)[..4],
            ["fetch-hash", "oz/token", "--version", "0.8.0"]
        );
    }

    #[test]
    fn output_is_a_wasm_hash() {
        let hash = "ab".repeat(32);
        assert_eq!(parse_wasm_hash(&format!("{hash}\n"), "x").unwrap(), hash);
        assert!(parse_wasm_hash("abc", "x").is_err());
    }

    #[test]
    fn failed_lookup_hint_does_not_repeat_the_prefix() {
        let args = ["-c".to_string(), "exit 1".to_string()];
        let e = run("sh", &args, "unverified/hello").unwrap_err();
        assert!(!e.contains("unverified/unverified"), "{e}");
    }

    #[test]
    fn missing_cli_says_how_to_install_it() {
        let e = run("stellar-registry-does-not-exist", &[], "hello").unwrap_err();
        assert!(
            e.contains("cargo install --locked stellar-registry-cli"),
            "{e}"
        );
    }

    #[test]
    fn failed_lookup_includes_the_cli_error() {
        let args = [
            "-c".to_string(),
            "echo no such contract >&2; exit 1".to_string(),
        ];
        let e = run("sh", &args, "hello").unwrap_err();
        assert!(
            e.contains("`hello`") && e.contains("no such contract"),
            "{e}"
        );
    }
}
