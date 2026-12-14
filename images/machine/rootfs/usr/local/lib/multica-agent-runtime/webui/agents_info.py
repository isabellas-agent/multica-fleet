# shellcheck shell=python
"""Agent CLIs (installed, version, login, running tasks), Claude Code token usage and OpenCode Go usage.

Logins are detected like runtime-doctor does (credential files in $HOME, API keys in the
environment); no secret leaves this module. The only outbound requests are the Claude plan-limit
query (to Anthropic, with the Claude login's own token) and the OpenCode Go usage query (to
OpenCode, with the OpenCode Go key itself), see below.

Claude Code usage is computed locally from its session transcripts
(`<config dir>/projects/**/*.jsonl`, one `usage` record per API response), deduplicated per
message and request - the same data `/cost`-style tools read. Sources: `$CLAUDE_CONFIG_DIR` (or
`~/.claude`) and the per-agent homes of the task sandbox (`/data/agent-homes/*/.claude`), or
`WEBUI_CLAUDE_DIRS` (comma separated). Plan limits (the "% of your 5-hour limit" of `/usage`) are
not in these files; they are queried separately (`claude_limits`). The 5-hour blocks below are
computed from the timestamps the way the limit windows work (a block starts with the first
message after the previous one expired).
"""

from __future__ import annotations

import glob
import hashlib
import json
import os
import shutil
import threading
import time
from typing import Any

import system_stats
import workspace_store as store

VERSIONS_FILE = "/etc/multica-agent-runtime/versions.json"
AGENTS = (
    ("claude", "Claude Code", "claude-code"),
    ("codex", "Codex", "codex"),
    ("opencode", "OpenCode", "opencode"),
    ("pi", "Pi", "pi"),
    ("omp", "Oh My Pi", "omp"),
)
BLOCK_SECONDS = 5 * 3600


def _home() -> str:
    return os.environ.get("HOME") or "/home/agent"


def _nonempty(path: str) -> bool:
    try:
        return os.path.getsize(path) > 0
    except OSError:
        return False


def _set(name: str) -> bool:
    value = os.environ.get(name, "")
    return bool(value) and value != "CHANGEME"


def _claude_dir() -> str:
    return os.environ.get("CLAUDE_CONFIG_DIR") or os.path.join(_home(), ".claude")


def claude_login() -> dict[str, Any]:
    creds = os.path.join(_claude_dir(), ".credentials.json")
    if _nonempty(creds):
        info: dict[str, Any] = {"logged_in": True, "method": "subscription login"}
        try:
            with open(creds, "r", encoding="utf-8") as handle:
                oauth = (json.load(handle) or {}).get("claudeAiOauth") or {}
            info["subscription"] = oauth.get("subscriptionType") or ""
            info["rate_limit_tier"] = oauth.get("rateLimitTier") or ""
            expires = oauth.get("expiresAt")
            if isinstance(expires, (int, float)):
                info["token_expires_at"] = expires / 1000 if expires > 1e12 else expires
        except (OSError, ValueError, AttributeError):
            pass
        return info
    for name, method in (
        ("CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"),
        ("ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"),
        ("ANTHROPIC_BASE_URL", "ANTHROPIC_BASE_URL"),
    ):
        if _set(name):
            return {"logged_in": True, "method": method}
    return {"logged_in": False, "method": "", "hint": "Terminal: claude, then /login"}


def _login(cli: str) -> dict[str, Any]:
    home = _home()
    if cli == "claude":
        return claude_login()
    if cli == "codex":
        if _nonempty(os.path.join(home, ".codex", "auth.json")):
            return {"logged_in": True, "method": "~/.codex/auth.json"}
        if _set("OPENAI_API_KEY"):
            return {"logged_in": True, "method": "OPENAI_API_KEY"}
        return {"logged_in": False, "hint": "Terminal: codex login --device-auth"}
    if cli == "opencode":
        data = os.path.join(os.environ.get("XDG_DATA_HOME") or os.path.join(home, ".local", "share"), "opencode")
        if _nonempty(os.path.join(data, "opencode.db")) or _nonempty(os.path.join(data, "auth.json")):
            return {"logged_in": True, "method": "~/.local/share/opencode"}
        if _set("ANTHROPIC_API_KEY") or _set("OPENAI_API_KEY"):
            return {"logged_in": True, "method": "provider API key"}
        return {"logged_in": False, "hint": "Terminal: opencode, then /connect"}
    if cli in ("pi", "omp"):
        base = os.path.join(home, f".{cli}", "agent")
        for name in ("auth.json", "models.json", "models.yml", "agent.db"):
            if _nonempty(os.path.join(base, name)):
                return {"logged_in": True, "method": f"~/.{cli}/agent/{name}"}
        if _set("LLM_API_KEY"):
            return {"logged_in": True, "method": "LLM_API_KEY"}
        return {"logged_in": False, "hint": f"Terminal: {cli}, then /login"}
    return {"logged_in": False}


def _versions() -> dict[str, str]:
    try:
        with open(VERSIONS_FILE, "r", encoding="utf-8") as handle:
            data = json.load(handle)
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def agents() -> list[dict[str, Any]]:
    """Every agent CLI the image knows, with version, login, daemon registration and running tasks."""
    versions = _versions()
    daemon = store.daemon_status()
    registered = set(daemon.get("agents") or []) if daemon.get("reachable") else None
    _latest, _history, processes = system_stats.sampler().snapshot()
    running = system_stats.agent_tasks(processes)
    go_clis = opencode_go_clis()
    result = []
    for cli, label, version_key in AGENTS:
        tasks = [task for task in running if task["cli"] in (cli, f"{cli}2")]
        login = _login(cli)
        if cli in go_clis:
            login = {**login, "logged_in": True, "opencode_go": True}
            login.setdefault("method", "OpenCode Go")
        result.append(
            {
                "cli": cli,
                "label": label,
                "installed": bool(shutil.which(cli)),
                "version": versions.get(version_key, ""),
                "login": login,
                "registered": (cli in registered) if registered is not None else None,
                "running": len(tasks),
                "cpu": round(sum(task["cpu"] for task in tasks), 1),
                "rss": sum(task["rss"] for task in tasks),
            }
        )
    return result


# --- Claude Code usage -------------------------------------------------------------------------

_files: dict[str, tuple[float, int, list[tuple]]] = {}
_usage_cache: dict[str, Any] = {}
_usage_lock = threading.Lock()


def claude_dirs() -> list[str]:
    raw = store._env("WEBUI_CLAUDE_DIRS")
    if raw:
        return [part.strip() for part in raw.split(",") if part.strip()]
    dirs = [_claude_dir()]
    dirs += sorted(glob.glob("/data/agent-homes/*/.claude"))
    seen, out = set(), []
    for path in dirs:
        real = os.path.realpath(path)
        if real not in seen and os.path.isdir(os.path.join(path, "projects")):
            seen.add(real)
            out.append(path)
    return out


def _parse_time(value: Any) -> float | None:
    if not isinstance(value, str):
        return None
    try:
        import datetime as dt  # noqa: PLC0415

        return dt.datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()
    except ValueError:
        return None


def _parse_file(path: str) -> list[tuple]:
    """(timestamp, dedupe key, model, input, output, cache write, cache read, session) per response."""
    events = []
    try:
        handle = open(path, "rb")  # noqa: SIM115 - closed below
    except OSError:
        return events
    with handle:
        for raw in handle:
            if b'"usage"' not in raw or b'"assistant"' not in raw:
                continue
            try:
                entry = json.loads(raw)
            except ValueError:
                continue
            message = entry.get("message") if isinstance(entry, dict) else None
            usage = message.get("usage") if isinstance(message, dict) else None
            if not isinstance(usage, dict):
                continue
            stamp = _parse_time(entry.get("timestamp"))
            if stamp is None:
                continue
            model = str(message.get("model") or "unknown")
            if model == "<synthetic>":
                continue
            key = f"{message.get('id') or ''}:{entry.get('requestId') or ''}"
            events.append(
                (
                    stamp,
                    key,
                    model,
                    int(usage.get("input_tokens") or 0),
                    int(usage.get("output_tokens") or 0),
                    int(usage.get("cache_creation_input_tokens") or 0),
                    int(usage.get("cache_read_input_tokens") or 0),
                    str(entry.get("sessionId") or ""),
                )
            )
    return events


def _events(days: int) -> list[tuple]:
    cutoff = time.time() - days * 86400
    seen_paths = set()
    for base in claude_dirs():
        for path in glob.glob(os.path.join(base, "projects", "**", "*.jsonl"), recursive=True):
            try:
                st = os.stat(path)
            except OSError:
                continue
            if st.st_mtime < cutoff:
                continue
            seen_paths.add(path)
            cached = _files.get(path)
            if cached and cached[0] == st.st_mtime and cached[1] == st.st_size:
                continue
            _files[path] = (st.st_mtime, st.st_size, _parse_file(path))
    for path in list(_files):
        if path not in seen_paths:
            del _files[path]
    unique: dict[str, tuple] = {}
    for _mtime, _size, events in _files.values():
        for event in events:
            if event[0] < cutoff:
                continue
            key = event[1] if event[1] != ":" else f"{event[0]}:{event[7]}"
            unique[key] = event  # streaming writes the same response several times
    return sorted(unique.values())


def _totals(events: list[tuple]) -> dict[str, Any]:
    total = {"input": 0, "output": 0, "cache_write": 0, "cache_read": 0, "messages": len(events)}
    for event in events:
        total["input"] += event[3]
        total["output"] += event[4]
        total["cache_write"] += event[5]
        total["cache_read"] += event[6]
    total["total"] = total["input"] + total["output"] + total["cache_write"] + total["cache_read"]
    total["sessions"] = len({event[7] for event in events if event[7]})
    return total


def _blocks(events: list[tuple]) -> list[dict[str, Any]]:
    blocks: list[dict[str, Any]] = []
    for event in events:
        if not blocks or event[0] >= blocks[-1]["start"] + BLOCK_SECONDS:
            start = event[0] - (event[0] % 3600)  # windows start on the full hour
            blocks.append({"start": start, "end": start + BLOCK_SECONDS, "events": []})
        blocks[-1]["events"].append(event)
    return blocks


def claude_usage(days: int = 30) -> dict[str, Any]:
    with _usage_lock:
        cached = _usage_cache.get("data")
        if cached and time.monotonic() - cached["at"] < store._env_int("WEBUI_USAGE_CACHE_SECONDS", 30):
            return cached["value"]
        started = time.monotonic()
        events = _events(days)
        now = time.time()
        today = time.mktime(time.localtime(now)[:3] + (0, 0, 0, 0, 0, -1))
        blocks = _blocks(events)
        current = blocks[-1] if blocks and blocks[-1]["end"] > now else None
        daily = []
        for offset in range(13, -1, -1):
            day_start = today - offset * 86400
            day_events = [event for event in events if day_start <= event[0] < day_start + 86400]
            daily.append({"day": day_start, **_totals(day_events)})
        models: dict[str, list[tuple]] = {}
        for event in events:
            if event[0] >= now - 7 * 86400:
                models.setdefault(event[2], []).append(event)
        value = {
            "generated_at": now,
            "login": claude_login(),
            "sources": claude_dirs(),
            "scan_seconds": round(time.monotonic() - started, 3),
            "block": (
                {"start": current["start"], "end": current["end"], **_totals(current["events"])} if current else None
            ),
            "windows": {
                "today": _totals([event for event in events if event[0] >= today]),
                "7d": _totals([event for event in events if event[0] >= now - 7 * 86400]),
                "30d": _totals(events),
            },
            "daily": daily,
            "models_7d": sorted(
                ({"model": model, **_totals(items)} for model, items in models.items()),
                key=lambda item: item["total"],
                reverse=True,
            ),
            "last_activity": events[-1][0] if events else None,
        }
        _usage_cache["data"] = {"at": time.monotonic(), "value": value}
        return value


# --- Claude plan limits ------------------------------------------------------------------------
#
# The "% of your 5-hour / weekly limit" of Claude Code's `/usage` comes from Anthropic's
# (undocumented) `GET /api/oauth/usage`, called with the subscription login's OAuth access token.
# Tokens are read from `.credentials.json` of the same config dirs as the transcripts (and
# `CLAUDE_CODE_OAUTH_TOKEN`), deduplicated by hash, queried once each and never returned. An
# expired token is never refreshed here: refreshing rotates the refresh token and would log the
# CLI out - the card says so and keeps the last good answer. `WEBUI_CLAUDE_LIMITS=0` disables it.

CLAUDE_LIMITS_URL = "https://api.anthropic.com/api/oauth/usage"
CLAUDE_LIMITS_WINDOWS = (
    ("five_hour", "5 hours"),
    ("seven_day", "Week"),
    ("seven_day_opus", "Week · Opus"),
    ("seven_day_sonnet", "Week · Sonnet"),
)
_limits_cache: dict[str, dict[str, Any]] = {}
_limits_lock = threading.Lock()


def _claude_config_dirs() -> list[str]:
    raw = store._env("WEBUI_CLAUDE_DIRS")
    dirs = [part.strip() for part in raw.split(",") if part.strip()] if raw else []
    dirs = dirs or [_claude_dir(), *sorted(glob.glob("/data/agent-homes/*/.claude"))]
    seen, out = set(), []
    for path in dirs:
        real = os.path.realpath(path)
        if real not in seen:
            seen.add(real)
            out.append(path)
    return out


def claude_oauth_tokens() -> list[dict[str, Any]]:
    """Every distinct Claude subscription access token on this machine with where it was found."""
    found: dict[str, dict[str, Any]] = {}

    def add(token: str, source: str, expires: Any = None, subscription: str = "") -> None:
        if not token:
            return
        digest = hashlib.sha256(token.encode()).hexdigest()
        item = found.setdefault(digest, {"token": token, "id": digest[:12], "sources": [], "expires_at": None,
                                         "subscription": subscription})
        if source not in item["sources"]:
            item["sources"].append(source)
        if isinstance(expires, (int, float)):
            item["expires_at"] = expires / 1000 if expires > 1e12 else expires

    for path in _claude_config_dirs():
        creds = os.path.join(path, ".credentials.json")
        if not _nonempty(creds):
            continue
        try:
            with open(creds, "r", encoding="utf-8") as handle:
                oauth = (json.load(handle) or {}).get("claudeAiOauth") or {}
        except (OSError, ValueError, AttributeError):
            continue
        token = oauth.get("accessToken") if isinstance(oauth, dict) else None
        if isinstance(token, str):
            home = os.path.dirname(os.path.realpath(path))
            label = "claude" if os.path.realpath(path) == os.path.realpath(_claude_dir()) else f"claude ({os.path.basename(home)})"
            add(token.strip(), label, oauth.get("expiresAt"), str(oauth.get("subscriptionType") or ""))
    if _set("CLAUDE_CODE_OAUTH_TOKEN"):
        add(os.environ["CLAUDE_CODE_OAUTH_TOKEN"].strip(), "CLAUDE_CODE_OAUTH_TOKEN")
    return list(found.values())


def _limits_fetch(token: str) -> dict[str, Any]:
    """One usage request: {"windows": [...]} or {"error": ..., "http": status}."""
    import urllib.error  # noqa: PLC0415
    import urllib.request  # noqa: PLC0415

    request = urllib.request.Request(  # noqa: S310 - fixed https URL or the operator's override
        store._env("WEBUI_CLAUDE_LIMITS_URL") or CLAUDE_LIMITS_URL,
        headers={
            "Accept": "application/json",
            "Authorization": f"Bearer {token}",
            "anthropic-beta": "oauth-2025-04-20",
            "User-Agent": "multica-agent-runtime-webui",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=store._env_float("WEBUI_CLAUDE_LIMITS_TIMEOUT", 5)) as response:  # noqa: S310
            payload = json.loads(response.read(65536))
    except urllib.error.HTTPError as exc:
        exc.close()
        message = {
            401: "token expired or revoked · run claude to refresh the login",
            403: "this login cannot read plan limits",
            429: "rate limited by Anthropic · retrying later",
        }.get(exc.code, f"HTTP {exc.code}")
        return {"error": message, "http": exc.code}
    except (urllib.error.URLError, OSError, ValueError) as exc:
        return {"error": f"unreachable: {getattr(exc, 'reason', exc)}"}
    windows = []
    for name, label in CLAUDE_LIMITS_WINDOWS:
        entry = payload.get(name) if isinstance(payload, dict) else None
        if not isinstance(entry, dict) or not isinstance(entry.get("utilization"), (int, float)):
            continue
        percent = max(0, min(100, entry["utilization"]))
        windows.append(
            {
                "id": name,
                "label": label,
                "percent": round(percent) if percent >= 1 or percent == 0 else round(percent, 1),
                "status": "rate-limited" if percent >= 100 else "ok",
                "resets_at": _parse_time(entry.get("resets_at")),
            }
        )
    if not windows:
        return {"error": "unexpected response"}
    return {"windows": windows}


def claude_limits() -> list[dict[str, Any]]:
    """Plan-limit windows per Claude login, cached per token (`WEBUI_CLAUDE_LIMITS_CACHE_SECONDS`)."""
    if not store._env_bool("WEBUI_CLAUDE_LIMITS", True):
        return []
    ttl = store._env_int("WEBUI_CLAUDE_LIMITS_CACHE_SECONDS", 300)
    result = []
    with _limits_lock:
        tokens = claude_oauth_tokens()
        for item in tokens:
            cached = _limits_cache.get(item["id"])
            expired = item["expires_at"] is not None and item["expires_at"] <= time.time()
            if expired:
                fetched = {"error": "token expired · run claude to refresh the login", "http": 401}
                last = (cached or {}).get("last_good")
                cached = {"at": time.monotonic(), "checked_at": time.time(), "fetched": fetched, "last_good": last}
                _limits_cache[item["id"]] = cached
            elif not cached or time.monotonic() - cached["at"] >= ttl:
                fetched = _limits_fetch(item["token"])
                last = (cached or {}).get("last_good")
                if "windows" in fetched:
                    last = {"windows": fetched["windows"], "checked_at": time.time()}
                cached = {"at": time.monotonic(), "checked_at": time.time(), "fetched": fetched, "last_good": last}
                _limits_cache[item["id"]] = cached
            fetched, last = cached["fetched"], cached["last_good"]
            if fetched.get("http") in (401, 403) and item["sources"] == ["CLAUDE_CODE_OAUTH_TOKEN"] and not last:
                continue  # a long-lived `claude setup-token` without the profile scope
            result.append(
                {
                    "id": item["id"],
                    "sources": item["sources"],
                    "subscription": item["subscription"],
                    "checked_at": cached["checked_at"],
                    "error": fetched.get("error"),
                    "stale": "error" in fetched and last is not None,
                    "windows": (last or {}).get("windows") or [],
                    "windows_checked_at": (last or {}).get("checked_at"),
                }
            )
        for stale_id in set(_limits_cache) - {item["id"] for item in tokens}:
            del _limits_cache[stale_id]
    return result


# --- OpenCode Go usage -------------------------------------------------------------------------
#
# OpenCode Go is a subscription with three usage windows (rolling 5 hours, week, month). Any
# harness can log in to it: OpenCode (`opencode-go` in its auth.json), Pi (`~/.pi/agent/auth.json`),
# Oh My Pi (`auth_credentials` in `~/.omp/agent/agent.db`, or auth.json) and `OPENCODE_API_KEY`.
# The windows come from OpenCode's (undocumented) `GET /zen/go/v1/usage` with the key as Bearer
# token; `WEBUI_OPENCODE_GO_USAGE=0` disables it. Keys are
# deduplicated by hash, queried once each and never returned; the API shows their last 4 chars.

OPENCODE_GO_PROVIDER = "opencode-go"
OPENCODE_GO_URL = "https://opencode.ai/zen/go/v1/usage"
OPENCODE_GO_WINDOWS = (("rolling", "5 hours"), ("weekly", "Week"), ("monthly", "Month"))
_go_cache: dict[str, dict[str, Any]] = {}
_go_lock = threading.Lock()
_go_session = os.urandom(16).hex()


def _agent_homes() -> list[tuple[str, str]]:
    """(home, suffix for labels): this user's home and the task sandbox's per-agent homes."""
    homes = [(_home(), "")]
    for path in sorted(glob.glob("/data/agent-homes/*")):
        if os.path.isdir(path) and os.path.realpath(path) != os.path.realpath(_home()):
            homes.append((path, f" ({os.path.basename(path)})"))
    return homes


def _auth_json_key(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8") as handle:
            entry = (json.load(handle) or {}).get(OPENCODE_GO_PROVIDER)
    except (OSError, ValueError, AttributeError):
        return ""
    if isinstance(entry, dict) and isinstance(entry.get("key"), str):
        return entry["key"].strip()
    return ""


def _omp_db_keys(path: str) -> list[str]:
    if not _nonempty(path):
        return []
    import sqlite3  # noqa: PLC0415

    try:
        db = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=1)
    except sqlite3.Error:
        return []
    keys = []
    try:
        columns = {row[1] for row in db.execute("PRAGMA table_info(auth_credentials)")}
        if not {"provider", "credential_type", "data"} <= columns:
            return []
        where = " AND disabled_cause IS NULL" if "disabled_cause" in columns else ""
        where += " AND salt IS NULL" if "salt" in columns else ""  # sealed (encrypted) rows
        for (data,) in db.execute(
            f"SELECT data FROM auth_credentials WHERE provider = ? AND credential_type = 'api_key'{where}",  # noqa: S608
            (OPENCODE_GO_PROVIDER,),
        ):
            try:
                key = (json.loads(data) or {}).get("key")
            except (ValueError, AttributeError, TypeError):
                continue
            if isinstance(key, str) and key.strip():
                keys.append(key.strip())
    except sqlite3.Error:
        return []
    finally:
        db.close()
    return keys


def _opencode_data(home: str) -> str:
    xdg = os.environ.get("XDG_DATA_HOME") if home == _home() else ""
    return os.path.join(xdg or os.path.join(home, ".local", "share"), "opencode")


def opencode_go_keys() -> list[dict[str, Any]]:
    """Every distinct OpenCode Go key on this machine with the harnesses it was found in."""
    found: dict[str, dict[str, Any]] = {}

    def add(key: str, source: str, cli: str) -> None:
        if not key:
            return
        digest = hashlib.sha256(key.encode()).hexdigest()
        item = found.setdefault(digest, {"key": key, "id": digest[:12], "sources": [], "clis": set()})
        if source not in item["sources"]:
            item["sources"].append(source)
        item["clis"].add(cli)

    for home, suffix in _agent_homes():
        add(_auth_json_key(os.path.join(_opencode_data(home), "auth.json")), f"opencode{suffix}", "opencode")
        add(_auth_json_key(os.path.join(home, ".pi", "agent", "auth.json")), f"pi{suffix}", "pi")
        add(_auth_json_key(os.path.join(home, ".omp", "agent", "auth.json")), f"omp{suffix}", "omp")
        for key in _omp_db_keys(os.path.join(home, ".omp", "agent", "agent.db")):
            add(key, f"omp{suffix}", "omp")
    if _set("OPENCODE_API_KEY"):
        add(os.environ["OPENCODE_API_KEY"].strip(), "OPENCODE_API_KEY", "env")
    return list(found.values())


def _go_fetch(key: str) -> dict[str, Any]:
    """One usage request: {"windows": [...]} or {"error": ..., "http": status}."""
    import urllib.error  # noqa: PLC0415
    import urllib.request  # noqa: PLC0415

    request = urllib.request.Request(  # noqa: S310 - fixed https URL or the operator's override
        store._env("WEBUI_OPENCODE_GO_URL") or OPENCODE_GO_URL,
        headers={
            "Accept": "application/json",
            "Authorization": f"Bearer {key}",
            "User-Agent": "multica-agent-runtime-webui",
            "x-opencode-session": _go_session,
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=store._env_float("WEBUI_OPENCODE_GO_TIMEOUT", 5)) as response:  # noqa: S310
            payload = json.loads(response.read(65536))
    except urllib.error.HTTPError as exc:
        exc.close()
        message = {
            401: "key rejected or missing the usage:read permission",
            403: "no OpenCode Go subscription for this key",
        }.get(exc.code, f"HTTP {exc.code}")
        return {"error": message, "http": exc.code}
    except (urllib.error.URLError, OSError, ValueError) as exc:
        return {"error": f"unreachable: {getattr(exc, 'reason', exc)}"}
    usage = payload.get("usage") if isinstance(payload, dict) else None
    windows = []
    for name, label in OPENCODE_GO_WINDOWS:
        entry = usage.get(name) if isinstance(usage, dict) else None
        if not isinstance(entry, dict) or not isinstance(entry.get("percent"), (int, float)):
            continue
        windows.append(
            {
                "id": name,
                "label": label,
                "percent": max(0, min(100, entry["percent"])),
                "status": str(entry.get("status") or ""),
                "resets_at": _parse_time(entry.get("resetsAt")),
            }
        )
    if not windows:
        return {"error": "unexpected response"}
    return {"windows": windows}


def opencode_go_usage() -> list[dict[str, Any]]:
    """Usage windows per OpenCode Go key, cached per key (`WEBUI_OPENCODE_GO_CACHE_SECONDS`)."""
    if not store._env_bool("WEBUI_OPENCODE_GO_USAGE", True):
        return []
    ttl = store._env_int("WEBUI_OPENCODE_GO_CACHE_SECONDS", 300)
    result = []
    with _go_lock:
        keys = opencode_go_keys()
        for item in keys:
            cached = _go_cache.get(item["id"])
            if not cached or time.monotonic() - cached["at"] >= ttl:
                fetched = _go_fetch(item["key"])
                last = (cached or {}).get("last_good")
                if "windows" in fetched:
                    last = {"windows": fetched["windows"], "checked_at": time.time()}
                cached = {"at": time.monotonic(), "checked_at": time.time(), "fetched": fetched, "last_good": last}
                _go_cache[item["id"]] = cached
            fetched, last = cached["fetched"], cached["last_good"]
            if fetched.get("http") == 403 and item["sources"] == ["OPENCODE_API_KEY"]:
                continue  # a Zen key in the environment, not a Go login
            result.append(
                {
                    "id": item["id"],
                    "sources": item["sources"],
                    "key_hint": f"…{item['key'][-4:]}" if len(item["key"]) > 8 else "",
                    "checked_at": cached["checked_at"],
                    "error": fetched.get("error"),
                    "stale": "error" in fetched and last is not None,
                    "windows": (last or {}).get("windows") or [],
                    "windows_checked_at": (last or {}).get("checked_at"),
                }
            )
        for stale_id in set(_go_cache) - {item["id"] for item in keys}:
            del _go_cache[stale_id]
    return result


def opencode_go_clis() -> set[str]:
    """Harnesses (opencode, pi, omp) that have an OpenCode Go key, for the login line."""
    clis: set[str] = set()
    for item in opencode_go_keys():
        clis |= item["clis"]
    return clis
