#!/bin/bash
# shellcheck disable=SC2015  # `check && check || fail` is meant: fail when either check fails
# shellcheck disable=SC2016  # the stand-ins expand $* and $FAKE_LOG when they run, not here
# deploy/v030/install.sh, real code path, against stand-ins: --prefix moves every path under a temp dir and
# UT_INSTALL_FAKE_BIN puts fake systemctl / useradd / groupadd / getent / chown / sleep first in PATH, so the script
# runs everything it would run as root (including the downloaded ut-deploy, a stub here) without touching the host.
# Covers: refusals before anything live changes, --replace-ts and its order, the trap rollback, --rollback-to-ts,
# tampered / wrong-key / two-key releases, and the plain --prefix dry run. Throwaway Ed25519 key in a temp dir.
# Run: bash deploy/v030/test/install.test.sh   (no root, no systemd)
set -euo pipefail
repo="$(cd "$(dirname "$0")/../../.." && pwd)"
S=$(mktemp -d); trap 'rm -rf "${S:?}"' EXIT
fail() { echo "FAIL: $*" >&2; [ ! -f "$S/out" ] || sed 's/^/  | /' "$S/out" >&2; exit 1; }
ok() { echo "ok   $*"; }

# A copy of deploy/v030 whose public key is the throwaway one.
cp -R "$repo/deploy/v030" "$S/v030"; rm -rf "${S:?}/v030/ut-deploy"
openssl genpkey -algorithm ed25519 -out "$S/k.pem" 2>/dev/null
hexof() { openssl pkey -in "$1" -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n'; }
hex=$(hexof "$S/k.pem")
printf '# test key\n%s\n' "$hex" > "$S/v030/release-signing.pub"
inst=(bash "$S/v030/install.sh")

# Stand-ins. Every call is logged; systemctl reports the TS deployer busy for two polls, the TS units enabled.
F="$S/fake"; mkdir -p "$F"; export FAKE_LOG="$S/calls"; : > "$FAKE_LOG"
cat > "$F/systemctl" <<'SH'
#!/bin/bash
echo "systemctl $*" >> "$FAKE_LOG"
case "$1" in
  is-active) n=$(( $(cat "$FAKE_LOG.busy" 2>/dev/null || echo 0) + 1 )); echo $n > "$FAKE_LOG.busy"
             if [ $n -le 2 ]; then echo activating; else echo inactive; exit 3; fi ;;
  is-enabled) case "$2" in ut-deploy.service) echo static ;; ut-relay.service) echo disabled; exit 1 ;; *) echo enabled ;; esac ;;
esac
exit 0
SH
for c in useradd groupadd chown sleep; do printf '#!/bin/sh\necho "%s $*" >> "$FAKE_LOG"\n' "$c" > "$F/$c"; done
printf '#!/bin/sh\necho "getent $*" >> "$FAKE_LOG"\nexit 2\n' > "$F/getent"
chmod +x "$F"/*
export UT_INSTALL_FAKE_BIN="$F"

# A release in the workflow's format. Its ut-deploy is a stub that does what the real one does to the outside world
# (current link, systemctl start); every file is 0644, as a browser or curl -O leaves a download.
arch=$(uname -m); rel="$S/rel"; mkdir "$rel"
for b in ut ut-hub ut-relay ut-node; do echo "fake $b" > "$rel/$b-$arch-linux"; done
cat > "$rel/ut-deploy-$arch-linux" <<'SH'
#!/bin/sh
echo "ut-deploy $* root=$UT_DEPLOY_ROOT data=$UT_DEPLOY_DATA" >> "$FAKE_LOG"
case "$1" in
  --status) echo "live: -" ;;
  --from) tag=$(head -n 1 "$2/VERSION"); mkdir -p "$UT_DEPLOY_ROOT/releases/$tag"
          ln -sfn "releases/$tag" "$UT_DEPLOY_ROOT/current"; systemctl start ut-hub.service
          [ ! -e "$UT_DEPLOY_DATA/FAIL" ] || { echo "hub did not come up" >&2; exit 1; } ;;
esac
SH
printf 'ut-v0.30.0\nabc\n' > "$rel/VERSION"
chmod 0644 "$rel"/*
sign() { (cd "$rel" && sha256sum -- *-linux VERSION | LC_ALL=C sort -k2 > ../SUMS) && mv "$S/SUMS" "$rel/SHA256SUMS"
         openssl pkeyutl -sign -inkey "$1" -rawin -in "$rel/SHA256SUMS" -out "$rel/SHA256SUMS.sig"; }
sign "$S/k.pem"

# The TS install as it is on the server today (hub, deployer, node), and its files.
P="$(cd "$S" && pwd -P)/root"; U="$P/etc/systemd/system"
ts_install() {
  mkdir -p "$U" "$P/etc/ut" "$P/usr/local/bin"
  cp "$repo"/deploy/hub/{ut-hub.service,ut-deploy.service,ut-deploy.timer} "$repo/deploy/node/ut-node.service" "$U/"
  cp "$repo/deploy/hub/deploy-hub.env.in" "$P/etc/ut/deploy.env"
  rm -f "$P/usr/local/bin/ut" "$P/usr/local/bin/sbot"
  echo ts-cli > "$P/usr/local/bin/ut"; ln -s ut "$P/usr/local/bin/sbot"
}
ts_intact() {
  grep -q 'node hub/src/main.ts' "$U/ut-hub.service" && [ -f "$U/ut-node.service" ] && [ -f "$U/ut-deploy.timer" ] &&
    grep -q '^UT_DEPLOY_APP=' "$P/etc/ut/deploy.env" && [ "$(cat "$P/usr/local/bin/ut")" = ts-cli ] &&
    [ "$(readlink "$P/usr/local/bin/sbot")" = ut ]
}
run() { : > "$FAKE_LOG"; rm -f "$FAKE_LOG.busy"; "${inst[@]}" "$@" --prefix "$P" > "$S/out" 2>&1; }
touched_ts() { grep -qE 'systemctl (disable|stop|enable)' "$FAKE_LOG"; }
ts_install

run --from "$rel" && fail "fresh install beside the TS units"
ts_intact && ! touched_ts || fail "refused fresh install changed something"
ok "plain install refused beside the TS units"

run --from "$rel" --replace-ts && fail "--replace-ts before the §9.3.3 data is in /srv/ut"
grep -q 'nothing was changed' "$S/out" && ts_intact && ! touched_ts || fail "refusal touched the TS install"
ok "--replace-ts refused before the data migration, TS untouched"

mkdir -p "$P/srv/ut/config"; : > "$P/srv/ut/secrets.env"; chmod 0644 "$P/srv/ut/secrets.env"
run --from "$rel" --replace-ts && fail "secrets.env readable by others accepted"
ts_intact && ! touched_ts || fail "refusal touched the TS install"
chmod 0600 "$P/srv/ut/secrets.env"
ok "--replace-ts refused with a 0644 secrets.env"

run --from "$rel" --replace-ts || fail "--replace-ts"
for u in ut-hub.service ut-relay.service ut-deploy.service ut-deploy.timer; do
  grep -q '^# managed-by: deploy/v030/install.sh' "$U/$u" || fail "$u is not ours after --replace-ts"
done
[ ! -e "$U/ut-node.service" ] || fail "TS ut-node.service left installed"
grep -q '^UT_DEPLOY_ROOT=/srv/data/ut-app$' "$P/etc/ut/deploy.env" || fail "deploy.env not replaced"
[ "$(readlink "$P/usr/local/bin/ut")" = /srv/data/ut-app/current/ut ] || fail "ut CLI link"
{ [ ! -e "$P/usr/local/bin/sbot" ] && [ ! -L "$P/usr/local/bin/sbot" ]; } || fail "sbot link left behind"
b=$(sed -n 's/.*--rollback-to-ts \(.*\)$/\1/p' "$S/out"); [ -n "$b" ] || fail "no rollback hint"
grep -q node "$P$b/units/ut-hub.service" && [ -f "$P$b/units/ut-node.service" ] || fail "TS units not backed up"
grep -qx 'ut-hub.service enabled' "$P$b/enabled" && grep -qx 'ut-node.service enabled' "$P$b/enabled" ||
  fail "enabled state not recorded"
[ "$(readlink "$P/srv/data/ut-app/current")" = releases/ut-v0.30.0 ] || fail "first release not switched"
grep -q "ut-deploy --from .* root=$P/srv/data/ut-app data=$P/srv/ut" "$FAKE_LOG" || fail "downloaded deployer not run (exec bit?)"
order=$(grep -E 'ut-deploy --status|disable --now ut-deploy.timer|is-active ut-deploy.service|disable --now ut-hub.service|ut-deploy --from|enable ut-hub.service' "$FAKE_LOG" |
  sed -E 's/ (root|data)=.*//; s/--from .*/--from/' | uniq | tr '\n' '|')
# The timer is disabled first (before waiting), and again with the other TS units when they are backed up.
want='ut-deploy --status|systemctl disable --now ut-deploy.timer|systemctl is-active ut-deploy.service|systemctl disable --now ut-hub.service|systemctl disable --now ut-deploy.timer|ut-deploy --from|systemctl enable ut-hub.service|'
[ "$order" = "$want" ] || fail "order: $order"
[ "$(grep -c 'is-active ut-deploy.service' "$FAKE_LOG")" = 3 ] || fail "did not wait for the running TS deployer"
grep -q 'chown ut:ut .*/srv/ut$' "$FAKE_LOG" && grep -q 'useradd .* ut-relay' "$FAKE_LOG" || fail "accounts / ownership"
ok "--replace-ts: checks, wait for TS deployer, back up TS (hub, deployer, node), install, first release"

run --from "$rel" || fail "second plain run (idempotent)"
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

# The first release fails after the TS hub was stopped: the trap puts TS back.
touch "$P/srv/ut/FAIL"
run --from "$rel" --replace-ts && fail "failed first release reported success"
ts_intact || fail "TS not restored after a failed cutover"
[ ! -e "$U/ut-relay.service" ] || fail "our relay unit left behind"
grep -q 'putting it back' "$S/out" && grep -q 'enable --now ut-hub.service' "$FAKE_LOG" || fail "no automatic rollback"
rm "$P/srv/ut/FAIL"
ok "a failure after stopping TS rolls back to TS automatically"

rm -f "${U:?}"/*
run --from "$rel" --replace-ts && fail "--replace-ts with no TS unit"
ok "--replace-ts refused when there is no TS unit"

rm -rf "${P:?}"; mkdir -p "$P/srv/ut"
echo x >> "$rel/ut-hub-$arch-linux"
run --from "$rel" && fail "tampered release accepted"
[ ! -e "$P/srv/data/ut-app" ] || fail "tampered release left files"
sign "$S/k.pem"
openssl genpkey -algorithm ed25519 -out "$S/k2.pem" 2>/dev/null
printf '%s\n' "$(hexof "$S/k2.pem")" > "$S/v030/release-signing.pub"
run --from "$rel" && fail "wrong key accepted"
grep -q '  key ' "$S/out" || fail "openssl's message not shown"
printf '# current\n%s\n# next\n%s\n' "$(hexof "$S/k2.pem")" "$hex" > "$S/v030/release-signing.pub"
run --from "$rel" || fail "second key line not accepted"
ok "tampered and wrong-key releases refused (openssl output kept); either key line verifies"

# Without stand-ins --prefix only prints the system commands and never runs the downloaded deployer.
rm -rf "${P:?}"; mkdir -p "$P"
: > "$FAKE_LOG"; UT_INSTALL_FAKE_BIN="" "${inst[@]}" --from "$rel" --prefix "$P" > "$S/out" 2>&1 || fail "dry run"
grep -q '(dry) systemctl enable ut-hub.service' "$S/out" && ! grep -q 'ut-deploy --from' "$FAKE_LOG" || fail "dry run ran something"
ok "plain --prefix is a dry run"
echo "install.test.sh: ok"
