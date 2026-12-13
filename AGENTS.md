# Rules for agents working in this repository

Budget is small (one $20 subscription, 5 h windows). Work so that a run can stop at any moment and the
next run resumes cheaply.

## Resume (start of every run)

1. Read `PROGRESS.md` (checklist, "Next", resume notes). Nothing else up front.
2. Read `PLAN-SUMMARY.md` only if the next step needs plan context; then read only the referenced line
   range of `plan/multica-fleet/main.typ` (`sed -n 'A,Bp'`). Never read the PDF or the whole `main.typ`.
3. Read only the code files the step touches.

## Work

- **No subagents.** One step at a time, in the foreground.
- **One step = one commit**, pushed to `main` right away. The same commit updates `PROGRESS.md`
  (status, short notes, "Next"). An unfinished step is simply redone; never leave half a step committed.
- Steps are small (≈20–30 min). If a step turns out bigger, split it in `PROGRESS.md` first.
- Keep tool output short: `cargo ... 2>&1 | tail -30`, `grep -n`, line ranges.
- Before committing: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace` (output tailed).

## Toolchain

`nix develop -c cargo ...` (flake dev shell), or without flakes:
`nix shell nixpkgs#cargo nixpkgs#rustc nixpkgs#gcc nixpkgs#rustfmt nixpkgs#clippy -c cargo ...`.
No cluster access from agent runtimes: Kubernetes manifests are checked with unit tests / snapshots;
cluster runs (spike, e2e) are done by a human and recorded in `PROGRESS.md`.

## Conventions

- Names from the plan: API group `fleet.niki-on-github.github.io`, version `v1alpha1`, kinds `Account`,
  `Machine`, `MachineProfile`; namespaces `fleet-system`, `fleet-<user>`.
- Installation config only through `FLEET_*` environment variables (defaults in `crates/api/src/config.rs`).
- Files copied from `niki-on-github/multica-agent-runtime` (MIT) keep their content; note the origin in
  the commit message.
