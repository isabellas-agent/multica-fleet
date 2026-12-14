# P0 spike (plan L753–764)

Two Multica machines for one user, each a 1-replica StatefulSet in a Kata VM with the three volumes
(`home`, `data`, block `docker`). Today's image, no CRDs, no controller. Throw-away.

## Prerequisites

- Kata runtime class `kata-qemu` with `privileged_without_host_devices = true` (kata-deploy, k3s option).
- Storage classes `openebs-zfspv` and `openebs-zfspv-zvol` (block mode). Edit the manifests otherwise.
- Image: `ghcr.io/isabellas-agent/multica-fleet-machine:main` (public; pin `sha-<short>` from CI for a reproducible run). The entrypoint formats the block volume itself (`FLEET_DOCKER_DEVICE`), so the manifests carry no wrapper command.
- `MULTICA_SERVER_URL` / `MULTICA_APP_URL` in both manifests match your Multica installation.

## Apply

```sh
kubectl apply -f spike/namespace.yaml
cp spike/secret.example.yaml spike/secret.yaml   # fill in, git-ignored
kubectl apply -f spike/secret.yaml -f spike/machine-a.yaml -f spike/machine-b.yaml
kubectl -n multica-system get pods -w
```

Helpers:

```sh
x() { kubectl -n multica-system exec "$1" -c machine -- "${@:2}"; }
x spike-a-0 curl -s 127.0.0.1:19514/health | jq '{active_task_count, runtimes}'
x spike-a-0 runtime-doctor
x spike-a-0 docker info --format '{{.Driver}} {{.DockerRootDir}}'   # expect overlay2 /data/docker/...
```

## Acceptance (record results in the issue that tracks the run)

| # | Check | How | Result |
|---|---|---|---|
| 1 | Both machines register separate runtimes for the same user; agents on each run tasks; sharing works | Multica UI → runtimes; one agent per machine, run a task each; share one runtime with a 2nd member | |
| 2 | Restart keeps the runtimes (daemon id in `home`); agents stay bound | note `cat /home/agent/.multica/*` + runtime ids; `kubectl delete pod spike-a-0`; compare | |
| 3a | Drain: `POST /shutdown` stops claiming and waits for a running task | start a long task, `x spike-a-0 curl -s -XPOST 127.0.0.1:19514/shutdown`, queue a 2nd task; 1st finishes, 2nd not claimed | |
| 3b | Reconnect grace for tasks queued during a restart | queue tasks, `kubectl delete pod`, time until they fail (`queued_expired`) or run after restart | |
| 4 | Connected apps (MCP), `multica env start`, `multica repo checkout` work | one task using each | |
| 5 | Node loss: no second pod while the old one may run | multi-node only: stop kubelet / power off node of `spike-a-0`; pod stays `Terminating`/`Unknown`, no new one until forced | |
| 6 | Idle resource use (Kata VM, daemon, dockerd) | `kubectl top pod -n multica-system` after 10 min idle; node view of the VM (`ps`/`free` on the node) | |
| 7 | Docker on the block volume uses overlay2; sandbox works | `docker info` above; `x spike-a-0 runtime-doctor` | |

## Clean up

```sh
kubectl delete ns multica-system   # PVCs from volumeClaimTemplates go with the namespace
```
