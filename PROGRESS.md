# multica-fleet progress

**Next: P2a** · Rules: `AGENTS.md` · Plan: `PLAN-SUMMARY.md` (line refs into `plan/multica-fleet/main.typ`)

| Step | What | Status | Notes |
|------|------|--------|-------|
| S0 | bootstrap: PROGRESS, PLAN-SUMMARY, AGENTS.md, flake dev shell, empty cargo workspace (5 crates) | done | |
| S1 | P0 spike manifests in `spike/` + `spike/CHECKLIST.md` | done | waiting for a human cluster run |
| S2 | `crates/api`: CRD types Account, Machine, MachineProfile + `crdgen` bin + tests | done | CRDs generated to `charts/multica-fleet/crds/crds.yaml` (test checks freshness) |
| S3 | `crates/api`: `FLEET_*` config with defaults + tests | done | `api::Config::from_env`, `parse_duration`, `go_duration` |
| S4 | `crates/multica-client`: me, runtimes, agents, env (reqwest) + wiremock tests | done | shapes from Multica v0.15.0 handlers; lists are bare arrays, `X-Workspace-ID` header |
| S5a | controller: Account → desired objects (namespace, NetworkPolicies, quota, SA, key Secret copy), pure fns + tests | done | `controller::account::desired`; ns not owned by Account (finalizer deletes) |
| S5b | controller: kube-runtime loop for Account (server-side apply, status, finalizer stub), `main` with config | done | compiles, untested on a cluster (no kubectl here); key rotation seen within 10 min requeue |
| S6 | controller: Machine → StatefulSet/PVC/Secret builder (pure fns + tests) | done | `controller::machine::{desired, validate_profile}`; pod-template hash annotation; no egress NetPol per profile yet (P4) |
| S9 | Helm chart (CRDs, controller, RBAC, ConfigMap from values) | done | `helm lint` ok (nixpkgs#kubernetes-helm); portal added in P3 |
| P2a | `images/machine/`: copy Dockerfile + rootfs from multica-agent-runtime, drop web UI/ttyd, entrypoint: `FLEET_DOCKER_DEVICE`, `FLEET_MACHINE_CLIS` | todo | |
| P2b | `crates/fleet-agent`: token auth, `GET /status` (daemon health), `POST /drain`, disk usage; tests | todo | |
| P2c | fleet-agent: terminal (PTY over WebSocket), file upload | todo | |
| P2d | `images/controller/` + `images/portal/` Dockerfiles, GitHub workflow (build, test, images) | todo | |
| S7 | controller: Machine reconcile loop, phases, pause, finalizer (status via fleet-agent) | todo | needs P2b |
| S8 | controller: update/drain logic (whenIdle/now, parallel limit) | todo | needs P2b + spike results |
| P3 | portal | later | split into steps when reached |
| P4/P5 | policies, ops, migration | later | |

## Resume notes (overwrite each run, ≤10 lines)

- Toolchain: rust 1.99 via nix works in agent runtime (`nix shell nixpkgs#cargo ...`, see AGENTS.md).
- Verify in P2: daemon `MULTICA_GC_*` take Go durations (`go_duration` emits `336h`).
- Multica API source: `git clone --depth 1 --branch v0.15.0 --filter=blob:none --sparse https://github.com/multica-ai/multica` + `git sparse-checkout set server/internal/handler server/cmd/server` (routes in `cmd/server/router.go`).
- P2 image must handle `FLEET_DOCKER_DEVICE` (format+mount block dev at /data/docker, see spike) and `FLEET_MACHINE_CLIS` (only these CLIs).
- Source of the machine image: `https://github.com/niki-on-github/multica-agent-runtime` (MIT),
  clone shallow outside the repo when needed.

## Spike results (filled in by a human)

_none yet_
