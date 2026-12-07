// Zero-dependency Node >= 24 AWS Signature Version 4 signer for S3 / RustFS.
// Uses only node:crypto built-ins; erasable TypeScript only.
import { createHash, createHmac } from "node:crypto";

export const EMPTY_SHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

export function sha256Hex(data: Buffer | Uint8Array | string): string {
  return createHash("sha256").update(data).digest("hex");
}

function hmacSha256(key: Buffer | string, data: string): Buffer {
  return createHmac("sha256", key).update(data, "utf8").digest();
}

/** RFC 3986 percent-encoding (encodes unreserved exclusions including ! ' ( ) *). */
export function rfc3986Encode(value: string): string {
  return encodeURIComponent(value).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
}

/** Canonicalize URI path by RFC 3986-encoding each segment while preserving `/`. */
export function canonicalUri(pathname: string): string {
  if (!pathname || pathname === "/") return "/";
  const normalized = pathname.startsWith("/") ? pathname : `/${pathname}`;
  return normalized
    .split("/")
    .map((seg) => {
      if (!seg) return "";
      let decoded = seg;
      try {
        decoded = decodeURIComponent(seg);
      } catch {
        // Keep raw segment if it contains literal `%` not forming a valid escape.
      }
      return rfc3986Encode(decoded);
    })
    .join("/");
}

function compareCodePoints(a: string, b: string): number {
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

/** Canonicalize query parameters sorted by RFC 3986-encoded key then value (code-point order). */
export function canonicalQueryString(params: URLSearchParams | Iterable<[string, string]>): string {
  const pairs: Array<[string, string]> = [];
  for (const [k, v] of params) {
    pairs.push([rfc3986Encode(k), rfc3986Encode(v)]);
  }
  pairs.sort((a, b) => compareCodePoints(a[0], b[0]) || compareCodePoints(a[1], b[1]));
  return pairs.map(([k, v]) => `${k}=${v}`).join("&");
}

export function formatAmzDate(date: Date = new Date()): { amzDate: string; dateStamp: string } {
  const pad2 = (n: number) => String(n).padStart(2, "0");
  const y = String(date.getUTCFullYear()).padStart(4, "0");
  const mo = pad2(date.getUTCMonth() + 1);
  const d = pad2(date.getUTCDate());
  const h = pad2(date.getUTCHours());
  const mi = pad2(date.getUTCMinutes());
  const s = pad2(date.getUTCSeconds());
  const dateStamp = `${y}${mo}${d}`;
  return { dateStamp, amzDate: `${dateStamp}T${h}${mi}${s}Z` };
}

export function deriveSigningKey(
  secretKey: string,
  dateStamp: string,
  region: string,
  service = "s3",
): Buffer {
  const kDate = hmacSha256(`AWS4${secretKey}`, dateStamp);
  const kRegion = hmacSha256(kDate, region);
  const kService = hmacSha256(kRegion, service);
  return hmacSha256(kService, "aws4_request");
}

export interface SignS3RequestOpts {
  method: string;
  url: string | URL;
  region: string;
  accessKey: string;
  secretKey: string;
  payloadSha256: string;
  headers?: Record<string, string | undefined>;
  date?: Date;
}

export interface SignedS3Request {
  /** HTTP request headers ready for fetch() (excludes Host, which fetch derives from URL). */
  headers: Record<string, string>;
  /** Exact Host value signed in canonical headers. */
  host: string;
  amzDate: string;
  signedHeaders: string;
  canonicalRequest: string;
  stringToSign: string;
  signature: string;
  authorization: string;
}

function normalizeHeaderValue(v: string): string {
  return v.trim().replace(/\s+/g, " ");
}

/** Sign an S3 HTTP request using AWS Signature Version 4. */
export function signS3Request(opts: SignS3RequestOpts): SignedS3Request {
  const urlObj = typeof opts.url === "string" ? new URL(opts.url) : opts.url;
  const method = opts.method.toUpperCase();
  const { amzDate, dateStamp } = formatAmzDate(opts.date ?? new Date());
  const host = urlObj.host;

  const canonicalMap = new Map<string, string>();
  const wireHeaders: Record<string, string> = {};

  if (opts.headers) {
    for (const [rawKey, rawVal] of Object.entries(opts.headers)) {
      if (rawVal === undefined) continue;
      const key = rawKey.toLowerCase().trim();
      if (!key || key === "authorization") continue;
      const val = normalizeHeaderValue(rawVal);
      if (key === "host") continue;
      canonicalMap.set(key, val);
      wireHeaders[key] = val;
    }
  }

  canonicalMap.set("host", host);
  canonicalMap.set("x-amz-content-sha256", opts.payloadSha256);
  canonicalMap.set("x-amz-date", amzDate);

  wireHeaders["x-amz-content-sha256"] = opts.payloadSha256;
  wireHeaders["x-amz-date"] = amzDate;

  const sortedHeaderKeys = [...canonicalMap.keys()].sort(compareCodePoints);
  const canonicalHeaders = sortedHeaderKeys.map((k) => `${k}:${canonicalMap.get(k)!}\n`).join("");
  const signedHeaders = sortedHeaderKeys.join(";");

  const canonicalRequest = [
    method,
    canonicalUri(urlObj.pathname),
    canonicalQueryString(urlObj.searchParams),
    canonicalHeaders,
    signedHeaders,
    opts.payloadSha256,
  ].join("\n");

  const credentialScope = `${dateStamp}/${opts.region}/s3/aws4_request`;
  const stringToSign = [
    "AWS4-HMAC-SHA256",
    amzDate,
    credentialScope,
    sha256Hex(canonicalRequest),
  ].join("\n");

  const signingKey = deriveSigningKey(opts.secretKey, dateStamp, opts.region, "s3");
  const signature = hmacSha256(signingKey, stringToSign).toString("hex");
  const authorization = `AWS4-HMAC-SHA256 Credential=${opts.accessKey}/${credentialScope}, SignedHeaders=${signedHeaders}, Signature=${signature}`;

  wireHeaders["authorization"] = authorization;

  return {
    headers: wireHeaders,
    host,
    amzDate,
    signedHeaders,
    canonicalRequest,
    stringToSign,
    signature,
    authorization,
  };
}
