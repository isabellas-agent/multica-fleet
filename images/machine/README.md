# multica-fleet-machine image

One Multica machine: stock `multica daemon` with Claude Code, Codex, OpenCode, Pi, Oh My Pi, rootful
Docker (inside the Kata VM), Nix, Chrome/Playwright, gh, tea, the bubblewrap task sandbox, env profiles
and the cold-resume guard.

Copied from [niki-on-github/multica-agent-runtime](https://github.com/niki-on-github/multica-agent-runtime)
(MIT) without the Python web UI and ttyd; `fleet-agent` replaces them and all of its task-start
Python shims (P2b/P2c, HOME-51). multica-fleet
additions live in `rootfs/usr/local/lib/multica-agent-runtime/fleet.sh`:

| Variable | Effect |
|---|---|
| `FLEET_DOCKER_DEVICE` | block device for Docker data; formatted (ext4) on first use, grown, mounted at `/data/docker` |
| `FLEET_MACHINE_CLIS` | comma list; other CLIs get `MULTICA_<CLI>_PATH=/nonexistent/...`, which the daemon skips |

Build: `docker build -t multica-fleet-machine images/machine` (amd64; `--build-arg VARIANT=cuda` for GPU).
Smoke test: `tests/smoke.sh` (from the source repo, web UI checks removed).

Built on [Multica](https://github.com/multica-ai/multica); the `multica` binary comes from
`ghcr.io/multica-ai/multica-backend` of the pinned version.
