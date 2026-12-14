# Plan summary (draft 9)

Condensed notes from the original design plan. Its Typst sources and PDF were removed from the repository
(they live in the git history); the `L…` line references below and in code comments point into that removed
`main.typ`. Current behaviour and open points are in `docs/`.

## Core idea

One Multica *machine* = one permanently running pod: StatefulSet with 1 replica, Kata VM, stock
`multica daemon` + CLIs + rootful `dockerd` + Nix (today's `multica-agent-runtime` image without the Python
web UI/ttyd, plus `fleet-agent`). Users manage machines in a portal (OIDC login, own Multica key).
multica-fleet never speaks the daemon protocol; it manages pods, volumes, logins, settings.
Per-task pods are blocked by Multica (one daemon per machine) — L185–221.

## Components (L263–284)

| Component | Role |
|---|---|
| portal (Deployment) | OIDC, key linking, machines/profiles/env profiles/logins/agents UI; writes CRs + Secrets, never pods |
| controller (Deployment) | reconciles `Account` (ns, RBAC, NetPol, quota, key Secret copy) and `Machine` (PVCs, StatefulSet, Secrets, update/drain, status); validates `MachineProfile`; GC |
| machine pod | Kata VM, one container, daemon with the user's key, `fleet-agent` |
| fleet-agent | in-pod Rust server: terminal (PTY/WS), daemon health, drain, usage, disk usage/cleanup, file upload; per-machine token |

## Index into main.typ

| Topic | Lines |
|---|---|
| Decisions table | 79–122 |
| Goals / non-goals | 125–150 |
| Multica concepts, daemon health/shutdown | 169–183 |
| Blocker (why not per-task pods) | 185–221 |
| CRD examples (Account, Machine, MachineProfile) | 286–343 |
| Machine pod (StatefulSet, Kata, identity) | 345–358 |
| Onboarding, creating a machine | 367–383 |
| Env profiles | 385–391 |
| Updates/drain (`whenIdle`/`now`) | 393–408 |
| Pause / delete | 410–416 |
| Portal pages | 421–437 |
| Terminal | 439–450 |
| CLI logins | 452–470 |
| OIDC providers (Kanidm, Entra) | 475–514 |
| Roles, identity link, email match | 516–534 |
| Storage (home/data/docker volumes) | 537–566 |
| Machine image | 569–591 |
| Retention (MULTICA_GC_*) | 594–610 |
| Security model | 613–633 |
| Crates / tools | 636–650 |
| Repo layout | 652–678 |
| Names | 680–690 |
| `FLEET_*` config table | 692–736 |
| Phases P0–P5 | 739–803 |
| Risks | 806–835 |
| Multica API used (portal, fleet-agent) | 840–849 |

## Key facts

- API group `fleet.niki-on-github.github.io/v1alpha1`; `Account` cluster-scoped; `Machine` and
  `MachineProfile` namespaced (`fleet-<user>`; shared profiles in `fleet-system`).
- Machine phases: Pending, Starting, Online, UpdatePending, Draining, Restarting, Paused, Failed.
- Volumes per machine: `home` → `/home/agent` (5Gi), `data` → `/data` (100Gi), `docker` block device (50Gi).
- Daemon: `GET 127.0.0.1:$MULTICA_DAEMON_PORT/health` (`active_task_count`, tasks, runtimes, CLIs),
  `POST /shutdown` drains.
- Portal → Multica: `GET /api/me`, `/api/workspaces`, `/api/runtimes?owner=me`, `PATCH|DELETE
  /api/runtimes/{id}`, `GET|POST /api/agents`, `PUT /api/agents/{id}`, `GET|PUT /api/agents/{id}/env`.
- Crates: kube, kube-runtime, k8s-openapi, schemars, tokio, axum, tower-http, reqwest (rustls), askama,
  htmx, openidconnect, portable-pty, tracing, prometheus-client, clap, wiremock.
- Rust everywhere; server-rendered portal (askama + htmx), no SPA.
