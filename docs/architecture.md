# Architecture

One multica-fleet *machine* is one permanently running pod: a StatefulSet with one replica in its
owner's namespace, running the Multica daemon with the owner's personal access key inside a Kata VM
(stock `multica-agent-runtime` image without the Python web UI and ttyd, plus `fleet-agent`). The
portal is the only UI; it writes Kubernetes objects, the controller reconciles them, and the
in-pod agent answers the portal for the things only the machine itself knows.

## Why one pod per machine, not one pod per task

Multica binds every task to an agent runtime, and a runtime belongs to exactly one daemon
(`multica daemon`). Multica has no notion of short-lived worker pods per task: the daemon claims a
task, runs the CLI locally and reports back. So the durable unit is the daemon pod. Everything else
in multica-fleet (volumes, drain, restart, deletion) follows from that. The alternatives that were
rejected (per-task pods, a daemon "worker mode") are listed in the open points in `status.md`.

## Components

| Component | Where | Role |
|---|---|---|
| **portal** (`crates/portal`) | Deployment in `fleet-system` | OIDC login, links a user to their Multica key, all UI (machines, profiles read-only, tokens, agent environments, agents, usage, audit, admin, terminal). Writes `Account`/`Machine` CRs and Secrets; never pods or profiles. |
| **controller** (`crates/controller`) | Deployment in `fleet-system` | Reconciles `Account` (namespace, ServiceAccount, NetworkPolicies, quota, key Secret copy, kept-volume expiry) and `Machine` (PVCs, Service, egress policy, StatefulSet, token Secret, status, drain/update, deletion). Validates `MachineProfile`. |
| **fleet-agent** (`crates/fleet-agent`) | inside every machine pod | Token-authenticated HTTP server: daemon `/health` proxy, drain, disk usage, PTY terminal over WebSocket, file upload. |
| **api** (`crates/api`) | library | CRD types, shared config (`FLEET_*`), pure helpers (agent tokens, URLs, quantities), CRD generation (`crdgen`). |
| **multica-client** (`crates/multica-client`) | library | The handful of Multica REST calls the controller and portal make with a user's key. |

Everything is Rust. The portal is server-rendered (askama + htmx), no SPA and no inline
JavaScript — the CSP is `default-src 'self'`.

## Objects

| Object | Scope | Meaning |
|---|---|---|
| `Account` (`fa`) | cluster | One per login identity `(issuer, subject)` and per Multica user. Owns the namespace `fleet-<account>`, its quota, NetworkPolicies, ServiceAccount and the copy of the Multica key Secret. |
| `Machine` (`fm`) | `fleet-<account>` | One machine: display name, profile, CLIs, parallel tasks, resources, storage sizes, `envFrom` token sets, paused, update policy. Status: phase, node, image, active tasks, pending changes, runtimes, conditions. |
| `MachineProfile` (`fmp`) | `fleet-system` only | What a machine runs: image, runtime class, Docker/sandbox mode, env, files, node selector, tolerations, egress, description. Declarative: admins apply them with kubectl/GitOps; profiles in other namespaces are ignored. The portal shows them read-only. |

The controller adds the derived objects: `<machine>-home/-data/-docker` PVCs, a headless Service,
a `<machine>-egress` NetworkPolicy, a `<machine>-fleet-agent` token Secret and the StatefulSet
`<machine>`.

## The life of a machine

1. **Create** (portal → `Machine` CR). The controller loads the `Account` and the profile, validates
   the profile (Docker requires a Kata runtime class), creates the fleet-agent token Secret once
   (derived from the installation key, so the portal needs no per-machine Secret access), applies
   the PVCs, Service, egress NetworkPolicy and finally the StatefulSet.
2. **Start.** The pod reports to Multica, the daemon registers its runtime, `fleet-agent` proxies
   `GET /health`. The controller copies the runtimes plus workspace ids into `status.runtimes` and
   moves the phase to `Online`.
3. **Update.** A change to the pod template (image, profile env, token set names, resources …)
   changes the `applied-hash` annotation. The controller only replaces the pod when the update
   policy allows it (`whenIdle` — no active task, or `now` via "apply now") and when the parallel
   update limit leaves a slot. It drains the daemon first (`POST /v1/drain` → daemon
   `/shutdown`) and never restarts a pod whose drain was refused.
4. **Pause.** `spec.paused` sets the StatefulSet replicas to 0. Volumes stay.
5. **Delete.** The finalizer runs three steps: drain and delete the StatefulSet, wait until the pod
   is gone (a still running daemon would register its runtimes again), then delete the machine's
   runtimes in Multica with the account's key (the recorded `status.runtimes` *plus* every runtime
   Multica lists with the machine's `device_info` = `<account>-<machine>`).

### Why the deletion steps return errors

kube-runtime's finalizer removes the finalizer as soon as the cleanup closure returns `Ok`,
*whatever* `Action` it returns. An early version returned `Ok(Action::requeue(..))` after step 1,
so the finalizer vanished and the runtimes stayed in Multica (cluster test R3). The steps that are
not done yet now return `Error::CleanupPending`, which `error_policy` maps to a short requeue
without a warning. The finalizer is removed only after the runtimes are gone (or when there is
nothing to delete).

## Storage and retention

Per machine: `home` → `/home/agent`, `data` → `/data`, and a block device `docker` for rootful
Docker. The PVCs are controller-owned (not `volumeClaimTemplates`) so their size can grow later;
the pod references them by name.

- `FLEET_STORAGE_RECLAIM_POLICY=Delete` → the PVCs have an ownerReference to the `Machine` and are
  garbage-collected after the finalizer.
- `FLEET_STORAGE_RECLAIM_POLICY=Retain` (default) → the PVCs survive the machine. On deletion the
  controller labels and annotates them (`…/released=true`, `…/released-at=<time>`); the account
  reconcile (at least every 10 minutes) deletes released PVCs older than the retention
  (`Account.spec.retention.volumes`, else `FLEET_RETENTION_VOLUMES`, default `14d`, `0` = forever).
  The portal lists kept volumes on the machines page and offers "delete now".

The account `ResourceQuota` caps `pods` (= machines, since a machine is one pod), `limits.cpu` and
`limits.memory` (max machines × per-machine maximum + pod overhead headroom). It deliberately does
**not** cap `persistentvolumeclaims`: kept volumes of deleted machines counted against the old PVC
quota and blocked creating a machine while the user had none (cluster test R4). The machine limit
is enforced by the quota's `pods` count and by the portal.

## Secrets

The portal writes Secrets only in `fleet-system` (its only Secret namespace): the Multica key
(`key-<account>`), token sets (`tok-<account>-<name>`, annotated for copying) and the single agent
environments Secret (`envp-<account>`). The account controller copies the ones marked
`…/copy=true` into `fleet-<account>` (as `token-<name>` and `env-profiles`). Machines mount
`env-profiles` and reference the token sets with `envFrom`.

Values are write-only in the UI. The controller only reads *names* of variables to put into
`AGENT_SANDBOX_PASS_ENV` (see below); values stay in the Secrets.

### Token sets and the sandbox

The machine image's `agent-sandbox` drops every variable whose name looks secret (`*TOKEN*`,
`*SECRET*`, `*_KEY`, …) unless the variable is listed in `AGENT_SANDBOX_PASS_ENV`. The controller
knows which token sets a machine attaches (`spec.envFrom`) and reads the copied Secrets to learn
their variable names; it then adds them to `AGENT_SANDBOX_PASS_ENV` in the pod env (merged with
whatever the profile set). Without that, a Claude task failed with "Not logged in" although the
token set was attached (cluster test R2). Since the variable is part of the pod template, attaching
a token set changes the hash and restarts the machine per its update policy.

## Network

`fleet-<account>` is default-deny for ingress *and* egress (plus DNS). Machines get an
allow-all egress NetworkPolicy (`<machine>-egress`) because they must reach the Multica server,
registries and the internet; per-profile egress presets are an open point (see `status.md`). The
portal and controller must reach the Multica server, the OIDC issuer and the machines'
`fleet-agent` port; the cluster's NetworkPolicy in front of Multica must admit `fleet-system`.

## Security model

- Portal: OIDC (PKCE, nonce, verified ID token only), private encrypted session cookie, CSRF token
  on every write, `session.admin` checked on every admin route, CSP `default-src 'self'`, terminal
  WebSocket requires the configured `Origin`.
- Portal permissions: it may write `Account`/`Machine` cluster-wide (the CRD API), Secrets only in
  `fleet-system`, PVCs only to delete kept volumes, and read `MachineProfile`/`Node`s. It never
  execs into pods: the terminal goes through `fleet-agent` with a per-machine derived token.
- Machines: privileged only inside the Kata VM (`privileged_without_host_devices`), non-root agent
  user, no service-account token mounted, one token Secret per machine.
- `fleet-agent` routes require the machine token (constant-time comparison) and are reachable only
  from the portal/controller per NetworkPolicy.
