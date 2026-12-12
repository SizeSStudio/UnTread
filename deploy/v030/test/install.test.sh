#!/bin/bash
# shellcheck disable=SC2015  # `check && check || fail` is meant: fail when either check fails
# deploy/v030/install.sh, real code path, with the real ut-deploy (built with a throwaway key baked in) against
# stand-ins: --prefix moves every path under a temp dir and UT_INSTALL_FAKE_BIN puts fake systemctl / journalctl /
# useradd / groupadd / getent / chown / sleep first in PATH (deploy/v030/test/lib.sh), so the script runs everything
# it would run as root without touching the host.
# Covers: refusals before anything live changes (incl. a deployer that doesn't run here), --replace-ts and its order,
# --sync-cmd (runs with TS stopped; data checked again after it), a failed first release and its retry, a live release
# that doesn't come up and its retry, the trap rollback (deployer, hook, data, TS deployer that never finishes),
# --rollback-to-ts (incl. a failing step), tampered / wrong-key / two-key releases, and the plain --prefix dry run.
# Run: bash deploy/v030/test/install.test.sh   (no root, no systemd; builds ut-deploy unless UT_E2E=<dir> is given)
# The root-only half (owners, flock, enable failure as root): root.test.sh.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; repo="$(cd "$here/../../.." && pwd)"
# shellcheck source=deploy/v030/test/lib.sh
. "$here/lib.sh"
S=$(mktemp -d); trap 'rm -rf "${S:?}"' EXIT
S="$(cd "$S" && pwd -P)"
fail() { echo "FAIL: $*" >&2; [ ! -f "$S/out" ] || sed 's/^/  | /' "$S/out" >&2; exit 1; }
ok() { echo "ok   $*"; }

E2E=${UT_E2E:-}
if [ -z "$E2E" ]; then E2E="$S/e2e"; bash "$here/build-test-deployer.sh" "$E2E" >/dev/null; fi
KEY="$E2E/k.pem"; hex=$(cat "$E2E/key.hex")
make_checkout "$S/v030" "$hex"
inst=(bash "$S/v030/install.sh")

P="$S/root"; U="$P/etc/systemd/system"
export FAKE_LOG="$S/calls" FAKE_STATE="$S/state" FAKE_APP="$P/srv/data/ut-app" FAKE_UNITS="$U" FAKE_DATA="$P/srv/ut"
mkdir -p "$FAKE_STATE"; : > "$FAKE_LOG"
make_fakes "$S/fake"
export UT_INSTALL_FAKE_BIN="$S/fake"
echo 2 > "$FAKE_STATE/ts-busy"   # the TS deployer is busy for two polls
echo active > "$FAKE_STATE/hub"  # the TS hub is running

a=$(rel_arch); rel="$S/rel"
make_release "$rel" ut-v0.30.0 "$KEY" "$E2E/ut-deploy"

run() { : > "$FAKE_LOG"; rm -f "$FAKE_STATE/busy-n"; "${inst[@]}" "$@" --prefix "$P" > "$S/out" 2>&1; }
touched_ts() { grep -qE 'systemctl (disable|stop|enable)' "$FAKE_LOG"; }
live() { readlink "$FAKE_APP/current" 2>/dev/null | sed 's#^releases/##'; }
restored() { ts_intact && grep -q 'putting it back' "$S/out" && grep -q 'enable --now ut-hub.service' "$FAKE_LOG"; }
ts_install

run --from "$rel" && fail "fresh install beside the TS units"
ts_intact && ! touched_ts || fail "refused fresh install changed something"
ok "plain install refused beside the TS units"

run --from "$rel" --replace-ts && fail "--replace-ts before the §9.3.2 data is in /srv/ut"
grep -q 'nothing was changed' "$S/out" && grep -q -- '--sync-cmd' "$S/out" && ts_intact && ! touched_ts ||
  fail "refusal touched the TS install, or did not say how to proceed"
ok "--replace-ts refused before the first data copy, TS untouched"

mkdir -p "$P/srv/ut/config"; : > "$P/srv/ut/secrets.env"; chmod 0644 "$P/srv/ut/secrets.env"
run --from "$rel" --replace-ts && fail "secrets.env readable by others accepted"
ts_intact && ! touched_ts || fail "refusal touched the TS install"
chmod 0600 "$P/srv/ut/secrets.env"
ok "--replace-ts refused with a 0644 secrets.env"

run --from "$rel" --replace-ts && fail "secrets.env without the Feishu keys accepted"
grep -q 'FEISHU_APP_ID' "$S/out" && ts_intact && ! touched_ts || fail "no-keys refusal unclear or touched TS"
printf 'FEISHU_APP_ID=cli_fake_app\nFEISHU_APP_SECRET=""\n' > "$P/srv/ut/secrets.env"
run --from "$rel" --replace-ts && fail "an empty quoted FEISHU_APP_SECRET accepted"
grep -q 'FEISHU_APP_SECRET' "$S/out" && ts_intact && ! touched_ts || fail "empty-value refusal unclear or touched TS"
printf 'FEISHU_APP_ID=cli_fake_app\nexport FEISHU_APP_SECRET="fake-app-secret-value"\n' > "$P/srv/ut/secrets.env"
run --from "$rel" --replace-ts && fail "missing agent-home accepted"
grep -q 'agent-home' "$S/out" && ts_intact && ! touched_ts || fail "no-agent-home refusal unclear or touched TS"
! grep -q 'fake-app-secret-value' "$S/out" || fail "a secret value reached the output"
mkdir -p "$P/srv/ut/agent-home"
printf 'outbox: { tick_ms: 500 }\n' > "$P/srv/ut/config/hub.yaml"; chmod 0664 "$P/srv/ut/config/hub.yaml"
run --from "$rel" --replace-ts && fail "a group-writable hub.yaml accepted"
grep -q 'hub.yaml' "$S/out" && ts_intact && ! touched_ts || fail "writable-config refusal unclear or touched TS"
chmod 0644 "$P/srv/ut/config/hub.yaml"
ok "--replace-ts refused without the Feishu keys, with an empty value, without agent-home or with a writable config, never printing a value"

printf '#!/bin/sh\necho "wrong arch" >&2\nexit 3\n' > "$S/bad-deployer"
make_release "$S/rel-bad" ut-v0.30.0 "$KEY" "$S/bad-deployer"
run --from "$S/rel-bad" --replace-ts && fail "a deployer that does not run here"
grep -q 'does not run on this host; nothing was changed' "$S/out" && ts_intact && ! touched_ts || fail "bad deployer"
ok "--replace-ts refused when the downloaded ut-deploy does not run here, TS untouched"

# N1: the first release fails (config the new hub can't use, say): TS comes back, nothing of the attempt is "live".
touch "$FAKE_STATE/hub-fail-ut-v0.30.0"
run --from "$rel" --replace-ts && fail "failed first release reported success"
restored || fail "no automatic rollback to TS"
[ ! -e "$U/ut-relay.service" ] || fail "our relay unit left behind"
[ -z "$(live)" ] || fail "a release that never came up is still current"
[ ! -e "$FAKE_APP/state/high-water" ] || fail "a release that never came up set the high-water mark"
grep -q 'ut-v0.30.0 FAILED prev=- nothing to roll back to' "$FAKE_APP/deploys.log" || fail "not recorded"
ok "a failed first release rolls back to TS; current withdrawn, no high-water mark"

# Fixed: the retry goes live (it used to report success with the hub down), with the last sync in between.
rm "$FAKE_STATE/hub-fail-ut-v0.30.0"
run --from "$rel" --replace-ts --sync-cmd "echo sync-ran >> '$FAKE_LOG'; touch '$P/srv/ut/synced'" || fail "--replace-ts retry"
for u in ut-hub.service ut-relay.service ut-deploy.service ut-deploy.timer; do
  grep -q '^# managed-by: deploy/v030/install.sh' "$U/$u" || fail "$u is not ours after --replace-ts"
done
grep -q '^# managed-by: deploy/v030/install.sh' "$U/ut-node.service" || fail "Rust ut-node.service was not installed"
grep -q '^UT_DEPLOY_ROOT=/srv/data/ut-app$' "$P/etc/ut/deploy.env" || fail "deploy.env not replaced"
[ "$(readlink "$P/usr/local/bin/ut")" = /srv/data/ut-app/current/ut ] || fail "ut CLI link"
{ [ ! -e "$P/usr/local/bin/sbot" ] && [ ! -L "$P/usr/local/bin/sbot" ]; } || fail "sbot link left behind"
b=$(backup_of "$S/out"); [ -n "$b" ] || fail "no rollback hint"
said=$(grep -n 'TS backup:' "$S/out" | head -n 1 | cut -d: -f1); moved=$(grep -n 'TS units and files moved' "$S/out" | cut -d: -f1)
[ -n "$said" ] && [ "$said" -lt "$moved" ] || fail "backup path not printed before the TS units were moved"
grep -q node "$P$b/units/ut-hub.service" && [ -f "$P$b/units/ut-node.service" ] || fail "TS units not backed up"
grep -qx 'ut-hub.service enabled' "$P$b/enabled" && grep -qx 'ut-node.service enabled' "$P$b/enabled" ||
  fail "enabled state not recorded"
[ "$(live)" = ut-v0.30.0 ] && [ -x "$FAKE_APP/current/ut-hub" ] || fail "first release not switched"
grep -q ' ut-v0.30.0 ok prev=-' <<< "$(tail -n 1 "$FAKE_APP/deploys.log")" || fail "not recorded as ok"
[ "$(cat "$FAKE_APP/state/high-water")" = ut-v0.30.0 ] || fail "high-water mark"
[ -e "$P/srv/ut/synced" ] || fail "--sync-cmd did not run"
order=$(grep -E 'disable --now ut-deploy.timer|is-active ut-deploy.service|disable --now ut-hub.service|sync-ran|systemctl start ut-hub.service|is-active ut-hub.service|enable ut-hub.service' "$FAKE_LOG" |
  uniq | tr '\n' '|')
# The timer is disabled first (before waiting), and again with the other TS units when they are backed up. The sync
# runs with TS stopped and before the new hub starts; install.sh then checks the unit is active itself.
# Before the sync, every stopped TS unit is checked to be really down (F2).
want='systemctl disable --now ut-deploy.timer|systemctl is-active ut-deploy.service|systemctl disable --now ut-hub.service|systemctl disable --now ut-deploy.timer|systemctl is-active ut-hub.service|systemctl is-active ut-deploy.service|sync-ran|systemctl start ut-hub.service|systemctl is-active ut-hub.service|systemctl enable ut-hub.service|'
[ "$order" = "$want" ] || fail "order: $order"
# Three polls while waiting for the TS deployer, one more for the stopped-check.
[ "$(grep -c 'is-active ut-deploy.service' "$FAKE_LOG")" = 4 ] || fail "did not wait for the running TS deployer"
grep -q 'journalctl _SYSTEMD_INVOCATION_ID=inv' "$FAKE_LOG" || fail "the deployer did not read this start's journal"
grep -q 'chown ut:ut .*/srv/ut$' "$FAKE_LOG" && grep -q 'useradd .* ut-relay' "$FAKE_LOG" || fail "accounts / ownership"
ok "retry after the fix goes live: wait for TS deployer, back up TS, last sync, real ut-deploy, hub up, unit active"

run --from "$rel" || fail "second plain run (idempotent)"
[ "$(live)" = ut-v0.30.0 ] || fail "second run"
ok "second plain run is idempotent"

run --rollback-to-ts "$b" || fail "--rollback-to-ts"
ts_intact || fail "TS install not restored"
[ ! -e "$U/ut-relay.service" ] || fail "our relay unit left behind"
grep -q 'enable --now ut-hub.service' "$FAKE_LOG" && grep -q 'enable --now ut-node.service' "$FAKE_LOG" &&
  grep -q 'enable --now ut-deploy.timer' "$FAKE_LOG" || fail "TS units not started again"
! grep -q 'enable --now ut-relay.service' "$FAKE_LOG" || fail "a unit that was disabled got enabled"
ok "--rollback-to-ts restores TS and starts what was enabled"

mkdir -p "$P/empty-backup/units"; : > "$P/empty-backup/enabled"
run --rollback-to-ts /empty-backup && fail "empty backup accepted"
ok "--rollback-to-ts refuses an empty backup"

# N1, the other shape: ut-v0.30.0 is current from before, but the hub doesn't come up on it now. The deployer used to
# call that "already live" and exit 0; now it re-runs the health gate and fails, and install.sh checks the unit too.
touch "$FAKE_STATE/hub-fail-ut-v0.30.0"
run --from "$rel" --replace-ts && fail "a live release that does not come up reported success"
restored || fail "no automatic rollback to TS"
grep -q 'did not come up when started by hand' "$FAKE_APP/deploys.log" || fail "not recorded"
rm "$FAKE_STATE/hub-fail-ut-v0.30.0"
run --from "$rel" --replace-ts || fail "retry after the live release was fixed"
grep -q 'its last start FAILED' "$S/out" && grep -q 'ok prev=- (started by hand)' <<< "$(tail -n 1 "$FAKE_APP/deploys.log")" ||
  fail "retry did not go through the health gate"
run --rollback-to-ts "$(backup_of "$S/out")" || fail "--rollback-to-ts"
ok "a live release that is down fails the run; after the fix the retry gates it again and succeeds"

run --from "$rel" --replace-ts --sync-cmd false && fail "failing --sync-cmd"
restored && grep -q -- '--sync-cmd failed' "$S/out" || fail "no rollback after a failed hook"
! grep -q 'systemctl start ut-hub.service' "$FAKE_LOG" || fail "the new hub started after a failed hook"
ok "a failing --sync-cmd rolls back to TS before the new hub starts"

run --from "$rel" --replace-ts --sync-cmd "rm -rf '$P/srv/ut/config'" && fail "data gone after the hook"
restored && grep -q 'not there yet' "$S/out" || fail "data not checked again after the hook"
mkdir -p "$P/srv/ut/config"
ok "data is checked again after --sync-cmd; missing data rolls back to TS"

run --from "$rel" --replace-ts --sync-cmd 'false; true' && fail "hook with a failing middle step"
restored && grep -q -- '--sync-cmd failed' "$S/out" || fail "a failing middle step of the hook was ignored"
run --from "$rel" --replace-ts --sync-cmd 'false | cat' && fail "hook with a failing pipe stage"
restored && grep -q -- '--sync-cmd failed' "$S/out" || fail "a failing pipe stage of the hook was ignored"
ok "--sync-cmd runs strict: a failing middle step or pipe stage rolls back to TS"

touch "$FAKE_STATE/fail-disable-now-ut-hub.service"
run --from "$rel" --replace-ts --sync-cmd "touch '$S/hook-ran'" && fail "TS hub that would not stop"
rm "$FAKE_STATE/fail-disable-now-ut-hub.service"
restored && grep -q 'could not stop TS ut-hub.service' "$S/out" || fail "a TS unit that failed to stop was ignored"
[ ! -e "$S/hook-ran" ] || fail "the hook ran while TS could not be stopped"
touch "$FAKE_STATE/ts-stays-active"
run --from "$rel" --replace-ts --sync-cmd "touch '$S/hook-ran'" && fail "TS hub still running after disable"
rm "$FAKE_STATE/ts-stays-active"
restored && grep -q 'TS ut-hub.service is still active' "$S/out" || fail "a TS hub still running was not caught"
[ ! -e "$S/hook-ran" ] || fail "the hook ran while TS was still running"
! grep -q 'systemctl start ut-hub.service' "$FAKE_LOG" || fail "the new hub started while TS was still running"
ok "TS must really be down before the sync: a unit that won't stop, or still runs, rolls back to TS"

echo forever > "$FAKE_STATE/ts-busy"
UT_INSTALL_TS_WAIT_SECS=10 run --from "$rel" --replace-ts && fail "TS deployer that never finishes"
restored && grep -q 'still running after 10s' "$S/out" || fail "no rollback after waiting out the TS deployer"
grep -q 'enable --now ut-deploy.timer' "$FAKE_LOG" || fail "TS timer not re-enabled"
echo 2 > "$FAKE_STATE/ts-busy"
ok "a TS deploy that outlasts the wait: gives up, TS (and its timer) back"

run --from "$rel" --replace-ts || fail "--replace-ts"
b=$(backup_of "$S/out")
touch "$FAKE_STATE/fail-enable-now-ut-hub.service"
run --rollback-to-ts "$b" && fail "a failing rollback step reported success"
rm "$FAKE_STATE/fail-enable-now-ut-hub.service"
grep -q 'rollback step failed: sc enable --now ut-hub.service' "$S/out" && grep -q '1 rollback step(s) failed' "$S/out" ||
  fail "failed step not reported"
ts_intact && grep -q 'enable --now ut-deploy.timer' "$FAKE_LOG" && grep -q 'enable --now ut-node.service' "$FAKE_LOG" ||
  fail "steps after the failed one were skipped"
ok "--rollback-to-ts keeps going past a failed step and reports it"

rm -f "${U:?}"/*
run --from "$rel" --replace-ts && fail "--replace-ts with no TS unit"
ok "--replace-ts refused when there is no TS unit"

rm -rf "${P:?}" "${FAKE_STATE:?}"; mkdir -p "$P/srv/ut" "$FAKE_STATE"
echo x >> "$rel/ut-hub-$a-linux"
run --from "$rel" && fail "tampered release accepted"
[ ! -e "$P/srv/data/ut-app" ] || fail "tampered release left files"
make_release "$rel" ut-v0.30.0 "$KEY" "$E2E/ut-deploy"
openssl genpkey -algorithm ed25519 -out "$S/k2.pem" 2>/dev/null
printf '%s\n' "$(key_hex "$S/k2.pem")" > "$S/v030/release-signing.pub"
run --from "$rel" && fail "wrong key accepted"
grep -q '  key ' "$S/out" || fail "openssl's message not shown"
printf '# current\n%s\n# next\n%s\n' "$(key_hex "$S/k2.pem")" "$hex" > "$S/v030/release-signing.pub"
run --from "$rel" || fail "second key line not accepted"
[ "$(live)" = ut-v0.30.0 ] || fail "fresh install not live"
ok "tampered and wrong-key releases refused (openssl output kept); either key line verifies; fresh install live"

# Without stand-ins --prefix only prints the system commands; nothing goes live.
rm -rf "${P:?}"; mkdir -p "$P"
: > "$FAKE_LOG"; UT_INSTALL_FAKE_BIN="" "${inst[@]}" --from "$rel" --prefix "$P" > "$S/out" 2>&1 || fail "dry run"
grep -q '(dry) systemctl enable ut-hub.service' "$S/out" && ! grep -q systemctl "$FAKE_LOG" && [ -z "$(live)" ] ||
  fail "dry run ran something"
ok "plain --prefix is a dry run"
echo "install.test.sh: ok"
