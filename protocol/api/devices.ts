// The device writes (docs/tech/02 路由表, 06 「设备管理」「配对」), W2a. The list and the Device entity are W2b's
// (api/read.ts DevicesRes, api/entities.ts Device).
import { z } from "zod";

export const Role = z.enum(["client", "node"]);

export const DeviceRename = z.object({ name: z.string().trim().min(1).max(100) });

/**
 * S7-M2: what kind of device the code is for, which picks the relay it carries. `phone` gets the remote relay
 * (console.yaml relay.remote) when one is set; anything else, or nothing, the main relay as before.
 */
export const InviteDevice = z.enum(["desktop", "phone"]);
export type InviteDevice = z.infer<typeof InviteDevice>;
export const InviteReq = z.object({ role: Role, device: InviteDevice.optional() });
export const InviteRes = z.object({
  link: z.string(),                     // sstudiobot://pair#v1.… — treat it like a password
  code: z.string(),                     // the v1.… part, for the paste box
  expires: z.number().int(),
  relay_enabled: z.boolean(),           // false: the code is valid but nothing can connect until relay.enabled
  /** S7-M2: which relay the code carries — the main one (console.yaml relay.url) or the remote one (relay.remote.url) */
  relay_kind: z.enum(["main", "remote"]).optional(),
});

export type InviteRes = z.infer<typeof InviteRes>;
