#!/bin/sh
# Install locally built v0.30 Rust binaries without killing the invoking agent.
# Compares pre-sign + post-sign binary hashes so unchanged services (especially ut-node,
# which owns live ACP agent processes like agy) are not needlessly restarted.
# The detached mode moves launchd restart work into a separate process and keeps a previous
# binary set until the hub proves healthy.
set -eu

TARGET_DIR="target/debug"
BIN_DIR="${HOME}/.local/share/ut-rs/bin"
APP_BUNDLE="${HOME}/Applications/UnTread.app"
UT_HOME="${HOME}/.local/share/ut-rs/home"
SHA=""
SIGN_IDENTITY="${UT_MAC_SIGN_IDENTITY:-}"
ONLY_COMPONENTS=""
NO_COMMIT_BUMP=0
DETACHED=0
RESTART_APP=0
FORCE_RESTART=0
SCRIPT_PATH=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")

usage() {
    printf '%s\n' "usage: $0 [--target-dir DIR] [--bin-dir DIR] [--app-bundle APP] [--home DIR] [--sha SHA] [--sign-identity ID] [--only CSV] [--no-commit-bump] [--restart-app] [--force-restart] [--detached]"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --target-dir) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; TARGET_DIR=$2; shift 2 ;;
        --bin-dir) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; BIN_DIR=$2; shift 2 ;;
        --app-bundle) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; APP_BUNDLE=$2; shift 2 ;;
        --home) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; UT_HOME=$2; shift 2 ;;
        --sha) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; SHA=$2; shift 2 ;;
        --sign-identity) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; SIGN_IDENTITY=$2; shift 2 ;;
        --only) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; ONLY_COMPONENTS=$2; shift 2 ;;
        --no-commit-bump) NO_COMMIT_BUMP=1; shift ;;
        --restart-app) RESTART_APP=1; shift ;;
        --force-restart) FORCE_RESTART=1; shift ;;
        --detached) DETACHED=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) printf 'unknown option: %s\n' "$1" >&2; usage >&2; exit 2 ;;
    esac
done

want_component() {
    name=$1
    if [ -z "$ONLY_COMPONENTS" ]; then
        return 0
    fi
    case ",$ONLY_COMPONENTS," in
        *",$name,"*) return 0 ;;
        *) return 1 ;;
    esac
}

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

file_sha256() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        cksum "$1" | awk '{print $1 "-" $2}'
    fi
}

append_csv() {
    list=$1
    item=$2
    if [ -z "$list" ]; then
        printf '%s' "$item"
    else
        printf '%s,%s' "$list" "$item"
    fi
}

SIGN_IDENTITY=$(resolve_sign_identity)

case "$SHA" in
    "") SHA=$(git rev-parse HEAD 2>/dev/null || printf 'dev') ;;
    *[!0-9a-fA-F]*) printf '%s\n' '--sha must be hexadecimal' >&2; exit 2 ;;
esac

if [ "$DETACHED" -eq 1 ]; then
    log_file=${UT_HOME}/logs/install-local-v030.log
    mkdir -p "$(dirname "$log_file")"
    set -- "$SCRIPT_PATH" --target-dir "$TARGET_DIR" --bin-dir "$BIN_DIR" \
        --app-bundle "$APP_BUNDLE" --home "$UT_HOME" --sha "$SHA" --sign-identity "$SIGN_IDENTITY"
    if [ -n "$ONLY_COMPONENTS" ]; then set -- "$@" --only "$ONLY_COMPONENTS"; fi
    if [ "$NO_COMMIT_BUMP" -eq 1 ]; then set -- "$@" --no-commit-bump; fi
    if [ "$RESTART_APP" -eq 1 ]; then set -- "$@" --restart-app; fi
    if [ "$FORCE_RESTART" -eq 1 ]; then set -- "$@" --force-restart; fi
    nohup env -u UT_LOCAL_DEPLOY_DETACHED -u UT_LOCAL_UPDATER_DETACHED "$@" >"$log_file" 2>&1 </dev/null &
    printf 'local deploy detached, log: %s\n' "$log_file"
    exit 0
fi
unset UT_LOCAL_DEPLOY_DETACHED UT_LOCAL_UPDATER_DETACHED

mkdir -p "$BIN_DIR" "$UT_HOME/logs"
PREV_DIR=${BIN_DIR}/.prev
HASH_DIR=${BIN_DIR}/.hashes
STAGE_DIR=${BIN_DIR}/.install-$$
mkdir -p "$PREV_DIR" "$PREV_DIR/hashes" "$HASH_DIR" "$STAGE_DIR"
cleanup() { rm -rf "$STAGE_DIR"; }
trap cleanup EXIT HUP INT TERM

# Check required source binaries up front before mutating anything.
for name in ut-hub ut-node ut; do
    if want_component "$name"; then
        [ -x "${TARGET_DIR}/${name}" ] || { printf 'missing executable: %s\n' "${TARGET_DIR}/${name}" >&2; exit 1; }
    fi
done

HAS_APP=0
if want_component ut-app; then
    if [ -x "${TARGET_DIR}/ut-app" ]; then
        HAS_APP=1
    elif [ -n "$ONLY_COMPONENTS" ]; then
        printf 'missing executable: %s\n' "${TARGET_DIR}/ut-app" >&2
        exit 1
    fi
fi

PREV_SIGN=""
if [ -f "$HASH_DIR/sign-identity" ]; then
    PREV_SIGN=$(cat "$HASH_DIR/sign-identity" 2>/dev/null || true)
fi
SIGN_CHANGED=0
if [ "$PREV_SIGN" != "$SIGN_IDENTITY" ]; then
    SIGN_CHANGED=1
fi

binary_changed() {
    name=$1
    src=${TARGET_DIR}/${name}
    dst=${BIN_DIR}/${name}
    [ -x "$dst" ] || return 0
    [ "$SIGN_CHANGED" -eq 0 ] || return 0
    src_hash=$(file_sha256 "$src")
    if [ -f "$HASH_DIR/${name}.src.sha256" ] && [ -f "$HASH_DIR/${name}.installed.sha256" ]; then
        prev_src=$(cat "$HASH_DIR/${name}.src.sha256" 2>/dev/null || true)
        prev_inst=$(cat "$HASH_DIR/${name}.installed.sha256" 2>/dev/null || true)
        cur_inst=$(file_sha256 "$dst")
        if [ "$src_hash" = "$prev_src" ] && [ "$cur_inst" = "$prev_inst" ]; then
            if [ "$name" = "ut-app" ] && [ -d "$APP_BUNDLE/Contents/MacOS" ]; then
                app_bin=${APP_BUNDLE}/Contents/MacOS/UnTread
                [ -x "$app_bin" ] || return 0
                [ -f "$HASH_DIR/UnTread.installed.sha256" ] || return 0
                prev_app_inst=$(cat "$HASH_DIR/UnTread.installed.sha256" 2>/dev/null || true)
                cur_app_inst=$(file_sha256 "$app_bin")
                [ "$cur_app_inst" = "$prev_app_inst" ] || return 0
            fi
            return 1
        fi
    fi
    return 0
}

HUB_CHANGED=0; want_component ut-hub && binary_changed ut-hub && HUB_CHANGED=1 || true
NODE_CHANGED=0; want_component ut-node && binary_changed ut-node && NODE_CHANGED=1 || true
CLI_CHANGED=0; want_component ut && binary_changed ut && CLI_CHANGED=1 || true
APP_CHANGED=0
if [ "$HAS_APP" -eq 1 ]; then
    binary_changed ut-app && APP_CHANGED=1 || true
fi

stage_binary() {
    name=$1
    src=${TARGET_DIR}/${name}
    file_sha256 "$src" > "$STAGE_DIR/${name}.src.sha256"
    cp "$src" "$STAGE_DIR/$name"
    chmod 755 "$STAGE_DIR/$name"
    if command -v codesign >/dev/null 2>&1; then
        codesign --force --sign "$SIGN_IDENTITY" "$STAGE_DIR/$name" >/dev/null
    fi
    file_sha256 "$STAGE_DIR/$name" > "$STAGE_DIR/${name}.installed.sha256"
}

[ "$HUB_CHANGED" -eq 1 ] && stage_binary ut-hub
[ "$NODE_CHANGED" -eq 1 ] && stage_binary ut-node
[ "$CLI_CHANGED" -eq 1 ] && stage_binary ut
[ "$APP_CHANGED" -eq 1 ] && stage_binary ut-app

# Preserve the complete current binary set and hash records for rollback.
for name in ut-hub ut-node ut ut-app; do
    if [ -e "$BIN_DIR/$name" ]; then cp -p "$BIN_DIR/$name" "$PREV_DIR/$name"; fi
done
if [ -f "$BIN_DIR/COMMIT" ]; then cp -p "$BIN_DIR/COMMIT" "$PREV_DIR/COMMIT"; fi
rm -rf "$PREV_DIR/hashes"
mkdir -p "$PREV_DIR/hashes"
for h in "$HASH_DIR"/*; do
    [ -f "$h" ] && cp -p "$h" "$PREV_DIR/hashes/"
done

UPDATED=""
for name in ut-hub ut-node ut; do
    if [ -e "$STAGE_DIR/$name" ]; then
        mv "$STAGE_DIR/$name" "$BIN_DIR/$name"
        mv "$STAGE_DIR/${name}.src.sha256" "$HASH_DIR/${name}.src.sha256"
        mv "$STAGE_DIR/${name}.installed.sha256" "$HASH_DIR/${name}.installed.sha256"
        printf '%s\n' "$SHA" > "$HASH_DIR/${name}.commit"
        UPDATED=$(append_csv "$UPDATED" "$name")
    elif want_component "$name" && [ -x "$BIN_DIR/$name" ]; then
        printf '%s\n' "$SHA" > "$HASH_DIR/${name}.commit"
    fi
done

if [ "$NO_COMMIT_BUMP" -eq 0 ]; then
    printf '%s\n' "$SHA" > "$STAGE_DIR/COMMIT"
    mv "$STAGE_DIR/COMMIT" "$BIN_DIR/COMMIT"
fi

PLIST=""
APP_BIN=""
if [ "$APP_CHANGED" -eq 1 ]; then
    if [ -d "$APP_BUNDLE/Contents" ]; then
        PLIST=$APP_BUNDLE/Contents/Info.plist
        if [ -f "$PLIST" ] && command -v /usr/libexec/PlistBuddy >/dev/null 2>&1; then
            cp -p "$PLIST" "$PREV_DIR/Info.plist"
            /usr/libexec/PlistBuddy -c "Set :CFBundleVersion $SHA" "$PLIST" 2>/dev/null || \
                /usr/libexec/PlistBuddy -c "Add :CFBundleVersion string $SHA" "$PLIST"
        fi
        if [ -d "$APP_BUNDLE/Contents/MacOS" ]; then
            APP_BIN=$APP_BUNDLE/Contents/MacOS/UnTread
            if [ -e "$APP_BIN" ]; then cp -p "$APP_BIN" "$PREV_DIR/UnTread"; fi
            cp -p "$STAGE_DIR/ut-app" "$STAGE_DIR/UnTread"
            mv "$STAGE_DIR/UnTread" "$APP_BIN"
            mv "$STAGE_DIR/ut-app" "$BIN_DIR/ut-app"
        else
            mv "$STAGE_DIR/ut-app" "$BIN_DIR/ut-app"
        fi
        # Sign the .app bundle after Info.plist and executable updates so resources stay sealed
        # under the stable certificate (prevents repeated macOS Keychain password prompts).
        if command -v codesign >/dev/null 2>&1; then
            codesign --force --deep --sign "$SIGN_IDENTITY" "$APP_BUNDLE" >/dev/null
        fi
        if [ -n "$APP_BIN" ] && [ -f "$APP_BIN" ]; then
            file_sha256 "$APP_BIN" > "$HASH_DIR/UnTread.installed.sha256"
        fi
    else
        mv "$STAGE_DIR/ut-app" "$BIN_DIR/ut-app"
    fi
    mv "$STAGE_DIR/ut-app.src.sha256" "$HASH_DIR/ut-app.src.sha256"
    mv "$STAGE_DIR/ut-app.installed.sha256" "$HASH_DIR/ut-app.installed.sha256"
    printf '%s\n' "$SHA" > "$HASH_DIR/ut-app.commit"
    UPDATED=$(append_csv "$UPDATED" "ut-app")
elif [ "$HAS_APP" -eq 1 ] && [ -x "$BIN_DIR/ut-app" ]; then
    printf '%s\n' "$SHA" > "$HASH_DIR/ut-app.commit"
fi

printf '%s\n' "$SIGN_IDENTITY" > "$HASH_DIR/sign-identity"

restart_service() {
    label=$1
    launchctl kickstart -k "gui/$(id -u)/$label" 2>/dev/null || \
        launchctl stop "$label" 2>/dev/null || true
}

ensure_service_running() {
    label=$1
    # Without -k, launchctl kickstart starts a stopped job and leaves a running job untouched.
    launchctl kickstart "gui/$(id -u)/$label" 2>/dev/null || true
}

healthy() {
    UT_HOME="$UT_HOME" "$BIN_DIR/ut" status 2>/dev/null | grep -Eiq '^hub[[:space:]]+running'
}

RESTART_HUB=0
if want_component ut-hub; then
    if [ "$HUB_CHANGED" -eq 1 ] || [ "$FORCE_RESTART" -eq 1 ]; then
        RESTART_HUB=1
    elif ! healthy; then
        RESTART_HUB=1
    fi
fi

RESTART_NODE=0
if want_component ut-node; then
    if [ "$NODE_CHANGED" -eq 1 ] || [ "$FORCE_RESTART" -eq 1 ]; then
        RESTART_NODE=1
    fi
fi

DO_RESTART_APP=0
if want_component ut-app && [ "$RESTART_APP" -eq 1 ] && [ -d "$APP_BUNDLE" ]; then
    if [ "$APP_CHANGED" -eq 1 ] || [ "$FORCE_RESTART" -eq 1 ]; then
        DO_RESTART_APP=1
    fi
fi

rollback() {
    printf '%s\n' 'health check failed, restoring previous binaries' >&2
    for name in ut-hub ut-node ut ut-app; do
        [ -f "$PREV_DIR/$name" ] && cp -p "$PREV_DIR/$name" "$BIN_DIR/$name"
    done
    [ -f "$PREV_DIR/COMMIT" ] && cp -p "$PREV_DIR/COMMIT" "$BIN_DIR/COMMIT"
    rm -rf "$HASH_DIR"
    mkdir -p "$HASH_DIR"
    for h in "$PREV_DIR/hashes"/*; do
        [ -f "$h" ] && cp -p "$h" "$HASH_DIR/"
    done
    [ -n "$PLIST" ] && [ -f "$PREV_DIR/Info.plist" ] && cp -p "$PREV_DIR/Info.plist" "$PLIST"
    [ -n "$APP_BIN" ] && [ -f "$PREV_DIR/UnTread" ] && cp -p "$PREV_DIR/UnTread" "$APP_BIN"
    if [ -n "$APP_BIN" ] && [ -d "$APP_BUNDLE/Contents" ] && command -v codesign >/dev/null 2>&1; then
        codesign --force --deep --sign "$SIGN_IDENTITY" "$APP_BUNDLE" >/dev/null 2>&1 || true
    fi
    if [ "$RESTART_HUB" -eq 1 ]; then
        restart_service com.untread.rs.hub
    fi
    if [ "$RESTART_NODE" -eq 1 ]; then
        restart_service com.untread.rs.node
    fi
    exit 1
}

RESTARTED=""
SKIPPED=""
if [ "$RESTART_HUB" -eq 1 ]; then
    restart_service com.untread.rs.hub
    RESTARTED=$(append_csv "$RESTARTED" "hub")
elif want_component ut-hub; then
    SKIPPED=$(append_csv "$SKIPPED" "hub")
fi

if [ "$RESTART_NODE" -eq 1 ]; then
    restart_service com.untread.rs.node
    RESTARTED=$(append_csv "$RESTARTED" "node")
elif want_component ut-node; then
    ensure_service_running com.untread.rs.node
    SKIPPED=$(append_csv "$SKIPPED" "node")
fi

finish_app_and_report() {
    if [ "$DO_RESTART_APP" -eq 1 ]; then
        pkill -x UnTread 2>/dev/null || true
        if command -v pgrep >/dev/null 2>&1; then
            _wait=0
            while [ "$_wait" -lt 25 ] && pgrep -x UnTread >/dev/null 2>&1; do
                sleep 0.2
                _wait=$((_wait + 1))
            done
            if pgrep -x UnTread >/dev/null 2>&1; then
                pkill -9 -x UnTread 2>/dev/null || true
                sleep 0.3
            fi
        else
            sleep 1
        fi
        env -u UT_LOCAL_UPDATER_DETACHED -u UT_LOCAL_DEPLOY_DETACHED -u UT_LOCAL_UPDATE_STATE \
            open -a "$APP_BUNDLE" >/dev/null 2>&1 || true
        RESTARTED=$(append_csv "$RESTARTED" "app")
    elif want_component ut-app && [ "$RESTART_APP" -eq 1 ]; then
        SKIPPED=$(append_csv "$SKIPPED" "app")
    fi
    printf 'local deploy healthy: %s (sign: %s; updated: %s; restarted: %s; skipped: %s)\n' \
        "$SHA" "$SIGN_IDENTITY" "${UPDATED:-none}" "${RESTARTED:-none}" "${SKIPPED:-none}"
    exit 0
}

if ! want_component ut-hub && [ "$RESTART_HUB" -eq 0 ]; then
    finish_app_and_report
fi

n=0
while [ "$n" -lt 20 ]; do
    if healthy; then
        finish_app_and_report
    fi
    n=$((n + 1))
    sleep 1
done
rollback
