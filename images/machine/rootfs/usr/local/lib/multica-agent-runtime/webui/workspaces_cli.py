#!/usr/bin/env python3
"""Workspace data of a machine for `fleet-agent` (`GET /v1/workspaces`, `POST /v1/workspaces/delete`).

A thin wrapper around `workspace_store` (copied unchanged from niki-on-github/multica-agent-runtime,
MIT), so the in-use detection and the safe deletion are exactly the web UI's.

    workspaces_cli.py list                  -> the snapshot as JSON (no absolute paths)
    workspaces_cli.py delete  < {"items": [{"dir", "task"?, "confirm"}...]}
                                            -> {"deleted", "failed", "skipped"}
"""

from __future__ import annotations

import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import workspace_store as store  # noqa: E402


def _strip_paths(snapshot: dict) -> dict:
    snapshot.pop("root", None)
    for ws in snapshot.get("workspaces", []):
        ws.pop("path", None)
        ws.pop("processes", None)
        for task in ws.get("tasks", []):
            task.pop("path", None)
            task.pop("processes", None)
    snapshot.pop("process_view", None)
    return snapshot


def main(argv: list[str]) -> int:
    mode = argv[1] if len(argv) > 1 else ""
    try:
        if mode == "list":
            payload = _strip_paths(store.snapshot(force=True))
        elif mode == "delete":
            request = json.load(sys.stdin)
            payload = store.delete_many(request.get("items"))
        else:
            print(f"usage: {argv[0]} list|delete", file=sys.stderr)
            return 2
    except store.DeleteError as exc:
        payload = {"error": str(exc), "deleted": [], "failed": [], "skipped": []}
    print(json.dumps(payload))
    sys.stdout.flush()
    os._exit(0)  # scanning may leave daemon threads behind


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
