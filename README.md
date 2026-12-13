# multica-fleet

Per-user Multica machines on Kubernetes: every Multica machine is one permanently running pod (stock
`multica daemon`, CLIs, Docker and Nix in a Kata VM) that its owner manages in a web portal.

- Plan: `plan/multica-fleet/` (PDF + Typst source), summary in `PLAN-SUMMARY.md`
- Progress: `PROGRESS.md`
- Crates: `crates/api` (CRDs, config), `crates/multica-client`, `crates/controller`, `crates/portal`,
  `crates/fleet-agent`
- Dev shell: `nix develop`

Built on [Multica](https://github.com/multica-ai/multica).
