#!/usr/bin/env bash
# Unit tests for scripts/v030-pr-autopilot.sh hard sensitivity gate, CI verdict classification, and sweep dedupe.
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_DIR=$(cd "$SCRIPT_DIR/../.." && pwd)
AUTOPILOT="$REPO_DIR/scripts/v030-pr-autopilot.sh"

bash -n "$AUTOPILOT"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/stub"

# Stub `gh` driven by fixture files in $TMP/fixtures
mkdir -p "$TMP/fixtures"
cat > "$TMP/stub/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
FIX="${AUTOPILOT_TEST_FIXTURES:?}"
if [ "$1" = "repo" ] && [ "$2" = "view" ]; then
    echo "example/untread"
    exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
    cat "$FIX/pr-$3.json"
    exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "list" ]; then
    cat "$FIX/list.json"
    exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "merge" ]; then
    echo "MERGED:$3" >> "$FIX/merged.log"
    exit 0
fi
if [ "$1" = "-R" ] && [ "$3" = "run" ] && [ "$4" = "view" ]; then
    echo "error: clippy::large_enum_variant"
    exit 0
fi
echo "unexpected gh args: $*" >&2
exit 1
EOF
chmod 755 "$TMP/stub/gh"

# 1. Green non-sensitive PR targeting refactor/rust-v030 -> auto-merged (exit 0)
cat > "$TMP/fixtures/pr-101.json" <<'EOF'
{
  "number": 101,
  "state": "OPEN",
  "isDraft": false,
  "baseRefName": "refactor/rust-v030",
  "headRefName": "fix/ui-polish",
  "headRefOid": "aaaa1111",
  "mergeable": "MERGEABLE",
  "title": "fix(ut-app): polish thread header",
  "labels": [],
  "files": [{"path": "crates/ut-app/src/views/project.rs"}],
  "statusCheckRollup": [{"name": "rust", "status": "COMPLETED", "conclusion": "SUCCESS"}]
}
EOF
AUTOPILOT_TEST_FIXTURES="$TMP/fixtures" PATH="$TMP/stub:$PATH" \
    bash "$AUTOPILOT" --watch 101 --repo "$REPO_DIR" --state-file "$TMP/state.json" >/dev/null
grep -q '^MERGED:101$' "$TMP/fixtures/merged.log"

# 2. PR touching outbox/CLAUDE.md targeting refactor/rust-v030 -> auto-merged once CI is green (no sensitive-file gate)
cat > "$TMP/fixtures/pr-102.json" <<'EOF'
{
  "number": 102,
  "state": "OPEN",
  "isDraft": false,
  "baseRefName": "refactor/rust-v030",
  "headRefName": "fix/outbox",
  "headRefOid": "bbbb2222",
  "mergeable": "MERGEABLE",
  "title": "fix(ut-hub): outbox policy",
  "labels": [],
  "files": [{"path": "crates/ut-hub/src/outbox/send.rs"}, {"path": "CLAUDE.md"}],
  "statusCheckRollup": [{"name": "rust", "status": "COMPLETED", "conclusion": "SUCCESS"}]
}
EOF
AUTOPILOT_TEST_FIXTURES="$TMP/fixtures" PATH="$TMP/stub:$PATH" \
    bash "$AUTOPILOT" --watch 102 --repo "$REPO_DIR" --state-file "$TMP/state.json" >/dev/null
grep -q '^MERGED:102$' "$TMP/fixtures/merged.log"

# 2b. PR explicitly labeled `hold` -> HOLD (exit 20), NOT merged
cat > "$TMP/fixtures/pr-105.json" <<'EOF'
{
  "number": 105,
  "state": "OPEN",
  "isDraft": false,
  "baseRefName": "refactor/rust-v030",
  "headRefName": "wip/manual",
  "headRefOid": "eeee5555",
  "mergeable": "MERGEABLE",
  "title": "wip: manual merge",
  "labels": [{"name": "hold"}],
  "files": [{"path": "crates/ut-app/src/views/project.rs"}],
  "statusCheckRollup": [{"name": "rust", "status": "COMPLETED", "conclusion": "SUCCESS"}]
}
EOF
rc=0
AUTOPILOT_TEST_FIXTURES="$TMP/fixtures" PATH="$TMP/stub:$PATH" \
    bash "$AUTOPILOT" --watch 105 --repo "$REPO_DIR" --state-file "$TMP/state.json" >/dev/null || rc=$?
[ "$rc" -eq 20 ] || { echo "expected exit 20 for hold-labeled PR, got $rc" >&2; exit 1; }
! grep -q '^MERGED:105$' "$TMP/fixtures/merged.log"

# 3. PR targeting main -> HOLD (exit 20), NOT merged
cat > "$TMP/fixtures/pr-103.json" <<'EOF'
{
  "number": 103,
  "state": "OPEN",
  "isDraft": false,
  "baseRefName": "main",
  "headRefName": "fix/main-touch",
  "headRefOid": "cccc3333",
  "mergeable": "MERGEABLE",
  "title": "fix: touch main",
  "labels": [],
  "files": [{"path": "crates/ut-app/src/views/project.rs"}],
  "statusCheckRollup": [{"name": "rust", "status": "COMPLETED", "conclusion": "SUCCESS"}]
}
EOF
rc=0
AUTOPILOT_TEST_FIXTURES="$TMP/fixtures" PATH="$TMP/stub:$PATH" \
    bash "$AUTOPILOT" --watch 103 --repo "$REPO_DIR" --state-file "$TMP/state.json" >/dev/null || rc=$?
[ "$rc" -eq 20 ] || { echo "expected exit 20 for non-v030 base, got $rc" >&2; exit 1; }

# 4. Failing CI PR -> CI_FAILED (exit 10) with failing log tail
cat > "$TMP/fixtures/pr-104.json" <<'EOF'
{
  "number": 104,
  "state": "OPEN",
  "isDraft": false,
  "baseRefName": "refactor/rust-v030",
  "headRefName": "fix/clippy-fail",
  "headRefOid": "dddd4444",
  "mergeable": "MERGEABLE",
  "title": "fix: clippy error",
  "labels": [],
  "files": [{"path": "crates/ut-app/src/store.rs"}],
  "statusCheckRollup": [
    {"name": "rust", "status": "COMPLETED", "conclusion": "FAILURE", "detailsUrl": "https://github.com/example/untread/actions/runs/999/job/888"}
  ]
}
EOF
rc=0
out=$(AUTOPILOT_TEST_FIXTURES="$TMP/fixtures" PATH="$TMP/stub:$PATH" \
    bash "$AUTOPILOT" --watch 104 --repo "$REPO_DIR" --state-file "$TMP/state.json" 2>&1) || rc=$?
[ "$rc" -eq 10 ] || { echo "expected exit 10 for failing CI, got $rc" >&2; exit 1; }
printf '%s' "$out" | grep -q 'large_enum_variant'

# 5. Sweep merges #101 and #102, holds #105, reports #104 once, and second sweep is silent on #105/#104
rm -f "$TMP/fixtures/merged.log" "$TMP/state.json"
cat > "$TMP/fixtures/list.json" <<'EOF'
[
  {"number": 101, "isDraft": false, "createdAt": "2026-12-14T01:00:00Z"},
  {"number": 102, "isDraft": false, "createdAt": "2026-12-14T02:00:00Z"},
  {"number": 105, "isDraft": false, "createdAt": "2026-12-14T02:30:00Z"},
  {"number": 104, "isDraft": false, "createdAt": "2026-12-14T03:00:00Z"}
]
EOF
out1=$(AUTOPILOT_TEST_FIXTURES="$TMP/fixtures" PATH="$TMP/stub:$PATH" \
    bash "$AUTOPILOT" --sweep --repo "$REPO_DIR" --state-file "$TMP/state.json")
printf '%s' "$out1" | grep -q 'SWEEP:MERGE.*#101'
printf '%s' "$out1" | grep -q 'SWEEP:MERGE.*#102'
printf '%s' "$out1" | grep -q 'SWEEP:HOLD.*#105'
printf '%s' "$out1" | grep -q 'SWEEP:FAIL.*#104'
grep -q '^MERGED:101$' "$TMP/fixtures/merged.log"
grep -q '^MERGED:102$' "$TMP/fixtures/merged.log"

# Second sweep with #101/#102 gone -> #105 and #104 deduped (silent)
cat > "$TMP/fixtures/list.json" <<'EOF'
[
  {"number": 105, "isDraft": false, "createdAt": "2026-12-14T02:30:00Z"},
  {"number": 104, "isDraft": false, "createdAt": "2026-12-14T03:00:00Z"}
]
EOF
out2=$(AUTOPILOT_TEST_FIXTURES="$TMP/fixtures" PATH="$TMP/stub:$PATH" \
    bash "$AUTOPILOT" --sweep --repo "$REPO_DIR" --state-file "$TMP/state.json")
[ -z "$out2" ] || { echo "expected deduped silent second sweep, got: $out2" >&2; exit 1; }

echo "v030-pr-autopilot tests: all passed"
