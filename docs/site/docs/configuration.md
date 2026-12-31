# Configuration

Every Stellar Scaffold project is configured by one file at its root: `scaffold.yml`. It says where your contracts and generated clients live, which Stellar networks you build for, which accounts exist on each, and which contracts to deploy or connect to on each network.

```yaml
version: 2

project:
  contracts-dir: contracts
  clients-dir: app-lib/clients

networks:
  local:
    accounts: [me]
  testnet:
    accounts: [testnet-user]
    allow-deploy: true

contracts:
  guess-the-number:
    type: workspace
    source: guess-the-number
    args:
      admin: ${account.me}
    after-deploy: [reset]
    networks:
      local:
      testnet:
        args:
          admin: ${account.testnet-user}
```

Machine-local settings and secrets stay out of this file. They go in `app/.env`, which is gitignored and also read by your frontend.

:::note

Projects created before `scaffold.yml` version 2 use `environments.toml` instead. `build` and `watch` still read it as long as the project has an `environments.toml` and no version 2 `scaffold.yml`. See [Legacy: `environments.toml`](#legacy-config) below.

:::

## Choosing a network

`build` and `watch` work against one network at a time. They pick it in this order:

1. `--network <name>`, or the `STELLAR_NETWORK` environment variable
2. The default set with `stellar network use <name>`
3. `local`

The first line of build output names the network and which of these picked it. The name must be declared under `networks:`. To build against testnet, run `STELLAR_NETWORK=testnet npm start` (or `stellar scaffold build --network testnet`), or set `STELLAR_NETWORK` in `app/.env`, which the `stellar` CLI loads; a value in your shell wins over `.env`.

Generated clients are bound to the network they were built for: its passphrase and RPC URL are written into `<clients-dir>/index.ts`, and the frontend templates read the network from there. Rebuild after switching networks.

`STELLAR_SCAFFOLD_ENV` is ignored with a version 2 `scaffold.yml`. The CLI warns if it is set.

## `version`

Required, and must be `2`. The CLI checks it before anything else, so a file written for a different schema version gets one clear error instead of a list of unknown keys.

## `project`

Where things live and which package manager builds them. All keys are optional.

| Key | Default | Meaning |
| --- | --- | --- |
| `contracts-dir` | `contracts` | Where your Rust contract crates live |
| `clients-dir` | `app-lib/clients` | Where generated clients are written: one package per contract in `<clients-dir>/<name>/`, plus `<clients-dir>/index.ts`, which your app imports as `@stellar-scaffold/app-lib/clients` |
| `package-manager` | `npm` | Installs and builds the generated clients: `npm`, `pnpm`, `yarn`, `bun` or `deno`, optionally pinned to a version (`pnpm@9.6.0`) that `doctor` checks. `init` records the one you choose, with its installed version |

Everything in `clients-dir` is regenerated on each build, so hand edits are overwritten. To customize a client, import it into your own code instead.

## `networks`

Each key is a network name you choose. Names may contain letters, digits, `-` and `_`, and must start with a letter or digit.

```yaml
networks:
  local:
    accounts: [me, alice]
    default-account: me

  testnet:
    accounts: [testnet-user]
    allow-deploy: true

  # A second testnet setup with its own accounts, inheriting testnet's RPC
  preview:
    extends: testnet
    accounts: [preview-user]

  mainnet:
    rpc-url: https://your-rpc-provider.example
    rpc-headers:
      Authorization: "Bearer ${env.MAINNET_RPC_TOKEN}"
    accounts: [mainnet-user]
```

A network with no settings can be written as a bare `testnet:`, which is the same as `testnet: {}`.

| Key | Default | Meaning |
| --- | --- | --- |
| `rpc-url` | stellar-cli's URL for `local`, `testnet` and `futurenet` | RPC endpoint. Required for `mainnet` and for any custom name, unless inherited through `extends` |
| `network-passphrase` | stellar-cli's passphrase for the built-in names | Required for custom names, unless inherited |
| `rpc-headers` | none | Map of HTTP headers sent with every RPC request |
| `accounts` | none | Account aliases Scaffold creates on this network, funding them where it can (Friendbot or the local container) |
| `default-account` | first entry in `accounts` | Which account signs deploys when a contract sets no `signer`. Must be listed in `accounts` |
| `start-container` | `true` only for the local (standalone) passphrase | Whether `build` starts a `stellar/quickstart` container. Set `false` if a local chain is already running at `rpc-url` |
| `allow-deploy` | `false` for the testnet, futurenet and mainnet passphrases; `true` otherwise | Whether Scaffold may deploy `workspace` contracts here |
| `allow-http` | `true` only for the local (standalone) passphrase | Whether generated clients may use a plain `http://` `rpc-url`. `config check` warns when it is set on a public network |
| `extends` | none | Another declared network to inherit settings from |

`allow-deploy`, `allow-http` and `start-container` defaults come from the network's passphrase, not its name. A custom network pointed at testnet is treated like testnet, and a custom network with the standalone passphrase gets a local container.

### `extends`

A network that `extends` another starts from the parent's resolved settings and applies its own on top. Scalars override, maps (such as `rpc-headers`) merge, and lists (such as `accounts`) replace rather than append. An explicit `allow-deploy` is inherited; an unset one is recomputed from the child's own passphrase. Chains may be at most three hops deep and may not loop.

Use `extends` when you need a second configuration on the same chain, for example a `preview` deployment on testnet with its own accounts.

### Interpolation in network settings

`rpc-url`, `network-passphrase` and `rpc-headers` values may use `${env.NAME}` to read an environment variable at build time, so secrets such as RPC tokens stay in `.env`. See [Interpolation](#interpolation).

## `contracts`

Each key is the client name: the name of the generated package in `<clients-dir>/<name>/` and, in camelCase, the name exported from `index.ts` (`guess-the-number` becomes `guessTheNumber`). Client names are independent of crate names.

```yaml
contracts:
  my-token:
    type: workspace
    source: fungible-token # the crate's package name
    signer: admin
    args:
      owner: ${account.admin}
      initial_supply: 1000000000000000000000000
    after-deploy: [unpause]
    networks:
      local:
      testnet:
        args:
          owner: ${account.testnet-admin}
        signer: testnet-admin
      mainnet:
        type: contract
        source: CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC
```

Keys directly under a contract are defaults for every network it lists. Entries under its `networks:` override them, using the same merge rules as `extends`. A per-network entry that changes `type` must also set `source`, and the other way round.

**A contract only exists on the networks it lists.** Building any other network skips it: it is not built, not deployed, and not exported from `index.ts`. A contract with no `networks:` is never built, and `config check` warns about it.

| Key | Meaning |
| --- | --- |
| `type` | What `source` refers to. Required. See [Contract types](#contract-types) |
| `source` | The crate, address, asset or Wasm, in the format `type` expects. Required |
| `args` | Constructor arguments, as a map from `__constructor` parameter name to value |
| `signer` | Account that deploys the contract and runs `after-deploy`. Defaults to the network's `default-account` |
| `after-deploy` | List of contract methods to call, with no arguments, right after deploying |
| `after-deploy-script` | Path to an executable to run after deploying (not yet supported by `build`) |
| `from-network` | Name of another declared network. Scaffold fetches the Wasm of this contract's source there and deploys a fresh copy here. Works with `type: contract`, `registry` and `wasm-hash` |
| `client` | Whether to generate a TypeScript client. Defaults to `true`. With `false` the contract is still built and deployed, for example as a dependency of other contracts. Only valid at the top level of a contract, so a client is the same on every network |
| `networks` | Per-network entries. Only valid at the top level of a contract |

`signer`, `args`, `after-deploy` and `after-deploy-script` only apply when Scaffold deploys the contract, which means `type: workspace` (or `from-network`). Setting them on a contract that only references an existing deployment is an error.

### Contract types

| `type` | `source` format | What Scaffold does |
| --- | --- | --- |
| `workspace` | A crate's package name in `contracts-dir` | Builds, deploys and generates a client |
| `contract` | A deployed contract address (`C…`) | Generates a client bound to that address |
| `registry` | `[namespace/]name` of a contract deployed through the Stellar Registry | Looks up the address and generates a client bound to it |
| `asset` | `CODE:ISSUER`, or `native` | Generates a client for the asset's Stellar Asset Contract, deploying that contract first if it's missing and the network allows deploys |
| `wasm-file` | Path to a local `.wasm` file | Generates a types-only client, with no contract ID |
| `wasm-hash` | A 64-character hex Wasm hash installed on the network | Generates a types-only client |
| `wasm-registry` | `[namespace/]name@version` of a Wasm in the Stellar Registry | Generates a types-only client |

:::caution

`after-deploy-script` passes `config check` but fails at build time with `uses `after-deploy-script`, which build does not support yet`.

:::

### Types-only clients

`wasm-file`, `wasm-hash` and `wasm-registry` sources have an interface but no address, for contracts your app learns about at runtime, such as ones it deploys itself. Scaffold generates their client package, and the clients `index.ts` exports its `Client` class under the contract's name in PascalCase. Bind it to an address yourself, with the network settings from `options`:

```ts
import { Escrow, options } from "@stellar-scaffold/app-lib/clients";

const escrow = new Escrow({ ...options, contractId: "C..." });
```

The client is regenerated only when the Wasm changes.

`wasm-registry` sources without an `@version` are accepted with a warning, because the Wasm they point at can change under you. `registry` sources take no version: the Registry versions Wasms, not deployed contracts, so `name@version` with `type: registry` is an error.

### Registry contracts

A `registry` source is looked up with the [Stellar Registry CLI](https://crates.io/crates/stellar-registry-cli) each time you build, on the network you're building for. Install it first:

```bash
cargo install --locked stellar-registry-cli
```

`stellar scaffold doctor` checks that it's installed when a contract needs it.

The Stellar Registry is deployed on testnet and mainnet, and each network has its own, so a name can point to a different contract on each. A local network has no Registry, so a `registry` source listed under `local` is an error (`no-registry`). To get your own copy of the contract there, look it up on a network that has one with `from-network`:

```yaml
contracts:
  hello:
    type: registry
    source: unverified/hello
    networks:
      testnet:
      local:
        from-network: testnet
        args: { admin: "${account.me}" } # a copy is a new deployment, so it runs the constructor again
```

Scaffold fetches the Wasm the name points to on testnet, deploys it to `local` like a `workspace` contract, and generates the client from that copy. The copy has its own state and admin, separate from the testnet deployment. The Wasm is fetched again on every build, so if the testnet contract is upgraded, the local copy is upgraded or redeployed the same way a changed `workspace` contract is.

To use your own source instead, override `local` with `type: workspace`, or `type: contract` with the address of a deployment you made.

If you deployed your own Registry contract to that network, set `STELLAR_REGISTRY_CONTRACT_ID` to its address. Both `config check` and the Registry CLI use it.

A `workspace` contract can only be deployed to a network with deploys allowed. To use the same contract on testnet or mainnet, either set `allow-deploy: true` on that network, or override the entry to point at a deployment you made separately:

```yaml
networks:
  mainnet:
    type: contract
    source: C... # the deployed contract's ID
```

`allow-deploy: true` on a network with the mainnet passphrase is allowed, with a warning.

### Projects without Rust contracts

A project that only uses contracts deployed elsewhere, such as a TypeScript-only app, doesn't need a `Cargo.toml`, a `contracts-dir` or a Rust toolchain. If no contract in `scaffold.yml` is `type: workspace`, `build` compiles nothing and generates clients for the contracts it references. Such a network also needs no `accounts`, since nothing is deployed.

```yaml
version: 2

networks:
  testnet:

contracts:
  xlm:
    type: contract
    source: CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC
    networks:
      testnet:
```

Run `build` anywhere in the project, or pass `--project-dir`. A `workspace` contract still needs a Cargo workspace at `project.contracts-dir`, and `build` stops with an error saying where it looked if there isn't one.

### Constructor arguments

`args` maps each `__constructor` parameter, by name, to a value. Values are checked against the contract's spec by stellar-cli when it deploys, so write them as you would on the command line: strings, numbers and booleans as YAML scalars, vectors as lists, and structs or maps as maps.

```yaml
args:
  name: ExampleToken
  decimals: 7
  admin: ${account.me}
  initial_supply: 1000000000000000000000000 # 128-bit values keep full precision
  metadata: null # omitted, so an Option parameter becomes None
```

Integers wider than 64 bits are read exactly, so `i128`, `u128` and 256-bit values do not need quoting. `null` leaves the argument out. No shell is involved: values are passed straight to stellar-cli, so `$(…)` is just text.

### `after-deploy`

A list of method names called, in order, with no arguments, signed by the contract's `signer`. They run only when the contract was actually deployed or upgraded on this build. A build that finds the Wasm unchanged skips them.

```yaml
after-deploy: [reset, unpause]
```

### Deploying and redeploying

When a `workspace` contract's Wasm changes, the next build upgrades the existing deployment if the contract supports it, or redeploys it otherwise. Changing only `args` or `after-deploy` does not trigger a redeploy. Run `stellar scaffold clean` to start fresh.

Scaffold records what it deployed in `.scaffold/state.json`, per network, and decides between upgrading and redeploying from that record. The file belongs to one checkout of your project and isn't committed: the `.scaffold/` directory ignores itself. Separate checkouts, such as git worktrees, keep separate records, so they never upgrade each other's contracts. If the network was reset and a recorded contract is gone, the next build deploys it again.

For running `stellar` commands yourself, Scaffold also saves a contract alias named after the project's directory and the contract, such as `my-app-guess-the-number`. stellar-cli's aliases are shared by every project on the machine, so Scaffold only writes one that is unused or already its own, and warns instead of overwriting an alias someone else made.

If one contract fails to deploy, the build carries on with the rest, exports what it can, and then exits with an error.

## `extensions`

[Extensions](./extensions.md) run in the order listed, on every network. Each key is an extension name; its value is passed to the extension as its `config`, which is left out when the value is empty. Keys inside the value are passed exactly as written, so use whatever spelling the extension expects.

```yaml
extensions:
  reporter:
    warn_size_kb: 128
  my-ext:
```

## Interpolation

String values can reference other values with `${namespace.name}`.

| Reference | Value | Allowed in |
| --- | --- | --- |
| `${env.NAME}` | Environment variable `NAME` at build time; an error if unset | Network settings and `args` |
| `${env.NAME:-fallback}` | `NAME`, or `fallback` when unset | Network settings and `args` |
| `${account.NAME}` | Address of account `NAME`, which must be listed in the network's `accounts` | `args` |
| `${network.name}`, `${network.rpc-url}`, `${network.passphrase}` | The selected network's resolved values | `args` |

Write `$${` for a literal `${`. The namespaces `contract`, `wasm-hash` and `registry` are reserved for future use and currently rejected.

## Validating your config

```bash
stellar scaffold config check                    # validate the whole file
stellar scaffold config check --network testnet  # also check that testnet is declared
stellar scaffold config show --network testnet   # print the fully resolved config for testnet
```

`config check` reports every problem at once, with the line, a short code such as `unknown-account` or `deploy-not-allowed`, and a suggested fix. It makes no network calls, so it is safe to run in CI. `--strict` also fails on warnings, and `--json` prints diagnostics as JSON.

`config show` applies `extends`, fills in built-in defaults, merges per-network contract overrides and substitutes `${env.…}` and `${network.…}`, so you can see exactly what `build` will use. `${account.…}` references stay as written, since the accounts may not exist yet.

`build`, `watch` and `stellar scaffold doctor` run the same checks.

## Environment variables

| Variable | Effect |
| --- | --- |
| `STELLAR_NETWORK` | Network to build for, same as `--network` |
| `STELLAR_SCAFFOLD_ENV` | Ignored, with a warning. Only read by projects still on `environments.toml` |
| Anything referenced by `${env.…}` | Read at build time |

## Legacy: `environments.toml` {#legacy-config}

Projects with an `environments.toml` and no version 2 `scaffold.yml` keep their networks, accounts and contracts in `environments.toml`, keyed by environment (`development`, `testing`, `staging`, `production`) and selected with `STELLAR_SCAFFOLD_ENV`.

Contracts are read from `contracts/` and clients are written to `app-lib/clients/`, unless a version 1 `scaffold.yml` beside `environments.toml` moves them. Only its `config:` section is read:

```yaml
version: 1

config:
  contracts_dir: contracts
  clients_dir: app-lib/clients
```

```toml
[development]
network = { name = "local", run_locally = true }
accounts = ["me"]

[development.contracts.guess_the_number]
client = true
constructor_args = "--admin me"
after_deploy = "reset"

[production.contracts.guess_the_number]
id = "C..."
```

`build` and `watch` still read this format, and `--network` is ignored for it.

Scaffold used to find earlier deployments by contract-name aliases such as `guess_the_number`. It now reads only `.scaffold/state.json`, so the first build after upgrading Scaffold deploys every contract again, whether or not you have moved to version 2. Later builds upgrade them as before. The old aliases stay in your stellar-cli config; remove them with `stellar contract alias remove guess_the_number`.

To move to version 2:

- Set `version: 2`. If your old `scaffold.yml` has a `config:` section, replace it with `project:`, renaming `contracts_dir`/`clients_dir` to `contracts-dir`/`clients-dir`.
- Turn each environment into an entry under `networks:`. `run_locally` becomes `start-container`; an explicit `default = true` account becomes `default-account`.
- Turn each contract into an entry under `contracts:` with `type: workspace` and its crate name as `source`, or `type: contract` and the `id` as `source`, and list the networks it belongs on. `client = false` becomes `client: false`.
- Rewrite `constructor_args` as an `args` map, `$(stellar keys address x)` as `${account.x}`, and a `STELLAR_ACCOUNT=` prefix as `signer`.
- Rewrite `after_deploy` as a list of method names. Calls that take arguments are not supported by `after-deploy` yet.
- Move `extensions` into the top-level `extensions:` map.
- Replace `STELLAR_SCAFFOLD_ENV` in `.env` with `STELLAR_NETWORK`, then delete `environments.toml`.

Run `stellar scaffold config check` when you are done.
