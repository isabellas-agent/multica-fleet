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

multica-fleet keeps tokens in agent profiles (applied per task, not in the machine's environment):
`CLAUDE_CODE_OAUTH_TOKEN` and `OPENCODE_API_KEY` of the declarative profiles in
`$AGENT_PROFILES_DIR` are added to what the collectors find, labelled "agent profile <name>".
"""

from __future__ import annotations

import hashlib
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import agents_info  # noqa: E402

LIB = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def profile_values(var: str) -> dict[str, list[str]]:
    """{value: [profile names]} of one variable over the agent profiles mounted on this machine."""
    sys.path.insert(0, LIB)
    try:
        import agent_profiles  # noqa: PLC0415

        profiles, _errors = agent_profiles.load_declarative(agent_profiles.declarative_dir())
    except Exception:  # noqa: BLE001 - no profiles is fine
        return {}
    out: dict[str, list[str]] = {}
    for name, entry in sorted(profiles.items()):
        value = (entry.get("vars") or {}).get(var)
        if isinstance(value, str) and value.strip() and value.strip() != "CHANGEME":
            out.setdefault(value.strip(), []).append(name)
    return out


def _with_profiles(found: list, var: str, secret_key: str, extra: dict) -> list:
    """Adds the profile values of `var` to a collector's list (deduplicated by hash)."""
    known = {hashlib.sha256(item[secret_key].encode()).hexdigest(): item for item in found}
    for value, names in profile_values(var).items():
        digest = hashlib.sha256(value.encode()).hexdigest()
        source = f"agent profile {', '.join(names)}"
        item = known.get(digest)
        if item is None:
            item = {secret_key: value, "id": digest[:12], "sources": [], **extra()}
            found.append(item)
            known[digest] = item
        if source not in item["sources"]:
            item["sources"].append(source)
    return found


_claude_tokens = agents_info.claude_oauth_tokens
_go_keys = agents_info.opencode_go_keys
_claude_login = agents_info.claude_login


def claude_tokens_with_profiles() -> list:
    return _with_profiles(
        _claude_tokens(), "CLAUDE_CODE_OAUTH_TOKEN", "token", lambda: {"expires_at": None, "subscription": ""}
    )


def go_keys_with_profiles() -> list:
    return _with_profiles(_go_keys(), "OPENCODE_API_KEY", "key", lambda: {"clis": {"opencode"}})


def claude_login_with_profiles() -> dict:
    login = _claude_login()
    if not login.get("logged_in"):
        names = sorted({n for names in profile_values("CLAUDE_CODE_OAUTH_TOKEN").values() for n in names})
        if names:
            return {"logged_in": True, "method": f"CLAUDE_CODE_OAUTH_TOKEN (agent profile {', '.join(names)})"}
    return login


# the collectors look these up as module globals, so the profile tokens are used everywhere
agents_info.claude_oauth_tokens = claude_tokens_with_profiles
agents_info.opencode_go_keys = go_keys_with_profiles
agents_info.claude_login = claude_login_with_profiles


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
