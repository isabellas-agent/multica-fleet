# multica-fleet documentation

This is the living documentation of multica-fleet: what is implemented, how it works and why it works
that way. The original design plan (Typst sources and PDF) was removed from the repository and lives in
the git history, as do the former plan summary and step log. Where code and the old plan differ, this
directory and `../README.md` win.

| Document | Contents |
|---|---|
| [architecture.md](architecture.md) | components, CRDs, the life of a machine, storage and retention, security |
| [portal.md](portal.md) | the web UI: login, machines, agents, agent profiles, agent activity, audit, usage statistics |
| [operations.md](operations.md) | install, upgrade, configuration, backups, troubleshooting, cluster tests |
| [development.md](development.md) | build setup for parallel agents (sccache, build jobs), measured build, test and CI times |
| [status.md](status.md) | what is implemented (and why), and the open points of the original plan that are **not** implemented |
| [../README.md](../README.md) | short project README, requirements, quick install |

## Reading order

1. `README.md` — what the project is and what a machine looks like.
2. `architecture.md` — how the pieces fit.
3. `operations.md` — how to run it.
4. `status.md` — how far it is from the plan, and what is left.

## Conventions

- API group `fleet.niki-on-github.github.io`, version `v1alpha1`, kinds `Account` (cluster-scoped),
  `Machine`, `MachineProfile` (namespace-scoped).
- Installation lives in namespace `fleet-system`; each account gets `fleet-<account>`.
- All installation settings are environment variables with the `FLEET_` prefix
  (`crates/api/src/config.rs`, chart `charts/multica-fleet/values.yaml`).
- Every controller/portal decision that a human may need to understand is written to the object's
  `status.conditions`, not only to the log.
