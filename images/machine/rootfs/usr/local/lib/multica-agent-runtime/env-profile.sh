# shellcheck shell=bash
# Env profiles: sets of variables and MCP servers, managed in the web UI (Profiles view) or declared in
# $AGENT_PROFILES_DIR (ConfigMap / Secret), and applied to a task when its
# environment names them in AGENT_ENV_PROFILE, or when the agents map ($AGENT_PROFILES_DIR/agents.map,
# written by the multica-fleet portal) has an entry for the task's MULTICA_AGENT_ID. Always on: every CLI's MULTICA_<CLI>_PATH is wrapped with the profile-bin shim,
# which execs what MULTICA_<CLI>_PATH was before (the cold-resume guard, the sandbox shim, a custom
# path or the real CLI). Runs last, after setup_sandbox and setup_cold_resume, so the profile
# variables reach both.
PROFILE_SHIMS=/usr/local/lib/multica-agent-runtime/profile-bin

setup_env_profiles() {
  local state=${WEBUI_STATE_DIR:-$HOME/.local/state/multica-webui} cli var next wrapped=()
  # absolute paths: the web UI (also in another container of the pod) writes them, the shim reads them
  agent_env AGENT_ENV_PROFILES_FILE "${AGENT_ENV_PROFILES_FILE:-$state/env-profiles.json}"
  agent_env AGENT_ENV_PROFILE_EVENTS "${AGENT_ENV_PROFILE_EVENTS:-$state/env-profile-events.jsonl}"
  for cli in claude codex opencode pi omp; do
    command -v "$cli" >/dev/null || continue
    var=MULTICA_${cli^^}_PATH
    next=${!var:-}
    [ "$next" = "$PROFILE_SHIMS/$cli" ] && continue # already wrapped (the entrypoint ran twice)
    [ -n "$next" ] || next=$(command -v "$cli")
    export "ENV_PROFILE_NEXT_${cli^^}=$next" "$var=$PROFILE_SHIMS/$cli"
    wrapped+=("$cli")
  done
  agent_env AGENT_PROFILES_DIR "${AGENT_PROFILES_DIR:-/etc/multica-agent-runtime/profiles}"
  local declared=0
  [ -d "$AGENT_PROFILES_DIR" ] && declared=$(find "$AGENT_PROFILES_DIR" -maxdepth 1 -name '*.json' ! -name '.*' | wc -l)
  log "env profiles: ${wrapped[*]:-no CLI} (per agent from $AGENT_PROFILES_DIR/agents.map by MULTICA_AGENT_ID, or AGENT_ENV_PROFILE=<name>; profiles in $AGENT_ENV_PROFILES_FILE and $declared declarative file(s) in $AGENT_PROFILES_DIR)"
}
