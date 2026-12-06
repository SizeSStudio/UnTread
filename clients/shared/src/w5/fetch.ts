// W5 reads (GET /api/v1/…, protocol/api/ledgers.ts, itself.ts): ask, parse with the contract's schema, and put rows of
// stream entities into the store so the optimistic layer and later `ev` frames act on the same copy. A body that
// doesn't fit the schema is refused rather than shown half-understood. Plain TS (tests).
import type { z } from "zod";
import type { Res, Req } from "../../../../protocol/frames.ts";
import { CitiesRes, LensPreviewRes, MirrorRes, type LensPreviewReq } from "../../../../protocol/api/ledgers.ts";
import type { EntityName, Store } from "../store/store.ts";

export interface ReadConn {
  readonly live: boolean;
  request(method: Req["method"], path: string, opts?: { query?: Record<string, string> }): Promise<Res>;
}

export interface PostConn {
  readonly live: boolean;
  request(method: Req["method"], path: string, opts?: { body?: unknown }): Promise<Res>;
}

export type Got<T> = { ok: true; data: T } | { ok: false; status: number; error: string };

/** drop empty query values (the hub's defaults apply) */
export function cleanQuery(q: Record<string, string | number | undefined | null> | undefined): Record<string, string> | undefined {
  if (!q) return undefined;
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(q)) if (v !== undefined && v !== null && v !== "") out[k] = String(v);
  return Object.keys(out).length ? out : undefined;
}

export async function getParsed<S extends z.ZodType>(conn: ReadConn, path: string, schema: S, query?: Record<string, string | number | undefined | null>): Promise<Got<z.infer<S>>> {
  if (!conn.live) return { ok: false, status: 0, error: "没连上主" };
  let res: Res;
  try { res = await conn.request("GET", path, { query: cleanQuery(query) }); } catch { return { ok: false, status: 0, error: "断了" }; }
  if (res.status === 404) return { ok: false, status: 404, error: "主上还没有这个（W5 的主那块合进来之后才有）" };
  if (res.status !== 200) {
    const e = (res.body as { error?: unknown } | null)?.error;
    return { ok: false, status: res.status, error: typeof e === "string" ? e.slice(0, 300) : `主回了 ${res.status}` };
  }
  const p = schema.safeParse(res.body);
  return p.success ? { ok: true, data: p.data } : { ok: false, status: 200, error: "主回的和协议对不上" };
}

/** rows of a stream entity from a GET answer: into the store at the answer's seq (an `ev` newer than it wins) */
export function intoStore(store: Store, entity: EntityName, rows: readonly unknown[], seq?: number): void {
  for (const r of rows) store.current(entity, r, seq);
}

/** A POST that writes nothing (imports/preview, config form/preview, lenses/preview): no client_op_id, not in WRITES. */
export async function postParsed<S extends z.ZodType>(conn: PostConn, path: string, body: unknown, schema: S): Promise<Got<z.infer<S>>> {
  if (!conn.live) return { ok: false, status: 0, error: "没连上主" };
  let res: Res;
  try { res = await conn.request("POST", path, { body }); } catch { return { ok: false, status: 0, error: "断了" }; }
  if (res.status !== 200) {
    const e = (res.body as { error?: unknown } | null)?.error;
    return { ok: false, status: res.status, error: typeof e === "string" ? e.slice(0, 300) : `主回了 ${res.status}` };
  }
  const p = schema.safeParse(res.body);
  return p.success ? { ok: true, data: p.data } : { ok: false, status: 200, error: "主回的和协议对不上" };
}

/** POST /api/v1/lenses/preview — instant deterministic chart preview (writes nothing). */
export function previewLens(
  conn: PostConn,
  req: z.input<typeof LensPreviewReq>,
): Promise<Got<z.infer<typeof LensPreviewRes>>> {
  return postParsed(conn, "/api/v1/lenses/preview", req, LensPreviewRes);
}

/** GET /api/v1/lenses/cities — lookup birth cities and traditional shichen options. */
export function fetchCities(
  conn: ReadConn,
  query?: string | { q?: string; limit?: number },
): Promise<Got<z.infer<typeof CitiesRes>>> {
  const q = typeof query === "string"
    ? (query.trim() ? { q: query.trim() } : undefined)
    : query;
  return getParsed(conn, "/api/v1/lenses/cities", CitiesRes, q);
}

/** GET /api/v1/lenses/mirror — fetch First-Impression Mirror hypotheses and natal charts. */
export function fetchMirror(conn: ReadConn): Promise<Got<z.infer<typeof MirrorRes>>> {
  return getParsed(conn, "/api/v1/lenses/mirror", MirrorRes);
}
