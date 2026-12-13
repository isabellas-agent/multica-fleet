// Diagrams of the multica-fleet plan. fletcher: flowcharts and architecture, chronos: sequence diagrams.
#import "@preview/fletcher:0.5.8" as fletcher: diagram, node, edge
#import "@preview/chronos:0.2.1"

#let c-user = rgb("#e8f0fe")
#let c-ours = rgb("#e6f4ea")
#let c-up = rgb("#fef7e0")
#let c-k8s = rgb("#f3e8fd")
#let c-ext = rgb("#f1f3f4")
#let c-bad = rgb("#fce8e6")

#let legend = {
  set text(7.5pt)
  let sw(c, t) = box(baseline: 20%, rect(width: 0.9em, height: 0.9em, fill: c, stroke: 0.5pt)) + h(0.3em) + t
  grid(
    columns: 5,
    column-gutter: 1.2em,
    sw(c-ours, [new (multica-fleet)]),
    sw(c-up, [upstream Multica (unchanged)]),
    sw(c-k8s, [Kubernetes]),
    sw(c-ext, [external]),
    sw(c-user, [user / identity]),
  )
}

// ---------------------------------------------------------------- current state
#let current-state = {
  set text(8pt)
  diagram(
    node-stroke: 0.6pt,
    node-corner-radius: 3pt,
    spacing: (14mm, 9mm),
    node((0, 0), [Admin], name: <adm>, fill: c-user),
    node((0, 1), [Envoy OIDC gate\ (Kanidm only)], name: <gate>, fill: c-k8s),
    node(
      (1.6, 1),
      align(left)[*runner pod* (one per runner)\ `multica daemon` (one shared key)\ web UI + terminal\ Docker (Kata) \ all CLIs, all logins],
      name: <pod>,
      fill: c-ext,
      inset: 7pt,
    ),
    node((3.4, 1), [Multica server], name: <mul>, fill: c-up),
    node((1.6, 2.2), [home PVC, data PVC,\ Docker block volume], name: <pvc>, fill: c-k8s),
    edge(<adm>, <gate>, "-|>"),
    edge(<gate>, <pod>, "-|>"),
    edge(<pod>, <mul>, "-|>", [runtimes owned by\ the key's user]),
    edge(<pod>, <pvc>, "-"),
  )
}

// ---------------------------------------------------------------- target architecture
#let architecture = {
  set text(7.5pt)
  diagram(
    node-stroke: 0.6pt,
    node-corner-radius: 3pt,
    spacing: (11mm, 10mm),
    edge-stroke: 0.6pt,
    node((0, 0), [User\ (browser)], name: <user>, fill: c-user),
    node((2.2, 0), [Kanidm], name: <kanidm>, fill: c-ext),
    node((3.2, 0), [Entra ID], name: <entra>, fill: c-ext),
    node((0, 1.3), [*portal*\ OIDC, key, machines,\ profiles, agents, terminal], name: <portal>, fill: c-ours),
    node((2.7, 1.3), [*Multica server*\ (API, WebSocket)], name: <multica>, fill: c-up),
    node((1.2, 2.4), [Kubernetes API\ CRDs: Account, Machine,\ MachineProfile], name: <kapi>, fill: c-k8s),
    node((0, 2.4), [*controller*], name: <ctrl>, fill: c-ours),
    node((1.3, 3.4), text(style: "italic")[namespace `fleet-alice`], name: <nslabel>, stroke: none),
    node(
      (0.4, 4.4),
      align(left)[*machine pod* `web` (Kata VM)\ `multica daemon` (alice's key)\ CLIs, `dockerd`, Nix\ `fleet-agent`],
      name: <m1>,
      fill: c-ours,
      inset: 6pt,
    ),
    node(
      (2.3, 4.4),
      align(left)[*machine pod* `infra` (Kata VM)\ `multica daemon` (alice's key)\ CLIs, `dockerd`, Nix\ `fleet-agent`],
      name: <m2>,
      fill: c-ours,
      inset: 6pt,
    ),
    node((0.4, 5.6), [volumes of `web`\ home · data · docker], name: <v1>, fill: c-k8s),
    node((2.3, 5.6), [volumes of `infra`\ home · data · docker], name: <v2>, fill: c-k8s),
    node(
      enclose: (<nslabel>, <m1>, <m2>, <v1>, <v2>),
      stroke: (paint: gray, dash: "dashed"),
      fill: none,
      inset: 8pt,
    ),
    node((3.9, 4.4), [LLM APIs,\ git hosts,\ caches], name: <ext>, fill: c-ext),
    edge(<user>, <portal>, "-|>", [login, UI], label-side: left),
    edge(<portal>, <kanidm>, "-|>", [OIDC], bend: 10deg, stroke: (dash: "dashed")),
    edge(<portal>, <entra>, "-|>", bend: 18deg, stroke: (dash: "dashed")),
    edge(<portal>, <multica>, "-|>", [`/api/me`, agents,\ runtimes (user key)], label-pos: 0.55),
    edge(<portal>, <kapi>, "-|>", [accounts, machines,\ profiles, secrets], label-side: left, label-pos: 0.6),
    edge(<ctrl>, <kapi>, "<|-|>", [watch / write]),
    edge(<ctrl>, <m1>, "-|>", [StatefulSet], stroke: (dash: "dashed"), label-side: right),
    edge(<portal>, <m1>, "-|>", [terminal, status,\ files (fleet-agent)], bend: -40deg, label-side: right, label-pos: 0.3),
    edge(<m1>, <multica>, "-|>", [register, claim,\ report], bend: -25deg, label-pos: 0.75),
    edge(<m2>, <multica>, "-|>", bend: -10deg),
    edge(<m1>, <v1>, "-"),
    edge(<m2>, <v2>, "-"),
    edge(<m2>, <ext>, "-|>"),
  )
}

// ---------------------------------------------------------------- options considered
#let options = {
  set text(7.5pt)
  diagram(
    node-stroke: 0.6pt,
    node-corner-radius: 3pt,
    spacing: (5mm, 8mm),
    node((2, 0), [How do Multica tasks run on Kubernetes,\ per user, with each user's credentials?], name: <q>, fill: c-user),
    node((0, 1), [A: one pod,\ one daemon per user], name: <a>, fill: c-bad),
    node((1, 1), [C1: own daemon\ in Rust], name: <c1>, fill: c-bad),
    node((2, 1), [C2: fork Multica,\ k8s backend], name: <c2>, fill: c-bad),
    node((3, 1), [C3: stock daemon +\ CLI in a task pod], name: <c3>, fill: c-bad),
    node((4, 1), [*M: one pod\ per machine*], name: <m>, fill: c-ours),
    node((0, 2), [shared Docker:\ no isolation], stroke: none),
    node((1, 2), [rewrite ~116k lines,\ unversioned API], stroke: none),
    node((2, 2), [maintain a fork\ of the product], stroke: none),
    node((3, 2), [one daemon per\ machine: blocked], stroke: none),
    node((4, 2), [*chosen*: stock daemon,\ nothing to fake], stroke: none),
    edge(<q>, <a>, "-|>"),
    edge(<q>, <c1>, "-|>"),
    edge(<q>, <c2>, "-|>"),
    edge(<q>, <c3>, "-|>"),
    edge(<q>, <m>, "-|>", stroke: 1.2pt),
  )
}

// ---------------------------------------------------------------- machine states
#let machine-states = {
  set text(7.5pt)
  diagram(
    node-stroke: 0.6pt,
    node-corner-radius: 8pt,
    spacing: (13mm, 9mm),
    node((0, 0), [Pending\ (volumes)], name: <pend>, fill: c-ext),
    node((1, 0), [Starting\ (pod, daemon)], name: <start>, fill: c-ext),
    node((2, 0), [Online\ (runtimes registered)], name: <on>, fill: c-ours),
    node((3, 0), [UpdatePending\ (tasks running)], name: <upd>, fill: c-up),
    node((3, 1.2), [Draining\ (no new tasks)], name: <drain>, fill: c-up),
    node((2, 1.2), [Restarting], name: <re>, fill: c-ext),
    node((1, 1.2), [Paused\ (0 replicas, offline)], name: <pause>, fill: c-ext),
    node((0, 1.2), [Failed\ (crash loop, volume)], name: <fail>, fill: c-bad),
    edge(<pend>, <start>, "-|>"),
    edge(<start>, <on>, "-|>", [health ok]),
    edge(<on>, <upd>, "-|>", [change]),
    edge(<upd>, <drain>, "-|>", [idle, or\ wait over], label-side: left),
    edge(<drain>, <re>, "-|>", [tasks done]),
    edge(<re>, <start>, "-|>"),
    edge(<on>, <pause>, "-|>", [pause], bend: 15deg, label-side: left),
    edge(<pause>, <start>, "-|>", [resume]),
    edge(<start>, <fail>, "-|>"),
  )
}

// ---------------------------------------------------------------- storage
#let storage = {
  set text(7.5pt)
  diagram(
    node-stroke: 0.6pt,
    node-corner-radius: 3pt,
    spacing: (10mm, 8mm),
    node((0, 0), [machine `web`\ (node A)], name: <m1>, fill: c-ours),
    node((2.6, 0), [machine `infra`\ (node B)], name: <m2>, fill: c-ours),
    node((-0.6, 1.4), [`home` (RWO, small)\ logins, CLI config,\ daemon id · backup], name: <h1>, fill: c-k8s),
    node((0.6, 1.4), [`data` (RWO)\ workspaces, caches,\ `/nix`], name: <d1>, fill: c-k8s),
    node((1.8, 1.4), [`docker` (RWO, Block)\ Docker data,\ ext4 in the VM], name: <k1>, fill: c-k8s),
    node((3.6, 1.4), [same three\ volumes], name: <v2>, fill: c-k8s),
    node((1.3, 2.6), [shared caches over the network:\ registry mirror, ncps (Nix), package proxies], name: <cache>, fill: c-ext),
    edge(<m1>, <h1>, "-"),
    edge(<m1>, <d1>, "-"),
    edge(<m1>, <k1>, "-"),
    edge(<m2>, <v2>, "-"),
    edge(<d1>, <cache>, "-|>", stroke: (dash: "dashed")),
  )
}

// ---------------------------------------------------------------- repository and images
#let images = {
  set text(7.5pt)
  diagram(
    node-stroke: 0.6pt,
    node-corner-radius: 3pt,
    spacing: (9mm, 9mm),
    node((0, 0), [`ghcr.io/multica-ai/`\ `multica-backend:vX.Y.Z`], name: <up>, fill: c-up),
    node((2.2, -0.6), text(style: "italic")[repository `multica-fleet`], name: <repolabel>, stroke: none),
    node((1.6, 0), [`images/machine/`\ Docker, Nix, CLIs, toolchains,\ Chrome, sandbox, entrypoint], name: <mdir>, fill: c-ours),
    node((3.4, 0), [`crates/` (Rust workspace)\ `charts/multica-fleet`], name: <crates>, fill: c-ours),
    node(enclose: (<repolabel>, <mdir>, <crates>), stroke: (paint: gray, dash: "dashed"), inset: 6pt),
    node((1.6, 1.4), [`multica-fleet-machine`\ `<multica>-<YYYY.MM.N>`\ + `fleet-agent`], name: <mimg>, fill: c-ours),
    node((3.4, 1.4), [`multica-fleet-controller`\ `multica-fleet-portal`], name: <cimg>, fill: c-ours),
    node((1.6, 2.7), [machine pod (StatefulSet, Kata)], name: <pod>, fill: c-k8s),
    edge(<mdir>, <mimg>, "-|>", [build]),
    edge(<up>, <mimg>, "-|>", [`multica` binary\ + LICENSE], label-side: right),
    edge(<crates>, <mimg>, "-|>", [`fleet-agent`], label-side: left),
    edge(<crates>, <cimg>, "-|>"),
    edge(<mimg>, <pod>, "-|>"),
  )
}

// ---------------------------------------------------------------- machine pod anatomy
#let machine-pod = {
  set text(7.5pt)
  diagram(
    node-stroke: 0.6pt,
    node-corner-radius: 3pt,
    spacing: (8mm, 6mm),
    node((1.6, -0.7), text(style: "italic")[machine pod (one container, Kata VM)], name: <label>, stroke: none),
    node((1.6, 0), [*entrypoint* (tini)\ format Docker disk, setup], name: <entry>, fill: c-ours),
    node((0, 1.1), [`dockerd`\ rootful, in the VM], name: <dockerd>, fill: c-ours),
    node((1.6, 1.1), [Nix (ncps substituter),\ CA bundle, git auth], name: <nix>, fill: c-ours),
    node((3.2, 1.1), [*fleet-agent* :8080\ terminal, status, files], name: <agent>, fill: c-ours),
    node((1.6, 2.3), [*`multica daemon`* (stock)\ health 127.0.0.1:19514], name: <daemon>, fill: c-up),
    node((0.6, 3.5), [task 1: CLI in\ `agent-sandbox`], name: <t1>, fill: c-ext),
    node((2.6, 3.5), [task 2: CLI in\ `agent-sandbox`], name: <t2>, fill: c-ext),
    node(enclose: (<label>, <entry>, <dockerd>, <nix>, <agent>, <daemon>, <t1>, <t2>), stroke: (paint: gray, dash: "dashed"), inset: 6pt),
    node((5, 0.4), [portal], name: <portal>, fill: c-ours),
    node((5, 2.3), [Multica server], name: <mul>, fill: c-up),
    node((-1.4, 2.3), align(left)[volumes:\ `/home/agent` (home)\ `/data` (data, `/nix`)\ `/dev/docker-disk` (block)\ `/tmp`, `/dev/shm`], name: <vols>, fill: c-k8s),
    edge(<entry>, <dockerd>, "-|>"),
    edge(<entry>, <nix>, "-|>"),
    edge(<entry>, <agent>, "-|>"),
    edge(<nix>, <daemon>, "-|>", [then]),
    edge(<daemon>, <t1>, "-|>"),
    edge(<daemon>, <t2>, "-|>"),
    edge(<agent>, <daemon>, "-|>", [health,\ shutdown], label-side: left),
    edge(<portal>, <agent>, "<|-|>", [WebSocket\ (token)]),
    edge(<daemon>, <mul>, "<|-|>"),
  )
}

// ---------------------------------------------------------------- sequence: onboarding
#let seq-onboarding = {
  set text(7pt)
  chronos.diagram({
    import chronos: *
    _par("u", display-name: [User], shape: "actor")
    _par("p", display-name: [portal])
    _par("i", display-name: [IdP\ (Kanidm / Entra)])
    _par("m", display-name: [Multica])
    _par("k", display-name: [K8s API])
    _par("c", display-name: [controller])
    _seq("u", "p", comment: [open portal])
    _seq("p", "u", comment: [redirect (PKCE S256, state, nonce)], dashed: true)
    _seq("u", "i", comment: [login])
    _seq("i", "p", comment: [code], dashed: true)
    _seq("p", "i", comment: [token exchange])
    _note("over", [check ID token, group / app role → access + role], pos: "p")
    _seq("u", "p", comment: [paste Multica key (mul\_...)])
    _seq("p", "m", comment: [GET /api/me (key)])
    _seq("m", "p", comment: [user id, email], dashed: true)
    _note("over", [email check (on by default, switchable)], pos: "p")
    _seq("p", "k", comment: [Secret (key) + Account])
    _seq("k", "c", comment: [watch event], dashed: true)
    _seq("c", "k", comment: [namespace, RBAC, NetworkPolicy, quota, key Secret copy])
    _seq("c", "k", comment: [Account status: Ready])
    _seq("p", "u", comment: [ready: create your first machine], dashed: true)
  })
}

// ---------------------------------------------------------------- sequence: create machine
#let seq-machine = {
  set text(7pt)
  chronos.diagram({
    import chronos: *
    _par("u", display-name: [User], shape: "actor")
    _par("p", display-name: [portal])
    _par("k", display-name: [K8s API])
    _par("c", display-name: [controller])
    _par("d", display-name: [machine pod\ (daemon, fleet-agent)])
    _par("m", display-name: [Multica])
    _seq("u", "p", comment: [new machine "web"\ (profile, CLIs, size)])
    _note("over", [machine limit, quota,\ profile allowed?], pos: "p")
    _seq("p", "k", comment: [Machine `web` in `fleet-alice`])
    _seq("k", "c", comment: [watch event], dashed: true)
    _seq("c", "k", comment: [PVCs home / data / docker,\ Secret, StatefulSet (1 replica, Kata)])
    _seq("k", "d", comment: [start], dashed: true, create-dst: true)
    _seq("d", "m", comment: [register runtimes\ "alice · web" (private)])
    _seq("c", "d", comment: [fleet-agent: daemon health])
    _seq("d", "c", comment: [runtimes, CLIs,\ active tasks], dashed: true)
    _seq("c", "k", comment: [status: Online])
    _seq("p", "u", comment: [machine online], dashed: true)
    _sep[optional]
    _seq("u", "p", comment: [share with bob,\ create agents])
    _seq("p", "m", comment: [PATCH runtime, POST agents\ (user key)])
  })
}

// ---------------------------------------------------------------- sequence: update a machine
#let seq-update = {
  set text(7pt)
  chronos.diagram({
    import chronos: *
    _par("p", display-name: [portal])
    _par("c", display-name: [controller])
    _par("a", display-name: [fleet-agent])
    _par("d", display-name: [`multica daemon`])
    _par("m", display-name: [Multica])
    _seq("p", "c", comment: [spec changed\ (image, resources, ...)], dashed: true)
    _note("over", [status: UpdatePending], pos: "c")
    _loop([until idle or the update wait is over], {
      _seq("c", "a", comment: [GET status])
      _seq("a", "d", comment: [GET /health])
      _seq("a", "c", comment: [active\_task\_count], dashed: true)
    })
    _seq("c", "a", comment: [drain])
    _seq("a", "d", comment: [POST /shutdown])
    _note("over", [stops claiming, finishes\ running tasks (drain timeout)], pos: "d")
    _seq("d", "m", comment: [deregister\ (offline)])
    _seq("c", "c", comment: [roll the StatefulSet])
    _seq("d", "m", comment: [new pod: register\ (same daemon id)])
    _note("over", [queued tasks wait\ (reconnect grace)], pos: "m")
  })
}

// ---------------------------------------------------------------- sequence: terminal
#let seq-terminal = {
  set text(7pt)
  chronos.diagram({
    import chronos: *
    _par("u", display-name: [User], shape: "actor")
    _par("p", display-name: [portal\ (xterm.js)])
    _par("a", display-name: [fleet-agent\ (machine pod)])
    _par("sh", display-name: [PTY])
    _seq("u", "p", comment: [open terminal (shell, or a login command)])
    _note("over", [owner? shell allowed, or command\ on the login allow-list? audit log], pos: "p")
    _seq("p", "a", comment: [WebSocket /terminal\ (machine token, command)])
    _seq("a", "sh", comment: [spawn as `agent` in a PTY], create-dst: true)
    _loop([session], {
      _seq("u", "p", comment: [keys, resize])
      _seq("p", "a", comment: [frames])
      _seq("sh", "p", comment: [output (via fleet-agent)], dashed: true)
    })
    _seq("u", "p", comment: [close, idle timeout or command exits])
    _seq("a", "sh", comment: [SIGHUP], destroy-dst: true)
  })
}

// ---------------------------------------------------------------- sequence: agent config
#let seq-agent = {
  set text(7pt)
  chronos.diagram({
    import chronos: *
    _par("u", display-name: [User], shape: "actor")
    _par("p", display-name: [portal])
    _par("k", display-name: [K8s API])
    _par("a", display-name: [fleet-agent])
    _par("m", display-name: [Multica])
    _seq("u", "p", comment: [env profile "web"\ on machine `web`])
    _seq("p", "k", comment: [Secret `env-profiles` of the machine])
    _note("over", [mounted as a directory:\ no restart needed], pos: "k")
    _seq("u", "p", comment: [create agent: runtime,\ model, env profile])
    _seq("p", "m", comment: [POST /api/agents, custom\_env\ AGENT\_ENV\_PROFILE=web])
    _seq("p", "m", comment: [PUT /api/agents/{id}/env\ (`****` keeps a value)])
    _sep[later: a task of this agent]
    _seq("m", "a", comment: [task env: AGENT\_ENV\_PROFILE=web], dashed: true)
    _note("over", [`agent-env-profile` loads\ it (as today)], pos: "a")
  })
}

// ---------------------------------------------------------------- gantt
#let gantt(rows, weeks: 12) = {
  set text(7.5pt)
  let wcol = 1fr
  let cells = ()
  cells.push([])
  for w in range(1, weeks + 1) { cells.push(align(center)[W#w]) }
  for (name, start, len, color) in rows {
    cells.push(name)
    if start > 1 { cells.push(grid.cell(colspan: start - 1, [])) }
    cells.push(grid.cell(colspan: len, rect(width: 100%, height: 0.9em, fill: color, stroke: 0.4pt, radius: 2pt)))
    let rest = weeks - (start - 1) - len
    if rest > 0 { cells.push(grid.cell(colspan: rest, [])) }
  }
  grid(
    columns: (auto,) + (wcol,) * weeks,
    row-gutter: 4pt,
    column-gutter: 1pt,
    stroke: (x, y) => if y == 0 { (bottom: 0.4pt) },
    inset: (x: 2pt, y: 2pt),
    ..cells,
  )
}
