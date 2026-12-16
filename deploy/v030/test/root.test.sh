#!/bin/bash
# shellcheck disable=SC2015  # `check && check || fail` is meant: fail when either check fails
# shellcheck disable=SC2012  # `ls -ln` for owners and modes: GNU and BSD stat disagree on flags; temp paths, no odd names
# The root half of the v0.30 deploy tests (CI: the `sudo` step in check.yml), like deploy/core/test/sbot-deploy.test.sh:
# the real ut-deploy (throwaway key baked in, see build-test-deployer.sh) running as root, against stand-in systemctl /
# journalctl / curl (deploy/v030/test/lib.sh). Every path is under one temp dir; no real unit, account or system path
# is touched (install.sh runs with --prefix and its system commands go to the stand-ins).
# Covers: a failed first release and its retry, release files root-owned (chown_tree_root), the root-only directory
# check, the data-owner check before the hub stops, `recover` restoring a snapshot (owner kept), `systemctl stop` /
# `start` failures, the deployer's own lock, install.sh waiting on the TS deployer's flock (and giving up), and an
# enable failure after the new hub is up. The production Https source is used (GitHub list + downloads via curl).
#   bash deploy/v030/test/build-test-deployer.sh <dir>; sudo env UT_E2E=<dir> bash deploy/v030/test/root.test.sh
# ROOT_TEST_ANY_USER=1 runs it unprivileged (the owner checks and flock parts are skipped): a local smoke run only.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; repo="$(cd "$here/../../.." && pwd)"
# shellcheck source=deploy/v030/test/lib.sh
. "$here/lib.sh"
asroot=0; [ "$(id -u)" != 0 ] || asroot=1
[ "$asroot" = 1 ] || [ -n "${ROOT_TEST_ANY_USER:-}" ] || { echo "run as root (sudo env UT_E2E=<dir> bash $0)" >&2; exit 2; }
E2E=${UT_E2E:?build the deployer first: bash deploy/v030/test/build-test-deployer.sh <dir>, then UT_E2E=<dir>}
T=$(mktemp -d); trap 'rm -rf "${T:?}"' EXIT
T="$(cd "$T" && pwd -P)"
fail() { echo "FAIL: $*" >&2; [ ! -f "$T/out" ] || sed 's/^/  | /' "$T/out" >&2; exit 1; }
ok() { echo "ok   $*"; }
skip() { echo "skip $* (not root)"; }
uid_of() { ls -lnd "$1" | awk '{print $3}'; }
have_flock() { [ "$asroot" = 1 ] && command -v flock >/dev/null; }

install -m 0755 "$E2E/ut-deploy" "$T/ut-deploy"
KEY="$E2E/k.pem"; hex=$(cat "$E2E/key.hex")
F="$T/fake"; make_fakes "$F"
export FAKE_LOG="$T/calls" FAKE_STATE="$T/state"
mkdir -p "$FAKE_STATE/gh"; : > "$FAKE_LOG"
nobody=$(id -u nobody 2>/dev/null || echo 65534)

# ---- ut-deploy itself, as root ----
APP="$T/app"; DATA="$T/data"
export FAKE_APP="$APP" FAKE_UNITS="$T/units" FAKE_DATA="$DATA"
mkdir -p "$FAKE_UNITS" "$DATA"
cp "$repo/deploy/v030/systemd/ut-hub.service" "$repo/deploy/v030/systemd/ut-relay.service" "$FAKE_UNITS/"
echo good > "$DATA/ut.db"
[ "$asroot" = 0 ] || chown "$nobody" "$DATA" "$DATA/ut.db"

publish() { make_release "$FAKE_STATE/gh/$1" "$1" "$KEY" "$T/ut-deploy"; }
list() {
  local t sep=""
  { printf '['; for t in "$@"; do printf '%s{"tag_name":"%s","draft":false,"prerelease":false}' "$sep" "$t"; sep=,; done
    printf ']\n'; } > "$FAKE_STATE/gh/releases.json"
}
ud() {
  : > "$FAKE_LOG"
  env PATH="$F:$PATH" UT_DEPLOY_ROOT="$APP" UT_DEPLOY_DATA="$DATA" UT_DEPLOY_STATE="$APP/state" \
    UT_DEPLOY_RELEASES_URL=https://dl.example.invalid/r UT_DEPLOY_RELEASES_API=https://api.example.invalid/repos/o/r/releases \
    UT_DEPLOY_HEALTH_SECS=3 UT_DEPLOY_SETTLE_SECS=0 "$T/ut-deploy" "$@" > "$T/out" 2>&1
}
live() { readlink "$APP/current" 2>/dev/null | sed 's#^releases/##'; }
hub() { cat "$FAKE_STATE/hub"; }
starts() { grep -c 'systemctl start ut-hub.service' "$FAKE_LOG" || true; }
sctl() { PATH="$F:$PATH" systemctl "$@"; }

publish ut-v0.30.0; list ut-v0.30.0
touch "$FAKE_STATE/hub-fail-ut-v0.30.0"
ud --version ut-v0.30.0 && fail "a first release that does not come up exited 0"
[ -z "$(live)" ] && [ "$(hub)" != active ] || fail "failed first release left current or a running hub"
rm "$FAKE_STATE/hub-fail-ut-v0.30.0"
ud --version ut-v0.30.0 || fail "retry after the fix"
[ "$(live)" = ut-v0.30.0 ] && [ "$(hub)" = active ] || fail "retry not live"
ud --if-new || fail "timer on the live release"
[ "$(starts)" = 0 ] || fail "the timer restarted a running live hub"
ok "first release fails → fixed → retry goes live; the timer leaves it alone"

if [ "$asroot" = 1 ]; then
  for f in "$APP/releases/ut-v0.30.0" "$APP/releases/ut-v0.30.0"/*; do
    [ "$(uid_of "$f")" = 0 ] || fail "$f is not root-owned"
    case "$(ls -ld "$f" | cut -c6,9)" in *w*) fail "$f is writable by others" ;; esac
  done
  [ "$(ls -ld "$APP/state" | cut -c1-10)" = drwx------ ] || fail "state/ is not 0700"
  ok "release files root:root, not group/other writable; state/ 0700"

  publish ut-v0.30.1; list ut-v0.30.0 ut-v0.30.1
  chmod 0770 "$APP/state"
  ud --version ut-v0.30.1 && fail "group-writable state/ accepted"
  grep -q 'must be root-owned and 0700' "$T/out" && [ "$(starts)" = 0 ] && [ "$(live)" = ut-v0.30.0 ] || fail "state/ check"
  chmod 0700 "$APP/state"; chown "$nobody" "$APP/releases"
  ud --version ut-v0.30.1 && fail "releases/ owned by another account accepted"
  grep -q 'must be root-owned' "$T/out" && [ "$(starts)" = 0 ] || fail "releases/ check"
  chown 0 "$APP/releases"
  ok "root-only directories: refused when another account could write them, nothing stopped"

  chown 0 "$DATA/ut.db"
  ud --version ut-v0.30.1 && fail "ut.db of another owner accepted"
  grep -q 'not a plain file of the data directory' "$T/out" && ! grep -q 'systemctl stop' "$FAKE_LOG" && [ "$(hub)" = active ] ||
    fail "owner mismatch not refused before the hub stopped"
  chown "$nobody" "$DATA/ut.db"
  ok "ut.db not owned by UT_HOME's owner: refused before the hub stops (N7)"
else
  skip "root-owned release files, root-only directory check, data owner check"
  publish ut-v0.30.1; list ut-v0.30.0 ut-v0.30.1
fi

mv "$DATA/ut.db" "$T/db.keep"; ln -s "$T/db.keep" "$DATA/ut.db"
ud --version ut-v0.30.1 && fail "a link at ut.db accepted"
! grep -q 'systemctl stop' "$FAKE_LOG" && [ "$(hub)" = active ] || fail "link not refused before the hub stopped"
rm "$DATA/ut.db"; mv "$T/db.keep" "$DATA/ut.db"
ok "a link at ut.db: refused before the hub stops"

touch "$FAKE_STATE/fail-stop-ut-hub.service-once"
ud --version ut-v0.30.1 && fail "systemctl stop failure exited 0"
[ "$(live)" = ut-v0.30.0 ] && [ "$(hub)" = active ] && [ ! -e "$APP/state/pending" ] || fail "after a failed stop"
ok "systemctl stop fails: nothing switched, hub still running, no pending left"

touch "$FAKE_STATE/hub-fail-ut-v0.30.1"
ud --version ut-v0.30.1 && fail "a release that does not come up exited 0"
[ "$(live)" = ut-v0.30.0 ] && [ "$(hub)" = active ] && [ "$(cat "$DATA/ut.db")" = good ] || fail "rollback"
[ "$asroot" = 0 ] || [ "$(uid_of "$DATA/ut.db")" = "$nobody" ] || fail "restored ut.db not given back to UT_HOME's owner"
rm "$FAKE_STATE/hub-fail-ut-v0.30.1"
touch "$FAKE_STATE/fail-start-ut-hub.service-once"
ud --version ut-v0.30.1 && fail "systemctl start failure exited 0"
[ "$(live)" = ut-v0.30.0 ] && [ "$(hub)" = active ] || fail "after a failed start"
ok "the new hub migrates then dies, or systemctl start fails: rolled back, ut.db restored (owner kept)"

# recover: a deployer killed after switching to a bad release, with a snapshot recorded in `pending`.
publish ut-v0.30.2; list ut-v0.30.0 ut-v0.30.1 ut-v0.30.2
ud --version ut-v0.30.2 --no-restart || fail "stage"
[ "$(live)" = ut-v0.30.2 ] || fail "not staged"
sctl stop ut-hub.service
snap="$APP/state/backups/1-ut-v0.30.2"; mkdir -p "$snap"; echo from-snapshot > "$snap/ut.db"
echo mangled > "$DATA/ut.db"
touch "$FAKE_STATE/hub-fail-ut-v0.30.2"
printf 'tag ut-v0.30.2\nprev ut-v0.30.0\nsnapshot %s\n' "$snap" > "$APP/state/pending"
ud --if-new || fail "timer after an interrupted deploy: $(cat "$T/out")"
[ "$(live)" = ut-v0.30.0 ] && [ "$(hub)" = active ] && [ ! -e "$APP/state/pending" ] || fail "recover"
[ "$(cat "$DATA/ut.db")" = from-snapshot ] || fail "snapshot not restored"
[ "$asroot" = 0 ] || [ "$(uid_of "$DATA/ut.db")" = "$nobody" ] || fail "restored ut.db owner"
grep -q 'ut-v0.30.2 FAILED prev=ut-v0.30.0 rolled back to ut-v0.30.0' "$APP/deploys.log" || fail "not recorded"
ok "recover: the interrupted bad release is rolled back and its snapshot restored"

if have_flock; then
  flock "$APP/.lock" sleep 6 & holder=$!   # outlasts two runs that each retry the lock for ~1 s
  sleep 0.5
  ud --if-new || fail "timer while locked should exit 0"
  grep -q 'another deploy is running' "$T/out" || fail "timer did not see the lock"
  ud --version ut-v0.30.0 && fail "manual run while locked exited 0"
  wait "$holder"
  ok "the deployer's own lock: timer exits 0 quietly, a manual run fails"
else
  skip "deployer lock held by flock(1)"
fi

# ---- install.sh as root, under a prefix, with the real deployer ----
make_checkout "$T/v030" "$hex"
P="$T/root"; U="$P/etc/systemd/system"
export FAKE_APP="$P/srv/data/ut-app" FAKE_UNITS="$U" FAKE_DATA="$P/srv/ut" UT_INSTALL_FAKE_BIN="$F"
rm -f "$FAKE_STATE"/hub-fail-* "$FAKE_STATE"/fail-*
ts_install
mkdir -p "$P/srv/ut/config" "$P/srv/ut/agent-home"
(umask 077; printf 'FEISHU_APP_ID=cli_fake_app\nFEISHU_APP_SECRET=fake-app-secret-value\n' > "$P/srv/ut/secrets.env")
echo active > "$FAKE_STATE/hub"
make_release "$T/rel" ut-v0.30.0 "$KEY" "$T/ut-deploy"
run() { : > "$FAKE_LOG"; bash "$T/v030/install.sh" "$@" --prefix "$P" > "$T/out" 2>&1; }
restored() { ts_intact && grep -q 'putting it back' "$T/out" && grep -q 'enable --now ut-hub.service' "$FAKE_LOG"; }

touch "$FAKE_STATE/fail-enable-now-ut-deploy.timer-once"
run --from "$T/rel" --replace-ts && fail "enable failure after the new hub was up exited 0"
restored || fail "no rollback to TS after enable_ours failed"
grep -q 'systemctl start ut-hub.service' "$FAKE_LOG" || fail "the new hub never started (failure too early to test this)"
ok "enable_ours fails after the new hub is up: rolled back to TS"

if have_flock; then
  mkdir -p "$P/srv/data/ut-hub-app"; : > "$P/srv/data/ut-hub-app/.lock"
  flock "$P/srv/data/ut-hub-app/.lock" sleep 2 & holder=$!
  sleep 0.5
  run --from "$T/rel" --replace-ts || fail "--replace-ts after waiting for the TS lock"
  wait "$holder"
  grep -q 'waiting for a running TS deploy' "$T/out" || fail "did not wait for the TS deployer's lock"
  for f in "$FAKE_APP/releases/ut-v0.30.0"/*; do [ "$(uid_of "$f")" = 0 ] || fail "$f not root-owned"; done
  run --rollback-to-ts "$(backup_of "$T/out")" || fail "--rollback-to-ts"
  ok "install.sh waits on the TS deployer's flock, then cuts over (release root-owned)"

  flock "$P/srv/data/ut-hub-app/.lock" sleep 3 & holder=$!
  sleep 0.5
  UT_INSTALL_TS_WAIT_SECS=1 run --from "$T/rel" --replace-ts && fail "TS lock held past the wait exited 0"
  restored && grep -q 'still holds' "$T/out" || fail "no rollback after the TS lock wait timed out"
  wait "$holder"
  ok "the TS deployer's lock held past the wait: gives up, TS back"
else
  skip "install.sh waiting on the TS deployer's flock"
fi
echo "root.test.sh: ok"
