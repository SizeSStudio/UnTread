#!/bin/bash
# Fails if a tracked file looks like it carries instance data or a credential. Runs in CI on every PR.
# The repo is public: IDs, hostnames, keys and personal data belong in /srv/sbot/config and secrets.env on the server.
#   bash scripts/leak-guard.sh
#   bash scripts/leak-guard.sh --dir <build output>   same rules over every file in a directory (the clients job runs
#                                                     it on the web export); no email rule there, since minified code
#                                                     is full of strings shaped like one
#   bash scripts/leak-guard.sh --range <base>..<head>  scan added lines in every commit in the range
set -uo pipefail
dir=""
range=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dir)
      if [ "$#" -lt 2 ]; then
        echo "leak-guard: --dir needs a path" >&2
        exit 2
      fi
      if ! dir=$(cd "$2" 2>/dev/null && pwd); then
        echo "leak-guard: cannot access directory" >&2
        exit 2
      fi
      shift 2
      ;;
    --range)
      if [ "$#" -lt 2 ]; then
        echo "leak-guard: --range needs base..head" >&2
        exit 2
      fi
      range=$2
      shift 2
      ;;
    --help|-h)
      echo "usage: $0 [--dir PATH | --range BASE..HEAD]"
      exit 0
      ;;
    *)
      echo "leak-guard: unknown argument: $1" >&2
      exit 2
      ;;
  esac
done
if [ -n "$dir" ] && [ -n "$range" ]; then
  echo "leak-guard: --dir and --range cannot be combined" >&2
  exit 2
fi
cd "$(dirname "$0")/.."
pat='ou_[0-9a-f]{20,}|oc_[0-9a-f]{20,}|om_[0-9a-f]{20,}|on_[0-9a-f]{20,}|cli_[0-9a-f]{12,}'      # Feishu ids
pat+='|[a-z0-9-]+\.[a-z0-9-]+\.ts\.net'                                                        # tailnet hostnames
pat+='|-----BEGIN [A-Z ]*PRIVATE KEY'
pat+='|sk-ant-[A-Za-z0-9_-]{10,}|sk-[A-Za-z0-9]{32,}'                                          # model API keys
pat+='|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}'                               # GitHub tokens
pat+='|AKIA[0-9A-Z]{16}'
pat+='|bot_[0-9A-Fa-f]{8,}'                                                                      # bot ids
allow='noreply@anthropic\.com|sbot@localhost|ut@localhost|@[a-z-]+/|git@github\.com'
hits=""
file_count=0
tmp_root=""
cleanup() {
  if [ -n "$tmp_root" ]; then
    rm -rf "$tmp_root"
  fi
}
trap cleanup EXIT

redact_text() {
  printf '%s' "$1" | sed -E "s/($pat)/[REDACTED]/g"
}

format_hits() {
  while IFS= read -r raw; do
    [ -n "$raw" ] || continue
    location=$(printf '%s\n' "$raw" | sed -E 's/^(.*):([0-9]+):.*$/\1:\2/')
    printf '%s: [redacted]\n' "$(redact_text "$location")"
  done <<EOF
$1
EOF
}

scan_range() {
  range_value=$1
  case "$range_value" in
    *..*) ;;
    *)
      echo "leak-guard: invalid commit range" >&2
      exit 2
      ;;
  esac
  base=${range_value%%..*}
  head=${range_value#*..}
  if [ -z "$base" ] || [ -z "$head" ]; then
    echo "leak-guard: invalid commit range" >&2
    exit 2
  fi
  if ! git rev-parse --verify "${base}^{commit}" >/dev/null 2>&1; then
    echo "leak-guard: invalid base commit" >&2
    exit 2
  fi
  if ! git rev-parse --verify "${head}^{commit}" >/dev/null 2>&1; then
    echo "leak-guard: invalid head commit" >&2
    exit 2
  fi
  if ! commits=$(git rev-list --reverse "$range_value" 2>/dev/null); then
    echo "leak-guard: invalid commit range" >&2
    exit 2
  fi
  if ! tmp_root=$(mktemp -d); then
    echo "leak-guard: cannot create temporary directory" >&2
    exit 2
  fi
  commit_count=0
  if [ -n "$commits" ]; then
    while IFS= read -r commit; do
      [ -n "$commit" ] || continue
      commit_count=$((commit_count + 1))
      diff_file="$tmp_root/diff"
      additions_file="$tmp_root/additions"
      files_file="$tmp_root/files"
      if ! git diff-tree -r -m --root --no-commit-id --unified=0 --no-ext-diff --no-renames \
          --diff-filter=AM "$commit" -- > "$diff_file"; then
        echo "leak-guard: failed to inspect commit" >&2
        exit 2
      fi
      awk -v files_file="$files_file" '
        # Only a header before the first hunk names the file; an added line may itself start with "++ ".
        /^diff --git / { header = 1; file = ""; next }
        /^@@ / { header = 0; next }
        header && substr($0, 1, 4) == "+++ " { file = substr($0, 7); next }
        !header && substr($0, 1, 1) == "+" && file != "" {
          print file > files_file
          print substr($0, 2)
        }
      ' "$diff_file" > "$additions_file"
      # Commit messages are published too. Trailers carry co-author addresses by design.
      if ! git log -1 --format=%B "$commit" > "$tmp_root/message"; then
        echo "leak-guard: failed to read commit message" >&2
        exit 2
      fi
      [ -s "$additions_file" ] || : > "$files_file"
      while IFS= read -r message_line; do
        case "$message_line" in
          [Cc]o-[Aa]uthored-[Bb]y:*|[Ss]igned-[Oo]ff-[Bb]y:*) continue ;;
        esac
        printf '%s\n' "$message_line" >> "$additions_file"
        printf '%s\n' "(commit message)" >> "$files_file"
      done < "$tmp_root/message"
      if [ ! -s "$additions_file" ]; then
        continue
      fi
      out=$(grep -naEo "$pat" "$additions_file")
      rc=$?
      if [ "$rc" -ge 2 ]; then
        echo "leak-guard: grep failed scanning commit" >&2
        exit "$rc"
      fi
      if [ "$rc" -eq 0 ] && [ -n "$out" ]; then
        while IFS= read -r match; do
          [ -n "$match" ] || continue
          line=${match%%:*}
          matched=${match#*:}
          file=$(sed -n "${line}p" "$files_file")
          raw="$file:$line:$matched"
          if printf '%s\n' "$raw" | grep -qE "$allow"; then
            continue
          else
            allow_rc=$?
            if [ "$allow_rc" -ne 1 ]; then
              echo "leak-guard: allowlist filter failed" >&2
              exit 2
            fi
          fi
          [ "$file" = "scripts/leak-guard.sh" ] && continue
          safe_file=$(redact_text "$file")
          range_hits="${range_hits}${range_hits:+$'\n'}commit $commit file $safe_file (added line $line): [redacted]"
        done <<EOF
$out
EOF
      fi
    done <<EOF
$commits
EOF
  fi
  if [ -n "$range_hits" ]; then
    echo "leak-guard: these look like instance data or credentials in added lines:" >&2
    printf '%s\n' "$range_hits" >&2
    exit 1
  fi
  echo "leak-guard: clean (range, $commit_count commits)"
  exit 0
}

if [ -n "$dir" ]; then
  if ! raw_count=$(find "$dir" -type f -print0 | tr -dc '\0' | wc -c); then
    echo "leak-guard: failed to enumerate files in $dir" >&2
    exit 2
  fi
  file_count=$(printf '%s' "$raw_count" | tr -d '[:space:]')
  if [ "${file_count:-0}" -le 0 ]; then
    echo "leak-guard: 0 files scanned in $dir" >&2
    exit 2
  fi
  grep_out=$(grep -rnIEo "$pat" "$dir")
  rc=$?
  if [ "$rc" -ge 2 ]; then
    echo "leak-guard: grep failed scanning $dir (exit $rc)" >&2
    exit "$rc"
  fi
  if [ "$rc" -eq 0 ] && [ -n "$grep_out" ]; then
    hits=$(printf '%s\n' "$grep_out" | cut -c1-200)
  fi
  if [ -n "$hits" ]; then
    echo "leak-guard: these look like instance data or credentials; move them to config/secrets on the server:" >&2
    format_hits "$hits" >&2
    exit 1
  fi
  echo "leak-guard: clean${dir:+ ($dir)} ($file_count files)"
  exit 0
elif [ -n "$range" ]; then
  pat+='|[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}'                                       # email addresses
  range_hits=""
  scan_range "$range"
else
  pat+='|[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}'                                       # email addresses
  if ! tmp_root=$(mktemp -d); then
    echo "leak-guard: cannot create temporary directory" >&2
    exit 2
  fi
  tmp_list="$tmp_root/files"
  if ! git ls-files -z > "$tmp_list"; then
    echo "leak-guard: git ls-files failed" >&2
    exit 2
  fi
  batch=()
  run_grep_batch() {
    [ "${#batch[@]}" -eq 0 ] && return 0
    local out rc
    out=$(grep -nIEo "$pat" -- "${batch[@]}")
    rc=$?
    if [ "$rc" -ge 2 ]; then
      echo "leak-guard: grep failed (exit $rc)" >&2
      exit "$rc"
    fi
    if [ "$rc" -eq 0 ] && [ -n "$out" ]; then
      hits+="${hits:+$'\n'}${out}"
    fi
    batch=()
  }
  while IFS= read -r -d '' f; do
    [ "$f" = "scripts/leak-guard.sh" ] && continue
    [ -f "$f" ] || continue
    file_count=$((file_count + 1))
    batch+=("$f")
    if [ "${#batch[@]}" -ge 500 ]; then
      run_grep_batch
    fi
  done < "$tmp_list"
  run_grep_batch
  if [ "$file_count" -le 0 ]; then
    echo "leak-guard: 0 tracked files scanned" >&2
    exit 2
  fi
  if [ -n "$hits" ]; then
    filtered=$(printf '%s\n' "$hits" | grep -vE "$allow")
    rc=$?
    if [ "$rc" -ge 2 ]; then
      echo "leak-guard: allowlist filter failed (exit $rc)" >&2
      exit "$rc"
    fi
    hits="$filtered"
  fi
fi
if [ -n "$hits" ]; then
  echo "leak-guard: these look like instance data or credentials; move them to config/secrets on the server:" >&2
  format_hits "$hits" >&2
  exit 1
fi
echo "leak-guard: clean${dir:+ ($dir)} ($file_count files)"
