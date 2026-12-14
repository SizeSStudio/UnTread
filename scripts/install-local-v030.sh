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
SIGN_IDENTITY="${UT_MAC_SIGN_IDENTITY:-}"
DETACHED=0
RESTART_APP=0
SCRIPT_PATH=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")

usage() {
    printf '%s\n' "usage: $0 [--target-dir DIR] [--bin-dir DIR] [--app-bundle APP] [--home DIR] [--sha SHA] [--sign-identity ID] [--restart-app] [--detached]"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --target-dir) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; TARGET_DIR=$2; shift 2 ;;
        --bin-dir) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; BIN_DIR=$2; shift 2 ;;
        --app-bundle) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; APP_BUNDLE=$2; shift 2 ;;
        --home) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; UT_HOME=$2; shift 2 ;;
        --sha) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; SHA=$2; shift 2 ;;
        --sign-identity) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; SIGN_IDENTITY=$2; shift 2 ;;
        --restart-app) RESTART_APP=1; shift ;;
        --detached) DETACHED=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) printf 'unknown option: %s\n' "$1" >&2; usage >&2; exit 2 ;;
    esac
done

# Pick a stable macOS signing identity so Keychain ACLs survive rebuilds without password prompts.
# Priority matches clients/scripts/sign-mac.ts:
#   UT_MAC_SIGN_IDENTITY / --sign-identity > Developer ID Application > Apple Development > UnTread Local Dev > ad-hoc (-)
resolve_sign_identity() {
    if [ -n "$SIGN_IDENTITY" ]; then
        printf '%s\n' "$SIGN_IDENTITY"
        return 0
    fi
    if ! command -v security >/dev/null 2>&1; then
        printf '%s\n' "-"
        return 0
    fi
    identities=$(security find-identity -v -p codesigning 2>/dev/null || true)
    picked=$(printf '%s\n' "$identities" | awk -F'"' '/Developer ID Application:/ {print $2; exit}')
    if [ -z "$picked" ]; then
        picked=$(printf '%s\n' "$identities" | awk -F'"' '/Apple Development:/ {print $2; exit}')
    fi
    if [ -z "$picked" ]; then
        picked=$(printf '%s\n' "$identities" | awk -F'"' '/"UnTread Local Dev"/ {print $2; exit}')
    fi
    if [ -n "$picked" ]; then
        printf '%s\n' "$picked"
    else
        printf '%s\n' "-"
    fi
}

SIGN_IDENTITY=$(resolve_sign_identity)

case "$SHA" in
    "") SHA=$(git rev-parse HEAD 2>/dev/null || printf 'dev') ;;
    *[!0-9a-fA-F]*) printf '%s\n' '--sha must be hexadecimal' >&2; exit 2 ;;
esac

if [ "$DETACHED" -eq 1 ] && [ "${UT_LOCAL_DEPLOY_DETACHED:-}" != 1 ]; then
    log_file=${UT_HOME}/logs/install-local-v030.log
    mkdir -p "$(dirname "$log_file")"
    set -- "$SCRIPT_PATH" --target-dir "$TARGET_DIR" --bin-dir "$BIN_DIR" \
        --app-bundle "$APP_BUNDLE" --home "$UT_HOME" --sha "$SHA" --sign-identity "$SIGN_IDENTITY"
    if [ "$RESTART_APP" -eq 1 ]; then set -- "$@" --restart-app; fi
    nohup env UT_LOCAL_DEPLOY_DETACHED=1 "$@" >"$log_file" 2>&1 </dev/null &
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
        codesign --force --sign "$SIGN_IDENTITY" "$STAGE_DIR/$name" >/dev/null
    fi
}

for name in ut-hub ut-node ut; do copy_binary "$name"; done

HAS_APP=0
if [ -x "${TARGET_DIR}/ut-app" ]; then
    copy_binary "ut-app"
    HAS_APP=1
fi

# Preserve the complete current binary set, including files that this build does not replace.
for name in ut-hub ut-node ut ut-app; do
    if [ -e "$BIN_DIR/$name" ]; then cp -p "$BIN_DIR/$name" "$PREV_DIR/$name"; fi
done
if [ -f "$BIN_DIR/COMMIT" ]; then cp -p "$BIN_DIR/COMMIT" "$PREV_DIR/COMMIT"; fi
for name in ut-hub ut-node ut; do mv "$STAGE_DIR/$name" "$BIN_DIR/$name"; done
printf '%s\n' "$SHA" > "$STAGE_DIR/COMMIT"
mv "$STAGE_DIR/COMMIT" "$BIN_DIR/COMMIT"

PLIST=""
APP_BIN=""
if [ -d "$APP_BUNDLE/Contents" ]; then
    PLIST=$APP_BUNDLE/Contents/Info.plist
    if [ -f "$PLIST" ] && command -v /usr/libexec/PlistBuddy >/dev/null 2>&1; then
        cp -p "$PLIST" "$PREV_DIR/Info.plist"
        /usr/libexec/PlistBuddy -c "Set :CFBundleVersion $SHA" "$PLIST" 2>/dev/null || \
            /usr/libexec/PlistBuddy -c "Add :CFBundleVersion string $SHA" "$PLIST"
    fi
    if [ "$HAS_APP" -eq 1 ] && [ -d "$APP_BUNDLE/Contents/MacOS" ]; then
        APP_BIN=$APP_BUNDLE/Contents/MacOS/UnTread
        if [ -e "$APP_BIN" ]; then cp -p "$APP_BIN" "$PREV_DIR/UnTread"; fi
        cp -p "$STAGE_DIR/ut-app" "$STAGE_DIR/UnTread"
        mv "$STAGE_DIR/UnTread" "$APP_BIN"
        mv "$STAGE_DIR/ut-app" "$BIN_DIR/ut-app"
    elif [ "$HAS_APP" -eq 1 ]; then
        mv "$STAGE_DIR/ut-app" "$BIN_DIR/ut-app"
    fi
    # Sign the .app bundle after Info.plist and executable updates so resources stay sealed
    # under the stable certificate (prevents repeated macOS Keychain password prompts).
    if command -v codesign >/dev/null 2>&1; then
        codesign --force --deep --sign "$SIGN_IDENTITY" "$APP_BUNDLE" >/dev/null
    fi
elif [ "$HAS_APP" -eq 1 ]; then
    mv "$STAGE_DIR/ut-app" "$BIN_DIR/ut-app"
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
    for name in ut-hub ut-node ut ut-app; do
        [ -f "$PREV_DIR/$name" ] && cp -p "$PREV_DIR/$name" "$BIN_DIR/$name"
    done
    [ -f "$PREV_DIR/COMMIT" ] && cp -p "$PREV_DIR/COMMIT" "$BIN_DIR/COMMIT"
    [ -n "$PLIST" ] && [ -f "$PREV_DIR/Info.plist" ] && cp -p "$PREV_DIR/Info.plist" "$PLIST"
    [ -n "$APP_BIN" ] && [ -f "$PREV_DIR/UnTread" ] && cp -p "$PREV_DIR/UnTread" "$APP_BIN"
    if [ -d "$APP_BUNDLE/Contents" ] && command -v codesign >/dev/null 2>&1; then
        codesign --force --deep --sign "$SIGN_IDENTITY" "$APP_BUNDLE" >/dev/null 2>&1 || true
    fi
    restart_services
    exit 1
}

restart_services
n=0
while [ "$n" -lt 20 ]; do
    if healthy; then
        if [ "$RESTART_APP" -eq 1 ] && [ -d "$APP_BUNDLE" ]; then
            pkill -x UnTread 2>/dev/null || true
            sleep 1
            open -a "$APP_BUNDLE" >/dev/null 2>&1 || true
        fi
        printf 'local deploy healthy: %s (sign: %s)\n' "$SHA" "$SIGN_IDENTITY"
        exit 0
    fi
    n=$((n + 1))
    sleep 1
done
rollback
