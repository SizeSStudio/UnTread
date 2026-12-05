// Controlled read-only local files over Noise NK (/api/v1/local-file): the same defenses as /api/v1/local-image,
// widened from images to the text an agent writes for me to read — markdown, HTML and plain text (2026-12-06).
import { z } from "zod";
import { LOCAL_IMAGE_MIMES } from "./local-image.ts";
import { BLOB_CHUNK } from "./read.ts";

export { BLOB_CHUNK };

const uint = z.string().regex(/^\d{1,15}$/);

/** markdown and plain text (5 MiB); HTML matches the agent-HTML blob cap (clients/shared html/pull.ts HTML_MAX). */
export const LOCAL_TEXT_MAX_BYTES = 5 * 1024 * 1024;
export const LOCAL_HTML_MAX_BYTES = 20 * 1024 * 1024;

export const LOCAL_FILE_TEXT_MIMES = ["text/markdown", "text/html", "text/plain"] as const;
export const LOCAL_FILE_MIMES = [...LOCAL_FILE_TEXT_MIMES, ...LOCAL_IMAGE_MIMES] as const;
export type LocalFileMime = (typeof LOCAL_FILE_MIMES)[number];

export const LOCAL_FILE_KINDS = ["markdown", "html", "text", "image"] as const;
export type LocalFileKind = (typeof LOCAL_FILE_KINDS)[number];

/**
 * GET /api/v1/local-file?path=&offset=&len=&if_match=&task=
 * Chunked at most BLOB_CHUNK raw bytes per answer. The first chunk (offset 0, `len=0` is a cheap probe) checks the
 * whole file and carries its sha256, so a client can serve its cache without pulling again; later chunks must send
 * the first answer's etag as `if_match`. `task`: the file came from that task's timeline — when the task's session is
 * on another node the hub says so (409, code `remote_node`) instead of reading its own disk.
 */
export const LocalFileQuery = z.object({
  path: z.string().min(1).max(4096),
  offset: uint.optional(),
  len: uint.optional(),
  if_match: z.string().min(1).max(128).optional(),
  task: z.string().regex(/^t\d{1,15}$/).optional(),
});
export type LocalFileQuery = z.infer<typeof LocalFileQuery>;

export const LocalFileRes = z.object({
  data_b64: z.string(),
  mime: z.enum(LOCAL_FILE_MIMES),
  kind: z.enum(LOCAL_FILE_KINDS),
  total: z.number().int().nonnegative(),
  next_offset: z.number().int().nonnegative().nullable(),
  etag: z.string().min(1).max(128),
  /** hex sha256 of the whole file; only on the offset-0 answer */
  sha256: z.string().regex(/^[0-9a-f]{64}$/).optional(),
});
export type LocalFileRes = z.infer<typeof LocalFileRes>;

/** Error body. `code: "remote_node"` names the node the file is on (shown as is: 文件在 <node> 上，暂不能远程读). */
export const LocalFileErr = z.object({
  error: z.string(),
  code: z.enum(["remote_node"]).optional(),
  node: z.string().max(200).optional(),
});
export type LocalFileErr = z.infer<typeof LocalFileErr>;
