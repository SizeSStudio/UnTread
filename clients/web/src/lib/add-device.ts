// 设置 › 主节点 › 加一台 (plan §6 S5): which kinds of device a pairing code can be made for right now.
//
// A phone cannot reach the loopback relay the desktop uses when the hub runs on this Mac. S7-M2 (#211) lets the hub
// keep a second, remote relay for phones and carry it in phone codes; until a hub reports that relay in its status,
// the phone choice stays off. The fields below are #211's protocol additions (StatusRes.relay.remote,
// InviteReq.device, InviteRes.relay_kind), read defensively here so this works against hubs with and without it.

export type AddDeviceKind = 'desktop' | 'phone'

export type PhoneReadiness =
  | { ok: true; connected: boolean }
  | { ok: false; reason: string; detail: string }

const NEED_REMOTE: PhoneReadiness = {
  ok: false,
  reason: '需开启远端中继',
  detail: '手机够不着主现在用的本机中继。主开启远端中继（relay.remote）后，这里才能给手机出码。',
}

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null

/** From GET /api/v1/status: a phone code is possible only when the hub reports its remote relay switched on. */
export function phoneReadiness(status: unknown): PhoneReadiness {
  const relay = isObj(status) ? status.relay : undefined
  const remote = isObj(relay) ? relay.remote : undefined
  if (!isObj(remote) || remote.enabled !== true) return NEED_REMOTE
  return { ok: true, connected: remote.connected === true }
}

/** POST /api/v1/devices/invites body. `device` is left out for a desktop so older hubs see exactly what they did. */
export function inviteBody(kind: AddDeviceKind): { role: 'client'; device?: 'phone' } {
  return kind === 'phone' ? { role: 'client', device: 'phone' } : { role: 'client' }
}

/**
 * What to show for the hub's answer. A hub with S7-M2 says which relay a phone code carries (`relay_kind`: the remote
 * one, or a main one that is not loopback; a loopback-only hub refuses with 409). A hub without it drops `device`
 * without a word and hands back a code with whatever relay the desktop uses, likely loopback, which a phone cannot
 * reach: no `relay_kind` means that, and the code is not shown at all.
 */
export function inviteOutcome(kind: AddDeviceKind, body: unknown): { code: string } | { error: string } {
  const b = isObj(body) ? body : {}
  const code = typeof b.link === 'string' ? b.link : typeof b.code === 'string' ? b.code : null
  if (!code) return { error: '主没有给出配对码' }
  if (kind === 'phone' && b.relay_kind !== 'remote' && b.relay_kind !== 'main') {
    return { error: '主没有按手机出码（可能是旧版本）：这个码带的是桌面用的中继，手机多半连不上，所以没有显示。' }
  }
  return { code }
}
