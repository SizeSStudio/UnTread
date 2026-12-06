// GET /api/v1/local-file: each defense of local-image again, for markdown / HTML / text / images, plus the
// offset-0 whole-file check and sha, the if_match rule for later chunks, and the remote-node answer.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import {
  BLOB_CHUNK,
  LOCAL_HTML_MAX_BYTES,
  LOCAL_TEXT_MAX_BYTES,
  LocalFileErr,
  LocalFileRes,
} from "../../protocol/api/local-file.ts";
import { FRAME_MAX } from "../../protocol/fragment.ts";
import type { Req } from "../../protocol/frames.ts";
import { createApi } from "../src/api/index.ts";
import { serveLocalFile, type LocalFileDeps } from "../src/api/local-file.ts";
import { openDb } from "../src/db/db.ts";
import { authorize } from "../src/link/roles.ts";
import { tempHome } from "./helpers.ts";

const PNG_1X1 = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
  "base64",
);
const sha = (b: Buffer | string) => createHash("sha256").update(b).digest("hex");
const reqOf = (query: Record<string, string>): Req => ({ t: "req", id: 1, method: "GET", path: "/api/v1/local-file", query });
const CLI = { device_id: "cli", role: "client" as const };
const LIVE = { device_id: "dev_live_client", role: "client" as const };

describe("GET /api/v1/local-file", () => {
  const sandbox = mkdtempSync(join(tmpdir(), "ut-local-file-"));
  const home = join(sandbox, "fake-home");
  const tmp = join(sandbox, "fake-tmp");
  const outside = join(sandbox, "outside");
  for (const d of [home, tmp, outside]) mkdirSync(d, { recursive: true });

  const h = tempHome("local-file");
  const db = openDb(h.db);
  const now = Date.now();
  const dev = (id: string, key: number, name: string, role: string, removed = false) =>
    db.run(
      "INSERT INTO devices(id, public_key, name, platform, role, created_at, removed_at, removed_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
      id, Buffer.alloc(32, key), name, "macos", role, now, removed ? now : null, removed ? "cli" : null,
    );
  dev("dev_live_client", 1, "手机", "client");
  dev("dev_removed_client", 2, "旧手机", "client", true);
  dev("dev_node_far", 3, "虚构工作站", "node");
  const task = (id: string, node: string | null) =>
    db.run("INSERT INTO tasks(id, goal, status, node, ts) VALUES (?, ?, ?, ?, ?)", id, "虚构任务", "running", node, now);
  task("t1", "local");
  task("t2", "dev_node_far");
  task("t3", null);

  const deps: LocalFileDeps = { db, blobs: h.blobs, home: h, strictDevices: true, envDirs: { homedir: home, tmpdir: tmp } };
  const get = (q: Record<string, string>, caller: { device_id: string; role: "client" | "node" } = CLI) => serveLocalFile(deps, reqOf(q), caller);

  after(() => {
    db.close();
    rmSync(sandbox, { recursive: true, force: true });
    rmSync(h.root, { recursive: true, force: true });
  });

  it("serves markdown, HTML, text and images with kind, mime and the whole file's sha on the first chunk", () => {
    const cases: Array<[string, Buffer, string, string]> = [
      ["notes.md", Buffer.from("# 标题\n\n正文 ![图](./a.png)\n"), "text/markdown", "markdown"],
      ["notes.markdown", Buffer.from("*x*"), "text/markdown", "markdown"],
      ["page.html", Buffer.from("<!doctype html><p>问卷</p><script>localStorage.x=1</script>"), "text/html", "html"],
      ["page.htm", Buffer.from("<p>hi</p>"), "text/html", "html"],
      ["log.txt", Buffer.from("line\tone\r\nline two\n"), "text/plain", "text"],
      ["shot.png", PNG_1X1, "image/png", "image"],
    ];
    for (const [name, content, mime, kind] of cases) {
      const p = join(tmp, name);
      writeFileSync(p, content);
      const out = get({ path: p }, LIVE);
      assert.equal(out.status, 200, name);
      const b = LocalFileRes.parse(out.body);
      assert.equal(b.mime, mime, name);
      assert.equal(b.kind, kind, name);
      assert.equal(b.total, content.length, name);
      assert.equal(b.next_offset, null, name);
      assert.equal(b.sha256, sha(content), name);
      assert.deepEqual(Buffer.from(b.data_b64, "base64"), content, name);
    }
  });

  it("an empty markdown file is a page with nothing on it; an empty image is refused", () => {
    const md = join(tmp, "empty.md");
    writeFileSync(md, "");
    const b = LocalFileRes.parse(get({ path: md }).body);
    assert.equal(b.total, 0);
    assert.equal(b.sha256, sha(""));
    const png = join(tmp, "empty.png");
    writeFileSync(png, "");
    assert.equal(get({ path: png }).status, 403);
  });

  it("len=0 is a probe: etag, total and sha, no bytes", () => {
    const p = join(tmp, "probe.md");
    writeFileSync(p, "probe body");
    const b = LocalFileRes.parse(get({ path: p, offset: "0", len: "0" }).body);
    assert.equal(b.data_b64, "");
    assert.equal(b.total, 10);
    assert.equal(b.sha256, sha("probe body"));
    assert.equal(b.next_offset, 0);
  });

  it("streams a 1.3 MiB HTML in chunks under FRAME_MAX; later chunks need the etag and carry no sha", () => {
    const big = Buffer.from("<p>" + "问".repeat(Math.floor((1.3 * 1024 * 1024) / 3)) + "</p>");
    const p = join(tmp, "big.html");
    writeFileSync(p, big);
    const parts: Buffer[] = [];
    let offset: number | null = 0;
    let etag: string | undefined;
    let first: string | undefined;
    while (offset !== null) {
      const out = get({ path: p, offset: String(offset), ...(etag ? { if_match: etag } : {}) });
      assert.equal(out.status, 200);
      assert.ok(Buffer.byteLength(JSON.stringify({ t: "res", id: 1, status: 200, body: out.body })) < FRAME_MAX);
      const b = LocalFileRes.parse(out.body);
      if (!etag) { etag = b.etag; first = b.sha256; } else assert.equal(b.sha256, undefined);
      parts.push(Buffer.from(b.data_b64, "base64"));
      offset = b.next_offset;
    }
    assert.deepEqual(Buffer.concat(parts), big);
    assert.equal(first, sha(big));
    // a later chunk without if_match would skip the whole-file check
    assert.equal(get({ path: p, offset: String(BLOB_CHUNK) }).status, 400);
  });

  it("409 when the file changes between chunks", () => {
    const p = join(tmp, "changing.md");
    writeFileSync(p, "a".repeat(BLOB_CHUNK + 10));
    const b1 = LocalFileRes.parse(get({ path: p }).body);
    writeFileSync(p, "b".repeat(BLOB_CHUNK + 20));
    const future = new Date(Date.now() + 5000);
    utimesSync(p, future, future);
    assert.equal(get({ path: p, offset: String(BLOB_CHUNK), if_match: b1.etag }).status, 409);
  });

  it("413 past the caps: 5 MB for markdown and text, 20 MB for HTML, 10 MB / 1 MB for images", () => {
    const md = join(tmp, "over.md");
    writeFileSync(md, Buffer.alloc(LOCAL_TEXT_MAX_BYTES + 1, 0x61));
    const r1 = get({ path: md });
    assert.equal(r1.status, 413);
    assert.match(LocalFileErr.parse(r1.body).error, /上限/);
    const html = join(tmp, "over.html");
    writeFileSync(html, Buffer.alloc(LOCAL_HTML_MAX_BYTES + 1, 0x61));
    assert.equal(get({ path: html }).status, 413);
    const okHtml = join(tmp, "six-mb.html");
    writeFileSync(okHtml, Buffer.alloc(6 * 1024 * 1024, 0x61));
    assert.equal(get({ path: okHtml, len: "0" }).status, 200);
    const svg = join(tmp, "over.svg");
    writeFileSync(svg, `<svg xmlns="http://www.w3.org/2000/svg">${" ".repeat(1024 * 1024)}</svg>`);
    assert.equal(get({ path: svg }).status, 413);
  });

  it("refuses binary or non-UTF-8 content under a text extension, without echoing it", () => {
    const nul = join(tmp, "bin.md");
    writeFileSync(nul, Buffer.concat([Buffer.from("SECRET_MARK"), Buffer.from([0]), Buffer.from("x")]));
    const r = get({ path: nul });
    assert.equal(r.status, 403);
    assert.equal(JSON.stringify(r.body).includes("SECRET_MARK"), false);
    const latin = join(tmp, "latin.txt");
    writeFileSync(latin, Buffer.from([0x63, 0x61, 0x66, 0xe9]));
    assert.equal(get({ path: latin }).status, 403);
    const png = join(tmp, "fake.png");
    writeFileSync(png, "# not a png");
    assert.equal(get({ path: png }).status, 403);
    const evilSvg = join(tmp, "evil.svg");
    writeFileSync(evilSvg, '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"/>');
    assert.equal(get({ path: evilSvg }).status, 403);
  });

  it("403 for every other extension, existing or not", () => {
    for (const name of ["data.json", "conf.yaml", "store.sqlite", "cert.pem", "run.sh", "noext", "a.md.bak"]) {
      const p = join(tmp, name);
      writeFileSync(p, "hello");
      assert.equal(get({ path: p }).status, 403, name);
      assert.equal(get({ path: join(tmp, `missing-${name}`) }).status, 403, name);
    }
  });

  it("400 for relative, control-character and UNC paths", () => {
    for (const p of ["notes.md", "./notes.md", "/tmp/a\0.md", "/tmp/a\n.md", "//server/share/a.md", "\\\\server\\share\\a.md"]) {
      assert.equal(get({ path: p }).status, 400, JSON.stringify(p));
    }
  });

  it("403 outside the allowed roots, with no 404 oracle", () => {
    writeFileSync(join(outside, "real.md"), "x");
    assert.equal(get({ path: join(outside, "real.md") }).status, 403);
    assert.equal(get({ path: join(outside, "missing.md") }).status, 403);
    assert.equal(get({ path: "/etc/passwd.txt" }).status, 403);
  });

  it("the sensitive-path blocklist holds for text files too: keys, secrets.env, self/, .ssh, lark config", () => {
    const homeSensitive = [".ssh/notes.md", ".aws/readme.txt", ".config/lark/a.md", ".config/sbot/keys/a.txt",
      ".config/sbot/self/me.md", ".config/ut/secrets.env/x.md", "Library/Application Support/UnTread/log.txt", ".SSH/x.md"];
    for (const rel of homeSensitive) {
      const full = join(home, rel);
      assert.equal(get({ path: full }).status, 403, `missing ${rel}`);
      mkdirSync(join(full, ".."), { recursive: true });
      writeFileSync(full, "x");
      assert.equal(get({ path: full }).status, 403, `existing ${rel}`);
    }
    const hubSensitive = [join(h.keys, "a.md"), join(h.config, "a.md"), join(h.blobs, "a.txt"),
      join(h.agentHome, "self", "me.md"), join(h.agentHome, "body", "log.txt"), join(h.agentHome, "VOICE.md"),
      join(h.agentHome, "timeline.md")];
    for (const target of hubSensitive) {
      assert.equal(get({ path: target }).status, 403, `hub missing ${target}`);
      mkdirSync(join(target, ".."), { recursive: true });
      writeFileSync(target, "x");
      assert.equal(get({ path: target }).status, 403, `hub existing ${target}`);
    }
    // the filename blocklist applies anywhere in the roots (birth*, id_<key>.*)
    for (const name of ["birth.md", "birth-notes.txt", "id_ed25519.txt"]) {
      const p = join(tmp, name);
      writeFileSync(p, "x");
      assert.equal(get({ path: p }).status, 403, name);
    }
  });

  it("symlinks: escapes to outside, to sensitive files or to other types are refused; a benign one is served", () => {
    writeFileSync(join(outside, "target.md"), "out");
    symlinkSync(join(outside, "target.md"), join(tmp, "link-out.md"));
    assert.equal(get({ path: join(tmp, "link-out.md") }).status, 403);

    mkdirSync(join(home, ".ssh"), { recursive: true });
    writeFileSync(join(home, ".ssh", "config.md"), "Host x");
    symlinkSync(join(home, ".ssh", "config.md"), join(tmp, "link-ssh.md"));
    assert.equal(get({ path: join(tmp, "link-ssh.md") }).status, 403);

    writeFileSync(join(tmp, "creds.json"), "{}");
    symlinkSync(join(tmp, "creds.json"), join(tmp, "link-json.md"));
    assert.equal(get({ path: join(tmp, "link-json.md") }).status, 403);

    mkdirSync(join(tmp, "sub"), { recursive: true });
    writeFileSync(join(tmp, "sub", "ok.md"), "ok");
    symlinkSync(join(tmp, "sub", "ok.md"), join(tmp, "link-ok.md"));
    assert.equal(get({ path: join(tmp, "link-ok.md") }).status, 200);
  });

  it("404 for a missing file inside the roots; 403 for a directory named *.md", () => {
    assert.equal(get({ path: join(tmp, "nope.md") }).status, 404);
    mkdirSync(join(tmp, "dir.md"));
    assert.equal(get({ path: join(tmp, "dir.md") }).status, 403);
  });

  it("only live paired clients", () => {
    const p = join(tmp, "role.md");
    writeFileSync(p, "x");
    assert.equal(get({ path: p }, { device_id: "dev_node_far", role: "node" }).status, 403);
    assert.equal(get({ path: p }, { device_id: "dev_unknown", role: "client" }).status, 403);
    assert.equal(get({ path: p }, { device_id: "dev_removed_client", role: "client" }).status, 403);
    assert.equal(get({ path: p }, LIVE).status, 200);
  });

  it("task on the local node or not yet placed reads here; on another node says which, before touching the disk", () => {
    const p = join(tmp, "from-task.md");
    writeFileSync(p, "x");
    assert.equal(get({ path: p, task: "t1" }).status, 200);
    assert.equal(get({ path: p, task: "t3" }).status, 200);
    const far = get({ path: join(outside, "whatever.md"), task: "t2" });
    assert.equal(far.status, 409);
    const e = LocalFileErr.parse(far.body);
    assert.equal(e.code, "remote_node");
    assert.equal(e.node, "虚构工作站");
    assert.equal(e.error, "文件在 虚构工作站 上，暂不能远程读");
    assert.equal(get({ path: p, task: "t999" }).status, 404);
    assert.equal(get({ path: p, task: "x1" }).status, 400);
  });

  it("is routed and authorized through the api (node role refused by authorize)", async () => {
    const api = createApi({ db, blobs: h.blobs, home: h, hubSha: () => "testsha", authorize, routeHits: { flushEveryMs: 0, flushThreshold: 1000 } });
    const p = join(tmpdir(), `ut-local-file-route-${Date.now()}.md`);
    writeFileSync(p, "# routed");
    try {
      const ok = await api.dispatch({ t: "req", id: 2, method: "GET", path: "/api/v1/local-file", query: { path: p } }, CLI);
      assert.equal(ok.status, 200);
      const node = await api.dispatch({ t: "req", id: 3, method: "GET", path: "/api/v1/local-file", query: { path: p } }, { device_id: "dev_node_far", role: "node" });
      assert.equal(node.status, 403);
    } finally {
      api.stop();
      rmSync(p, { force: true });
    }
  });

  it("#246 rejects unpaired clients with 403 even when devices table is empty (keeps cli working)", () => {
    const emptyHome = tempHome("local-file-empty-dev");
    const emptyDb = openDb(emptyHome.db);
    try {
      const p = join(tmp, "empty-dev-check.md");
      writeFileSync(p, "# test");
      const emptyDeps: LocalFileDeps = {
        db: emptyDb,
        blobs: emptyHome.blobs,
        home: emptyHome,
        envDirs: { homedir: home, tmpdir: tmp },
      };
      assert.equal(serveLocalFile(emptyDeps, reqOf({ path: p }), { device_id: "unpaired_client", role: "client" }).status, 403);
      assert.equal(serveLocalFile(emptyDeps, reqOf({ path: p }), CLI).status, 200);
    } finally {
      emptyDb.close();
      rmSync(emptyHome.root, { recursive: true, force: true });
    }
  });
});
