#!/bin/bash
# shellcheck disable=SC2015  # `check && check || fail` is meant: fail when either check fails
# deploy/v030/install.sh under --prefix (no systemctl, accounts or chown): refuses beside the TS units, --replace-ts
# backs them up and installs ours, a second run is idempotent, --rollback-to-ts restores, a tampered release is
# refused. Uses a throwaway Ed25519 key in a temp dir. Run: bash deploy/v030/test/install.test.sh
set -euo pipefail
repo="$(cd "$(dirname "$0")/../../.." && pwd)"
S=$(mktemp -d); trap 'rm -rf "$S"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# A copy of deploy/v030 whose public key is the throwaway one.
cp -R "$repo/deploy/v030" "$S/v030"; rm -rf "$S/v030/ut-deploy"
openssl genpkey -algorithm ed25519 -out "$S/k.pem" 2>/dev/null
hex=$(openssl pkey -in "$S/k.pem" -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n')
printf '# test key\n%s\n' "$hex" > "$S/v030/release-signing.pub"
inst=(bash "$S/v030/install.sh")

# A release in the workflow's format.
arch=$(uname -m); rel="$S/rel"; mkdir "$rel"
for b in ut ut-hub ut-relay ut-node ut-deploy; do echo "fake $b" > "$rel/$b-$arch-linux"; done
printf 'ut-v0.30.0\nabc\n' > "$rel/VERSION"
(cd "$rel" && sha256sum -- * | LC_ALL=C sort -k2 > ../SUMS) && mv "$S/SUMS" "$rel/SHA256SUMS"
openssl pkeyutl -sign -inkey "$S/k.pem" -rawin -in "$rel/SHA256SUMS" -out "$rel/SHA256SUMS.sig"

# The TS install as it is on a server today.
P="$S/root"; U="$P/etc/systemd/system"; mkdir -p "$U" "$P/etc/ut" "$P/usr/local/bin"
cp "$repo"/deploy/hub/{ut-hub.service,ut-deploy.service,ut-deploy.timer} "$U/"
cp "$repo/deploy/hub/deploy-hub.env.in" "$P/etc/ut/deploy.env"
echo ts-cli > "$P/usr/local/bin/ut"; ln -s ut "$P/usr/local/bin/sbot"

"${inst[@]}" --from "$rel" --prefix "$P" >/dev/null 2>&1 && fail "fresh install beside the TS units"

"${inst[@]}" --from "$rel" --replace-ts --prefix "$P" > "$S/out" || fail "--replace-ts"
for u in ut-hub.service ut-relay.service ut-deploy.service ut-deploy.timer; do
  grep -q '^# managed-by: deploy/v030/install.sh' "$U/$u" || fail "$u is not ours after --replace-ts"
done
grep -q '^UT_DEPLOY_ROOT=/srv/ut$' "$P/etc/ut/deploy.env" || fail "deploy.env not replaced"
[ "$(readlink "$P/usr/local/bin/ut")" = /srv/ut/current/ut ] || fail "ut CLI link"
[ ! -e "$P/usr/local/bin/sbot" ] || fail "sbot link left behind"
b=$(sed -n 's/.*--rollback-to-ts \(.*\)$/\1/p' "$S/out"); [ -n "$b" ] || fail "no rollback hint"
[ -f "$P$b/units/ut-hub.service" ] && grep -q node "$P$b/units/ut-hub.service" || fail "TS hub unit not backed up"
grep -q 'disable --now ut-deploy.timer' "$S/out" || fail "TS timer not stopped first"

"${inst[@]}" --from "$rel" --prefix "$P" >/dev/null || fail "second fresh run (idempotent)"

"${inst[@]}" --rollback-to-ts "$b" --prefix "$P" >/dev/null || fail "--rollback-to-ts"
grep -q 'node hub/src/main.ts' "$U/ut-hub.service" || fail "TS hub unit not restored"
[ ! -e "$U/ut-relay.service" ] || fail "our relay unit left behind"
[ "$(cat "$P/usr/local/bin/ut")" = ts-cli ] && [ "$(readlink "$P/usr/local/bin/sbot")" = ut ] || fail "TS CLI not restored"
grep -q '^UT_DEPLOY_APP=' "$P/etc/ut/deploy.env" || fail "TS deploy.env not restored"

rm -f "${U:?}"/*; echo x >> "$rel/ut-hub-$arch-linux"
"${inst[@]}" --from "$rel" --prefix "$P" >/dev/null 2>&1 && fail "tampered release accepted"
printf '%s\n' "$hex" | tr 0-9a-f 1-9a-f0 > "$S/v030/release-signing.pub"
"${inst[@]}" --from "$rel" --prefix "$P" >/dev/null 2>&1 && fail "wrong key accepted"
echo "install.test.sh: ok"
