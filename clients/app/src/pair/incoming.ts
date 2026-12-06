// A pairing link the OS handed us, kept in memory only until it is used to pair (it holds a one-time secret).
//
// Read, not taken, when a pair screen mounts: an untread://pair or sstudiobot://pair link is also routed by expo-router
// itself, so a pair screen can mount before or after the link arrives here, and taking it on the first read left
// whichever screen came second (the one on top) with an empty box. The pair screen drops it once it pairs with it.
let link: string | null = null
const subs = new Set<(l: string) => void>()
export function setIncomingLink(l: string) { link = l; for (const f of subs) f(l) }
export function peekIncomingLink(): string | null { return link }
export function clearIncomingLink() { link = null }
export function onIncomingLink(f: (l: string) => void): () => void { subs.add(f); return () => { subs.delete(f) } }
