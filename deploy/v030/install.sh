#!/bin/bash
# v0.30 server install (12 §7.2 G1, §9.2 names, §9.3 cutover). Run as root from a checkout of the repo, on a release
# downloaded by hand into its own empty directory (all files of one GitHub release: SHA256SUMS, .sig, VERSION, bins):
#
#   sudo bash deploy/v030/install.sh --from <dir>              fresh host: account, dirs, units, first release, timer.
#                                                              Refuses if the TS ut-hub / ut-deploy units are installed.
#   sudo bash deploy/v030/install.sh --from <dir> --replace-ts §9.3 cutover: stop and back up the TS units of the
#                                                              same names, then the fresh install above.
#   sudo bash deploy/v030/install.sh --rollback-to-ts <backup> §9.3 step 7: remove the v0.30 units, put the TS ones back.
#   … --prefix <dir>                                           dry run under <dir>: no systemctl, accounts or chown.
#
# The first ut-deploy can't vouch for itself, so this script checks the release with openssl against the public key in
# this checkout (deploy/v030/release-signing.pub) before running anything from it.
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
[ "$(id -u)" = 0 ] || [ -n "$P" ] || { echo "run as root (or --prefix <dir> for a dry run)" >&2; exit 2; }

ROOT=/srv/ut; DATA=/srv/data/ut-app; ETC=/etc/ut; UNITS=/etc/systemd/system
OUR_UNITS="ut-hub.service ut-relay.service ut-deploy.service ut-deploy.timer"
say() { echo "install.sh: $*"; }
sc() { if [ -n "$P" ]; then echo "  (dry) systemctl $*"; else systemctl "$@"; fi; }
own() { [ -n "$P" ] || chown "$@"; }

# Ours carry the managed-by line; anything else under these names is the TS install.
is_ts_unit() { [ -f "$P$UNITS/$1" ] && ! grep -q '^# managed-by: deploy/v030/install.sh' "$P$UNITS/$1"; }
ts_present() { local u; for u in $OUR_UNITS; do is_ts_unit "$u" && return 0; done; return 1; }

verify_release() {
  [ -n "$from" ] || { echo "--from <dir> is required" >&2; exit 64; }
  local hex; hex=$(grep -vE '^[[:space:]]*(#|$)' "$here/release-signing.pub" | tr -d '[:space:]')
  grep -qxE '[0-9a-f]{64}' <<< "$hex" || { echo "release-signing.pub is still the placeholder (RELEASE.md)" >&2; exit 1; }
  local der ok=0; der=$(mktemp)
  # Raw key → SubjectPublicKeyInfo DER (fixed Ed25519 prefix); printf instead of xxd, which minimal images lack.
  # shellcheck disable=SC2001  # two hex digits at a time; no bash expansion does that
  printf '%b' "$(sed 's/../\\x&/g' <<< "302a300506032b6570032100$hex")" > "$der"
  openssl pkeyutl -verify -pubin -keyform DER -inkey "$der" -rawin \
    -in "$from/SHA256SUMS" -sigfile "$from/SHA256SUMS.sig" >/dev/null 2>&1 && ok=1
  rm -f "$der"
  [ "$ok" = 1 ] || { echo "SHA256SUMS signature does not verify against $here/release-signing.pub" >&2; exit 1; }
  (cd "$from" && sha256sum -c --strict --quiet --ignore-missing SHA256SUMS) || { echo "a file does not match SHA256SUMS" >&2; exit 1; }
  ARCH=$(uname -m)
  DEPLOYER="$from/ut-deploy-$ARCH-linux"
  grep -q "  ut-deploy-$ARCH-linux\$" "$from/SHA256SUMS" && [ -f "$DEPLOYER" ] ||
    { echo "no signed ut-deploy-$ARCH-linux in $from" >&2; exit 1; }
  say "verified $(head -n 1 "$from/VERSION") for $ARCH"
}

ensure_account() {
  if [ -n "$P" ]; then echo "  (dry) ensure system group and user ut (home $DATA, no login)"; return; fi
  getent group ut >/dev/null || groupadd --system ut
  id ut >/dev/null 2>&1 || useradd --system --gid ut --home-dir "$DATA" --no-create-home --shell /usr/sbin/nologin ut
}

install_files() {
  install -d -m 0750 "$P$ROOT"; own root:ut "$P$ROOT"
  install -d -m 0700 "$P$DATA"; own ut:ut "$P$DATA"
  install -d -m 0755 "$P$ETC" "$P$UNITS" "$P/usr/local/bin"
  local u; for u in $OUR_UNITS; do install -m 0644 "$here/systemd/$u" "$P$UNITS/$u"; done
  if [ -e "$P$ETC/deploy.env" ]; then say "$ETC/deploy.env exists: left as it is"
  else install -m 0644 "$here/deploy.env.in" "$P$ETC/deploy.env"; fi
  ln -sfn "$ROOT/current/ut" "$P/usr/local/bin/ut"
  sc daemon-reload
}

first_release() {
  # Starts ut-hub through the unit and applies the same 15 s `hub up` gate as every later deploy.
  if [ -n "$P" ]; then echo "  (dry) $DEPLOYER --from $from"; return; fi
  "$DEPLOYER" --from "$from" || { echo "first release did not come up: journalctl -u ut-hub" >&2; exit 1; }
}

fresh() {
  if ts_present; then
    echo "the TS ut-hub/ut-deploy units are installed under the same names; use --replace-ts (README.md §9.3)" >&2; exit 1
  fi
  verify_release
  ensure_account
  install_files
  first_release
  sc enable ut-hub.service
  sc enable --now ut-deploy.timer
  if [ -f "$P$ETC/relay.yaml" ]; then sc enable --now ut-relay.service; else say "no $ETC/relay.yaml: ut-relay left off"; fi
  say "done: $(cat "$P$ROOT/current/VERSION" 2>/dev/null | head -n 1) is live; status: sudo $ROOT/current/ut-deploy --status"
}

replace_ts() {
  verify_release   # before touching anything live
  local b; b="$P$ETC/ts-backup-$(date +%Y%m%dT%H%M%S)"
  install -d -m 0700 "$b/units"
  # Stop the timer first so the TS deployer can't restart the TS hub halfway.
  sc disable --now ut-deploy.timer 2>/dev/null || true
  sc stop ut-deploy.service 2>/dev/null || true
  local u
  for u in $OUR_UNITS; do
    if is_ts_unit "$u"; then
      sc disable --now "$u" 2>/dev/null || true
      mv "$P$UNITS/$u" "$b/units/$u"
    fi
  done
  [ -f "$P$ETC/deploy.env" ] && mv "$P$ETC/deploy.env" "$b/deploy.env"
  local f; for f in ut sbot; do
    [ -e "$P/usr/local/bin/$f" ] || [ -L "$P/usr/local/bin/$f" ] && mv "$P/usr/local/bin/$f" "$b/$f"
  done
  sc daemon-reload
  say "TS units and files moved to ${b#"$P"} (the TS app and data dirs are not touched)"
  fresh
  say "rollback: sudo bash deploy/v030/install.sh --rollback-to-ts ${b#"$P"}"
}

rollback_to_ts() {
  local b="$P$backup"
  [ -d "$b/units" ] || { echo "$backup is not a backup made by --replace-ts" >&2; exit 1; }
  sc disable --now ut-deploy.timer 2>/dev/null || true
  local u
  for u in $OUR_UNITS; do
    sc disable --now "$u" 2>/dev/null || true
    rm -f "$P$UNITS/$u"
  done
  for u in "$b"/units/*; do [ -e "$u" ] && cp -p "$u" "$P$UNITS/"; done
  [ -f "$b/deploy.env" ] && cp -p "$b/deploy.env" "$P$ETC/deploy.env"
  rm -f "$P/usr/local/bin/ut"
  local f; for f in ut sbot; do [ -e "$b/$f" ] || [ -L "$b/$f" ] && cp -P "$b/$f" "$P/usr/local/bin/$f"; done
  sc daemon-reload
  for u in ut-hub.service ut-relay.service ut-deploy.timer; do
    if [ -f "$P$UNITS/$u" ]; then sc enable --now "$u"; fi
  done
  say "TS units restored and started; /srv/ut and $DATA are kept for inspection"
}

"$mode"
