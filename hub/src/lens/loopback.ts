// Strict loopback-only URL validator for local Ollama / OpenAI-compatible lens backends (DESIGN §参3).
// Guarantees zero external network egress:
//   - http: protocol only (no https:, file:, etc.)
//   - no embedded userinfo (username / password)
//   - hostname must pass isLoopbackHost() AND valid IPv4/IPv6 loopback form
//   - dns.lookup(hostname, { all: true }) must resolve EVERY IP to 127.x.x.x or ::1
import { lookup as dnsLookup } from "node:dns/promises";
import { isIP } from "node:net";
import { isLoopbackHost } from "../models-probe.ts";

export interface LoopbackLookupRecord {
  address: string;
  family?: number;
}

export type LoopbackDnsLookup = (
  hostname: string,
  options: { all: true },
) => Promise<LoopbackLookupRecord[]>;

/** True only when `rawIp` is a real IPv4 loopback (127.0.0.0/8) or IPv6 loopback (::1 / ::ffff:127.x.y.z). */
export function isLoopbackIp(rawIp: string): boolean {
  const ip = rawIp.trim().toLowerCase().replace(/^\[|\]$/g, "").replace(/%.*$/, "");
  if (!ip) return false;
  if (ip === "::1") return true;
  if (ip.startsWith("::ffff:")) {
    const v4 = ip.slice(7);
    return isIP(v4) === 4 && v4.startsWith("127.");
  }
  return isIP(ip) === 4 && ip.startsWith("127.");
}

/**
 * Synchronous structural validation for a local loopback HTTP URL.
 * Returns null when valid, or a Chinese user-facing error message when rejected.
 */
export function loopbackUrlError(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return "本地回环端点地址不能为空";
  let u: URL;
  try {
    u = new URL(trimmed);
  } catch {
    return "本地回环端点 URL 格式无效";
  }
  if (u.protocol !== "http:") {
    return "本地回环端点仅允许 http:// 协议（禁止 https 或其他协议）";
  }
  if (u.username || u.password) {
    return "本地回环端点 URL 严禁包含用户名或密码";
  }
  const bare = u.hostname.toLowerCase().replace(/^\[|\]$/g, "");
  if (!isLoopbackHost(u.hostname)) {
    return "本地回环端点仅允许 localhost、127.x.x.x 或 [::1]，禁止外网或局域网地址";
  }
  if (bare !== "localhost" && !isLoopbackIp(bare)) {
    return "本地回环端点主机名不是合法回环地址";
  }
  return null;
}

/**
 * Strict async validator combining structural checks with DNS resolution verification.
 * Every resolved IP address MUST be 127.x.x.x or ::1 (zero external egress).
 */
export async function assertLoopbackUrl(
  raw: string,
  opts?: { lookup?: LoopbackDnsLookup },
): Promise<URL> {
  const err = loopbackUrlError(raw);
  if (err) throw new Error(err);
  const u = new URL(raw.trim());
  const bare = u.hostname.replace(/^\[|\]$/g, "");
  const lookupFn: LoopbackDnsLookup = opts?.lookup ?? ((host, o) => dnsLookup(host, o));
  let records: LoopbackLookupRecord[];
  try {
    records = await lookupFn(bare, { all: true });
  } catch (e) {
    throw new Error(`本地回环端点 DNS 解析失败：${String((e as Error)?.message ?? e).slice(0, 160)}`);
  }
  if (!Array.isArray(records) || records.length === 0) {
    throw new Error("本地回环端点未解析到任何回环 IP，已拒绝连接");
  }
  for (const rec of records) {
    if (!rec || typeof rec.address !== "string" || !isLoopbackIp(rec.address)) {
      throw new Error(`本地回环端点解析到非回环 IP（${rec?.address ?? "unknown"}），已拒绝外连`);
    }
  }
  return u;
}
