# Implementation status

What the code does today, why it does it that way, and what is still missing from the original
design plan. The step-by-step history is in the git log.

## Implemented

| Area | Status | Why / notes |
|---|---|---|
| CRDs `Account`, `Machine`, `MachineProfile`, `McpServer`, `PiSharedProvider`, `SharedSkillset` | done | Cluster-scoped accounts, namespaced machines/profiles; `crdgen` keeps `charts/multica-fleet/crds/crds.yaml` generated, a test fails when it is stale |
| `FLEET_*` configuration | done | One source of truth for image, namespaces, defaults, maximums, retention; validated at startup |
| Account reconcile | done | Namespace, ServiceAccount, default-deny NetworkPolicies, ResourceQuota (`pods`, `limits.cpu/memory` — no PVC count, see R4), key Secret copy, agent-profile copy with MCP servers and allowed shared skill sets resolved per owner groups |
| Machine reconcile | done | PVCs, Service, egress policy (from profile presets), fleet-agent token Secret (HMAC-derived, no Secret access for the portal), StatefulSet, status with conditions |
| Egress presets | done | `MachineProfile.spec.egress` defines named presets (CIDR `ipBlock` with `except`, or namespace/pod label selectors, plus protocol/port rules); empty keeps the allow-all machine egress policy, non-empty generates one NetworkPolicy egress rule per preset and applies it without a restart. Validated and unit-tested; real cluster traffic verification is a human step |
| Updates | done | Only "when no task runs" (HOME-22 removed the policy choice): hash of the pod template, drain via `fleet-agent` before replacing a pod, parallel-update limit, pending-change list in status |
| Pause / resume | done | StatefulSet replicas 0/1; volumes stay |
| Deletion | done | Three-step finalizer: drain + delete StatefulSet → wait for pod → delete runtimes in Multica (recorded + by `device_info`); steps that are not done return `Error::CleanupPending` so the finalizer is not removed early (R3) |
| Storage | done | Controller-owned PVCs (growable), `Retain`/`Delete`, release annotation + automatic expiry of kept volumes, "delete now" in the portal (R4) |
| Agent profiles | done | One Secret with `<name>.json` (`vars`, `mcpServers`, `skillsets`), mounted into every machine; an agent picks none, one or several, stored in the agents map (`agents.map`, keyed by agent id; the machine looks up `MULTICA_AGENT_ID`), merged per task; tokens/API keys and skill sets live here (old token sets are no longer read) |
| MCP servers | done | Declarative `McpServer` in `fleet-system` with OIDC `groups`; the controller resolves profile references; the portal only lists them |
| Shared skill sets | done | Declarative `SharedSkillset` in `fleet-system` with OIDC `groups` and markdown skills; the controller copies allowed sets to the account profiles Secret (`shared-skillsets`); the portal shows them read-only on a Skills tab and agent profiles pick them for allowed groups; `agent-env-profile` installs picked sets on the task |
| Pi/OMP shared providers | done | Declarative `PiSharedProvider` in `fleet-system` with OIDC `groups`, `apiKeySecretRef` (or `apiKey`/placeholder, per-CLI syntax), complete `cost`; matching providers merged by the controller into `pi-providers`/`omp-providers` and written to `~/.pi/agent/models.json` / `~/.omp/agent/models.yml`, with `shared_<name>` profiles delivering Secret keys per task and to discovery probes; selectable with a model in the web UI without a subscription |
| Machine image | done | `images/machine` built from public bases; daemon log in the pod output, no misleading login hint (R1/F6); sandbox, Docker, Nix, CLIs |
| Session handoff | done | Agent/CLI/machine switch on an issue (HOME-44 follow-up): per-account ReadWriteMany `handoff` PVC mounted at `/mnt/fleet-handoff`; immutable per-task ledger records; task-end push via pinned OmniSession (`omni export`/`markdown` + repo bundle/patch snapshots); task-start direct (`omni import` + `resume --materialize-only`, Claude/Pi/OMP argument adapters, Codex/OpenCode Rust stdio proxy) or indirect (`HANDOFF.md` digest + `transcript.md` + `fleet-history`); dedicated per-agent threshold field in `agents.map`; cold-resume wrappers for all CLIs; no encryption. Not yet cluster-tested |
| fleet-agent | done | Token auth, daemon status, drain, disk usage, PTY terminal, file upload; subcommands for the task-start shims (`env-profile`, `cold-resume`, `handoff`, `history`, `cli-proxy`, `profiles-summary`) |
| Portal auth | done | OIDC code flow + PKCE + nonce, verified ID token, encrypted session cookie, CSRF, CSP, admin gate |
| Portal machines | done | List/live SSE, create/edit dialog (name + machine profile), pause/resume, delete, detail page with running tasks and runtimes, upload, disk, terminal, kept volumes, readable quota errors |
| Subscriptions | done | One CLI + one credential per subscription (`sub_<name>` entries in the profiles Secret); non-rotating token/API-key option first, OAuth login file tied to one machine; shared login file per subscription linked into agent homes and mounted alone in the sandbox; expired-login status from the machine; at most one per agent, filtered by CLI; no separate "Log in with a CLI" card |
| Portal agents | done | List with live activity, create/edit dialog (CLI fixed after creation) with subscription (filtered by CLI and tied machine) or a Pi/OMP shared provider, agent profiles and live collision check, live view popup (SSE, read-only, HOME-35), model picker from the CLI's real model list (Multica model-discovery API → daemon → CLI; filtered to the shared provider with CRD fallback) plus per-model thinking/effort dropdown (`thinking_level`), a dedicated "Direct handoff threshold" numeric field and the per-agent "Handoff fallback chain" stored in `agents.map` |
| Plan-limit fallback trigger | partial | Portal background loop every `FLEET_PORTAL_FALLBACK_CHECK` (60 s) reassigns an agent's open issues along its `fallbackAgents` chain when its Claude or OpenCode Go subscription is at its plan limit; multica-client gained `issues` + `assign_issue`. Codex plan-limit collector (usage endpoint) still open; Codex works as fallback target/manual reassignment |
| Portal profiles | done | Read-only declarative `MachineProfile`s with validity and usage |
| Portal agent profiles | done | Plain variables (values visible, key/value or text editor), visible MCP servers, own and shared skill sets (merged across an agent's profiles without duplicates), audit |
| Admin page | done | Accounts/limits/shell, all machines, capacity per node, profiles, MCP servers |
| Audit log | done | JSONL + log (daily and size-based rotation, age and total-size pruning), own admin page with filters, all security-relevant actions |
| Usage page | done | Only the plan-limit windows (used %, reset): Claude 5 h + week, OpenCode Go 5 h + week + month; token statistics of the harnesses removed (HOME-51). Subscription limits are asked by the portal itself (HOME-25); machines report their own CLI logins via `fleet-agent` `/v1/usage`; both use the `plan-limits` crate |
| fleet-agent without Python | done | HOME-51: all machine-side Python is ported to `fleet-agent` — usage, running tasks (from the stats sampler), workspace scan/delete, profile sync (`sync-profiles` + every 5 s), agent env profiles and MCP translation (`env-profile`), the cold-resume guard (`cold-resume`), session handoff (`handoff`) and the doctor summary (`profiles-summary`). The machine image contains no Python source or shim; `python3` stays only as a tool for agents |
| Machine usage charts | done | fleet-agent samples `/proc` (CPU, memory, processes, network) into a 15 min in-memory history (`GET /v1/stats`); the machine page's Overview shows four tiles with SVG sparklines, polled every 5 s (HOME-43) |
| Controller health + metrics | done | HOME-45: `/healthz` (loops running, recent reconciles while objects exist) as liveness probe, `/readyz`, hand-written Prometheus `/metrics` (machines per phase, per-machine phase/tasks/update wait/deletion time, reconcile and backup counters); optional Service, ServiceMonitor and PrometheusRule (operations.md → Metrics) |
| Backup hooks | done | HOME-45, tool-agnostic: `FLEET_BACKUP_VOLUMES` selects machine volumes; PVC labels/annotations (K8up, Velero, Longhorn, …) and/or objects from a YAML template per PVC (VolSync `ReplicationSource`, …) owned by the PVC; extra RBAC via `backup.rbacRules`. Not yet cluster-tested |
| Chart + CI | done | CRDs, RBAC, NetworkPolicies, portal/controller deployments, optional Ingress/CA bundle/audit PVC; CI builds, lints, tests, `cargo deny` (licenses/sources/bans block, advisories warn), pushes images; Renovate (`renovate.json`) keeps crates, actions, base images and the image's `# renovate:` versions current |

### Fixed cluster-test findings

| Finding | Fix |
|---|---|
| F1 portal timeouts on Multica API | timeouts on the Multica HTTP client + visible "not reachable" message |
| F3 account reconcile burst | 1 s debounce, status written only on change |
| F4 runtimes left after machine delete | runtimes deleted by device name as well as from status; finalizer fix R3 |
| F5 finalizer 404 noise | 404 on finalizer add/remove treated as done |
| F6 daemon output missing from the pod log | entrypoint tails `daemon.log` into the container output |
| F7 "Log in: claude" stored nothing | "Claude: create token" saves the `setup-token` output (now into the agent profile `claude`) |
| R1 misleading `multica login` hint | login stdout silenced, own log line |
| R2 token sets did not reach the sandbox | token sets replaced by agent profiles; the per-task shim adds profile variable names to `AGENT_SANDBOX_PASS_ENV` |
| R3 finalizer removed after step 1 | cleanup steps return `CleanupPending` (error), so kube-runtime keeps the finalizer |
| R4 kept volumes blocked new machines | no PVC quota; kept volumes expire after `retention.volumes`; portal lists/deletes them |

## Open points (from the original plan, not implemented)

| Point | Plan reference | Why it is open / what it would take |
|---|---|---|
| **Codex usage (plan limits)** | new (HOME-51) | Codex subscriptions show "No usage source for Codex yet." ChatGPT's backend reports a 5-hour and a weekly window for a Codex login (`auth.json` access token); it needs a collector in `plan-limits` (endpoint, windows), the credential lookup in the portal (`CODEX_AUTH_JSON` of a subscription) and in `fleet-agent` (`~/.codex/auth.json` of the homes), and a "Codex" section on the Usage page. Codex can already be a fallback target/reassigned manually; automatic trigger does not yet include Codex limits. |
| **Portal metrics, dashboards** | P1 | The controller exports metrics and alerts (see Implemented); the portal has none yet (logins, Multica API latency, fleet-agent errors) and there is no Grafana dashboard. |
| **Leader election** | new (HOME-45) | The controller runs one replica with `Recreate`; a `Lease` would allow two replicas through node drains. |
| **OIDC chart helper (`KanidmOAuth2Client`)** | P1 | Providers are plain OIDC entries in the values; no CRD integration for Kanidm clients. |
| **Cluster-side installation (nixos-k3s/nixos-ai)** | P4 | Lives in the cluster repository, not here: storage classes, registry mirror, secrets encryption, NetworkPolicies, Entra ID on the other cluster. Documented in `operations.md`, applied by hand. |
| **Migration of the current runner (P5)** | P5 | Not started: deploy next to the current runner, create machines for current users, move agents/logins, remove `templates/multica-agent`, archive `multica-agent-runtime`. |
| **Per-task pods (`worker mode`)** | Later | An upstream Multica change; would need a daemon mode that claims exactly one task. Not scheduled. |
| **Automated e2e / kind test** | P4 | Cluster behaviour is verified by hand (findings recorded in the issues and in the table above); unit and mock-API tests are broad but do not start a real pod. |
| **Kept volumes: "reuse for a new machine"** | new (R4, optional) | Volumes with the same machine name are reused implicitly when the machine is recreated, and the controller skips kept volumes of existing machines. There is no explicit "reuse these volumes for a different machine name" action. |
| **Audit log shipping/tamper protection** | P4 | JSONL on a PVC with daily/size rotation and age/total-size pruning; no forwarding to a log system and no tamper protection. |
