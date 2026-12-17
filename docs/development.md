# Development: build and test times

Measured in HOME-39 (2026-12-17) on an agent runtime: 5 CPU cores, 12 GB RAM, Rust 1.99 from the flake
dev shell, a fresh checkout and a `~/.cargo` registry shared with other workspaces on the same machine.
Other builds may have been running on the runtime at the same time, so take single numbers as ±20 %.

## Fresh workspace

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

## Working on a change

One portal source file touched, then `cargo test --workspace` (from `cargo --timings`):

| Layout | Units rebuilt | Time |
|---|---|---|
| as in the repository: full debug info, 8 portal integration test binaries | 11 | **73.7 s** |
| experiment: `debug = "line-tables-only"` (deps: `debug = false`) + one portal test binary | 5 | **18.9 s** |

Most of the 73.7 s is linking: every file in `crates/portal/tests/` is its own binary, and each one
links the whole dependency tree with full debug info (17–21 s per binary). The experiment is not
merged yet (see the plan in HOME-39).

Pitfall: `cargo test -p portal` after a workspace build took **215 s** — `-p` resolves different
dependency features than `--workspace`, so 35 dependency crates were compiled again (and the next
`--workspace` run uses the first set again). Always use `--workspace` (as `AGENTS.md` says).

## CI (GitHub Actions, December 2026)

About 5–6 minutes per push:

| Job | Time | Main cost |
|---|---|---|
| `rust` | ~1.3 min | rust-cache restore 13–21 s, clippy 8–11 s, tests 35–37 s |
| `chart-and-scripts` | <10 s | |
| `images` ×3 (after `rust`) | 2.5–4 min each | cold `cargo build --release` (thin LTO) of the whole dependency tree |

The image builds start only after `rust`, and buildkit's `--mount=type=cache` is not kept between
GitHub runs (only the layer cache in `type=gha` is), so every image compiles all dependencies again —
three times per push (portal, controller, fleet-agent).
