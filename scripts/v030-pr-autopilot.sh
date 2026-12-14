#!/usr/bin/env bash
# Agile PR autopilot for UnTread v0.30 (`refactor/rust-v030`).
#
# Modes:
#   --watch <PR>             Watch CI for one PR; auto squash-merge if non-sensitive & green;
#                            exit 10 with failing log tail on CI failure; exit 20 if sensitive.
#   --sweep                  Scan all open non-draft PRs targeting refactor/rust-v030 (oldest first),
#                            auto squash-merge green non-sensitive PRs, report red/conflicting/sensitive
#                            PRs (deduped per head_sha).
#   --sync-local             If local ~/.local/share/ut-rs/bin/COMMIT lags origin/refactor/rust-v030,
#                            build release binaries in a clean detached worktree and install via
#                            scripts/install-local-v030.sh (stable macOS cert signing + rollback).
#   --install-launchagent    Install a 5-min macOS LaunchAgent running `--sweep` (zero LLM cost).
#   --uninstall-launchagent  Unload and remove the LaunchAgent.
#
# Hard safety gate (never auto-merged, exits 20 / reports HOLD):
#   - Any PR whose base branch is not `refactor/rust-v030` (never touches `main`).
#   - Draft PRs or PRs labeled `hold`, `do-not-merge`, or `manual-merge`.
#   - Any PR touching sensitive security/auth/approval/policy/deploy/workflow/rule paths.
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_DIR=$(cd "$SCRIPT_DIR/.." && pwd)
BASE_BRANCH="refactor/rust-v030"
UT_HOME="${UT_HOME:-$HOME/.local/share/ut-rs/home}"
BIN_DIR="${BIN_DIR:-$HOME/.local/share/ut-rs/bin}"
STATE_FILE="${UT_PR_AUTOPILOT_STATE:-$UT_HOME/pr-autopilot-state.json}"
BUILD_WT="${UT_PR_AUTOPILOT_BUILD_WT:-$HOME/.local/share/ut-rs/build-wt}"
LAUNCH_AGENT_LABEL="com.untread.rs.pr-autopilot"
LAUNCH_AGENT_PLIST="$HOME/Library/LaunchAgents/${LAUNCH_AGENT_LABEL}.plist"
LOG_FILE="${UT_PR_AUTOPILOT_LOG:-$HOME/.local/share/ut-rs/logs/pr-autopilot.log}"

MODE=""
PR_NUM=""
DRY_RUN=0
TIMEOUT_SECS=900
POLL_INTERVAL=20
LAUNCH_INTERVAL=300
DETACHED=0
RESTART_APP=0
FORCE_SYNC=0

usage() {
    cat <<'EOF'
usage:
  v030-pr-autopilot.sh --watch <PR> [--timeout 900] [--interval 20] [--dry-run]
  v030-pr-autopilot.sh --sweep [--dry-run] [--state-file PATH]
  v030-pr-autopilot.sh --sync-local [--worktree DIR] [--restart-app] [--detached] [--force] [--dry-run]
  v030-pr-autopilot.sh --install-launchagent [--interval 300] [--repo DIR]
  v030-pr-autopilot.sh --uninstall-launchagent
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --watch)
            [ "$#" -ge 2 ] || { usage >&2; exit 2; }
            MODE="watch"; PR_NUM=$2; shift 2 ;;
        --sweep)
            MODE="sweep"; shift ;;
        --sync-local)
            MODE="sync-local"; shift ;;
        --install-launchagent)
            MODE="install-launchagent"; shift ;;
        --uninstall-launchagent)
            MODE="uninstall-launchagent"; shift ;;
        --dry-run)
            DRY_RUN=1; shift ;;
        --timeout)
            [ "$#" -ge 2 ] || { usage >&2; exit 2; }
            TIMEOUT_SECS=$2; shift 2 ;;
        --interval)
            [ "$#" -ge 2 ] || { usage >&2; exit 2; }
            POLL_INTERVAL=$2; LAUNCH_INTERVAL=$2; shift 2 ;;
        --state-file)
            [ "$#" -ge 2 ] || { usage >&2; exit 2; }
            STATE_FILE=$2; shift 2 ;;
        --worktree)
            [ "$#" -ge 2 ] || { usage >&2; exit 2; }
            BUILD_WT=$2; shift 2 ;;
        --repo)
            [ "$#" -ge 2 ] || { usage >&2; exit 2; }
            REPO_DIR=$(cd "$2" && pwd); shift 2 ;;
        --detached)
            DETACHED=1; shift ;;
        --restart-app)
            RESTART_APP=1; shift ;;
        --force)
            FORCE_SYNC=1; shift ;;
        -h|--help)
            usage; exit 0 ;;
        *)
            printf 'unknown option: %s\n' "$1" >&2; usage >&2; exit 2 ;;
    esac
done

[ -n "$MODE" ] || { usage >&2; exit 2; }

ts() { date '+%Y-%m-%d %H:%M:%S'; }

# Retry gh commands on transient network/TLS timeouts.
gh_retry() {
    local attempt=1
    local out=""
    local rc=0
    while [ "$attempt" -le 3 ]; do
        if out=$("$@" 2>&1); then
            printf '%s\n' "$out"
            return 0
        else
            rc=$?
        fi
        if [ "$attempt" -lt 3 ]; then
            sleep $((attempt * 2))
        fi
        attempt=$((attempt + 1))
    done
    printf '%s\n' "$out" >&2
    return "$rc"
}

# Evaluates a PR JSON payload from stdin and prints:
#   VERDICT=<MERGED|CLOSED|HOLD_SENSITIVE|CI_PENDING|CI_FAILED|CONFLICT|MERGEABLE_GREEN|MERGEABILITY_UNKNOWN>
#   PR=<number>
#   SHA=<headRefOid>
#   BRANCH=<headRefName>
#   TITLE=<title>
#   REASON=<short reason>
#   FAILED_RUN_ID=<run id if any>
#   FAILED_JOB_ID=<job id if any>
#   FAILED_JOB_NAME=<job name if any>
classify_pr_json() {
    python3 -c '
import json, re, sys

base_expected = sys.argv[1]
pr = json.load(sys.stdin)

SENSITIVE_PATTERNS = [
    (re.compile(r"^deploy/"), "deploy/"),
    (re.compile(r"^\.github/workflows/"), ".github/workflows/"),
    (re.compile(r"^(CLAUDE|AGENTS)\.md$"), "repo rules"),
    (re.compile(r"^crates/ut-hub/src/api/(keys|auth)"), "hub auth/keys"),
    (re.compile(r"^crates/ut-hub/src/outbox/"), "outbox approval gate"),
    (re.compile(r"^crates/ut-hub/src/mcp/policy"), "mcp policy"),
    (re.compile(r"^crates/ut-hub/src/config/roles"), "roles/permissions"),
    (re.compile(r"^crates/ut-protocol/src/(api/policy|noise|auth)"), "protocol policy/auth"),
    (re.compile(r"^crates/ut-client/src/(keystore|pairing)"), "client keystore/pairing"),
    (re.compile(r"^scripts/(leak-guard|check-migrations-frozen|v030-pr-autopilot)\.sh$"), "gate script"),
]

HOLD_LABELS = {"hold", "do-not-merge", "manual-merge"}

def emit(**kw):
    for k, v in kw.items():
        val = "" if v is None else str(v).replace("\n", " ").strip()
        print(f"{k}={val}")

num = pr.get("number", "")
sha = pr.get("headRefOid", "")
branch = pr.get("headRefName", "")
title = pr.get("title", "")
state = pr.get("state", "")
base = pr.get("baseRefName", "")
is_draft = bool(pr.get("isDraft", False))
mergeable = pr.get("mergeable", "UNKNOWN")
labels = {str(l.get("name", "")).lower() for l in (pr.get("labels") or [])}
files = [str(f.get("path", "")) for f in (pr.get("files") or [])]
checks = pr.get("statusCheckRollup") or []

base_out = dict(PR=num, SHA=sha, BRANCH=branch, TITLE=title, FAILED_RUN_ID="", FAILED_JOB_ID="", FAILED_JOB_NAME="")

if state == "MERGED":
    emit(VERDICT="MERGED", REASON="already merged", **base_out)
    sys.exit(0)
if state != "OPEN":
    emit(VERDICT="CLOSED", REASON=f"state={state}", **base_out)
    sys.exit(0)

reasons = []
if base != base_expected:
    reasons.append(f"base={base} (expected {base_expected})")
if is_draft:
    reasons.append("draft PR")
held = sorted(labels & HOLD_LABELS)
if held:
    reasons.append("labels=" + ",".join(held))
sens_hits = []
for path in files:
    for pat, tag in SENSITIVE_PATTERNS:
        if pat.search(path):
            sens_hits.append(f"{path} ({tag})")
            break
if sens_hits:
    reasons.append("sensitive files: " + ", ".join(sens_hits[:5]))

if reasons:
    emit(VERDICT="HOLD_SENSITIVE", REASON="; ".join(reasons), **base_out)
    sys.exit(0)

if not checks:
    emit(VERDICT="CI_PENDING", REASON="no checks reported yet", **base_out)
    sys.exit(0)

failed = None
pending = []
for c in checks:
    name = c.get("name") or c.get("context") or "check"
    status = (c.get("status") or "").upper()
    concl = (c.get("conclusion") or "").upper()
    state_str = (c.get("state") or "").upper()
    if state_str in ("FAILURE", "ERROR") or concl in ("FAILURE", "TIMED_OUT", "CANCELLED", "ACTION_REQUIRED", "STARTUP_FAILURE"):
        failed = c
        break
    if status not in ("COMPLETED", "") or (status == "COMPLETED" and concl not in ("SUCCESS", "NEUTRAL", "SKIPPED")) or state_str in ("PENDING", "EXPECTED"):
        pending.append(name)

if failed is not None:
    url = failed.get("detailsUrl") or failed.get("targetUrl") or ""
    m = re.search(r"/actions/runs/(\d+)(?:/job/(\d+))?", url)
    run_id = m.group(1) if m else ""
    job_id = (m.group(2) or "") if m else ""
    job_name = failed.get("name") or failed.get("context") or "check"
    base_out.update(FAILED_RUN_ID=run_id, FAILED_JOB_ID=job_id, FAILED_JOB_NAME=job_name)
    emit(VERDICT="CI_FAILED", REASON=f"check failed: {job_name}", **base_out)
    sys.exit(0)

if pending:
    emit(VERDICT="CI_PENDING", REASON="pending: " + ", ".join(pending[:5]), **base_out)
    sys.exit(0)

if mergeable == "CONFLICTING":
    emit(VERDICT="CONFLICT", REASON="merge conflict against " + base_expected, **base_out)
    sys.exit(0)

if mergeable != "MERGEABLE":
    emit(VERDICT="MERGEABILITY_UNKNOWN", REASON=f"mergeable={mergeable}", **base_out)
    sys.exit(0)

emit(VERDICT="MERGEABLE_GREEN", REASON=f"{len(checks)} checks green", **base_out)
' "$BASE_BRANCH"
}

print_failed_log() {
    local run_id=$1
    local job_id=$2
    [ -n "$run_id" ] || return 0
    echo "--- failing CI log (run $run_id${job_id:+ job $job_id}) ---"
    if [ -n "$job_id" ]; then
        gh_retry gh -R "$(repo_nwo)" run view "$run_id" --job "$job_id" --log-failed 2>/dev/null | tail -n 40 || true
    else
        gh_retry gh -R "$(repo_nwo)" run view "$run_id" --log-failed 2>/dev/null | tail -n 40 || true
    fi
}

repo_nwo() {
    (cd "$REPO_DIR" && gh repo view --json nameWithOwner -q .nameWithOwner 2>/dev/null) || echo ""
}

fetch_pr_json() {
    local pr=$1
    (cd "$REPO_DIR" && gh_retry gh pr view "$pr" --json number,state,isDraft,baseRefName,headRefName,headRefOid,mergeable,labels,files,statusCheckRollup,title)
}

state_already_seen() {
    local pr=$1
    local key=$2
    python3 - "$STATE_FILE" "$pr" "$key" <<'PY'
import json, os, sys
path, pr, key = sys.argv[1], sys.argv[2], sys.argv[3]
if not os.path.exists(path):
    sys.exit(1)
try:
    data = json.load(open(path))
except Exception:
    sys.exit(1)
sys.exit(0 if data.get(str(pr)) == key else 1)
PY
}

state_mark() {
    local pr=$1
    local key=$2
    mkdir -p "$(dirname "$STATE_FILE")"
    python3 - "$STATE_FILE" "$pr" "$key" <<'PY'
import json, os, sys
path, pr, key = sys.argv[1], sys.argv[2], sys.argv[3]
data = {}
if os.path.exists(path):
    try:
        data = json.load(open(path))
    except Exception:
        data = {}
data[str(pr)] = key
tmp = path + ".tmp"
with open(tmp, "w") as f:
    json.dump(data, f, indent=2, sort_keys=True)
os.replace(tmp, path)
PY
}

merge_pr() {
    local pr=$1
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[%s] [DRY-RUN] would squash-merge PR #%s\n' "$(ts)" "$pr"
        return 0
    fi
    (cd "$REPO_DIR" && gh_retry gh pr merge "$pr" --squash --delete-branch=false)
}

run_watch() {
    local pr=$1
    local start_ts
    start_ts=$(date +%s)
    while true; do
        local raw parsed
        raw=$(fetch_pr_json "$pr")
        parsed=$(printf '%s' "$raw" | classify_pr_json)
        local VERDICT="" SHA="" BRANCH="" TITLE="" REASON="" FAILED_RUN_ID="" FAILED_JOB_ID="" FAILED_JOB_NAME=""
        while IFS='=' read -r k v; do
            case "$k" in
                VERDICT) VERDICT=$v ;;
                SHA) SHA=$v ;;
                BRANCH) BRANCH=$v ;;
                TITLE) TITLE=$v ;;
                REASON) REASON=$v ;;
                FAILED_RUN_ID) FAILED_RUN_ID=$v ;;
                FAILED_JOB_ID) FAILED_JOB_ID=$v ;;
                FAILED_JOB_NAME) FAILED_JOB_NAME=$v ;;
            esac
        done <<EOF
$parsed
EOF
        case "$VERDICT" in
            MERGED)
                printf '[%s] [MERGED] PR #%s (%s)\n' "$(ts)" "$pr" "$TITLE"
                return 0 ;;
            CLOSED)
                printf '[%s] [CLOSED] PR #%s (%s)\n' "$(ts)" "$pr" "$REASON"
                return 3 ;;
            HOLD_SENSITIVE)
                printf '[%s] [HOLD_SENSITIVE] PR #%s (%s): %s\n' "$(ts)" "$pr" "$TITLE" "$REASON"
                return 20 ;;
            CI_FAILED)
                printf '[%s] [CI_FAILED] PR #%s (%s @ %s): %s\n' "$(ts)" "$pr" "$BRANCH" "${SHA:0:8}" "$REASON"
                print_failed_log "$FAILED_RUN_ID" "$FAILED_JOB_ID"
                return 10 ;;
            CONFLICT)
                printf '[%s] [CONFLICT] PR #%s (%s): %s\n' "$(ts)" "$pr" "$BRANCH" "$REASON"
                return 11 ;;
            MERGEABLE_GREEN)
                printf '[%s] [GREEN] PR #%s (%s): %s -> merging\n' "$(ts)" "$pr" "$TITLE" "$REASON"
                merge_pr "$pr"
                printf '[%s] [MERGED] PR #%s (%s)\n' "$(ts)" "$pr" "$TITLE"
                return 0 ;;
            CI_PENDING|MERGEABILITY_UNKNOWN)
                local now elapsed
                now=$(date +%s)
                elapsed=$((now - start_ts))
                if [ "$elapsed" -ge "$TIMEOUT_SECS" ]; then
                    printf '[%s] [TIMEOUT] PR #%s after %ss (%s)\n' "$(ts)" "$pr" "$elapsed" "$REASON"
                    return 12
                fi
                printf '[%s] [WAIT] PR #%s (%ss/%ss): %s\n' "$(ts)" "$pr" "$elapsed" "$TIMEOUT_SECS" "$REASON"
                sleep "$POLL_INTERVAL" ;;
        esac
    done
}

run_sweep() {
    local list_json prs
    list_json=$(cd "$REPO_DIR" && gh_retry gh pr list --base "$BASE_BRANCH" --state open --json number,isDraft,createdAt)
    prs=$(printf '%s' "$list_json" | python3 -c '
import json, sys
items = [p for p in json.load(sys.stdin) if not p.get("isDraft")]
items.sort(key=lambda p: p.get("createdAt") or "")
for p in items:
    print(p["number"])
')
    if [ -z "$prs" ]; then
        return 0
    fi
    local merged_count=0
    local pr
    for pr in $prs; do
        local raw parsed
        raw=$(fetch_pr_json "$pr")
        parsed=$(printf '%s' "$raw" | classify_pr_json)
        local VERDICT="" SHA="" BRANCH="" TITLE="" REASON="" FAILED_RUN_ID="" FAILED_JOB_ID=""
        while IFS='=' read -r k v; do
            case "$k" in
                VERDICT) VERDICT=$v ;;
                SHA) SHA=$v ;;
                BRANCH) BRANCH=$v ;;
                TITLE) TITLE=$v ;;
                REASON) REASON=$v ;;
                FAILED_RUN_ID) FAILED_RUN_ID=$v ;;
                FAILED_JOB_ID) FAILED_JOB_ID=$v ;;
            esac
        done <<EOF
$parsed
EOF
        local key="${VERDICT}:${SHA}"
        case "$VERDICT" in
            MERGEABLE_GREEN)
                printf '[%s] [SWEEP:MERGE] PR #%s (%s): %s\n' "$(ts)" "$pr" "$TITLE" "$REASON"
                if merge_pr "$pr"; then
                    state_mark "$pr" "MERGED:${SHA}"
                    merged_count=$((merged_count + 1))
                fi ;;
            HOLD_SENSITIVE)
                if ! state_already_seen "$pr" "$key"; then
                    printf '[%s] [SWEEP:HOLD] PR #%s (%s): %s\n' "$(ts)" "$pr" "$TITLE" "$REASON"
                    state_mark "$pr" "$key"
                fi ;;
            CI_FAILED)
                if ! state_already_seen "$pr" "$key"; then
                    printf '[%s] [SWEEP:FAIL] PR #%s (%s @ %s): %s\n' "$(ts)" "$pr" "$BRANCH" "${SHA:0:8}" "$REASON"
                    print_failed_log "$FAILED_RUN_ID" "$FAILED_JOB_ID"
                    state_mark "$pr" "$key"
                fi ;;
            CONFLICT)
                if ! state_already_seen "$pr" "$key"; then
                    printf '[%s] [SWEEP:CONFLICT] PR #%s (%s): %s\n' "$(ts)" "$pr" "$BRANCH" "$REASON"
                    state_mark "$pr" "$key"
                fi ;;
            *)
                ;;
        esac
    done
    if [ "$merged_count" -gt 0 ]; then
        printf '[%s] [SWEEP] merged %d PR(s) into %s\n' "$(ts)" "$merged_count" "$BASE_BRANCH"
    fi
}

run_sync_local() {
    (cd "$REPO_DIR" && git fetch origin "$BASE_BRANCH" --quiet)
    local remote_sha installed_sha=""
    remote_sha=$(cd "$REPO_DIR" && git rev-parse "origin/$BASE_BRANCH")
    if [ -f "$BIN_DIR/COMMIT" ]; then
        installed_sha=$(tr -d '[:space:]' < "$BIN_DIR/COMMIT")
    fi
    if [ "$remote_sha" = "$installed_sha" ] && [ "$FORCE_SYNC" -eq 0 ]; then
        printf '[%s] [SYNC] already up-to-date (%s)\n' "$(ts)" "${remote_sha:0:8}"
        return 0
    fi
    printf '[%s] [SYNC] updating %s -> %s\n' "$(ts)" "${installed_sha:-none}" "${remote_sha:0:8}"
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[%s] [DRY-RUN] would build & install %s from %s\n' "$(ts)" "${remote_sha:0:8}" "$BUILD_WT"
        return 0
    fi

    if [ ! -d "$BUILD_WT/.git" ] && [ ! -f "$BUILD_WT/.git" ]; then
        mkdir -p "$(dirname "$BUILD_WT")"
        (cd "$REPO_DIR" && git worktree add --detach "$BUILD_WT" "$remote_sha")
    else
        (cd "$BUILD_WT" && git fetch origin "$BASE_BRANCH" --quiet && git checkout --detach "$remote_sha")
    fi

    (cd "$BUILD_WT" && cargo build --release --bin ut-hub --bin ut-node --bin ut --bin ut-app)

    if [ "$FORCE_SYNC" -eq 0 ] && [ -f "$UT_HOME/ut.db" ] && command -v sqlite3 >/dev/null 2>&1; then
        local active
        active=$(sqlite3 "$UT_HOME/ut.db" "SELECT COUNT(*) FROM runs WHERE status IN ('starting', 'running');" 2>/dev/null || echo 0)
        if [ "${active:-0}" -gt 0 ]; then
            printf '[%s] [SYNC] %s active run(s) in ut.db; re-run with --force or when idle to restart services\n' "$(ts)" "$active"
            return 0
        fi
    fi

    local args=(--target-dir "$BUILD_WT/target/release" --sha "$remote_sha")
    [ "$RESTART_APP" -eq 1 ] && args+=(--restart-app)
    [ "$DETACHED" -eq 1 ] && args+=(--detached)
    sh "$BUILD_WT/scripts/install-local-v030.sh" "${args[@]}"
}

run_install_launchagent() {
    mkdir -p "$(dirname "$LAUNCH_AGENT_PLIST")" "$(dirname "$LOG_FILE")" "$BIN_DIR"
    local installed_script="$BIN_DIR/v030-pr-autopilot.sh"
    cp "$0" "$installed_script"
    chmod 755 "$installed_script"
    cat > "$LAUNCH_AGENT_PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>${LAUNCH_AGENT_LABEL}</string>
  <key>ProgramArguments</key><array>
    <string>/bin/bash</string>
    <string>${installed_script}</string>
    <string>--sweep</string>
    <string>--repo</string>
    <string>${REPO_DIR}</string>
  </array>
  <key>EnvironmentVariables</key><dict>
    <key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    <key>UT_HOME</key><string>${UT_HOME}</string>
  </dict>
  <key>WorkingDirectory</key><string>${REPO_DIR}</string>
  <key>StartInterval</key><integer>${LAUNCH_INTERVAL}</integer>
  <key>RunAtLoad</key><true/>
  <key>StandardOutPath</key><string>${LOG_FILE}</string>
  <key>StandardErrorPath</key><string>${LOG_FILE}</string>
</dict></plist>
EOF
    local uid
    uid=$(id -u)
    launchctl bootout "gui/${uid}/${LAUNCH_AGENT_LABEL}" 2>/dev/null || true
    launchctl bootstrap "gui/${uid}" "$LAUNCH_AGENT_PLIST"
    printf 'installed LaunchAgent %s (interval=%ss, log=%s)\n' "$LAUNCH_AGENT_LABEL" "$LAUNCH_INTERVAL" "$LOG_FILE"
}

run_uninstall_launchagent() {
    local uid
    uid=$(id -u)
    launchctl bootout "gui/${uid}/${LAUNCH_AGENT_LABEL}" 2>/dev/null || true
    rm -f "$LAUNCH_AGENT_PLIST"
    printf 'removed LaunchAgent %s\n' "$LAUNCH_AGENT_LABEL"
}

case "$MODE" in
    watch) run_watch "$PR_NUM" ;;
    sweep) run_sweep ;;
    sync-local) run_sync_local ;;
    install-launchagent) run_install_launchagent ;;
    uninstall-launchagent) run_uninstall_launchagent ;;
esac
