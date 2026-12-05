#!/usr/bin/env bash
# Run the phone's Maestro suite (flows/E7-1…E7-10) against a fresh test bench: the real relay + hub with fictional data
# on a throwaway home (hub.ts), on an emulator or device that adb can see, with the app already installed.
#
#   bash clients/app/e2e/run.sh [extra maestro args, e.g. --test-output-dir out]
#
# Needs: adb (ANDROID_HOME or PATH), maestro (~/.maestro/bin or PATH), node >= 24, a Java for maestro (JAVA_HOME).
# A debug build has no JS bundle inside: start Metro first (cd clients/app && npx expo start --port 8081); this script
# maps the device's 8081 to it. A release build needs nothing else.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
ctl_port="${UT_E2E_CTL_PORT:-7851}"
adb="${ADB:-${ANDROID_HOME:+$ANDROID_HOME/platform-tools/}adb}"
maestro="$(command -v maestro || echo "$HOME/.maestro/bin/maestro")"
export MAESTRO_CLI_NO_ANALYTICS=1 MAESTRO_CLI_ANALYSIS_NOTIFICATION_DISABLED=true

"$adb" get-state >/dev/null 2>&1 || { echo "run.sh: no device or emulator connected (adb get-state)" >&2; exit 1; }
[ -x "$maestro" ] || { echo "run.sh: maestro not found (curl -Ls https://get.maestro.mobile.dev | bash)" >&2; exit 1; }
"$adb" reverse tcp:8081 tcp:8081 >/dev/null

log="$(mktemp -t ut-e2e-bench.XXXXXX)"
node "$here/hub.ts" --ctl "$ctl_port" >"$log" 2>&1 &
bench=$!
trap 'kill "$bench" 2>/dev/null || true; wait "$bench" 2>/dev/null || true; rm -f "$log"' EXIT

link=""
for _ in $(seq 1 120); do
  kill -0 "$bench" 2>/dev/null || { echo "run.sh: the bench exited:" >&2; cat "$log" >&2; exit 1; }
  link="$(node -e 'for (const l of require("fs").readFileSync(process.argv[1], "utf8").split("\n")) { try { const v = JSON.parse(l); if (v.ready) { console.log(v.link); break } } catch {} }' "$log")"
  [ -n "$link" ] && break
  sleep 0.5
done
[ -n "$link" ] || { echo "run.sh: the bench was not ready in 60 s:" >&2; cat "$log" >&2; exit 1; }

"$maestro" test "$here/flows" -e "LINK=$link" -e "CTL=http://127.0.0.1:$ctl_port" "$@"
