#!/usr/bin/env bash
# Safe local release installer for UnTread v0.30 (macOS).
# Builds release binaries, backs up ~/.local/share/ut-rs/bin -> bin.prev, swaps binaries atomically,
# restarts launchd services, verifies `ut status`, and rolls back automatically on failure.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
UT_RS_ROOT="${UT_RS_ROOT:-$HOME/.local/share/ut-rs}"
BIN_DIR="$UT_RS_ROOT/bin"
PREV_DIR="$UT_RS_ROOT/bin.prev"
UT_HOME="${UT_HOME:-$UT_RS_ROOT/home}"
APP_BUNDLE="${APP_BUNDLE:-$HOME/Applications/UnTread.app}"
UID_NUM="$(id -u)"

SKIP_BUILD=0
SKIP_APP=0
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=1 ;;
    --skip-app) SKIP_APP=1 ;;
    -h|--help)
      echo "Usage: $0 [--skip-build] [--skip-app]"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 2
      ;;
  esac
done

COMMIT_SHA="$(git -C "$REPO_ROOT" rev-parse --short HEAD)"
echo "[install-v030] repo=$REPO_ROOT commit=$COMMIT_SHA"

if [ "$SKIP_BUILD" -eq 0 ]; then
  echo "[install-v030] building release binaries..."
  cargo build --manifest-path "$REPO_ROOT/Cargo.toml" --release \
    -p ut-hub --bin ut --bin ut-hub \
    -p ut-node --bin ut-node \
    -p ut-app --bin ut-app
fi

TARGET_DIR="$REPO_ROOT/target/release"
for b in ut ut-hub ut-node ut-app; do
  if [ ! -x "$TARGET_DIR/$b" ]; then
    echo "[install-v030] missing binary: $TARGET_DIR/$b" >&2
    exit 1
  fi
done

mkdir -p "$BIN_DIR"
rm -rf "$PREV_DIR"
mkdir -p "$PREV_DIR"
for f in ut ut-hub ut-node ut-app COMMIT; do
  if [ -e "$BIN_DIR/$f" ]; then
    cp -a "$BIN_DIR/$f" "$PREV_DIR/$f"
  fi
done

install_set() {
  local src="$1"
  for b in ut ut-hub ut-node ut-app; do
    if [ -x "$src/$b" ]; then
      cp "$src/$b" "$BIN_DIR/$b.new"
      chmod +x "$BIN_DIR/$b.new"
      mv -f "$BIN_DIR/$b.new" "$BIN_DIR/$b"
    fi
  done
  if [ "$SKIP_APP" -eq 0 ] && [ -d "$APP_BUNDLE/Contents/MacOS" ] && [ -x "$BIN_DIR/ut-app" ]; then
    cp "$BIN_DIR/ut-app" "$APP_BUNDLE/Contents/MacOS/ut-app.new"
    chmod +x "$APP_BUNDLE/Contents/MacOS/ut-app.new"
    mv -f "$APP_BUNDLE/Contents/MacOS/ut-app.new" "$APP_BUNDLE/Contents/MacOS/ut-app"
  fi
}

restart_services() {
  launchctl kickstart -k "gui/$UID_NUM/com.untread.rs.hub" >/dev/null 2>&1 || true
  sleep 1
  launchctl kickstart -k "gui/$UID_NUM/com.untread.rs.node" >/dev/null 2>&1 || true
}

wait_healthy() {
  local i
  for i in 1 2 3 4 5 6 7 8 9 10; do
    if UT_HOME="$UT_HOME" "$BIN_DIR/ut" status 2>/dev/null | grep -q "hub      running"; then
      return 0
    fi
    sleep 1
  done
  return 1
}

echo "[install-v030] swapping binaries..."
install_set "$TARGET_DIR"
printf '%s\n' "$COMMIT_SHA" > "$BIN_DIR/COMMIT"

echo "[install-v030] restarting hub & node..."
restart_services

if wait_healthy; then
  echo "[install-v030] healthy! Installed $COMMIT_SHA (rollback backup kept at $PREV_DIR)"
  UT_HOME="$UT_HOME" "$BIN_DIR/ut" status
  exit 0
fi

echo "[install-v030] ERROR: hub failed health check within 10s, rolling back to $PREV_DIR!" >&2
install_set "$PREV_DIR"
if [ -f "$PREV_DIR/COMMIT" ]; then
  cp -a "$PREV_DIR/COMMIT" "$BIN_DIR/COMMIT"
fi
restart_services
if wait_healthy; then
  echo "[install-v030] rollback succeeded." >&2
else
  echo "[install-v030] CRITICAL: rollback health check also failed; inspect $UT_RS_ROOT/logs/hub.err" >&2
fi
exit 1
