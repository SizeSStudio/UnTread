# Installing UnTread — Agent-Executable Runbook

> **Notice (v0.30 Rust Mainline):** The legacy Node/TypeScript runtime (`hub/`, `node/`, `relay/`, `clients/`, `deploy/hub/`, `scripts/install-mac-services.sh`) was retired and removed in Wave 2B (archived at tag `archive/ts-final-20261221` and branch `docs/ts-freeze`). For current v0.30 Rust server and local macOS/Android installation, use [`deploy/v030/README.md`](deploy/v030/README.md), [`scripts/install-local-v030.sh`](scripts/install-local-v030.sh), and [`scripts/build-android-v030.sh`](scripts/build-android-v030.sh).

> **Instructions for AI Agents** (Antigravity, Claude Code, Codex, Cursor, OpenCode, etc.):
>
> 1. **Inspect before acting or asking.** Run Step 1 on the user's machine first.
> 2. **Reply in the user's language.** Never dump this document verbatim; summarize detected facts and propose the cleanest path concisely.
> 3. **Ask at most 1–2 concise questions** only when genuinely ambiguous (e.g., macOS all-in-one Desktop App vs. 7×24 LaunchAgent backend; local Mac vs. Linux VPS).
> 4. **Verify checksums (fail-closed).** Resolve live `client-v*` tags on `SizeSStudio/UnTread` dynamically, verify `SHA256SUMS.txt` before installing binaries/packages, clear macOS Gatekeeper quarantine (`xattr`), and verify health after startup.
> 5. **Ask before privilege elevation.** Obtain explicit user confirmation before running `sudo`, creating system users, or installing OS packages.
> 6. **Protect secrets and pairing links.** Never print or commit `secrets.env`, `keys/`, private device keys, or one-time `untread://pair#...` links in public logs or shared channels. Share pairing links only privately with the user.

---

## Step 1 — Environment Detection (Read-Only Probe)

Run this read-only probe first on macOS or Linux:

```sh
echo "OS=$(uname -s) ARCH=$(uname -m)"
if [ "$(uname -s)" = "Linux" ] && [ -f /etc/os-release ]; then
  . /etc/os-release && echo "DISTRO=${PRETTY_NAME:-$ID}"
fi
for cmd in node npm git curl gh jq python3 adb agy claude codex lark-cli systemctl launchctl; do
  if command -v "$cmd" >/dev/null 2>&1; then
    echo "has_$cmd=yes ($(command -v "$cmd"))"
  else
    echo "has_$cmd=no"
  fi
done
command -v node >/dev/null 2>&1 && echo "node_version=$(node -v)"
[ -x /opt/node/bin/node ] && echo "opt_node=$(/opt/node/bin/node -v)"
[ -d /Applications/UnTread.app ] && echo "existing_macos_app=present" || true
[ -d "$HOME/Library/Application Support/UnTread/local-hub" ] && echo "existing_mac_local_hub=present" || true
[ -d /srv/data/ut-hub ] && echo "existing_vps_hub=present" || true
curl -fsS http://127.0.0.1:17840/healthz >/dev/null 2>&1 && echo "local_relay_up=yes" || echo "local_relay_up=no"
```

Key prerequisite for running Hub / Relay / Node from source: **Node.js >= 24** (UnTread runs erasable TypeScript natively with Node's type stripping and `node:sqlite`, with zero server build step).

---

## Step 2 — Choose the Best Path (Decision Matrix)

| Detected Environment & Goal                                     | Recommended Path                                | Why                                                                                                 |
| --------------------------------------------------------------- | ----------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| macOS desktop user wanting quick single-app local setup         | **Path A — macOS Desktop App (Local Hub)**      | Download `UnTread-<ver>-unsigned.dmg`, drag `UnTread.app`, strip quarantine, run local Hub in-app.  |
| macOS user wanting 7×24 background Hub + Relay + KB Node        | **Path B — macOS 7×24 LaunchAgents**            | `scripts/install-mac-services.sh` decouples Hub/Relay/Node from desktop window lifecycle.           |
| Linux VPS (Ubuntu/Debian/systemd) for always-on personal server | **Path C — Linux VPS (Hub + Relay + Node)**     | Isolated `ut` user, quiet safety defaults, automatic `ut-deploy` upgrades with SQLite DB rollback.  |
| Android phone companion paired to Mac or VPS Hub                | **Path D — Android APK Sideload + QR Pairing**  | Install `UnTread-<ver>-arm64.apk`, scan QR / open one-time `untread://pair#...` encrypted pairing.  |

### Safety Defaults (All Paths)

Every fresh UnTread Hub starts quiet and conservative by design:
- Feishu channel starts in **`mode: shadow`** (never sends live external messages until enabled).
- Outward switches (`relay.enabled`, `fcm.enabled`, `mcp_open`) start **off**.
- All scheduled jobs start disabled on fresh VPS installs until explicitly reviewed/enabled.
- External sends on behalf of the user require approval cards; secrets live only in `0600` `secrets.env`.

---

## Step 3 — Resolve Latest Client Release (`client-v*`) Dynamically

Client artifacts (`UnTread-<ver>-unsigned.dmg`, `UnTread-<ver>-arm64.apk`, `SHA256SUMS.txt`) are published under `client-v*` tags on `SizeSStudio/UnTread`:

```sh
RELEASES_JSON=$(curl -fsSL "https://api.github.com/repos/SizeSStudio/UnTread/releases?per_page=100" \
  || gh api "repos/SizeSStudio/UnTread/releases?per_page=100")

if command -v jq >/dev/null 2>&1; then
  CLIENT_TAG=$(printf '%s' "$RELEASES_JSON" | jq -r '
    [.[] | select((.draft | not) and (.tag_name | test("^client-v[0-9]")))] | .[0].tag_name // empty
  ')
elif command -v python3 >/dev/null 2>&1; then
  CLIENT_TAG=$(printf '%s' "$RELEASES_JSON" | python3 -c '
import json, re, sys
rels = json.load(sys.stdin)
tags = [r["tag_name"] for r in rels if not r.get("draft") and re.match(r"^client-v\d", r["tag_name"])]
print(tags[0] if tags else "")
')
else
  CLIENT_TAG=$(printf '%s' "$RELEASES_JSON" | node -e '
const fs = require("node:fs");
const rels = JSON.parse(fs.readFileSync(0, "utf8"));
const hit = rels.find((r) => !r.draft && /^client-v\d/.test(r.tag_name));
console.log(hit ? hit.tag_name : "");
')
fi

test -n "$CLIENT_TAG" || { echo "Failed to resolve client-v* release tag" >&2; exit 1; }
VERSION="${CLIENT_TAG#client-v}"
CLIENT_BASE="https://github.com/SizeSStudio/UnTread/releases/download/$CLIENT_TAG"
echo "Resolved CLIENT_TAG=$CLIENT_TAG (VERSION=$VERSION)"
```

### Fail-Closed SHA-256 Verification Helper

```sh
# macOS:
expected=$(awk -v f="$ASSET" '$2 == f || $2 == ("./" f) { print $1 }' SHA256SUMS.txt)
test -n "$expected" && printf '%s  %s\n' "$expected" "$ASSET" | shasum -a 256 -c -

# Linux:
expected=$(awk -v f="$ASSET" '$2 == f || $2 == ("./" f) { print $1 }' SHA256SUMS.txt)
test -n "$expected" && printf '%s  %s\n' "$expected" "$ASSET" | sha256sum -c -
```

---

## Step 4 — Per-Platform Playbooks

### 4.1 Path A — macOS Desktop App (Local Hub, All-in-One)

1. Resolve `$CLIENT_TAG` and `$VERSION` (Step 3), download `UnTread-${VERSION}-unsigned.dmg` + `SHA256SUMS.txt`, and verify SHA-256:

   ```sh
   WORK=$(mktemp -d /tmp/untread-install.XXXXXX)
   cd "$WORK"
   ASSET="UnTread-${VERSION}-unsigned.dmg"
   curl -fsSLO "$CLIENT_BASE/$ASSET"
   curl -fsSLO "$CLIENT_BASE/SHA256SUMS.txt"
   expected=$(awk -v f="$ASSET" '$2 == f || $2 == ("./" f) { print $1 }' SHA256SUMS.txt)
   test -n "$expected" && printf '%s  %s\n' "$expected" "$ASSET" | shasum -a 256 -c -
   ```

2. Mount the DMG, copy **`UnTread.app`** to `/Applications/UnTread.app`, detach, strip the macOS Gatekeeper quarantine attribute (unsigned test build), and launch:

   ```sh
   MNT=$(mktemp -d /tmp/untread-dmg.XXXXXX)
   hdiutil attach "$ASSET" -nobrowse -readonly -mountpoint "$MNT"
   rm -rf /Applications/UnTread.app
   ditto "$MNT/UnTread.app" /Applications/UnTread.app
   hdiutil detach "$MNT"
   rmdir "$MNT"
   xattr -dr com.apple.quarantine /Applications/UnTread.app
   rm -rf "$WORK"
   open /Applications/UnTread.app
   ```

3. On first launch, choose **Local Hub** (stores data in `~/Library/Application Support/UnTread/local-hub`) or **Connect to an existing Hub** via an `untread://pair#...` link.
4. In Settings → **Models**, pick either:
   - **Antigravity (`agy acp`)** subscription harness (if `agy` is installed and signed in on this Mac), or
   - **Embedded Pi** with your Anthropic / OpenAI-compatible API endpoint + key.

---

### 4.2 Path B — macOS 7×24 LaunchAgent Backend (`scripts/install-mac-services.sh`)

Recommended on a Mac that stays on continuously so scheduled jobs, Feishu observers, local KB node, and mobile pairing keep running even when the Desktop App window is closed.

1. Ensure **Node.js >= 24** is installed (e.g., `brew install node@24`).
2. Clone the repository and install dependencies (no build step required):

   ```sh
   git clone https://github.com/SizeSStudio/UnTread.git "$HOME/UnTread"
   cd "$HOME/UnTread"
   npm ci --ignore-scripts
   ```

3. Install and start the three LaunchAgents (`com.untread.relay`, `com.untread.hub`, `com.untread.node`):

   ```sh
   bash scripts/install-mac-services.sh install
   bash scripts/install-mac-services.sh status
   ```

   - Default `UT_HOME`: `~/Library/Application Support/UnTread/local-hub`
   - Default loopback relay: `http://127.0.0.1:17840` (`GET /healthz`)
   - Default Hub LLM proxy: `http://127.0.0.1:17811`

4. Mint a one-time encrypted pairing link to connect Desktop or Android clients (share privately only!):

   ```sh
   bash scripts/install-mac-services.sh pair
   ```

5. Lifecycle management:

   ```sh
   bash scripts/install-mac-services.sh restart   # restart relay -> hub -> node
   bash scripts/install-mac-services.sh stop      # stop without deleting UT_HOME data
   bash scripts/install-mac-services.sh uninstall # remove plists (preserves UT_HOME data)
   ```

---

### 4.3 Path C — Linux VPS (Hub + Relay + Node)

Ask the user for explicit confirmation before running `sudo` commands.

1. **Install Node.js >= 24 at `/opt/node`** (if Step 1 showed `/opt/node/bin/node` missing):

   ```sh
   # Verify /opt/node/bin/node >= v24 after installing official Node 24 Linux tarball to /opt/node
   /opt/node/bin/node -v
   ```

2. **Install UnTread Hub (Fresh VPS, Quiet Defaults):**

   ```sh
   git clone https://github.com/SizeSStudio/UnTread.git /tmp/UnTread
   cd /tmp/UnTread
   # Add --with-lark-cli if you plan to use Feishu
   sudo bash deploy/hub/install.sh --fresh
   ```

   What `--fresh` sets up idempotently:
   - System user `ut` and group `ut-h` (`0710` on `/srv/data/ut-hub`).
   - Quiet initial config under `/srv/data/ut-hub/config/` (Feishu `shadow`, `relay/fcm/mcp_open` off, jobs disabled) and empty `0600` `/srv/data/ut-hub/secrets.env`.
   - `ut-hub.service`, `ut-deploy.service`, `ut-deploy.timer`, `/usr/local/bin/ut`, and `/usr/local/lib/ut/ut-deploy` (with automatic pre-upgrade SQLite `VACUUM INTO` snapshots in `/srv/data/ut-hub/backups/` and automatic DB + code rollback on failed health checks).

3. **Optional — Install Ciphertext Relay (`deploy/relay/install.sh`):**
   Needed when connecting macOS/Android clients over the public internet (end-to-end Noise-encrypted; relay sees ciphertext only). Place behind nginx/Caddy TLS using `deploy/relay/nginx-relay.conf.example`.

   ```sh
   sudo bash deploy/relay/install.sh
   ```

4. **Optional — Install Execution Node (`deploy/node/install.sh`):**
   Attach a local or remote Linux/macOS machine to run background coding/research tasks (`claude`, `codex`, `pi`, `agy`) and local KB indexing.

   ```sh
   sudo bash deploy/node/install.sh
   ```

5. **Pair your first client device** (one-time link, keep private):

   ```sh
   sudo ut status
   sudo ut pair client
   ```

---

### 4.4 Path D — Android Companion (APK Sideload + QR Pairing)

1. Resolve `$CLIENT_TAG` and `$VERSION` (Step 3), download `UnTread-${VERSION}-arm64.apk` + `SHA256SUMS.txt`, and verify SHA-256:

   ```sh
   WORK=$(mktemp -d /tmp/untread-apk.XXXXXX)
   cd "$WORK"
   ASSET="UnTread-${VERSION}-arm64.apk"
   curl -fsSLO "$CLIENT_BASE/$ASSET"
   curl -fsSLO "$CLIENT_BASE/SHA256SUMS.txt"
   expected=$(awk -v f="$ASSET" '$2 == f || $2 == ("./" f) { print $1 }' SHA256SUMS.txt)
   test -n "$expected" && printf '%s  %s\n' "$expected" "$ASSET" | sha256sum -c -
   ```

2. Install on an Android arm64 device:
   - Over USB/ADB: `adb install -r "$ASSET"`
   - Or transfer the verified APK to the phone and sideload (allow install from unknown sources for your browser/file manager).
3. Pair with your running Hub:
   - Generate a one-time pairing QR code or `untread://pair#...` link from Desktop **Settings → Devices**, `bash scripts/install-mac-services.sh pair` (Mac LaunchAgents), or `sudo ut pair client` (Linux VPS).
   - Scan the QR code or paste the link in the Android app. The device's Ed25519 private key stays inside Android secure storage.

---

## Step 5 — Post-Install Verification & Troubleshooting

### Verification Commands

```sh
# macOS LaunchAgents:
bash scripts/install-mac-services.sh status
curl -fsS http://127.0.0.1:17840/healthz

# Linux VPS Hub:
sudo systemctl status ut-hub.service --no-pager
sudo ut status
sudo journalctl -u ut-hub --no-pager -n 20
```

### Troubleshooting Quick Reference

| Symptom                                                  | Cause                                                                   | Fix                                                                                                     |
| -------------------------------------------------------- | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| macOS says `"UnTread.app" is damaged and can't be opened`| Unsigned DMG retains Gatekeeper quarantine attribute                    | Run `xattr -dr com.apple.quarantine /Applications/UnTread.app`                                          |
| `SyntaxError` / `node:sqlite` missing on startup         | Node.js version is older than 24                                        | Install Node.js **>= 24** (`node -v`) and point `/opt/node/bin/node` (VPS) or `--node` (Mac script)     |
| `ut-hub` starts but replies fail with model error        | `models.yaml` not configured yet or `agy` not signed in                 | Configure `harness.kind: agy-acp` (and run `agy login`) or set Pi `endpoints`/`tiers` + API key in UI   |
| Pairing link says expired or invalid                     | Invite links are single-use and time-bounded                            | Mint a fresh link (`ut pair client` or `bash scripts/install-mac-services.sh pair`)                     |
| `ut-deploy` rolled back an upgrade                       | New release failed `"msg":"hub up"` health check within settle window   | Inspect `journalctl -u ut-hub -n 50` and `/srv/data/ut-hub-app/deploys.log`; DB was restored cleanly    |
| SQLite rollback warning in Sentinel / status             | Unclean disk/WAL truncation detected by `database-mark.ts`              | Check raw WAL backup under `<UT_HOME>/db/backups/rolledback-<count>.sqlite-wal`                         |
