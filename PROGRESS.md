# multica-fleet progress

**Next: P3d** · Rules: `AGENTS.md` · Plan: `PLAN-SUMMARY.md` (line refs into `plan/multica-fleet/main.typ`)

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
| S7b | controller: Machine reconcile loop: load Account + profile (own ns, else fleet-system), validate, create token Secret once, apply Service/StatefulSet per `decide`, call fleet-agent (`/v1/status`, `/v1/drain`), status (phase, runtimes, activeTasks, pendingChanges, updateWaitingSince), count updates in progress for the parallel limit | done | `controller::machine_controller`; compiles + pure helpers tested, untested on a cluster; `status.runtimes` = daemon `/health` (workspace + runtime id, provider empty), kept while daemon down; profile changes picked up by 60 s requeue (no profile watch yet); storage: see S7d |
| S7c | controller: Machine finalizer: drain, delete runtimes via multica-client (agents bound → condition), delete StatefulSet | done | finalizer `fleet.niki-on-github.github.io/machine`; order: drain (if tasks run) → delete StatefulSet → wait for pod gone → delete `status.runtimes` with the account key (409 → condition `Deleting/AgentsBound`, retried every 60 s; 404 = gone). Runtimes never seen in `/health` are not deleted. Admin escape hatch: remove the finalizer by hand |
| S7d | controller-owned PVCs instead of volumeClaimTemplates, so volumes can grow later | done | PVCs `<machine>-home/-data/-docker`, server-side applied every round before the StatefulSet; pod volumes reference them. Reclaim `Delete` = ownerRef to Machine (GC after finalizer), `Retain` = no owner. Apply errors (shrink, class change, class without `allowVolumeExpansion`) → condition `StorageApplied=False/ApplyFailed`, reconcile continues. RBAC: PVC create/update |
| P3a | portal skeleton: axum + askama + htmx layout, `FLEET_PORTAL_*` config, providers YAML (L479–500), signed session cookie, `/healthz`; tests | done | `portal::{providers::parse, session, router}`. New vars `FLEET_PORTAL_URL` (required; `https` → `__Host-fleet-session` Secure cookie, else `fleet-session`), `FLEET_PORTAL_LISTEN` (0.0.0.0:8080), `FLEET_PORTAL_SESSION_KEY_FILE` (≥64 bytes, required), `FLEET_PORTAL_SESSION_TTL` (8h, checked server-side). Private (AES-GCM) cookie holds provider/subject/email/name/admin/csrf/expires; `session::User` extractor redirects to `/login`; CSRF = form field `csrf` or `X-CSRF-Token` (htmx `hx-headers` on body). CSP `default-src 'self'`, htmx 2.0.11 vendored (0BSD, `static/`), templates compiled in (binary self-contained). Routes: `/healthz`, `/`, `/login`, `POST /logout`, `/static/*` |
| P3b | portal OIDC: `openidconnect` discovery, code flow + PKCE S256 + nonce, callback per provider, claim mapping, `access`/`admins` groups (L475–526); tests for mapping/access | done | `portal::oidc` (openidconnect 4, own reqwest 0.13 adapter, no redirects); discovery+JWKS cached 10 min; RS256+ES256; claims read from the verified ID token only (no userinfo call); email falls back to `preferred_username`; empty `access` = everyone. Login state (state, nonce, PKCE verifier, 10 min) in private cookie `__Host-fleet-oidc`. Client secrets read at startup from `clientSecretRef` Secrets in fleet-system (portal needs `get` on them, P3i). Tests: mock provider (wiremock, RSA key in `tests/fixtures`) full flow + state/nonce/group/provider-error. ES256 not covered by a test |
| P3c | onboarding: paste Multica key → `GET /api/me`, email check, key Secret in fleet-system + `Account` (owner issuer/subject), key replace (L367–374, L528–535) | done | `portal::account`; `/account` (onboarding + key replace), `POST /account/key`; `/` → `/account` while no Account. Account name `<email-local-slug≤20>-<6 hex of fnv(issuer,subject)>`, Secret `key-<account>` (field `token`). Labels on Account: `…/owner` (16-hex hash, lookup + real issuer/subject compare), `…/multica-user` (one account per Multica user). Refusals: key shape, 401/403 from Multica, email mismatch (if `FLEET_PORTAL_REQUIRE_EMAIL_MATCH`), Multica user linked to another login, replacement key of another Multica user. SSA field manager `multica-fleet-portal` (admin fields never in the applied object). `Portal` now has `kube` + `http`; tests use a wiremock kube API (`tests/common`) |
| P3d | machines page: list (phase, node, tasks, pending changes), create/edit/pause/resume/apply now/delete, live phase via SSE (L376–383, L423–426) | todo | |
| P3e | machine page: daemon status + disk via fleet-agent, file upload, terminal proxy (WS ↔ fleet-agent, xterm.js), shell/login permission + audit log (L427–450) | todo | |
| P3f | profiles (own, shared read-only), env profiles Secret, tokens/API keys as account Secrets (`envFrom`) (L385–391, L452–470) | todo | |
| P3g | agents page through the Multica API (create/edit, env profile, runtime sharing) (L430–431, L840–849) | todo | |
| P3h | admin page: all accounts/machines, limits, shell per account, shared profiles, capacity, audit log (L433, L516–526) | todo | |
| P3i | chart + image: portal Deployment, RBAC (Secrets in fleet-system, CRDs), Service/Ingress, OIDC secrets; `images/portal/Dockerfile`, CI | todo | |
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
