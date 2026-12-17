# Development: build and test times

## Setup (HOME-39)

- `[profile.dev]`: `debug = "line-tables-only"` for our crates, no debug info for dependencies.
- Portal integration tests are one test binary: `crates/portal/tests/it/` (`main.rs` + one module
  per area). Only `tests/app_name.rs` stays separate (it sets a process-wide name).
- The flake dev shell sets (an already set variable wins):
  - `RUSTC_WRAPPER=sccache`: compile cache in `SCCACHE_DIR`. On fleet machines that is
    `/data/cache/sccache`, shared by all agents (the task sandbox binds `/data/cache`, see
    `AGENT_SANDBOX_CACHE`), else `~/.cache/sccache`. `RUSTC_WRAPPER=` turns it off.
  - `CARGO_HOME=/data/cache/cargo` on fleet machines: sccache hits Rust crates only when their
    sources have the same path, and a per-agent home would give every agent its own registry path.
  - `SCCACHE_SERVER_UDS`: one sccache server per task, on a socket in the task's temp dir — task
    sandboxes share the network, and a server on the default TCP port would compile for another
    task whose files it cannot see.
  - `CARGO_BUILD_JOBS` from `dev/build-jobs.sh`: the container's CPUs (cgroup `cpu.max`) minus what
    is busy in it over 0.5 s (cgroup `cpu.stat`), at least 1. Recomputed on every `nix develop`.
- `AGENTS.md`: no separate `cargo build`, always `--workspace` (see the `-p` pitfall below).

## Before (baseline)

Measured in HOME-39 (2026-12-17) on an agent runtime: 5 CPU cores, 12 GB RAM, Rust 1.99 from the flake
dev shell, a fresh checkout and a `~/.cargo` registry shared with other workspaces on the same machine.
Other builds may have been running on the runtime at the same time, so take single numbers as ±20 %.

### Fresh workspace

| Step | Time |
|---|---|
| `nix develop -c true`, first time on the machine (dev shell downloaded from the Nix cache) | 89.5 s |
| `nix develop -c true`, later | 3.3 s |
| `cargo fetch --locked` (crates already in the shared registry) | 2.6 s |
| `cargo build --workspace --all-targets --locked`, cold (342 crates) | **551 s** |
| `cargo clippy --workspace --all-targets -- -D warnings` after that build | **275 s** |
| `cargo test --workspace --locked` after that build | 27 s |
| `cargo test --workspace --locked`, nothing changed (= running the tests) | 18.6 s |
| `cargo fmt --all --check` (mostly the `nix develop` start) | 18.4 s |
| size of `target/` afterwards | 4.3 GB |

A new workspace therefore needs about **15 minutes** before its first test run: almost all of it
compiles the dependencies — once for `build`/`test` (code generation) and once more for `clippy`
(check metadata, which a build does not produce).

### Working on a change

One portal source file touched, then `cargo test --workspace` (from `cargo --timings`): 11 units,
**73.7 s**. Most of it was linking: every file in `crates/portal/tests/` was its own binary, and each
one linked the whole dependency tree with full debug info (17–21 s per binary). With less debug info
and one portal test binary an experiment rebuilt 5 units in 18.9 s.

Pitfall: `cargo test -p portal` after a workspace build took **215 s** — `-p` resolves different
dependency features than `--workspace`, so 35 dependency crates were compiled again (and the next
`--workspace` run uses the first set again). Always use `--workspace`.

## After (same runtime, same day, other agents busy on it)

| Case | clippy | test | `target/` |
|---|---|---|---|
| baseline: fresh checkout (`build` + `clippy` + `test`) | 275 s (+ 551 s build) | 27 s | 4.3 GB |
| fresh checkout, empty sccache | 481 s | 374 s | 1.4 GB |
| second checkout, same cargo home, warm sccache | **265 s** | **303 s** | 1.2 GB |
| second checkout, *other* cargo home (registry path), warm sccache | 378 s | – | |

- A fresh checkout now needs about 14 min without and about 9.5 min with a warm cache (baseline:
  about 14 min). sccache hits 100 % of the C/assembly objects (ring, aws-lc) and 76–78 % of the
  Rust compilations when the registry path is the same; with another path it hits no Rust crate —
  hence the shared `CARGO_HOME`.
- What a warm cache cannot save: build scripts and proc-macros (sccache does not cache them), crates
  with a build script (their `OUT_DIR` is inside the checkout's `target/`), our own crates, and
  linking the test binaries.
- After touching one portal file: `cargo test --workspace` 52 s wall (38 s compile + tests + shell),
  the same with and without sccache.
- `dev/build-jobs.sh` printed 5 on an idle runtime, 3 with one other build, 1 during a Docker build.

## CI (GitHub Actions)

Baseline, December 2026, about 5–6 minutes per push:

| Job | Time | Main cost |
|---|---|---|
| `rust` | ~1.3 min | rust-cache restore 13–21 s, clippy 8–11 s, tests 35–37 s |
| `chart-and-scripts` | <10 s | |
| `images` ×3 (after `rust`) | 2.5–4 min each | cold `cargo build --release` (thin LTO) of the whole dependency tree |

buildkit's `--mount=type=cache` is not kept between GitHub runs (only the layer cache in `type=gha`
is), so every image compiled all dependencies again — three times per push.

Now:

- The Rust images build their dependencies in a layer of their own (cargo-chef: `cargo chef cook`
  from a recipe of `Cargo.toml`/`Cargo.lock`), which the GHA layer cache keeps. Locally (6 CPUs) the
  controller image took 198 s cold and **51 s** after a code change.
- `images` runs in parallel with `rust` and pushes only `sha-<short>`; `tag-main` points `main` (the
  chart's default tag) at those images once `rust`, `chart-and-scripts` and all images passed.
