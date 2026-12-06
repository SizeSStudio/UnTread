#!/bin/bash
# Fails if a tracked file looks like it carries instance data or a credential. Runs in CI on every PR.
# The repo is public: IDs, hostnames, keys and personal data belong in /srv/sbot/config and secrets.env on the server.
#   bash scripts/leak-guard.sh
#   bash scripts/leak-guard.sh --dir <build output>   same rules over every file in a directory (the clients job runs
#                                                     it on the web export); no email rule there, since minified code
#                                                     is full of strings shaped like one
set -uo pipefail
dir=""
if [ "${1:-}" = "--dir" ]; then dir=$(cd "${2:?--dir needs a path}" && pwd) || exit 2; fi
cd "$(dirname "$0")/.."
pat='ou_[0-9a-f]{20,}|oc_[0-9a-f]{20,}|om_[0-9a-f]{20,}|on_[0-9a-f]{20,}|cli_[0-9a-f]{12,}'      # Feishu ids
pat+='|[a-z0-9-]+\.[a-z0-9-]+\.ts\.net'                                                        # tailnet hostnames
pat+='|-----BEGIN [A-Z ]*PRIVATE KEY'
pat+='|sk-ant-[A-Za-z0-9_-]{10,}|sk-[A-Za-z0-9]{32,}'                                          # model API keys
pat+='|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}'                               # GitHub tokens
pat+='|AKIA[0-9A-Z]{16}'
allow='noreply@anthropic\.com|sbot@localhost|ut@localhost|@[a-z-]+/|git@github\.com'
hits=""
file_count=0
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
else
  pat+='|[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}'                                       # email addresses
  tmp_list=$(mktemp) || exit 2
  trap 'rm -f "$tmp_list"' EXIT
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
  echo "$hits" >&2
  exit 1
fi
echo "leak-guard: clean${dir:+ ($dir)} ($file_count files)"
