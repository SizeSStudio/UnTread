# shellcheck shell=bash
# shellcheck disable=SC2016  # the stand-ins expand their variables when they run, not here
# shellcheck disable=SC2154  # $repo, $P, $U are set by the sourcing test
# Shared by install.test.sh and root.test.sh: stand-in systemctl / journalctl / curl / useradd / groupadd / getent /
# chown / sleep, and a release builder. Nothing here touches the host: every path comes from the variables below.
#
# The stand-ins log each call to $FAKE_LOG and keep state in $FAKE_STATE:
#   hub                    ActiveState of ut-hub.service (active | failed | inactive)
#   n, inv, journal-<inv>  the current start of ut-hub.service and what it printed (journalctl serves this)
#   fail-<verb>-<unit>     that call fails; fail-<verb>-<unit>-once only the next time (verb: start, stop, enable,
#                          enable-now, disable, disable-now)
#   ts-busy                how many is-active polls report the TS ut-deploy.service activating (`forever`: always)
#   ts-stays-active        disable --now ut-hub.service "succeeds" but the hub keeps running
#   gh/releases.json, gh/<tag>/<file>   what curl serves for https://api.example.invalid/… and https://dl.example.invalid/r/…
# $FAKE_APP is the app root (its current/ut-hub is what a start of our ut-hub.service runs, synchronously: it prints
# and exits 0 for a good start), $FAKE_UNITS the unit directory (decides LoadState, FragmentPath, ours or TS),
# $FAKE_DATA the hub's UT_HOME (a failing test hub scribbles on its ut.db, like a migration that went wrong).

# make_fakes <dir>
make_fakes() {
  local F=$1 c
  mkdir -p "$F"
  cat > "$F/systemctl" <<'SH'
#!/bin/bash
S=$FAKE_STATE; echo "systemctl $*" >> "$FAKE_LOG"
verb=$1; unit=${!#}
flag() {
  if [ -e "$S/fail-$1-once" ]; then rm -f "$S/fail-$1-once"; return 0; fi
  [ -e "$S/fail-$1" ]
}
hub() { cat "$S/hub" 2>/dev/null || echo inactive; }
start_hub() {
  local n bin="$FAKE_APP/current/ut-hub" f="$FAKE_UNITS/ut-hub.service"
  n=$(( $(cat "$S/n" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$S/n"; echo "inv$n" > "$S/inv"; : > "$S/journal-inv$n"
  # The TS unit of the same name, or a stub deployer that installed nothing runnable: just "running".
  if { [ -f "$f" ] && ! grep -q '^# managed-by: deploy/v030/install.sh' "$f"; } || [ ! -e "$bin" ]; then
    echo active > "$S/hub"
  elif UT_HOME="${FAKE_DATA:-}" "$bin" > "$S/journal-inv$n" 2>&1; then echo active > "$S/hub"
  else echo failed > "$S/hub"; fi
}
case "$verb" in
  start) if flag "start-$unit"; then echo "Job for $unit failed." >&2; exit 1; fi
         [ "$unit" != ut-hub.service ] || start_hub ;;
  stop) if flag "stop-$unit"; then echo "Failed to stop $unit." >&2; exit 1; fi
        [ "$unit" != ut-hub.service ] || echo inactive > "$S/hub" ;;
  enable|disable)
    v=$verb; [ "$2" != --now ] || v=$verb-now
    if flag "$v-$unit"; then echo "Failed to $verb $unit." >&2; exit 1; fi
    if [ "$unit" = ut-hub.service ] && [ "$2" = --now ]; then
      if [ "$verb" = disable ]; then [ -e "$S/ts-stays-active" ] || echo inactive > "$S/hub"; else start_hub; fi
    fi ;;
  is-active)
    case "$unit" in
      ut-hub.service) hub; [ "$(hub)" = active ] || exit 3 ;;
      ut-deploy.service)
        b=$(cat "$S/ts-busy" 2>/dev/null || echo 0); n=$(( $(cat "$S/busy-n" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$S/busy-n"
        if [ "$b" = forever ] || [ "$n" -le "$b" ]; then echo activating; else echo inactive; exit 3; fi ;;
      *) echo inactive; exit 3 ;;
    esac ;;
  is-enabled) case "$unit" in ut-deploy.service) echo static ;; ut-relay.service) echo disabled; exit 1 ;; *) echo enabled ;; esac ;;
  show)
    if [ "${4:-}" = --value ]; then
      case "$3" in
        InvocationID) cat "$S/inv" 2>/dev/null ;;
        ActiveState) hub ;;
        SubState) if [ "$(hub)" = active ]; then echo running; else echo dead; fi ;;
      esac
    else
      f="$FAKE_UNITS/$unit"
      if [ -f "$f" ]; then echo LoadState=loaded; echo "FragmentPath=$f"; else echo LoadState=not-found; echo FragmentPath=; fi
      echo "ExecStart={ path=/srv/data/ut-app/current/${unit%.service} ; }"
    fi ;;
esac
exit 0
SH
  printf '#!/bin/sh\necho "journalctl $*" >> "$FAKE_LOG"\ncat "$FAKE_STATE/journal-${1#_SYSTEMD_INVOCATION_ID=}" 2>/dev/null\nexit 0\n' > "$F/journalctl"
  cat > "$F/curl" <<'SH'
#!/bin/bash
echo "curl $*" >> "$FAKE_LOG"
out=""; url=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out=$2; shift 2 ;;
    -H|--proto|--proto-redir|--retry|--connect-timeout|--max-time|--max-filesize) shift 2 ;;
    -*) shift ;;
    *) url=$1; shift ;;
  esac
done
case "$url" in
  https://api.example.invalid/*page=1) cat "$FAKE_STATE/gh/releases.json" ;;
  https://api.example.invalid/*) echo '[]' ;;
  https://dl.example.invalid/r/download/*) cp "$FAKE_STATE/gh/${url#https://dl.example.invalid/r/download/}" "$out" 2>/dev/null || exit 22 ;;
  *) exit 6 ;;
esac
SH
  for c in useradd groupadd chown sleep; do printf '#!/bin/sh\necho "%s $*" >> "$FAKE_LOG"\n' "$c" > "$F/$c"; done
  printf '#!/bin/sh\necho "getent $*" >> "$FAKE_LOG"\nexit 2\n' > "$F/getent"
  chmod +x "$F"/*
}

# What ut-deploy calls the arch (std::env::consts::ARCH); install.sh maps `uname -m` the same way.
rel_arch() { case "$(uname -m)" in arm64) echo aarch64 ;; *) uname -m ;; esac; }

# The hub every test release ships: fails if $FAKE_STATE/hub-fail-<its tag> exists, else prints the ready line.
HUB_STUB='#!/bin/sh
tag=$(head -n 1 "$(dirname "$0")/VERSION")
if [ -e "$FAKE_STATE/hub-fail-$tag" ]; then
  [ ! -f "$UT_HOME/ut.db" ] || echo "migrated-by-$tag" > "$UT_HOME/ut.db"
  echo "boom ($tag)" >&2; exit 1
fi
echo "hub up (stub $tag)"
'

# sign_release <dir> <key.pem>: SHA256SUMS over the bins and VERSION, sorted like the workflow, and its signature.
sign_release() {
  (cd "$1" && sha256sum -- *-linux VERSION | LC_ALL=C sort -k2) > "$1.sums"
  mv "$1.sums" "$1/SHA256SUMS"
  openssl pkeyutl -sign -inkey "$2" -rawin -in "$1/SHA256SUMS" -out "$1/SHA256SUMS.sig"
}

# make_release <dir> <tag> <key.pem> <ut-deploy binary>: a release in the workflow's format, every file 0644 as a
# download leaves it; ut-hub is $HUB_STUB.
make_release() {
  local dir=$1 tag=$2 a b
  a=$(rel_arch)
  rm -rf "$dir"; mkdir -p "$dir"
  printf '%s' "$HUB_STUB" > "$dir/ut-hub-$a-linux"
  for b in ut ut-relay ut-node; do printf '#!/bin/sh\necho %s\n' "$b" > "$dir/$b-$a-linux"; done
  cp "$4" "$dir/ut-deploy-$a-linux"
  printf '%s\nabc\n' "$tag" > "$dir/VERSION"
  chmod 0644 "$dir"/*
  sign_release "$dir" "$3"
}

# key_hex <key.pem>: the raw public key as release-signing.pub holds it.
key_hex() { openssl pkey -in "$1" -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n'; }

# make_checkout <dst> <key hex>: a copy of deploy/v030 (no crate) whose public key is the throwaway one, and whose
# deploy.env waits 3 s for `hub up` and doesn't settle (the stand-in hub is up or dead the moment it starts).
make_checkout() {
  cp -R "$repo/deploy/v030" "$1"; rm -rf "${1:?}/ut-deploy"
  printf '# test key\n%s\n' "$2" > "$1/release-signing.pub"
  sed -i.bak -e 's/^UT_DEPLOY_HEALTH_SECS=.*/UT_DEPLOY_HEALTH_SECS=3/' -e 's/^UT_DEPLOY_SETTLE_SECS=.*/UT_DEPLOY_SETTLE_SECS=0/' \
    "$1/deploy.env.in"
  rm -f "$1/deploy.env.in.bak"
}

# The TS install as it is on the server today (hub, deployer, node) and its files, under $P ($U: its unit dir).
# Fixtures live under deploy/v030/test/fixtures/ts/ so --replace-ts / --rollback-to-ts stay tested after TS cleanup.
ts_install() {
  local fix="$repo/deploy/v030/test/fixtures/ts"
  mkdir -p "$U" "$P/etc/ut" "$P/usr/local/bin"
  cp "$fix"/{ut-hub.service,ut-deploy.service,ut-deploy.timer,ut-node.service} "$U/"
  cp "$fix/deploy-hub.env.in" "$P/etc/ut/deploy.env"
  rm -f "$P/usr/local/bin/ut" "$P/usr/local/bin/sbot"
  echo ts-cli > "$P/usr/local/bin/ut"; ln -s ut "$P/usr/local/bin/sbot"
}
ts_intact() {
  grep -q 'node hub/src/main.ts' "$U/ut-hub.service" && [ -f "$U/ut-node.service" ] && [ -f "$U/ut-deploy.timer" ] &&
    grep -q '^UT_DEPLOY_APP=' "$P/etc/ut/deploy.env" && [ "$(cat "$P/usr/local/bin/ut")" = ts-cli ] &&
    [ "$(readlink "$P/usr/local/bin/sbot")" = ut ]
}
# The backup path from install.sh's output (it prints it twice: at once, and with the final rollback hint).
backup_of() { sed -n 's/.*--rollback-to-ts \(\/[^ ]*\)$/\1/p' "$1" | tail -n 1; }
