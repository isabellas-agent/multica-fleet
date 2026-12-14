#!/usr/bin/env python3
"""Running agent tasks for `fleet-agent` (`GET /v1/tasks`).

Prints one JSON document with the web UI's process view (`system_stats.agent_tasks`, copied
unchanged from niki-on-github/multica-agent-runtime, MIT): every running agent CLI with its task
and issue ids (from the task directory), model, run time and the CPU / memory of its process tree.
CPU needs two samples, so this takes about a second.

    {"generated_at": ..., "tasks": [{"cli", "model", "issue_id", "task_id", "agent_id",
     "running_seconds", "cpu", "rss", "process_count", "children", ...}]}
"""

from __future__ import annotations

import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import system_stats  # noqa: E402


def main() -> int:
    try:
        sampler = system_stats.sampler()  # first sample
        time.sleep(1.0)
        sampler.sample()  # second sample: CPU over the last second
        _latest, _history, processes = sampler.snapshot()
        tasks = system_stats.agent_tasks(processes)
        for task in tasks:
            task.pop("cwd", None)  # paths stay on the machine
        payload = {"generated_at": time.time(), "tasks": tasks}
    except Exception as exc:  # noqa: BLE001 - report instead of failing without output
        payload = {"generated_at": time.time(), "tasks": [], "error": f"{type(exc).__name__}: {exc}"}
    print(json.dumps(payload))
    sys.stdout.flush()
    os._exit(0)  # the sampler thread is a daemon thread; do not wait for it


if __name__ == "__main__":
    raise SystemExit(main())
