#!/bin/bash
# v0.30 server install (12 §7.2 G1, §9.2 names, §9.3 cutover). Run as root from a checkout of the repo, on a release
# downloaded by hand into its own empty directory (all files of one GitHub release: SHA256SUMS, .sig, VERSION, bins):
#
#   sudo bash deploy/v030/install.sh --from <dir>              fresh host: accounts, dirs, units, first release, timer.
#                                                              Refuses if the TS units of the same names are installed.
#   sudo bash deploy/v030/install.sh --from <dir> --replace-ts §9.3 cutover: every check first, then stop and back up
#                                                              the TS units, then the install above. Any failure after
#                                                              the TS install was touched puts it back (trap).
#   sudo bash deploy/v030/install.sh --rollback-to-ts <backup> §9.3 step 7: remove the v0.30 units, put the TS ones back.
#   … --prefix <dir>                                           everything under <dir>, not as root: system commands
#                                                              (systemctl, useradd, chown …) are only printed, unless
#                                                              UT_INSTALL_FAKE_BIN names a directory of stand-ins
#                                                              (deploy/v030/test/install.test.sh), which then run.
#
# The first ut-deploy can't vouch for itself, so this script copies the release into a root-only temp dir and checks
# the copies with openssl against the public keys in this checkout (deploy/v030/release-signing.pub) before running
# anything from it.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
mode=fresh; from=""; backup=""; P=""
while [ $# -gt 0 ]; do
  case "$1" in
    --from) from="$(cd "${2:?--from needs a directory}" && pwd)"; shift 2 ;;
    --replace-ts) mode=replace_ts; shift ;;
    --rollback-to-ts) mode=rollback_to_ts; backup="${2:?--rollback-to-ts needs the backup directory}"; shift 2 ;;
    --prefix) mkdir -p "${2:?--prefix needs a dir}"; P="$(cd "$2" && pwd -P)"; shift 2 ;;
    *) echo "usage: install.sh --from <dir> [--replace-ts] | --rollback-to-ts <backup> [--prefix <dir>]" >&2; exit 64 ;;
  esac
done
[ "$(id -u)" = 0 ] || [ -n "$P" ] || { echo "run as root (or --prefix <dir> for a rehearsal)" >&2; exit 2; }

# 12 §9.2: code (releases/, current, state/) like the old /srv/data/sbot-app; UT_HOME like the old /srv/sbot.
ROOT=/srv/data/ut-app; DATA=/srv/ut; ETC=/etc/ut; UNITS=/etc/systemd/system; BIN=/usr/local/bin
TS_APP=/srv/data/ut-hub-app   # the TS deployer's app dir: its .lock is held while a TS deploy runs
OUR_UNITS="ut-hub.service ut-relay.service ut-deploy.service ut-deploy.timer"
TS_UNITS="$OUR_UNITS ut-node.service"   # the TS node runs on the server too; v0.30's node unit comes with ut-node
MANAGED='# managed-by: deploy/v030/install.sh'
REQUIRED_BINS="ut ut-hub ut-relay ut-node ut-deploy"

dry=0
if [ -n "$P" ]; then
  if [ -n "${UT_INSTALL_FAKE_BIN:-}" ]; then PATH="$UT_INSTALL_FAKE_BIN:$PATH"; export PATH; else dry=1; fi
fi
say() { echo "install.sh: $*"; }
die() { echo "install.sh: $*" >&2; exit 1; }
sys() { if [ "$dry" = 1 ]; then echo "  (dry) $*"; else "$@"; fi; }
sc() { sys systemctl "$@"; }
own() { sys chown "$@"; }

ours() { [ -f "$1" ] && grep -q "^$MANAGED" <<< "$(head -n 3 "$1")"; }
is_ts_unit() { [ -f "$P$UNITS/$1" ] && ! ours "$P$UNITS/$1"; }
ts_present() { local u; for u in $TS_UNITS; do is_ts_unit "$u" && return 0; done; return 1; }
our_cli_link() { [ -L "$P$BIN/ut" ] && [ "$(readlink "$P$BIN/ut")" = "$ROOT/current/ut" ]; }
# `ls -ld` instead of stat: GNU and BSD stat disagree on flags. Paths are ours, no odd names.
# shellcheck disable=SC2012
perms() { ls -ld "$1" | cut -c2-10; }
# shellcheck disable=SC2012
owner() { ls -ld "$1" | awk '{print $3}'; }

STAGE=""; touched=0; finished=0; b=""
on_exit() {
  local rc=$?
  set +e
  if [ "$rc" != 0 ] && [ "$touched" = 1 ] && [ "$finished" = 0 ]; then
    echo "install.sh: failed after touching the TS install; putting it back from ${b#"$P"}" >&2
    restore_ts "$b"
    echo "install.sh: TS restored. To retry: fix the cause above, then run --replace-ts again." >&2
  fi
  [ -z "$STAGE" ] || rm -rf "$STAGE"
  exit "$rc"
}
trap on_exit EXIT

# Copy, then verify the copies: the download dir belongs to whoever downloaded it, and root must not check one file
# and run another. Binaries get 0755 here (a download is 0644, and executing it as is fails with 126).
stage_release() {
  [ -n "$from" ] || die "--from <dir> is required"
  STAGE=$(mktemp -d "${TMPDIR:-/tmp}/ut-install.XXXXXX")
  local f
  for f in SHA256SUMS SHA256SUMS.sig VERSION; do
    [ -f "$from/$f" ] || die "$from/$f missing (download every file of the release)"
    install -m 0644 "$from/$f" "$STAGE/$f"
  done
  verify_signature
  ARCH=$(uname -m)
  local b name
  for b in $REQUIRED_BINS; do
    name="$b-$ARCH-linux"
    grep -q "  $name\$" "$STAGE/SHA256SUMS" || die "the signed SHA256SUMS lists no $name"
    [ -f "$from/$name" ] || die "$from/$name missing"
    install -m 0755 "$from/$name" "$STAGE/$name"
  done
  (cd "$STAGE" && sha256sum -c --strict --quiet --ignore-missing SHA256SUMS) || die "a file does not match SHA256SUMS"
  DEPLOYER="$STAGE/ut-deploy-$ARCH-linux"
  TAG=$(head -n 1 "$STAGE/VERSION")
  say "verified $TAG for $ARCH"
}

# Either key line verifies (two only during a rotation, RELEASE.md「换钥」). openssl's own words are kept for the
# report: on Ubuntu 22.04 (OpenSSL 3.0.2) `-rawin` is still to be seen on the real host.
verify_signature() {
  local keys n hex der out errs="" ok=0
  keys=$(grep -vE '^[[:space:]]*(#|$)' "$here/release-signing.pub" | tr -d ' \t\r')
  grep -q PLACEHOLDER <<< "$keys" && die "release-signing.pub is still the placeholder (RELEASE.md)"
  n=$(grep -c . <<< "$keys" || true)
  { [ "$n" -ge 1 ] && [ "$n" -le 2 ] && ! grep -vqxE '[0-9a-f]{64}' <<< "$keys"; } ||
    die "release-signing.pub must hold one or two 64-hex key lines"
  der="$STAGE/pub.der"
  for hex in $keys; do
    # Raw key → SubjectPublicKeyInfo DER (fixed Ed25519 prefix); printf instead of xxd, which minimal images lack.
    # shellcheck disable=SC2001  # two hex digits at a time; no bash expansion does that
    printf '%b' "$(sed 's/../\\x&/g' <<< "302a300506032b6570032100$hex")" > "$der"
    if out=$(openssl pkeyutl -verify -pubin -keyform DER -inkey "$der" -rawin \
      -in "$STAGE/SHA256SUMS" -sigfile "$STAGE/SHA256SUMS.sig" 2>&1); then ok=1; else errs+="  key ${hex:0:16}…: $out"$'\n'; fi
  done
  rm -f "$der"
  [ "$ok" = 1 ] || { printf '%s' "$errs" >&2; die "SHA256SUMS signature verifies under no key in $here/release-signing.pub"; }
}

ensure_accounts() {
  if [ "$dry" = 0 ]; then
    getent group ut >/dev/null || groupadd --system ut
    getent passwd ut >/dev/null || useradd --system --gid ut --home-dir "$DATA" --no-create-home --shell /usr/sbin/nologin ut
    getent group ut-relay >/dev/null || groupadd --system ut-relay
    getent passwd ut-relay >/dev/null ||
      useradd --system --gid ut-relay --home-dir /nonexistent --no-create-home --shell /usr/sbin/nologin ut-relay
  else
    echo "  (dry) ensure system accounts ut (home $DATA) and ut-relay, no login"
  fi
}

# §9.3.3 data (config/, secrets.env, agent-home …) must be in UT_HOME before the TS hub stops: the new hub reads it on
# its first start. Fresh installs only warn.
check_config() {
  local strict=$1 d="$P$DATA"
  if [ -L "$d" ] || { [ -e "$d" ] && [ ! -d "$d" ]; }; then die "$DATA is not a directory"; fi
  if [ ! -d "$d/config" ] || [ ! -f "$d/secrets.env" ]; then
    [ "$strict" = 1 ] && die "$DATA/config/ and $DATA/secrets.env are not there yet: copy the §9.3.3 data first (README.md); nothing was changed"
    say "note: no $DATA/config/ or secrets.env yet; the hub starts with defaults"
  fi
  if [ -f "$d/secrets.env" ]; then
    [ "$(perms "$d/secrets.env" | cut -c4-9)" = "------" ] || die "$DATA/secrets.env must be 0600"
    [ -n "$P" ] || [ "$(owner "$d/secrets.env")" = ut ] || die "$DATA/secrets.env must belong to ut"
  fi
  if [ -e "$P$ETC/deploy.env" ] && ! ours "$P$ETC/deploy.env" && [ "$strict" = 0 ]; then
    die "$ETC/deploy.env is not ours (the TS one?); use --replace-ts"
  fi
  local u; for u in $OUR_UNITS; do [ -f "$here/systemd/$u" ] || die "checkout lacks systemd/$u"; done
}

# Everything that can fail without touching anything live.
precheck() {
  ensure_accounts
  check_config "$1"
  # The new deployer must run on this host (arch, glibc) before the TS hub is stopped for it.
  UT_DEPLOY_ROOT="$P$ROOT" UT_DEPLOY_DATA="$P$DATA" UT_DEPLOY_STATE="$P$ROOT/state" "$DEPLOYER" --status >/dev/null ||
    die "the downloaded ut-deploy does not run on this host; nothing was changed"
}

# Stop the TS timer, then let a TS deploy that is running finish: killing it halfway could leave the TS half-switched.
wait_ts_deployer() {
  sc disable --now ut-deploy.timer || true
  if [ "$dry" = 0 ] && [ -e "$P$TS_APP/.lock" ] && command -v flock >/dev/null; then
    exec 8>>"$P$TS_APP/.lock"
    say "waiting for a running TS deploy (its lock)…"
    flock -w 1500 8 || die "a TS deploy still holds $TS_APP/.lock after 25 min"
  fi
  local i=0
  while [ "$dry" = 0 ] && [ "$(systemctl is-active ut-deploy.service 2>/dev/null || true)" = activating ]; do
    i=$((i + 1)); [ "$i" -le 300 ] || die "the TS ut-deploy.service is still running after 25 min"
    [ "$i" -gt 1 ] || say "waiting for the running TS ut-deploy.service…"
    sleep 5
  done
}

install_files() {
  install -d -m 0755 "$P$ROOT"; own root:root "$P$ROOT"
  install -d -m 0700 "$P$ROOT/state"; own root:root "$P$ROOT/state"
  [ -d "$P$DATA" ] || install -d -m 0700 "$P$DATA"
  own ut:ut "$P$DATA"
  install -d -m 0755 "$P$ETC" "$P$UNITS" "$P$BIN"
  local u; for u in $OUR_UNITS; do install -m 0644 "$here/systemd/$u" "$P$UNITS/$u"; done
  if [ -e "$P$ETC/deploy.env" ]; then say "$ETC/deploy.env exists: left as it is"
  else install -m 0644 "$here/deploy.env.in" "$P$ETC/deploy.env"; fi
  if [ -e "$P$BIN/ut" ] || [ -L "$P$BIN/ut" ]; then our_cli_link || die "$BIN/ut exists and is not ours"; fi
  ln -sfn "$ROOT/current/ut" "$P$BIN/ut"
  sc daemon-reload
}

first_release() {
  # Starts ut-hub through the unit and applies the same `hub up` gate as every later deploy.
  if [ "$dry" = 1 ]; then echo "  (dry) ut-deploy --from <verified copy of $from>"; return; fi
  (
    set -a
    # shellcheck disable=SC1090,SC1091  # ours, root-owned
    . "$P$ETC/deploy.env"
    set +a
    if [ -n "$P" ]; then export UT_DEPLOY_ROOT="$P$ROOT" UT_DEPLOY_DATA="$P$DATA" UT_DEPLOY_STATE="$P$ROOT/state"; fi
    "$DEPLOYER" --from "$STAGE"
  ) || die "the first release did not come up: journalctl -u ut-hub; $ROOT/current/ut-deploy --status"
}

enable_ours() {
  sc enable ut-hub.service
  sc enable --now ut-deploy.timer
  if [ -f "$P$ETC/relay.yaml" ]; then sc enable --now ut-relay.service; else say "no $ETC/relay.yaml: ut-relay left off"; fi
}

fresh() {
  ts_present && die "TS units of the same names are installed; use --replace-ts (README.md §9.3)"
  stage_release
  precheck 0
  install_files
  first_release
  enable_ours
  say "done: $TAG is live; status: sudo $ROOT/current/ut-deploy --status"
}

replace_ts() {
  ts_present || die "no TS unit under these names; nothing to replace (plain install: drop --replace-ts)"
  stage_release
  precheck 1
  # Nothing live has changed up to here.
  install -d -m 0700 "$P$ETC"
  b=$(mktemp -d "$P$ETC/ts-backup-$(date +%Y%m%dT%H%M%S)-XXXX"); chmod 0700 "$b"; mkdir "$b/units"
  local u state
  for u in $TS_UNITS; do
    is_ts_unit "$u" || continue
    if [ "$dry" = 1 ]; then state=enabled; else state=$(systemctl is-enabled "$u" 2>/dev/null || true); fi
    echo "$u ${state:-unknown}" >> "$b/enabled"
  done
  touched=1
  wait_ts_deployer
  for u in $TS_UNITS; do
    if is_ts_unit "$u"; then
      sc disable --now "$u" || true
      mv "$P$UNITS/$u" "$b/units/$u"
    fi
  done
  if [ -f "$P$ETC/deploy.env" ] && ! ours "$P$ETC/deploy.env"; then mv "$P$ETC/deploy.env" "$b/deploy.env"; fi
  if { [ -e "$P$BIN/ut" ] || [ -L "$P$BIN/ut" ]; } && ! our_cli_link; then mv "$P$BIN/ut" "$b/ut"; fi
  # The TS CLI's old name; v0.30 has no `sbot`.
  if [ -e "$P$BIN/sbot" ] || [ -L "$P$BIN/sbot" ]; then mv "$P$BIN/sbot" "$b/sbot"; fi
  sc daemon-reload
  say "TS units and files moved to ${b#"$P"} (the TS app and data dirs are not touched)"
  install_files
  first_release
  enable_ours
  finished=1
  say "done: $TAG is live"
  say "rollback: sudo bash deploy/v030/install.sh --rollback-to-ts ${b#"$P"}"
}

# Put the TS install back from a backup: our units out, theirs in, and exactly the units that were enabled before
# enabled and started again (the TS hub opens its old db, which was never touched).
restore_ts() {
  local bk=$1 u state f
  for u in $OUR_UNITS; do
    if [ -f "$P$UNITS/$u" ] && ! is_ts_unit "$u"; then sc disable --now "$u" || true; rm -f "$P$UNITS/$u"; fi
  done
  for u in "$bk"/units/*; do [ -f "$u" ] && cp -p "$u" "$P$UNITS/"; done
  [ -f "$bk/deploy.env" ] && cp -p "$bk/deploy.env" "$P$ETC/deploy.env"
  our_cli_link && rm -f "$P$BIN/ut"
  for f in ut sbot; do if [ -e "$bk/$f" ] || [ -L "$bk/$f" ]; then cp -P "$bk/$f" "$P$BIN/$f"; fi; done
  sc daemon-reload
  if [ -f "$bk/enabled" ]; then
    while read -r u state; do
      case "$state" in enabled) sc enable --now "$u" ;; esac
    done < "$bk/enabled"
  fi
}

rollback_to_ts() {
  local bk="$P$backup"
  [ -d "$bk/units" ] && [ -f "$bk/enabled" ] || die "$backup is not a backup made by --replace-ts"
  [ -n "$(ls -A "$bk/units")" ] || die "$backup holds no TS unit; nothing to restore"
  restore_ts "$bk"
  say "TS units restored and started; $ROOT and $DATA are kept for inspection"
}

"$mode"
