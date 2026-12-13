# shellcheck shell=bash
# multica-fleet additions to the entrypoint.

# Docker data on a block volume (overlay2 does not work on virtio-fs under Kata): format
# $FLEET_DOCKER_DEVICE as ext4 on first use and mount it at $DIND_DATA_ROOT. Root phase only.
fleet_docker_disk() {
  local dev=${FLEET_DOCKER_DEVICE:-}
  [ -n "$dev" ] || return 0
  if [ "$DIND_MODE" = off ]; then return 0; fi
  if [ ! -b "$dev" ]; then
    warn "FLEET_DOCKER_DEVICE=$dev is not a block device: Docker data stays on /data"
    return 0
  fi
  mkdir -p "$DIND_DATA_ROOT"
  if mountpoint -q "$DIND_DATA_ROOT"; then return 0; fi
  if ! blkid "$dev" >/dev/null 2>&1; then
    log "formatting $dev (ext4) for Docker data"
    mkfs.ext4 -q -L docker -E lazy_itable_init=1,lazy_journal_init=1 "$dev"
  fi
  # grow the filesystem if the volume was expanded
  e2fsck -p "$dev" >/dev/null 2>&1 || :
  resize2fs "$dev" >/dev/null 2>&1 || :
  mount -o noatime "$dev" "$DIND_DATA_ROOT"
  log "Docker data on $dev ($(df -h --output=size "$DIND_DATA_ROOT" | tail -1 | tr -d ' '))"
}

# Known agent CLIs of this image and the daemon variables that locate them. A MULTICA_*_PATH that
# points to a missing absolute path makes the daemon skip the CLI (no PATH fallback).
declare -A FLEET_CLI_VARS=(
  [claude]=MULTICA_CLAUDE_PATH
  [codex]=MULTICA_CODEX_PATH
  [opencode]=MULTICA_OPENCODE_PATH
  [pi]=MULTICA_PI_PATH
  [omp]=MULTICA_OMP_PATH
)

# Offer only the CLIs in $FLEET_MACHINE_CLIS (comma list) to the daemon; empty: all.
fleet_select_clis() {
  local want=${FLEET_MACHINE_CLIS:-} cli
  [ -n "$want" ] || return 0
  for cli in "${!FLEET_CLI_VARS[@]}"; do
    case ",${want// /}," in
      *",$cli,"*) ;;
      *) export "${FLEET_CLI_VARS[$cli]}=/nonexistent/fleet-disabled/$cli" ;;
    esac
  done
  log "CLIs offered to the daemon: $want"
}
