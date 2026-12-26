#!/usr/bin/env bash
# Hermetic tests for scripts/install-local-ut.sh: fake launchctl/codesign, temp LaunchAgents dir.
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_DIR=$(cd "$SCRIPT_DIR/../.." && pwd)
INSTALL="$REPO_DIR/scripts/install-local-ut.sh"
bash -n "$INSTALL"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/stub" "$TMP/agents" "$TMP/bin"
CALLS="$TMP/calls.log"

cat > "$TMP/stub/launchctl" <<EOF
#!/usr/bin/env bash
echo "\$*" >> "$CALLS"
case "\$1" in
  print) exit 0 ;;                       # no pid line: job idle
  list) cat "$TMP/list.txt" 2>/dev/null; exit 0 ;;
  *) exit 0 ;;
esac
EOF
printf '#!/usr/bin/env bash\nexit 0\n' > "$TMP/stub/codesign"
chmod +x "$TMP/stub/launchctl" "$TMP/stub/codesign"

DEST="$TMP/bin/ut"
plist() { # label, program
  cat > "$TMP/agents/$1.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>$1</string>
<key>ProgramArguments</key><array><string>$2</string><string>kb</string></array>
</dict></plist>
EOF
}
plist com.example.kb.uses-ut "$DEST"
plist com.example.kb.python /usr/bin/python3
# Names ut only in its environment: launchd never execs ut for it, so it must not be bounced.
cat > "$TMP/agents/com.example.kb.env-only.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>com.example.kb.env-only</string>
<key>ProgramArguments</key><array><string>/usr/bin/python3</string><string>run.py</string></array>
<key>EnvironmentVariables</key><dict><key>UT_BIN</key><string>$DEST</string></dict>
</dict></plist>
EOF

mkbin() { printf '#!/usr/bin/env bash\necho "ut %s"\n' "$1" > "$TMP/$1"; chmod +x "$TMP/$1"; }
mkbin v1; mkbin v2; mkbin broken
printf '#!/usr/bin/env bash\nexit 1\n' > "$TMP/broken"

export LAUNCHCTL="$TMP/stub/launchctl" CODESIGN="$TMP/stub/codesign" LAUNCH_AGENTS_DIR="$TMP/agents" \
  UT_INSTALL_UID=501 UT_INSTALL_WAIT_SECS=0 UT_INSTALL_SETTLE_SECS=0

fail() { echo "FAIL: $*" >&2; exit 1; }

# 1. Install v1, then v2: binary replaced, backup kept, only the agent naming DEST is reloaded.
bash "$INSTALL" --bin "$TMP/v1" --dest "$DEST" >/dev/null
: > "$CALLS"
bash "$INSTALL" --bin "$TMP/v2" --dest "$DEST" >/dev/null
[ "$("$DEST")" = "ut v2" ] || fail "dest not replaced"
ls "$DEST".bak-* >/dev/null 2>&1 || fail "no backup"
grep -q "bootout gui/501/com.example.kb.uses-ut" "$CALLS" || fail "no bootout"
grep -q "bootstrap gui/501 $TMP/agents/com.example.kb.uses-ut.plist" "$CALLS" || fail "no bootstrap"
grep -q "com.example.kb.python" "$CALLS" && fail "reloaded an agent that does not use ut"
grep -q "com.example.kb.env-only" "$CALLS" && fail "reloaded an agent that only names ut in env"

# 2. A binary whose --version fails is never installed.
if bash "$INSTALL" --bin "$TMP/broken" --dest "$DEST" >/dev/null 2>&1; then fail "broken binary installed"; fi
[ "$("$DEST")" = "ut v2" ] || fail "broken install touched dest"

# 3. Still exit 78 after reload -> non-zero exit so callers notice.
printf -- '-\t78\tcom.example.kb.uses-ut\n' > "$TMP/list.txt"
if bash "$INSTALL" --reload-only --dest "$DEST" >/dev/null 2>&1; then fail "exit 78 not reported"; fi
rm -f "$TMP/list.txt"

# 4. Rollback restores the newest backup (v1).
bash "$INSTALL" --rollback --dest "$DEST" >/dev/null
[ "$("$DEST")" = "ut v1" ] || fail "rollback did not restore v1"

# 5. Dry run changes nothing.
before=$(cksum < "$DEST")
bash "$INSTALL" --bin "$TMP/v2" --dest "$DEST" --dry-run >/dev/null
[ "$(cksum < "$DEST")" = "$before" ] || fail "dry-run modified dest"

echo "install-local-ut tests: ok"
