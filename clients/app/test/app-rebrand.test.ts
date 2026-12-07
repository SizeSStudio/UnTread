// Issue #301: Verify UnTread Android rebrand (app.json, icons, user-facing copy, Maestro e2e appId),
// ~/.config/ut -> ~/.config/sbot google-services fallback, and backward compatibility with legacy sstudiobot:// links
// without altering cryptographic domain prefixes or permission boundaries. Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  AUTH_PREFIX,
  b64u,
  encodePairCode,
  PAIR_LINK_PREFIX,
  PAIR_LINK_PREFIXES,
  PAIR_PREFIX,
  UT_PAIR_LINK_PREFIX,
  type PairCode,
} from "../../../protocol/pair.ts";
import { readPairCode } from "../src/conn/pairCode.ts";
import { linkRef } from "../src/push/itemLink.ts";
import { resolveGoogleServicesPath, syncGoogleServices } from "../scripts/google-services.ts";

const APP_DIR = path.resolve(import.meta.dirname, "..");
const PNG_SIG = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

function readPngDimensions(filePath: string): { width: number; height: number } {
  const buf = readFileSync(filePath);
  assert.ok(buf.length >= 24 && buf.subarray(0, 8).equals(PNG_SIG), `${filePath} must be a valid PNG`);
  return { width: buf.readUInt32BE(16), height: buf.readUInt32BE(20) };
}

function collectYamlFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...collectYamlFiles(full));
    else if (entry.name.endsWith(".yaml") || entry.name.endsWith(".yml")) out.push(full);
  }
  return out;
}

test("app.json declares UnTread branding, com.untread.client package, dual schemes, valid icons, and intact security defaults", () => {
  const raw = JSON.parse(readFileSync(path.join(APP_DIR, "app.json"), "utf8")) as {
    expo: {
      name: string;
      slug: string;
      icon: string;
      scheme: string[];
      android: {
        package: string;
        allowBackup: boolean;
        adaptiveIcon: { foregroundImage: string; backgroundColor: string };
      };
      plugins: unknown[];
    };
  };
  const { expo } = raw;
  assert.equal(expo.name, "UnTread");
  assert.equal(expo.slug, "untread");
  assert.deepEqual(expo.scheme, ["untread", "sstudiobot"]);
  assert.equal(expo.android.package, "com.untread.client");
  assert.equal(expo.android.allowBackup, false);
  assert.equal(expo.icon, "./assets/icon.png");
  assert.equal(expo.android.adaptiveIcon.foregroundImage, "./assets/adaptive-icon.png");
  assert.equal(expo.android.adaptiveIcon.backgroundColor, "#F0F2F4");

  const iconDims = readPngDimensions(path.join(APP_DIR, expo.icon));
  const adaptiveDims = readPngDimensions(path.join(APP_DIR, expo.android.adaptiveIcon.foregroundImage));
  assert.equal(iconDims.width, 1024);
  assert.equal(iconDims.height, 1024);
  assert.equal(adaptiveDims.width, 1024);
  assert.equal(adaptiveDims.height, 1024);

  // Camera plugin must keep microphone disabled (no permission expansion).
  const cameraPlugin = expo.plugins.find((p): p is [string, Record<string, unknown>] => Array.isArray(p) && p[0] === "expo-camera");
  assert.ok(cameraPlugin, "expo-camera plugin entry should exist");
  assert.equal(cameraPlugin[1].microphonePermission, false);
  assert.equal(cameraPlugin[1].recordAudioAndroid, false);
});

test("user-facing screens, index.html, and Maestro e2e flows are aligned to UnTread without legacy copy", () => {
  const html = readFileSync(path.join(APP_DIR, "public/index.html"), "utf8");
  assert.match(html, /<title>UnTread<\/title>/);
  assert.doesNotMatch(html, /SStudioBot/i);

  const pair = readFileSync(path.join(APP_DIR, "app/pair.tsx"), "utf8");
  assert.match(pair, /在主实例跑 ut pair（或私聊发 \/pair）获取/);
  assert.match(pair, /placeholder="粘贴 untread:\/\/pair#v1… 或 v1\.…"/);
  assert.doesNotMatch(pair, /sbot pair/);
  assert.doesNotMatch(pair, /placeholder="[^"]*sstudiobot:\/\//);

  const indexScreen = readFileSync(path.join(APP_DIR, "app/(tabs)/index.tsx"), "utf8");
  assert.match(indexScreen, /主实例（ut-hub）/);
  assert.doesNotMatch(indexScreen, /sbot-hub/);

  const setup = readFileSync(path.join(APP_DIR, "app/setup.tsx"), "utf8");
  assert.match(setup, /拉取 UnTread 主分支代码/);
  assert.match(setup, /ut-hub 运行中/);
  assert.match(setup, /ut-relay 运行中/);
  assert.match(setup, /\/srv\/data\/ut-hub/);
  assert.match(setup, /INITIALIZE EMPTY UNTREAD INSTANCE/);
  assert.doesNotMatch(setup, /SStudioBot/);
  assert.doesNotMatch(setup, /sbot-hub/);
  assert.doesNotMatch(setup, /sbot-relay/);

  // PD-02: never address the user with the forbidden legacy term.
  for (const text of [html, pair, indexScreen, setup]) {
    assert.doesNotMatch(text, /主人/);
  }

  const flowFiles = collectYamlFiles(path.join(APP_DIR, "e2e/flows"));
  const appIdFiles = flowFiles.filter((f) => /^appId:/m.test(readFileSync(f, "utf8")));
  assert.ok(appIdFiles.length >= 10, `expected Maestro flow files with appId, found ${appIdFiles.length}`);
  for (const file of appIdFiles) {
    const content = readFileSync(file, "utf8");
    assert.match(content, /^appId:\s*com\.untread\.client\s*$/m, `${path.basename(file)} must target com.untread.client`);
    assert.doesNotMatch(content, /app\.sbot\.client/, `${path.basename(file)} must not reference app.sbot.client`);
  }

  // Native module manifests must not hardcode legacy app.sbot.* (causes INSTALL_PARSE_FAILED_MANIFEST_MALFORMED).
  const bodyManifest = readFileSync(path.join(APP_DIR, "modules/body-input/android/src/main/AndroidManifest.xml"), "utf8");
  assert.doesNotMatch(bodyManifest, /app\.sbot\./, "body-input AndroidManifest must not hardcode app.sbot.*");
  assert.match(bodyManifest, /android:name="\$\{applicationId\}\.PermissionsRationale"/, "body-input PermissionsRationale alias name must track ${applicationId}");
  assert.match(bodyManifest, /android:targetActivity="\$\{applicationId\}\.MainActivity"/, "body-input PermissionsRationale alias must target ${applicationId}.MainActivity");
});

test("google-services.ts prefers ~/.config/ut, falls back to ~/.config/sbot, and cleans stale copies when absent", () => {
  const tmp = mkdtempSync(path.join(os.tmpdir(), "ut-gs-test-"));
  try {
    const home = path.join(tmp, "home");
    const dst = path.join(tmp, "google-services.json");
    const utFile = path.join(home, ".config", "ut", "google-services.json");
    const sbotFile = path.join(home, ".config", "sbot", "google-services.json");

    // 1. Neither exists: stale destination is removed.
    writeFileSync(dst, '{"stale":true}');
    assert.equal(resolveGoogleServicesPath(home), null);
    const none = syncGoogleServices(home, dst);
    assert.deepEqual(none, { copied: false, dst });
    assert.equal(existsSync(dst), false);

    // 2. Only legacy ~/.config/sbot exists: fallback succeeds.
    mkdirSync(path.dirname(sbotFile), { recursive: true });
    writeFileSync(sbotFile, '{"project_info":{"project_id":"fictional-sbot"}}');
    assert.deepEqual(resolveGoogleServicesPath(home), { source: "sbot", path: sbotFile });
    const legacy = syncGoogleServices(home, dst);
    assert.deepEqual(legacy, { copied: true, source: "sbot", src: sbotFile, dst });
    assert.equal(readFileSync(dst, "utf8"), '{"project_info":{"project_id":"fictional-sbot"}}');

    // 3. Both exist: ~/.config/ut takes precedence over ~/.config/sbot.
    mkdirSync(path.dirname(utFile), { recursive: true });
    writeFileSync(utFile, '{"project_info":{"project_id":"fictional-ut"}}');
    assert.deepEqual(resolveGoogleServicesPath(home), { source: "ut", path: utFile });
    const primary = syncGoogleServices(home, dst);
    assert.deepEqual(primary, { copied: true, source: "ut", src: utFile, dst });
    assert.equal(readFileSync(dst, "utf8"), '{"project_info":{"project_id":"fictional-ut"}}');
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("deep links keep backward compatibility with sstudiobot:// and preserve cryptographic domain separation", () => {
  assert.deepEqual([...PAIR_LINK_PREFIXES], [UT_PAIR_LINK_PREFIX, PAIR_LINK_PREFIX]);
  assert.equal(AUTH_PREFIX, "sbot-auth/1");
  assert.equal(PAIR_PREFIX, "sbot-pair/1");

  const key = (n: number) => b64u(new Uint8Array(32).fill(n));
  const payload: PairCode = {
    v: 1,
    hub_pk: key(7),
    relay: "wss://relay.example/v1/peer",
    secret: key(9),
    role: "client",
    exp: Date.now() + 60_000,
  };
  const bare = encodePairCode(payload);
  const untreadLink = `${UT_PAIR_LINK_PREFIX}${bare}`;
  const legacyLink = `${PAIR_LINK_PREFIX}${bare}`;

  const r1 = readPairCode(untreadLink);
  const r2 = readPairCode(legacyLink);
  assert.ok(r1.ok, "untread://pair#v1… must parse");
  assert.ok(r2.ok, "legacy sstudiobot://pair#v1… must remain parseable");
  assert.deepEqual(r1.code, r2.code);

  // Item deep link ref parsing works for both untread://item/<ref> and sstudiobot://item/<ref>.
  assert.equal(linkRef("approval:42"), "approval:42");
  assert.equal(linkRef("thread%3Ath_demo"), "thread:th_demo");
});
