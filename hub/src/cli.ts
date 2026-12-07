#!/usr/bin/env node
// `ut` (03 「cli」). Talks to the running hub over hub-admin.sock. Exit codes: 0 ok, 1 failed, 2 bad arguments,
// 3 not built yet (the wave that brings it is named).
//
// ※ `restore` and `up` do not go through an already-running hub socket: `restore` runs with the hub stopped (it replaces
// the DB under it), and `up` starts a local loopback relay + hub in one command.
import { spawn } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { home } from "./home.ts";
import { adminRequest } from "./admin-socket.ts";
import { BackupError, restore } from "./backup.ts";
import { buildDiagnosticsBundle, formatDiagnoseSummary } from "./diagnostics/bundle.ts";
import { renderUnicodeCompact } from "uqr";
import { shortFingerprint } from "./link/keys.ts";
import type { InviteRes } from "../../protocol/api/devices.ts";
import type { Device } from "../../protocol/api/entities.ts";
import { UT_PAIR_LINK_PREFIX } from "../../protocol/pair.ts";
import { importCmd, parseImport, type ImportCmd, type ImportIo } from "./import/cli.ts";
import { configCmd, parseConfig, type ConfigCmd } from "./config/cli.ts";
import { startLocalUp } from "./up.ts";

export type Cmd =
  | { cmd: "up"; home?: string; port?: number; noPair: boolean }
  | { cmd: "status" }
  | { cmd: "diagnose"; bundle: boolean; outFile?: string }
  | { cmd: "restore"; file: string; identity: string; force: boolean }
  | { cmd: "pair"; role: "client" | "node"; phone?: boolean }
  | { cmd: "devices" }
  | { cmd: "devices-rm"; id: string }
  | { cmd: "later"; name: string; wave: string }
  | ImportCmd
  | ConfigCmd
  | { cmd: "kb"; args: string[] }
  | { cmd: "help" };

export class Usage extends Error {}

const USAGE = `ut <命令>
  up [--home <目录>] [--port <n>] [--no-pair]  本机一键启动（回环中继 + 主节点 + 一次性配对链接）
  status                                    版本、提交、协议、主公钥指纹、中继、数据库版本
  diagnose [--bundle [路径]]                 离线诊断摘要，或导出已脱敏的诊断包 JSON
  restore <文件> --identity <私钥文件> [--force]  从备份恢复到 $UT_HOME（hub 要先停）
  pair [--node | --phone]                   配对码（二维码 + 链接，10 分钟、用一次）；--phone 带远端中继地址
  devices [rm <id>]                         列出设备；删一台（id 前 6 位以上）
  chat                                      W3
  upgrade --ref <sha>                       W4
  import config --pick --old-home <目录>     逐个文件看旧 config 和这里的差异，带、不带、改了再带
  import plan --old-db <副本> [--old-home <目录>] [--days N]   只数条数，估成本和时长
  import run --old-db <副本> --old-home <目录> [--days N] [--accept-cost <美元>] [--no-wait]
                                            重建（要先 plan；超过 import.max_usd 要 --accept-cost）
  import status                             导入进度
  import verify --old-db <副本> [--old-home <目录>]   对账表，只出数字
  config show <文件>                         看 config/ 里的一个文件
  config edit <文件>                         用 $EDITOR 改，和客户端的编辑器同一条存法；放宽的要确认
  kb <ingest|compact|recover|...>           管理本机知识库（扫描、压缩回收 WAL、崩溃恢复、只读检索等）`;

const LATER: Record<string, string> = { chat: "W3", upgrade: "W4" };

export function parseArgs(argv: string[]): Cmd {
  const [cmd, ...rest] = argv;
  if (!cmd || cmd === "help" || cmd === "--help" || cmd === "-h") return { cmd: "help" };
  if (cmd === "up") {
    let dir: string | undefined;
    let port: number | undefined;
    let noPair = false;
    for (let i = 0; i < rest.length; i++) {
      const a = rest[i]!;
      if (a === "--no-pair") noPair = true;
      else if (a === "--home") {
        dir = rest[++i];
        if (!dir || dir.startsWith("-")) throw new Usage("--home 后面要跟目录路径");
      } else if (a === "--port") {
        const raw = rest[++i];
        if (!raw || !/^\d+$/.test(raw)) throw new Usage("--port 后面要跟 0–65535 的端口号");
        const n = Number(raw);
        if (!Number.isInteger(n) || n < 0 || n > 65535) throw new Usage("--port 必须在 0–65535 之间");
        port = n;
      } else {
        throw new Usage(`up 不认识的参数 ${a}`);
      }
    }
    return { cmd: "up", ...(dir !== undefined ? { home: dir } : {}), ...(port !== undefined ? { port } : {}), noPair };
  }
  if (cmd === "status") {
    if (rest.length) throw new Usage("status 不带参数");
    return { cmd: "status" };
  }
  if (cmd === "diagnose") {
    let bundle = false;
    let outFile: string | undefined;
    for (let i = 0; i < rest.length; i++) {
      const a = rest[i]!;
      if (a === "--bundle") {
        if (bundle) throw new Usage("diagnose 只能指定一次 --bundle");
        bundle = true;
        const next = rest[i + 1];
        if (next && !next.startsWith("-")) {
          outFile = next;
          i++;
        }
      } else if (a.startsWith("--bundle=")) {
        if (bundle) throw new Usage("diagnose 只能指定一次 --bundle");
        bundle = true;
        const val = a.slice("--bundle=".length);
        if (!val) throw new Usage("--bundle= 后面要跟文件路径");
        outFile = val;
      } else {
        throw new Usage(`diagnose 不认识的参数 ${a}`);
      }
    }
    return { cmd: "diagnose", bundle, ...(outFile !== undefined ? { outFile } : {}) };
  }
  if (cmd === "restore") {
    let file: string | undefined, identity: string | undefined, force = false;
    for (let i = 0; i < rest.length; i++) {
      const a = rest[i]!;
      if (a === "--force") force = true;
      else if (a === "--identity" || a === "-i") { identity = rest[++i]; if (!identity) throw new Usage("--identity 后面要跟私钥文件"); }
      else if (a.startsWith("-")) throw new Usage(`不认识的选项 ${a}`);
      else if (file) throw new Usage("只能给一个备份文件");
      else file = a;
    }
    if (!file) throw new Usage("restore 要给备份文件");
    if (!identity) throw new Usage("restore 要 --identity <私钥文件>（age 私钥，AGE-SECRET-KEY-…）");
    return { cmd: "restore", file, identity, force };
  }
  if (cmd === "pair") {
    if (rest.length > 1 || rest.some((a) => a !== "--node" && a !== "--phone")) throw new Usage("pair 只认 --node 或 --phone");
    return rest[0] === "--phone" ? { cmd: "pair", role: "client", phone: true } : { cmd: "pair", role: rest.length ? "node" : "client" };
  }
  if (cmd === "devices") {
    if (!rest.length) return { cmd: "devices" };
    if (rest[0] === "rm" && rest.length === 2) return { cmd: "devices-rm", id: rest[1]! };
    throw new Usage("devices 或 devices rm <id>");
  }
  if (cmd === "import") return parseImport(rest, (m) => new Usage(m));
  if (cmd === "config") return parseConfig(rest, (m) => new Usage(m));
  if (cmd === "kb") return { cmd: "kb", args: rest };
  if (cmd === "upgrade") {
    if (rest[0] !== "--ref" || !rest[1] || rest.length !== 2) throw new Usage("upgrade --ref <sha>");
  } else if (cmd === "chat") {
    if (rest.length) throw new Usage("chat 不带参数");
  } else throw new Usage(`不认识的命令 ${cmd}`);
  return { cmd: "later", name: cmd, wave: LATER[cmd]! };
}

async function hubAnswers(runDir: string): Promise<boolean> {
  try { await adminRequest(runDir, "GET", "/api/v1/status"); return true; } catch { return false; }
}

type Print = (s: string) => unknown;

/** One request to the running hub; prints the hub's error and returns undefined on anything but 200. */
async function admin(err: Print, method: "GET" | "POST" | "DELETE", path: string, body?: unknown): Promise<unknown> {
  try {
    const r = await adminRequest(home().run, method, path, body);
    if (r.status === 200) return r.body;
    err((r.body as { error?: string })?.error ?? `hub 回了 ${r.status}`);
  } catch (e) { err(String((e as Error).message)); }
  return undefined;
}
export async function run(argv: string[], out: Print = (s) => process.stdout.write(s + "\n"), err: Print = (s) => process.stderr.write(s + "\n"), io?: ImportIo): Promise<number> {
  let c: Cmd;
  try { c = parseArgs(argv); } catch (e) {
    if (!(e instanceof Usage)) throw e;
    err(`${e.message}\n\n${USAGE}`);
    return 2;
  }
  switch (c.cmd) {
    case "help": out(USAGE); return 0;
    case "later": err(`ut ${c.name}: not yet (${c.wave})`); return 3;
    case "import": return importCmd(c, { out, err, admin: (m, p, b) => admin(err, m, p, b), io });
    case "config": return configCmd(c, { out, err, ...(io ? { io } : {}) });
    case "kb": {
      const kbCliPath = fileURLToPath(new URL("../../kb/src/cli.ts", import.meta.url));
      const isRawStdio = c.args.includes("mcp") || c.args.includes("serve");
      return new Promise<number>((resolveCode) => {
        let settled = false;
        const finish = (code: number) => {
          if (settled) return;
          settled = true;
          resolveCode(code);
        };
        const child = spawn(process.execPath, [kbCliPath, ...c.args], {
          stdio: isRawStdio ? "inherit" : ["inherit", "pipe", "pipe"],
        });
        if (!isRawStdio) {
          let outBuf = "";
          let errBuf = "";
          child.stdout?.on("data", (chunk: Buffer) => { outBuf += chunk.toString("utf8"); });
          child.stderr?.on("data", (chunk: Buffer) => { errBuf += chunk.toString("utf8"); });
          child.once("close", (code) => {
            if (settled) return;
            const trimmedOut = outBuf.replace(/\n$/, "");
            const trimmedErr = errBuf.replace(/\n$/, "");
            if (trimmedOut) out(trimmedOut);
            if (trimmedErr) err(trimmedErr);
            finish(code ?? 1);
          });
        } else {
          child.once("close", (code) => finish(code ?? 1));
        }
        child.once("error", (e) => {
          if (settled) return;
          err(`ut kb 执行失败：${e.message}`);
          finish(1);
        });
      });
    }
    case "up": {
      let handle;
      try {
        handle = await startLocalUp({ home: c.home, port: c.port, noPair: c.noPair });
      } catch (e) {
        err(`ut up 启动失败：${String((e as Error)?.message ?? e)}`);
        return 1;
      }
      out([
        "UnTread 本机主节点已启动（纯回环模式，免服务器）：",
        `  数据目录  ${handle.home.root}`,
        `  本地中继  ${handle.relayUrl}`,
        `  主公钥    ${shortFingerprint(handle.hubFingerprint)}`,
      ].join("\n"));
      if (handle.pairLink) {
        out("");
        out(renderUnicodeCompact(handle.pairLink, { border: 2 }));
        out(handle.pairLink);
        const until = handle.pairExpires ? `（到 ${new Date(handle.pairExpires).toLocaleString()}）` : "";
        out(`\n打开 UnTread 桌面端或 App，扫码或粘贴上方链接即可配对连接。10 分钟内有效${until}，只能用一次。`);
      }
      out("运行中，按 Ctrl+C 优雅停止。");
      await new Promise<void>((resolve) => {
        const onSig = () => {
          process.off("SIGINT", onSig);
          process.off("SIGTERM", onSig);
          resolve();
        };
        process.on("SIGINT", onSig);
        process.on("SIGTERM", onSig);
      });
      out("正在停止 UnTread 本机主节点与本地中继…");
      await handle.stop();
      return 0;
    }
    case "status": {
      try {
        const r = await adminRequest(home().run, "GET", "/api/v1/status");
        if (r.status !== 200) { err(`hub 回了 ${r.status}`); return 1; }
        const s = r.body as Record<string, any>;
        out([
          `版本      ${s.version}`,
          `提交      ${s.hub_sha}`,
          `协议      ${s.protocol?.current}（最低 ${s.protocol?.min}）`,
          `主公钥    ${s.hub_key_fingerprint ? shortFingerprint(s.hub_key_fingerprint) : "还没有"}`,
          ...(s.hub_pk ? [`          relay.yaml 的 hub_pk: ${s.hub_pk}（公钥，不是秘密）`] : []),
          `中继      ${!s.relay ? "?" : !s.relay.enabled ? "关（console.yaml relay.enabled）" : s.relay.connected ? "开，已连上" : "开，没连上"}`,
          ...(s.relay?.remote?.enabled ? [`远端中继  ${s.relay.remote.connected ? "开，已连上" : "开，没连上"}`] : []),
          `启动于    ${new Date(Number(s.started_at)).toISOString()}`,
          `数据库    v${s.db_version}`,
        ].join("\n"));
        return 0;
      } catch (e) { err(String((e as Error).message)); return 1; }
    }
    case "diagnose": {
      let h;
      try {
        h = home();
      } catch (e) {
        err(String((e as Error)?.message ?? e));
        return 1;
      }
      const built = buildDiagnosticsBundle({ dataDir: h.root, dbPath: h.db });
      if (!c.bundle) {
        out(formatDiagnoseSummary(built.bundle));
        return 0;
      }
      const target = c.outFile ? resolve(c.outFile) : resolve(process.cwd(), built.filename);
      try {
        mkdirSync(dirname(target), { recursive: true });
        writeFileSync(target, built.json, { encoding: "utf8", mode: 0o600 });
      } catch (e) {
        err(`诊断包写入失败：${String((e as Error)?.message ?? e)}`);
        return 1;
      }
      out(
        `已导出脱敏诊断包：${target}（${built.bytes} bytes，${built.bundle.logs.length} 条日志，${built.bundle.problems.length} 类问题；已脱敏 $HOME 与密钥）`,
      );
      return 0;
    }
    case "pair": {
      const r = await admin(err, "POST", "/api/v1/devices/invites", { role: c.role, ...(c.phone ? { device: "phone" } : {}) });
      if (!r) return 1;
      const inv = r as InviteRes;
      const link = `${UT_PAIR_LINK_PREFIX}${inv.code}`;
      // the QR is the link itself; the link is a password for 10 minutes, so it goes to this terminal and nowhere else
      out(renderUnicodeCompact(link, { border: 2 }));
      out(link);
      out(`\n${c.role === "node" ? "节点：ut-node pair '<链接>'。" : "用 UnTread 桌面端或 App 扫码，或直接粘贴链接。"}10 分钟内有效（到 ${new Date(inv.expires).toLocaleString()}），只能用一次。`);
      if (!inv.relay_enabled) out(`注意：中继还没开（console.yaml ${inv.relay_kind === "remote" ? "relay.remote.enabled" : "relay.enabled"}），现在用这个码连不上。`);
      return 0;
    }
    case "devices": {
      const r = await admin(err, "GET", "/api/v1/devices");
      if (!r) return 1;
      const list = (r as { devices: Device[] }).devices;
      if (!list.length) { out("还没有配对过的设备。ut pair 出一个码。"); return 0; }
      out("id        名字（自称）            平台      角色    最近");
      for (const d of list) out(`${d.id.slice(0, 8)}  ${d.name.padEnd(20).slice(0, 20)}  ${(d.platform ?? "").padEnd(8)}  ${d.role.padEnd(6)}  ${d.last_seen ? new Date(d.last_seen).toLocaleString() : "没连过"}${d.last_ip_masked ? `  ${d.last_ip_masked}` : ""}`);
      return 0;
    }
    case "devices-rm": {
      const r = await admin(err, "DELETE", `/api/v1/devices/${encodeURIComponent(c.id.toLowerCase())}`);
      if (!r) return 1;
      const x = r as { id: string; name: string; channels: number; dropped: number; runs: number };
      out(`删了「${x.name}」（${x.id.slice(0, 8)}）：断开 ${x.channels} 条连接，作废 ${x.dropped} 条排队输入，停了 ${x.runs} 个 run。`);
      return 0;
    }
    case "restore": {
      const h = home();
      if (await hubAnswers(h.run)) { err("hub 还在跑。先停掉 hub 再恢复。"); return 1; }
      try {
        const r = await restore(c.file, c.identity, h, { force: c.force });
        out(`恢复好了：${r.day} 的备份，${r.parts} 个部分。${r.movedAside ? `原来的东西在 ${r.movedAside}。` : ""}`);
        return 0;
      } catch (e) {
        if (e instanceof BackupError) { err(e.message); return 1; }
        throw e;
      }
    }
  }
}

if (import.meta.main) process.exitCode = await run(process.argv.slice(2));
