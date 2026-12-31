# Configuration reference

A Scaffold project has three config surfaces:

| File | Holds | Committed |
|---|---|---|
| `scaffold.yml` | Networks, accounts, contracts, extensions, project directories | Yes |
| `app/.env` | Optional `STELLAR_NETWORK`, secrets referenced by `${env.…}` | No (`init` copies it from `app/.env.example`) |
| `Cargo.toml` | Rust workspace (`members = ["contracts/*"]`), per-crate `[package.metadata.stellar]` contract metadata | Yes |

## `scaffold.yml` (schema version 2)

```yaml
version: 2 # required, must be 2

project:
  contracts-dir: contracts # default
  clients-dir: app-lib/clients # default
  package-manager: npm # default; npm, pnpm, yarn, bun or deno, optionally @version

networks:
  local:
    accounts: [me, alice]
    default-account: me
  testnet:
    accounts: [testnet-user]
  testnet-dev: # redeploy freely on testnet, keeping `testnet` itself bind-only
    extends: testnet
    allow-deploy: true
  preview: # a second setup on testnet, with its own accounts
    extends: testnet
    accounts: [preview-user]
  mainnet:
    rpc-url: https://your-rpc-provider.example
    rpc-headers:
      Authorization: "Bearer ${env.MAINNET_RPC_TOKEN}"
    accounts: [mainnet-user]

contracts:
  my-token:
    type: workspace
    source: fungible-token
    signer: alice
    args:
      owner: ${account.alice}
      initial_supply: 1000000000000000000000000
    after-deploy: [unpause]
    networks:
      local:
      testnet:
        signer: testnet-user
        args:
          owner: ${account.testnet-user}
      mainnet:
        type: contract
        source: CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC

extensions:
  reporter:
    warn_size_kb: 128
```

The parser is strict: unknown keys, duplicate keys and wrong types are errors. Keys are kebab-case. Names of networks and accounts use letters, digits, `-` and `_`, starting with a letter or digit. A bare `name:` entry is the same as `name: {}`.

### `networks`

| Key | Default | Meaning |
|---|---|---|
| `rpc-url` | stellar-cli's URL for `local`, `testnet`, `futurenet` | Required for `mainnet` and custom names unless inherited |
| `network-passphrase` | stellar-cli's passphrase for built-in names | Required for custom names unless inherited |
| `rpc-headers` | none | Map of headers sent with every RPC request |
| `accounts` | none | Aliases Scaffold creates (`stellar keys generate`) and funds where it can |
| `default-account` | first of `accounts` | Signs deploys when a contract has no `signer`. Must be in `accounts` |
| `start-container` | `true` only for the standalone passphrase | Start a `stellar/quickstart` container. `false` if a chain already runs at `rpc-url` |
| `allow-deploy` | `false` for testnet, futurenet, mainnet passphrases; else `true` | Whether `workspace` contracts may deploy here. `true` on mainnet is a warning |
| `allow-http` | `true` only for the standalone passphrase | Whether generated clients may use a plain `http://` `rpc-url`. `true` on a public network is a warning |
| `extends` | none | Inherit another declared network's settings |

Defaults come from the **passphrase**, never the name: a custom network on testnet's passphrase behaves like testnet.

`extends` merge rules (also used for contract per-network overrides): scalars override, maps merge, lists replace. An explicit `allow-deploy` is inherited; an unset one is recomputed from the child's passphrase. Chains are at most three hops, with no cycles.

Network fields may use `${env.…}` only.

### `contracts`

The key is the **client name**: the package directory `<clients-dir>/<name>/` and, camelCased, the export from `index.ts` (`my-token` → `myToken`). It is independent of the crate name. Scaffold also saves a contract alias of `<project directory>-<client name>`, so in a project directory `my-app`, `stellar contract invoke --id my-app-my-token --network local -- …` works after a deploy. What Scaffold deployed is recorded in `.scaffold/state.json`, which isn't committed.

| Key | Meaning |
|---|---|
| `type` | Required. What `source` is. Must be paired with `source` |
| `source` | Required. Format depends on `type` |
| `args` | Constructor arguments by `__constructor` parameter name |
| `signer` | Account that deploys and runs `after-deploy`. Defaults to the network's `default-account` |
| `after-deploy` | List of no-argument methods called, in order, right after a deploy or upgrade |
| `after-deploy-script` | Path to an executable run after deploy (**not yet supported by `build`**) |
| `from-network` | Network to fetch the Wasm of a `contract`, `registry` or `wasm-hash` source from; deploys a fresh copy here, so `args`, `signer` and `after-deploy` apply |
| `client` | Generate a TypeScript client (default `true`). `false` still builds and deploys, e.g. for a dependency. Top level only; an error under `networks:` |
| `networks` | Per-network entries. **Required**: the contract exists only on networks listed here |

Keys at the contract's top level are defaults for every listed network. Per-network entries override them. Changing `type` in an override requires `source` too.

`signer`, `args`, `after-deploy` and `after-deploy-script` only apply to contracts Scaffold deploys (`type: workspace`). Setting them on a reference type is an error.

#### Contract types

| `type` | `source` | `build` support |
|---|---|---|
| `workspace` | Crate package name in `contracts-dir` (`-` and `_` are interchangeable) | Builds, deploys, generates client |
| `contract` | Deployed address, `C…` | Generates a client bound to it |
| `registry` | `[namespace/]name`, no version (needs `stellar-registry-cli`) | Looks up the address, generates a client bound to it |
| `asset` | `CODE:ISSUER` or `native` | Generates a client bound to the asset's Stellar Asset Contract; deploys it first if missing where deploys are allowed (`local`) |
| `wasm-file` | Path to a `.wasm` (types-only client) | Generates a client; `index.ts` exports its class (`export { Client as Name }`) for the app to bind to an address |
| `wasm-hash` | 64 hex chars (types-only client) | Same as `wasm-file`; with `from-network`, deploys a copy instead |
| `wasm-registry` | `[namespace/]name@version` (types-only client; needs `stellar-registry-cli`) | Same as `wasm-file` |

Unpinned `wasm-registry` sources (no `@version`) are a warning. `registry` names deployments, which aren't versioned, so `@version` there is an error. A Registry source on a network without a Registry (anything but testnet and mainnet, unless `STELLAR_REGISTRY_CONTRACT_ID` is set) is a `no-registry` error: override that network. A `workspace` contract on a network with `allow-deploy: false` is an error: allow deploys there, or override that network with `type: contract`.

#### Constructor `args`

Written as YAML values and checked by stellar-cli against the contract's spec at deploy time:

```yaml
args:
  name: ExampleToken # String / Symbol
  decimals: 7 # u32
  admin: ${account.me} # Address (the account alias resolves to its G… address)
  initial_supply: 1000000000000000000000000 # i128/u128/u256 read exactly, no quotes needed
  recipients: ["${account.me}", "${account.alice}"] # Vec; quote ${…} inside [ ] or { }
  config: { fee_bps: 30, paused: false } # struct / map
  metadata: null # left out, so an Option parameter is None
```

No shell is involved: `$(stellar keys address me)` is passed as literal text. Use `${account.me}`.

### Interpolation

| Reference | Value | Allowed in |
|---|---|---|
| `${env.NAME}` | Environment variable; error if unset | Network fields, `args` |
| `${env.NAME:-default}` | Variable, or `default` if unset | Network fields, `args` |
| `${account.NAME}` | That account's address; must be in the network's `accounts` | `args` |
| `${network.name}`, `${network.rpc-url}`, `${network.passphrase}` | The selected network's resolved values | `args` |

`$${` is a literal `${`. `contract`, `wasm-hash` and `registry` namespaces are reserved and rejected today.

### `extensions`

Map of extension name to its config, run in order on every network. The value is passed verbatim as the extension's `config` JSON (keys keep their spelling, e.g. the reporter reads `warn_size_kb`). Extensions are binaries named `stellar-scaffold-<name>` on `PATH`.

## `.env`

New projects keep it in `app/`, because `npm run dev` runs `stellar scaffold watch` from there and Vite reads it from there too.

```bash
# STELLAR_NETWORK=testnet                   # network the CLI builds for
# MAINNET_RPC_TOKEN=                        # secrets referenced as ${env.NAME}
```

A `STELLAR_NETWORK` set in the shell wins over `.env`. The frontend needs no network variables: `app-lib` reads the network from the generated clients. `PUBLIC_*` variables are still exposed to the frontend by Vite for your own values.

The `stellar` CLI loads `.env` from the current directory before running a plugin, so `stellar scaffold …` (and `npm run dev`) see `STELLAR_NETWORK`. Running the `stellar-scaffold` binary directly does not load `.env`.

## `Cargo.toml` contract metadata

```toml
[package.metadata.stellar]
cargo_inherit = true            # copy name, authors, homepage → home_domain, repository → source_repo, version → binver (SEP-47)
name = "my-awesome-contract"    # override an inherited value
```

`build` writes this metadata into each contract's Wasm.

## Legacy: `environments.toml`

Projects with an `environments.toml` and no version 2 `scaffold.yml` keep networks, accounts and contracts in `environments.toml`, per environment (`development`, `testing`, `staging`, `production`), selected by `STELLAR_SCAFFOLD_ENV`. `build` still reads them, and ignores `--network`. Directories default to `contracts/` and `app-lib/clients/`; a version 1 `scaffold.yml` beside it can move them with `config:` `contracts_dir`/`clients_dir`, and nothing else in that file is read.

To convert:

- `version: 2`; an old `config:` → `project:` with `contracts-dir`/`clients-dir`.
- Each `[<env>.network]` → a `networks:` entry. `run_locally` → `start-container`. An account with `default = true` → `default-account`.
- Each `[<env>.contracts.<name>]` → one `contracts.<name>` entry with `type: workspace` + `source: <crate>` (or `type: contract` + `source: <id>` where it had `id`), listing each network it belongs on.
- `constructor_args = "--admin me"` → `args: { admin: ${account.me} }`. `$(stellar keys address x)` → `${account.x}`. `STELLAR_ACCOUNT=x` prefix → `signer: x`.
- `after_deploy` → `after-deploy: [method, …]`, no-argument calls only.
- `client = false` → `client: false` on the contract (not per network).
- `extensions = [...]` and `[<env>.ext.<name>]` → the top-level `extensions:` map.
- `.env`: `STELLAR_SCAFFOLD_ENV=…` → `STELLAR_NETWORK=…`. Delete `environments.toml`.

Run `stellar scaffold config check` until clean.
