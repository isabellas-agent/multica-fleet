//! Session handoff between the agents of one Multica issue on one machine (HOME-44 / HOME-51).
//!
//! Rust port of the machine image's `handoff.py`. `agent-sandbox` runs `fleet-agent handoff ...`
//! before every task with an issue: it keeps the issue's run ledger (not visible to tasks), writes
//! `<task root>/handoff/HANDOFF.md` when the predecessor was another agent or CLI, and prints
//! `ro <predecessor workdir>` lines for the sandbox to bind read-only. Never fails a task.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::clock;

const MAX_RUNS: usize = 50;
const MAX_MESSAGES: usize = 40;
const MAX_CHARS: usize = 1500;
const MAX_TAIL_BYTES: u64 = 8 << 20;
const MARKER: &str = "<!-- fleet-handoff -->";

static ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,128}$").unwrap());

static SECRET_RES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"\b(mat|mul|ghp|gho|ghs|ghu|github_pat|glpat|xox[abpr]|sk|sk-ant|AKIA)[-_][A-Za-z0-9_\-]{12,}",
        r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=\-]{16,}",
        r#"(?i)\b([A-Z0-9_]*(TOKEN|SECRET|PASSW(OR)?D?|API_?KEY|ACCESS_?KEY|PRIVATE_?KEY|CREDENTIAL)[A-Z0-9_]*)(\s*[=:]\s*)[\"']?[^\s\"']{6,}"#,
        r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
    ]
    .iter()
    .map(|p| Regex::new(p).unwrap())
    .collect()
});

fn redact(text: &str) -> String {
    let mut out = text.to_string();
    for (i, rx) in SECRET_RES.iter().enumerate() {
        if i == 2 {
            out = rx
                .replace_all(&out, |caps: &regex::Captures| {
                    format!("{}{}[redacted]", &caps[1], &caps[4])
                })
                .into_owned();
        } else {
            out = rx.replace_all(&out, "[redacted]").into_owned();
        }
    }
    out
}

fn claude_slug(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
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

fn issue_of(task_root: &str, workdir: &str) -> Option<String> {
    let paths = [
        Path::new(workdir)
            .join(".multica")
            .join("daemon_task_context.json"),
        Path::new(task_root).join(".managed_env.json"),
    ];
    for path in paths {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let issue = obj
            .get("issue_id")
            .filter(|v| is_truthy(v))
            .map(py_str)
            .unwrap_or_default();
        if ID_RE.is_match(&issue) {
            return Some(issue);
        }
    }
    None
}

fn realpath(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[derive(Default)]
struct Args {
    mode: String,
    dir: String,
    workspace: String,
    agent: String,
    agent_name: String,
    cli: String,
    task: String,
    task_root: String,
    workdir: String,
    home: String,
    sessions: Vec<String>,
}

fn parse_args(args: &[String]) -> Args {
    let mut a = Args::default();
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if let Some(v) = arg.strip_prefix("--session=") {
            a.sessions.push(v.to_string());
            i += 1;
            continue;
        }
        let (key, inline) = if let Some(rest) = arg.strip_prefix("--") {
            match rest.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (rest, None),
            }
        } else {
            i += 1;
            continue;
        };
        let take = |i: &mut usize, inline: Option<String>| -> Option<String> {
            if let Some(v) = inline {
                return Some(v);
            }
            if *i + 1 < args.len() {
                *i += 1;
                return Some(args[*i].clone());
            }
            None
        };
        let value = take(&mut i, inline);
        match key {
            "session" => {
                if let Some(v) = value {
                    a.sessions.push(v);
                }
            }
            "mode" => a.mode = value.unwrap_or_default(),
            "dir" => a.dir = value.unwrap_or_default(),
            "workspace" => a.workspace = value.unwrap_or_default(),
            "agent" => a.agent = value.unwrap_or_default(),
            "agent-name" => a.agent_name = value.unwrap_or_default(),
            "cli" => a.cli = value.unwrap_or_default(),
            "task" => a.task = value.unwrap_or_default(),
            "task-root" => a.task_root = value.unwrap_or_default(),
            "workdir" => a.workdir = value.unwrap_or_default(),
            "home" => a.home = value.unwrap_or_default(),
            _ => {}
        }
        i += 1;
    }
    a
}

fn session_hints(a: &Args, env: &BTreeMap<String, String>) -> Vec<String> {
    let mut hints = Vec::new();
    if a.cli == "claude" {
        hints.push(
            Path::new(&a.home)
                .join(".claude")
                .join("projects")
                .join(claude_slug(&a.workdir))
                .to_string_lossy()
                .into_owned(),
        );
    } else if a.cli == "codex"
        && let Some(codex_home) = env.get("CODEX_HOME").filter(|s| !s.is_empty())
    {
        hints.push(
            realpath(&Path::new(codex_home).join("sessions"))
                .to_string_lossy()
                .into_owned(),
        );
    }
    for s in &a.sessions {
        if s.starts_with('/') {
            hints.push(realpath(Path::new(s)).to_string_lossy().into_owned());
        }
    }
    hints
}

fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl(&path, out);
        } else if name.ends_with(".jsonl") && path.is_file() {
            out.push(path);
        }
    }
}

fn newest_session(hints: &[String]) -> Option<String> {
    let mut files: Vec<PathBuf> = Vec::new();
    for h in hints {
        let path = Path::new(h);
        if path.is_file() {
            files.push(path.to_path_buf());
        } else if path.is_dir() {
            collect_jsonl(path, &mut files);
        }
    }
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for f in files {
        let Ok(meta) = std::fs::metadata(&f) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
            best = Some((mtime, f));
        }
    }
    best.map(|(_, f)| f.to_string_lossy().into_owned())
}

fn read_tail(path: &str) -> Result<Vec<Value>, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let start = size.saturating_sub(MAX_TAIL_BYTES);
    use std::io::{Read, Seek, SeekFrom};
    f.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).map_err(|e| e.to_string())?;
    let mut lines: Vec<&[u8]> = data.split(|b| *b == b'\n').collect();
    if size > MAX_TAIL_BYTES && !lines.is_empty() {
        lines.remove(0);
    }
    let mut out = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(line) {
            out.push(Value::Object(obj));
        }
    }
    Ok(out)
}

fn text_of(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_string();
    }
    let mut parts = Vec::new();
    if let Some(arr) = content.as_array() {
        for p in arr {
            let Some(p) = p.as_object() else {
                continue;
            };
            if let Some(t) = p.get("type").and_then(Value::as_str)
                && matches!(t, "text" | "input_text" | "output_text")
                && p.get("text").is_some_and(is_truthy)
            {
                parts.push(py_str(p.get("text").unwrap()));
            }
        }
    }
    parts.join("\n")
}

fn tools_of(content: &Value, payload: &Map<String, Value>) -> Vec<(String, Map<String, Value>)> {
    let mut calls = Vec::new();
    if let Some(arr) = content.as_array() {
        for p in arr {
            let Some(p) = p.as_object() else {
                continue;
            };
            if let Some(t) = p.get("type").and_then(Value::as_str)
                && matches!(t, "tool_use" | "toolCall" | "tool_call")
            {
                let args = p
                    .get("input")
                    .filter(|v| is_truthy(v))
                    .or_else(|| p.get("arguments").filter(|v| is_truthy(v)))
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let name = p
                    .get("name")
                    .filter(|v| is_truthy(v))
                    .map(py_str)
                    .unwrap_or_else(|| "tool".into());
                let args = args.as_object().cloned().unwrap_or_default();
                calls.push((name, args));
            }
        }
    }
    if let Some(t) = payload.get("type").and_then(Value::as_str)
        && matches!(t, "function_call" | "custom_tool_call")
    {
        let raw = payload
            .get("arguments")
            .filter(|v| is_truthy(v))
            .or_else(|| payload.get("input").filter(|v| is_truthy(v)))
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let args = if let Some(s) = raw.as_str() {
            match serde_json::from_str::<Value>(s) {
                Ok(v) => v.as_object().cloned().unwrap_or_default(),
                Err(_) => {
                    let mut m = Map::new();
                    m.insert("input".into(), Value::String(s.to_string()));
                    m
                }
            }
        } else {
            raw.as_object().cloned().unwrap_or_default()
        };
        let name = payload
            .get("name")
            .filter(|v| is_truthy(v))
            .map(py_str)
            .unwrap_or_else(|| "tool".into());
        calls.push((name, args));
    }
    calls
}

type Session = (Vec<(String, String)>, Vec<String>);

fn parse_session(path: &str) -> Result<Session, String> {
    let mut messages = Vec::new();
    let mut files: Vec<String> = Vec::new();
    for obj in read_tail(path)? {
        let Some(obj_map) = obj.as_object() else {
            continue;
        };
        let mut payload = obj_map
            .get("payload")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let message = obj_map
            .get("message")
            .and_then(Value::as_object)
            .filter(|m| !m.is_empty())
            .cloned();
        let msg: Map<String, Value> = if let Some(m) = message {
            m
        } else if !payload.is_empty() {
            payload.clone()
        } else {
            obj_map.clone()
        };
        if payload.is_empty() {
            payload = Map::new();
        }
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        let content = msg.get("content").cloned().unwrap_or(Value::Null);
        for (name, args) in tools_of(&content, &payload) {
            let target = ["file_path", "path", "notebook_path"]
                .iter()
                .find_map(|k| args.get(*k).and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            let lower = name.to_lowercase();
            if !target.is_empty()
                && ["edit", "write", "patch", "create"]
                    .iter()
                    .any(|w| lower.contains(w))
                && !files.contains(&target)
            {
                files.push(target.clone());
            }
            let summary = if !target.is_empty() {
                target.clone()
            } else {
                ["command", "cmd", "input"]
                    .iter()
                    .find_map(|k| args.get(*k).filter(|v| is_truthy(v)).map(py_str))
                    .unwrap_or_default()
            };
            let summary: String = summary.chars().take(200).collect();
            let line = format!("{name}: {summary}")
                .trim_end_matches([':', ' '])
                .to_string();
            messages.push(("tool".into(), line));
        }
        if role == "user" || role == "assistant" {
            let text = text_of(&content);
            let text = text.trim();
            if !text.is_empty()
                && !text.starts_with("<environment_context>")
                && !text.starts_with("<user_instructions>")
                && !text.starts_with("# AGENTS.md")
            {
                messages.push((role.to_string(), text.to_string()));
            }
        }
    }
    Ok((messages, files))
}

fn git_output(repo: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_lines(workdir: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(workdir) else {
        return Vec::new();
    };
    let mut repos: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.join(".git").exists())
        .collect();
    repos.sort();
    repos.truncate(10);
    let mut lines = Vec::new();
    for repo in repos {
        let branch = git_output(&repo, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap_or_default()
            .trim()
            .to_string();
        let dirty = git_output(
            &repo,
            &["status", "--porcelain", "--untracked-files=normal"],
        )
        .map(|s| s.lines().count())
        .unwrap_or(0);
        let state = if dirty > 0 {
            format!("{dirty} uncommitted change(s)")
        } else {
            "clean".into()
        };
        let branch = if branch.is_empty() {
            "?"
        } else {
            branch.as_str()
        };
        lines.push(format!(
            "- `{}`: branch `{branch}`, {state}",
            repo.to_string_lossy()
        ));
    }
    lines
}

fn val_string(prev: &Map<String, Value>, key: &str) -> String {
    match prev.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(v) if is_truthy(v) => py_str(v),
        _ => "None".into(),
    }
}

fn opt_string(prev: &Map<String, Value>, key: &str) -> String {
    match prev.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(v) if is_truthy(v) => py_str(v),
        _ => String::new(),
    }
}

fn first_truthy(prev: &Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(v) = prev.get(*key)
            && is_truthy(v)
        {
            return py_str(v);
        }
    }
    "None".into()
}

fn make_dirs(dir: &Path) -> Result<(), String> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| e.to_string())
}

fn handoff(a: &Args, prev: &Map<String, Value>, out_dir: &str) -> Result<Vec<String>, String> {
    make_dirs(Path::new(out_dir))?;
    let prev_sessions: Vec<String> = prev
        .get("sessions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let session = newest_session(&prev_sessions);
    let (messages, files) = match &session {
        Some(s) => parse_session(s)?,
        None => (Vec::new(), Vec::new()),
    };
    let prev_workdir = opt_string(prev, "workdir");
    let workdir_ok = !prev_workdir.is_empty() && Path::new(&prev_workdir).is_dir();
    let same_dir = if workdir_ok {
        realpath(Path::new(&prev_workdir)) == realpath(Path::new(&a.workdir))
    } else {
        false
    };
    let mut md: Vec<String> = vec![
        "# Handoff from the previous agent on this issue".into(),
        String::new(),
        format!(
            "Generated by the machine when this task started ({} UTC).",
            clock::utc_minute(clock::now())
        ),
        format!(
            "The previous run of this issue on this machine was agent **{}** (`{}`, CLI `{}`, task `{}`, started {}). Its conversation is not resumed in this session; the essentials are below. Issue comments remain the authoritative history.",
            first_truthy(prev, &["agent_name", "agent_id"]),
            val_string(prev, "agent_id"),
            val_string(prev, "cli"),
            val_string(prev, "task_id"),
            val_string(prev, "started_at"),
        ),
        String::new(),
        "## Workdir".into(),
        String::new(),
    ];
    if same_dir {
        md.push(format!("Same workdir as now: `{prev_workdir}`."));
    } else if workdir_ok {
        md.push(format!(
            "Mounted **read-only** at `{prev_workdir}`: copy or cherry-pick what you need from it."
        ));
    } else {
        md.push(format!(
            "`{prev_workdir}` no longer exists on this machine (cleaned up)."
        ));
    }
    if workdir_ok {
        let repos = git_lines(&prev_workdir);
        if !repos.is_empty() {
            md.push(String::new());
            md.push("Repositories (commits are in the shared repo cache; `multica repo checkout <url> --ref <branch>`):".into());
            md.push(String::new());
            md.extend(repos);
        }
    }
    if !files.is_empty() {
        md.push(String::new());
        md.push("## Files it edited".into());
        md.push(String::new());
        let start = files.len().saturating_sub(50);
        for f in &files[start..] {
            md.push(format!("- `{f}`"));
        }
    }
    md.push(String::new());
    md.push("## Conversation (last messages, secrets redacted)".into());
    md.push(String::new());
    match &session {
        None => md.push(format!(
            "No session transcript found for CLI `{}` (OpenCode keeps sessions in SQLite).",
            val_string(prev, "cli")
        )),
        Some(session_path) => {
            let start = messages.len().saturating_sub(MAX_MESSAGES);
            for (role, text) in &messages[start..] {
                let mut text = redact(text);
                if text.chars().count() > MAX_CHARS {
                    text = format!("{} …", text.chars().take(MAX_CHARS).collect::<String>());
                }
                if role == "tool" {
                    md.push(format!("- _{text}_"));
                    md.push(String::new());
                } else {
                    md.push(format!("**{role}:**"));
                    md.push(String::new());
                    md.push(text);
                    md.push(String::new());
                }
            }
            if a.mode == "transcript" {
                let ext = Path::new(session_path)
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy()))
                    .unwrap_or_default();
                let dst = Path::new(out_dir).join(format!("transcript{ext}"));
                std::fs::copy(session_path, &dst).map_err(|e| e.to_string())?;
                std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| e.to_string())?;
                md.push(String::new());
                md.push(format!(
                    "Full raw transcript (not redacted): `{}`.",
                    dst.to_string_lossy()
                ));
            }
        }
    }
    let handoff_md = Path::new(out_dir).join("HANDOFF.md");
    std::fs::write(&handoff_md, format!("{}\n", md.join("\n").trim_end()))
        .map_err(|e| e.to_string())?;
    let pointer = format!(
        "\n\n{MARKER}\n## Handoff from a previous agent\n\nAnother agent ({}, {}) worked on this issue before you on this machine. Read `{}` before starting.\n",
        first_truthy(prev, &["agent_name", "agent_id"]),
        val_string(prev, "cli"),
        handoff_md.to_string_lossy()
    );
    for name in ["CLAUDE.md", "AGENTS.md"] {
        let path = Path::new(&a.workdir).join(name);
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        if !text.contains(MARKER) {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .map_err(|e| e.to_string())?;
            f.write_all(pointer.as_bytes()).map_err(|e| e.to_string())?;
        }
    }
    if workdir_ok && !same_dir {
        Ok(vec![format!("ro {prev_workdir}")])
    } else {
        Ok(Vec::new())
    }
}

fn run(a: &Args) -> Result<(), String> {
    if !matches!(a.mode.as_str(), "summary" | "transcript")
        || !ID_RE.is_match(&a.workspace)
        || !ID_RE.is_match(&a.agent)
    {
        return Ok(());
    }
    let Some(issue) = issue_of(&a.task_root, &a.workdir) else {
        return Ok(());
    };
    let ledger_dir = Path::new(&a.dir).join(&a.workspace);
    make_dirs(&ledger_dir)?;
    let ledger = ledger_dir.join(format!("{issue}.json"));
    let env: BTreeMap<String, String> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let entry = json!({
        "agent_id": a.agent,
        "agent_name": a.agent_name,
        "cli": a.cli,
        "task_id": a.task,
        "task_root": a.task_root,
        "workdir": a.workdir,
        "sessions": session_hints(a, &env),
        "started_at": clock::utc_z(clock::now()),
    });
    let prev = {
        let lock_path = format!("{}.lock", ledger.to_string_lossy());
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&lock_path)
            .map_err(|e| e.to_string())?;
        use std::os::unix::io::AsRawFd;
        unsafe {
            libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX);
        }
        let mut runs: Vec<Value> = std::fs::read_to_string(&ledger)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let prev = runs
            .iter()
            .rev()
            .find(|r| {
                r.as_object().is_some_and(|o| {
                    o.get("task_id").and_then(Value::as_str) != Some(a.task.as_str())
                })
            })
            .and_then(Value::as_object)
            .cloned();
        runs.retain(|r| {
            r.as_object()
                .is_some_and(|o| o.get("task_id").and_then(Value::as_str) != Some(a.task.as_str()))
        });
        runs.push(entry);
        if runs.len() > MAX_RUNS {
            let start = runs.len() - MAX_RUNS;
            runs.drain(..start);
        }
        let tmp = format!("{}.tmp", ledger.to_string_lossy());
        let text = serde_json::to_string_pretty(&Value::Array(runs)).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &ledger).map_err(|e| e.to_string())?;
        drop(lock_file);
        prev
    };
    let Some(prev) = prev else {
        return Ok(());
    };
    if prev.get("agent_id").and_then(Value::as_str) == Some(a.agent.as_str())
        && prev.get("cli").and_then(Value::as_str) == Some(a.cli.as_str())
    {
        return Ok(());
    }
    let out_dir = Path::new(&a.task_root).join("handoff");
    let lines = handoff(a, &prev, &out_dir.to_string_lossy())?;
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

pub fn main_handoff(args: Vec<String>) {
    let a = parse_args(&args);
    if let Err(e) = run(&a) {
        eprintln!("handoff: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets() {
        let text = "GH_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123 and Authorization: Bearer abcdefghijklmnopqrstuvwxyz";
        let out = redact(text);
        assert!(!out.contains("ghp_abcdefghijklmnopqrstuvwxyz0123"), "{out}");
        assert!(out.contains("GH_TOKEN=[redacted]"), "{out}");
        assert!(!out.contains("abcdefghijklmnopqrstuvwxyz"));
    }

    #[test]
    fn parses_pi_session_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let content = [
            r#"{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"agent1 was here GH_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123"},{"type":"tool_use","name":"Edit","input":{"file_path":"/repo/a.py"}}]}}"#,
            r#"{"type":"message","message":{"role":"user","content":"next"}}"#,
        ]
        .join("\n");
        std::fs::write(&path, content).unwrap();
        let (messages, files) = parse_session(path.to_str().unwrap()).unwrap();
        assert_eq!(files, ["/repo/a.py"]);
        assert!(
            messages
                .iter()
                .any(|(r, t)| r == "assistant" && t.contains("agent1 was here"))
        );
        let md = redact(&messages[0].1);
        assert!(!md.contains("ghp_"));
    }

    #[test]
    fn claude_slugs_and_ids() {
        assert_eq!(claude_slug("/data/ws/a_b"), "-data-ws-a-b");
        assert!(ID_RE.is_match("issue1"));
        assert!(!ID_RE.is_match("bad/issue"));
    }
}
