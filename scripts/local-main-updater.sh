#!/usr/bin/env bash
# T3 Code-style local `main`-tracking auto-updater for UnTread v0.30.
#
# Modes:
#   --tick                   Scheduled LaunchAgent entrypoint: honors `local_update_mode` from
#                            desktop `preferences.json` (`auto` | `notify_only` | `off`).
#   --check                  Fetch `origin/main`, compute behind commits & affected components,
#                            and write `$UT_HOME/run/local-update.json` atomically.
#   --sync                   Check and pre-build affected release binaries in a detached worktree
#                            (`build-wt`), hot-swapping idle backend binaries automatically and
#                            staging `ut-app` as `ready` for a one-click restart.
#   --apply                  Install staged/pending binaries and restart `UnTread.app` (if pending).
#                            Respects active agent runs in `ut.db` unless `--force` is given;
#                            `--app-only` updates and restarts only `UnTread.app`.
#   --status                 Print a concise human-readable update status summary.
#   --install-launchagent    Install a periodic macOS LaunchAgent (`com.untread.rs.auto-update`).
#   --uninstall-launchagent  Unload and remove the LaunchAgent.
set -euo pipefail

export PATH="${PATH:+$PATH:}$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
BASE_BRANCH="${UT_UPDATE_BRANCH:-main}"
UT_HOME="${UT_HOME:-$HOME/.local/share/ut-rs/home}"
BIN_DIR="${UT_BIN_DIR:-$HOME/.local/share/ut-rs/bin}"
APP_BUNDLE="${UT_APP_BUNDLE:-$HOME/Applications/UnTread.app}"
BUILD_WT="${UT_UPDATE_BUILD_WT:-$HOME/.local/share/ut-rs/build-wt}"
STATE_FILE="${UT_LOCAL_UPDATE_STATE:-$UT_HOME/run/local-update.json}"
LOCK_DIR="${UT_LOCAL_UPDATE_LOCK:-$UT_HOME/run/local-update.lock}"
LOG_FILE="${UT_LOCAL_UPDATE_LOG:-$HOME/.local/share/ut-rs/logs/local-updater.log}"
PREFS_FILE="${UT_DESKTOP_PREFS:-$HOME/Library/Application Support/UnTread/desktop/preferences.json}"
CARGO_BIN="${UT_CARGO_BIN:-cargo}"
LAUNCH_AGENT_LABEL="com.untread.rs.auto-update"
LAUNCH_AGENT_PLIST="$HOME/Library/LaunchAgents/${LAUNCH_AGENT_LABEL}.plist"

REPO_DIR="${UT_UPDATE_REPO:-}"
MODE=""
DETACHED=0
FORCE=0
APP_ONLY=0
LAUNCH_INTERVAL=300
MODE_OVERRIDE=""

usage() {
    cat <<'EOF'
usage:
  local-main-updater.sh --tick [--repo DIR] [--mode auto|notify_only|off]
  local-main-updater.sh --check [--repo DIR] [--detached]
  local-main-updater.sh --sync [--repo DIR] [--force] [--detached]
  local-main-updater.sh --apply [--repo DIR] [--force] [--app-only] [--detached]
  local-main-updater.sh --status
  local-main-updater.sh --install-launchagent [--interval 300] [--repo DIR]
  local-main-updater.sh --uninstall-launchagent
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --tick) MODE="tick"; shift ;;
        --check) MODE="check"; shift ;;
        --sync) MODE="sync"; shift ;;
        --apply) MODE="apply"; shift ;;
        --status) MODE="status"; shift ;;
        --install-launchagent) MODE="install-launchagent"; shift ;;
        --uninstall-launchagent) MODE="uninstall-launchagent"; shift ;;
        --repo) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; REPO_DIR=$(cd "$2" && pwd); shift 2 ;;
        --interval) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; LAUNCH_INTERVAL=$2; shift 2 ;;
        --mode) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; MODE_OVERRIDE=$2; shift 2 ;;
        --detached) DETACHED=1; shift ;;
        --force) FORCE=1; shift ;;
        --app-only) APP_ONLY=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) printf 'unknown option: %s\n' "$1" >&2; usage >&2; exit 2 ;;
    esac
done

[ -n "$MODE" ] || { usage >&2; exit 2; }

now_ms() {
    python3 -c 'import time; print(int(time.time() * 1000))'
}

ts() { date '+%Y-%m-%d %H:%M:%S'; }

# Resolve repository path from flag/env, existing state file, or script parent when inside a checkout.
resolve_repo_dir() {
    if [ -n "$REPO_DIR" ] && [ -d "$REPO_DIR/.git" -o -f "$REPO_DIR/.git" ]; then
        printf '%s\n' "$REPO_DIR"
        return 0
    fi
    if [ -f "$STATE_FILE" ]; then
        local saved
        saved=$(python3 - "$STATE_FILE" <<'PY' 2>/dev/null || true
import json, sys
try:
    d = json.load(open(sys.argv[1]))
    print(d.get("repo_dir") or "")
except Exception:
    pass
PY
        )
        if [ -n "$saved" ] && [ -d "$saved/.git" -o -f "$saved/.git" ]; then
            printf '%s\n' "$saved"
            return 0
        fi
    fi
    local candidate
    candidate=$(cd "$SCRIPT_DIR/.." 2>/dev/null && pwd || true)
    if [ -n "$candidate" ] && [ -d "$candidate/.git" -o -f "$candidate/.git" ]; then
        printf '%s\n' "$candidate"
        return 0
    fi
    return 1
}

read_update_mode() {
    if [ -n "$MODE_OVERRIDE" ]; then
        printf '%s\n' "$MODE_OVERRIDE"
        return 0
    fi
    python3 - "$PREFS_FILE" <<'PY' 2>/dev/null || printf 'auto\n'
import json, os, sys
p = sys.argv[1]
if not os.path.exists(p):
    print("auto")
    sys.exit(0)
try:
    d = json.load(open(p))
    m = str(d.get("local_update_mode") or "auto").strip().lower()
    print(m if m in ("auto", "notify_only", "off") else "auto")
except Exception:
    print("auto")
PY
}

# Re-exec detached so GUI buttons return immediately and survive UnTread.app restart.
# Because `args` omits `--detached`, the background child never re-enters this block — no leaked
# sentinel env var is needed (a leaked sentinel caused relaunched `UnTread.app` to inherit it,
# skipping detachment on the next click and hitting macOS `pkill`'s ancestor exclusion!).
if [ "$DETACHED" -eq 1 ]; then
    mkdir -p "$(dirname "$LOG_FILE")"
    args=("$0" "--${MODE}")
    [ -n "$REPO_DIR" ] && args+=(--repo "$REPO_DIR")
    [ -n "$MODE_OVERRIDE" ] && args+=(--mode "$MODE_OVERRIDE")
    [ "$FORCE" -eq 1 ] && args+=(--force)
    [ "$APP_ONLY" -eq 1 ] && args+=(--app-only)
    nohup env -u UT_LOCAL_UPDATER_DETACHED -u UT_LOCAL_DEPLOY_DETACHED \
        /usr/bin/env bash "${args[@]}" >>"$LOG_FILE" 2>&1 </dev/null &
    printf 'local updater detached (%s), log: %s\n' "$MODE" "$LOG_FILE"
    exit 0
fi
unset UT_LOCAL_UPDATER_DETACHED UT_LOCAL_DEPLOY_DETACHED

# Atomic mkdir lock with stale-PID recovery.
LOCK_ACQUIRED=0
acquire_lock() {
    mkdir -p "$(dirname "$LOCK_DIR")"
    if mkdir "$LOCK_DIR" 2>/dev/null; then
        printf '%s\n' "$$" > "$LOCK_DIR/pid"
        LOCK_ACQUIRED=1
        return 0
    fi
    local old_pid=""
    [ -f "$LOCK_DIR/pid" ] && old_pid=$(cat "$LOCK_DIR/pid" 2>/dev/null || true)
    if [ -n "$old_pid" ] && kill -0 "$old_pid" 2>/dev/null; then
        printf '[%s] [UPDATER] another run (pid %s) is active; skipping\n' "$(ts)" "$old_pid"
        return 1
    fi
    rm -rf "$LOCK_DIR"
    if mkdir "$LOCK_DIR" 2>/dev/null; then
        printf '%s\n' "$$" > "$LOCK_DIR/pid"
        LOCK_ACQUIRED=1
        return 0
    fi
    return 1
}

# Wait briefly for a concurrent background `--tick` (e.g. a 2-3s `git fetch`) so an explicit user
# click on `--apply` / `--sync` / `--check` is not silently dropped.
acquire_lock_wait() {
    local max_secs=${1:-15}
    local waited=0
    while ! acquire_lock; do
        if [ "$waited" -ge "$max_secs" ]; then
            return 1
        fi
        sleep 1
        waited=$((waited + 1))
    done
    return 0
}

restart_app_bundle() {
    pkill -x UnTread 2>/dev/null || true
    # Wait for the previous GUI process to exit before `open -a`, otherwise LaunchServices
    # simply activates the dying/existing instance instead of launching the new binary.
    if command -v pgrep >/dev/null 2>&1; then
        local _wait=0
        while [ "$_wait" -lt 25 ] && pgrep -x UnTread >/dev/null 2>&1; do
            sleep 0.2
            _wait=$((_wait + 1))
        done
        if pgrep -x UnTread >/dev/null 2>&1; then
            pkill -9 -x UnTread 2>/dev/null || true
            sleep 0.3
        fi
    else
        sleep 1
    fi
    env -u UT_LOCAL_UPDATER_DETACHED -u UT_LOCAL_DEPLOY_DETACHED -u UT_LOCAL_UPDATE_STATE \
        open -a "$APP_BUNDLE" >/dev/null 2>&1 || true
}

release_lock() {
    if [ "$LOCK_ACQUIRED" -eq 1 ]; then
        rm -rf "$LOCK_DIR"
        LOCK_ACQUIRED=0
    fi
}
trap release_lock EXIT HUP INT TERM

# Print the number of active runs only when the database query is trustworthy.
# A missing database, unavailable sqlite3, SQL error, empty output, or non-numeric output
# is an unknown safety state. Callers must keep backend binaries untouched in that state.
count_active_runs() {
    if [ ! -f "$UT_HOME/ut.db" ] || ! command -v sqlite3 >/dev/null 2>&1; then
        return 1
    fi
    local c
    if ! c=$(sqlite3 "$UT_HOME/ut.db" "SELECT COUNT(*) FROM runs WHERE status IN ('starting', 'running');" 2>/dev/null); then
        return 1
    fi
    c=$(printf '%s' "$c" | tr -d '[:space:]')
    case "$c" in
        ''|*[!0-9]*) return 1 ;;
        *) printf '%s\n' "$c" ;;
    esac
}

read_active_runs() {
    if active=$(count_active_runs); then
        ACTIVE_RUNS_KNOWN=1
    else
        active=0
        ACTIVE_RUNS_KNOWN=0
    fi
}

active_runs_message() {
    if [ "${ACTIVE_RUNS_KNOWN:-0}" -eq 1 ]; then
        printf '%s 个进行中任务' "$active"
    else
        printf '无法确认进行中任务数量，暂不替换后端'
    fi
}

updater_script_path() {
    if [ -x "$BIN_DIR/local-main-updater.sh" ]; then
        printf '%s\n' "$BIN_DIR/local-main-updater.sh"
    else
        printf '%s\n' "$(cd "$SCRIPT_DIR" && pwd)/$(basename "$0")"
    fi
}

# Atomically update `$STATE_FILE`, merging supplied fields over existing state.
write_state() {
    mkdir -p "$(dirname "$STATE_FILE")"
    python3 - "$STATE_FILE" "$@" <<'PY'
import json, os, sys, time

path = sys.argv[1]
data = {}
if os.path.exists(path):
    try:
        with open(path, "r", encoding="utf-8") as f:
            loaded = json.load(f)
            if isinstance(loaded, dict):
                data = loaded
    except Exception:
        data = {}

data.setdefault("schema_version", 1)
data.setdefault("branch", "main")
data.setdefault("phase", "up_to_date")
data.setdefault("behind_count", 0)
data.setdefault("commits", [])
data.setdefault("affected_components", [])
data.setdefault("pending_components", [])
data.setdefault("installed_components", {})
data.setdefault("active_runs", 0)
data.setdefault("active_runs_known", False)
data.setdefault("checked_at_ms", 0)
data["active_runs_known"] = data.get("active_runs_known", False) in (True, 1, "1")

for arg in sys.argv[2:]:
    if "=" not in arg:
        continue
    k, v = arg.split("=", 1)
    if v == "__NULL__":
        data[k] = None
    elif k == "active_runs_known":
        data[k] = v == "1"
    elif k in ("behind_count", "active_runs", "checked_at_ms", "updated_at_ms", "schema_version"):
        data[k] = int(v)
    elif k in ("commits", "affected_components", "pending_components", "installed_components"):
        data[k] = json.loads(v)
    else:
        data[k] = v

data["updated_at_ms"] = int(time.time() * 1000)

tmp = f"{path}.tmp.{os.getpid()}"
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(data, f, ensure_ascii=False, indent=2, sort_keys=True)
    f.write("\n")
os.replace(tmp, path)
PY
}

# Inspect git repo + installed per-component commits, emitting shell assignments for:
#   REMOTE_SHA, INSTALLED_SHA, BEHIND_COUNT, COMMITS_JSON, AFFECTED_JSON, INSTALLED_MAP_JSON, SCRIPTS_CHANGED
inspect_updates() {
    local repo=$1
    python3 - "$repo" "$BASE_BRANCH" "$BIN_DIR" "$APP_BUNDLE" <<'PY'
import json, os, plistlib, shlex, subprocess, sys

repo, branch, bin_dir, app_bundle = sys.argv[1:5]
COMPONENTS = ("ut-hub", "ut-node", "ut", "ut-app")

def git(*args):
    p = subprocess.run(["git", "-C", repo, *args], capture_output=True, text=True)
    return p.returncode, p.stdout.strip(), p.stderr.strip()

rc, remote_sha, err = git("rev-parse", f"origin/{branch}")
if rc != 0 or not remote_sha:
    raise SystemExit(err or f"cannot resolve origin/{branch}")

def read_file_trim(p):
    try:
        return open(p, "r", encoding="utf-8").read().strip()
    except Exception:
        return ""

overall_sha = read_file_trim(os.path.join(bin_dir, "COMMIT"))
hash_dir = os.path.join(bin_dir, ".hashes")

# Fallback for ut-app from Info.plist CFBundleVersion if no .hashes/ut-app.commit exists yet.
app_plist_sha = ""
plist = os.path.join(app_bundle, "Contents", "Info.plist")
if os.path.isfile(plist):
    try:
        with open(plist, "rb") as pf:
            pl = plistlib.load(pf)
        cand = str(pl.get("CFBundleVersion") or "").strip()
        if len(cand) >= 7 and all(c in "0123456789abcdefABCDEF" for c in cand):
            app_plist_sha = cand
    except Exception:
        pass

installed_map = {}
for comp in COMPONENTS:
    csha = read_file_trim(os.path.join(hash_dir, f"{comp}.commit"))
    if not csha and comp == "ut-app" and app_plist_sha:
        csha = app_plist_sha
    if not csha:
        csha = overall_sha
    installed_map[comp] = csha

def is_valid_ancestor(base_sha):
    if not base_sha:
        return False
    rc_a, _, _ = git("merge-base", "--is-ancestor", base_sha, remote_sha)
    return rc_a == 0

def path_affects(path, comp):
    if path in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        return True
    if path.startswith("crates/ut-protocol/"):
        return True
    if comp in ("ut-hub", "ut"):
        return path.startswith("crates/ut-hub/") or path.startswith("crates/ut-kb/")
    if comp == "ut-node":
        return path.startswith("crates/ut-node/")
    if comp == "ut-app":
        return path.startswith("crates/ut-app/") or path.startswith("crates/ut-client/")
    return False

affected = []
scripts_changed = False
for comp in COMPONENTS:
    csha = installed_map[comp]
    if csha == remote_sha:
        continue
    if not is_valid_ancestor(csha):
        affected.append(comp)
        continue
    rc_d, diff_out, _ = git("diff", "--name-only", f"{csha}..{remote_sha}")
    if rc_d != 0:
        affected.append(comp)
        continue
    changed = [line for line in diff_out.splitlines() if line.strip()]
    if any(path_affects(p, comp) for p in changed):
        affected.append(comp)

if overall_sha and overall_sha != remote_sha and is_valid_ancestor(overall_sha):
    rc_d, diff_out, _ = git("diff", "--name-only", f"{overall_sha}..{remote_sha}")
    if rc_d == 0:
        for line in diff_out.splitlines():
            if line in ("scripts/local-main-updater.sh", "scripts/install-local-v030.sh", "scripts/v030-pr-autopilot.sh"):
                scripts_changed = True
                break

# Choose oldest relevant base sha: overall COMMIT (when behind) plus any *affected* component's sha.
# Untouched components keep their true compiled commit SHA so the running app never falsely prompts
# for a restart after a docs-only or backend-only update.
candidate_bases = []
if overall_sha and overall_sha != remote_sha:
    candidate_bases.append(overall_sha)
for comp in affected:
    csha = installed_map.get(comp, "")
    if csha and csha != remote_sha:
        candidate_bases.append(csha)
oldest_base = ""
best_behind = 0
for b in set(candidate_bases):
    if is_valid_ancestor(b):
        rc_c, cnt, _ = git("rev-list", "--count", f"{b}..{remote_sha}")
        if rc_c == 0 and cnt.isdigit() and int(cnt) >= best_behind:
            best_behind = int(cnt)
            oldest_base = b

commits = []
if oldest_base and best_behind > 0:
    rc_l, log_out, _ = git("log", "--max-count=8", "--format=%H%x1f%h%x1f%s", f"{oldest_base}..{remote_sha}")
    if rc_l == 0:
        for line in log_out.splitlines():
            parts = line.split("\x1f", 2)
            if len(parts) == 3:
                commits.append({"sha": parts[0], "short_sha": parts[1], "subject": parts[2]})
elif overall_sha != remote_sha:
    best_behind = 1
    rc_l, log_out, _ = git("log", "-n", "1", "--format=%H%x1f%h%x1f%s", remote_sha)
    if rc_l == 0 and "\x1f" in log_out:
        parts = log_out.split("\x1f", 2)
        commits.append({"sha": parts[0], "short_sha": parts[1], "subject": parts[2]})

def emit(k, v):
    print(f"{k}={shlex.quote(v)}")

emit("REMOTE_SHA", remote_sha)
emit("INSTALLED_SHA", overall_sha)
emit("OLDEST_BASE", oldest_base or overall_sha)
emit("BEHIND_COUNT", str(best_behind))
emit("COMMITS_JSON", json.dumps(commits, ensure_ascii=False))
emit("AFFECTED_JSON", json.dumps(affected))
emit("INSTALLED_MAP_JSON", json.dumps(installed_map))
emit("SCRIPTS_CHANGED", "1" if scripts_changed else "0")
PY
}

# Check whether `$BUILD_WT/target/release` already holds freshly built binaries for `$remote_sha` + required bins.
staged_matches() {
    local remote_sha=$1
    local need_csv=$2
    local marker="$BUILD_WT/target/release/.ut-staged-sha"
    local bins_file="$BUILD_WT/target/release/.ut-staged-bins"
    [ -f "$marker" ] && [ -f "$bins_file" ] || return 1
    [ "$(tr -d '[:space:]' < "$marker")" = "$remote_sha" ] || return 1
    local have_csv
    have_csv=$(tr -d '[:space:]' < "$bins_file")
    local IFS=,
    for b in $need_csv; do
        [ -n "$b" ] || continue
        case ",$have_csv," in
            *",$b,"*) [ -x "$BUILD_WT/target/release/$b" ] || return 1 ;;
            *) return 1 ;;
        esac
    done
    return 0
}

build_components() {
    local repo=$1
    local remote_sha=$2
    local bins_csv=$3

    if [ -z "$bins_csv" ]; then
        return 0
    fi
    if staged_matches "$remote_sha" "$bins_csv" && [ "$FORCE" -eq 0 ]; then
        printf '[%s] [UPDATER] reusing staged release binaries for %s (%s)\n' "$(ts)" "${remote_sha:0:8}" "$bins_csv"
        return 0
    fi

    if [ ! -d "$BUILD_WT/.git" ] && [ ! -f "$BUILD_WT/.git" ]; then
        mkdir -p "$(dirname "$BUILD_WT")"
        git -C "$repo" worktree add --detach "$BUILD_WT" "$remote_sha"
    else
        git -C "$BUILD_WT" fetch origin "$BASE_BRANCH" --quiet 2>/dev/null || true
        git -C "$BUILD_WT" checkout --detach --force "$remote_sha"
    fi

    local cargo_args=(build --release)
    local IFS=,
    for b in $bins_csv; do
        [ -n "$b" ] && cargo_args+=(--bin "$b")
    done

    printf '[%s] [UPDATER] building %s at %s\n' "$(ts)" "$bins_csv" "${remote_sha:0:8}"
    (
        cd "$BUILD_WT"
        UT_BUILD_COMMIT="$remote_sha" UT_GIT_COMMIT="$remote_sha" UT_GIT_SHA="$remote_sha" \
            "$CARGO_BIN" "${cargo_args[@]}"
    )

    mkdir -p "$BUILD_WT/target/release"
    # Merge newly built bins into staged-bins marker when sha matches.
    local prev_sha="" prev_bins=""
    [ -f "$BUILD_WT/target/release/.ut-staged-sha" ] && prev_sha=$(tr -d '[:space:]' < "$BUILD_WT/target/release/.ut-staged-sha")
    if [ "$prev_sha" = "$remote_sha" ] && [ -f "$BUILD_WT/target/release/.ut-staged-bins" ]; then
        prev_bins=$(tr -d '[:space:]' < "$BUILD_WT/target/release/.ut-staged-bins")
    fi
    local merged
    merged=$(python3 - "$prev_bins" "$bins_csv" <<'PY'
import sys
s = []
for part in sys.argv[1:]:
    for item in part.split(","):
        item = item.strip()
        if item and item not in s:
            s.append(item)
print(",".join(s))
PY
    )
    printf '%s\n' "$remote_sha" > "$BUILD_WT/target/release/.ut-staged-sha"
    printf '%s\n' "$merged" > "$BUILD_WT/target/release/.ut-staged-bins"
}

sync_installed_helper_scripts() {
    local src_root=$1
    mkdir -p "$BIN_DIR"
    if [ -f "$src_root/scripts/local-main-updater.sh" ]; then
        cp "$src_root/scripts/local-main-updater.sh" "$BIN_DIR/local-main-updater.sh"
        chmod 755 "$BIN_DIR/local-main-updater.sh"
    fi
    if [ -f "$src_root/scripts/v030-pr-autopilot.sh" ]; then
        cp "$src_root/scripts/v030-pr-autopilot.sh" "$BIN_DIR/v030-pr-autopilot.sh"
        chmod 755 "$BIN_DIR/v030-pr-autopilot.sh"
    fi
}

bump_overall_commit() {
    local remote_sha=$1
    mkdir -p "$BIN_DIR"
    printf '%s\n' "$remote_sha" > "$BIN_DIR/COMMIT"
}

json_list_to_csv() {
    python3 - "$1" <<'PY'
import json, sys
print(",".join(json.loads(sys.argv[1])))
PY
}

split_backend_and_app() {
    python3 - "$1" <<'PY'
import json, shlex, sys
items = json.loads(sys.argv[1])
backend = [x for x in items if x != "ut-app"]
has_app = "1" if "ut-app" in items else "0"
print(f"BACKEND_CSV={shlex.quote(','.join(backend))}")
print(f"BACKEND_JSON={shlex.quote(json.dumps(backend))}")
print(f"HAS_APP_PENDING={has_app}")
PY
}

run_check_only() {
    local repo=$1
    local checked_ms
    checked_ms=$(now_ms)
    local script_self
    script_self=$(updater_script_path)

    write_state \
        "branch=$BASE_BRANCH" \
        "repo_dir=$repo" \
        "updater_script=$script_self" \
        "phase=checking" \
        "error=__NULL__"

    local err_dir
    err_dir=$(dirname "$STATE_FILE")
    mkdir -p "$err_dir"
    if ! git -C "$repo" fetch origin "$BASE_BRANCH" --quiet 2>"$err_dir/local-update.fetch.err"; then
        local fetch_err
        fetch_err=$(head -n 2 "$err_dir/local-update.fetch.err" 2>/dev/null | tr '\n' ' ' | sed 's/[[:space:]]*$//')
        rm -f "$err_dir/local-update.fetch.err"
        write_state \
            "phase=failed" \
            "checked_at_ms=$checked_ms" \
            "message=拉取 origin/${BASE_BRANCH} 失败" \
            "error=${fetch_err:-git fetch failed}"
        return 1
    fi
    rm -f "$err_dir/local-update.fetch.err"

    local REMOTE_SHA="" INSTALLED_SHA="" OLDEST_BASE="" BEHIND_COUNT="0"
    local COMMITS_JSON="[]" AFFECTED_JSON="[]" INSTALLED_MAP_JSON="{}" SCRIPTS_CHANGED="0"
    eval "$(inspect_updates "$repo")"

    local active ACTIVE_RUNS_KNOWN=0
    read_active_runs
    local affected_csv
    affected_csv=$(json_list_to_csv "$AFFECTED_JSON")

    if [ "$BEHIND_COUNT" = "0" ] && [ -z "$affected_csv" ]; then
        write_state \
            "phase=up_to_date" \
            "current_sha=${INSTALLED_SHA:-$REMOTE_SHA}" \
            "remote_sha=$REMOTE_SHA" \
            "staged_sha=__NULL__" \
            "behind_count=0" \
            "commits=[]" \
            "affected_components=[]" \
            "pending_components=[]" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "active_runs=$active" \
            "active_runs_known=$ACTIVE_RUNS_KNOWN" \
            "checked_at_ms=$checked_ms" \
            "message=已是最新 (${REMOTE_SHA:0:8})" \
            "error=__NULL__"
        printf '[%s] [UPDATER] up-to-date (%s)\n' "$(ts)" "${REMOTE_SHA:0:8}"
        return 0
    fi

    # If already staged for this exact remote_sha, report `ready` (or `waiting_idle` for backend-only).
    local next_phase="available"
    local staged_val="__NULL__"
    local msg="main 有 ${BEHIND_COUNT} 个新提交 (${REMOTE_SHA:0:8})"
    if [ -n "$affected_csv" ] && staged_matches "$REMOTE_SHA" "$affected_csv"; then
        staged_val="$REMOTE_SHA"
        local BACKEND_CSV="" BACKEND_JSON="[]" HAS_APP_PENDING="0"
        eval "$(split_backend_and_app "$AFFECTED_JSON")"
        if [ "$HAS_APP_PENDING" = "1" ]; then
            next_phase="ready"
            msg="新版本 ${REMOTE_SHA:0:8} 已就绪，重启桌面端生效"
        elif [ "$ACTIVE_RUNS_KNOWN" -eq 0 ] || [ "$active" -gt 0 ]; then
            next_phase="waiting_idle"
            msg="后端更新 ${REMOTE_SHA:0:8} 已就绪，$(active_runs_message)"
        else
            next_phase="ready"
            msg="新版本 ${REMOTE_SHA:0:8} 已就绪"
        fi
    elif [ -z "$affected_csv" ]; then
        msg="main 有 ${BEHIND_COUNT} 个文档/脚本提交，无需重编二进制"
    fi

    write_state \
        "phase=$next_phase" \
        "current_sha=${OLDEST_BASE:-${INSTALLED_SHA:-none}}" \
        "remote_sha=$REMOTE_SHA" \
        "staged_sha=$staged_val" \
        "behind_count=$BEHIND_COUNT" \
        "commits=$COMMITS_JSON" \
        "affected_components=$AFFECTED_JSON" \
        "pending_components=$AFFECTED_JSON" \
        "installed_components=$INSTALLED_MAP_JSON" \
        "active_runs=$active" \
        "active_runs_known=$ACTIVE_RUNS_KNOWN" \
        "checked_at_ms=$checked_ms" \
        "message=$msg" \
        "error=__NULL__"
    printf '[%s] [UPDATER] %s (%s -> %s, affected: %s)\n' \
        "$(ts)" "$next_phase" "${OLDEST_BASE:0:8}" "${REMOTE_SHA:0:8}" "${affected_csv:-docs-only}"
    return 0
}

run_sync() {
    local repo=$1
    local checked_ms
    checked_ms=$(now_ms)
    local script_self
    script_self=$(updater_script_path)

    write_state \
        "branch=$BASE_BRANCH" \
        "repo_dir=$repo" \
        "updater_script=$script_self" \
        "phase=checking" \
        "error=__NULL__"

    local err_dir
    err_dir=$(dirname "$STATE_FILE")
    mkdir -p "$err_dir"
    if ! git -C "$repo" fetch origin "$BASE_BRANCH" --quiet 2>"$err_dir/local-update.fetch.err"; then
        local fetch_err
        fetch_err=$(head -n 2 "$err_dir/local-update.fetch.err" 2>/dev/null | tr '\n' ' ' | sed 's/[[:space:]]*$//')
        rm -f "$err_dir/local-update.fetch.err"
        write_state \
            "phase=failed" \
            "checked_at_ms=$checked_ms" \
            "message=拉取 origin/${BASE_BRANCH} 失败" \
            "error=${fetch_err:-git fetch failed}"
        return 1
    fi
    rm -f "$err_dir/local-update.fetch.err"

    local REMOTE_SHA="" INSTALLED_SHA="" OLDEST_BASE="" BEHIND_COUNT="0"
    local COMMITS_JSON="[]" AFFECTED_JSON="[]" INSTALLED_MAP_JSON="{}" SCRIPTS_CHANGED="0"
    eval "$(inspect_updates "$repo")"

    local active ACTIVE_RUNS_KNOWN=0
    read_active_runs
    local affected_csv
    affected_csv=$(json_list_to_csv "$AFFECTED_JSON")

    if [ "$BEHIND_COUNT" = "0" ] && [ -z "$affected_csv" ] && [ "$FORCE" -eq 0 ]; then
        write_state \
            "phase=up_to_date" \
            "current_sha=${INSTALLED_SHA:-$REMOTE_SHA}" \
            "remote_sha=$REMOTE_SHA" \
            "staged_sha=__NULL__" \
            "behind_count=0" \
            "commits=[]" \
            "affected_components=[]" \
            "pending_components=[]" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "active_runs=$active" \
            "active_runs_known=$ACTIVE_RUNS_KNOWN" \
            "checked_at_ms=$checked_ms" \
            "message=已是最新 (${REMOTE_SHA:0:8})" \
            "error=__NULL__"
        printf '[%s] [UPDATER] already up-to-date (%s)\n' "$(ts)" "${REMOTE_SHA:0:8}"
        return 0
    fi

    # Docs/scripts-only advance: zero rebuild and zero service restarts.
    if [ -z "$affected_csv" ] && [ "$FORCE" -eq 0 ]; then
        if [ "$SCRIPTS_CHANGED" = "1" ]; then
            if [ -d "$BUILD_WT/.git" ] || [ -f "$BUILD_WT/.git" ]; then
                git -C "$BUILD_WT" fetch origin "$BASE_BRANCH" --quiet 2>/dev/null || true
                git -C "$BUILD_WT" checkout --detach --force "$REMOTE_SHA" >/dev/null 2>&1 || true
                sync_installed_helper_scripts "$BUILD_WT"
            fi
        fi
        bump_overall_commit "$REMOTE_SHA"
        eval "$(inspect_updates "$repo")"
        write_state \
            "phase=up_to_date" \
            "current_sha=$REMOTE_SHA" \
            "remote_sha=$REMOTE_SHA" \
            "staged_sha=__NULL__" \
            "behind_count=0" \
            "commits=[]" \
            "affected_components=[]" \
            "pending_components=[]" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "active_runs=$active" \
            "active_runs_known=$ACTIVE_RUNS_KNOWN" \
            "checked_at_ms=$checked_ms" \
            "message=已同步非代码更新 (${REMOTE_SHA:0:8})" \
            "error=__NULL__"
        printf '[%s] [UPDATER] fast-forwarded non-binary commits to %s\n' "$(ts)" "${REMOTE_SHA:0:8}"
        return 0
    fi

    if [ "$FORCE" -eq 1 ] && [ -z "$affected_csv" ]; then
        affected_csv="ut-hub,ut-node,ut,ut-app"
        AFFECTED_JSON='["ut-hub","ut-node","ut","ut-app"]'
    fi

    write_state \
        "phase=building" \
        "current_sha=${OLDEST_BASE:-${INSTALLED_SHA:-none}}" \
        "remote_sha=$REMOTE_SHA" \
        "behind_count=$BEHIND_COUNT" \
        "commits=$COMMITS_JSON" \
        "affected_components=$AFFECTED_JSON" \
        "pending_components=$AFFECTED_JSON" \
        "installed_components=$INSTALLED_MAP_JSON" \
        "active_runs=$active" \
        "active_runs_known=$ACTIVE_RUNS_KNOWN" \
        "checked_at_ms=$checked_ms" \
        "message=正在后台构建 ${affected_csv} (${REMOTE_SHA:0:8})…" \
        "error=__NULL__"

    local build_err_file
        build_err_file="$(dirname "$STATE_FILE")/local-update.build.err"
    if ! build_components "$repo" "$REMOTE_SHA" "$affected_csv" 2>"$build_err_file"; then
        local berr
        berr=$(tail -n 6 "$build_err_file" 2>/dev/null | tr '\n' ' ' | cut -c1-240)
        rm -f "$build_err_file"
        write_state \
            "phase=failed" \
            "message=构建 ${REMOTE_SHA:0:8} 失败" \
            "error=${berr:-cargo build failed}"
        return 1
    fi
    rm -f "$build_err_file"

    if [ "$SCRIPTS_CHANGED" = "1" ]; then
        sync_installed_helper_scripts "$BUILD_WT"
    fi

    local BACKEND_CSV="" BACKEND_JSON="[]" HAS_APP_PENDING="0"
    eval "$(split_backend_and_app "$AFFECTED_JSON")"
    read_active_runs
    local install_script="$BUILD_WT/scripts/install-local-v030.sh"
    [ -f "$install_script" ] || install_script="$repo/scripts/install-local-v030.sh"

    local pending_json="$AFFECTED_JSON"
    local auto_installed_arg=""

    # Backend binaries hot-swap automatically when no runs are active (zero interruption to running tasks).
    if [ -n "$BACKEND_CSV" ] && [ "$ACTIVE_RUNS_KNOWN" -eq 1 ] && [ "$active" -eq 0 ]; then
        local install_args=(--target-dir "$BUILD_WT/target/release" --bin-dir "$BIN_DIR" --app-bundle "$APP_BUNDLE" --home "$UT_HOME" --sha "$REMOTE_SHA" --only "$BACKEND_CSV")
        if [ "$HAS_APP_PENDING" = "1" ]; then
            install_args+=(--no-commit-bump)
        fi
        local inst_err_file
        inst_err_file="$(dirname "$STATE_FILE")/local-update.install.err"
        if sh "$install_script" "${install_args[@]}" 2>"$inst_err_file"; then
            rm -f "$inst_err_file"
            auto_installed_arg="auto_installed_sha=$REMOTE_SHA"
            if [ "$HAS_APP_PENDING" = "1" ]; then
                pending_json='["ut-app"]'
            else
                pending_json='[]'
            fi
        else
            local ierr
            ierr=$(tail -n 4 "$inst_err_file" 2>/dev/null | tr '\n' ' ' | cut -c1-240)
            rm -f "$inst_err_file"
            write_state \
                "phase=failed" \
                "staged_sha=$REMOTE_SHA" \
                "message=后端安装失败，已自动回滚" \
                "error=${ierr:-install-local-v030 failed}"
            return 1
        fi
    fi

    # Refresh installed map after any backend hot-swap.
    local _cur_remote="$REMOTE_SHA"
    eval "$(inspect_updates "$repo")"
    REMOTE_SHA="$_cur_remote"
    read_active_runs

    if [ "$pending_json" = "[]" ]; then
        bump_overall_commit "$REMOTE_SHA"
        eval "$(inspect_updates "$repo")"
        local extra=()
        [ -n "$auto_installed_arg" ] && extra+=("$auto_installed_arg")
        write_state \
            "phase=up_to_date" \
            "current_sha=$REMOTE_SHA" \
            "remote_sha=$REMOTE_SHA" \
            "staged_sha=__NULL__" \
            "behind_count=0" \
            "commits=[]" \
            "affected_components=[]" \
            "pending_components=[]" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "active_runs=$active" \
            "active_runs_known=$ACTIVE_RUNS_KNOWN" \
            "checked_at_ms=$checked_ms" \
            "message=后端已自动更新至 ${REMOTE_SHA:0:8}" \
            "error=__NULL__" \
            ${extra[@]+"${extra[@]}"}
        printf '[%s] [UPDATER] backend auto-updated to %s\n' "$(ts)" "${REMOTE_SHA:0:8}"
        return 0
    fi

    if [ "$HAS_APP_PENDING" = "1" ]; then
        local msg="新版本 ${REMOTE_SHA:0:8} 已就绪，点击「重启更新」生效"
        if [ -n "$BACKEND_CSV" ] && { [ "$ACTIVE_RUNS_KNOWN" -eq 0 ] || [ "$active" -gt 0 ]; }; then
            msg="新版本 ${REMOTE_SHA:0:8} 已就绪（含后端，$(active_runs_message)）"
        fi
        local extra=()
        [ -n "$auto_installed_arg" ] && extra+=("$auto_installed_arg")
        write_state \
            "phase=ready" \
            "current_sha=${OLDEST_BASE:-${INSTALLED_SHA:-none}}" \
            "remote_sha=$REMOTE_SHA" \
            "staged_sha=$REMOTE_SHA" \
            "behind_count=$BEHIND_COUNT" \
            "commits=$COMMITS_JSON" \
            "affected_components=$AFFECTED_JSON" \
            "pending_components=$pending_json" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "active_runs=$active" \
            "active_runs_known=$ACTIVE_RUNS_KNOWN" \
            "checked_at_ms=$checked_ms" \
            "message=$msg" \
            "error=__NULL__" \
            ${extra[@]+"${extra[@]}"}
        printf '[%s] [UPDATER] staged & ready for restart: %s (pending: %s)\n' "$(ts)" "${REMOTE_SHA:0:8}" "$pending_json"
        return 0
    fi

    # Backend-only changes built, waiting for active runs to finish.
    write_state \
        "phase=waiting_idle" \
        "current_sha=${OLDEST_BASE:-${INSTALLED_SHA:-none}}" \
        "remote_sha=$REMOTE_SHA" \
        "staged_sha=$REMOTE_SHA" \
        "behind_count=$BEHIND_COUNT" \
        "commits=$COMMITS_JSON" \
        "affected_components=$AFFECTED_JSON" \
        "pending_components=$pending_json" \
        "installed_components=$INSTALLED_MAP_JSON" \
        "active_runs=$active" \
        "checked_at_ms=$checked_ms" \
        "active_runs_known=$ACTIVE_RUNS_KNOWN" \
        "message=后端更新 ${REMOTE_SHA:0:8} 已就绪，$(active_runs_message)" \
        "error=__NULL__"
    printf '[%s] [UPDATER] backend staged, waiting for %s active run(s)\n' "$(ts)" "$active"
    return 0
}

run_apply() {
    local repo=$1
    local checked_ms
    checked_ms=$(now_ms)
    local script_self
    script_self=$(updater_script_path)

    git -C "$repo" fetch origin "$BASE_BRANCH" --quiet 2>/dev/null || true

    local REMOTE_SHA="" INSTALLED_SHA="" OLDEST_BASE="" BEHIND_COUNT="0"
    local COMMITS_JSON="[]" AFFECTED_JSON="[]" INSTALLED_MAP_JSON="{}" SCRIPTS_CHANGED="0"
    eval "$(inspect_updates "$repo")"

    local affected_csv
    affected_csv=$(json_list_to_csv "$AFFECTED_JSON")

    # If user explicitly clicked apply when everything is already installed on disk (e.g. running app
    # lags on-disk UnTread.app), still restart UnTread.app cleanly!
    if [ -z "$affected_csv" ] && [ "$BEHIND_COUNT" = "0" ] && [ "$FORCE" -eq 0 ]; then
        if [ -d "$APP_BUNDLE" ]; then
            write_state "phase=applying" "message=正在重启 UnTread…" "error=__NULL__"
            printf '[%s] [UPDATER] restarting UnTread.app (already installed at %s)\n' "$(ts)" "${REMOTE_SHA:0:8}"
            restart_app_bundle
        fi
        write_state \
            "phase=up_to_date" \
            "current_sha=${INSTALLED_SHA:-$REMOTE_SHA}" \
            "remote_sha=$REMOTE_SHA" \
            "staged_sha=__NULL__" \
            "behind_count=0" \
            "commits=[]" \
            "affected_components=[]" \
            "pending_components=[]" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "checked_at_ms=$checked_ms" \
            "message=已是最新 (${REMOTE_SHA:0:8})" \
            "error=__NULL__"
        return 0
    fi

    if [ -z "$affected_csv" ] && [ "$FORCE" -eq 0 ]; then
        bump_overall_commit "$REMOTE_SHA"
        eval "$(inspect_updates "$repo")"
        write_state \
            "phase=up_to_date" \
            "current_sha=$REMOTE_SHA" \
            "remote_sha=$REMOTE_SHA" \
            "staged_sha=__NULL__" \
            "behind_count=0" \
            "commits=[]" \
            "affected_components=[]" \
            "pending_components=[]" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "checked_at_ms=$checked_ms" \
            "message=已同步最新提交 (${REMOTE_SHA:0:8})" \
            "error=__NULL__"
        return 0
    fi

    local BACKEND_CSV="" BACKEND_JSON="[]" HAS_APP_PENDING="0"
    eval "$(split_backend_and_app "$AFFECTED_JSON")"

    local active ACTIVE_RUNS_KNOWN=0
    read_active_runs
    local to_apply_csv="$affected_csv"
    local deferred_backend_json="[]"

    if [ "$APP_ONLY" -eq 1 ]; then
        to_apply_csv="ut-app"
        deferred_backend_json="$BACKEND_JSON"
    elif [ -n "$BACKEND_CSV" ] && { [ "$ACTIVE_RUNS_KNOWN" -eq 0 ] || { [ "$active" -gt 0 ] && [ "$FORCE" -eq 0 ]; }; }; then
        if [ "$HAS_APP_PENDING" = "1" ]; then
            to_apply_csv="ut-app"
            deferred_backend_json="$BACKEND_JSON"
        else
            write_state \
                "phase=waiting_idle" \
                "active_runs=$active" \
                "active_runs_known=$ACTIVE_RUNS_KNOWN" \
                "message=$(active_runs_message)，请等待空闲或修复状态查询后再更新" \
                "error=__NULL__"
            return 0
        fi
    fi

    # Ensure required binaries are built before swapping.
    if ! staged_matches "$REMOTE_SHA" "$to_apply_csv"; then
        write_state \
            "branch=$BASE_BRANCH" \
            "repo_dir=$repo" \
            "updater_script=$script_self" \
            "phase=building" \
            "current_sha=${OLDEST_BASE:-${INSTALLED_SHA:-none}}" \
            "remote_sha=$REMOTE_SHA" \
            "behind_count=$BEHIND_COUNT" \
            "commits=$COMMITS_JSON" \
            "affected_components=$AFFECTED_JSON" \
            "pending_components=$AFFECTED_JSON" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "active_runs=$active" \
            "active_runs_known=$ACTIVE_RUNS_KNOWN" \
            "checked_at_ms=$checked_ms" \
            "message=正在构建 ${to_apply_csv} (${REMOTE_SHA:0:8})…" \
            "error=__NULL__"
        local build_err_file
        build_err_file="$(dirname "$STATE_FILE")/local-update.build.err"
        if ! build_components "$repo" "$REMOTE_SHA" "$to_apply_csv" 2>"$build_err_file"; then
            local berr
            berr=$(tail -n 6 "$build_err_file" 2>/dev/null | tr '\n' ' ' | cut -c1-240)
            rm -f "$build_err_file"
            write_state \
                "phase=failed" \
                "message=构建 ${REMOTE_SHA:0:8} 失败" \
                "error=${berr:-cargo build failed}"
            return 1
        fi
        rm -f "$build_err_file"
    fi

    write_state \
        "phase=applying" \
        "message=正在应用更新 (${to_apply_csv}) 并重启…" \
        "error=__NULL__"

    local install_script="$BUILD_WT/scripts/install-local-v030.sh"
    [ -f "$install_script" ] || install_script="$repo/scripts/install-local-v030.sh"
    local install_args=(--target-dir "$BUILD_WT/target/release" --bin-dir "$BIN_DIR" --app-bundle "$APP_BUNDLE" --home "$UT_HOME" --sha "$REMOTE_SHA" --only "$to_apply_csv")
    case ",$to_apply_csv," in
        *",ut-app,"*) install_args+=(--restart-app) ;;
    esac
    if [ "$deferred_backend_json" != "[]" ]; then
        install_args+=(--no-commit-bump)
    fi

    local inst_err_file
        inst_err_file="$(dirname "$STATE_FILE")/local-update.install.err"
    if ! sh "$install_script" "${install_args[@]}" 2>"$inst_err_file"; then
        local ierr
        ierr=$(tail -n 4 "$inst_err_file" 2>/dev/null | tr '\n' ' ' | cut -c1-240)
        rm -f "$inst_err_file"
        write_state \
            "phase=failed" \
            "message=应用更新失败，已自动回滚" \
            "error=${ierr:-install-local-v030 failed}"
        return 1
    fi
    rm -f "$inst_err_file"

    if [ "$SCRIPTS_CHANGED" = "1" ] && [ -d "$BUILD_WT" ]; then
        sync_installed_helper_scripts "$BUILD_WT"
    fi

    if [ "$deferred_backend_json" = "[]" ]; then
        bump_overall_commit "$REMOTE_SHA"
        eval "$(inspect_updates "$repo")"
        write_state \
            "phase=up_to_date" \
            "current_sha=$REMOTE_SHA" \
            "remote_sha=$REMOTE_SHA" \
            "staged_sha=__NULL__" \
            "behind_count=0" \
            "commits=[]" \
            "affected_components=[]" \
            "pending_components=[]" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "active_runs=$active" \
            "active_runs_known=$ACTIVE_RUNS_KNOWN" \
            "checked_at_ms=$checked_ms" \
            "message=已更新至 ${REMOTE_SHA:0:8}" \
            "error=__NULL__"
        printf '[%s] [UPDATER] applied %s (%s)\n' "$(ts)" "${REMOTE_SHA:0:8}" "$to_apply_csv"
    else
        eval "$(inspect_updates "$repo")"
        read_active_runs
        write_state \
            "phase=waiting_idle" \
            "current_sha=${OLDEST_BASE:-${INSTALLED_SHA:-none}}" \
            "remote_sha=$REMOTE_SHA" \
            "staged_sha=$REMOTE_SHA" \
            "behind_count=$BEHIND_COUNT" \
            "commits=$COMMITS_JSON" \
            "affected_components=$deferred_backend_json" \
            "pending_components=$deferred_backend_json" \
            "installed_components=$INSTALLED_MAP_JSON" \
            "active_runs=$active" \
            "active_runs_known=$ACTIVE_RUNS_KNOWN" \
            "checked_at_ms=$checked_ms" \
            "message=桌面端已更新；后端等待 $(active_runs_message) 后自动应用" \
            "error=__NULL__"
        printf '[%s] [UPDATER] applied app %s; backend deferred (%s active)\n' "$(ts)" "${REMOTE_SHA:0:8}" "$active"
    fi
    return 0
}

run_status() {
    if [ ! -f "$STATE_FILE" ]; then
        printf 'local-update: not configured (%s missing)\n' "$STATE_FILE"
        return 0
    fi
    python3 - "$STATE_FILE" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
phase = d.get("phase", "unknown")
cur = (d.get("current_sha") or "?")[:8]
rem = (d.get("remote_sha") or "?")[:8]
behind = d.get("behind_count", 0)
msg = d.get("message") or ""
pending = ", ".join(d.get("pending_components") or []) or "none"
print(f"phase    {phase}")
print(f"branch   {d.get('branch', 'main')}")
print(f"current  {cur}")
print(f"remote   {rem} (behind {behind})")
print(f"pending  {pending}")
if msg:
    print(f"status   {msg}")
if d.get("error"):
    print(f"error    {d['error']}")
for c in (d.get("commits") or [])[:5]:
    print(f"  - {c.get('short_sha', '')} {c.get('subject', '')}")
PY
}

run_install_launchagent() {
    local repo
    repo=$(resolve_repo_dir) || { printf 'error: --repo DIR is required when installing LaunchAgent\n' >&2; exit 2; }
    mkdir -p "$(dirname "$LAUNCH_AGENT_PLIST")" "$(dirname "$LOG_FILE")" "$BIN_DIR" "$(dirname "$STATE_FILE")"
    local installed_script="$BIN_DIR/local-main-updater.sh"
    cp "$0" "$installed_script"
    chmod 755 "$installed_script"
    if [ -f "$repo/scripts/v030-pr-autopilot.sh" ]; then
        cp "$repo/scripts/v030-pr-autopilot.sh" "$BIN_DIR/v030-pr-autopilot.sh"
        chmod 755 "$BIN_DIR/v030-pr-autopilot.sh"
    fi

    cat > "$LAUNCH_AGENT_PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>${LAUNCH_AGENT_LABEL}</string>
  <key>ProgramArguments</key><array>
    <string>/bin/bash</string>
    <string>${installed_script}</string>
    <string>--tick</string>
    <string>--repo</string>
    <string>${repo}</string>
  </array>
  <key>EnvironmentVariables</key><dict>
    <key>PATH</key><string>${HOME}/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    <key>UT_HOME</key><string>${UT_HOME}</string>
    <key>UT_BIN_DIR</key><string>${BIN_DIR}</string>
    <key>UT_APP_BUNDLE</key><string>${APP_BUNDLE}</string>
  </dict>
  <key>WorkingDirectory</key><string>${repo}</string>
  <key>StartInterval</key><integer>${LAUNCH_INTERVAL}</integer>
  <key>RunAtLoad</key><true/>
  <key>StandardOutPath</key><string>${LOG_FILE}</string>
  <key>StandardErrorPath</key><string>${LOG_FILE}</string>
</dict></plist>
EOF

    # Seed state file with repo_dir + updater_script so `ut-app` immediately discovers local update capability.
    write_state \
        "branch=$BASE_BRANCH" \
        "repo_dir=$repo" \
        "updater_script=$installed_script"

    local uid
    uid=$(id -u)
    launchctl bootout "gui/${uid}/${LAUNCH_AGENT_LABEL}" 2>/dev/null || true
    launchctl bootstrap "gui/${uid}" "$LAUNCH_AGENT_PLIST"
    printf 'installed LaunchAgent %s (interval=%ss, repo=%s, log=%s)\n' \
        "$LAUNCH_AGENT_LABEL" "$LAUNCH_INTERVAL" "$repo" "$LOG_FILE"
}

run_uninstall_launchagent() {
    local uid
    uid=$(id -u)
    launchctl bootout "gui/${uid}/${LAUNCH_AGENT_LABEL}" 2>/dev/null || true
    rm -f "$LAUNCH_AGENT_PLIST"
    printf 'removed LaunchAgent %s\n' "$LAUNCH_AGENT_LABEL"
}

case "$MODE" in
    status)
        run_status
        ;;
    install-launchagent)
        run_install_launchagent
        ;;
    uninstall-launchagent)
        run_uninstall_launchagent
        ;;
    check)
        REPO=$(resolve_repo_dir) || { printf 'error: cannot resolve git repo dir\n' >&2; exit 2; }
        acquire_lock_wait 15 || exit 0
        run_check_only "$REPO"
        ;;
    sync)
        REPO=$(resolve_repo_dir) || { printf 'error: cannot resolve git repo dir\n' >&2; exit 2; }
        acquire_lock_wait 15 || exit 0
        run_sync "$REPO"
        ;;
    apply)
        REPO=$(resolve_repo_dir) || { printf 'error: cannot resolve git repo dir\n' >&2; exit 2; }
        acquire_lock_wait 15 || exit 0
        run_apply "$REPO"
        ;;
    tick)
        REPO=$(resolve_repo_dir) || { printf 'error: cannot resolve git repo dir\n' >&2; exit 2; }
        PREF_MODE=$(read_update_mode)
        if [ "$PREF_MODE" = "off" ] && [ "$FORCE" -eq 0 ]; then
            exit 0
        fi
        acquire_lock || exit 0
        if [ "$PREF_MODE" = "notify_only" ]; then
            run_check_only "$REPO"
        else
            run_sync "$REPO"
        fi
        ;;
esac
