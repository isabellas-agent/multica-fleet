# Implementation status

What the code does today, why it does it that way, and what is still missing from the original
plan (`plan/multica-fleet/main.typ`). The step-by-step history is in `../PROGRESS.md`.

## Implemented

| Area | Status | Why / notes |
|---|---|---|
| CRDs `Account`, `Machine`, `MachineProfile` | done | Cluster-scoped accounts, namespaced machines/profiles; `crdgen` keeps `charts/multica-fleet/crds/crds.yaml` generated, a test fails when it is stale |
| `FLEET_*` configuration | done | One source of truth for image, namespaces, defaults, maximums, retention; validated at startup |
| Account reconcile | done | Namespace, ServiceAccount, default-deny NetworkPolicies, ResourceQuota (`pods`, `limits.cpu/memory` — no PVC count, see R4), key Secret copy, token/env-profile copies |
| Machine reconcile | done | PVCs, Service, egress policy, fleet-agent token Secret (HMAC-derived, no Secret access for the portal), StatefulSet, status with conditions |
| Update policy | done | `whenIdle` / `now`, hash of the pod template, drain via `fleet-agent` before replacing a pod, parallel-update limit, pending-change list in status |
| Pause / resume | done | StatefulSet replicas 0/1; volumes stay |
| Deletion | done | Three-step finalizer: drain + delete StatefulSet → wait for pod → delete runtimes in Multica (recorded + by `device_info`); steps that are not done return `Error::CleanupPending` so the finalizer is not removed early (R3) |
| Storage | done | Controller-owned PVCs (growable), `Retain`/`Delete`, release annotation + automatic expiry of kept volumes, "delete now" in the portal (R4) |
| Token sets | done | Secrets in `fleet-system` copied to `fleet-<acc>`, attached via `envFrom`; the controller adds their variable names to `AGENT_SANDBOX_PASS_ENV` so they reach the sandbox (R2) |
| Agent environments | done | One Secret with `<name>.json` (`vars`, `mcp`), mounted into every machine, chosen per agent with `AGENT_ENV_PROFILE` |
| Machine image | done | `images/machine` built from public bases; daemon log in the pod output, no misleading login hint (R1/F6); sandbox, Docker, Nix, CLIs |
| fleet-agent | done | Token auth, daemon status, drain, disk usage, PTY terminal, file upload |
| Portal auth | done | OIDC code flow + PKCE + nonce, verified ID token, encrypted session cookie, CSRF, CSP, admin gate |
| Portal machines | done | List/live SSE, create/edit, pause/resume, apply now, delete, upload, disk, terminal, kept volumes, readable quota errors |
| Portal agents | done | Create/edit on the account's runtimes, agent environment, runtime sharing, model picker (datalist from `portal.models`) |
| Portal profiles | done | Read-only declarative `MachineProfile`s with validity and usage |
| Portal tokens / agent envs | done | Write-only values, copy annotations, audit |
| Admin page | done | Accounts/limits/shell, all machines, capacity per node, profiles |
| Audit log | done | JSONL + log, own admin page with filters, retention, all security-relevant actions |
| Usage page | done | Plugin system (`portal.usage`): provider → URL + token set + JSON field mapping; Claude Code built in |
| Chart + CI | done | CRDs, RBAC, NetworkPolicies, portal/controller deployments, optional Ingress/CA bundle/audit PVC; CI builds, lints, tests, pushes images |

### Fixed cluster-test findings

| Finding | Fix |
|---|---|
| F1 portal timeouts on Multica API | timeouts on the Multica HTTP client + visible "not reachable" message |
| F3 account reconcile burst | 1 s debounce, status written only on change |
| F4 runtimes left after machine delete | runtimes deleted by device name as well as from status; finalizer fix R3 |
| F5 finalizer 404 noise | 404 on finalizer add/remove treated as done |
| F6 daemon output missing from the pod log | entrypoint tails `daemon.log` into the container output |
| F7 "Log in: claude" stored nothing | "Claude: create token" saves the `setup-token` output into the token set and attaches it |
| R1 misleading `multica login` hint | login stdout silenced, own log line |
| R2 token sets did not reach the sandbox | controller adds the token-set variable names to `AGENT_SANDBOX_PASS_ENV` |
| R3 finalizer removed after step 1 | cleanup steps return `CleanupPending` (error), so kube-runtime keeps the finalizer |
| R4 kept volumes blocked new machines | no PVC quota; kept volumes expire after `retention.volumes`; portal lists/deletes them |

## Open points (from the original plan, not implemented)

| Point | Plan reference | Why it is open / what it would take |
|---|---|---|
| **Per-profile egress presets** (`MachineProfile.spec.egress`) | P4 | Every machine currently gets a single allow-all egress policy inside the default-deny namespace. Presets (e.g. "only Multica + registries") need a CRD field plus policy generation and testing against real traffic. |
| **Metrics / observability** | P1 ("metrics: machines per phase, active tasks, update waits") | No Prometheus endpoint, no dashboards, no alerts. Today: `status.conditions`, the portal and the controller log. Adding `prometheus-client` to the controller and portal plus ServiceMonitors is a contained piece of work. |
| **Backups (VolSync of `home`)** | P4 | Not wired in. Machine `home` holds the daemon identity and CLI logins; a lost volume means new runtimes and fresh logins. Kept volumes expire by default, so backups matter. |
| **Disk cleanup from the portal** | P2/P3 ("disk usage and cleanup") | `fleet-agent` reports disk usage and the portal shows it; there is no "clean up" action (delete idle task dirs). The daemon's own GC (`retention.taskDirs*`) covers the common case. |
| **OIDC chart helper (`KanidmOAuth2Client`)** | P1 | Providers are plain OIDC entries in the values; no CRD integration for Kanidm clients. |
| **Cluster-side installation (nixos-k3s/nixos-ai)** | P4 | Lives in the cluster repository, not here: storage classes, registry mirror, secrets encryption, NetworkPolicies, Entra ID on the other cluster. Documented in `operations.md`, applied by hand. |
| **Migration of the current runner (P5)** | P5 | Not started: deploy next to the current runner, create machines for current users, move agents/logins, remove `templates/multica-agent`, archive `multica-agent-runtime`. |
| **Per-task pods (`worker mode`)** | Later | An upstream Multica change; would need a daemon mode that claims exactly one task. Not scheduled. |
| **Automated e2e / kind test** | P4 | Cluster behaviour is verified by hand (findings recorded in `PROGRESS.md`); unit and mock-API tests are broad but do not start a real pod. |
| **OpenCode Go usage endpoint** | — (new) | The usage plugin system is generic; the OpenCode Go entry ships without a `url` because the provider does not document a usage API. An admin fills in the endpoint in `portal.usage`. |
| **Kept volumes: "reuse for a new machine"** | new (R4, optional) | Volumes with the same machine name are reused implicitly when the machine is recreated, and the controller skips kept volumes of existing machines. There is no explicit "reuse these volumes for a different machine name" action. |
| **Audit log rotation/shipping** | P4 | Daily JSONL on a PVC with retention pruning; no forwarding to a log system and no tamper protection. |
