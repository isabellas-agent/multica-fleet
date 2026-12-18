//! Agent env profiles: loading, validation, merging and per-CLI MCP translation.
//!
//! Rust port of the machine image's `agent_profiles.py` (HOME-51). Profiles come from the web UI's
//! file and the declarative directory (`$AGENT_PROFILES_DIR/*.json`), are merged entry by entry
//! (declarative wins), and their MCP servers are translated for Claude, Codex, OpenCode and Pi.
//! Shared by `fleet-agent env-profile` and `fleet-agent profiles-summary`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

pub type ProfileMap = Map<String, Value>;
pub type EnvMap = BTreeMap<String, String>;

pub const DEFAULT_DIR: &str = "/etc/multica-agent-runtime/profiles";
pub const MAX_VARS: usize = 200;
pub const MAX_SERVERS: usize = 50;
pub const MAX_VALUE: usize = 32 * 1024;
pub const MAX_DESCRIPTION: usize = 500;
pub const UI: &str = "ui";
pub const HARNESSES: [&str; 5] = ["claude", "codex", "opencode", "pi", "omp"];
const SERVER_KEYS: [&str; 13] = [
    "type",
    "command",
    "args",
    "env",
    "cwd",
    "url",
    "headers",
    "oauth",
    "timeout",
    "description",
    "enabled",
    "harnesses",
    "overrides",
];
const OAUTH_KEYS: [&str; 4] = ["clientId", "clientSecret", "callbackPort", "scope"];

static SKILL_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}$").unwrap());
static PROFILE_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]{1,64}$").unwrap());
static VAR_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,127}$").unwrap());
static RESERVED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(MULTICA_.*|AGENT_ENV_PROFILE.*|AGENT_PROFILES_DIR|ENV_PROFILE_NEXT_.*|AGENT_SANDBOX_.*|COLD_RESUME_.*|HANDOFF_.*|WEBUI_AUTH.*|HOME|PATH|PWD|OLDPWD|SHLVL|_|LD_PRELOAD|LD_AUDIT)$",
    )
    .unwrap()
});
static SERVER_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap());
static AGENT_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,128}$").unwrap());
static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-([^}]*))?\}").unwrap());
static BARE_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+$").unwrap());

pub fn profile_name_ok(name: &str) -> bool {
    PROFILE_NAME.is_match(name)
}
pub fn skill_name_ok(name: &str) -> bool {
    SKILL_NAME.is_match(name)
}
pub fn var_name_ok(name: &str) -> bool {
    VAR_NAME.is_match(name)
}
pub fn reserved_name(name: &str) -> bool {
    RESERVED.is_match(name)
}
pub fn clean_skillsets(raw: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(items) = raw.as_array() {
        for name in items {
            if let Some(s) = name.as_str()
                && SKILL_NAME.is_match(s)
                && !out.iter().any(|x| x == s)
            {
                out.push(s.to_string());
            }
        }
    }
    out
}

pub fn as_obj(v: &Value) -> Option<&ProfileMap> {
    v.as_object()
}

fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

// --- validation -------------------------------------------------------------------------------

pub fn check_var(name: &str, value: &Value) -> Result<(), String> {
    if !VAR_NAME.is_match(name) {
        return Err(format!(
            "invalid variable name {name:?}: letters, digits and _, not starting with a digit"
        ));
    }
    if RESERVED.is_match(name) {
        return Err(format!(
            "{name} cannot be set by a profile (reserved for the daemon, the sandbox or the web UI)"
        ));
    }
    let Some(value) = value.as_str() else {
        return Err(format!("{name}: the value must be a string"));
    };
    if value.contains('\0') {
        return Err(format!("{name}: NUL characters are not allowed"));
    }
    if value.chars().count() > MAX_VALUE {
        return Err(format!(
            "{name}: the value is longer than {MAX_VALUE} characters"
        ));
    }
    Ok(())
}

fn str_map(server: &str, field: &str, raw: &Value) -> Result<ProfileMap, String> {
    let Some(map) = raw.as_object() else {
        return Err(format!(
            "MCP server {server}: {field} must be an object of strings"
        ));
    };
    let mut out = Map::new();
    for (key, value) in map {
        let Some(value) = value.as_str() else {
            return Err(format!(
                "MCP server {server}: {field}.{key} must be a string"
            ));
        };
        if key.is_empty() || key.contains('\0') || value.contains('\0') {
            return Err(format!(
                "MCP server {server}: {field}.{key} must be a string"
            ));
        }
        out.insert(key.clone(), Value::String(value.to_string()));
    }
    Ok(out)
}

pub fn clean_server(name: &str, raw: &Value) -> Result<Value, String> {
    if !SERVER_NAME.is_match(name) {
        return Err(format!(
            "MCP server name {name:?}: 1-64 characters of A-Z a-z 0-9 _ -"
        ));
    }
    let Some(raw_obj) = raw.as_object() else {
        return Err(format!("MCP server {name}: must be an object"));
    };
    let mut unknown: Vec<&str> = raw_obj
        .keys()
        .map(String::as_str)
        .filter(|k| !SERVER_KEYS.contains(k))
        .collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return Err(format!(
            "MCP server {name}: unknown field {} (harness-specific fields go into overrides.<harness>)",
            unknown.join(", ")
        ));
    }
    let mut out = Map::new();
    let mut kind = match raw_obj.get("type") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(format!(
                "MCP server {name}: type must be stdio, http or sse (or give command or url)"
            ));
        }
    };
    if kind.as_deref() == Some("streamable-http") {
        kind = Some("http".into());
    }
    if kind.is_none() {
        kind = Some(
            if raw_obj.contains_key("command") {
                "stdio"
            } else if raw_obj.contains_key("url") {
                "http"
            } else {
                ""
            }
            .into(),
        );
    }
    let kind = kind.unwrap_or_default();
    if !matches!(kind.as_str(), "stdio" | "http" | "sse") {
        return Err(format!(
            "MCP server {name}: type must be stdio, http or sse (or give command or url)"
        ));
    }
    out.insert("type".into(), Value::String(kind.clone()));
    if kind == "stdio" {
        let command = raw_obj.get("command").and_then(Value::as_str);
        match command {
            Some(c) if !c.trim().is_empty() => {
                out.insert("command".into(), Value::String(c.to_string()));
            }
            _ => {
                return Err(format!("MCP server {name}: a stdio server needs a command"));
            }
        }
        let args = match raw_obj.get("args") {
            None => Vec::new(),
            Some(Value::Array(a)) => {
                let mut list = Vec::with_capacity(a.len());
                for item in a {
                    let Some(s) = item.as_str() else {
                        return Err(format!("MCP server {name}: args must be a list of strings"));
                    };
                    list.push(Value::String(s.to_string()));
                }
                list
            }
            _ => {
                return Err(format!("MCP server {name}: args must be a list of strings"));
            }
        };
        out.insert("args".into(), Value::Array(args));
        if let Some(env) = raw_obj.get("env") {
            out.insert("env".into(), Value::Object(str_map(name, "env", env)?));
        }
        if let Some(cwd) = raw_obj.get("cwd") {
            let Some(s) = cwd.as_str() else {
                return Err(format!("MCP server {name}: cwd must be a string"));
            };
            out.insert("cwd".into(), Value::String(s.to_string()));
        }
        for field in ["url", "headers", "oauth"] {
            if raw_obj.contains_key(field) {
                return Err(format!(
                    "MCP server {name}: {field} is for http/sse servers, not stdio"
                ));
            }
        }
    } else {
        let url = raw_obj.get("url").and_then(Value::as_str);
        let ok = url.is_some_and(|u| {
            u.starts_with("http://") || u.starts_with("https://") || u.starts_with("${")
        });
        if !ok {
            return Err(format!(
                "MCP server {name}: an {kind} server needs an http(s) url"
            ));
        }
        out.insert("url".into(), Value::String(url.unwrap().to_string()));
        if let Some(headers) = raw_obj.get("headers") {
            out.insert(
                "headers".into(),
                Value::Object(str_map(name, "headers", headers)?),
            );
        }
        if let Some(oauth) = raw_obj.get("oauth") {
            let Some(oauth_obj) = oauth.as_object() else {
                return Err(format!(
                    "MCP server {name}: oauth takes {}",
                    OAUTH_KEYS.join(", ")
                ));
            };
            if let Some(bad) = oauth_obj.keys().find(|k| !OAUTH_KEYS.contains(&k.as_str())) {
                let _ = bad;
                return Err(format!(
                    "MCP server {name}: oauth takes {}",
                    OAUTH_KEYS.join(", ")
                ));
            }
            for key in ["clientId", "clientSecret", "scope"] {
                if let Some(v) = oauth_obj.get(key)
                    && !v.is_string()
                {
                    return Err(format!("MCP server {name}: oauth.{key} must be a string"));
                }
            }
            if let Some(port) = oauth_obj.get("callbackPort") {
                let ok = port.as_i64().is_some_and(|p| (1..=65535).contains(&p)) && port.is_i64();
                if !ok {
                    return Err(format!(
                        "MCP server {name}: oauth.callbackPort must be a port number"
                    ));
                }
            }
            out.insert("oauth".into(), Value::Object(oauth_obj.clone()));
        }
        for field in ["command", "args", "env", "cwd"] {
            if raw_obj.contains_key(field) {
                return Err(format!(
                    "MCP server {name}: {field} is for stdio servers, not {kind}"
                ));
            }
        }
    }
    if let Some(timeout) = raw_obj.get("timeout") {
        let ok = !timeout.is_boolean() && timeout.as_f64().is_some_and(|t| t > 0.0 && t <= 3600.0);
        if !ok {
            return Err(format!("MCP server {name}: timeout is in seconds, 1-3600"));
        }
        out.insert("timeout".into(), timeout.clone());
    }
    if let Some(description) = raw_obj.get("description") {
        let Some(s) = description.as_str() else {
            return Err(format!(
                "MCP server {name}: description must be a string of at most {MAX_DESCRIPTION} characters"
            ));
        };
        if s.chars().count() > MAX_DESCRIPTION {
            return Err(format!(
                "MCP server {name}: description must be a string of at most {MAX_DESCRIPTION} characters"
            ));
        }
        out.insert("description".into(), Value::String(s.to_string()));
    }
    if let Some(enabled) = raw_obj.get("enabled") {
        let Some(b) = enabled.as_bool() else {
            return Err(format!("MCP server {name}: enabled must be true or false"));
        };
        out.insert("enabled".into(), Value::Bool(b));
    }
    if let Some(harnesses) = raw_obj.get("harnesses") {
        let Some(arr) = harnesses.as_array() else {
            return Err(format!(
                "MCP server {name}: harnesses must be a non-empty list of {}",
                HARNESSES.join(", ")
            ));
        };
        if arr.is_empty()
            || arr
                .iter()
                .any(|h| !h.as_str().is_some_and(|s| HARNESSES.contains(&s)))
        {
            return Err(format!(
                "MCP server {name}: harnesses must be a non-empty list of {}",
                HARNESSES.join(", ")
            ));
        }
        let mut list: Vec<Value> = Vec::new();
        for h in arr {
            let s = h.as_str().unwrap();
            if !list.iter().any(|v| v.as_str() == Some(s)) {
                list.push(Value::String(s.to_string()));
            }
        }
        out.insert("harnesses".into(), Value::Array(list));
    }
    if let Some(overrides) = raw_obj.get("overrides") {
        let Some(obj) = overrides.as_object() else {
            return Err(format!(
                "MCP server {name}: overrides must map {} to objects",
                HARNESSES.join(", ")
            ));
        };
        if obj
            .iter()
            .any(|(h, v)| !HARNESSES.contains(&h.as_str()) || !v.is_object())
        {
            return Err(format!(
                "MCP server {name}: overrides must map {} to objects",
                HARNESSES.join(", ")
            ));
        }
        out.insert("overrides".into(), Value::Object(obj.clone()));
    }
    if serde_json::to_string(&Value::Object(out.clone()))
        .map(|s| s.chars().count() > MAX_VALUE)
        .unwrap_or(false)
    {
        return Err(format!(
            "MCP server {name}: longer than {MAX_VALUE} characters"
        ));
    }
    Ok(Value::Object(out))
}

pub fn server_map(raw: &Value) -> Result<ProfileMap, String> {
    let raw = if let Some(obj) = raw.as_object()
        && obj.len() == 1
        && let Some(inner) = obj.get("mcpServers")
    {
        inner
    } else {
        raw
    };
    let Some(obj) = raw.as_object() else {
        return Err("mcp must be an object of servers".into());
    };
    if obj.len() > MAX_SERVERS {
        return Err(format!("at most {MAX_SERVERS} MCP servers per profile"));
    }
    Ok(obj.clone())
}

// --- loading ---------------------------------------------------------------------------------

pub fn declarative_dir(env: &EnvMap) -> String {
    env.get("AGENT_PROFILES_DIR")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| DEFAULT_DIR.into())
}

pub fn clean_agent_skillsets(raw: &Value) -> Vec<String> {
    // compatibility alias used by the env-profile shim
    clean_skillsets(raw)
}

pub fn agent_skillsets(agent_id: &str, directory: &str) -> Result<Vec<String>, String> {
    if agent_id.is_empty() || !AGENT_ID.is_match(agent_id) {
        return Ok(Vec::new());
    }
    let path = std::path::Path::new(directory).join("agents.map");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let Some(entry) = data.as_object().and_then(|o| o.get(agent_id)) else {
        return Ok(Vec::new());
    };
    let Some(entry) = entry.as_object() else {
        return Ok(Vec::new());
    };
    let Some(sets) = entry.get("skillsets").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    Ok(sets
        .iter()
        .filter_map(|v| v.as_str())
        .filter(|s| SKILL_NAME.is_match(s))
        .map(String::from)
        .collect())
}

/// Dedicated per-agent direct-handoff threshold (tokens) from the agents map.
pub fn agent_handoff_direct_max_tokens(
    agent_id: &str,
    directory: &str,
) -> Result<Option<u64>, String> {
    if agent_id.is_empty() || !AGENT_ID.is_match(agent_id) {
        return Ok(None);
    }
    let path = std::path::Path::new(directory).join("agents.map");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok(data
        .as_object()
        .and_then(|o| o.get(agent_id))
        .and_then(|e| e.get("handoffDirectMaxTokens"))
        .and_then(Value::as_u64)
        .filter(|n| *n > 0))
}

pub fn agent_chain(agent_id: &str, directory: &str) -> Result<Vec<String>, String> {
    if agent_id.is_empty() || !AGENT_ID.is_match(agent_id) {
        return Ok(Vec::new());
    }
    let path = std::path::Path::new(directory).join("agents.map");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let Some(entry) = data.as_object().and_then(|o| o.get(agent_id)) else {
        return Ok(Vec::new());
    };
    let Some(entry) = entry.as_object() else {
        return Ok(Vec::new());
    };
    let mut out: Vec<String> = Vec::new();
    if let Some(shared) = entry.get("shared").and_then(Value::as_str) {
        let name = format!("shared_{}", shared.trim());
        if PROFILE_NAME.is_match(&name) {
            out.push(name);
        }
    }
    if let Some(sub) = entry.get("subscription").and_then(Value::as_str)
        && !sub.trim().is_empty()
    {
        out.push(format!("sub_{}", sub.trim()));
    }
    if let Some(profiles) = entry.get("profiles").and_then(Value::as_array) {
        for p in profiles {
            if let Some(s) = p.as_str() {
                let s = s.trim();
                if !s.is_empty() && !out.iter().any(|x| x == s) {
                    out.push(s.to_string());
                }
            }
        }
    }
    // dedupe again in case subscription/shared names collide
    let mut dedup = Vec::new();
    for name in out {
        if !dedup.contains(&name) {
            dedup.push(name);
        }
    }
    Ok(dedup)
}

pub fn load_ui(path: &str) -> Result<ProfileMap, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut m = Map::new();
            m.insert("profiles".into(), Value::Object(Map::new()));
            return Ok(m);
        }
        Err(e) => return Err(e.to_string()),
    };
    let mut data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if let Some(obj) = data.as_object_mut() {
        if !obj.get("profiles").is_some_and(Value::is_object) {
            obj.insert("profiles".into(), Value::Object(Map::new()));
        }
        Ok(obj.clone())
    } else {
        let mut m = Map::new();
        m.insert("profiles".into(), Value::Object(Map::new()));
        Ok(m)
    }
}

fn declarative_files(directory: &str) -> std::io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(directory) {
        Ok(e) => e,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(e) => return Err(e),
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") && !name.starts_with('.') {
            names.push(name);
        }
    }
    names.sort();
    Ok(names
        .into_iter()
        .map(|n| {
            std::path::Path::new(directory)
                .join(n)
                .to_string_lossy()
                .into_owned()
        })
        .collect())
}

#[derive(Clone, Debug)]
pub struct LoadError {
    pub file: String,
    pub error: String,
}

fn new_decl_entry() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("description".into(), Value::String(String::new()));
    m.insert("vars".into(), Value::Object(Map::new()));
    m.insert("mcp".into(), Value::Object(Map::new()));
    m.insert("skillsets".into(), Value::Array(Vec::new()));
    m.insert("files".into(), json!({"vars": {}, "mcp": {}}));
    m.insert("source_files".into(), Value::Array(Vec::new()));
    m
}

pub fn load_declarative(directory: &str) -> (ProfileMap, Vec<LoadError>) {
    let mut profiles = Map::new();
    let mut errors = Vec::new();
    let files = match declarative_files(directory) {
        Ok(f) => f,
        Err(e) => {
            return (
                Map::new(),
                vec![LoadError {
                    file: directory.to_string(),
                    error: e.to_string(),
                }],
            );
        }
    };
    for path in files {
        let base = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                errors.push(LoadError {
                    file: base,
                    error: format!("cannot read: {e}"),
                });
                continue;
            }
        };
        let data: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                errors.push(LoadError {
                    file: base,
                    error: format!("cannot read: {e}"),
                });
                continue;
            }
        };
        let Some(data_obj) = data.as_object() else {
            errors.push(LoadError {
                file: base,
                error: "not a JSON object".into(),
            });
            continue;
        };
        let items: Vec<(String, Value)> =
            if let Some(p) = data_obj.get("profiles").and_then(Value::as_object) {
                p.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            } else {
                let name = base.split('.').next().unwrap_or("").to_string();
                vec![(name, data.clone())]
            };
        for (name, doc) in items {
            if !PROFILE_NAME.is_match(&name) {
                errors.push(LoadError {
                    file: base.clone(),
                    error: format!("invalid profile name {name:?}"),
                });
                continue;
            }
            let Some(doc_obj) = doc.as_object() else {
                errors.push(LoadError {
                    file: base.clone(),
                    error: format!("profile {name}: not an object"),
                });
                continue;
            };
            let mut unknown: Vec<&str> = doc_obj
                .keys()
                .map(String::as_str)
                .filter(|k| !["description", "vars", "mcp", "mcpServers", "skillsets"].contains(k))
                .collect();
            unknown.sort_unstable();
            if !unknown.is_empty() {
                errors.push(LoadError {
                    file: base.clone(),
                    error: format!(
                        "profile {name}: unknown key {} (ignored)",
                        unknown.join(", ")
                    ),
                });
            }
            if !profiles.contains_key(&name) {
                profiles.insert(name.clone(), Value::Object(new_decl_entry()));
            }
            let entry = profiles.get_mut(&name).unwrap().as_object_mut().unwrap();
            // source_files
            let source_files = entry
                .entry("source_files")
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(arr) = source_files.as_array_mut()
                && !arr.iter().any(|v| v.as_str() == Some(base.as_str()))
            {
                arr.push(Value::String(base.clone()));
            }
            if let Some(desc) = doc_obj.get("description").and_then(Value::as_str) {
                let desc = desc.trim();
                if !desc.is_empty() {
                    let short: String = desc.chars().take(MAX_DESCRIPTION).collect();
                    entry.insert("description".into(), Value::String(short));
                }
            }
            let empty_map = Map::new();
            let variables = match doc_obj.get("vars") {
                None => &empty_map,
                Some(Value::Object(m)) => m,
                Some(_) => {
                    errors.push(LoadError {
                        file: base.clone(),
                        error: format!("profile {name}: vars must be an object"),
                    });
                    &empty_map
                }
            };
            for (var, value) in variables {
                if let Err(e) = check_var(var, value) {
                    errors.push(LoadError {
                        file: base.clone(),
                        error: format!("profile {name}: {e} (skipped)"),
                    });
                    continue;
                }
                entry
                    .get_mut("vars")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(var.clone(), value.clone());
                entry
                    .get_mut("files")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .get_mut("vars")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(var.clone(), Value::String(base.clone()));
            }
            match doc_obj.get("skillsets") {
                None => {}
                Some(Value::Array(_)) => {
                    let sets = clean_skillsets(doc_obj.get("skillsets").unwrap());
                    let entry_sets = entry.get_mut("skillsets").unwrap().as_array_mut().unwrap();
                    for s in sets {
                        if !entry_sets.iter().any(|v| v.as_str() == Some(s.as_str())) {
                            entry_sets.push(Value::String(s));
                        }
                    }
                }
                Some(_) => errors.push(LoadError {
                    file: base.clone(),
                    error: format!("profile {name}: skillsets must be a list"),
                }),
            }
            let raw_servers = doc_obj
                .get("mcp")
                .or_else(|| doc_obj.get("mcpServers"))
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            let servers = match server_map(&raw_servers) {
                Ok(s) => s,
                Err(e) => {
                    errors.push(LoadError {
                        file: base.clone(),
                        error: format!("profile {name}: {e}"),
                    });
                    Map::new()
                }
            };
            for (server, cfg) in servers {
                match clean_server(&server, &cfg) {
                    Ok(cleaned) => {
                        entry
                            .get_mut("mcp")
                            .unwrap()
                            .as_object_mut()
                            .unwrap()
                            .insert(server.clone(), cleaned);
                        entry
                            .get_mut("files")
                            .unwrap()
                            .as_object_mut()
                            .unwrap()
                            .get_mut("mcp")
                            .unwrap()
                            .as_object_mut()
                            .unwrap()
                            .insert(server, Value::String(base.clone()));
                    }
                    Err(e) => errors.push(LoadError {
                        file: base.clone(),
                        error: format!("profile {name}: {e} (skipped)"),
                    }),
                }
            }
        }
    }
    (profiles, errors)
}

pub fn merge(ui: &ProfileMap, declarative: &ProfileMap) -> ProfileMap {
    let mut names: Vec<String> = ui.keys().chain(declarative.keys()).cloned().collect();
    names.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    names.dedup();
    let mut out = Map::new();
    for name in names {
        let mine = ui.get(&name).and_then(Value::as_object);
        let decl = declarative.get(&name).and_then(Value::as_object);
        let mut entry = Map::new();
        entry.insert("description".into(), Value::String(String::new()));
        entry.insert("vars".into(), Value::Object(Map::new()));
        entry.insert("mcp".into(), Value::Object(Map::new()));
        entry.insert("skillsets".into(), Value::Array(Vec::new()));
        entry.insert("origin".into(), json!({"vars": {}, "mcp": {}}));
        entry.insert("shadowed".into(), json!({"vars": [], "mcp": []}));
        entry.insert("ui".into(), Value::Bool(mine.is_some()));
        entry.insert("declarative".into(), Value::Bool(decl.is_some()));
        entry.insert(
            "files".into(),
            decl.and_then(|d| d.get("source_files"))
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
        );
        entry.insert(
            "updated_at".into(),
            mine.and_then(|m| m.get("updated_at"))
                .cloned()
                .unwrap_or(Value::Null),
        );
        for kind in ["vars", "mcp"] {
            let empty = Map::new();
            let own = mine
                .and_then(|m| m.get(kind))
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            let mut kind_map = Map::new();
            let mut origin_map = Map::new();
            let mut shadowed: Vec<Value> = Vec::new();
            for (key, value) in own {
                kind_map.insert(key.clone(), value.clone());
                origin_map.insert(key.clone(), Value::String(UI.into()));
            }
            if let Some(d) = decl
                && let Some(decl_map) = d.get(kind).and_then(Value::as_object)
            {
                let files_kind = d
                    .get("files")
                    .and_then(Value::as_object)
                    .and_then(|f| f.get(kind))
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (key, value) in decl_map {
                    if own.contains_key(key) {
                        shadowed.push(Value::String(key.clone()));
                    }
                    kind_map.insert(key.clone(), value.clone());
                    let origin = files_kind
                        .get(key)
                        .and_then(Value::as_str)
                        .unwrap_or("declarative")
                        .to_string();
                    origin_map.insert(key.clone(), Value::String(origin));
                }
            }
            entry.insert(kind.into(), Value::Object(kind_map));
            entry
                .get_mut("origin")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(kind.into(), Value::Object(origin_map));
            entry
                .get_mut("shadowed")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(kind.into(), Value::Array(shadowed));
        }
        let sets_entry = entry.get_mut("skillsets").unwrap().as_array_mut().unwrap();
        for source in [mine, decl].into_iter().flatten() {
            let sets =
                clean_skillsets(source.get("skillsets").unwrap_or(&Value::Array(Vec::new())));
            for s in sets {
                if !sets_entry.iter().any(|v| v.as_str() == Some(s.as_str())) {
                    sets_entry.push(Value::String(s));
                }
            }
        }
        let description = decl
            .and_then(|d| d.get("description"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                mine.map(|m| {
                    m.get("description")
                        .map(py_str)
                        .filter(|s| s != "None")
                        .unwrap_or_default()
                })
            })
            .unwrap_or_default();
        entry.insert("description".into(), Value::String(description));
        out.insert(name, Value::Object(entry));
    }
    out
}

// --- placeholders ----------------------------------------------------------------------------

pub fn expand(
    value: &Value,
    env: &EnvMap,
    unresolved: &mut std::collections::HashSet<String>,
) -> Value {
    match value {
        Value::String(s) => {
            let mut out = String::with_capacity(s.len());
            let mut last = 0;
            for cap in PLACEHOLDER.captures_iter(s) {
                let m = cap.get(0).unwrap();
                out.push_str(&s[last..m.start()]);
                let var = cap.get(1).unwrap().as_str();
                if let Some(val) = env.get(var).filter(|v| !v.is_empty()) {
                    out.push_str(val);
                } else if let Some(default) = cap.get(2) {
                    out.push_str(default.as_str());
                } else {
                    if !env.contains_key(var) {
                        unresolved.insert(var.to_string());
                    }
                }
                last = m.end();
            }
            out.push_str(&s[last..]);
            Value::String(out)
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| expand(v, env, unresolved)).collect())
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(k.clone(), expand(v, env, unresolved));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

// --- per-harness translation -----------------------------------------------------------------

fn deep_merge(base: &ProfileMap, extra: &ProfileMap) -> ProfileMap {
    let mut out = base.clone();
    for (key, value) in extra {
        if let Some(Value::Object(base_obj)) = out.get(key)
            && let Some(extra_obj) = value.as_object()
        {
            let merged = deep_merge(base_obj, extra_obj);
            out.insert(key.clone(), Value::Object(merged));
        } else if value.is_null() {
            out.remove(key);
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

/// A normalized server → (the harness's entry or None, why it was skipped, ignored fields).
pub fn for_harness(cfg: &ProfileMap, harness: &str) -> (Option<Value>, String, Vec<String>) {
    if let Some(harnesses) = cfg.get("harnesses").and_then(Value::as_array)
        && !harnesses.is_empty()
        && !harnesses.iter().any(|h| h.as_str() == Some(harness))
    {
        return (None, String::new(), Vec::new());
    }
    if cfg.get("enabled").and_then(Value::as_bool) == Some(false) {
        return (None, String::new(), Vec::new());
    }
    let kind = cfg.get("type").and_then(Value::as_str).unwrap_or("");
    let oauth = cfg
        .get("oauth")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut ignored = Vec::new();
    let mut out;
    if harness == "claude" {
        if kind == "stdio" {
            let mut m = Map::new();
            m.insert("type".into(), Value::String("stdio".into()));
            m.insert(
                "command".into(),
                cfg.get("command").cloned().unwrap_or(Value::Null),
            );
            m.insert(
                "args".into(),
                cfg.get("args")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            let env = if cfg.get("env").is_some_and(is_truthy) {
                cfg.get("env").unwrap().clone()
            } else {
                Value::Object(Map::new())
            };
            m.insert("env".into(), env);
            if cfg.contains_key("cwd") {
                ignored.push("cwd".into());
            }
            out = m;
        } else {
            let mut m = Map::new();
            m.insert("type".into(), Value::String(kind.into()));
            m.insert("url".into(), cfg.get("url").cloned().unwrap_or(Value::Null));
            if let Some(headers) = cfg.get("headers").filter(|v| is_truthy(v)) {
                m.insert("headers".into(), headers.clone());
            }
            let mut claude_oauth = Map::new();
            for k in ["clientId", "callbackPort"] {
                if let Some(v) = oauth.get(k) {
                    claude_oauth.insert(k.into(), v.clone());
                }
            }
            if !claude_oauth.is_empty() {
                m.insert("oauth".into(), Value::Object(claude_oauth));
            }
            for k in ["clientSecret", "scope"] {
                if oauth.contains_key(k) {
                    ignored.push(format!("oauth.{k}"));
                }
            }
            out = m;
        }
        if cfg.contains_key("timeout") {
            ignored.push("timeout".into());
        }
    } else if harness == "codex" {
        if kind == "sse" {
            return (
                None,
                "Codex supports stdio and streamable HTTP servers, not SSE".into(),
                Vec::new(),
            );
        }
        if kind == "stdio" {
            let mut m = Map::new();
            m.insert(
                "command".into(),
                cfg.get("command").cloned().unwrap_or(Value::Null),
            );
            m.insert(
                "args".into(),
                cfg.get("args")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            if let Some(env) = cfg.get("env").filter(|v| is_truthy(v)) {
                m.insert("env".into(), env.clone());
            }
            if let Some(cwd) = cfg.get("cwd") {
                m.insert("cwd".into(), cwd.clone());
            }
            out = m;
        } else {
            let mut m = Map::new();
            m.insert("url".into(), cfg.get("url").cloned().unwrap_or(Value::Null));
            if let Some(headers) = cfg.get("headers").filter(|v| is_truthy(v)) {
                m.insert("http_headers".into(), headers.clone());
            }
            if let Some(scope) = oauth.get("scope").and_then(Value::as_str) {
                let scopes: Vec<Value> = scope
                    .split_whitespace()
                    .map(|s| Value::String(s.to_string()))
                    .collect();
                m.insert("scopes".into(), Value::Array(scopes));
            }
            for k in ["clientId", "clientSecret", "callbackPort"] {
                if oauth.contains_key(k) {
                    ignored.push(format!("oauth.{k}"));
                }
            }
            out = m;
        }
        if let Some(timeout) = cfg.get("timeout") {
            out.insert("tool_timeout_sec".into(), timeout.clone());
        }
    } else if harness == "opencode" {
        if kind == "stdio" {
            let mut m = Map::new();
            m.insert("type".into(), Value::String("local".into()));
            let mut command = vec![cfg.get("command").cloned().unwrap_or(Value::Null)];
            if let Some(Value::Array(args)) = cfg.get("args") {
                command.extend(args.clone());
            }
            m.insert("command".into(), Value::Array(command));
            m.insert("enabled".into(), Value::Bool(true));
            if let Some(env) = cfg.get("env").filter(|v| is_truthy(v)) {
                m.insert("environment".into(), env.clone());
            }
            if cfg.contains_key("cwd") {
                ignored.push("cwd".into());
            }
            out = m;
        } else {
            let mut m = Map::new();
            m.insert("type".into(), Value::String("remote".into()));
            m.insert("url".into(), cfg.get("url").cloned().unwrap_or(Value::Null));
            m.insert("enabled".into(), Value::Bool(true));
            if let Some(headers) = cfg.get("headers").filter(|v| is_truthy(v)) {
                m.insert("headers".into(), headers.clone());
            }
            let mut oc_oauth = Map::new();
            for k in ["clientId", "clientSecret", "scope"] {
                if let Some(v) = oauth.get(k) {
                    oc_oauth.insert(k.into(), v.clone());
                }
            }
            if !oc_oauth.is_empty() {
                m.insert("oauth".into(), Value::Object(oc_oauth));
            }
            if oauth.contains_key("callbackPort") {
                ignored.push("oauth.callbackPort".into());
            }
            out = m;
        }
        if let Some(timeout) = cfg.get("timeout").and_then(Value::as_f64) {
            let ms = (timeout * 1000.0) as i64;
            out.insert("timeout".into(), Value::from(ms));
        }
    } else if harness == "pi" {
        if kind == "sse" {
            return (
                None,
                "Pi supports stdio and streamable HTTP servers, not SSE".into(),
                Vec::new(),
            );
        }
        if kind == "stdio" {
            let mut m = Map::new();
            m.insert(
                "command".into(),
                cfg.get("command").cloned().unwrap_or(Value::Null),
            );
            m.insert(
                "args".into(),
                cfg.get("args")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            for key in ["env", "cwd"] {
                if let Some(v) = cfg.get(key) {
                    m.insert(key.into(), v.clone());
                }
            }
            out = m;
        } else {
            let mut m = Map::new();
            m.insert("url".into(), cfg.get("url").cloned().unwrap_or(Value::Null));
            if let Some(headers) = cfg.get("headers").filter(|v| is_truthy(v)) {
                m.insert("headers".into(), headers.clone());
            }
            if !oauth.is_empty() {
                m.insert("oauth".into(), Value::Object(oauth.clone()));
            }
            out = m;
        }
        for key in ["timeout", "description"] {
            if let Some(v) = cfg.get(key) {
                out.insert(key.into(), v.clone());
            }
        }
    } else {
        return (
            None,
            format!("{harness} gets no MCP servers from profiles (not supported yet)"),
            Vec::new(),
        );
    }
    if let Some(override_map) = cfg
        .get("overrides")
        .and_then(Value::as_object)
        .and_then(|o| o.get(harness))
        .and_then(Value::as_object)
        && !override_map.is_empty()
    {
        out = deep_merge(&out, override_map);
    }
    (Some(Value::Object(out)), String::new(), ignored)
}

// --- TOML (Codex) ----------------------------------------------------------------------------

pub fn toml_key(key: &str) -> String {
    if BARE_KEY.is_match(key) {
        key.to_string()
    } else {
        serde_json::to_string(key).unwrap_or_else(|_| format!("{key:?}"))
    }
}

pub fn toml_value(value: &Value) -> Result<String, String> {
    match value {
        Value::Bool(b) => Ok(if *b { "true".into() } else { "false".into() }),
        Value::Number(n) => Ok(n.to_string()),
        Value::String(s) => Ok(serde_json::to_string(s).map_err(|e| e.to_string())?),
        Value::Array(a) => {
            let mut parts = Vec::new();
            for v in a {
                parts.push(toml_value(v)?);
            }
            Ok(format!("[{}]", parts.join(", ")))
        }
        Value::Object(o) => {
            let mut parts = Vec::new();
            for (k, v) in o {
                parts.push(format!("{} = {}", toml_key(k), toml_value(v)?));
            }
            Ok(format!("{{ {} }}", parts.join(", ")))
        }
        Value::Null => Err("cannot write NoneType as TOML".into()),
    }
}

pub fn toml_table(header: &str, values: &ProfileMap) -> Result<String, String> {
    let mut lines = vec![format!("[{header}]")];
    for (k, v) in values {
        if !v.is_null() {
            lines.push(format!("{} = {}", toml_key(k), toml_value(v)?));
        }
    }
    Ok(format!("{}\n", lines.join("\n")))
}

/// `fleet-agent profiles-summary <dir>`: lines for `runtime-doctor`.
pub fn profiles_summary(directory: &str) {
    let (profiles, errors) = load_declarative(directory);
    let names: Vec<String> = profiles
        .iter()
        .map(|(name, p)| {
            let vars = p["vars"].as_object().map_or(0, Map::len);
            let mcp = p["mcp"].as_object().map_or(0, Map::len);
            format!("{name} ({vars} vars, {mcp} MCP)")
        })
        .collect();
    println!(
        "[ok]   declarative profiles in {directory}: {}",
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    );
    for e in errors {
        println!("[--]   {}: {}", e.file, e.error);
    }
}
