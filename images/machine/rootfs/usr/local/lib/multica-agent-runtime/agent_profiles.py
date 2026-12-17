# shellcheck shell=python
"""Env profiles: loading, validation, merging and MCP translation (standard library only).

Shared by /usr/local/bin/agent-env-profile (applies profiles to a task) and the management web UI
(webui/env_profiles.py), so both read profiles the same way.

A profile has variables (`vars`) and MCP servers (`mcp`). Profiles come from two places:

  - the web UI's file, $AGENT_ENV_PROFILES_FILE (default $WEBUI_STATE_DIR/env-profiles.json)
  - declarative files, every *.json in $AGENT_PROFILES_DIR (default /etc/multica-agent-runtime/profiles,
    e.g. a ConfigMap and a Secret in one projected volume). A file holds one profile, named after
    the file up to its first dot (`gitea.json`, `gitea.secret.json`), or several under "profiles".
    Files are read in name order and merged entry by entry.

The two are merged entry by entry too: a variable or MCP server defined declaratively wins over the
web UI's one of the same name, which is then "shadowed". Declarative entries are read-only in the UI.

MCP servers use one format for every harness (Claude's `mcpServers` entries plus a few fields) and
are translated per CLI by for_harness().
"""

from __future__ import annotations

import json
import os
import re
from typing import Any

SKILL_NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$")
PROFILE_NAME = re.compile(r"^[A-Za-z0-9_.-]{1,64}$")
VAR_NAME = re.compile(r"^[A-Za-z_][A-Za-z0-9_]{0,127}$")
# never set from a profile: the daemon protocol, the shim chain, the sandbox and the web UI's login
RESERVED = re.compile(
    r"^(MULTICA_.*|AGENT_ENV_PROFILE.*|AGENT_PROFILES_DIR|ENV_PROFILE_NEXT_.*|AGENT_SANDBOX_.*|COLD_RESUME_NEXT|"
    r"WEBUI_AUTH.*|HOME|PATH|PWD|OLDPWD|SHLVL|_|LD_PRELOAD|LD_AUDIT)$"
)
# letters, digits, _ and - (the strictest of the harnesses: Pi; also a bare TOML key for Codex)
SERVER_NAME = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
HARNESSES = ("claude", "codex", "opencode", "pi", "omp")
DEFAULT_DIR = "/etc/multica-agent-runtime/profiles"
MAX_VARS = 200
MAX_SERVERS = 50
MAX_VALUE = 32 * 1024
MAX_DESCRIPTION = 500
UI = "ui"

SERVER_KEYS = {
    "type", "command", "args", "env", "cwd", "url", "headers", "oauth", "timeout", "description", "enabled",
    "harnesses", "overrides",
}
OAUTH_KEYS = {"clientId", "clientSecret", "callbackPort", "scope"}
# fields whose values are masked in listings like secret variables
SECRET_FIELDS = ("env", "headers")
PLACEHOLDER = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-([^}]*))?\}")


class ProfileError(Exception):
    def __init__(self, message: str, status: int = 400):
        super().__init__(message)
        self.status = status


# --- validation ------------------------------------------------------------------------------


def check_var(name: Any, value: Any) -> None:
    if not isinstance(name, str) or not VAR_NAME.match(name):
        raise ProfileError(f"invalid variable name {name!r}: letters, digits and _, not starting with a digit")
    if RESERVED.match(name):
        raise ProfileError(f"{name} cannot be set by a profile (reserved for the daemon, the sandbox or the web UI)")
    if not isinstance(value, str):
        raise ProfileError(f"{name}: the value must be a string")
    if "\0" in value:
        raise ProfileError(f"{name}: NUL characters are not allowed")
    if len(value) > MAX_VALUE:
        raise ProfileError(f"{name}: the value is longer than {MAX_VALUE} characters")


def _str_map(server: str, field: str, raw: Any) -> dict[str, str]:
    if not isinstance(raw, dict):
        raise ProfileError(f"MCP server {server}: {field} must be an object of strings")
    for key, value in raw.items():
        if not key or not isinstance(value, str) or "\0" in value or "\0" in key:
            raise ProfileError(f"MCP server {server}: {field}.{key} must be a string")
    return {str(k): v for k, v in raw.items()}


def clean_server(name: Any, raw: Any) -> dict[str, Any]:
    """One MCP server entry -> its normalized form (raises ProfileError)."""
    if not isinstance(name, str) or not SERVER_NAME.match(name):
        raise ProfileError(f"MCP server name {name!r}: 1-64 characters of A-Z a-z 0-9 _ -")
    if not isinstance(raw, dict):
        raise ProfileError(f"MCP server {name}: must be an object")
    unknown = sorted(set(raw) - SERVER_KEYS)
    if unknown:
        raise ProfileError(
            f"MCP server {name}: unknown field {', '.join(unknown)} (harness-specific fields go into overrides.<harness>)"
        )
    out: dict[str, Any] = {}
    kind = raw.get("type")
    if kind == "streamable-http":
        kind = "http"
    if kind is None:
        kind = "stdio" if "command" in raw else "http" if "url" in raw else None
    if kind not in ("stdio", "http", "sse"):
        raise ProfileError(f"MCP server {name}: type must be stdio, http or sse (or give command or url)")
    out["type"] = kind
    if kind == "stdio":
        command = raw.get("command")
        if not isinstance(command, str) or not command.strip():
            raise ProfileError(f"MCP server {name}: a stdio server needs a command")
        out["command"] = command
        args = raw.get("args", [])
        if not isinstance(args, list) or not all(isinstance(a, str) for a in args):
            raise ProfileError(f"MCP server {name}: args must be a list of strings")
        out["args"] = list(args)
        if "env" in raw:
            out["env"] = _str_map(name, "env", raw["env"])
        if "cwd" in raw:
            if not isinstance(raw["cwd"], str):
                raise ProfileError(f"MCP server {name}: cwd must be a string")
            out["cwd"] = raw["cwd"]
        for field in ("url", "headers", "oauth"):
            if field in raw:
                raise ProfileError(f"MCP server {name}: {field} is for http/sse servers, not stdio")
    else:
        url = raw.get("url")
        if not isinstance(url, str) or not re.match(r"^(https?://|\$\{)", url):
            raise ProfileError(f"MCP server {name}: an {kind} server needs an http(s) url")
        out["url"] = url
        if "headers" in raw:
            out["headers"] = _str_map(name, "headers", raw["headers"])
        if "oauth" in raw:
            oauth = raw["oauth"]
            if not isinstance(oauth, dict) or set(oauth) - OAUTH_KEYS:
                raise ProfileError(f"MCP server {name}: oauth takes {', '.join(sorted(OAUTH_KEYS))}")
            for key in ("clientId", "clientSecret", "scope"):
                if key in oauth and not isinstance(oauth[key], str):
                    raise ProfileError(f"MCP server {name}: oauth.{key} must be a string")
            if "callbackPort" in oauth:
                port = oauth["callbackPort"]
                if not isinstance(port, int) or isinstance(port, bool) or not 1 <= port <= 65535:
                    raise ProfileError(f"MCP server {name}: oauth.callbackPort must be a port number")
            out["oauth"] = dict(oauth)
        for field in ("command", "args", "env", "cwd"):
            if field in raw:
                raise ProfileError(f"MCP server {name}: {field} is for stdio servers, not {kind}")
    if "timeout" in raw:
        timeout = raw["timeout"]
        if not isinstance(timeout, (int, float)) or isinstance(timeout, bool) or not 0 < timeout <= 3600:
            raise ProfileError(f"MCP server {name}: timeout is in seconds, 1-3600")
        out["timeout"] = timeout
    if "description" in raw:
        if not isinstance(raw["description"], str) or len(raw["description"]) > MAX_DESCRIPTION:
            raise ProfileError(f"MCP server {name}: description must be a string of at most {MAX_DESCRIPTION} characters")
        out["description"] = raw["description"]
    if "enabled" in raw:
        if not isinstance(raw["enabled"], bool):
            raise ProfileError(f"MCP server {name}: enabled must be true or false")
        out["enabled"] = raw["enabled"]
    if "harnesses" in raw:
        harnesses = raw["harnesses"]
        if not isinstance(harnesses, list) or not harnesses or any(h not in HARNESSES for h in harnesses):
            raise ProfileError(f"MCP server {name}: harnesses must be a non-empty list of {', '.join(HARNESSES)}")
        out["harnesses"] = list(dict.fromkeys(harnesses))
    if "overrides" in raw:
        overrides = raw["overrides"]
        if not isinstance(overrides, dict) or any(h not in HARNESSES or not isinstance(v, dict) for h, v in overrides.items()):
            raise ProfileError(f"MCP server {name}: overrides must map {', '.join(HARNESSES)} to objects")
        out["overrides"] = overrides
    if len(json.dumps(out)) > MAX_VALUE:
        raise ProfileError(f"MCP server {name}: longer than {MAX_VALUE} characters")
    return out


def server_map(raw: Any) -> dict[str, Any]:
    """{"mcpServers": {...}} (as other clients write it) or the bare map -> the bare map."""
    if isinstance(raw, dict) and set(raw) == {"mcpServers"}:
        raw = raw["mcpServers"]
    if not isinstance(raw, dict):
        raise ProfileError("mcp must be an object of servers")
    if len(raw) > MAX_SERVERS:
        raise ProfileError(f"at most {MAX_SERVERS} MCP servers per profile")
    return raw


def clean_servers(raw: Any) -> dict[str, dict[str, Any]]:
    return {name: clean_server(name, cfg) for name, cfg in server_map(raw).items()}


# --- loading ---------------------------------------------------------------------------------


def declarative_dir(env: Any = None) -> str:
    return (env if env is not None else os.environ).get("AGENT_PROFILES_DIR") or DEFAULT_DIR


AGENTS_MAP = "agents.map"
AGENT_ID = re.compile(r"^[A-Za-z0-9_-]{1,128}$")


def clean_skillsets(raw: Any) -> list[str]:
    """Skill set names from a profile's `skillsets` list, valid and deduplicated in order."""
    if not isinstance(raw, list):
        return []
    out: list[str] = []
    for name in raw:
        if isinstance(name, str) and SKILL_NAME.match(name) and name not in out:
            out.append(name)
    return out


def agent_skillsets(agent_id: str, directory: str | None = None) -> list[str]:
    """The skill sets an agent gets (`"skillsets": ["a", "b"]` in its agents.map entry); unknown
    agent, no map or no sets -> []. Names that are not plain names are dropped."""
    if not agent_id or not AGENT_ID.match(agent_id):
        return []
    path = os.path.join(directory or declarative_dir(), AGENTS_MAP)
    try:
        with open(path, encoding="utf-8") as handle:
            data = json.load(handle)
    except FileNotFoundError:
        return []
    entry = data.get(agent_id) if isinstance(data, dict) else None
    sets = entry.get("skillsets") if isinstance(entry, dict) else None
    if not isinstance(sets, list):
        return []
    return [n for n in sets if isinstance(n, str) and SKILL_NAME.match(n)]


def agent_chain(agent_id: str, directory: str | None = None) -> list[str]:
    """The profiles a Multica agent's tasks get, from the agents map next to the declarative
    profiles (`agents.map`, written by the multica-fleet portal):

        {"<agent id>": {"subscription": "<name>", "shared": "<provider>", "profiles": ["a", "b"]}}

    -> ["shared_<provider>", "sub_<name>", "a", "b"] (the subscription is the profile
    `sub_<name>`, a shared provider the generated profile `shared_<provider>`). Unknown agent or no
    map -> []. Raises OSError/ValueError for an unreadable map.
    """
    if not agent_id or not AGENT_ID.match(agent_id):
        return []
    path = os.path.join(directory or declarative_dir(), AGENTS_MAP)
    try:
        with open(path, encoding="utf-8") as handle:
            data = json.load(handle)
    except FileNotFoundError:
        return []
    entry = data.get(agent_id) if isinstance(data, dict) else None
    if not isinstance(entry, dict):
        return []
    out: list[str] = []
    shared = entry.get("shared")
    if isinstance(shared, str) and PROFILE_NAME.match("shared_" + shared.strip()):
        out.append(f"shared_{shared.strip()}")
    sub = entry.get("subscription")
    if isinstance(sub, str) and sub.strip():
        out.append(f"sub_{sub.strip()}")
    profiles = entry.get("profiles")
    if isinstance(profiles, list):
        out += [p.strip() for p in profiles if isinstance(p, str) and p.strip()]
    return list(dict.fromkeys(out))


def load_ui(path: str) -> dict[str, Any]:
    """The web UI's file -> {"profiles": {...}, ...}; missing -> empty. Raises OSError/ValueError."""
    try:
        with open(path, encoding="utf-8") as handle:
            data = json.load(handle)
    except FileNotFoundError:
        return {"profiles": {}}
    if not isinstance(data, dict):
        return {"profiles": {}}
    if not isinstance(data.get("profiles"), dict):
        data["profiles"] = {}
    return data


def _declarative_files(directory: str) -> list[str]:
    try:
        names = sorted(os.listdir(directory))
    except (FileNotFoundError, NotADirectoryError):
        return []
    # Kubernetes volumes keep the data in ..data/ and link the files: skip dot entries
    return [os.path.join(directory, n) for n in names if n.endswith(".json") and not n.startswith(".")]


def load_declarative(directory: str) -> tuple[dict[str, Any], list[dict[str, str]]]:
    """{profile: {"description", "vars", "mcp", "files": {"vars": {k: file}, "mcp": {k: file}}}}, errors.

    A broken file or entry is reported and skipped; the rest still loads.
    """
    profiles: dict[str, Any] = {}
    errors: list[dict[str, str]] = []
    try:
        files = _declarative_files(directory)
    except OSError as exc:
        return {}, [{"file": directory, "error": str(exc)}]
    for path in files:
        base = os.path.basename(path)
        try:
            with open(path, encoding="utf-8") as handle:
                data = json.load(handle)
        except (OSError, ValueError) as exc:
            errors.append({"file": base, "error": f"cannot read: {exc}"})
            continue
        if not isinstance(data, dict):
            errors.append({"file": base, "error": "not a JSON object"})
            continue
        if isinstance(data.get("profiles"), dict):
            items = list(data["profiles"].items())
        else:
            items = [(base.split(".", 1)[0], data)]
        for name, doc in items:
            if not isinstance(name, str) or not PROFILE_NAME.match(name):
                errors.append({"file": base, "error": f"invalid profile name {name!r}"})
                continue
            if not isinstance(doc, dict):
                errors.append({"file": base, "error": f"profile {name}: not an object"})
                continue
            unknown = sorted(set(doc) - {"description", "vars", "mcp", "mcpServers", "skillsets"})
            if unknown:
                errors.append({"file": base, "error": f"profile {name}: unknown key {', '.join(unknown)} (ignored)"})
            entry = profiles.setdefault(name, {"description": "", "vars": {}, "mcp": {}, "skillsets": [], "files": {"vars": {}, "mcp": {}}})
            entry.setdefault("source_files", [])
            if base not in entry["source_files"]:
                entry["source_files"].append(base)
            if isinstance(doc.get("description"), str) and doc["description"].strip():
                entry["description"] = doc["description"].strip()[:MAX_DESCRIPTION]
            variables = doc.get("vars", {})
            if not isinstance(variables, dict):
                errors.append({"file": base, "error": f"profile {name}: vars must be an object"})
                variables = {}
            for var, value in variables.items():
                try:
                    check_var(var, value)
                except ProfileError as exc:
                    errors.append({"file": base, "error": f"profile {name}: {exc} (skipped)"})
                    continue
                entry["vars"][var] = value
                entry["files"]["vars"][var] = base
            skillsets = doc.get("skillsets", [])
            if not isinstance(skillsets, list):
                errors.append({"file": base, "error": f"profile {name}: skillsets must be a list"})
            else:
                for set_name in clean_skillsets(skillsets):
                    if set_name not in entry["skillsets"]:
                        entry["skillsets"].append(set_name)
            servers = doc.get("mcp", doc.get("mcpServers", {}))
            try:
                servers = server_map(servers)
            except ProfileError as exc:
                errors.append({"file": base, "error": f"profile {name}: {exc}"})
                servers = {}
            for server, cfg in servers.items():
                try:
                    entry["mcp"][server] = clean_server(server, cfg)
                except ProfileError as exc:
                    errors.append({"file": base, "error": f"profile {name}: {exc} (skipped)"})
                    continue
                entry["files"]["mcp"][server] = base
    return profiles, errors


def merge(ui: dict[str, Any], declarative: dict[str, Any]) -> dict[str, Any]:
    """Entry-by-entry merge; the declarative entry wins. Per profile:

    {"description", "vars", "mcp", "origin": {"vars": {k: "ui"|file}, "mcp": {...}},
     "shadowed": {"vars": [...], "mcp": [...]}, "ui": bool, "declarative": bool, "files": [...]}
    """
    out: dict[str, Any] = {}
    for name in sorted(set(ui) | set(declarative), key=str.lower):
        mine = ui.get(name) if isinstance(ui.get(name), dict) else None
        decl = declarative.get(name)
        entry: dict[str, Any] = {
            "description": "",
            "vars": {},
            "mcp": {},
            "skillsets": [],
            "origin": {"vars": {}, "mcp": {}},
            "shadowed": {"vars": [], "mcp": []},
            "ui": mine is not None,
            "declarative": decl is not None,
            "files": list(decl.get("source_files", [])) if decl else [],
            "updated_at": mine.get("updated_at") if mine else None,
        }
        for kind in ("vars", "mcp"):
            own = mine.get(kind) if mine and isinstance(mine.get(kind), dict) else {}
            for key, value in own.items():
                entry[kind][key] = value
                entry["origin"][kind][key] = UI
            if decl:
                for key, value in decl[kind].items():
                    if key in own:
                        entry["shadowed"][kind].append(key)
                    entry[kind][key] = value
                    entry["origin"][kind][key] = decl["files"][kind].get(key, "declarative")
        for source in ([mine] if mine else []) + ([decl] if decl else []):
            for set_name in clean_skillsets(source.get("skillsets", [])):
                if set_name not in entry["skillsets"]:
                    entry["skillsets"].append(set_name)
        entry["description"] = (decl or {}).get("description") or (str(mine.get("description") or "") if mine else "")
        out[name] = entry
    return out


# --- placeholders ----------------------------------------------------------------------------


def expand(value: Any, env: dict[str, str], unresolved: set[str]) -> Any:
    """${VAR} / ${VAR:-default} in every string of value (recursively); unknown VAR -> "" and noted."""
    if isinstance(value, str):

        def sub(match: re.Match[str]) -> str:
            var, default = match.group(1), match.group(2)
            if var in env and env[var] != "":
                return env[var]
            if default is not None:
                return default
            if var not in env:
                unresolved.add(var)
            return ""

        return PLACEHOLDER.sub(sub, value)
    if isinstance(value, list):
        return [expand(item, env, unresolved) for item in value]
    if isinstance(value, dict):
        return {key: expand(item, env, unresolved) for key, item in value.items()}
    return value


# --- per-harness translation -----------------------------------------------------------------


def _deep_merge(base: dict[str, Any], extra: dict[str, Any]) -> dict[str, Any]:
    out = dict(base)
    for key, value in extra.items():
        if isinstance(value, dict) and isinstance(out.get(key), dict):
            out[key] = _deep_merge(out[key], value)
        elif value is None:
            out.pop(key, None)
        else:
            out[key] = value
    return out


def for_harness(cfg: dict[str, Any], harness: str) -> tuple[dict[str, Any] | None, str, list[str]]:
    """A normalized server -> (the harness's entry or None, why it was skipped, ignored fields)."""
    if cfg.get("harnesses") and harness not in cfg["harnesses"]:
        return None, "", []  # not meant for this harness: no warning
    if cfg.get("enabled") is False:
        return None, "", []
    kind = cfg["type"]
    oauth = cfg.get("oauth") or {}
    ignored: list[str] = []
    out: dict[str, Any]
    if harness == "claude":
        if kind == "stdio":
            out = {"type": "stdio", "command": cfg["command"], "args": cfg.get("args", []), "env": cfg.get("env", {})}
            if "cwd" in cfg:
                ignored.append("cwd")
        else:
            out = {"type": kind, "url": cfg["url"]}
            if cfg.get("headers"):
                out["headers"] = cfg["headers"]
            claude_oauth = {k: oauth[k] for k in ("clientId", "callbackPort") if k in oauth}
            if claude_oauth:
                out["oauth"] = claude_oauth
            ignored += [f"oauth.{k}" for k in ("clientSecret", "scope") if k in oauth]
        if "timeout" in cfg:
            ignored.append("timeout")
    elif harness == "codex":
        if kind == "sse":
            return None, "Codex supports stdio and streamable HTTP servers, not SSE", []
        if kind == "stdio":
            out = {"command": cfg["command"], "args": cfg.get("args", [])}
            if cfg.get("env"):
                out["env"] = cfg["env"]
            if "cwd" in cfg:
                out["cwd"] = cfg["cwd"]
        else:
            out = {"url": cfg["url"]}
            if cfg.get("headers"):
                out["http_headers"] = cfg["headers"]
            if "scope" in oauth:
                out["scopes"] = oauth["scope"].split()
            ignored += [f"oauth.{k}" for k in ("clientId", "clientSecret", "callbackPort") if k in oauth]
        if "timeout" in cfg:
            out["tool_timeout_sec"] = cfg["timeout"]
    elif harness == "opencode":
        if kind == "stdio":
            out = {"type": "local", "command": [cfg["command"], *cfg.get("args", [])], "enabled": True}
            if cfg.get("env"):
                out["environment"] = cfg["env"]
            if "cwd" in cfg:
                ignored.append("cwd")
        else:
            out = {"type": "remote", "url": cfg["url"], "enabled": True}
            if cfg.get("headers"):
                out["headers"] = cfg["headers"]
            opencode_oauth = {k: oauth[k] for k in ("clientId", "clientSecret", "scope") if k in oauth}
            if opencode_oauth:
                out["oauth"] = opencode_oauth
            if "callbackPort" in oauth:
                ignored.append("oauth.callbackPort")
        if "timeout" in cfg:
            out["timeout"] = int(cfg["timeout"] * 1000)
    elif harness == "pi":
        if kind == "sse":
            return None, "Pi supports stdio and streamable HTTP servers, not SSE", []
        if kind == "stdio":
            out = {"command": cfg["command"], "args": cfg.get("args", [])}
            for key in ("env", "cwd"):
                if key in cfg:
                    out[key] = cfg[key]
        else:
            out = {"url": cfg["url"]}
            if cfg.get("headers"):
                out["headers"] = cfg["headers"]
            if oauth:
                out["oauth"] = dict(oauth)
        for key in ("timeout", "description"):
            if key in cfg:
                out[key] = cfg[key]
    else:
        return None, f"{harness} gets no MCP servers from profiles (not supported yet)", []
    override = (cfg.get("overrides") or {}).get(harness)
    if override:
        out = _deep_merge(out, override)
    return out, "", ignored


# --- TOML (Codex) ----------------------------------------------------------------------------

BARE_KEY = re.compile(r"^[A-Za-z0-9_-]+$")


def toml_key(key: str) -> str:
    return key if BARE_KEY.match(key) else json.dumps(key, ensure_ascii=False)


def toml_value(value: Any) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return repr(value)
    if isinstance(value, str):
        # a JSON string is a TOML basic string (without ensure_ascii: no surrogate pair escapes)
        return json.dumps(value, ensure_ascii=False)
    if isinstance(value, list):
        return "[" + ", ".join(toml_value(v) for v in value) + "]"
    if isinstance(value, dict):
        return "{ " + ", ".join(f"{toml_key(k)} = {toml_value(v)}" for k, v in value.items()) + " }"
    raise ProfileError(f"cannot write {type(value).__name__} as TOML")


def toml_table(header: str, values: dict[str, Any]) -> str:
    lines = [f"[{header}]"]
    lines += [f"{toml_key(k)} = {toml_value(v)}" for k, v in values.items() if v is not None]
    return "\n".join(lines) + "\n"
