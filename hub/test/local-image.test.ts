// Hub local-image proxy & defense-in-depth security test suite (Issue #143).
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import { BLOB_CHUNK, LOCAL_IMAGE_MAX_BYTES, LOCAL_SVG_MAX_BYTES, LocalImageRes } from "../../protocol/api/local-image.ts";
import { FRAME_MAX } from "../../protocol/fragment.ts";
import type { Req } from "../../protocol/frames.ts";
import { createApi, ROUTE_HITS_KV_KEY } from "../src/api/index.ts";
import { serveLocalImage, type LocalImageDeps } from "../src/api/local-image.ts";
import { openDb } from "../src/db/db.ts";
import { authorize } from "../src/link/roles.ts";
import { tempHome } from "./helpers.ts";

// Minimal valid raster image fixtures (exact magic bytes)
const PNG_1X1 = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
  "base64",
);
const JPEG_MIN = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0xff, 0xd9]);
const GIF89A_MIN = Buffer.concat([Buffer.from("GIF89a", "ascii"), Buffer.from([1, 0, 1, 0, 0, 0, 0, 0x3b])]);
const WEBP_MIN = Buffer.concat([
  Buffer.from("RIFF", "ascii"),
  Buffer.from([0x1a, 0x00, 0x00, 0x00]),
  Buffer.from("WEBP", "ascii"),
  Buffer.from("VP8 ", "ascii"),
  Buffer.from([0x0e, 0x00, 0x00, 0x00, 0x30, 0x01, 0x00, 0x9d, 0x01, 0x2a, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00]),
]);
const VALID_SVG = Buffer.from(
  '<?xml version="1.0" encoding="UTF-8"?>\n<!-- clean sample -->\n<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g1"><stop offset="0%" stop-color="#111"/></linearGradient></defs><rect width="100" height="100" fill="url(#g1)"/><path d="M10 10 L90 90" stroke="#fff"/></svg>',
  "utf8",
);

const reqOf = (query: Record<string, string>): Req => ({
  t: "req",
  id: 1,
  method: "GET",
  path: "/api/v1/local-image",
  query,
});

const CLI_CALLER = { device_id: "cli", role: "client" as const };

describe("GET /api/v1/local-image security and chunked proxy", () => {
  const sandbox = mkdtempSync(join(tmpdir(), "ut-local-img-sandbox-"));
  const fakeUserHome = join(sandbox, "fake-home");
  const fakeTmp = join(sandbox, "fake-tmp");
  const outsideDir = join(sandbox, "outside-root");
  mkdirSync(fakeUserHome, { recursive: true });
  mkdirSync(fakeTmp, { recursive: true });
  mkdirSync(outsideDir, { recursive: true });

  const h = tempHome("local-image");
  const db = openDb(h.db);

  // Seed paired devices: one live client, one removed client, one node
  const now = Date.now();
  db.run(
    "INSERT INTO devices(id, public_key, name, platform, role, created_at) VALUES (?, ?, ?, ?, ?, ?)",
    "dev_live_client",
    Buffer.alloc(32, 1),
    "Mac 桌面",
    "macos",
    "client",
    now,
  );
  db.run(
    "INSERT INTO devices(id, public_key, name, platform, role, created_at, removed_at, removed_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    "dev_removed_client",
    Buffer.alloc(32, 2),
    "旧设备",
    "macos",
    "client",
    now,
    now,
    "cli",
  );
  db.run(
    "INSERT INTO devices(id, public_key, name, platform, role, created_at) VALUES (?, ?, ?, ?, ?, ?)",
    "dev_node_1",
    Buffer.alloc(32, 3),
    "本机节点",
    "macos",
    "node",
    now,
  );

  const deps: LocalImageDeps = {
    db,
    blobs: h.blobs,
    home: h,
    strictDevices: true,
    envDirs: { homedir: fakeUserHome, tmpdir: fakeTmp },
  };

  after(() => {
    db.close();
    rmSync(sandbox, { recursive: true, force: true });
    rmSync(h.root, { recursive: true, force: true });
  });

  it("1. serves valid PNG, JPEG, GIF89a, and WebP raster images", () => {
    const cases: Array<[string, Buffer, string]> = [
      ["sample.png", PNG_1X1, "image/png"],
      ["sample.jpg", JPEG_MIN, "image/jpeg"],
      ["sample.jpeg", JPEG_MIN, "image/jpeg"],
      ["sample.gif", GIF89A_MIN, "image/gif"],
      ["sample.webp", WEBP_MIN, "image/webp"],
    ];
    for (const [name, content, expectedMime] of cases) {
      const p = join(fakeTmp, name);
      writeFileSync(p, content);
      const out = serveLocalImage(deps, reqOf({ path: p }), { device_id: "dev_live_client", role: "client" });
      assert.equal(out.status, 200, name);
      const body = LocalImageRes.parse(out.body);
      assert.equal(body.mime, expectedMime, name);
      assert.equal(body.total, content.length, name);
      assert.equal(body.next_offset, null, name);
      assert.ok(body.etag.startsWith('W/"'), name);
      assert.deepEqual(Buffer.from(body.data_b64, "base64"), content, name);
    }
  });

  it("2. streams a 1.3 MiB PNG in BLOB_CHUNK pieces below Noise FRAME_MAX and reassembles identically", () => {
    const bigSize = Math.floor(1.3 * 1024 * 1024);
    const big = Buffer.alloc(bigSize, 0x42);
    PNG_1X1.copy(big, 0);
    const p = join(fakeTmp, "large-diagram.png");
    writeFileSync(p, big);

    const chunks: Buffer[] = [];
    let offset: number | null = 0;
    let etag: string | undefined;
    let calls = 0;

    while (offset !== null) {
      calls += 1;
      const out = serveLocalImage(
        deps,
        reqOf({ path: p, offset: String(offset), len: String(BLOB_CHUNK), ...(etag ? { if_match: etag } : {}) }),
        CLI_CALLER,
      );
      assert.equal(out.status, 200);
      const frameBytes = Buffer.byteLength(JSON.stringify({ t: "res", id: calls, status: 200, body: out.body }), "utf8");
      assert.ok(frameBytes < FRAME_MAX, `chunk ${calls} frame (${frameBytes}) must stay under FRAME_MAX (${FRAME_MAX})`);
      const body = LocalImageRes.parse(out.body);
      assert.equal(body.mime, "image/png");
      assert.equal(body.total, bigSize);
      etag ??= body.etag;
      assert.equal(body.etag, etag);
      chunks.push(Buffer.from(body.data_b64, "base64"));
      offset = body.next_offset;
    }

    assert.equal(calls, 3);
    assert.deepEqual(Buffer.concat(chunks), big);
  });

  it("3. returns 409 when file changes between chunks (if_match mismatch)", () => {
    const p = join(fakeTmp, "changing.png");
    const initial = Buffer.concat([PNG_1X1, Buffer.alloc(BLOB_CHUNK + 128, 0x11)]);
    writeFileSync(p, initial);

    const first = serveLocalImage(deps, reqOf({ path: p, offset: "0", len: String(BLOB_CHUNK) }), CLI_CALLER);
    assert.equal(first.status, 200);
    const b1 = LocalImageRes.parse(first.body);
    assert.equal(b1.next_offset, BLOB_CHUNK);

    // Mutate file size and mtime before requesting second chunk
    writeFileSync(p, Buffer.concat([PNG_1X1, Buffer.alloc(BLOB_CHUNK + 256, 0x22)]));
    const future = new Date(Date.now() + 5000);
    utimesSync(p, future, future);

    const second = serveLocalImage(
      deps,
      reqOf({ path: p, offset: String(BLOB_CHUNK), len: String(BLOB_CHUNK), if_match: b1.etag }),
      CLI_CALLER,
    );
    assert.equal(second.status, 409);
  });

  it("4. enforces 10 MiB raster cap and 1 MiB SVG cap with 413", () => {
    const overPng = join(fakeTmp, "oversize.png");
    const overPngBuf = Buffer.alloc(LOCAL_IMAGE_MAX_BYTES + 1, 0x00);
    PNG_1X1.copy(overPngBuf, 0);
    writeFileSync(overPng, overPngBuf);
    assert.equal(serveLocalImage(deps, reqOf({ path: overPng }), CLI_CALLER).status, 413);

    const overSvg = join(fakeTmp, "oversize.svg");
    const pad = " ".repeat(LOCAL_SVG_MAX_BYTES);
    writeFileSync(overSvg, `<svg xmlns="http://www.w3.org/2000/svg">${pad}</svg>`);
    assert.equal(serveLocalImage(deps, reqOf({ path: overSvg }), CLI_CALLER).status, 413);
  });

  it("5. serves clean static SVG files", () => {
    const p = join(fakeTmp, "clean.svg");
    writeFileSync(p, VALID_SVG);
    const out = serveLocalImage(deps, reqOf({ path: p }), CLI_CALLER);
    assert.equal(out.status, 200);
    const body = LocalImageRes.parse(out.body);
    assert.equal(body.mime, "image/svg+xml");
    assert.deepEqual(Buffer.from(body.data_b64, "base64"), VALID_SVG);
  });

  it("6. rejects malicious SVG attack vectors with 403", () => {
    const vectors: Array<[string, string]> = [
      ["script-tag", '<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>'],
      ["ns-script", '<svg xmlns="http://www.w3.org/2000/svg"><svg:script>alert(1)</svg:script></svg>'],
      ["onload", '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"><rect width="10" height="10"/></svg>'],
      ["onclick", '<svg xmlns="http://www.w3.org/2000/svg"><rect onclick="alert(1)" width="10" height="10"/></svg>'],
      ["foreignObject", '<svg xmlns="http://www.w3.org/2000/svg"><foreignObject><div>hi</div></foreignObject></svg>'],
      ["iframe", '<svg xmlns="http://www.w3.org/2000/svg"><iframe src="https://evil.example/x"/></svg>'],
      ["remote-image", '<svg xmlns="http://www.w3.org/2000/svg"><image href="https://evil.example/1.png"/></svg>'],
      ["css-url-remote", '<svg xmlns="http://www.w3.org/2000/svg"><rect style="background:url(https://evil.example/2.png)"/></svg>'],
      ["css-import", '<svg xmlns="http://www.w3.org/2000/svg"><style>@import url("https://evil.example/a.css");</style></svg>'],
      ["js-href", '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><a xlink:href="javascript:alert(1)"><rect/></a></svg>'],
      ["entity-js-href", '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><a xlink:href="&#x6a;avascript:alert(1)"><rect/></a></svg>'],
      ["xxe-doctype", '<!DOCTYPE svg [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]><svg>&xxe;</svg>'],
      ["xml-stylesheet", '<?xml version="1.0"?><?xml-stylesheet type="text/css" href="https://evil.example/x.css"?><svg><rect/></svg>'],
      ["smil-set", '<svg xmlns="http://www.w3.org/2000/svg"><set attributeName="href" to="javascript:alert(1)"/></svg>'],
      ["smil-animate-href", '<svg xmlns="http://www.w3.org/2000/svg"><animate attributeName="xlink:href" to="https://evil.example/x"/></svg>'],
    ];
    for (const [name, payload] of vectors) {
      const p = join(fakeTmp, `evil-${name}.svg`);
      writeFileSync(p, payload, "utf8");
      const out = serveLocalImage(deps, reqOf({ path: p }), CLI_CALLER);
      assert.equal(out.status, 403, `SVG vector ${name} must be rejected with 403`);
    }
  });

  it("7. rejects magic-byte spoofing (secrets disguised with image extensions) with 403 and zero leak", () => {
    // Dynamically constructed test markers so repo leak-guard stays clean
    const fakeKeyHeader = ["-----BEGIN", "OPENSSH", "PRIVATE KEY-----"].join(" ");
    const fakeApiKey = ["OPENAI_API_KEY=", ["sk", "fake1234567890abcdef1234567890abcd"].join("-")].join("");
    const payloads = [
      `${fakeKeyHeader}\nb3BlbnNzaC1rZXktdjE=\n`,
      `${fakeApiKey}\nCONTACT=ut@localhost\n`,
    ];
    for (const ext of [".png", ".jpg", ".webp", ".gif", ".svg"]) {
      for (let i = 0; i < payloads.length; i++) {
        const p = join(fakeTmp, `spoof-${i}${ext}`);
        writeFileSync(p, payloads[i]!, "utf8");
        const out = serveLocalImage(deps, reqOf({ path: p }), CLI_CALLER);
        assert.equal(out.status, 403, `spoof-${i}${ext} must return 403`);
        const serialized = JSON.stringify(out.body ?? {});
        assert.equal(serialized.includes("OPENSSH"), false);
        assert.equal(serialized.includes("fake1234567890"), false);
      }
    }
  });

  it("8. rejects extension-vs-magic mismatch with 403", () => {
    const p = join(fakeTmp, "mismatch.jpg");
    writeFileSync(p, PNG_1X1);
    assert.equal(serveLocalImage(deps, reqOf({ path: p }), CLI_CALLER).status, 403);
  });

  it("9. rejects non-image extensions with 403 whether file exists or not", () => {
    for (const name of ["note.txt", "data.json", "conf.yaml", "store.sqlite", "cert.pem", "noext"]) {
      const existing = join(fakeTmp, name);
      writeFileSync(existing, "hello", "utf8");
      assert.equal(serveLocalImage(deps, reqOf({ path: existing }), CLI_CALLER).status, 403, existing);
      const missing = join(fakeTmp, `missing-${name}`);
      assert.equal(serveLocalImage(deps, reqOf({ path: missing }), CLI_CALLER).status, 403, missing);
    }
  });

  it("10. rejects relative paths, NUL bytes, and UNC paths with 400", () => {
    for (const badPath of ["relative/a.png", "./a.png", "/tmp/a\0.png", "//server/share/a.png", "\\\\server\\share\\a.png"]) {
      assert.equal(serveLocalImage(deps, reqOf({ path: badPath }), CLI_CALLER).status, 400, badPath);
    }
  });

  it("11. rejects paths outside allowed roots with 403 (even when missing, no 404 oracle)", () => {
    const realOutside = join(outsideDir, "real.png");
    writeFileSync(realOutside, PNG_1X1);
    assert.equal(serveLocalImage(deps, reqOf({ path: realOutside }), CLI_CALLER).status, 403);
    assert.equal(serveLocalImage(deps, reqOf({ path: join(outsideDir, "missing.png") }), CLI_CALLER).status, 403);
    assert.equal(serveLocalImage(deps, reqOf({ path: "/etc/hosts.png" }), CLI_CALLER).status, 403);

    // Regression: when envDirs.tmpdir is explicitly overridden, an outside dir under POSIX /tmp must NOT inherit /tmp allowlist,
    // while production default mode (without envDirs.tmpdir override) still serves /tmp cleanly (including macOS /tmp -> /private/tmp).
    if (process.platform !== "win32") {
      const tmpOutside = mkdtempSync(join("/tmp", "ut-local-img-tmp-outside-"));
      try {
        const tmpOutsidePng = join(tmpOutside, "outside.png");
        writeFileSync(tmpOutsidePng, PNG_1X1);
        assert.equal(serveLocalImage(deps, reqOf({ path: tmpOutsidePng }), CLI_CALLER).status, 403);
        assert.equal(serveLocalImage(deps, reqOf({ path: join(tmpOutside, "missing.png") }), CLI_CALLER).status, 403);
        const defaultTmpDeps: LocalImageDeps = { ...deps, envDirs: { homedir: fakeUserHome } };
        assert.equal(serveLocalImage(defaultTmpDeps, reqOf({ path: tmpOutsidePng }), CLI_CALLER).status, 200);
      } finally {
        rmSync(tmpOutside, { recursive: true, force: true });
      }
    }
  });

  it("12. blocks full sensitive directory matrix with 403 (both existing and missing, case-insensitive)", () => {
    const homeSensitive = [
      ".ssh/a.png",
      ".gnupg/a.png",
      ".aws/a.png",
      ".kube/a.png",
      ".lark-cli/a.png",
      ".feishu/a.png",
      ".config/lark/a.png",
      ".config/lark-ent/a.png",
      ".config/gh/a.png",
      ".config/ut/keys/a.png",
      ".config/sbot/keys/a.png",
      "Library/Application Support/UnTread/a.png",
      ".SSH/a.png",
    ];
    for (const rel of homeSensitive) {
      const full = join(fakeUserHome, rel);
      // Missing path must still return 403 (no 404 side-channel)
      assert.equal(serveLocalImage(deps, reqOf({ path: full }), CLI_CALLER).status, 403, `missing ${rel}`);
      mkdirSync(join(full, ".."), { recursive: true });
      writeFileSync(full, PNG_1X1);
      assert.equal(serveLocalImage(deps, reqOf({ path: full }), CLI_CALLER).status, 403, `existing ${rel}`);
    }

    // Hub sensitive paths (existing and missing)
    const hubSensitive = [
      join(h.keys, "a.png"),
      h.secrets,
      join(h.config, "a.png"),
      h.db,
      join(h.blobs, "a.png"),
      join(h.agentHome, "self", "chart.png"),
      join(h.agentHome, "body", "pic.png"),
      join(h.agentHome, "private", "body", "pic.jpg"),
      join(h.root, "Agent-Home", "SELF", "chart.png"),
    ];
    for (const target of hubSensitive) {
      assert.equal(serveLocalImage(deps, reqOf({ path: target }), CLI_CALLER).status, 403, `hub missing ${target}`);
      if (target.endsWith(".png") || target.endsWith(".jpg")) {
        mkdirSync(join(target, ".."), { recursive: true });
        writeFileSync(target, PNG_1X1);
        assert.equal(serveLocalImage(deps, reqOf({ path: target }), CLI_CALLER).status, 403, `hub existing ${target}`);
      }
    }

    // .env / secrets.env filenames anywhere
    for (const envName of [".env", "secrets.env", ".env.local"]) {
      const p = join(fakeTmp, envName);
      writeFileSync(p, "A=1\n");
      assert.equal(serveLocalImage(deps, reqOf({ path: p }), CLI_CALLER).status, 403, envName);
    }
  });

  it("13. blocks symlink escapes to outside roots, sensitive dirs, and non-image targets with 403", () => {
    const outPng = join(outsideDir, "escape-target.png");
    writeFileSync(outPng, PNG_1X1);
    const linkOut = join(fakeTmp, "link-out.png");
    symlinkSync(outPng, linkOut);
    assert.equal(serveLocalImage(deps, reqOf({ path: linkOut }), CLI_CALLER).status, 403);

    const selfPng = join(h.agentHome, "self", "real-self.png");
    mkdirSync(join(h.agentHome, "self"), { recursive: true });
    writeFileSync(selfPng, PNG_1X1);
    const linkSelf = join(fakeTmp, "link-self.png");
    symlinkSync(selfPng, linkSelf);
    assert.equal(serveLocalImage(deps, reqOf({ path: linkSelf }), CLI_CALLER).status, 403);

    const sshPng = join(fakeUserHome, ".ssh", "real-ssh.png");
    mkdirSync(join(fakeUserHome, ".ssh"), { recursive: true });
    writeFileSync(sshPng, PNG_1X1);
    const linkSsh = join(fakeTmp, "link-ssh.png");
    symlinkSync(sshPng, linkSsh);
    assert.equal(serveLocalImage(deps, reqOf({ path: linkSsh }), CLI_CALLER).status, 403);

    const txtFile = join(fakeTmp, "secret.txt");
    writeFileSync(txtFile, "not an image");
    const linkTxt = join(fakeTmp, "link-txt.png");
    symlinkSync(txtFile, linkTxt);
    assert.equal(serveLocalImage(deps, reqOf({ path: linkTxt }), CLI_CALLER).status, 403);
  });

  it("14. allows benign symlinks staying inside allowed non-sensitive directories (200)", () => {
    const subDir = join(fakeTmp, "sub");
    mkdirSync(subDir, { recursive: true });
    const realOk = join(subDir, "real-ok.png");
    writeFileSync(realOk, PNG_1X1);
    const linkOk = join(fakeTmp, "link-ok.png");
    symlinkSync(realOk, linkOk);

    const out = serveLocalImage(deps, reqOf({ path: linkOk }), CLI_CALLER);
    assert.equal(out.status, 200);
    assert.deepEqual(Buffer.from(LocalImageRes.parse(out.body).data_b64, "base64"), PNG_1X1);
  });

  it("15. enforces client role and live paired device verification", () => {
    const p = join(fakeTmp, "role-test.png");
    writeFileSync(p, PNG_1X1);

    assert.equal(serveLocalImage(deps, reqOf({ path: p }), { device_id: "dev_node_1", role: "node" }).status, 403);
    assert.equal(serveLocalImage(deps, reqOf({ path: p }), { device_id: "dev_unknown", role: "client" }).status, 403);
    assert.equal(serveLocalImage(deps, reqOf({ path: p }), { device_id: "dev_removed_client", role: "client" }).status, 403);
    assert.equal(serveLocalImage(deps, reqOf({ path: p }), { device_id: "dev_live_client", role: "client" }).status, 200);
    assert.equal(serveLocalImage(deps, reqOf({ path: p }), CLI_CALLER).status, 200);
  });

  it("16. returns 404 for non-existent regular image path inside allowed root", () => {
    const missing = join(fakeTmp, "definitely-missing-image.png");
    assert.equal(serveLocalImage(deps, reqOf({ path: missing }), CLI_CALLER).status, 404);
  });

  it("17. returns 403 for non-regular files such as a directory named *.png", () => {
    const dirPng = join(fakeTmp, "dir.png");
    mkdirSync(dirPng, { recursive: true });
    assert.equal(serveLocalImage(deps, reqOf({ path: dirPng }), CLI_CALLER).status, 403);
  });

  it("18. records normalized route telemetry without leaking query path values", async () => {
    const api = createApi({
      db,
      blobs: h.blobs,
      home: h,
      hubSha: () => "testsha",
      authorize,
      routeHits: { flushEveryMs: 0, flushThreshold: 1000 },
    });
    const secretFile = join(tmpdir(), `secret_name_123_${Date.now()}.png`);
    writeFileSync(secretFile, PNG_1X1);
    try {
      const res = await api.dispatch(
        { t: "req", id: 9, method: "GET", path: "/api/v1/local-image", query: { path: secretFile } },
        CLI_CALLER,
      );
      assert.equal(res.status, 200);
      // Node role rejected by authorize() before route hit
      const nodeRes = await api.dispatch(
        { t: "req", id: 10, method: "GET", path: "/api/v1/local-image", query: { path: secretFile } },
        { device_id: "dev_node_1", role: "node" },
      );
      assert.equal(nodeRes.status, 403);

      api.flushRouteHits();
      const raw = db.kvGet(ROUTE_HITS_KV_KEY);
      assert.ok(raw, "route hits snapshot should be flushed");
      assert.ok(raw.includes("GET /api/v1/local-image"));
      assert.equal(raw.includes("secret_name_123"), false);
    } finally {
      api.stop();
      rmSync(secretFile, { force: true });
    }
  });

  it("19. #246 rejects unpaired clients with 403 even when devices table is empty (keeps cli working)", () => {
    const emptyHome = tempHome("local-image-empty-dev");
    const emptyDb = openDb(emptyHome.db);
    try {
      const p = join(fakeTmp, "empty-dev-check.png");
      writeFileSync(p, PNG_1X1);
      const emptyDeps: LocalImageDeps = {
        db: emptyDb,
        blobs: emptyHome.blobs,
        home: emptyHome,
        strictDevices: false,
        envDirs: { homedir: fakeUserHome, tmpdir: fakeTmp },
      };
      assert.equal(serveLocalImage(emptyDeps, reqOf({ path: p }), { device_id: "unpaired_client", role: "client" }).status, 403);
      assert.equal(serveLocalImage({ ...emptyDeps, strictDevices: undefined }, reqOf({ path: p }), { device_id: "unpaired_client", role: "client" }).status, 403);
      assert.equal(serveLocalImage(emptyDeps, reqOf({ path: p }), CLI_CALLER).status, 200);
    } finally {
      emptyDb.close();
      rmSync(emptyHome.root, { recursive: true, force: true });
    }
  });
});
