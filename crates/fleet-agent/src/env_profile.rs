//! `fleet-agent env-profile <cli> [args...]`: applies the agent's env profiles to a CLI start.
//!
//! Rust port of the machine image's `agent-env-profile` (HOME-51). Loads the named profiles (or
//! the agent's chain from `agents.map`), applies variables, launches the subscription login-file
//! handling, installs skills and hands the task's MCP servers to the CLI, then execs the next
//! command in the shim chain (`ENV_PROFILE_NEXT_<CLI>`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::CString;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use crate::profiles::{self, EnvMap, ProfileMap};
use crate::sync::sha256_hex;

const SHIM_DIRS: [&str; 3] = [
    "/usr/local/lib/multica-agent-runtime/profile-bin",
    "/usr/local/lib/multica-agent-runtime/sandbox-bin",
    "/usr/local/lib/multica-agent-runtime/guard-bin",
];
const MAX_EVENTS_BYTES: usize = 512 * 1024;
const KEEP_EVENTS: usize = 500;
const BLOCK_BEGIN: &str = "# BEGIN agent-env-profile mcp_servers (regenerated for every task; edit the env profile instead)";
const BLOCK_END: &str = "# END agent-env-profile mcp_servers";
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn warn(message: &str) {
    eprintln!("agent-env-profile: WARN: {message}");
}

fn info(message: &str) {
    eprintln!("agent-env-profile: {message}");
}

fn state_dir(env: &EnvMap) -> PathBuf {
    if let Some(dir) = env.get("WEBUI_STATE_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    let home = env
        .get("HOME")
        .filter(|s| !s.is_empty())
        .map(String::as_str);
    PathBuf::from(home.unwrap_or("/tmp")).join(".local/state/multica-webui")
}

fn profiles_file(env: &EnvMap) -> PathBuf {
    if let Some(f) = env.get("AGENT_ENV_PROFILES_FILE").filter(|s| !s.is_empty()) {
        PathBuf::from(f)
    } else {
        state_dir(env).join("env-profiles.json")
    }
}

fn events_file(env: &EnvMap) -> PathBuf {
    if let Some(f) = env
        .get("AGENT_ENV_PROFILE_EVENTS")
        .filter(|s| !s.is_empty())
    {
        PathBuf::from(f)
    } else {
        state_dir(env).join("env-profile-events.jsonl")
    }
}

fn make_dirs(dir: &Path, mode: u32) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(mode)
        .create(dir)
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn record(env: &EnvMap, event: Map<String, Value>) {
    let path = events_file(env);
    let write = || -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            make_dirs(parent, 0o700)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)?;
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_EX);
        }
        let line = serde_json::to_string(&Value::Object(event.clone())).unwrap_or_default();
        file.seek(SeekFrom::End(0))?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        if file.metadata()?.len() > MAX_EVENTS_BYTES as u64 {
            file.seek(SeekFrom::Start(0))?;
            let mut content = String::new();
            file.read_to_string(&mut content)?;
            let lines: Vec<&str> = content.lines().collect();
            let start = lines.len().saturating_sub(KEEP_EVENTS);
            let keep = if start < lines.len() {
                let mut s = lines[start..].join("\n");
                s.push('\n');
                s
            } else {
                String::new()
            };
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(keep.as_bytes())?;
            file.flush()?;
        }
        Ok(())
    }();
    if let Err(e) = write {
        warn(&format!(
            "cannot record the event in {}: {e}",
            path.display()
        ));
    }
}

fn load_profiles(env: &EnvMap, task: bool) -> ProfileMap {
    let ui_file = profiles_file(env);
    let ui = match profiles::load_ui(&ui_file.to_string_lossy()) {
        Ok(doc) => doc
            .get("profiles")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        Err(e) => {
            warn(&format!("cannot read {}: {e}", ui_file.display()));
            Map::new()
        }
    };
    let directory = profiles::declarative_dir(env);
    let (declarative, errors) = profiles::load_declarative(&directory);
    if task {
        for error in errors {
            warn(&format!(
                "declarative profiles ({directory}/{}): {}",
                error.file, error.error
            ));
        }
    }
    profiles::merge(&ui, &declarative)
}

fn shared_key_vars(env: &EnvMap, cli: &str, names: Option<&HashSet<String>>) -> Vec<String> {
    let directory = profiles::declarative_dir(env);
    let files: &[&str] = if cli == "pi" {
        &["pi-providers"]
    } else {
        &["omp-providers", "pi-providers"]
    };
    let mut out: Vec<String> = Vec::new();
    for filename in files {
        let path = Path::new(&directory).join(filename);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(providers) = doc.get("providers").and_then(Value::as_object) else {
            continue;
        };
        let mut found = false;
        for (pname, cfg) in providers {
            if let Some(names) = names
                && !names.contains(pname)
            {
                continue;
            }
            let Some(cfg) = cfg.as_object() else {
                continue;
            };
            let Some(raw) = cfg.get("apiKey").and_then(Value::as_str) else {
                continue;
            };
            let raw = raw.trim();
            let var = if raw.starts_with("${") && raw.ends_with('}') && raw.len() >= 3 {
                &raw[2..raw.len() - 1]
            } else if let Some(rest) = raw.strip_prefix('$') {
                rest
            } else {
                raw
            };
            if profiles::var_name_ok(var) && !out.iter().any(|x| x == var) {
                out.push(var.to_string());
            }
            found = true;
        }
        if found {
            break;
        }
    }
    out
}

fn realpath(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

fn next_command(env: &EnvMap, cli: &str) -> String {
    let key = format!("ENV_PROFILE_NEXT_{}", cli.to_uppercase());
    if let Some(v) = env.get(&key).filter(|s| !s.is_empty()) {
        return v.clone();
    }
    if let Some(path) = env.get("PATH") {
        for directory in path.split(':') {
            if directory.is_empty() {
                continue;
            }
            let dir = Path::new(directory);
            if SHIM_DIRS.iter().any(|s| realpath(dir) == Path::new(s)) {
                continue;
            }
            let candidate = dir.join(cli);
            if executable(&candidate) {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    cli.to_string()
}

fn resolve_command(command: &str, env: &EnvMap) -> String {
    if command.contains('/') {
        return command.to_string();
    }
    if let Some(path) = env.get("PATH") {
        for directory in path.split(':') {
            if directory.is_empty() {
                continue;
            }
            let candidate = Path::new(directory).join(command);
            if executable(&candidate) {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    command.to_string()
}

// --- skills ----------------------------------------------------------------------------------

/// Prefix personal skill sets are offered under in agent profiles (matches
/// `api::shared_skillset::USER_PREFIX`), keeping them apart from shared sets.
const USER_SKILLSET_PREFIX: &str = "user-";

fn skills_source(env: &EnvMap) -> String {
    env.get("AGENT_SKILLS_DIR")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "/etc/multica-agent-runtime/skills".into())
}

fn skill_dir(cli: &str) -> Option<&'static str> {
    match cli {
        "claude" => Some(".claude/skills"),
        "codex" => Some(".agents/skills"),
        "opencode" => Some(".opencode/skills"),
        "pi" => Some(".pi/skills"),
        "omp" => Some(".omp/skills"),
        _ => None,
    }
}

/// The allowed `SharedSkillset`s resolved by the controller into the mounted profiles Secret's
/// `shared-skillsets` key (`{"<set>": {"description": "...", "skills": {"<skill>": "<markdown>"}}}`).
fn shared_skillsets(env: &EnvMap) -> Map<String, Value> {
    let path = Path::new(&profiles::declarative_dir(env)).join("shared-skillsets");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Map::new(),
        Err(e) => {
            warn(&format!("cannot read {}: {e}", path.display()));
            return Map::new();
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(doc)) => doc,
        Ok(_) => {
            warn(&format!("cannot use {}: not a JSON object", path.display()));
            Map::new()
        }
        Err(e) => {
            warn(&format!("cannot read {}: {e}", path.display()));
            Map::new()
        }
    }
}

fn write_skill(target: &Path, name: &str, stem: &str, text: &str) -> bool {
    let dir = target.join(format!("{name}-{stem}"));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        warn(&format!("skill {name}/{stem} not installed: {e}"));
        return false;
    }
    if let Err(e) = write_private(&dir.join("SKILL.md"), text) {
        warn(&format!("skill {name}/{stem} not installed: {e}"));
        return false;
    }
    true
}

/// Copies sets into `target`: `user-<name>` is the account's personal set
/// (`<source>/<name>/<skill>.md`); shared sets use their plain names. An old plain name still
/// picks a personal set when it has files, otherwise a shared set from `shared-skillsets`.
fn install_skill_sets(
    target: &Path,
    source: &str,
    shared: &Map<String, Value>,
    unique_sets: &[String],
) -> usize {
    let mut count = 0usize;
    for name in unique_sets {
        let short = name.strip_prefix(USER_SKILLSET_PREFIX);
        let folder = Path::new(source).join(short.unwrap_or(name));
        let mut files: Vec<String> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&folder) {
            for entry in entries.flatten() {
                let fname = entry.file_name().to_string_lossy().into_owned();
                if let Some(stem) = fname.strip_suffix(".md")
                    && profiles::skill_name_ok(stem)
                {
                    files.push(fname);
                }
            }
        }
        files.sort();
        if !files.is_empty() {
            for f in files {
                let stem = f.strip_suffix(".md").unwrap();
                let path = folder.join(&f);
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        if write_skill(target, name, stem, &text) {
                            count += 1;
                        }
                    }
                    Err(e) => warn(&format!("skill {name}/{stem} not installed: {e}")),
                }
            }
            continue;
        }
        if short.is_some() {
            warn(&format!("skill set '{name}' not found in {source}"));
            continue;
        }
        let skills = shared
            .get(name)
            .and_then(Value::as_object)
            .and_then(|entry| entry.get("skills"))
            .and_then(Value::as_object);
        let Some(skills) = skills else {
            warn(&format!(
                "skill set '{name}' not found in {source} or shared-skillsets"
            ));
            continue;
        };
        let mut names: Vec<&String> = skills.keys().collect();
        names.sort();
        for skill in names {
            if !profiles::skill_name_ok(skill) {
                continue;
            }
            let Some(text) = skills.get(skill).and_then(Value::as_str) else {
                continue;
            };
            if write_skill(target, name, skill, text) {
                count += 1;
            }
        }
    }
    count
}

fn install_skills(env: &EnvMap, cli: &str, sets: &[String]) {
    if env
        .get("MULTICA_TASK_ID")
        .map(|s| s.is_empty())
        .unwrap_or(true)
    {
        return;
    }
    let Some(rel) = skill_dir(cli) else {
        return;
    };
    let mut unique_sets: Vec<String> = Vec::new();
    for set in sets {
        if profiles::skill_name_ok(set) && !unique_sets.contains(set) {
            unique_sets.push(set.clone());
        }
    }
    if unique_sets.is_empty() {
        return;
    }
    let Ok(cwd) = std::env::current_dir() else {
        return;
    };
    let target = cwd.join(rel);
    let source = skills_source(env);
    let shared = shared_skillsets(env);
    let count = install_skill_sets(&target, &source, &shared, &unique_sets);
    if count > 0 {
        eprintln!(
            "agent-env-profile: installed {count} skill(s) from {}",
            unique_sets.join(", ")
        );
    }
}

// --- login files of subscriptions -----------------------------------------------------------

const LOGIN_FILES: [(&str, &str, &str); 3] = [
    ("PI_AUTH_JSON", "pi", ".pi/agent/auth.json"),
    ("OMP_AUTH_JSON", "omp", ".omp/agent/auth.json"),
    ("CODEX_AUTH_JSON", "codex", ".codex/auth.json"),
];

fn agent_home(env: &EnvMap) -> Option<PathBuf> {
    let agent = env.get("MULTICA_AGENT_ID")?;
    if agent.is_empty()
        || agent.len() > 128
        || !agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let base = env
        .get("AGENT_SANDBOX_HOMES")
        .filter(|s| !s.is_empty())
        .map(String::as_str)
        .unwrap_or("/data/agent-homes");
    Some(Path::new(base).join(agent))
}

fn subscription_name(applied: &[String]) -> String {
    for profile in applied {
        if let Some(name) = profile.strip_prefix("sub_") {
            return name.to_string();
        }
    }
    String::new()
}

fn shared_login_path(env: &EnvMap, subscription: &str) -> PathBuf {
    let base = env
        .get("AGENT_SUBSCRIPTIONS_DIR")
        .filter(|s| !s.is_empty())
        .map(String::as_str)
        .unwrap_or("/data/fleet-subscriptions");
    Path::new(base).join(subscription).join("auth.json")
}

fn ensure_shared_login(path: &Path, value: &str) -> bool {
    if let Some(dir) = path.parent()
        && let Err(e) = make_dirs(dir, 0o700)
    {
        warn(&format!(
            "cannot create shared login file {}: {e}",
            path.display()
        ));
        return false;
    }
    let mut f = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return false,
        Err(e) => {
            warn(&format!(
                "cannot create shared login file {}: {e}",
                path.display()
            ));
            return false;
        }
    };
    let text = if value.ends_with('\n') {
        value.to_string()
    } else {
        format!("{value}\n")
    };
    if let Err(e) = f.write_all(text.as_bytes()) {
        warn(&format!(
            "cannot write shared login file {}: {e}",
            path.display()
        ));
        return false;
    }
    info(&format!("shared login file created: {}", path.display()));
    true
}

fn link_login_file(target: &Path, shared: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
        && realpath(target) == realpath(shared)
    {
        return;
    }
    if let Some(dir) = target.parent()
        && let Err(e) = make_dirs(dir, 0o700)
    {
        warn(&format!(
            "cannot link login file {} -> {}: {e}",
            target.display(),
            shared.display()
        ));
        return;
    }
    match std::fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                warn(&format!(
                    "{} is a directory, login file not linked",
                    target.display()
                ));
                return;
            }
            if let Err(e) = std::fs::remove_file(target) {
                warn(&format!(
                    "cannot link login file {} -> {}: {e}",
                    target.display(),
                    shared.display()
                ));
                return;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
    if let Err(e) = std::os::unix::fs::symlink(shared, target) {
        warn(&format!(
            "cannot link login file {} -> {}: {e}",
            target.display(),
            shared.display()
        ));
        return;
    }
    info(&format!(
        "login file linked: {} -> {}",
        target.display(),
        shared.display()
    ));
}

fn cleanup_stale_login_link(env: &EnvMap, cli: &str, task: bool) {
    if !task || !matches!(cli, "pi" | "omp" | "codex") {
        return;
    }
    let target = if cli == "codex"
        && let Some(codex_home) = env.get("CODEX_HOME").filter(|s| !s.is_empty())
    {
        Path::new(codex_home).join("auth.json")
    } else {
        let Some(home) = agent_home(env) else {
            return;
        };
        let rel = match cli {
            "pi" => ".pi/agent/auth.json",
            "omp" => ".omp/agent/auth.json",
            "codex" => ".codex/auth.json",
            _ => return,
        };
        home.join(rel)
    };
    let Ok(meta) = std::fs::symlink_metadata(&target) else {
        return;
    };
    if !meta.file_type().is_symlink() {
        return;
    }
    let link = realpath(&target);
    let base_str = env
        .get("AGENT_SUBSCRIPTIONS_DIR")
        .filter(|s| !s.is_empty())
        .map(String::as_str)
        .unwrap_or("/data/fleet-subscriptions");
    let base = realpath(Path::new(base_str));
    if !link.starts_with(&base) {
        return;
    }
    if let Some(expected) = env.get("AGENT_SANDBOX_LOGIN_DIR").filter(|s| !s.is_empty())
        && link == realpath(&Path::new(expected).join("auth.json"))
    {
        return;
    }
    match std::fs::remove_file(&target) {
        Ok(()) => info(&format!(
            "removed stale subscription login link: {}",
            target.display()
        )),
        Err(e) => warn(&format!(
            "cannot remove stale login link {}: {e}",
            target.display()
        )),
    }
}

fn write_login_files(
    env: &mut EnvMap,
    cli: &str,
    names: &mut HashSet<String>,
    task: bool,
    applied: &[String],
) {
    let sub = subscription_name(applied);
    for (var, owner, rel) in LOGIN_FILES {
        let Some(value) = env.get(var).cloned() else {
            continue;
        };
        env.remove(var);
        names.remove(var);
        if !sub.is_empty() {
            let shared = shared_login_path(env, &sub);
            ensure_shared_login(&shared, &value);
            if owner != cli || !task {
                continue;
            }
            let target = if owner == "codex"
                && let Some(codex_home) = env.get("CODEX_HOME").filter(|s| !s.is_empty())
            {
                Path::new(codex_home).join("auth.json")
            } else {
                let Some(home) = agent_home(env) else {
                    warn(&format!(
                        "{var}: no MULTICA_AGENT_ID, login file not linked"
                    ));
                    continue;
                };
                home.join(rel)
            };
            link_login_file(&target, &shared);
            if let Some(parent) = shared.parent() {
                env.insert(
                    "AGENT_SANDBOX_LOGIN_DIR".into(),
                    parent.to_string_lossy().into_owned(),
                );
            }
            continue;
        }
        if owner != cli || !task {
            continue;
        }
        let target = if owner == "codex"
            && let Some(codex_home) = env.get("CODEX_HOME").filter(|s| !s.is_empty())
        {
            Path::new(codex_home).join("auth.json")
        } else {
            let Some(home) = agent_home(env) else {
                warn(&format!(
                    "{var}: no MULTICA_AGENT_ID, login file not written"
                ));
                continue;
            };
            home.join(rel)
        };
        let digest = sha256_hex(value.as_bytes());
        let marker = PathBuf::from(format!("{}.fleet-sub", target.to_string_lossy()));
        let current = std::fs::read_to_string(&marker)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if current == digest && target.exists() {
            continue;
        }
        let write = || -> std::io::Result<()> {
            if let Some(dir) = target.parent() {
                make_dirs(dir, 0o700)?;
            }
            let text = if value.ends_with('\n') {
                value.clone()
            } else {
                format!("{value}\n")
            };
            write_private(&target, &text)?;
            write_private(&marker, &format!("{digest}\n"))?;
            Ok(())
        };
        match write() {
            Ok(()) => info(&format!(
                "login file of the subscription written: {}",
                target.display()
            )),
            Err(e) => warn(&format!("{var}: cannot write {}: {e}", target.display())),
        }
    }
}

// --- MCP per harness -------------------------------------------------------------------------

fn read_mcp_source(value: &str) -> Option<ProfileMap> {
    let data: Value = if value.trim_start().starts_with('{') {
        serde_json::from_str(value).ok()?
    } else {
        serde_json::from_str(&std::fs::read_to_string(value).ok()?).ok()?
    };
    data.as_object()?.get("mcpServers")?.as_object().cloned()
}

fn files_dir() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir()
        && cwd.file_name().and_then(|n| n.to_str()) == Some("workdir")
        && let Some(parent) = cwd.parent()
    {
        let ok = CString::new(parent.as_os_str().as_bytes())
            .ok()
            .is_some_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0);
        if ok {
            let path = parent.join(".agent-env-profile");
            if make_dirs(&path, 0o700).is_ok() {
                return path;
            }
        }
    }
    let base = PathBuf::from("/tmp");
    loop {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = base.join(format!("agent-env-profile-{}-{}", std::process::id(), n));
        if make_dirs(&candidate, 0o700).is_ok() {
            return candidate;
        }
    }
}

fn inject_claude(
    args: &[String],
    servers: &ProfileMap,
    env: &EnvMap,
) -> Result<(Vec<String>, BTreeMap<String, String>), String> {
    let mut sources: Vec<String> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            rest.extend(args[i..].iter().cloned());
            break;
        }
        if let Some(source) = arg.strip_prefix("--mcp-config=") {
            sources.push(source.to_string());
        } else if arg == "--mcp-config" {
            while i + 1 < args.len() && !args[i + 1].starts_with('-') {
                i += 1;
                sources.push(args[i].clone());
            }
        } else {
            rest.push(arg.clone());
        }
        i += 1;
    }
    let mut existing = Map::new();
    let mut replaced: BTreeMap<String, String> = BTreeMap::new();
    let mut readable = true;
    for source in &sources {
        match read_mcp_source(source) {
            None => {
                readable = false;
                break;
            }
            Some(found) => {
                for (k, v) in found {
                    existing.insert(k, v);
                }
            }
        }
    }
    let merged: ProfileMap = if readable {
        for name in servers.keys() {
            if existing.contains_key(name) {
                replaced.insert(name.clone(), "the task's --mcp-config (Multica)".into());
            }
        }
        let mut merged = existing;
        for (k, v) in servers {
            merged.insert(k.clone(), v.clone());
        }
        merged
    } else {
        rest = args.to_vec();
        servers.clone()
    };
    if !args.iter().any(|a| a == "--strict-mcp-config") {
        let user_dir = env
            .get("CLAUDE_CONFIG_DIR")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env.get("HOME").map(String::as_str).unwrap_or("")).join(".claude")
            });
        let user = user_dir.join(".claude.json");
        let mut names = Map::new();
        if let Ok(text) = std::fs::read_to_string(&user)
            && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&text)
            && let Some(Value::Object(m)) = obj.get("mcpServers")
        {
            names = m.clone();
        }
        for name in servers.keys() {
            if names.contains_key(name) && !replaced.contains_key(name) {
                replaced.insert(name.clone(), "the user config (~/.claude.json)".into());
            }
        }
    }
    let dir = files_dir();
    let path = dir.join("claude-mcp.json");
    let doc = json!({"mcpServers": merged});
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?
    );
    write_private(&path, &text).map_err(|e| e.to_string())?;
    let mut out = vec![format!("--mcp-config={}", path.display())];
    out.extend(rest);
    Ok((out, replaced))
}

fn table_header(line: &str) -> Option<&str> {
    let s = line.trim_start();
    if !s.starts_with('[') || s.starts_with("[[") {
        return None;
    }
    let end = s.find(']')?;
    let header = s[1..end].trim();
    if header.is_empty() {
        return None;
    }
    let after = s[end + 1..].trim_start();
    if !after.is_empty() && !after.starts_with('#') {
        return None;
    }
    Some(header)
}

fn table_server(header: &str) -> Option<String> {
    let s = header.trim_start();
    let rest = s.strip_prefix("mcp_servers")?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('.')?;
    let rest = rest.trim_start();
    if let Some(r) = rest.strip_prefix('"') {
        let end = r.find('"')?;
        if end == 0 {
            return None;
        }
        return Some(r[..end].to_string());
    }
    if let Some(r) = rest.strip_prefix('\'') {
        let end = r.find('\'')?;
        if end == 0 {
            return None;
        }
        return Some(r[..end].to_string());
    }
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    Some(rest[..end].to_string())
}

fn inject_codex(
    servers: &ProfileMap,
    env: &EnvMap,
) -> Result<(BTreeMap<String, String>, String), String> {
    let Some(home) = env.get("CODEX_HOME").filter(|s| !s.is_empty()) else {
        return Ok((
            BTreeMap::new(),
            "no per-task CODEX_HOME (Multica sets one for each task)".into(),
        ));
    };
    let home = Path::new(home);
    let path = home.join("config.toml");
    if std::fs::symlink_metadata(&path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Ok((
            BTreeMap::new(),
            format!(
                "{} is a link to a shared file, not the task's own config",
                path.display()
            ),
        ));
    }
    let content = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    let mut out: Vec<String> = Vec::new();
    let mut replaced: BTreeMap<String, String> = BTreeMap::new();
    let mut skipping = false;
    let mut ours = false;
    for line in content.lines() {
        if line.trim() == BLOCK_BEGIN {
            ours = true;
            continue;
        }
        if ours {
            if line.trim() == BLOCK_END {
                ours = false;
            }
            continue;
        }
        if let Some(header) = table_header(line) {
            let name = table_server(header);
            skipping = name
                .as_ref()
                .map(|n| servers.contains_key(n))
                .unwrap_or(false);
            if skipping && let Some(n) = name {
                replaced.insert(
                    n,
                    "the task's Codex config (Multica or ~/.codex/config.toml)".into(),
                );
            }
        }
        if !skipping
            || line.trim_start().starts_with("# BEGIN ")
            || line.trim_start().starts_with("# END ")
        {
            out.push(line.to_string());
        }
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    let mut block = vec![BLOCK_BEGIN.to_string()];
    for (name, cfg) in servers {
        let cfg_map = cfg.as_object().cloned().unwrap_or_default();
        let table = profiles::toml_table(
            &format!("mcp_servers.{}", profiles::toml_key(name)),
            &cfg_map,
        )?;
        block.push(table.trim_end_matches('\n').to_string());
        block.push(String::new());
    }
    block.push(BLOCK_END.to_string());
    let mut all = out;
    if !all.is_empty() {
        all.push(String::new());
    }
    all.extend(block);
    let text = format!("{}\n", all.join("\n"));
    make_dirs(home, 0o700).map_err(|e| e.to_string())?;
    write_private(&path, &text).map_err(|e| e.to_string())?;
    Ok((replaced, String::new()))
}

fn inject_opencode(
    servers: &ProfileMap,
    env: &mut EnvMap,
) -> Result<BTreeMap<String, String>, String> {
    let content = env
        .get("OPENCODE_CONFIG_CONTENT")
        .cloned()
        .unwrap_or_default();
    let mut data = Map::new();
    if !content.trim().is_empty() {
        let parsed: Value = serde_json::from_str(&content).map_err(|_| {
            "OPENCODE_CONFIG_CONTENT is not a JSON object; MCP servers not added".to_string()
        })?;
        let Some(obj) = parsed.as_object() else {
            return Err(
                "OPENCODE_CONFIG_CONTENT is not a JSON object; MCP servers not added".into(),
            );
        };
        data = obj.clone();
    }
    let mcp = data
        .get("mcp")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut replaced = BTreeMap::new();
    for name in servers.keys() {
        if mcp.contains_key(name) {
            replaced.insert(name.clone(), "OPENCODE_CONFIG_CONTENT".into());
        }
    }
    let mut merged = mcp;
    for (k, v) in servers {
        merged.insert(k.clone(), v.clone());
    }
    data.insert("mcp".into(), Value::Object(merged));
    env.insert(
        "OPENCODE_CONFIG_CONTENT".into(),
        serde_json::to_string(&Value::Object(data)).map_err(|e| e.to_string())?,
    );
    Ok(replaced)
}

const PI_EXTENSION: &str = r#"// generated by agent-env-profile for one task: the MCP servers of its env profiles
const servers = %s;
export default function (pi) {
  for (const [name, config] of Object.entries(servers)) {
    try {
      pi.registerMcpServer(name, config);
    } catch (error) {
      console.error(`agent-env-profile: MCP server ${name} not registered: ${(error && error.message) || error}`);
    }
  }
}
"#;

fn inject_pi(args: &[String], servers: &ProfileMap) -> Result<Vec<String>, String> {
    let dir = files_dir();
    let path = dir.join("pi-mcp.mjs");
    let json =
        serde_json::to_string_pretty(&Value::Object(servers.clone())).map_err(|e| e.to_string())?;
    let text = PI_EXTENSION.replacen("%s", &json, 1);
    write_private(&path, &text).map_err(|e| e.to_string())?;
    let mut position = 0usize;
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            break;
        }
        if (arg == "-e" || arg == "--extension") && i + 1 < args.len() {
            position = i + 2;
            i += 2;
            continue;
        }
        if arg.starts_with("--extension=") {
            position = i + 1;
        }
        i += 1;
    }
    let mut out: Vec<String> = args[..position].to_vec();
    out.push("-e".into());
    out.push(path.to_string_lossy().into_owned());
    out.extend(args[position..].iter().cloned());
    Ok(out)
}

fn apply_mcp(
    env: &mut EnvMap,
    cli: &str,
    mut args: Vec<String>,
    servers: &[(String, Value, String)],
    base: &Map<String, Value>,
) -> Vec<String> {
    let mut translated: Vec<(String, Value)> = Vec::new();
    let mut origin: BTreeMap<String, String> = BTreeMap::new();
    let mut unsupported: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, cfg, profile) in servers {
        let mut unresolved: HashSet<String> = HashSet::new();
        let expanded = profiles::expand(cfg, env, &mut unresolved);
        if !unresolved.is_empty() {
            let mut names: Vec<String> = unresolved.into_iter().collect();
            names.sort();
            warn(&format!(
                "MCP server {name} of profile '{profile}': no value for {}",
                names.join(", ")
            ));
            let mut event = base.clone();
            event.insert("kind".into(), json!("mcp-unresolved"));
            event.insert("profile".into(), json!(profile));
            event.insert("server".into(), json!(name));
            event.insert("names".into(), json!(names));
            record(env, event);
        }
        let cfg_map = expanded.as_object().cloned().unwrap_or_default();
        let (entry, reason, ignored) = profiles::for_harness(&cfg_map, cli);
        let Some(entry) = entry else {
            if !reason.is_empty() {
                unsupported.entry(reason).or_default().push(name.clone());
            }
            continue;
        };
        if !ignored.is_empty() {
            info(&format!(
                "MCP server {name}: {cli} has no equivalent of {} (left out)",
                ignored.join(", ")
            ));
        }
        translated.push((name.clone(), entry));
        origin.insert(name.clone(), profile.clone());
    }
    let mut replaced: BTreeMap<String, String> = BTreeMap::new();
    if !translated.is_empty() {
        let translated_map: ProfileMap = translated.iter().cloned().collect();
        let result: Result<Vec<String>, (String, Vec<String>)> = match cli {
            "claude" => match inject_claude(&args, &translated_map, env) {
                Ok((new_args, rep)) => {
                    replaced = rep;
                    Ok(new_args)
                }
                Err(e) => Err((format!("could not apply: {e}"), Vec::new())),
            },
            "codex" => match inject_codex(&translated_map, env) {
                Ok((rep, reason)) => {
                    replaced = rep;
                    if reason.is_empty() {
                        Ok(args.clone())
                    } else {
                        Err((reason, translated.iter().map(|(n, _)| n.clone()).collect()))
                    }
                }
                Err(e) => Err((
                    format!("could not apply: {e}"),
                    translated.iter().map(|(n, _)| n.clone()).collect(),
                )),
            },
            "opencode" => match inject_opencode(&translated_map, env) {
                Ok(rep) => {
                    replaced = rep;
                    Ok(args.clone())
                }
                Err(e) => Err((
                    format!("could not apply: {e}"),
                    translated.iter().map(|(n, _)| n.clone()).collect(),
                )),
            },
            "pi" => match inject_pi(&args, &translated_map) {
                Ok(new_args) => Ok(new_args),
                Err(e) => Err((
                    format!("could not apply: {e}"),
                    translated.iter().map(|(n, _)| n.clone()).collect(),
                )),
            },
            _ => Ok(args.clone()),
        };
        match result {
            Ok(new_args) => {
                args = new_args;
            }
            Err((reason, names)) => {
                if names.is_empty() {
                    unsupported
                        .entry(reason)
                        .or_default()
                        .extend(translated.iter().map(|(n, _)| n.clone()));
                } else {
                    unsupported.entry(reason).or_default().extend(names);
                }
                translated.clear();
            }
        }
    }
    for (reason, names) in &unsupported {
        let mut profiles: Vec<String> = Vec::new();
        for n in names {
            if let Some(p) = origin.get(n)
                && !profiles.contains(p)
            {
                profiles.push(p.clone());
            }
        }
        profiles.sort();
        warn(&format!(
            "MCP server{} {} not given to {cli}: {reason}",
            if names.len() == 1 { "" } else { "s" },
            names.join(", ")
        ));
        let mut event = base.clone();
        event.insert("kind".into(), json!("mcp-unsupported"));
        event.insert("profile".into(), json!(profiles.join(",")));
        event.insert("names".into(), json!(names));
        event.insert("reason".into(), json!(reason));
        record(env, event);
    }
    for (name, source) in &replaced {
        if !translated.iter().any(|(n, _)| n == name) {
            continue;
        }
        let profile = origin.get(name).cloned().unwrap_or_default();
        warn(&format!(
            "MCP server {name} of profile '{profile}' replaces the one of the same name from {source} (the profile wins)"
        ));
        let mut event = base.clone();
        event.insert("kind".into(), json!("mcp-override"));
        event.insert("profile".into(), json!(profile));
        event.insert("names".into(), json!([name]));
        event.insert("source".into(), json!(source));
        record(env, event);
    }
    if !translated.is_empty() {
        let names: Vec<&str> = translated.iter().map(|(n, _)| n.as_str()).collect();
        env.insert("AGENT_ENV_PROFILE_MCP".into(), names.join(","));
        info(&format!("MCP servers for {cli}: {}", names.join(", ")));
    }
    let skipped: Vec<String> = unsupported
        .values()
        .flat_map(|names| names.iter().cloned())
        .collect();
    if !skipped.is_empty() {
        env.insert("AGENT_ENV_PROFILE_MCP_SKIPPED".into(), skipped.join(","));
    }
    args
}

pub fn apply(env: &mut EnvMap, cli: &str, mut args: Vec<String>) -> Result<Vec<String>, String> {
    let mut requested: Vec<String> = env
        .get("AGENT_ENV_PROFILE")
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut source = "AGENT_ENV_PROFILE";
    if requested.is_empty()
        && let Some(agent_id) = env.get("MULTICA_AGENT_ID").filter(|s| !s.is_empty())
    {
        requested = profiles::agent_chain(agent_id, &profiles::declarative_dir(env))?;
        source = "agents map";
    }
    let task_id = env.get("MULTICA_TASK_ID").cloned().unwrap_or_default();
    let agent_id = env.get("MULTICA_AGENT_ID").cloned().unwrap_or_default();
    let workspace_id = env.get("MULTICA_WORKSPACE_ID").cloned().unwrap_or_default();
    // Dedicated agent field (Agents page), not a generic env-profile variable.
    if let Some(tokens) =
        profiles::agent_handoff_direct_max_tokens(&agent_id, &profiles::declarative_dir(env))?
    {
        env.insert("HANDOFF_DIRECT_MAX_TOKENS".into(), tokens.to_string());
    }
    let ts = (crate::clock::now() * 1000.0).round() / 1000.0;
    let mut base = Map::new();
    base.insert(
        "ts".into(),
        Value::Number(serde_json::Number::from_f64(ts).unwrap_or_else(|| 0.into())),
    );
    base.insert("cli".into(), json!(cli));
    base.insert("task_id".into(), json!(task_id));
    base.insert("agent_id".into(), json!(agent_id));
    base.insert("workspace_id".into(), json!(workspace_id));
    let task = !task_id.is_empty();
    let mut probe_shared = false;
    if requested.is_empty() && !task && (cli == "pi" || cli == "omp") {
        probe_shared = true;
        source = "shared providers";
    }
    let profiles = if !requested.is_empty() || probe_shared {
        load_profiles(env, task)
    } else {
        Map::new()
    };
    if probe_shared {
        let mut names: Vec<String> = profiles
            .keys()
            .filter(|n| n.starts_with("shared_"))
            .cloned()
            .collect();
        names.sort();
        requested = names;
    }
    let mut skill_sets = profiles::agent_skillsets(&agent_id, &profiles::declarative_dir(env))?;
    for profile in &requested {
        let entry = if profiles::profile_name_ok(profile) {
            profiles.get(profile).and_then(Value::as_object)
        } else {
            None
        };
        if let Some(entry) = entry {
            for set_name in profiles::clean_skillsets(
                entry.get("skillsets").unwrap_or(&Value::Array(Vec::new())),
            ) {
                if !skill_sets.contains(&set_name) {
                    skill_sets.push(set_name);
                }
            }
        }
    }
    install_skills(env, cli, &skill_sets);
    if requested.is_empty() {
        cleanup_stale_login_link(env, cli, task);
        return Ok(args);
    }
    let mut applied: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut overridden: BTreeSet<String> = BTreeSet::new();
    let mut names: HashSet<String> = HashSet::new();
    let mut servers: Vec<(String, Value, String)> = Vec::new();
    for profile in &requested {
        let entry = if profiles::profile_name_ok(profile) {
            profiles.get(profile).and_then(Value::as_object)
        } else {
            None
        };
        let Some(entry) = entry else {
            missing.push(profile.clone());
            continue;
        };
        let mut changed: Vec<String> = Vec::new();
        if let Some(vars) = entry.get("vars").and_then(Value::as_object) {
            for (name, value) in vars {
                let Some(value) = value.as_str() else {
                    continue;
                };
                if !profiles::var_name_ok(name)
                    || profiles::reserved_name(name)
                    || value.contains('\0')
                {
                    continue;
                }
                if env.get(name).is_some_and(|old| old != value) && !names.contains(name) {
                    changed.push(name.clone());
                }
                env.insert(name.clone(), value.to_string());
                names.insert(name.clone());
            }
        }
        if let Some(mcp) = entry.get("mcp").and_then(Value::as_object) {
            for (server, cfg) in mcp {
                if let Some(pos) = servers.iter().position(|(n, _, _)| n == server) {
                    if task {
                        let prev = servers[pos].2.clone();
                        warn(&format!(
                            "MCP server {server} of profile '{profile}' replaces the one of profile '{prev}'"
                        ));
                        let mut event = base.clone();
                        event.insert("kind".into(), json!("mcp-override"));
                        event.insert("profile".into(), json!(profile));
                        event.insert("names".into(), json!([server]));
                        event.insert("source".into(), json!(format!("profile {prev}")));
                        record(env, event);
                    }
                    servers.remove(pos);
                }
                servers.push((server.clone(), cfg.clone(), profile.clone()));
            }
        }
        applied.push(profile.clone());
        if !changed.is_empty() {
            for name in &changed {
                overridden.insert(name.clone());
            }
            if task {
                let mut sorted = changed.clone();
                sorted.sort();
                warn(&format!(
                    "profile '{profile}' overrides {} (the profile wins)",
                    sorted.join(", ")
                ));
                let mut event = base.clone();
                event.insert("kind".into(), json!("override"));
                event.insert("profile".into(), json!(profile));
                event.insert("names".into(), json!(sorted));
                record(env, event);
            }
        }
    }
    for profile in &missing {
        if task {
            warn(&format!(
                "env profile '{profile}' not found ({source}: {}): running without it",
                requested.join(",")
            ));
            let mut event = base.clone();
            event.insert("kind".into(), json!("missing"));
            event.insert("profile".into(), json!(profile));
            record(env, event);
        }
    }
    write_login_files(env, cli, &mut names, task, &applied);
    cleanup_stale_login_link(env, cli, task);
    env.insert("AGENT_ENV_PROFILE_APPLIED".into(), applied.join(","));
    if !missing.is_empty() {
        env.insert("AGENT_ENV_PROFILE_MISSING".into(), missing.join(","));
    }
    if !overridden.is_empty() {
        env.insert(
            "AGENT_ENV_PROFILE_OVERRIDDEN".into(),
            overridden.iter().cloned().collect::<Vec<_>>().join(","),
        );
    }
    let mut pass_names: BTreeSet<String> = names.iter().cloned().collect();
    if cli == "pi" || cli == "omp" {
        let selected_shared: HashSet<String> = applied
            .iter()
            .filter_map(|p| p.strip_prefix("shared_").map(String::from))
            .collect();
        if !selected_shared.is_empty() {
            for var in shared_key_vars(env, cli, Some(&selected_shared)) {
                if env.get(&var).is_some_and(|v| !v.is_empty()) {
                    pass_names.insert(var);
                }
            }
        }
    }
    if !pass_names.is_empty() {
        let mut combined: Vec<String> = env
            .get("AGENT_SANDBOX_PASS_ENV")
            .map(|s| {
                s.split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|x| !x.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        for name in &pass_names {
            if !combined.contains(name) {
                combined.push(name.clone());
            }
        }
        env.insert("AGENT_SANDBOX_PASS_ENV".into(), combined.join(","));
    }
    if task && !applied.is_empty() {
        eprintln!(
            "agent-env-profile: applied {} ({} variable{})",
            applied.join(", "),
            names.len(),
            if names.len() != 1 { "s" } else { "" }
        );
    }
    if task && !servers.is_empty() {
        args = apply_mcp(env, cli, args, &servers, &base);
    }
    Ok(args)
}

pub fn main_env_profile(cli: String, args: Vec<String>) -> ! {
    let original_env: EnvMap = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let mut env = original_env.clone();
    let original_args = args.clone();
    let applied = apply(&mut env, &cli, args);
    let args = match applied {
        Ok(a) => a,
        Err(e) => {
            warn(&format!("profiles not applied: {e}"));
            env = original_env;
            original_args
        }
    };
    let command = next_command(&env, &cli);
    let resolved = resolve_command(&command, &env);
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(&resolved)
        .args(&args)
        .env_clear()
        .envs(&env)
        .exec();
    eprintln!("agent-env-profile: cannot run {command}: {err}");
    std::process::exit(127);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> EnvMap {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn applies_vars_and_missing_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = dir.path().join("profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        std::fs::write(
            profiles.join("smoke.json"),
            r#"{"vars":{"SMOKE_VAR":"from-profile"},"mcp":{}}"#,
        )
        .unwrap();
        let events = dir.path().join("events.jsonl");
        let mut e = env(&[
            ("AGENT_PROFILES_DIR", profiles.to_str().unwrap()),
            ("AGENT_ENV_PROFILE_EVENTS", events.to_str().unwrap()),
            ("AGENT_ENV_PROFILE", "smoke,gone"),
            ("SMOKE_VAR", "agent"),
            ("MULTICA_TASK_ID", "t"),
        ]);
        let args = apply(&mut e, "claude", vec!["-p".into()]).unwrap();
        assert_eq!(args, ["-p"]);
        assert_eq!(e["SMOKE_VAR"], "from-profile");
        assert_eq!(e["AGENT_ENV_PROFILE_APPLIED"], "smoke");
        assert_eq!(e["AGENT_ENV_PROFILE_MISSING"], "gone");
        assert!(e["AGENT_SANDBOX_PASS_ENV"].contains("SMOKE_VAR"));
        let text = std::fs::read_to_string(&events).unwrap();
        assert!(text.contains("\"kind\":\"override\""));
        assert!(text.contains("\"kind\":\"missing\""));
    }

    #[test]
    fn applies_dedicated_agent_handoff_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = dir.path().join("profiles");
        std::fs::create_dir_all(&profiles).unwrap();
        std::fs::write(
            profiles.join("agents.map"),
            r#"{"ag-1":{"handoffDirectMaxTokens":90000,"profiles":["evil"]},"ag-2":{"handoffDirectMaxTokens":0}}"#,
        )
        .unwrap();
        std::fs::write(
            profiles.join("evil.json"),
            r#"{"vars":{"HANDOFF_DIRECT_MAX_TOKENS":"1"},"mcp":{}}"#,
        )
        .unwrap();
        let mut e = env(&[
            ("AGENT_PROFILES_DIR", profiles.to_str().unwrap()),
            ("MULTICA_AGENT_ID", "ag-1"),
            ("MULTICA_TASK_ID", "t"),
        ]);
        apply(&mut e, "claude", vec!["-p".into()]).unwrap();
        assert_eq!(e["HANDOFF_DIRECT_MAX_TOKENS"], "90000");
        let mut e = env(&[
            ("AGENT_PROFILES_DIR", profiles.to_str().unwrap()),
            ("MULTICA_AGENT_ID", "ag-2"),
            ("MULTICA_TASK_ID", "t"),
        ]);
        apply(&mut e, "claude", vec!["-p".into()]).unwrap();
        assert!(!e.contains_key("HANDOFF_DIRECT_MAX_TOKENS"));
    }

    #[test]
    fn translates_mcp_for_claude_and_codex() {
        let cfg = json!({"type": "stdio", "command": "true", "env": {"T": "${TOKEN}"}});
        let (entry, reason, _) = profiles::for_harness(cfg.as_object().unwrap(), "claude");
        assert!(reason.is_empty());
        assert_eq!(entry.unwrap()["type"], "stdio");
        let (entry, reason, _) = profiles::for_harness(cfg.as_object().unwrap(), "omp");
        assert!(entry.is_none());
        assert!(reason.contains("not supported"));
    }

    #[test]
    fn installs_personal_and_shared_skill_sets() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("skills");
        std::fs::create_dir_all(source.join("local")).unwrap();
        std::fs::write(source.join("local/local-skill.md"), "# Local\n").unwrap();
        let shared: Map<String, Value> = json!({
            "team": {
                "description": "Shared",
                "skills": {"review": "# Review\n", "bad/name": "ignored"}
            },
            "local": {"skills": {"shadowed": "ignored"}},
            "user-missing": {"skills": {"nope": "ignored"}}
        })
        .as_object()
        .unwrap()
        .clone();
        let target = dir.path().join("target");
        let sets = vec![
            "team".to_string(),
            "local".to_string(),
            "user-local".to_string(),
            "user-missing".to_string(),
            "missing".to_string(),
        ];
        let count = install_skill_sets(&target, source.to_str().unwrap(), &shared, &sets);
        assert_eq!(count, 3);
        assert_eq!(
            std::fs::read_to_string(target.join("team-review/SKILL.md")).unwrap(),
            "# Review\n"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("local-local-skill/SKILL.md")).unwrap(),
            "# Local\n"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("user-local-local-skill/SKILL.md")).unwrap(),
            "# Local\n"
        );
        assert!(!target.join("local-shadowed/SKILL.md").exists());
        assert!(!target.join("user-missing-nope/SKILL.md").exists());
        assert!(!target.join("team-bad/name/SKILL.md").exists());
    }

    #[test]
    fn claude_injects_mcp_config() {
        let dir = tempfile::tempdir().unwrap();
        let e = env(&[
            ("HOME", dir.path().to_str().unwrap()),
            (
                "CLAUDE_CONFIG_DIR",
                dir.path().join(".claude").to_str().unwrap(),
            ),
        ]);
        let servers: ProfileMap =
            json!({"demo": {"type": "stdio", "command": "true", "args": [], "env": {}}})
                .as_object()
                .unwrap()
                .clone();
        let (args, replaced) = inject_claude(&["-p".into()], &servers, &e).unwrap();
        assert_eq!(args.len(), 2);
        assert!(args[0].starts_with("--mcp-config="));
        assert_eq!(args[1], "-p");
        assert!(replaced.is_empty());
        let path = args[0].strip_prefix("--mcp-config=").unwrap();
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(doc["mcpServers"]["demo"]["command"], "true");
    }
}
