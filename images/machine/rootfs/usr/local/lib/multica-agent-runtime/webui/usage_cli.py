#!/usr/bin/env python3
"""Usage statistics for `fleet-agent` (`GET /v1/usage`).

Prints one JSON document with the same collectors as the multica-agent-runtime web UI's
`/api/usage` endpoint; `fleet-agent` runs this on the machine and the portal renders it:

    {"claude": {...}, "claude_limits": [...] | {"error": ...}, "opencode_go": [...] | {"error": ...}}

The collectors live in `agents_info.py` (copied unchanged from niki-on-github/multica-agent-runtime,
MIT): Claude Code usage from its session transcripts, Claude plan limits via Anthropic's OAuth
usage endpoint, and OpenCode Go windows via OpenCode's usage endpoint. They read the CLIs' own
login files on this machine, so no token has to be configured in the portal. `WEBUI_*` environment
variables of the web UI still apply (e.g. `WEBUI_CLAUDE_DIRS`, `WEBUI_CLAUDE_LIMITS=0`,
`WEBUI_OPENCODE_GO_USAGE=0`, `WEBUI_CLAUDE_LIMITS_URL`, `WEBUI_OPENCODE_GO_URL`).
"""

from __future__ import annotations

import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import agents_info  # noqa: E402


def collect(name, fn):
    try:
        return fn()
    except Exception as exc:  # noqa: BLE001 - one broken collector must not hide the others
        return {"error": f"{name}: {type(exc).__name__}: {exc}"}


def main() -> int:
    payload = {
        "claude": collect("claude", agents_info.claude_usage),
        "claude_limits": collect("claude_limits", agents_info.claude_limits),
        "opencode_go": collect("opencode_go", agents_info.opencode_go_usage),
    }
    print(json.dumps(payload))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
