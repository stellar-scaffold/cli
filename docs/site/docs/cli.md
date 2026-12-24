# CLI Commands

Stellar Scaffold provides several CLI commands to help manage your Stellar smart contract development.

## Init Command

Initialize a new Stellar Scaffold project:

```bash
stellar scaffold init <project-path>
```

Options:

- `project-path`: Required. The path where the project will be created
- `--template <name>`: Template selector. A bare framework name (`react` or `svelte`) picks an official template; a `user/repo` shorthand (optionally with `#branch` or `#tag`) degits that community repo directly; `none` creates a contracts-only project with no frontend. Omit to choose interactively
- `--no-template`: Create a contracts-only project with no frontend (alias for `--template none`)
- `--tutorial`: Start from the simplified project the [tutorial](./tutorial/00-overview.md) builds on, rather than a full template
- `-p <name>` or `--package-manager <name>`: Package manager to use, recorded as `project.package-manager` in `scaffold.yml`. Omit to choose interactively
- `-y` or `--yes`: Accept all defaults and skip interactive prompts

`--tutorial` picks the frontend and the package manager for you, so it does not prompt. Pass `--package-manager` alongside it if you want something other than npm.

The init command creates:

- A new Stellar smart contract project with best practices and configurations
- A frontend application in `app/`, in the framework you chose
- `app-lib/`, utility code your app can use for wallet connection, network settings, and formatting, plus the directory your generated contract clients are written to
- Configuration files for both contract and frontend development

Official templates come from the [Stellar Scaffold templates repo](https://github.com/stellar-scaffold/ui). To build your own, see [Community Templates](./community-templates.md).

With `--no-template` (or `--template none`), the frontend layer is omitted entirely: no `app/`, no `app-lib/`, no JS workspaces, no dependency install. Every contract in [`scaffold.yml`](./configuration.md) is written with `client: false`, so `stellar scaffold build` and `watch` deploy contracts without generating TypeScript clients. Remove it from a contract if you later need one.

## Generate Command

Generate a new contract from examples or wizard. Have a look at their official [documentation](https://docs.openzeppelin.com/stellar-contracts).

```bash
stellar scaffold generate contract [options]
```

Options:

- `--from <example>`: Clone a contract from one of two example sets, selected by prefix:
  - `oz/<name>` — an [OpenZeppelin stellar-contracts](https://github.com/OpenZeppelin/stellar-contracts) example, e.g. `--from oz/nft-royalties`
  - `stellar/<name>` — a [soroban-examples](https://github.com/stellar-scaffold/soroban-examples) contract, e.g. `--from stellar/hello-world`
- `--ls`: List available contract examples
- `--from-wizard`: Open the OpenZeppelin Contract Wizard in your browser
- `-o <output>` or `--output <output>`: Output directory for the generated contract (defaults to `contracts/<example-name>`)
- `--force`: Overwrite the destination path if it already exists

The generate command downloads the example, caches it locally, writes it to `contracts/<example-name>/`, and merges the dependencies it needs into your workspace `Cargo.toml`. Each example set is pinned to a supported release rather than tracking upstream `main`, so the version you get is the one this CLI release was tested against.

`generate` does not add the contract to `scaffold.yml`. Add an entry under `contracts:` yourself, with `type: workspace`, the crate's package name as `source`, its constructor `args`, and the networks it belongs on. See [Configuration](./configuration.md#contracts).

## Upgrade Command

Transform an existing Soroban workspace into a full scaffold project:

```bash
stellar scaffold upgrade [workspace-path]
```

Options:

- `workspace-path`: Path to existing workspace (defaults to current directory)

The upgrade command:

- Validates the existing workspace (requires `Cargo.toml` and `contracts/` directory)
- Downloads and integrates the frontend template
- Generates `environments.toml` with discovered contracts. This is the legacy config format; see [Configuration](./configuration.md#legacy-environmentstoml) to move it to `scaffold.yml` version 2
- Analyzes contracts for constructor arguments and prompts for configuration
- Preserves all existing contract code and project structure
- Adds development tools and configurations

Requirements for upgrade:

- Must have a `Cargo.toml` file in the workspace root
- Must have a `contracts/` directory with Soroban contracts
- Contracts should be properly configured as `cdylib` crates

## Build Command

Build contracts and generate frontend client packages:

```bash
stellar scaffold build [options]
```

Options:

- `--network <name>`: Network from `scaffold.yml` to build for. Defaults to `STELLAR_NETWORK`, then the network set with `stellar network use`, then `local`
- `--build-clients`: Only needed for projects still on `environments.toml`. With a version 2 [`scaffold.yml`](./configuration.md), `build` always deploys contracts and generates their clients as configured there
- `--compile-only`: Only compile the Wasm, for the selected network, in dependency order. Skips accounts, deploys, and client generation
- `--list` or `--ls`: List package names in order of build
- `--project-dir <dir>`: Project directory holding `scaffold.yml` (defaults to the nearest one at or above the current directory). Contracts are built from the cargo workspace at its `project.contracts-dir`, so `build` works from a frontend whose contracts live elsewhere
- [Standard Soroban contract build options also supported]

`build` validates `scaffold.yml` before compiling and stops if it has errors. To only compile, without creating accounts, deploying, or generating clients, use `--compile-only`, for example to build the Wasm you publish with `stellar registry`. Contracts that do not list the selected network are skipped: they are not deployed and not exported from the generated clients `index.ts`. Clients removed from `scaffold.yml` are dropped from `index.ts` on the next build.

A project with no `type: workspace` contracts has nothing to compile, so `build` needs no Rust toolchain or Cargo workspace: it only generates clients for contracts that are already deployed.

## Dev Command

Start development mode with hot reloading:

```bash
stellar scaffold watch [options]
```

Options:

- All options from the build command are also supported, including `--network`

`watch` also rebuilds when `scaffold.yml` changes.

## Clean Command

Remove the artifacts Stellar Scaffold generated for a project:

```bash
stellar scaffold clean [options]
```

Options:

- `--project-dir <dir>`: Project directory holding `scaffold.yml` (defaults to the nearest one at or above the current directory). The cargo workspace is found from its `project.contracts-dir`

Clean removes:

- `target/stellar/`, the built Wasm
- Everything generated into your clients directory, while leaving checked-in files such as `.gitkeep` alone
- `.scaffold/state.json`, the record of what this checkout deployed, and the contract aliases it lists, if they still point at those deployments

Keys are kept. stellar-cli stores them for the whole machine, so other projects may be using them; remove one yourself with `stellar keys rm <name>`.

Reach for it when you want a genuinely fresh deployment. Because Stellar Scaffold only redeploys a contract when the contract itself changes, editing something else — constructor `args` or `after-deploy` in `scaffold.yml`, for instance — will not produce a new instance on its own. Clearing the record makes the next `stellar scaffold watch` deploy from scratch.

## Doctor Command

Diagnose environment and configuration problems in a project:

```bash
stellar scaffold doctor [options]
```

Options:

- `--env <name>`: Environment to diagnose in projects still on `environments.toml` (defaults to `development`, or `STELLAR_SCAFFOLD_ENV`). Ignored for version 2 projects
- `--project-dir <dir>`: Project directory holding `scaffold.yml` (defaults to the nearest one at or above the current directory). The cargo workspace is found from its `project.contracts-dir`
- `--json`: Emit findings as JSON instead of a report
- `--strict`: Treat warnings as failures

Doctor runs every check and reports all of them — it does not stop at the first problem. Each finding is one of:

| Symbol | Meaning                                              |
| ------ | ---------------------------------------------------- |
| ✅     | The check passed                                     |
| ⚠️     | Something is likely wrong, but builds can still work |
| ❌     | A problem that will break a build or deploy          |
| ℹ️     | The check does not apply here                        |

Findings that have a single-command remedy print it on a `fix:` line beneath.

### What it checks

**Toolchain** — runs anywhere, project or not:

- `rustc` is installed, and matches `rust-toolchain.toml` if the project pins a version
- The `wasm32v1-none` target contracts compile to is installed
- The `stellar` CLI is installed, and its major version matches the one this release was built against
- Node and the package manager named by `project.package-manager` in `scaffold.yml` (or a legacy `package.json` `packageManager` field) are installed

**Project** — needs a Cargo workspace:

- `scaffold.yml` exists and uses a schema version this CLI supports. For version 2, every problem `stellar scaffold config check` would report is listed under the `scaffold-yml` check
- The `contracts-dir` and `clients-dir` directories exist
- The running CLI satisfies the project's `engines.stellar-scaffold` constraint
- `.env` exists when there is a `.env.example` to copy from, in the project root or `app/`
- For projects still on `environments.toml`: it parses, defines the selected environment, has a usable network, and names contracts that exist in the workspace
- For projects still on `environments.toml`: every extension the environment lists can be found and reports a valid manifest

**Network** — when the project runs any network in a local container: a version 2 network with `start-container` (true by default for the local network's passphrase), or an `environments.toml` environment with `run_locally = true`. They run whichever network you're currently building for:

- The Docker daemon is running, not merely installed
- The local network's RPC endpoint reports healthy
- Friendbot is responding

### Example

```bash
$ stellar scaffold doctor
   Toolchain
✅ rustc              1.93.0 (rust-toolchain.toml: 1.93.0)
✅ wasm-target        wasm32v1-none
✅ stellar-cli        27.0.0
✅ node               v24.16.0
✅ package-manager    npm 11.13.0
   Project
✅ scaffold-yml       scaffold.yml schema version 2
✅ contracts-dir      contracts
✅ clients-dir        app-lib/clients
✅ engine-constraint  stellar-scaffold 0.0.27
⚠️ dot-env            app/.env is missing
    fix: cp app/.env.example app/.env
   Network
✅ docker-daemon      daemon is running
✅ localnet-rpc       RPC is healthy
✅ localnet-friendbot friendbot is up
   0 problems, 2 warnings
```

### Exit codes and CI

Doctor exits `1` when any check reports a problem, and `0` otherwise — warnings alone do not fail it. Pass `--strict` to fail on warnings too.

For CI, combine `--json` with `--strict`:

```bash
stellar scaffold doctor --json --strict
```

The JSON holds a `checks` array — each entry with `name`, `category`, `severity`, `message`, and `fix` — plus a `summary` object tallying each severity.

## Config Command

Validate and inspect [`scaffold.yml`](./configuration.md):

```bash
stellar scaffold config check [options]
stellar scaffold config show [options]
```

`config check` validates the whole file and reports every problem at once, each with its line, a code, and a suggested fix. It makes no network calls and reads no keys, so it is safe to run in CI. It exits non-zero on errors.

- `--network <name>`: Also check that this network is declared under `networks:` (defaults to `STELLAR_NETWORK` if set)
- `--strict`: Treat warnings as failures
- `--json`: Print diagnostics as JSON (`[]` when clean)
- `--project-dir <dir>`: Project directory holding `scaffold.yml` (defaults to the nearest one at or above the current directory). The cargo workspace is found from its `project.contracts-dir`

`config show` prints the fully resolved config for one network, in YAML: `extends` applied, built-in defaults filled in, per-network contract overrides merged, and `${env.…}`/`${network.…}` substituted. `${account.…}` references are left as written.

- `--network <name>`: Network to resolve (defaults to `STELLAR_NETWORK`, then `local`)
- `--json`: Print JSON instead of YAML
- `--project-dir <dir>`: Project directory holding `scaffold.yml` (defaults to the nearest one at or above the current directory). The cargo workspace is found from its `project.contracts-dir`

```bash
$ stellar scaffold config check
✅ scaffold.yml is valid
$ stellar scaffold config show --network testnet
```

Both commands read only version 2 files.

## Update Environment Command

Update environment variables in the .env file:

```bash
stellar scaffold update-env --name <var-name> [options]
```

Options:

- `--name`: Name of environment variable to update
- `--value`: New value (if not provided, reads from stdin)
- `--env-file`: Path to .env file (defaults to ".env")
