#import "diagrams.typ": *

#set document(title: "multica-fleet: per-user Multica machines on Kubernetes")
#set page(
  paper: "a4",
  margin: (x: 2cm, y: 2.2cm),
  numbering: "1 / 1",
  header: context {
    if counter(page).get().first() > 1 [
      #set text(8pt, fill: gray)
      multica-fleet · plan #h(1fr) draft 9, 2026-12-13
    ]
  },
)
#set text(size: 10pt, lang: "en")
#set par(justify: true)
#set heading(numbering: "1.1")
#show raw.where(block: true): set text(8pt)
#show raw.where(block: true): block.with(fill: luma(246), inset: 7pt, radius: 3pt, width: 100%)
#show figure: set block(breakable: false)
#set table(stroke: 0.4pt + luma(170), inset: 5pt)
#show table: set text(8.5pt)
#show table.cell.where(y: 0): set text(weight: "bold")

// scales content down to the text width when it is wider (sequence diagrams)
#let fit(body, max-height: none) = layout(size => {
  let m = measure(body)
  let f = calc.min(1, size.width / m.width)
  if max-height != none { f = calc.min(f, max-height / m.height) }
  if f < 1 { scale(f * 100%, reflow: true, body) } else { body }
})
#let note(body) = block(fill: rgb("#fef7e0"), inset: 8pt, radius: 3pt, width: 100%, body)
#let blocker(body) = block(fill: rgb("#fce8e6"), stroke: rgb("#d93025"), inset: 8pt, radius: 3pt, width: 100%, [*Blocker.* ] + body)
#let decision(body) = block(fill: rgb("#e6f4ea"), inset: 8pt, radius: 3pt, width: 100%, [*Decision.* ] + body)

// ---------------------------------------------------------------- title
#align(center)[
  #v(3cm)
  #text(22pt, weight: "bold")[multica-fleet]
  #v(0.3cm)
  #text(13pt)[Per-user Multica machines on Kubernetes,\ managed in a web portal]
  #v(0.8cm)
  #text(10pt)[Implementation plan · draft 9 · 2026-12-13\ analysed against Multica v0.15.0]
  #v(1.2cm)
]

#block(inset: (x: 1cm))[
  *Summary.* Today each runner is one big pod (`multica-agent-runtime`) that registers its runtimes with one
  shared Multica key, managed by admins only. The goal: every user logs in to a portal (Kanidm or Entra ID),
  enters their own Multica key and manages their own *machines* there. A machine is what Multica calls a
  machine: one stock `multica daemon` with its CLIs. In multica-fleet every machine is one permanently
  running pod (StatefulSet with one replica, Kata VM) with Docker and Nix built in, created, configured,
  paused and deleted by its owner in the portal. Nothing of Multica is faked or patched: the daemon runs
  exactly as upstream intends. One new repository, `multica-fleet` (Rust controller, portal and in-pod
  agent, Helm chart, machine image), replaces this repository, which is archived at the end.

  #note[Draft 9 replaces the earlier "one pod per task" design (option C3, drafts 1–8). It is blocked by a
  Multica limitation: one daemon per machine, every task bound to one machine (@sec-blocker).]
]

#v(0.3cm)
#block(inset: (x: 1cm))[
  #table(
    columns: (auto, 1fr),
    table.header[Repository][Role],
    [#link("https://github.com/niki-on-github/multica-fleet")[github.com/niki-on-github/multica-fleet]],
      [new: controller, portal, `fleet-agent`, Helm chart, machine image],
    [#link("https://github.com/niki-on-github/multica-agent-runtime")[github.com/niki-on-github/multica-agent-runtime]],
      [today's runner image; source of the machine image; archived at the end],
    [#link("https://github.com/multica-ai/multica")[github.com/multica-ai/multica]],
      [upstream Multica (server, daemon, CLI), analysed at v0.15.0],
  )
]

#v(0.3cm)
#outline(depth: 2, indent: auto)

// ================================================================ 1
= Decisions so far

#table(
  columns: (auto, 1fr),
  table.header[Topic][Decision (2026-12-13)],
  [Architecture], [*one pod per Multica machine* (option M): StatefulSet with one replica per machine, stock
    `multica daemon` with the CLIs, Docker and Nix inside, permanently running. Users manage their machines
    in the portal (@sec-arch). Replaces C3 (one pod per task), which is blocked (@sec-blocker).],
  [Machines per user], [several, each with its own profile (image, resources, Docker, CLIs); agents pick a
    machine. Limit per user configurable (@sec-config).],
  [Task isolation], [between users and between machines: Kata VM, namespace, own volumes. Between tasks of
    one machine: the bubblewrap sandbox of today's image and Multica's per-task directories.],
  [Updates], [a changed machine is restarted only when it is idle, or after a wait with a drain (the daemon
    stops claiming and finishes running tasks) (@sec-updates).],
  [Docker and Nix], [built into the machine image (`multica-fleet-machine`), like today's image; rootful
    `dockerd` inside the Kata VM; Docker data on a block volume (@sec-image).],
  [Docker modes], [v1: rootful inside Kata, or off. Rootless later only if a cluster without Kata needs it.],
  [GPU], [not in v1; cuda image later.],
  [Cluster], [single- and multi-node; every volume belongs to one pod, so ReadWriteOnce is enough
    everywhere (@sec-storage).],
  [Language], [Rust for controller, portal and `fleet-agent`.],
  [Login], [generic OIDC in the portal: Kanidm here, Entra ID on the other cluster; Dex only as fallback.],
  [Multica servers], [one portal (one installation) per Multica server.],
  [Email match], [the key's Multica email must equal the login email; on by default, switchable per
    installation (`FLEET_PORTAL_REQUIRE_EMAIL_MATCH`) (@sec-identity-link).],
  [Terminal (shell)], [into the user's own machine, through `fleet-agent`. Off for users, on for admins' own
    machines; an admin can enable it for a user. No shells into other users' machines (@sec-terminal).],
  [CLI logins], [tokens/API keys, file upload, and a login terminal for interactive logins (e.g. GitHub
    Copilot in Pi) (@sec-credentials).],
  [Retention], [task directories per user in the portal, clamped to admin limits; defaults and limits are
    environment variables of the installation (@sec-retention).],
  [Default resources], [environment variables of the installation with the proposed values as defaults
    (@sec-config).],
  [Portal UI], [server-rendered: `askama` templates + `htmx`, no SPA build.],
  [Configuration], [one set of `FLEET_*` environment variables per installation (Helm values write them);
    admins override per account or machine (@sec-config).],
  [Repository], [one repository
    #link("https://github.com/niki-on-github/multica-fleet")[`multica-fleet`] for everything (Rust crates, Helm chart, machine image)
    (@sec-repo).],
  [Names], [`multica-fleet`, API group `fleet.niki-on-github.github.io`, kinds `Account`, `Machine`,
    `MachineProfile` (@sec-names).],
  [Per-task pods], [not in v1. Only with an upstream "worker mode" of the daemon; proposed to Multica as a
    separate effort (@sec-later).],
)

// ================================================================ 2
= Goals and non-goals

*Goals*
- *Self-service machines.* A user logs in to a web portal, enters their Multica personal access key, and
  creates, configures, pauses and deletes their own machines. Each machine shows up in Multica as the user's
  runtimes (private by default, shareable with named members).
- *Stock Multica.* The daemon runs unmodified, next to its CLIs, as upstream intends. Every Multica feature
  (connected apps, plugins, environments, skills, cancel, mid-task comments) works without extra code.
- *Isolation per machine.* Every machine is its own Kata VM with its own Docker daemon, volumes and limits.
- *Single- and multi-node.* Machines are scheduled on any node; storage classes are configurable.
- *Docker and Nix inside machines*, like today.
- *Generic login.* OIDC with any compliant provider. This cluster: Kanidm. The other cluster: Entra ID only.
- *Agent management in the portal.* Agents (machine runtime, model, env profile, secrets) and runtime
  sharing are managed in the portal, which calls the Multica API with the user's key.
- *CLI logins in the portal*, including interactive ones (e.g. GitHub Copilot for Pi).
- *Terminal* into one's own machine (if enabled), and the features of today's web UI (status, usage,
  disk usage, cleanup) per machine.
- *Rust* for all new components.
- *One portal per Multica server.*

*Non-goals*
- Changing the Multica server, its UI or the daemon. Logins to Multica itself stay as they are.
- One pod per task (blocked, @sec-blocker; see @sec-later for the upstream route).
- Scaling machines to zero automatically (a machine must stay online, @sec-blocker).
- Interactive developer workspaces (that is what Coder and similar tools do).
- Windows or macOS machines; GPUs and rootless Docker in the first version.

// ================================================================ 3
= Background

== Today: one pod per runner

#figure(fit(current-state), caption: [Current deployment (nixos-k3s, `templates/multica-agent`).])

Facts about the current setup that drive the redesign:
- The daemon logs in with `MULTICA_TOKEN`; the key's user owns *every* runtime of the runner. Other users
  can only use them if the owner makes them public or shares them.
- The web UI and its terminal hold every secret of the pod, so access is "admins only" behind an Envoy
  OIDC gate that supports exactly one provider.
- New runners are added by an admin in Git (one HelmRelease each).
- What works well and is kept: the image (CLIs, Docker in Kata on a block volume, Nix, bubblewrap sandbox,
  env profiles, cold-resume guard), the volume layout (home with backup, data, Docker disk) and the web UI
  features (terminal, status, usage, disk cleanup, env profiles).

== Multica concepts that matter here

#table(
  columns: (auto, 1fr),
  table.header[Concept][Relevant behaviour (v0.15.0 source)],
  [Runtime (machine)], [One per (workspace, daemon, CLI). Registered by the daemon; `owner_id` = user of the
    key. New runtimes are `private`; `public` or `shared_with` widen use. Owners/admins of a workspace
    always *see* all runtimes but cannot use private ones.],
  [Agent], [Bound to one runtime and model. `custom_env` (secret, `PUT /api/agents/{id}/env`) reaches the CLI
    process; today's `AGENT_ENV_PROFILE` uses it to select an env profile.],
  [Daemon], [Claims tasks over `/api/daemon/...`, prepares the work directory, starts the CLI, parses its
    output, runs per-task MCP servers and environments locally. About 116,000 lines of Go.],
  [Daemon health], [`127.0.0.1:<port>/health` reports `active_task_count`, active and recent tasks,
    runtimes and CLIs; `POST /shutdown` stops claiming, drains running tasks and deregisters.],
)

== Why not one pod per task <sec-blocker>

Drafts 1–8 planned to keep one daemon per user and run each task's CLI in its own pod (option C3). The
source analysis shows that Multica does not allow it without faking the daemon:

#blocker[Multica allows exactly one daemon per machine and binds every task to one machine. No component
can hand the tasks of one machine to several workers.]

#table(
  columns: (0.9fr, 2fr, 1.1fr),
  table.header[Fact][Effect][Source (`server/`)],
  [A task is bound to one machine], [When a task is queued, it takes the `runtime_id` of its agent. An agent
    has exactly one runtime. No other machine can claim the task.], [`pkg/db/queries/agent.sql:409`,
    `ClaimAgentTask` (`:839`)],
  [A machine belongs to one daemon], [The runtime row is keyed by `(workspace, daemon_id, provider)`; one
    daemon process registers and serves it.], [`pkg/db/queries/runtime.sql:94`],
  [A starting daemon fails the machine's running tasks], [After registering, the daemon calls
    `RecoverOrphans`: tasks still marked as running are failed (and maybe retried). A second daemon for the
    same machine kills the first one's tasks.], [`internal/daemon/daemon.go:4835`, `:2112`],
  [A stopping daemon takes the machine offline], [On shutdown the daemon deregisters all its runtimes.],
    [`internal/daemon/daemon.go:2369`],
  [A machine must stay online], [Queued tasks whose runtime is not online fail after a reconnect grace period
    (`queued_expired`); running tasks fail with `runtime_offline`.], [`pkg/db/queries/agent.sql:1525`,
    `runtime.sql:315`],
  [No one-task mode], [No flag to claim one given task and exit; every start probes all CLIs and syncs the
    repositories.], [`cmd/multica/cmd_daemon.go`],
  [The daemon expects the CLI on the same machine], [Per-task MCP servers on `127.0.0.1:<random>` (connected
    apps, plugin hooks), `multica env start` environments, detection of servers the agent started, files in
    the agent home.], [`internal/daemon/remote_mcp_broker.go`, `plugin_hook_mcp.go`, `environments.go`],
  [No remote runtime upstream], [A runtime mode `cloud` exists, but only for the paid Multica Cloud.],
    [`internal/metrics/labels.go:146`],
)

Every way to get one pod per task therefore works against Multica: an exec shim with a stdio relay (breaks
the local features above), a proxy that fakes one machine for many daemons (depends on internal, unversioned
endpoints), a worker-mode patch (fork until upstream merges it), an own daemon (rebuild about 116k lines), or
a pool of machines (agents are bound to one machine, no load balancing).

== Upstream work to watch

#table(
  columns: (auto, auto, 1fr),
  table.header[Item][Status][Impact],
  [#link("https://github.com/multica-ai/multica/issues/10410")[\#10410] service accounts], [open, draft PR],
    [Workspace-scoped machine identity instead of a personal key.],
  [#link("https://github.com/multica-ai/multica/issues/11021")[\#11021] / \#10724 per-user env],
    [open], [Per-triggering-user credentials: one shared agent could use each user's own secrets.],
  [#link("https://github.com/multica-ai/multica/pull/8497")[PR \#8497] personal runtime routing],
    [draft], [Each member runs a shared agent on their own machine. Fits this design well.],
  [worker mode (to be proposed)], [–], [Daemon mode for one task per process; the route to per-task pods
    (@sec-later).],
)

// ================================================================ 4
= Options considered

#figure(fit(options), caption: [Ways to run Multica tasks per user on Kubernetes.])

#table(
  columns: (auto, 1fr, 1fr),
  table.header[Option][For][Against],
  [A. one pod, one daemon per user], [little new code], [shared Docker and disk: no isolation between users],
  [C1. own daemon in Rust], [full control, per-task pods], [rebuild ~116k lines; internal API changes every
    release],
  [C2. fork Multica, add a k8s backend], [native integration], [maintain a fork of server, UI and daemon],
  [C3. stock daemon + CLI in a task pod], [per-task pods, no fork], [blocked: one daemon per machine; local
    daemon features break (@sec-blocker)],
  [Coder or similar], [ready-made workspaces], [one OIDC provider, user secrets early access; a second
    product to run; no Multica integration (keys, agents, sharing)],
  [*M. one pod per machine*], [stock daemon, every feature works; small own code; maps 1:1 to Multica's
    model; today's image is reused], [no fresh environment per task; idle machines use resources; one
    user's parallel tasks share a machine's limits],
)

#decision[M. A Multica machine is a Kubernetes pod. multica-fleet only manages pods, volumes, logins and
  settings around the stock daemon; it never speaks Multica's daemon protocol.]

// ================================================================ 5
= Architecture <sec-arch>

#figure(fit(architecture), caption: [Target architecture for one user (`alice`) with two machines.])
#align(center, legend)

== Components

#table(
  columns: (auto, auto, 1fr),
  table.header[Component][Runs as][Responsibility],
  [portal], [Deployment (shared)], [OIDC login (several providers), Multica key linking, machines (create,
    configure, pause, delete), machine profiles, env profiles, CLI logins, agents and runtime sharing via the
    Multica API, terminal, status pages, admin view. Writes CRs and Secrets; never creates pods.],
  [controller], [Deployment (shared)], [Reconciles `Account` (namespace, RBAC, NetworkPolicy, quota, key
    Secret) and `Machine` (volumes, StatefulSet, Secrets, update and drain logic, status from `fleet-agent`).
    Validates `MachineProfile`. Garbage collection.],
  [machine pod], [StatefulSet, 1 replica per machine], [Kata VM; one container with today's image: stock
    `multica daemon` (the user's key), CLIs, `dockerd`, Nix, bubblewrap sandbox per task, `fleet-agent`.],
  [fleet-agent], [process in the machine pod], [Small Rust server (replaces today's Python web UI): terminal
    (PTY over WebSocket), daemon status (health), drain, usage, disk usage and cleanup, file upload for
    logins. Only reachable from the portal and controller, with a per-machine token.],
)

== Custom resources

All CRDs are in API group `fleet.niki-on-github.github.io` (@sec-names), version `v1alpha1`, generated from
the Rust types (`kube::CustomResource` + `schemars`). The Multica server URL is part of the installation.

```yaml
apiVersion: fleet.niki-on-github.github.io/v1alpha1
kind: Account            # cluster-scoped, one per user, written by the portal
metadata: {name: alice}
spec:
  owner: {issuer: "https://id.example/oauth2/openid/multica-fleet", subject: "4b1c...", email: "..."}
  multica: {userID: "8e0f...", keySecretRef: {namespace: fleet-system, name: account-alice-key}}
  limits: {maxMachines: 3}           # admin only; default FLEET_DEFAULT_MAX_MACHINES_PER_USER
  shell: {enabled: false}            # admin only; default FLEET_SHELL_USERS / FLEET_SHELL_ADMINS
  retention:                         # set by the user, clamped to the admin limits
    taskDirs: {completed: 14d, artifacts: 12h, idleChat: 7d}    # → daemon MULTICA_GC_* settings
status:
  namespace: fleet-alice
  conditions: [{type: Ready, status: "True"}]
---
kind: Machine            # namespaced fleet-<user>; one Multica machine = one pod
metadata: {name: web, namespace: fleet-alice}
spec:
  displayName: "alice · web"         # runtime name in Multica (MULTICA_AGENT_RUNTIME_NAME)
  profile: default                   # MachineProfile, own or shared
  clis: [claude, codex, opencode, pi, omp]
  maxConcurrentTasks: 4              # default FLEET_DEFAULT_MAX_CONCURRENT_TASKS
  resources: {}                      # empty: FLEET_DEFAULT_MACHINE_{CPU,MEMORY}_{REQUEST,LIMIT}
  storage: {home: 5Gi, data: 100Gi, docker: 50Gi}   # defaults FLEET_STORAGE_*_SIZE
  envFrom: [{secretRef: {name: tokens}}]           # tokens / API keys of the account (@sec-credentials)
  paused: false                      # 0 replicas: runtimes offline
  update: {policy: whenIdle}         # whenIdle | now
status:
  phase: Online         # Pending | Starting | Online | UpdatePending | Draining | Restarting | Paused | Failed
  node: supermicro-k3s
  image: ghcr.io/niki-on-github/multica-fleet-machine:v0.15.0-2026.12.1
  runtimes: [{provider: claude, id: "..."}]
  activeTasks: 1
  pendingChanges: [image]
---
kind: MachineProfile     # namespaced: fleet-<user> (own) or fleet-system (shared, written by admins)
metadata: {name: default, namespace: fleet-system}
spec:
  image: ghcr.io/niki-on-github/multica-fleet-machine:v0.15.0-2026.12.1
  runtimeClassName: kata-qemu
  docker: {enabled: true}            # rootful dockerd inside the VM; needs a Kata runtime class
  sandbox: required                  # agent-sandbox (bubblewrap) for every task
  env: {CLAUDE_CODE_AUTO_COMPACT_WINDOW: "460000"}
  files:                             # config files, e.g. Pi models and the LLM gateway extension
    - {configMapRef: {name: pi-models}, path: /home/agent/.pi/agent/models.json}
  nodeSelector: {}
  tolerations: []
  egress: [llm-gateway, git, caches] # NetworkPolicy presets
  sharing: {allAccounts: true}       # shared profiles only
```

Users can create own profiles only from an allow-list of images (`FLEET_MACHINE_IMAGES`); privileged
settings (runtime class, egress presets beyond the defaults, node selection) are admin-only fields.

== The machine pod <sec-machine-pod>

#figure(fit(machine-pod), caption: [Inside a machine pod.])

- *StatefulSet with one replica.* A StatefulSet never starts a second pod while the old one may still run
  (even when a node is lost), so there is never a second daemon for the same machine, which is exactly
  what Multica requires.
- *Stable identity.* The daemon id lives in the home volume, so a restarted pod registers the same runtimes;
  agents stay bound to them.
- *Today's image, mostly unchanged.* Entrypoint, `agent-sandbox`, `agent-env-profile`, cold-resume guard,
  Docker-disk setup and Nix setup move over; the Python web UI and ttyd are replaced by `fleet-agent`.
- *Kata.* The pod runs in a Kata VM with `privileged_without_host_devices = true`, so rootful `dockerd` and
  bubblewrap stay inside the guest. The controller refuses a profile with Docker on a runtime class that is
  not listed in `FLEET_MACHINE_KATA_RUNTIME_CLASSES`.

== Machine lifecycle

#figure(fit(machine-states), caption: [Phases of a `Machine`.])

// ================================================================ 6
= Flows

== Onboarding a user

#figure(fit(seq-onboarding), caption: [Login, key linking and account creation.])

- The identity is `(issuer, subject)`; the email is for display and the email check.
- The key Secret lives in `fleet-system`; the controller copies it into `fleet-<user>` for the machines.
  The portal therefore only needs RBAC for Secrets in its own namespace and for the CRDs.
- Key rotation: the portal updates the Secret; machines pick it up with their next update (@sec-updates).

== Creating a machine

#figure(fit(seq-machine), caption: [A user creates a machine in the portal.])

- The portal shows the machine's phase live (server-sent events); the first start takes as long as the image
  pull, the Kata boot and the CLI probes (about 1–2 minutes with a pre-pulled image).
- Sharing a machine's runtimes with other members and creating agents on them go straight to the Multica
  API with the user's key; nothing of that is stored in Kubernetes.

== Agents and env profiles

#figure(fit(seq-agent), caption: [Agents and env profiles managed from the portal.])

Env profiles work as today (`agent-env-profile`): a named set of variables and secrets per machine, chosen by
an agent through `AGENT_ENV_PROFILE` in its `custom_env`. The portal stores them in a Secret mounted as a
directory, so changes reach the running machine without a restart.

== Updates and restarts <sec-updates>

Changes that need a new pod (image, resources, profile, CLIs, task-dir retention, key) never kill running
tasks:

#figure(fit(seq-update), caption: [Applying a change to a machine.])

- `update.policy: whenIdle` (default): the controller waits until `active_task_count` is 0, at most
  `FLEET_MACHINE_UPDATE_WAIT` (default 6 h). Then it drains: `POST /shutdown` makes the daemon stop
  claiming and finish running tasks, within `FLEET_MACHINE_DRAIN_TIMEOUT` (default 2 h, the pod's
  termination grace period).
- `update.policy: now`: drain right away. The portal offers "apply now" per change.
- During the restart the machine is offline for about a minute. Queued tasks stay queued within Multica's
  reconnect grace; the spike measures it (@sec-p0).
- Image updates for all machines (new Multica version, security rebuilds) go the same way, a few machines at
  a time (`FLEET_MACHINE_MAX_PARALLEL_UPDATES`).

== Pausing and deleting

- *Pause:* drain, then 0 replicas. Runtimes are offline; tasks queued for them fail after the reconnect grace,
  so the portal warns and lists the agents bound to the machine. Volumes stay.
- *Delete:* drain, delete the runtimes through the Multica API (agents on them must be moved first; the
  portal offers it), delete the StatefulSet and Secrets. Volumes follow `FLEET_STORAGE_RECLAIM_POLICY`
  (default `Retain` until an admin confirms).

// ================================================================ 7
= Portal and fleet-agent

== Pages

#table(
  columns: (auto, 1fr),
  table.header[Page][Content],
  [machines], [list with phase, node, active tasks, resources, pending changes; create, edit, pause,
    resume, apply now, delete],
  [machine], [status from the daemon (CLIs, runtimes, active and recent tasks), CLI usage limits, disk usage
    per workspace and cleanup of idle task directories (like today's web UI), env profiles, logins,
    terminal],
  [agents], [agents on the user's machines: create/edit (machine runtime, model, env profile, secrets);
    runtime sharing (private, shared with members, public)],
  [profiles], [own machine profiles; shared profiles (read-only for users)],
  [account], [Multica key (replace), tokens and API keys, retention of task directories],
  [admin], [all accounts and machines, limits, shell per account, shared profiles, capacity per node, audit
    log],
)

== Terminal <sec-terminal>

#figure(fit(seq-terminal), caption: [Terminal into a machine through `fleet-agent`.])

- `fleet-agent` spawns the shell (or an allowed login command) as `agent` in a PTY; the portal shows it with
  xterm.js and proxies the WebSocket. No `pods/exec` rights are needed.
- *Shell:* only the machine's owner, only when enabled for the account. Default *off* for users
  (`FLEET_SHELL_USERS=false`), *on* for admins (`FLEET_SHELL_ADMINS=true`); an admin enables it per account.
  Admins do not get shells into other users' machines.
- *Login terminal:* runs only a command from `FLEET_LOGIN_COMMANDS` (@sec-credentials); available to every
  user, also with the shell off.
- Every open and close goes to the audit log; idle timeout `FLEET_SHELL_IDLE_TIMEOUT` (default 30 min).

== CLI logins <sec-credentials>

Logins live where the CLIs expect them: in the machine's home volume (`/home/agent`, backed up), as today.
Each machine has its own logins, so parallel tasks on different machines never fight over one refresh token.

#table(
  columns: (auto, 1fr, 1fr),
  table.header[Method][How][Examples],
  [token / API key], [pasted in the portal, stored as a Secret of the account, passed as env to the machines
    that reference it (`envFrom`)], [`CLAUDE_CODE_OAUTH_TOKEN` from `claude setup-token`, LLM gateway key for
    Pi / Oh My Pi, `OPENAI_API_KEY`, `GH_TOKEN`, `GITEA_TOKEN`],
  [file upload], [`fleet-agent` writes the file into the home volume], [Codex `auth.json`, Pi `auth.json`],
  [login terminal], [one allowed login command in a terminal (@sec-terminal); the CLI writes its own login
    files], [Pi `/login` with GitHub Copilot (or any provider Pi supports), Oh My Pi login,
    `codex login --device-auth`, `claude setup-token`, `gh auth login`],
)

New providers need no code change: Pi's own login menu lists them, and further CLIs are one entry in
`FLEET_LOGIN_COMMANDS`.

// ================================================================ 8
= Identity and access

== OIDC in the portal (generic) <sec-identity>

The portal is a confidential OIDC client using the `openidconnect` crate: discovery, authorization code flow
with PKCE (S256), nonce, ID token signature check against the provider's JWKS (RS256 and ES256). Several
providers can be configured at once; the login page shows one button per provider.

```yaml
providers:
  - id: kanidm
    displayName: Kanidm
    issuer: https://id.example/oauth2/openid/multica-fleet
    clientID: multica-fleet
    clientSecretRef: {name: portal-oidc-kanidm, key: client-secret}
    scopes: [openid, profile, email, groups]
    claims: {subject: sub, email: email, name: preferred_username, groups: groups}
    access: {anyGroup: ["apps@id.example"]}
    admins: {anyGroup: ["admins@id.example"]}
  - id: entra
    displayName: Microsoft
    issuer: https://login.microsoftonline.com/<tenant-id>/v2.0
    clientID: "<app id>"
    clientSecretRef: {name: portal-oidc-entra, key: client-secret}
    scopes: [openid, profile, email]
    claims: {subject: oid, email: preferred_username, name: name, groups: roles}
    access: {anyGroup: ["Multica.User"]}     # app roles, avoids the 200-group overage
    admins: {anyGroup: ["Multica.Admin"]}
```

#table(
  columns: (auto, 1fr),
  table.header[Provider][Notes],
  [Kanidm], [Issuer is per client (`/oauth2/openid/<client>`). PKCE required (keep it). ID tokens are ES256.
    Groups come as SPNs (`group@domain`). The KanidmOAuth2Client of kaniop is created by the chart.],
  [Entra ID], [Single-tenant issuer (`/<tenant>/v2.0`). `oid` as subject. App roles instead of group claims.
    `email` may be empty; fall back to `preferred_username`. Redirect URI
    `https://<portal>/auth/entra/callback`.],
  [Dex (fallback)], [Only for sources that are not OIDC (LDAP, SAML, GitHub); one more OIDC provider.],
)

#decision[Generic OIDC built into the portal; Dex is optional and documented, not required.]

== Roles

#table(
  columns: (auto, 1fr),
  table.header[Role][Can],
  [user], [own account and Multica key, own machines (within the limits), own profiles, env profiles and
    logins, agents on own machines, sharing of own runtimes, login terminal; shell if an admin enabled it.],
  [admin], [all of the above for their own account (shell on by default); for every account: limits,
    shell on/off, pause, delete, view status; shared profiles; capacity view; audit log. No shells into other
    users' machines, no access to their logins.],
)

== Linking the Multica identity <sec-identity-link>

The portal does not log the user in to Multica. The user creates a personal access key in Multica and pastes
it; the portal calls `GET /api/me` and stores `userID`. The email check (`FLEET_PORTAL_REQUIRE_EMAIL_MATCH`,
default `true`) rejects a key whose Multica email differs from the login email (case-insensitive). One
`Account` per identity and Multica server. When upstream service accounts (\#10410) land, a machine could
use a workspace-scoped account instead of the personal key.

// ================================================================ 9
= Storage <sec-storage>

Each machine has three volumes, like today's runner. Each volume belongs to exactly one pod, so
ReadWriteOnce is enough on every cluster; on multi-node clusters the scheduler places the machine on the node
of its volumes (local disks) or anywhere (network storage).

#figure(fit(storage), caption: [Volumes of a machine.])

#table(
  columns: (auto, auto, auto, 1fr),
  table.header[Volume][Mount][Default size][Content],
  [`home`], [`/home/agent`], [5 Gi], [CLI logins and config, `~/.multica` (daemon id), agent homes and
    transcripts. Optional VolSync backup.],
  [`data`], [`/data`], [100 Gi], [Multica workspaces (repo cache, task directories), package caches, `/nix`
    (one writer, so the Nix store can persist).],
  [`docker`], [block device], [50 Gi], [Docker data; Kata hot-plugs it as virtio-blk, the entrypoint
    formats it (ext4) on first use. overlay2 does not work on virtio-fs, hence a block volume.],
)

```yaml
storage:                         # Helm values → FLEET_STORAGE_* (@sec-config)
  storageClassName: openebs-zfspv          # home and data
  dockerStorageClassName: openebs-zfspv-zvol   # must support volumeMode: Block
  sizes: {home: 5Gi, data: 100Gi, docker: 50Gi}
  reclaimPolicy: Retain
  backup: {volsync: false}
```

This cluster: `openebs-zfspv` and `openebs-zfspv-zvol` (as today). The other cluster: its existing storage
classes; the Docker volume needs one that supports block mode.

// ================================================================ 10
= Machine image: Docker and Nix built in <sec-image>

#decision[One image, `multica-fleet-machine`: today's `multica-agent-runtime` image without the Python web
  UI and ttyd, plus `fleet-agent`. The `multica` binary comes from the upstream image of the pinned Multica
  version.]

#table(
  columns: (auto, 1fr),
  table.header[Part][Content],
  [base], [Ubuntu 26.04; Docker engine (buildx, compose); Nix single-user with flakes; Claude Code, Codex,
    OpenCode, Pi, Oh My Pi; git, git-lfs, gh, tea; Node, pnpm, Python, uv; Chrome for Testing, Playwright,
    xvfb; the usual shell tools],
  [from this repo], [entrypoint (Docker disk, CA bundle, git auth, Nix config), `agent-sandbox`,
    `agent-env-profile`, `multica-cold-resume`, `runtime-doctor`],
  [new], [`fleet-agent` (static Rust binary)],
  [Multica], [`multica` binary of the pinned version, plus Multica's LICENSE file and attribution (required
    when redistributing)],
  [later], [cuda variant (nvidia-container-toolkit), rootless Docker],
)

Nix substituters come from the installation or profile (`NIX_CONFIG`, e.g. the cluster's ncps cache), so
`nix shell nixpkgs#go` downloads instead of building. Images are tagged `<multica version>-<YYYY.MM.N>`, so
the Multica version of a machine is visible in its tag.

// ================================================================ 11
= Retention and cleanup <sec-retention>

Multica keeps every task's conversation, progress and usage itself. What remains on a machine:

#table(
  columns: (auto, auto, auto, 1fr),
  table.header[Setting][Default][Admin limit][Effect],
  [task directories, completed], [14 d], [30 d], [daemon `MULTICA_GC_COMPLETED_TASK_TTL`],
  [build artifacts], [12 h], [30 d], [daemon `MULTICA_GC_ARTIFACT_TTL`],
  [idle chat checkouts], [7 d], [30 d], [daemon `MULTICA_GC_IDLE_CHAT_CHECKOUT_TTL`],
  [audit log], [90 d], [–], [portal and terminal events (installation setting only)],
)

Users set their values in the portal, clamped to the admin limits; defaults and limits are environment
variables (`FLEET_RETENTION_*`, @sec-config). Changes apply with the next update of each machine
(@sec-updates). The machine page also shows disk usage per workspace and deletes idle task directories on
request, as today's web UI does.

// ================================================================ 12
= Security model

#table(
  columns: (auto, 1fr),
  table.header[Boundary][Controls],
  [user ↔ user], [own namespace per user; NetworkPolicy default deny between user namespaces; own volumes;
    Kata VM per machine; ResourceQuota per namespace.],
  [machine ↔ machine (same user)], [separate Kata VMs, volumes and Docker daemons.],
  [task ↔ task (same machine)], [bubblewrap sandbox and per-task directories. Tasks share the machine's
    Docker daemon, so a task can reach other tasks' files of the same machine through `docker run -v`:
    acceptable within one user; separate machines where it matters.],
  [machine ↔ cluster], [`automountServiceAccountToken: false`; egress only to the profile's presets (Multica,
    LLM gateway, git hosts, caches); no access to the Kubernetes API.],
  [fleet-agent], [listens only for the portal and controller (NetworkPolicy), per-machine token, no
    Kubernetes rights.],
  [controller], [the only component that creates pods; Pod Security `privileged` only on user namespaces,
    where nobody else can create pods.],
  [portal], [Secrets in `fleet-system` and the CRDs; holds every user's Multica key → small attack surface,
    CSRF protection, `__Host-` session cookies, audit log.],
  [secrets at rest], [k3s `--secrets-encryption`.],
)

// ================================================================ 13
= Implementation in Rust

#table(
  columns: (auto, 1fr),
  table.header[Concern][Crates / tools],
  [Kubernetes], [`kube` (client, `CustomResource` derive), `kube-runtime` (controller, finalizers),
    `k8s-openapi`, `schemars`],
  [async, HTTP], [`tokio`, `axum`, `tower-http`, `reqwest` (rustls) for the Multica API and fleet-agent],
  [portal UI], [`askama` templates + `htmx` (SSE for live status), xterm.js, `axum-extra` private cookies],
  [OIDC], [`openidconnect` (discovery, PKCE, JWKS, RS256/ES256)],
  [fleet-agent], [`axum` WebSocket, `portable-pty` or `nix` PTY, daemon health client],
  [ops], [`tracing`, `prometheus-client`, `clap`],
  [tests], [`wiremock` (Multica API, OIDC), kind cluster in CI, image smoke tests],
  [build], [cargo workspace; `cargo-chef`; static musl binary for `fleet-agent`; amd64 + arm64],
)

== Repository layout <sec-repo>

#decision[One repository,
  #link("https://github.com/niki-on-github/multica-fleet")[github.com/niki-on-github/multica-fleet]
  (confirmed 2026-12-13). The machine image starts from
  #link("https://github.com/niki-on-github/multica-agent-runtime")[github.com/niki-on-github/multica-agent-runtime].]

```text
multica-fleet/
├── crates/
│   ├── api/                CRD types (Account, Machine, MachineProfile), shared config
│   ├── multica-client/     the few Multica REST calls (me, agents, env, runtimes)
│   ├── controller/         reconcilers, StatefulSet builder, update/drain logic, GC, metrics
│   ├── portal/             axum app, OIDC, templates, terminal proxy
│   └── fleet-agent/        in-pod server: terminal, status, drain, files, disk usage
├── images/
│   ├── machine/            Dockerfile and rootfs (from today's multica-agent-runtime)
│   └── controller/  portal/
├── charts/multica-fleet/   CRDs, controller, portal, RBAC, KanidmOAuth2Client (optional)
├── deploy/examples/        values: Kanidm, Entra ID, storage classes
├── tests/                  kind e2e, image smoke tests (Docker, Nix, sandbox)
├── docs/
├── .github/workflows/      path-filtered image builds, release, weekly security rebuild
└── renovate.json
```

#figure(fit(images), caption: [The repository and its images.])

== Names <sec-names>

#table(
  columns: (auto, 1fr),
  table.header[What][Name],
  [project, repository, Helm chart], [`multica-fleet`],
  [API group], [`fleet.niki-on-github.github.io`],
  [kinds], [`Account`, `Machine` (same word as in Multica), `MachineProfile`],
  [namespaces], [`fleet-system`; `fleet-<user>` per account (labelled `fleet.niki-on-github.github.io/account`)],
  [images], [`multica-fleet-machine`, `multica-fleet-controller`, `multica-fleet-portal`],
)

== Configuration <sec-config>

Every installation is configured through `FLEET_*` environment variables; the Helm chart writes them into one
ConfigMap that controller and portal load. Unset variables use the defaults below. Admins override per
account or machine in the portal.

#table(
  columns: (auto, auto, 1fr),
  table.header[Variable][Default][Meaning],
  table.cell(colspan: 3, fill: luma(240))[*Multica and login*],
  [`FLEET_MULTICA_SERVER_URL`], [– (required)], [API of the one Multica server of this installation],
  [`FLEET_MULTICA_APP_URL`], [–], [links to the Multica UI],
  [`FLEET_PORTAL_OIDC_PROVIDERS_FILE`], [–], [YAML with the OIDC providers (@sec-identity)],
  [`FLEET_PORTAL_REQUIRE_EMAIL_MATCH`], [`true`], [Multica email must equal the login email],
  table.cell(colspan: 3, fill: luma(240))[*Machines*],
  [`FLEET_MACHINE_IMAGE`], [`…/multica-fleet-machine:<tag>`], [image of the default profile],
  [`FLEET_MACHINE_IMAGES`], [the default image], [images users may choose in own profiles],
  [`FLEET_MACHINE_RUNTIME_CLASS`], [`kata-qemu`], [runtime class of machine pods],
  [`FLEET_MACHINE_KATA_RUNTIME_CLASSES`], [`kata-qemu`], [classes that allow Docker (privileged)],
  [`FLEET_DEFAULT_MAX_MACHINES_PER_USER`], [`3`], [machines per account],
  [`FLEET_DEFAULT_MAX_CONCURRENT_TASKS`], [`4`], [tasks at once per machine],
  [`FLEET_DEFAULT_MACHINE_CPU_REQUEST` / `_LIMIT`], [`1` / `8`], [per machine],
  [`FLEET_DEFAULT_MACHINE_MEMORY_REQUEST` / `_LIMIT`], [`4Gi` / `16Gi`], [per machine (Kata sizes the VM
    by the limit)],
  [`FLEET_MACHINE_START_TIMEOUT`], [`10m`], [machine must report healthy within this time],
  [`FLEET_MACHINE_UPDATE_WAIT`], [`6h`], [wait for idle before draining (@sec-updates)],
  [`FLEET_MACHINE_DRAIN_TIMEOUT`], [`2h`], [running tasks may finish within this time],
  [`FLEET_MACHINE_MAX_PARALLEL_UPDATES`], [`2`], [machines restarted at the same time],
  table.cell(colspan: 3, fill: luma(240))[*Storage*],
  [`FLEET_STORAGE_CLASS`], [cluster default], [class of `home` and `data`],
  [`FLEET_DOCKER_STORAGE_CLASS`], [–], [class of `docker` (block mode)],
  [`FLEET_STORAGE_HOME_SIZE` / `_DATA_SIZE` / `_DOCKER_SIZE`], [`5Gi` / `100Gi` / `50Gi`], [per machine],
  [`FLEET_STORAGE_RECLAIM_POLICY`], [`Retain`], [volumes after a machine is deleted],
  table.cell(colspan: 3, fill: luma(240))[*Terminal and logins*],
  [`FLEET_SHELL_USERS`], [`false`], [shell for users' machines (admins can enable per account)],
  [`FLEET_SHELL_ADMINS`], [`true`], [shell for admins' own machines],
  [`FLEET_SHELL_IDLE_TIMEOUT`], [`30m`], [closes idle terminals],
  [`FLEET_LOGIN_COMMANDS`], [claude, codex, pi, omp, gh], [allow-list of the login terminal],
  table.cell(colspan: 3, fill: luma(240))[*Retention: default / admin limit*],
  [`FLEET_RETENTION_TASK_DIRS_COMPLETED`], [`14d`], [daemon `MULTICA_GC_COMPLETED_TASK_TTL`],
  [`FLEET_RETENTION_TASK_DIRS_ARTIFACTS`], [`12h`], [daemon `MULTICA_GC_ARTIFACT_TTL`],
  [`FLEET_RETENTION_TASK_DIRS_IDLE_CHAT`], [`7d`], [daemon `MULTICA_GC_IDLE_CHAT_CHECKOUT_TTL`],
  [`FLEET_RETENTION_TASK_DIRS_MAX`], [`30d`], [limit for the three values above],
  [`FLEET_RETENTION_AUDIT_LOG`], [`90d`], [audit log of the portal],
)

// ================================================================ 14
= Plan

#figure(
  gantt((
    ([P0 spike], 1, 1, rgb("#fbbc04")),
    ([P1 CRDs, controller, chart], 2, 3, rgb("#34a853")),
    ([P2 machine image, fleet-agent], 3, 2, rgb("#34a853")),
    ([P3 portal], 5, 4, rgb("#4285f4")),
    ([P4 policies, ops, other cluster], 8, 2, rgb("#a142f4")),
    ([P5 migration, archive], 10, 1, rgb("#a142f4")),
  ), weeks: 10),
  caption: [Rough timeline for one developer, in weeks.],
)

== P0 · Spike (1 week) <sec-p0>

Throw-away manifests, no CRDs: today's image as a StatefulSet in Kata with the three volumes, two machines
for one user (two keys or two daemon ids). Acceptance:

+ Both machines register separate runtimes for the same user; agents on each run tasks; sharing works.
+ Restart: the pod comes back with the same runtimes (daemon id in `home`); agents stay bound.
+ Drain: `POST /shutdown` stops claiming and waits for a running task; measure Multica's reconnect grace
  for tasks queued during a restart.
+ Connected apps (MCP), `multica env start` and `multica repo checkout` work (they should: stock daemon).
+ StatefulSet behaviour when the node is lost: no second pod while the old one may run.
+ Resource use of an idle machine (Kata VM, daemon, `dockerd`).

== P1 · CRDs, controller, Helm chart (3 weeks)

`Account`, `Machine`, `MachineProfile` reconcilers; namespace bootstrap (RBAC, NetworkPolicy, quota, key
Secret); StatefulSet and volume builder; defaults from `FLEET_*`; update, drain and pause logic with
`fleet-agent`; finalizers (runtime deletion through the Multica API); metrics (machines per phase, active
tasks, update waits). Chart with CRDs and an optional `KanidmOAuth2Client`.

== P2 · Machine image and fleet-agent (2 weeks, parallel to P1)

Move today's Dockerfile and rootfs into `images/machine/`, remove the web UI and ttyd, add `fleet-agent`
(terminal, status, drain, usage, disk usage and cleanup, file upload) and Multica's LICENSE. CI smoke test:
Docker, Nix, sandbox, each CLI's `--version`, `fleet-agent` endpoints.

== P3 · Portal (4 weeks)

OIDC providers (Kanidm, Entra), roles, key linking with the email check; machines (create, edit, pause,
apply now, delete) with live status; profiles; env profiles; CLI logins (tokens, upload, login terminal);
agents and runtime sharing via the Multica API; terminal; disk usage and cleanup; retention settings; admin
view (accounts, limits, shell per account, capacity); audit log.

== P4 · Policies, operations, other cluster (2 weeks)

In nixos-k3s: installation with `openebs-zfspv` / `-zvol`, optional VolSync backup of `home`, registry
mirror, NetworkPolicies, secrets encryption, dashboards and alerts. The other cluster: the same chart with
its storage classes and Entra ID. Docs: install, upgrade (Multica versions), backup, troubleshooting.

== P5 · Migration and archive (1 week)

Deploy next to the current runner; create machines for the current users; move agents to the new runtimes
(portal, or `multica agent update --runtime-id`); move logins (copy of the home volume or new logins);
remove `templates/multica-agent`; archive `multica-agent-runtime` with a pointer to the new repository.

== Later: per-task pods through upstream <sec-later>

Propose to Multica a daemon *worker mode*: start, claim exactly one given task, run it, exit, without
recovering orphans or deregistering the machine. With it, a machine pod could start a pod per task with the
stock daemon inside, no shim and no proxy. The `Machine` stays the unit users manage. Not scheduled; depends
on upstream.

// ================================================================ 15
= Risks and open questions

#table(
  columns: (auto, auto, 1fr),
  table.header[Risk][Likelihood][Mitigation],
  [a restart fails running tasks], [low], [restarts only when idle or after a drain (@sec-updates); spike
    checks drain behaviour.],
  [tasks queued during a restart expire], [low], [restart takes about a minute; the spike measures the
    reconnect grace; updates outside working hours if needed.],
  [idle machines use memory (Kata VM, daemon, `dockerd`)], [certain], [low requests, machine limit per user,
    pause in the portal; the spike measures idle use.],
  [one user's parallel tasks share a machine's limits], [medium], [more CPU/memory per machine, or more
    machines; agents spread over machines.],
  [tasks of one machine can see each other's files through Docker], [–], [same user only; separate machines
    where it matters.],
  [Multica changes the daemon or its health API], [low], [stock daemon, so only `fleet-agent`'s health client
    can break; pinned Multica versions, CI test per version.],
  [Kata or block volumes missing on a cluster], [–], [controller refuses Docker without Kata; Docker off as a
    profile option; block-capable class is part of the install docs.],
  [terminal exposes the machine's secrets to the person at the keyboard], [–], [own machine only; off for
    users unless an admin enables it; audit log; idle timeout.],
  [login terminal runs an interactive CLI (Pi's TUI has a bash tool)], [–], [own machine only; time limit;
    allow-list; audit log.],
  [portal holds all keys], [–], [minimal RBAC, encryption at rest, audit, short sessions; upstream service
    accounts when available.],
  [Multica license], [–], [internal use within one organization needs no commercial license; the image
    ships Multica's LICENSE and the docs state "built on Multica" with a link.],
)

*Open questions:* none at the moment; the spike (P0) may raise new ones.

// ================================================================ A
#set heading(numbering: "A.1")
#counter(heading).update(0)
= Appendix: Multica interfaces used

*By the portal* (user key): `GET /api/me`, `GET /api/workspaces`, `GET /api/runtimes?owner=me`,
`PATCH /api/runtimes/{id}` (visibility, shared_with, name, max concurrent tasks), `DELETE /api/runtimes/{id}`,
`GET/POST /api/agents`, `PUT /api/agents/{id}`, `GET/PUT /api/agents/{id}/env`.

*By `fleet-agent`* (inside the pod, local): daemon `GET /health` (`active_task_count`, active and recent
tasks, runtimes, CLIs) and `POST /shutdown` (drain) on `127.0.0.1:$MULTICA_DAEMON_PORT`.

*Not used:* the daemon protocol `/api/daemon/*`. Only the stock daemon speaks it.

= Appendix: references

- multica-fleet: #link("https://github.com/niki-on-github/multica-fleet")[github.com/niki-on-github/multica-fleet].
- multica-agent-runtime (today's image, archived at the end):
  #link("https://github.com/niki-on-github/multica-agent-runtime")[github.com/niki-on-github/multica-agent-runtime].
- Multica: #link("https://github.com/multica-ai/multica")[github.com/multica-ai/multica], `CLI_AND_DAEMON.md`,
  `SELF_HOSTING.md`; source files cited in @sec-blocker.
- kube-rs: #link("https://kube.rs")[kube.rs]; openidconnect-rs:
  #link("https://github.com/ramosbugs/openidconnect-rs")[github.com/ramosbugs/openidconnect-rs].
- Kata Containers, `privileged_without_host_devices`:
  #link("https://github.com/kata-containers/kata-containers")[github.com/kata-containers/kata-containers].
- Coder (considered): #link("https://coder.com/docs")[coder.com/docs].
