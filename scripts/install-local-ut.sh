#!/usr/bin/env bash
# Install a freshly built `ut` on this Mac and reload the LaunchAgents that exec it.
#
# Why: launchd records a job's code identity (cdhash) at bootstrap. After `ut` is rebuilt and
# copied over, the next interval run is refused and the job sits at exit 78 (EX_CONFIG) until it
# is booted out and bootstrapped again. This script makes "replace + reload" one atomic step.
#
#   scripts/install-local-ut.sh [--bin target/release/ut] [--dest ~/.local/bin/ut] [--dry-run]
#   scripts/install-local-ut.sh --rollback        # restore the newest backup and reload
#   scripts/install-local-ut.sh --reload-only     # just bootout+bootstrap the agents
#
# Env overrides (tests): LAUNCHCTL, CODESIGN, LAUNCH_AGENTS_DIR, UT_INSTALL_UID, UT_INSTALL_WAIT_SECS, UT_INSTALL_SETTLE_SECS.
set -euo pipefail

BIN="target/release/ut"
DEST="${HOME}/.local/bin/ut"
MODE=install
DRY=0
KEEP=3
LAUNCHCTL="${LAUNCHCTL:-launchctl}"
CODESIGN="${CODESIGN:-codesign}"
AGENTS_DIR="${LAUNCH_AGENTS_DIR:-${HOME}/Library/LaunchAgents}"
UID_="${UT_INSTALL_UID:-$(id -u)}"
WAIT_SECS="${UT_INSTALL_WAIT_SECS:-120}"

while [ $# -gt 0 ]; do
  case "$1" in
    --bin) BIN="$2"; shift 2 ;;
    --dest) DEST="$2"; shift 2 ;;
    --dry-run) DRY=1; shift ;;
    --rollback) MODE=rollback; shift ;;
    --reload-only) MODE=reload; shift ;;
    -h|--help) sed -n '2,13p' "$0"; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

log() { printf '[install-local-ut] %s\n' "$*"; }
run() { if [ "$DRY" = 1 ]; then log "dry-run: $*"; else "$@"; fi; }

# Agents whose launched program *is* the installed binary (`Program` or `ProgramArguments[0]`).
# launchd's code-identity check applies to that program only; a Python job that merely shells out
# to `ut` (or names it in its env) is unaffected and must not be bounced.
plist_field() { # plist, field: label|program
  python3 -I - "$1" "$2" <<'PY' 2>/dev/null
import plistlib, sys
with open(sys.argv[1], "rb") as fh:
    d = plistlib.load(fh)
if sys.argv[2] == "label":
    print(d.get("Label", ""))
else:
    args = d.get("ProgramArguments") or []
    print(d.get("Program") or (args[0] if args else ""))
PY
}

agents_using_dest() {
  local p
  for p in "$AGENTS_DIR"/*.plist; do
    [ -f "$p" ] || continue
    if [ "$(plist_field "$p" program)" = "$DEST" ]; then printf '%s\n' "$p"; fi
  done
  return 0
}

label_of() {
  local l
  l="$(plist_field "$1" label)"
  if [ -n "$l" ]; then printf '%s\n' "$l"; else basename "$1" .plist; fi
}

job_pid() {
  "$LAUNCHCTL" print "gui/${UID_}/$1" 2>/dev/null | awk '$1=="pid"{print $3; exit}'
}

reload_agents() {
  local plists p label pid waited failed=0
  plists="$(agents_using_dest)"
  if [ -z "$plists" ]; then
    log "no LaunchAgents reference ${DEST}; nothing to reload"
    return 0
  fi
  while IFS= read -r p; do
    label="$(label_of "$p")"
    # Let an in-flight run (e.g. a sources sync mid-write) finish instead of killing it.
    waited=0
    while pid="$(job_pid "$label")" && [ -n "$pid" ] && [ "$waited" -lt "$WAIT_SECS" ]; do
      [ "$waited" = 0 ] && log "$label running (pid $pid); waiting up to ${WAIT_SECS}s"
      sleep 2; waited=$((waited + 2))
    done
    run "$LAUNCHCTL" bootout "gui/${UID_}/${label}" 2>/dev/null || true
    if run "$LAUNCHCTL" bootstrap "gui/${UID_}" "$p"; then
      log "reloaded $label"
    else
      log "FAILED to bootstrap $label from $p"; failed=1
    fi
  done <<< "$plists"
  [ "$DRY" = 1 ] && return 0
  # A bootstrapped interval job with RunAtLoad starts at once; give it a moment, then refuse to
  # report success while any of them still shows the stale-identity exit.
  sleep "${UT_INSTALL_SETTLE_SECS:-3}"
  while IFS= read -r p; do
    label="$(label_of "$p")"
    local st
    st="$("$LAUNCHCTL" list 2>/dev/null | awk -v l="$label" '$3==l{print $2}')"
    if [ "$st" = 78 ]; then log "$label still exit 78 after reload"; failed=1; fi
  done <<< "$plists"
  return "$failed"
}

install_bin() {
  [ -x "$BIN" ] || { echo "binary not found or not executable: $BIN" >&2; exit 1; }
  local ver
  ver="$("$BIN" --version)" || { echo "$BIN --version failed; refusing to install" >&2; exit 1; }
  log "installing $ver -> $DEST"
  local dir ts tmp
  dir="$(dirname "$DEST")"; ts="$(date +%Y%m%d-%H%M%S)"
  run mkdir -p "$dir"
  if [ -e "$DEST" ]; then
    run cp -p "$DEST" "${DEST}.bak-${ts}"
    log "backup ${DEST}.bak-${ts}"
  fi
  tmp="${dir}/.ut.install.$$"
  run cp "$BIN" "$tmp"
  run chmod 0755 "$tmp"
  # Fresh ad-hoc signature on the copy so its cdhash is self-consistent on Apple Silicon.
  if command -v "$CODESIGN" >/dev/null 2>&1; then
    run "$CODESIGN" --force --sign - "$tmp" >/dev/null 2>&1 || log "codesign skipped (failed)"
  fi
  # rename(2) in the same dir: no process ever sees a half-written binary.
  run mv -f "$tmp" "$DEST"
  # Keep the newest $KEEP backups only.
  if [ "$DRY" = 0 ]; then
    { ls -1t "${DEST}".bak-* 2>/dev/null || true; } | tail -n +$((KEEP + 1)) | while IFS= read -r old; do rm -f "$old"; done
  fi
}

rollback_bin() {
  local last
  last="$({ ls -1t "${DEST}".bak-* 2>/dev/null || true; } | head -1)"
  [ -n "$last" ] || { echo "no backup found next to $DEST" >&2; exit 1; }
  log "rolling back to $last"
  run cp -p "$last" "${DEST}.rollback.$$"
  run mv -f "${DEST}.rollback.$$" "$DEST"
}

case "$MODE" in
  install) install_bin; reload_agents ;;
  rollback) rollback_bin; reload_agents ;;
  reload) reload_agents ;;
esac
log "done"
