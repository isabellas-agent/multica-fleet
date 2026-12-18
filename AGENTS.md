# Rules for agents working in this repository

Budget is small (one $20 subscription, 5 h windows). Work so that a run can stop at any moment and the
next run resumes cheaply.

## Start of every run

1. The task comes from the issue; `docs/` (start with `docs/README.md`) describes what exists and why.
2. Read only the code files the step touches.

## Work

- **No subagents.** One step at a time, in the foreground.
- **One step = one commit**, pushed to `main` right away. The same commit updates `docs/` when behaviour
  changes. An unfinished step is simply redone; never leave half a step committed.
- Steps are small (≈20–30 min); keep a multi-step plan in the issue, not in the repository.
- Keep tool output short: `cargo ... 2>&1 | tail -30`, `grep -n`, line ranges.
- Before committing: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace` (output tailed).
- Builds are slow, see `docs/development.md`. Never run a separate `cargo build`: clippy and test
  compile what they need. Always `--workspace`, never `-p <crate>` — `-p` resolves other dependency
  features and recompiles dozens of crates (215 s instead of 20 s). To run some tests only, filter
  by name: `cargo test --workspace -- machines`. Portal integration tests are modules of
  `crates/portal/tests/it/` (one test binary); add new ones there, not as new files in `tests/`.

## Toolchain

Everything for development is in the flake dev shell: `nix develop -c cargo ...`, `nix develop -c helm ...`,
`nix develop -c shellcheck ...`, `nix develop -c node ...`, `nix develop -c esbuild ...`,
`nix develop -c python3 ...`, `nix develop -c jq ...`. It provides cargo, rustc, rustfmt, clippy,
rust-analyzer, gcc, pkg-config, kubectl, kubernetes-helm (helm), kind, typst, shellcheck, nodejs,
esbuild, python3, jq and sccache. Without flakes, install the same set:
`nix shell nixpkgs#cargo nixpkgs#rustc nixpkgs#gcc nixpkgs#pkg-config nixpkgs#rustfmt nixpkgs#clippy nixpkgs#shellcheck nixpkgs#nodejs nixpkgs#esbuild nixpkgs#python3 nixpkgs#jq nixpkgs#sccache -c cargo ...` (without its environment variables).
The dev shell sets up sccache (one compile cache for all checkouts and agents of a machine) and
`CARGO_BUILD_JOBS` from the CPUs nobody else is using right now (`dev/build-jobs.sh`); an already
set variable wins, `RUSTC_WRAPPER=` turns sccache off.
No cluster access from agent runtimes: Kubernetes manifests are checked with unit tests / snapshots;
cluster runs (e2e, product-install checks) are done by a human and recorded in the issue.

## Conventions

- Names from the plan: API group `fleet.niki-on-github.github.io`, version `v1alpha1`, kinds `Account`,
  `Machine`, `MachineProfile`; namespaces `fleet-system`, `fleet-<user>`.
- Installation config only through `FLEET_*` environment variables (defaults in `crates/api/src/config.rs`).
- Files copied from `niki-on-github/multica-agent-runtime` (MIT) keep their content; note the origin in
  the commit message.
