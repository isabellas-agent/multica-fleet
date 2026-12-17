#!/usr/bin/env python3
"""Session handoff between the agents of one Multica issue on one machine (HOME-44).

Called by agent-sandbox (as the runner, outside bubblewrap) before every task. Multica resumes a
session only for the same (agent, issue); another agent on the same issue starts with a fresh
workdir, a fresh session and its own per-agent home. This script:

1. keeps a ledger per Multica workspace and issue: <dir>/<workspace>/<issue>.json, the runs on this
   machine (agent, CLI, task, workdir, where the CLI keeps its session) — not reachable from tasks;
2. when the previous run of the issue was another agent (or the same agent with another CLI), writes
   <task root>/handoff/HANDOFF.md (the predecessor, its repos/branches, files it touched and the tail
   of its conversation, secrets redacted), in mode `transcript` also a copy of the raw session file,
   and appends a pointer to the per-task CLAUDE.md / AGENTS.md;
3. prints `ro <path>` for the predecessor's workdir, which agent-sandbox binds read-only.

Never fails a task: every error ends in exit 0 with nothing printed.

usage: handoff.py --mode summary|transcript --dir DIR --workspace ID --agent ID --agent-name NAME
                  --cli CLI --task ID --task-root DIR --workdir DIR --home DIR [--session PATH]...
"""

import argparse
import datetime as dt
import fcntl
import glob
import json
import os
import re
import shutil
import subprocess
import sys

MAX_RUNS = 50  # ledger entries kept per issue
MAX_MESSAGES = 40  # conversation tail in HANDOFF.md
MAX_CHARS = 1500  # per message
MAX_TAIL_BYTES = 8 << 20  # read at most the last 8 MiB of a session file
MARKER = "<!-- fleet-handoff -->"
ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,128}$")

SECRET_RES = [
    re.compile(p)
    for p in (
        r"\b(mat|mul|ghp|gho|ghs|ghu|github_pat|glpat|xox[abpr]|sk|sk-ant|AKIA)[-_][A-Za-z0-9_\-]{12,}",
        r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=\-]{16,}",
        r"(?i)\b([A-Z0-9_]*(TOKEN|SECRET|PASSW(OR)?D?|API_?KEY|ACCESS_?KEY|PRIVATE_?KEY|CREDENTIAL)[A-Z0-9_]*)"
        r"(\s*[=:]\s*)[\"']?[^\s\"']{6,}",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
    )
]


def redact(text: str) -> str:
    for i, rx in enumerate(SECRET_RES):
        if i == 2:
            text = rx.sub(lambda m: f"{m.group(1)}{m.group(4)}[redacted]", text)
        else:
            text = rx.sub("[redacted]", text)
    return text


def claude_slug(path: str) -> str:
    return re.sub(r"[^A-Za-z0-9]", "-", path)


def issue_of(task_root: str, workdir: str) -> str | None:
    for path in (
        os.path.join(workdir, ".multica", "daemon_task_context.json"),
        os.path.join(task_root, ".managed_env.json"),
    ):
        try:
            with open(path, encoding="utf-8") as f:
                issue = json.load(f).get("issue_id") or ""
        except (OSError, ValueError, AttributeError):
            continue
        if ID_RE.match(issue):
            return issue
    return None


def session_hints(a: argparse.Namespace) -> list[str]:
    """Files or directories where this run's CLI keeps its session."""
    hints = []
    if a.cli == "claude":
        hints.append(os.path.join(a.home, ".claude", "projects", claude_slug(a.workdir)))
    elif a.cli == "codex" and os.environ.get("CODEX_HOME"):
        # sessions/ links to the per-(agent, issue) store, which outlives the task directory
        hints.append(os.path.realpath(os.path.join(os.environ["CODEX_HOME"], "sessions")))
    hints += [os.path.realpath(p) for p in a.session or [] if p.startswith("/")]
    return hints


def newest_session(hints: list[str]) -> str | None:
    files = []
    for h in hints:
        if os.path.isfile(h):
            files.append(h)
        elif os.path.isdir(h):
            files += glob.glob(os.path.join(h, "**", "*.jsonl"), recursive=True)
    files = [f for f in files if os.path.isfile(f) and os.path.getsize(f) > 0]
    return max(files, key=os.path.getmtime) if files else None


def read_tail(path: str) -> list[dict]:
    with open(path, "rb") as f:
        size = f.seek(0, os.SEEK_END)
        f.seek(max(0, size - MAX_TAIL_BYTES))
        data = f.read()
    lines = data.split(b"\n")
    if size > MAX_TAIL_BYTES:
        lines = lines[1:]  # first line is cut
    out = []
    for line in lines:
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        if isinstance(obj, dict):
            out.append(obj)
    return out


def text_of(content) -> str:
    if isinstance(content, str):
        return content
    parts = []
    for p in content if isinstance(content, list) else []:
        if isinstance(p, dict) and p.get("type") in ("text", "input_text", "output_text") and p.get("text"):
            parts.append(str(p["text"]))
    return "\n".join(parts)


FILE_KEYS = ("file_path", "path", "notebook_path")


def tools_of(content, payload: dict) -> list[tuple[str, dict]]:
    calls = []
    for p in content if isinstance(content, list) else []:
        if isinstance(p, dict) and p.get("type") in ("tool_use", "toolCall", "tool_call"):
            args = p.get("input") or p.get("arguments") or {}
            calls.append((str(p.get("name") or "tool"), args if isinstance(args, dict) else {}))
    if payload.get("type") in ("function_call", "custom_tool_call"):
        args = payload.get("arguments") or payload.get("input") or {}
        if isinstance(args, str):
            try:
                args = json.loads(args)
            except ValueError:
                args = {"input": args}
        calls.append((str(payload.get("name") or "tool"), args if isinstance(args, dict) else {}))
    return calls


def parse_session(path: str) -> tuple[list[tuple[str, str]], list[str]]:
    """(role, text) messages and touched files from a Claude Code, Codex or Pi/OMP JSONL session."""
    messages, files = [], []
    for obj in read_tail(path):
        msg = obj.get("message") if isinstance(obj.get("message"), dict) else None
        payload = obj.get("payload") if isinstance(obj.get("payload"), dict) else {}
        msg = msg or payload or obj
        role = msg.get("role")
        content = msg.get("content")
        for name, args in tools_of(content, payload):
            target = next((str(args[k]) for k in FILE_KEYS if isinstance(args.get(k), str)), "")
            if target and re.search(r"(?i)edit|write|patch|create", name) and target not in files:
                files.append(target)
            summary = target or str(args.get("command") or args.get("cmd") or args.get("input") or "")
            messages.append(("tool", f"{name}: {summary[:200]}".rstrip(": ")))
        if role in ("user", "assistant"):
            text = text_of(content).strip()
            # Codex repeats the instructions as user messages; Claude marks tool results as user turns
            if text and not text.startswith(("<environment_context>", "<user_instructions>", "# AGENTS.md")):
                messages.append((role, text))
    return messages, files


def git_lines(workdir: str) -> list[str]:
    lines = []
    for gitfile in sorted(glob.glob(os.path.join(workdir, "*", ".git")))[:10]:
        repo = os.path.dirname(gitfile)
        try:
            branch = subprocess.run(
                ["git", "-C", repo, "rev-parse", "--abbrev-ref", "HEAD"],
                capture_output=True, text=True, timeout=5,
            ).stdout.strip()
            dirty = subprocess.run(
                ["git", "-C", repo, "status", "--porcelain", "--untracked-files=normal"],
                capture_output=True, text=True, timeout=10,
            ).stdout.splitlines()
        except (OSError, subprocess.SubprocessError):
            continue
        state = f"{len(dirty)} uncommitted change(s)" if dirty else "clean"
        lines.append(f"- `{repo}`: branch `{branch or '?'}`, {state}")
    return lines


def handoff(a: argparse.Namespace, prev: dict, out_dir: str) -> list[str]:
    os.makedirs(out_dir, mode=0o700, exist_ok=True)
    session = newest_session(prev.get("sessions") or [])
    messages, files = parse_session(session) if session else ([], [])
    prev_workdir = prev.get("workdir") or ""
    workdir_ok = bool(prev_workdir) and os.path.isdir(prev_workdir)
    same_dir = os.path.realpath(prev_workdir) == os.path.realpath(a.workdir) if workdir_ok else False

    md = [
        "# Handoff from the previous agent on this issue",
        "",
        f"Generated by the machine when this task started ({dt.datetime.now(dt.UTC):%Y-%m-%d %H:%M} UTC).",
        f"The previous run of this issue on this machine was agent **{prev.get('agent_name') or prev.get('agent_id')}**"
        f" (`{prev.get('agent_id')}`, CLI `{prev.get('cli')}`, task `{prev.get('task_id')}`,"
        f" started {prev.get('started_at')}). Its conversation is not resumed in this session;"
        " the essentials are below. Issue comments remain the authoritative history.",
        "",
        "## Workdir",
        "",
    ]
    if same_dir:
        md.append(f"Same workdir as now: `{prev_workdir}`.")
    elif workdir_ok:
        md.append(f"Mounted **read-only** at `{prev_workdir}`: copy or cherry-pick what you need from it.")
    else:
        md.append(f"`{prev_workdir}` no longer exists on this machine (cleaned up).")
    if workdir_ok:
        repos = git_lines(prev_workdir)
        if repos:
            md += ["", "Repositories (commits are in the shared repo cache; `multica repo checkout <url> --ref <branch>`):", ""]
            md += repos
    if files:
        md += ["", "## Files it edited", ""] + [f"- `{f}`" for f in files[-50:]]
    md += ["", "## Conversation (last messages, secrets redacted)", ""]
    if not session:
        md.append(f"No session transcript found for CLI `{prev.get('cli')}` (OpenCode keeps sessions in SQLite).")
    else:
        for role, text in messages[-MAX_MESSAGES:]:
            text = redact(text)
            if len(text) > MAX_CHARS:
                text = text[:MAX_CHARS] + " …"
            if role == "tool":
                md += [f"- _{text}_", ""]
            else:
                md += [f"**{role}:**", "", text, ""]
        if a.mode == "transcript":
            dst = os.path.join(out_dir, "transcript" + os.path.splitext(session)[1])
            shutil.copyfile(session, dst)
            os.chmod(dst, 0o600)
            md += ["", f"Full raw transcript (not redacted): `{dst}`."]
    with open(os.path.join(out_dir, "HANDOFF.md"), "w", encoding="utf-8") as f:
        f.write("\n".join(md).rstrip() + "\n")

    pointer = (
        f"\n\n{MARKER}\n## Handoff from a previous agent\n\nAnother agent "
        f"({prev.get('agent_name') or prev.get('agent_id')}, {prev.get('cli')}) worked on this issue before "
        f"you on this machine. Read `{os.path.join(out_dir, 'HANDOFF.md')}` before starting.\n"
    )
    for name in ("CLAUDE.md", "AGENTS.md"):
        path = os.path.join(a.workdir, name)
        if not os.path.isfile(path):
            continue
        with open(path, "r+", encoding="utf-8") as f:
            if MARKER not in f.read():
                f.write(pointer)
    return [f"ro {prev_workdir}"] if workdir_ok and not same_dir else []


def main() -> int:
    p = argparse.ArgumentParser()
    for opt in ("mode", "dir", "workspace", "agent", "agent-name", "cli", "task", "task-root", "workdir", "home"):
        p.add_argument("--" + opt, default="")
    p.add_argument("--session", action="append")
    a = p.parse_args()
    if a.mode not in ("summary", "transcript") or not ID_RE.match(a.workspace) or not ID_RE.match(a.agent):
        return 0
    issue = issue_of(a.task_root, a.workdir)
    if not issue:
        return 0  # chat, autopilot or a daemon without the context file
    os.makedirs(os.path.join(a.dir, a.workspace), mode=0o700, exist_ok=True)
    ledger = os.path.join(a.dir, a.workspace, issue + ".json")
    entry = {
        "agent_id": a.agent,
        "agent_name": a.agent_name,
        "cli": a.cli,
        "task_id": a.task,
        "task_root": a.task_root,
        "workdir": a.workdir,
        "sessions": session_hints(a),
        "started_at": dt.datetime.now(dt.UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
    }
    with open(ledger + ".lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            with open(ledger, encoding="utf-8") as f:
                runs = json.load(f)
            runs = runs if isinstance(runs, list) else []
        except (OSError, ValueError):
            runs = []
        # the previous *other* task; a task started again (same id) is not a predecessor of itself
        prev = next((r for r in reversed(runs) if isinstance(r, dict) and r.get("task_id") != a.task), None)
        runs = [r for r in runs if isinstance(r, dict) and r.get("task_id") != a.task] + [entry]
        tmp = ledger + ".tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(runs[-MAX_RUNS:], f, indent=1)
        os.replace(tmp, ledger)
    if not prev or (prev.get("agent_id") == a.agent and prev.get("cli") == a.cli):
        return 0  # nothing to hand over: Multica resumes the same agent's session itself
    for line in handoff(a, prev, os.path.join(a.task_root, "handoff")):
        print(line)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as e:  # noqa: BLE001 - a handoff problem must never fail the task
        print(f"handoff: {e}", file=sys.stderr)
        sys.exit(0)
