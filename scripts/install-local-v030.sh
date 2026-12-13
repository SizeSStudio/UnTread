#!/bin/sh
# Install locally built v0.30 Rust binaries without killing the invoking agent.
# The detached mode moves launchd restart work into a separate process and keeps a previous
# binary set until the new hub proves healthy.
set -eu

TARGET_DIR="target/debug"
BIN_DIR="${HOME}/.local/share/ut-rs/bin"
APP_BUNDLE="${HOME}/Applications/UnTread.app"
UT_HOME="${HOME}/.local/share/ut-rs/home"
SHA=""
DETACHED=0
SCRIPT_PATH=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")

usage() {
    printf '%s\n' "usage: $0 [--target-dir DIR] [--bin-dir DIR] [--app-bundle APP] [--home DIR] [--sha SHA] [--detached]"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --target-dir) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; TARGET_DIR=$2; shift 2 ;;
        --bin-dir) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; BIN_DIR=$2; shift 2 ;;
        --app-bundle) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; APP_BUNDLE=$2; shift 2 ;;
        --home) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; UT_HOME=$2; shift 2 ;;
        --sha) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; SHA=$2; shift 2 ;;
        --detached) DETACHED=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) printf 'unknown option: %s\n' "$1" >&2; usage >&2; exit 2 ;;
    esac
done

case "$SHA" in
    "") SHA=$(git rev-parse HEAD 2>/dev/null || printf 'dev') ;;
    *[!0-9a-fA-F]*) printf '%s\n' '--sha must be hexadecimal' >&2; exit 2 ;;
esac

if [ "$DETACHED" -eq 1 ] && [ "${UT_LOCAL_DEPLOY_DETACHED:-}" != 1 ]; then
    log_file=${UT_HOME}/logs/install-local-v030.log
    mkdir -p "$(dirname "$log_file")"
    nohup env UT_LOCAL_DEPLOY_DETACHED=1 "$SCRIPT_PATH" --target-dir "$TARGET_DIR" --bin-dir "$BIN_DIR" \
        --app-bundle "$APP_BUNDLE" --home "$UT_HOME" --sha "$SHA" >"$log_file" 2>&1 </dev/null &
    printf 'local deploy detached, log: %s\n' "$log_file"
    exit 0
fi

mkdir -p "$BIN_DIR" "$UT_HOME/logs"
PREV_DIR=${BIN_DIR}/.prev
STAGE_DIR=${BIN_DIR}/.install-$$
mkdir -p "$PREV_DIR" "$STAGE_DIR"
cleanup() { rm -rf "$STAGE_DIR"; }
trap cleanup EXIT HUP INT TERM

copy_binary() {
    name=$1
    src=${TARGET_DIR}/${name}
    [ -x "$src" ] || { printf 'missing executable: %s\n' "$src" >&2; exit 1; }
    cp "$src" "$STAGE_DIR/$name"
    chmod 755 "$STAGE_DIR/$name"
    if command -v codesign >/dev/null 2>&1; then
        codesign --force --sign - "$STAGE_DIR/$name" >/dev/null
    fi
}

for name in ut-hub ut-node ut; do copy_binary "$name"; done

# Preserve the complete current binary set, including files that this build does not replace.
for name in ut-hub ut-node ut; do
    if [ -e "$BIN_DIR/$name" ]; then cp -p "$BIN_DIR/$name" "$PREV_DIR/$name"; fi
done
if [ -f "$BIN_DIR/COMMIT" ]; then cp -p "$BIN_DIR/COMMIT" "$PREV_DIR/COMMIT"; fi
for name in ut-hub ut-node ut; do mv "$STAGE_DIR/$name" "$BIN_DIR/$name"; done
printf '%s\n' "$SHA" > "$STAGE_DIR/COMMIT"
mv "$STAGE_DIR/COMMIT" "$BIN_DIR/COMMIT"

PLIST=""
if [ -d "$APP_BUNDLE/Contents" ]; then
    PLIST=$APP_BUNDLE/Contents/Info.plist
    if [ -f "$PLIST" ] && command -v /usr/libexec/PlistBuddy >/dev/null 2>&1; then
        cp -p "$PLIST" "$PREV_DIR/Info.plist"
        /usr/libexec/PlistBuddy -c "Set :CFBundleVersion $SHA" "$PLIST" 2>/dev/null || \
            /usr/libexec/PlistBuddy -c "Add :CFBundleVersion string $SHA" "$PLIST"
    fi
fi

restart_service() {
    label=$1
    launchctl kickstart -k "gui/$(id -u)/$label" 2>/dev/null || \
        launchctl stop "$label" 2>/dev/null || true
}

restart_services() {
    restart_service com.untread.rs.hub
    restart_service com.untread.rs.node
}

healthy() {
    UT_HOME="$UT_HOME" "$BIN_DIR/ut" status 2>/dev/null | grep -Eiq '^hub[[:space:]]+running'
}

rollback() {
    printf '%s\n' 'health check failed, restoring previous binaries' >&2
    for name in ut-hub ut-node ut; do
        [ -f "$PREV_DIR/$name" ] && cp -p "$PREV_DIR/$name" "$BIN_DIR/$name"
    done
    [ -f "$PREV_DIR/COMMIT" ] && cp -p "$PREV_DIR/COMMIT" "$BIN_DIR/COMMIT"
    [ -n "$PLIST" ] && [ -f "$PREV_DIR/Info.plist" ] && cp -p "$PREV_DIR/Info.plist" "$PLIST"
    restart_services
    exit 1
}

restart_services
n=0
while [ "$n" -lt 20 ]; do
    if healthy; then
        printf 'local deploy healthy: %s\n' "$SHA"
        exit 0
    fi
    n=$((n + 1))
    sleep 1
done
rollback
