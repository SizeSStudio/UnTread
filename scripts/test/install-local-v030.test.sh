#!/usr/bin/env bash
# Stubbed unit tests for scripts/install-local-v030.sh smart per-binary change detection & restarts.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SCRIPT="$REPO_ROOT/scripts/install-local-v030.sh"

TMP_ROOT="$(mktemp -d)"
trap 'rm -rf "$TMP_ROOT"' EXIT

STUB_BIN="$TMP_ROOT/stub-bin"
TARGET_DIR="$TMP_ROOT/target"
BIN_DIR="$TMP_ROOT/bin"
UT_HOME="$TMP_ROOT/home"
APP_BUNDLE="$TMP_ROOT/UnTread.app"
LOG_DIR="$TMP_ROOT/logs"
mkdir -p "$STUB_BIN" "$TARGET_DIR" "$BIN_DIR" "$UT_HOME" "$APP_BUNDLE/Contents/MacOS" "$LOG_DIR"

cat > "$APP_BUNDLE/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleVersion</key><string>0</string></dict></plist>
PLIST

# Stub codesign: mutates target file bytes every time (mimics real macOS signing timestamp/CDHash).
cat > "$STUB_BIN/codesign" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "codesign $*" >> "$TEST_LOG_DIR/codesign.log"
target="${*: -1}"
if [ -f "$target" ]; then
    printf '\n# signed-%s\n' "$(date +%s%N 2>/dev/null || echo $$)" >> "$target"
elif [ -d "$target/Contents/MacOS" ] && [ -f "$target/Contents/MacOS/UnTread" ]; then
    printf '\n# deep-signed-%s\n' "$(date +%s%N 2>/dev/null || echo $$)" >> "$target/Contents/MacOS/UnTread"
fi
EOF
chmod +x "$STUB_BIN/codesign"

cat > "$STUB_BIN/security" <<'EOF'
#!/usr/bin/env bash
echo '  1) AAAA1111 "Apple Development: Test Dev (TEAM123)"'
EOF
chmod +x "$STUB_BIN/security"

cat > "$STUB_BIN/launchctl" <<'EOF'
#!/usr/bin/env bash
echo "launchctl $*" >> "$TEST_LOG_DIR/launchctl.log"
EOF
chmod +x "$STUB_BIN/launchctl"

cat > "$STUB_BIN/pkill" <<'EOF'
#!/usr/bin/env bash
echo "pkill $*" >> "$TEST_LOG_DIR/app.log"
EOF
chmod +x "$STUB_BIN/pkill"

cat > "$STUB_BIN/pgrep" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
chmod +x "$STUB_BIN/pgrep"

cat > "$STUB_BIN/open" <<'EOF'
#!/usr/bin/env bash
echo "open $* detached=${UT_LOCAL_UPDATER_DETACHED:-unset} deploy=${UT_LOCAL_DEPLOY_DETACHED:-unset} state=${UT_LOCAL_UPDATE_STATE:-unset}" >> "$TEST_LOG_DIR/app.log"
EOF
chmod +x "$STUB_BIN/open"

make_bin() {
    local name="$1" body="$2"
    cat > "$TARGET_DIR/$name" <<EOF
#!/usr/bin/env bash
# version: $body
if [ "\${1:-}" = "status" ]; then
    if [ -f "\${TEST_FAIL_HEALTH:-}" ]; then
        echo "hub stopped"
        exit 1
    fi
    echo "hub running"
    exit 0
fi
exit 0
EOF
    chmod +x "$TARGET_DIR/$name"
}

reset_logs() {
    rm -f "$LOG_DIR/launchctl.log" "$LOG_DIR/app.log" "$LOG_DIR/codesign.log"
    touch "$LOG_DIR/launchctl.log" "$LOG_DIR/app.log" "$LOG_DIR/codesign.log"
}

run_install() {
    PATH="$STUB_BIN:$PATH" TEST_LOG_DIR="$LOG_DIR" \
        sh "$SCRIPT" \
        --target-dir "$TARGET_DIR" \
        --bin-dir "$BIN_DIR" \
        --app-bundle "$APP_BUNDLE" \
        --home "$UT_HOME" \
        "$@"
}

assert_contains() {
    local hay="$1" needle="$2" msg="$3"
    if ! printf '%s\n' "$hay" | grep -qF -- "$needle"; then
        printf 'FAIL: %s\n  expected to find: %s\n  actual:\n%s\n' "$msg" "$needle" "$hay" >&2
        exit 1
    fi
}

assert_not_contains() {
    local hay="$1" needle="$2" msg="$3"
    if printf '%s\n' "$hay" | grep -qF -- "$needle"; then
        printf 'FAIL: %s\n  unexpectedly found: %s\n  actual:\n%s\n' "$msg" "$needle" "$hay" >&2
        exit 1
    fi
}

# Initial binaries
make_bin ut-hub "hub-v1"
make_bin ut-node "node-v1"
make_bin ut "cli-v1"
make_bin ut-app "app-v1"

# 1. Bootstrap install: installs all 4, restarts hub + node + app, records .hashes.
reset_logs
out=$(run_install --sha 11111111 --restart-app)
assert_contains "$out" "updated: ut-hub,ut-node,ut,ut-app" "bootstrap updates all 4"
assert_contains "$out" "restarted: hub,node,app" "bootstrap restarts hub, node, app"
lctl=$(cat "$LOG_DIR/launchctl.log")
assert_contains "$lctl" "kickstart -k gui/$(id -u)/com.untread.rs.hub" "bootstrap restarts hub"
assert_contains "$lctl" "kickstart -k gui/$(id -u)/com.untread.rs.node" "bootstrap restarts node"
assert_contains "$(cat "$LOG_DIR/app.log")" "open -a $APP_BUNDLE" "bootstrap opens app"

# 2. Re-run with identical source binaries (even though codesign mutated installed bytes):
#    nothing updated, hub/node/app NOT restarted!
reset_logs
out=$(run_install --sha 11111111 --restart-app)
assert_contains "$out" "updated: none" "unchanged run updates nothing"
assert_contains "$out" "restarted: none" "unchanged run restarts nothing"
assert_contains "$out" "skipped: hub,node,app" "unchanged run skips hub, node, app"
lctl=$(cat "$LOG_DIR/launchctl.log")
assert_not_contains "$lctl" "kickstart -k" "unchanged run never sends kickstart -k"
assert_contains "$lctl" "kickstart gui/$(id -u)/com.untread.rs.node" "unchanged run only ensures node is up without -k"
assert_not_contains "$(cat "$LOG_DIR/app.log")" "pkill" "unchanged run does not kill app"

# 3. Only ut-app changed (UI PR): updates & restarts ONLY UnTread.app; hub & node untouched!
make_bin ut-app "app-v2"
reset_logs
out=$(run_install --sha 22222222 --restart-app)
assert_contains "$out" "updated: ut-app" "ui-only updates ut-app"
assert_contains "$out" "restarted: app" "ui-only restarts app only"
assert_contains "$out" "skipped: hub,node" "ui-only skips hub and node"
lctl=$(cat "$LOG_DIR/launchctl.log")
assert_not_contains "$lctl" "kickstart -k" "ui-only never kills hub or node"
assert_contains "$(cat "$LOG_DIR/app.log")" "open -a $APP_BUNDLE" "ui-only reopens app"

# 4. Only ut-hub changed (backend PR): restarts ONLY hub; node (agy) and app untouched!
make_bin ut-hub "hub-v2"
reset_logs
out=$(run_install --sha 33333333 --restart-app)
assert_contains "$out" "updated: ut-hub" "hub-only updates ut-hub"
assert_contains "$out" "restarted: hub" "hub-only restarts hub only"
assert_contains "$out" "skipped: node,app" "hub-only skips node and app"
lctl=$(cat "$LOG_DIR/launchctl.log")
assert_contains "$lctl" "kickstart -k gui/$(id -u)/com.untread.rs.hub" "hub-only restarts hub"
assert_not_contains "$lctl" "kickstart -k gui/$(id -u)/com.untread.rs.node" "hub-only does NOT kill node/agy"
assert_not_contains "$(cat "$LOG_DIR/app.log")" "pkill" "hub-only does not restart app"

# 5. ut-node changed: restarts node (and not hub/app).
make_bin ut-node "node-v2"
reset_logs
out=$(run_install --sha 44444444 --restart-app)
assert_contains "$out" "updated: ut-node" "node-only updates ut-node"
assert_contains "$out" "restarted: node" "node-only restarts node"
assert_contains "$out" "skipped: hub,app" "node-only skips hub and app"
lctl=$(cat "$LOG_DIR/launchctl.log")
assert_contains "$lctl" "kickstart -k gui/$(id -u)/com.untread.rs.node" "node-only restarts node"
assert_not_contains "$lctl" "kickstart -k gui/$(id -u)/com.untread.rs.hub" "node-only skips hub"

# 6. --force-restart with unchanged binaries: restarts hub, node, and app.
reset_logs
out=$(run_install --sha 44444444 --restart-app --force-restart)
assert_contains "$out" "updated: none" "force-restart does not needlessly recopy binaries"
assert_contains "$out" "restarted: hub,node,app" "force-restart restarts all"
lctl=$(cat "$LOG_DIR/launchctl.log")
assert_contains "$lctl" "kickstart -k gui/$(id -u)/com.untread.rs.hub" "force-restart kicks hub"
assert_contains "$lctl" "kickstart -k gui/$(id -u)/com.untread.rs.node" "force-restart kicks node"

# 7. Rollback on unhealthy hub update restores previous binary + hashes without killing untouched node.
make_bin ut-hub "hub-v3-broken"
reset_logs
FAIL_FLAG="$TMP_ROOT/fail-health"
touch "$FAIL_FLAG"
# Speed up the 20s health loop by temporarily stubbing sleep in this subtest.
cat > "$STUB_BIN/sleep" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod +x "$STUB_BIN/sleep"
if TEST_FAIL_HEALTH="$FAIL_FLAG" run_install --sha 55555555 --restart-app >/dev/null 2>&1; then
    echo "FAIL: expected unhealthy hub update to fail and roll back" >&2
    exit 1
fi
rm -f "$FAIL_FLAG" "$STUB_BIN/sleep"
assert_contains "$(cat "$BIN_DIR/ut-hub")" "hub-v2" "rollback restores previous ut-hub binary"
assert_contains "$(cat "$BIN_DIR/COMMIT")" "44444444" "rollback restores previous COMMIT"
lctl=$(cat "$LOG_DIR/launchctl.log")
assert_not_contains "$lctl" "kickstart -k gui/$(id -u)/com.untread.rs.node" "hub rollback does NOT kill untouched node"

# 8. Selective --only ut-app installs and restarts ONLY UnTread.app without requiring or restarting hub/node.
make_bin ut-app "app-v3-only"
rm -f "$TARGET_DIR/ut-hub" "$TARGET_DIR/ut-node" "$TARGET_DIR/ut"
reset_logs
out=$(run_install --sha 66666666 --only ut-app --no-commit-bump --restart-app)
assert_contains "$out" "updated: ut-app" "selective --only ut-app updates ut-app"
assert_contains "$out" "restarted: app" "selective --only ut-app restarts app"
assert_contains "$(cat "$BIN_DIR/.hashes/ut-app.commit")" "66666666" "per-component ut-app commit recorded"
assert_contains "$(cat "$BIN_DIR/COMMIT")" "44444444" "--no-commit-bump preserves overall COMMIT"
lctl=$(cat "$LOG_DIR/launchctl.log")
assert_not_contains "$lctl" "kickstart" "selective --only ut-app never touches launchctl"

# 9. Regression: relaunching UnTread.app strips updater/deploy detach env vars so the new GUI process
#    never inherits UT_LOCAL_UPDATER_DETACHED=1.
make_bin ut-app "app-v4-clean-env"
reset_logs
UT_LOCAL_UPDATER_DETACHED=1 UT_LOCAL_DEPLOY_DETACHED=1 UT_LOCAL_UPDATE_STATE="/tmp/fake.json" \
    run_install --sha 77777777 --only ut-app --no-commit-bump --restart-app >/dev/null
assert_contains "$(cat "$LOG_DIR/app.log")" "open -a $APP_BUNDLE detached=unset deploy=unset state=unset" \
    "relaunch strips updater/deploy env vars"

echo "install-local-v030 tests: all passed"
