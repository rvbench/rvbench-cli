[简体中文](README_ZH.md) | English

# rvbench-cli

The rvbench control-plane client and offline contract validator. Rust native, no Python wrapper; `rvbench --help` lists every subcommand.

This repository was split out of the `cli/` directory of the main rvbench repository on 2026-10-19 (commit `31a43fc`) and is released on its own. It pins `rvbench-protocol` as a git dependency.

## Installation

```sh
cargo install --path . --locked     # installs both rvbench and rb-cli
cargo build --release --locked      # or just build the artifacts
```

`rb-cli` is a command alias of `rvbench`: both bin targets share one entry point (`src/cli.rs`), so arguments, exit codes and output are identical, and the usage line shows the name of the binary that was actually invoked.

```sh
rvbench --help
rb-cli --help        # same subcommand set
```

## Subcommands

| Command | What it does |
| --- | --- |
| `init` | Scaffold a hello-world environment (worker / manager / suite) |
| `control` | Manager queue and cluster endpoints: `submit` / `get` / `hw` / `jobs` / `workers` / `capabilities` / `cancel` / `drain` |
| `auth` | Manager `/auth/*` endpoints: `login` / `status` / `logout` |
| `worker` | Direct-to-worker endpoints: `submit` / `get` / `cancel` / `capabilities` / `metrics` / `manage` |
| `validate` | Offline contract validation: `spec` / `hidden` / `results` / `baseline-results` |
| `digest` | Spec digest, optionally for a single baseline entry |

`--base` is the only global flag. `--direct` belongs to `control submit`, `--wait` to `control submit` / `control get` / `worker submit` / `worker get`, and `--quiet` to `worker submit`.

## Init

`rb-cli init` pulls the components and generates a local environment that can run hello-world end to end: worker / manager sources and configs, the hello-world suite, the contract schemas, a `JobRequest` that can be submitted as is, plus a Makefile and a `rvbench.init.json` that records each component's origin and content digest.

```sh
rb-cli init demo                              # worker + manager + suite
rb-cli init demo --worker --backend k1        # worker only (manager: null, standalone)
rb-cli init demo --source git                 # uses the local git credentials, for private repos
rb-cli init demo --source local --local-root ../code_repos   # offline, copies a local checkout
```

| Option | Meaning |
| --- | --- |
| `--worker` / `--manager` / `--suite` | Pick components; with none given all three are fetched |
| `--source github\|git\|local` | `github` pulls a tarball (private repos need `GH_TOKEN` / `GITHUB_TOKEN`), `git` runs `git clone --depth 1`, `local` copies a local checkout |
| `--ref` | Branch / tag / commit, default `main` |
| `--local-root` | Checkout root for `--source local` (default: `RVBENCH_REPO_ROOT`) |
| `--backend k3\|k1` | Written into the worker config and the sample `JobRequest`; default `k3` |
| `--manager-port` / `--worker-port` / `--bind` | Listen addresses written into the generated configs; default `127.0.0.1` with ports `18800` / `18801` |
| `--proxy` | Proxy used for the GitHub download |
| `--build` | Run `cargo build --release --locked` on the fetched components |
| `--force` | Overwrite a non-empty target directory (otherwise it must be empty) |
| `--json` | Print the manifest instead of the human-readable summary |

Components land in `manager/`, `worker/` and `suites/kernels/hello-world/`; with the suite selected, `schemas/` holds the four contract schemas, `jobs/hello-world.json` holds the submit-ready `JobRequest`, and `data/manager` + `data/worker` hold the service data directories. `Makefile`, `README.md`, `.gitignore` and `rvbench.init.json` (schema `rvbench.init/1`: per-component source, ref, commit, file count and content SHA-256) are always written.

Afterwards, follow the `README.md` / `Makefile` in the generated directory: `make build` → `make manager` / `make worker` → `make validate` → `make submit`. The `validate` and `submit` targets exist only when the suite was selected. `data_dir` in `config.json` is a relative path, so the services must be started from the environment root and the whole directory can be moved to the board as is; re-running with `--force` re-pulls the components and overwrites the configs, `data/` is kept.

## Control plane

`--base` points at the manager (default `http://127.0.0.1:18800`).

```sh
rvbench control workers                      # nodes
rvbench control capabilities                 # capability table
rvbench control jobs                         # job list
rvbench control submit job.json --wait       # submit
rvbench control get JOB_UUID --wait          # query
rvbench control hw JOB_UUID                  # flat hardware-metric table
rvbench control cancel JOB_UUID              # cancel a queued or running job
rvbench control drain WORKER_ID              # drain a node
```

`control submit` takes a bare `JobRequest` and sends it as the request body; `--direct` wraps the same job as a `WorkerSubmission` envelope, the shape a worker receives. `--runtime ID[@VER]`, `--source-kind c|python|triton|mlir` and `--entry SYMBOL` fill in the runtime fields (`--source-kind` and `--entry` require `--runtime`); `--legacy` writes the deprecated `implementation` field instead of the new runtime fields.

## Direct worker

No manager in between: straight to the worker's `/jobs`. When `--base` is omitted it defaults to `http://127.0.0.1:18801`.

```sh
rvbench --base http://10.18.60.18:18801 worker submit job.json --wait
rvbench --base http://10.18.60.18:18801 worker submit job.json --wait --quiet   # only "<job_id> <state>"
rvbench --base http://10.18.60.18:18801 worker get JOB_UUID
rvbench --base http://10.18.60.18:18801 worker cancel JOB_UUID
rvbench --base http://10.18.60.18:18801 worker capabilities
rvbench --base http://10.18.60.18:18801 worker metrics
```

Job files come in two shapes: a bare `JobRequest`, or a `{"request": ...}` wrapper; both are accepted and validated against the contract before anything is sent, and the request body on the wire is always a `WorkerSubmission` (without an assignment).

`--wait` polls to a terminal state (`GET /jobs/{id}?wait=25`, bounded to one hour); a terminal state other than `done` exits with code 3. HTTP failures exit with 1, and the direct-worker path prefers the contract's `error` field in the message. Targets on loopback bypass `HTTP_PROXY`; the control-plane client keeps the system proxy.

## Auth and worker records

`rvbench auth login` runs the GitHub device flow (or `--static <login>` for a local static provider) and exchanges the token with the manager. The session is stored per host in the credentials file (`%APPDATA%\rvbench\credentials`, otherwise `~/.config/rvbench/credentials`), written atomically and tightened to 0600 on POSIX. `auth status` shows the principal, the roles and a token prefix; `auth logout` revokes the session server-side (`--force` deletes the local section only).

`rvbench worker manage` manages the manager-facing worker records: `create` (issues a one-time token, needs a logged-in user), `login` (claim flow: the manager issues a short code, the browser confirms it, the token is written to the file the worker service reads), `status` and `logout`.

## Environment variables

| Variable | Read by | Meaning |
| --- | --- | --- |
| `GH_TOKEN` / `GITHUB_TOKEN` | `init` | Token used to pull private GitHub tarballs |
| `RVBENCH_REPO_ROOT` | `init` | Default checkout root for `--source local` |
| `RVBENCH_TOKEN` | `auth`, `control` | Bearer token; takes precedence over the credentials file |
| `RVBENCH_CLIENT_ID` | `auth login` | Overrides the built-in GitHub OAuth App client id |
| `RVBENCH_WORKER_TOKEN` | `worker manage status` | Token the worker service reads |
| `APPDATA` / `HOME` | `auth`, `worker manage` | Where the credentials and worker-token files live |

clap's `env` feature is enabled in `Cargo.toml`, but no argument declares an environment-backed default today.

## Offline validation

No network access; the contract schemas are embedded at compile time (`include_str!` over `contracts/schemas/*.json`), so a single binary can validate any document.

```sh
rvbench validate spec examples/hello-world/spec.json
rvbench validate results examples/hello-world/eval_results.json --spec examples/hello-world/spec.json
rvbench validate baseline-results examples/baseline/baseline-results.json --spec examples/baseline/spec.json
rvbench digest examples/hello-world/spec.json
rvbench digest examples/baseline/spec.json --baseline torch_abs
```

`validate hidden` checks a hidden-suite definition against the public `spec.json` it points at (`public_spec.path` must be relative and end in `spec.json`); this repository ships the hidden schema, not hidden case definitions. `validate results` also accepts `--hidden-spec`, which requires `--spec`.

`validate spec|hidden --require-ready` returns 2 while readiness blockers remain; a valid contract and a verified run on the board are two different things.

`digest --baseline <id>` prints the baseline entry's `implementation_sha256` and the digests of the cases it covers; the id must be one of the spec's `baseline.entries` (for example `torch_abs` in `examples/baseline/spec.json`).

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Runtime or contract error: HTTP failure, invalid job file, invalid document, unknown baseline id |
| 2 | `validate spec\|hidden --require-ready` with readiness blockers left; `control submit --legacy` with a runtime that has no legacy mapping; clap usage errors |
| 3 | `worker submit --wait` reached a terminal state other than `done` |

`control submit` / `control get --wait` poll to a terminal state as well, but always exit with 0.

## Library

`rvbench_cli` is also a library, so tools can reuse the same validation and I/O:

- `spec` / `results` / `baseline` / `hidden`: schema and semantic validation, readiness, digests
- `files`: atomic writes
- `control`: the manager's queue and cluster endpoints
- `worker` / `worker_cmd`: direct-to-worker submit, query, cancel and capabilities, plus the manager-facing worker records
- `auth`: login, status, logout and the local credentials file
- `init`: the scaffolding generator
- `cli`: the clap definitions shared by both bin targets

`json` (strict parsing, canonical serialization, SHA-256) comes from `rvbench-protocol` and is shared with manager / worker.

## Layout

```
rvbench-cli/
├── src/                  lib + bin sources (one lib, two bin entry points)
├── tests/                contract regressions (parity / baseline / commands / contracts / init / runtime / worker)
├── contracts/            copy of the main repo's contracts: schemas embedded at compile time, api/openapi.json compared byte for byte
├── examples/             hello-world and baseline smoke samples
└── .github/workflows/    CI: fmt / test / clippy plus contract validation, on Linux and Windows
```

`contracts/` is a read-only copy of the main repo's `contracts/`: the canonical copy lives in the main repo, and changes are synced from there with the main repo's `python tools/sync_cli.py <checkout of this repo>` (that script lives in the main repo, not here). `tests/contracts.rs` keeps the copy byte-identical to `rvbench-protocol::SPEC` and LF-only.

## Version relationships

- `rvbench-protocol` is a git dependency pinned to rev `5a8d93872938c1b89ad50cb8e431c5918c27062b` of `https://github.com/rvbench/rvbench-core-rust.git`. Changing the protocol means pushing the protocol repository first, then updating the rev in `Cargo.toml` and `Cargo.lock` here.
- The contract copy in `contracts/` must stay byte-identical to `rvbench-protocol::SPEC` (`tests/contracts.rs`): change the contract in the main repo, sync it, regenerate the protocol types, then bump the rev.
- This repository's own history starts with the split from the main repo on 2026-10-19 (commit `31a43fc`).
