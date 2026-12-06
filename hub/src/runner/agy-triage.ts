// Warm headless Antigravity (`agy --input-format stream-json --output-format stream-json`) pool
// for high-frequency triage, commitment checks, and lightweight structured ledger extraction
// using Gemini 4 Hydrogen (or any configured agy model) under the user's official subscription.
import { spawn, type ChildProcess } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { buildAgyChildEnv } from "../../../executors/acp-wire.ts";
import { harnessConf } from "../config/load.ts";
import { CHECK_SYSTEM, parseCheck, type CommitChecker } from "../commit-check.ts";
import { jsonOf, type TierCall } from "../triage/complete.ts";
import { log } from "../log.ts";

const IDLE_MS = 10 * 60_000;

interface PendingTurn {
  resolve: (text: string) => void;
  reject: (e: Error) => void;
  timer: ReturnType<typeof setTimeout>;
}

interface WarmWorker {
  key: string;
  model: string;
  proc: ChildProcess;
  closed: boolean;
  stderr: string[];
  queue: Promise<void>;
  current: PendingTurn | null;
  idleTimer?: ReturnType<typeof setTimeout>;
}

function flattenUser(user: string | unknown[]): string {
  if (typeof user === "string") return user;
  if (!Array.isArray(user)) return String(user ?? "");
  return user
    .map((b) => {
      if (typeof b === "string") return b;
      if (b && typeof b === "object" && "text" in b && typeof (b as { text?: unknown }).text === "string") return (b as { text: string }).text;
      return JSON.stringify(b);
    })
    .join("\n");
}

function composePrompt(system: string, user: string | unknown[], json?: boolean): string {
  const parts = [
    "【任务指令】",
    system.trim(),
    "",
    "【待处理输入】",
    flattenUser(user).trim(),
  ];
  if (json !== false) {
    parts.push("", "【输出要求】不要调用任何工具，严格只输出一个合法 JSON，不要附带额外解释。");
  }
  return parts.join("\n");
}

export class AgyTriagePool {
  readonly #workDir: string;
  readonly #spawn: typeof spawn;
  readonly #idleMs: number;
  #workers = new Map<string, WarmWorker>();

  constructor(rootDir: string, opts: { spawnFn?: typeof spawn; idleMs?: number } = {}) {
    this.#workDir = join(rootDir, "agy-triage");
    this.#spawn = opts.spawnFn ?? spawn;
    this.#idleMs = opts.idleMs ?? IDLE_MS;
    mkdirSync(this.#workDir, { recursive: true });
    writeFileSync(
      join(this.#workDir, "AGENTS.md"),
      "你是 UnTread 后台结构化分拣与核查助手。收到每条消息后直接给出结果，不调用任何文件或终端工具；要求 JSON 时严格只输出合法 JSON。",
      "utf8",
    );
  }

  async prompt(model: string, content: string, timeoutMs = 90_000): Promise<string> {
    const cfg = harnessConf();
    const binary = cfg.binary || "agy";
    const key = `${binary}::${model}::${cfg.sandbox ? "sb" : "nosb"}`;
    const w = this.#ensureWorker(key, binary, model, cfg.sandbox);
    if (w.idleTimer) { clearTimeout(w.idleTimer); w.idleTimer = undefined; }

    let out = "";
    const run = w.queue.then(async () => {
      if (w.closed) throw new Error("agy triage worker closed");
      out = await new Promise<string>((resolve, reject) => {
        const timer = setTimeout(() => {
          if (w.current) w.current = null;
          this.#drop(key);
          reject(new Error(`agy triage timed out after ${timeoutMs}ms`));
        }, timeoutMs);
        timer.unref();
        w.current = { resolve, reject, timer };
        try {
          w.proc.stdin!.write(JSON.stringify({ event: "user", message: { content } }) + "\n");
        } catch (e) {
          clearTimeout(timer);
          w.current = null;
          reject(e as Error);
        }
      });
    });
    w.queue = run.catch(() => {});
    try {
      await run;
      return out;
    } finally {
      if (!w.closed) {
        w.idleTimer = setTimeout(() => this.#drop(key), this.#idleMs);
        w.idleTimer.unref();
      }
    }
  }

  close() {
    for (const k of [...this.#workers.keys()]) this.#drop(k);
  }

  #ensureWorker(key: string, binary: string, model: string, sandbox: boolean): WarmWorker {
    const cur = this.#workers.get(key);
    if (cur && !cur.closed) return cur;

    const args = [
      "--input-format", "stream-json",
      "--output-format", "stream-json",
      "--model", model,
      "--disable-slash-commands",
    ];
    if (sandbox) args.push("--sandbox");

    const proc = this.#spawn(binary, args, {
      cwd: this.#workDir,
      stdio: ["pipe", "pipe", "pipe"],
      env: buildAgyChildEnv(),
    });
    const w: WarmWorker = { key, model, proc, closed: false, stderr: [], queue: Promise.resolve(), current: null };
    this.#workers.set(key, w);

    proc.stderr?.on("data", (d) => {
      w.stderr.push(String(d));
      if (w.stderr.length > 30) w.stderr.shift();
    });

    const rl = createInterface({ input: proc.stdout! });
    rl.on("line", (line) => {
      const raw = line.trim();
      if (!raw) return;
      let ev: any;
      try { ev = JSON.parse(raw); } catch { return; }
      if (ev.event === "result" && w.current) {
        const curTurn = w.current;
        w.current = null;
        clearTimeout(curTurn.timer);
        if (ev.result?.status && ev.result.status !== "SUCCESS") {
          curTurn.reject(new Error(String(ev.result.error ?? `agy status ${ev.result.status}`)));
        } else {
          curTurn.resolve(String(ev.result?.response ?? ""));
        }
      }
    });

    proc.on("exit", (code, signal) => {
      w.closed = true;
      if (w.current) {
        const curTurn = w.current;
        w.current = null;
        clearTimeout(curTurn.timer);
        curTurn.reject(new Error(`agy triage exited (${signal ?? code ?? "unknown"}) ${w.stderr.join("").slice(-240)}`));
      }
      if (this.#workers.get(key) === w) this.#workers.delete(key);
    });
    return w;
  }

  #drop(key: string) {
    const w = this.#workers.get(key);
    if (!w) return;
    this.#workers.delete(key);
    w.closed = true;
    if (w.idleTimer) { clearTimeout(w.idleTimer); w.idleTimer = undefined; }
    if (w.current) {
      const cur = w.current;
      w.current = null;
      clearTimeout(cur.timer);
      cur.reject(new Error("agy triage worker dropped"));
    }
    try { w.proc.stdin?.end(); } catch { /* ignore */ }
    try { w.proc.kill("SIGTERM"); } catch { /* ignore */ }
  }
}

export function agyComplete(pool: AgyTriagePool, timeoutMs = 120_000): TierCall {
  return async (o) => {
    const cfg = harnessConf();
    const model =
      o.tier === "light" || o.tier === "bulk"
        ? cfg.tier_models[o.tier] || cfg.triage_model || "gemini-4-hydrogen-low"
        : o.tier === "work"
          ? cfg.tier_models.work || "gemini-4-carbon-medium"
          : o.tier === "chat"
            ? cfg.tier_models.chat || `${cfg.model || "gemini-4-neon"}-${cfg.thought_level || "high"}`
            : cfg.tier_models.expert || `${cfg.model || "gemini-4-neon"}-high`;
    const text = await pool.prompt(model, composePrompt(o.system, o.user, o.json), timeoutMs);
    log("agy-triage", "completed", { tier: o.tier, model, requester: o.requester ?? "triage", chars: text.length });
    return o.json === false ? text : jsonOf(text);
  };
}

export function agyCommitChecker(pool: AgyTriagePool, timeoutMs = 60_000): CommitChecker {
  return async (draft) => {
    const cfg = harnessConf();
    const model = cfg.triage_model || "gemini-4-hydrogen-low";
    const text = await pool.prompt(model, composePrompt(CHECK_SYSTEM, draft, true), timeoutMs);
    return parseCheck(text);
  };
}
