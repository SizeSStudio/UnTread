#!/bin/bash
# Build the real ut-deploy with a throwaway release key baked in (UT_DEPLOY_TEST_KEYS, compile time only; see
# ut-deploy/src/key.rs), for the end-to-end tests. Unprivileged; run it before `sudo bash root.test.sh`.
#   bash deploy/v030/test/build-test-deployer.sh <dir>   → <dir>/k.pem (private, throwaway), <dir>/key.hex, <dir>/ut-deploy
# Builds into target/ut-deploy-e2e, so the workspace's own target/debug/ut-deploy keeps the checked-in key.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; repo="$(cd "$here/../../.." && pwd)"
# shellcheck source=deploy/v030/test/lib.sh
. "$here/lib.sh"
out=${1:?usage: build-test-deployer.sh <dir>}
mkdir -p "$out"
[ -f "$out/k.pem" ] || { (umask 077; openssl genpkey -algorithm ed25519 -out "$out/k.pem" 2>/dev/null); }
hex=$(key_hex "$out/k.pem")
echo "$hex" > "$out/key.hex"
(cd "$repo" && UT_DEPLOY_TEST_KEYS="$hex" cargo build -q --locked -p ut-deploy --target-dir target/ut-deploy-e2e)
install -m 0755 "$repo/target/ut-deploy-e2e/debug/ut-deploy" "$out/ut-deploy"
echo "build-test-deployer: $out/ut-deploy (test key ${hex:0:16}…)"
