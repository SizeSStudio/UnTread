#!/usr/bin/env bash
# End-to-end stubbed tests for scripts/local-main-updater.sh (T3 Code-style local main auto-updater).
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
UPDATER="$REPO_ROOT/scripts/local-main-updater.sh"
INSTALLER="$REPO_ROOT/scripts/install-local-v030.sh"

TMP_ROOT="$(mktemp -d)"
trap 'rm -rf "$TMP_ROOT"' EXIT

ORIGIN_REPO="$TMP_ROOT/origin.git"
WORK_REPO="$TMP_ROOT/repo"
BUILD_WT="$TMP_ROOT/build-wt"
BIN_DIR="$TMP_ROOT/bin"
UT_HOME="$TMP_ROOT/home"
APP_BUNDLE="$TMP_ROOT/UnTread.app"
STUB_BIN="$TMP_ROOT/stub-bin"
STATE_FILE="$UT_HOME/run/local-update.json"
PREFS_FILE="$TMP_ROOT/preferences.json"
LOG_DIR="$TMP_ROOT/logs"

mkdir -p "$BIN_DIR/.hashes" "$UT_HOME/run" "$APP_BUNDLE/Contents/MacOS" "$STUB_BIN" "$LOG_DIR"

cat > "$APP_BUNDLE/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleVersion</key><string>0</string></dict></plist>
PLIST

# Stub cargo: records built bins and writes fake executable binaries into target/release/.
cat > "$STUB_BIN/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "cargo $*" >> "$TEST_LOG_DIR/cargo.log"
mkdir -p target/release
bins=()
prev=""
for arg in "$@"; do
    if [ "$prev" = "--bin" ]; then
        bins+=("$arg")
    fi
    prev="$arg"
done
for b in "${bins[@]}"; do
    cat > "target/release/$b" <<BIN
#!/usr/bin/env bash
# built-bin: $b sha=${UT_BUILD_COMMIT:-unknown}
if [ "\${1:-}" = "status" ]; then
    echo "hub running"
    exit 0
fi
exit 0
BIN
    chmod +x "target/release/$b"
done
EOF
chmod +x "$STUB_BIN/cargo"

# Stub macOS utilities so install-local-v030.sh runs identically on Linux CI and macOS.
cat > "$STUB_BIN/codesign" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
cat > "$STUB_BIN/security" <<'EOF'
#!/usr/bin/env bash
echo '  1) AAAA1111 "Apple Development: Test Dev (TEAM123)"'
EOF
cat > "$STUB_BIN/launchctl" <<'EOF'
#!/usr/bin/env bash
echo "launchctl $*" >> "$TEST_LOG_DIR/launchctl.log"
EOF
cat > "$STUB_BIN/pkill" <<'EOF'
#!/usr/bin/env bash
echo "pkill $*" >> "$TEST_LOG_DIR/app.log"
EOF
cat > "$STUB_BIN/pgrep" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
cat > "$STUB_BIN/open" <<'EOF'
#!/usr/bin/env bash
echo "open $* detached=${UT_LOCAL_UPDATER_DETACHED:-unset} deploy=${UT_LOCAL_DEPLOY_DETACHED:-unset} state=${UT_LOCAL_UPDATE_STATE:-unset}" >> "$TEST_LOG_DIR/app.log"
EOF
cat > "$STUB_BIN/sqlite3" <<'EOF'
#!/usr/bin/env bash
if [ "${TEST_SQLITE_FAIL:-0}" = "1" ]; then
    exit 1
fi
if [ -n "${TEST_SQLITE_OUTPUT:-}" ]; then
    printf '%s\n' "$TEST_SQLITE_OUTPUT"
elif [ -f "${TEST_ACTIVE_RUNS_FILE:-}" ]; then
    cat "$TEST_ACTIVE_RUNS_FILE"
else
    echo "0"
fi
EOF
chmod +x "$STUB_BIN"/*

# Create a bare origin repo and a working checkout with main branch.
git init --bare -b main "$ORIGIN_REPO" >/dev/null 2>&1
git clone "$ORIGIN_REPO" "$WORK_REPO" >/dev/null 2>&1
git -C "$WORK_REPO" config user.name "Test Author"
git -C "$WORK_REPO" config user.email "ut@localhost"

mkdir -p "$WORK_REPO/scripts" "$WORK_REPO/crates/ut-app/src" "$WORK_REPO/crates/ut-hub/src" "$WORK_REPO/crates/ut-node/src" "$WORK_REPO/docs"
cp "$INSTALLER" "$WORK_REPO/scripts/install-local-v030.sh"
cp "$UPDATER" "$WORK_REPO/scripts/local-main-updater.sh"
chmod +x "$WORK_REPO/scripts/"*.sh
printf 'fn main() {}\n' > "$WORK_REPO/crates/ut-app/src/main.rs"
printf 'fn main() {}\n' > "$WORK_REPO/crates/ut-hub/src/main.rs"
printf 'fn main() {}\n' > "$WORK_REPO/crates/ut-node/src/main.rs"
printf '# readme\n' > "$WORK_REPO/docs/readme.md"
git -C "$WORK_REPO" add -A
git -C "$WORK_REPO" commit -m "chore: initial baseline" >/dev/null
git -C "$WORK_REPO" push -u origin main >/dev/null 2>&1
BASE_SHA=$(git -C "$WORK_REPO" rev-parse HEAD)

# Seed installed binaries at BASE_SHA.
for b in ut-hub ut-node ut ut-app; do
    cat > "$BIN_DIR/$b" <<BIN
#!/usr/bin/env bash
# base: $b $BASE_SHA
if [ "\${1:-}" = "status" ]; then echo "hub running"; exit 0; fi
exit 0
BIN
    chmod +x "$BIN_DIR/$b"
    printf '%s\n' "$BASE_SHA" > "$BIN_DIR/.hashes/${b}.commit"
done
printf '%s\n' "$BASE_SHA" > "$BIN_DIR/COMMIT"
cp "$BIN_DIR/ut-app" "$APP_BUNDLE/Contents/MacOS/UnTread"
touch "$UT_HOME/ut.db"

run_updater() {
    PATH="$STUB_BIN:$PATH" \
    TEST_LOG_DIR="$LOG_DIR" \
    TEST_ACTIVE_RUNS_FILE="$TMP_ROOT/active-runs" \
    TEST_SQLITE_FAIL="${TEST_SQLITE_FAIL:-0}" \
    TEST_SQLITE_OUTPUT="${TEST_SQLITE_OUTPUT:-}" \
    UT_HOME="$UT_HOME" \
    UT_BIN_DIR="$BIN_DIR" \
    UT_APP_BUNDLE="$APP_BUNDLE" \
    UT_UPDATE_BUILD_WT="$BUILD_WT" \
    UT_LOCAL_UPDATE_STATE="$STATE_FILE" \
    UT_LOCAL_UPDATE_LOCK="$UT_HOME/run/local-update.lock" \
    UT_LOCAL_UPDATE_LOG="$LOG_DIR/updater.log" \
    UT_DESKTOP_PREFS="$PREFS_FILE" \
    UT_CARGO_BIN="$STUB_BIN/cargo" \
    bash "$UPDATER" --repo "$WORK_REPO" "$@"
}

json_field() {
    python3 - "$STATE_FILE" "$1" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
val = d.get(sys.argv[2])
print("" if val is None else (json.dumps(val) if isinstance(val, (list, dict)) else val))
PY
}

assert_eq() {
    if [ "$1" != "$2" ]; then
        printf 'FAIL: %s (expected=%s actual=%s)\n' "$3" "$2" "$1" >&2
        exit 1
    fi
}

reset_logs() {
    rm -f "$LOG_DIR/cargo.log" "$LOG_DIR/launchctl.log" "$LOG_DIR/app.log"
    touch "$LOG_DIR/cargo.log" "$LOG_DIR/launchctl.log" "$LOG_DIR/app.log"
}

# 1. Docs-only commit on main: fast-forwards with ZERO cargo builds and ZERO restarts.
echo "docs change" >> "$WORK_REPO/docs/readme.md"
git -C "$WORK_REPO" commit -am "docs: update readme" >/dev/null
git -C "$WORK_REPO" push origin main >/dev/null 2>&1
DOCS_SHA=$(git -C "$WORK_REPO" rev-parse HEAD)

reset_logs
run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "up_to_date" "docs-only tick is up_to_date"
assert_eq "$(tr -d '[:space:]' < "$BIN_DIR/COMMIT")" "$DOCS_SHA" "docs-only advances COMMIT"
assert_eq "$(tr -d '[:space:]' < "$BIN_DIR/.hashes/ut-app.commit")" "$BASE_SHA" "docs-only preserves real ut-app compiled commit"
assert_eq "$(wc -l < "$LOG_DIR/cargo.log" | tr -d ' ')" "0" "docs-only runs zero cargo builds"
assert_eq "$(wc -l < "$LOG_DIR/launchctl.log" | tr -d ' ')" "0" "docs-only never touches launchctl"
run_updater --check >/dev/null
assert_eq "$(json_field phase)" "up_to_date" "follow-up check after docs-only stays up_to_date"

# 2. UI-only commit (crates/ut-app): builds ONLY ut-app, stages `ready`, never touches hub/node!
echo "// ui tweak" >> "$WORK_REPO/crates/ut-app/src/main.rs"
git -C "$WORK_REPO" commit -am "fix(ut-app): polish sidebar" >/dev/null
git -C "$WORK_REPO" push origin main >/dev/null 2>&1
UI_SHA=$(git -C "$WORK_REPO" rev-parse HEAD)

reset_logs
run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "ready" "ui-only tick transitions to ready"
assert_eq "$(json_field staged_sha)" "$UI_SHA" "ui-only stages remote sha"
assert_eq "$(json_field pending_components)" '["ut-app"]' "ui-only pending is only ut-app"
grep -qF -- "--bin ut-app" "$LOG_DIR/cargo.log" || { echo "FAIL: expected cargo --bin ut-app" >&2; exit 1; }
if grep -qE -- "--bin (ut-node|ut-hub)" "$LOG_DIR/cargo.log"; then
    echo "FAIL: ui-only must not compile ut-node or ut-hub" >&2
    exit 1
fi
assert_eq "$(wc -l < "$LOG_DIR/launchctl.log" | tr -d ' ')" "0" "ui-only never restarts hub/node"
assert_eq "$(wc -l < "$LOG_DIR/app.log" | tr -d ' ')" "0" "background tick never abruptly kills running UnTread.app"

# 3. Clicking apply installs staged ut-app without recompiling and restarts UnTread.app.
reset_logs
run_updater --apply >/dev/null
assert_eq "$(json_field phase)" "up_to_date" "apply marks up_to_date"
assert_eq "$(wc -l < "$LOG_DIR/cargo.log" | tr -d ' ')" "0" "apply reuses staged release binary without recompiling"
grep -qF -- "open -a $APP_BUNDLE" "$LOG_DIR/app.log" || { echo "FAIL: apply did not relaunch app" >&2; exit 1; }
assert_eq "$(tr -d '[:space:]' < "$BIN_DIR/COMMIT")" "$UI_SHA" "apply advances COMMIT"

# 4. Hub-only commit when an active run is in progress -> builds ut-hub,ut only, enters `waiting_idle`, never kills hub/node.
echo "// hub tweak" >> "$WORK_REPO/crates/ut-hub/src/main.rs"
git -C "$WORK_REPO" commit -am "fix(ut-hub): timer tweak" >/dev/null
git -C "$WORK_REPO" push origin main >/dev/null 2>&1
HUB_SHA=$(git -C "$WORK_REPO" rev-parse HEAD)

echo "2" > "$TMP_ROOT/active-runs"
reset_logs
run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "waiting_idle" "busy hub update waits for idle"
assert_eq "$(json_field active_runs)" "2" "records active_runs count"
if grep -qE -- "--bin (ut-node|ut-app)" "$LOG_DIR/cargo.log"; then
    echo "FAIL: hub-only must not compile ut-node or ut-app" >&2
    exit 1
fi
assert_eq "$(wc -l < "$LOG_DIR/launchctl.log" | tr -d ' ')" "0" "busy hub update does not restart hub mid-run"

# Once active runs drop to 0, next tick hot-swaps hub automatically without recompiling!
echo "0" > "$TMP_ROOT/active-runs"
reset_logs
run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "up_to_date" "idle tick auto-installs hub update"
assert_eq "$(json_field auto_installed_sha)" "$HUB_SHA" "records auto_installed_sha for toast"
assert_eq "$(wc -l < "$LOG_DIR/cargo.log" | tr -d ' ')" "0" "idle auto-install reuses staged binary"
grep -qF -- "kickstart -k gui/$(id -u)/com.untread.rs.hub" "$LOG_DIR/launchctl.log" || { echo "FAIL: expected hub kickstart" >&2; exit 1; }
if grep -qF -- "kickstart -k gui/$(id -u)/com.untread.rs.node" "$LOG_DIR/launchctl.log"; then
    echo "FAIL: hub-only update must NEVER kill ut-node" >&2
    exit 1
fi
assert_eq "$(tr -d '[:space:]' < "$BIN_DIR/.hashes/ut-app.commit")" "$UI_SHA" "hub-only update preserves real ut-app compiled commit (no false restart prompt)"
run_updater --check >/dev/null
assert_eq "$(json_field phase)" "up_to_date" "follow-up check after hub-only stays up_to_date"

# 5. Unknown active-run state is fail-closed: a SQLite failure never hot-swaps a backend.
echo "// backend safety probe" >> "$WORK_REPO/crates/ut-hub/src/main.rs"
git -C "$WORK_REPO" commit -am "test: preserve backend when activity is unknown" >/dev/null
git -C "$WORK_REPO" push origin main >/dev/null 2>&1
UNKNOWN_SHA=$(git -C "$WORK_REPO" rev-parse HEAD)
printf '0\n' > "$TMP_ROOT/active-runs"
reset_logs
TEST_SQLITE_FAIL=1 run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "waiting_idle" "sqlite failure waits instead of installing backend"
assert_eq "$(json_field active_runs_known)" "False" "sqlite failure records unknown activity"
assert_eq "$(json_field message | grep -c '无法确认')" "1" "sqlite failure explains why backend is deferred"
assert_eq "$(wc -l < "$LOG_DIR/launchctl.log" | tr -d ' ')" "0" "sqlite failure never restarts backend"
TEST_SQLITE_FAIL=0 run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "up_to_date" "known idle retry installs deferred backend"
assert_eq "$(json_field auto_installed_sha)" "$UNKNOWN_SHA" "deferred backend records installed sha"

# Missing database is also unknown, not an empty database.
echo "// missing database probe" >> "$WORK_REPO/crates/ut-hub/src/main.rs"
git -C "$WORK_REPO" commit -am "test: fail closed without activity database" >/dev/null
git -C "$WORK_REPO" push origin main >/dev/null 2>&1
MISSING_DB_SHA=$(git -C "$WORK_REPO" rev-parse HEAD)
rm -f "$UT_HOME/ut.db"
reset_logs
run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "waiting_idle" "missing database waits instead of installing backend"
assert_eq "$(json_field active_runs_known)" "False" "missing database records unknown activity"
assert_eq "$(wc -l < "$LOG_DIR/launchctl.log" | tr -d ' ')" "0" "missing database never restarts backend"
touch "$UT_HOME/ut.db"
run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "up_to_date" "database recovery installs deferred backend"
assert_eq "$(json_field auto_installed_sha)" "$MISSING_DB_SHA" "database recovery records installed sha"

# 6. NotifyOnly mode in preferences.json: --tick checks only (`available`) without compiling.
echo "// another ui tweak" >> "$WORK_REPO/crates/ut-app/src/main.rs"
git -C "$WORK_REPO" commit -am "feat(ut-app): notify-only test" >/dev/null
git -C "$WORK_REPO" push origin main >/dev/null 2>&1
printf '{"local_update_mode":"notify_only"}\n' > "$PREFS_FILE"

reset_logs
run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "available" "notify_only tick stops at available"
assert_eq "$(wc -l < "$LOG_DIR/cargo.log" | tr -d ' ')" "0" "notify_only tick never runs cargo build"

# 7. Off mode in preferences.json: --tick is a complete no-op.
printf '{"local_update_mode":"off"}\n' > "$PREFS_FILE"
reset_logs
run_updater --tick >/dev/null
assert_eq "$(json_field phase)" "available" "off mode leaves previous state untouched"
assert_eq "$(wc -l < "$LOG_DIR/cargo.log" | tr -d ' ')" "0" "off mode runs zero builds"

# 8. Regression: even if caller leaked UT_LOCAL_UPDATER_DETACHED=1 (e.g. older UnTread.app),
#    `--apply --app-only --detached` STILL detaches via nohup, logs to updater.log, restarts app,
#    and never leaks UT_LOCAL_UPDATER_DETACHED / UT_LOCAL_DEPLOY_DETACHED / UT_LOCAL_UPDATE_STATE
#    into the relaunched app's environment.
printf '{"local_update_mode":"auto"}\n' > "$PREFS_FILE"
run_updater --apply >/dev/null
reset_logs
rm -f "$LOG_DIR/updater.log"
UT_LOCAL_UPDATER_DETACHED=1 UT_LOCAL_DEPLOY_DETACHED=1 run_updater --apply --app-only --detached >/dev/null
for _ in $(seq 1 50); do
    if grep -qF -- "open -a $APP_BUNDLE" "$LOG_DIR/app.log" 2>/dev/null; then
        break
    fi
    sleep 0.1
done
grep -qF -- "pkill -x UnTread" "$LOG_DIR/app.log" || { echo "FAIL: detached app-only apply did not run pkill" >&2; exit 1; }
grep -qF -- "open -a $APP_BUNDLE detached=unset deploy=unset state=unset" "$LOG_DIR/app.log" || {
    echo "FAIL: relaunched app inherited updater env vars: $(cat "$LOG_DIR/app.log")" >&2
    exit 1
}
grep -qF -- "restarting UnTread.app" "$LOG_DIR/updater.log" || {
    echo "FAIL: detached apply did not write to updater.log (skipped nohup?)" >&2
    exit 1
}

echo "local-main-updater tests: all passed"
