#!/usr/bin/env bash
# Build and run the native Rust desktop client with a stable macOS signature.
# A stable identity keeps Keychain/TCC authorization attached across incremental rebuilds;
# plain `cargo run` is ad-hoc signed and can trigger the same authorization again.
set -euo pipefail

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

resolve_identity() {
    if [ -n "${UT_MAC_SIGN_IDENTITY:-}" ]; then
        printf '%s\n' "$UT_MAC_SIGN_IDENTITY"
        return
    fi
    if ! command -v security >/dev/null 2>&1; then
        printf '%s\n' '-'
        return
    fi
    identities=$(security find-identity -v -p codesigning 2>/dev/null || true)
    picked=$(printf '%s\n' "$identities" | awk -F'"' '/Apple Development:/ {print $2; exit}')
    if [ -z "$picked" ]; then
        picked=$(printf '%s\n' "$identities" | awk -F'"' '/Developer ID Application:/ {print $2; exit}')
    fi
    if [ -z "$picked" ]; then
        picked=$(printf '%s\n' "$identities" | awk -F'"' '/"UnTread Local Dev"/ {print $2; exit}')
    fi
    printf '%s\n' "${picked:--}"
}

cargo build -p ut-app --no-default-features
identity=$(resolve_identity)
if command -v codesign >/dev/null 2>&1; then
    codesign --force --identifier com.untread.app --sign "$identity" "$ROOT/target/debug/ut-app" >/dev/null
    codesign --verify --strict "$ROOT/target/debug/ut-app"
fi
exec "$ROOT/target/debug/ut-app" "$@"
