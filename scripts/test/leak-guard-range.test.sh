#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_DIR=$(cd "$SCRIPT_DIR/../.." && pwd)
GUARD="$REPO_DIR/scripts/leak-guard.sh"

bash -n "$GUARD"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
TEST_REPO="$TMP/repo"
mkdir -p "$TEST_REPO/scripts"
cp "$GUARD" "$TEST_REPO/scripts/leak-guard.sh"
chmod 755 "$TEST_REPO/scripts/leak-guard.sh"

git -C "$TEST_REPO" init -q
git -C "$TEST_REPO" config user.name "UnTread Test"
git -C "$TEST_REPO" config user.email "ut@localhost"
git -C "$TEST_REPO" add scripts/leak-guard.sh
git -C "$TEST_REPO" commit -q -m "initial guard"
BASE=$(git -C "$TEST_REPO" rev-parse HEAD)

fake_prefix='bot_'
fake_hex=$(printf '%s%s%s%s' 'deadbeef' '01234567' '89abcdef' 'fedcba98')
fake_id="${fake_prefix}${fake_hex}"
printf '%s\n' "$fake_id" > "$TEST_REPO/private.txt"
git -C "$TEST_REPO" add private.txt
git -C "$TEST_REPO" commit -q -m "add fixture"
ADDED=$(git -C "$TEST_REPO" rev-parse HEAD)

set +e
CURRENT_OUTPUT=$(bash "$TEST_REPO/scripts/leak-guard.sh" 2>&1)
CURRENT_RC=$?
set -e
[ "$CURRENT_RC" -ne 0 ] || { echo "current scan missed fixture" >&2; exit 1; }
if printf '%s' "$CURRENT_OUTPUT" | grep -Fq "$fake_id"; then
  echo "current scan printed the complete fixture id" >&2
  exit 1
fi

rm "$TEST_REPO/private.txt"
git -C "$TEST_REPO" commit -q -am "remove fixture"
REMOVED=$(git -C "$TEST_REPO" rev-parse HEAD)

set +e
RANGE_OUTPUT=$(bash "$TEST_REPO/scripts/leak-guard.sh" --range "$BASE..$REMOVED" 2>&1)
RANGE_RC=$?
set -e
[ "$RANGE_RC" -ne 0 ] || { echo "expected deleted fixture to remain visible in range scan" >&2; exit 1; }
printf '%s' "$RANGE_OUTPUT" | grep -Fq "commit $ADDED"
printf '%s' "$RANGE_OUTPUT" | grep -Fq "file private.txt"
if printf '%s' "$RANGE_OUTPUT" | grep -Fq "$fake_id"; then
  echo "range scan printed the complete fixture id" >&2
  exit 1
fi

printf '%s\n' "clean change" > "$TEST_REPO/clean.txt"
git -C "$TEST_REPO" add clean.txt
git -C "$TEST_REPO" commit -q -m "clean change"
CLEAN=$(git -C "$TEST_REPO" rev-parse HEAD)
bash "$TEST_REPO/scripts/leak-guard.sh" --range "$REMOVED..$CLEAN" >/dev/null
bash "$TEST_REPO/scripts/leak-guard.sh" >/dev/null

expect_range_hit() { # <label> <base>
  if bash "$TEST_REPO/scripts/leak-guard.sh" --range "$2..HEAD" >/dev/null 2>&1; then
    echo "range scan missed: $1" >&2
    exit 1
  fi
}
printf '++ %s\n' "$fake_id" > "$TEST_REPO/plus.txt"
git -C "$TEST_REPO" add plus.txt
git -C "$TEST_REPO" commit -q -m "line that looks like a diff header"
expect_range_hit "added line starting with ++" "$CLEAN"
PLUS=$(git -C "$TEST_REPO" rev-parse HEAD)
git -C "$TEST_REPO" commit -q --allow-empty -m "mentions $fake_id"
expect_range_hit "commit message" "$PLUS"

set +e
INVALID_OUTPUT=$(bash "$TEST_REPO/scripts/leak-guard.sh" --range "missing-base..$CLEAN" 2>&1)
INVALID_RC=$?
set -e
[ "$INVALID_RC" -ne 0 ] || { echo "invalid base unexpectedly passed" >&2; exit 1; }
printf '%s' "$INVALID_OUTPUT" | grep -Fq 'invalid base commit'

echo "leak-guard range tests: all passed"
