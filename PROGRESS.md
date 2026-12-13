# multica-fleet progress

**Next: P3 (split into steps first)** · Rules: `AGENTS.md` · Plan: `PLAN-SUMMARY.md` (line refs into `plan/multica-fleet/main.typ`)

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
| P2a | `images/machine/`: copy Dockerfile + rootfs from multica-agent-runtime, drop web UI/ttyd, entrypoint: `FLEET_DOCKER_DEVICE`, `FLEET_MACHINE_CLIS` | done | shellcheck ok; image NOT built yet (heavy) locally — built in CI (P2d) |
| P2b | `crates/fleet-agent`: token auth, `GET /status` (daemon health), `POST /drain`, disk usage; tests | done | routes `/healthz`, `/v1/status`, `/v1/drain`, `/v1/disk`; plain HTTP :8443 + Bearer token (NetPol limits callers) |
| P2c | fleet-agent: terminal (PTY over WebSocket), file upload | done | `GET /v1/terminal?mode=shell\|login&login=<name>&cols&rows` (binary = bytes, text = `{"type":"resize"}`), idle close; login = name from `FLEET_LOGIN_COMMANDS` (`name` or `name=cmd line`, built-ins for claude/codex/gh), no user args; `PUT /v1/files?path=` ≤1 MiB, 0600, atomic. Controller passes `FLEET_LOGIN_COMMANDS`, `FLEET_SHELL_IDLE_TIMEOUT_SECONDS`. Who may open a shell = portal (P3) |
| P2d | `images/controller/` + `images/portal/` Dockerfiles, GitHub workflow (build, test, images); machine image builds fleet-agent + entrypoint starts it (`FLEET_AGENT_TOKEN_FILE`); Multica LICENSE | done | controller image + fleet-agent stage built locally; full machine image only in CI (`.github/workflows/ci.yml`, pushes ghcr.io/<owner>/... on main); portal image in P3 |
| S7a | controller: machine decision logic (phases, whenIdle/now, drain, pause, parallel limit input) + fleet-agent token Secret/mount | done | `controller::machine_state::decide`; `machine::{agent_token_secret,new_token}` |
| S7b | controller: Machine reconcile loop: load Account + profile (own ns, else fleet-system), validate, create token Secret once, apply Service/StatefulSet per `decide`, call fleet-agent (`/v1/status`, `/v1/drain`), status (phase, runtimes, activeTasks, pendingChanges, updateWaitingSince), count updates in progress for the parallel limit | done | `controller::machine_controller`; compiles + pure helpers tested, untested on a cluster; `status.runtimes` = daemon `/health` (workspace + runtime id, provider empty), kept while daemon down; profile changes picked up by 60 s requeue (no profile watch yet); volumeClaimTemplates are immutable → storage size changes fail to apply (handle in P4) |
| S7c | controller: Machine finalizer: drain, delete runtimes via multica-client (agents bound → condition), delete StatefulSet | done | finalizer `fleet.niki-on-github.github.io/machine`; order: drain (if tasks run) → delete StatefulSet → wait for pod gone → delete `status.runtimes` with the account key (409 → condition `Deleting/AgentsBound`, retried every 60 s; 404 = gone). Runtimes never seen in `/health` are not deleted. Admin escape hatch: remove the finalizer by hand |
| P3 | portal | later | split into P3a.. at the start of the next run (read plan L417–450 + appendix L840–849 first) |
| P4/P5 | policies, ops, migration | later | |

## Resume notes (overwrite each run, ≤10 lines)

- Toolchain: rust 1.99 via nix works in agent runtime (`nix shell nixpkgs#cargo ...`, see AGENTS.md).
- Verified: daemon `MULTICA_GC_*` parse Go-style durations; `MULTICA_<CLI>_PATH` to a missing absolute path disables a CLI (agents_probe.go).
- Multica API source: `git clone --depth 1 --branch v0.15.0 --filter=blob:none --sparse https://github.com/multica-ai/multica` + `git sparse-checkout set server/internal/handler server/cmd/server` (routes in `cmd/server/router.go`).
- fleet-agent token: Secret `<machine>-fleet-agent` (key `token`) mounted at `/etc/fleet-agent`; created once by the Machine loop.
- Machine loop: drain + apply in the same round; fleet-agent URL `http://<m>-0.<m>.<ns>.svc:8443`; `Ctx` (client, config, http) lives in `controller/src/lib.rs`.
- Drain assumption to confirm in spike 3a: after `POST /shutdown` the daemon finishes running tasks while the pod is terminating (grace = drain timeout).
- Source of the machine image: `https://github.com/niki-on-github/multica-agent-runtime` (MIT),
  clone shallow outside the repo when needed.

## Spike results (filled in by a human)

_none yet_
