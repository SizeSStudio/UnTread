// Metro picks cache.native.ts or cache.web.ts; this is what tsc sees.
import type { CacheMeta } from '../../../shared/src/files/pull.ts'
import type { DeviceCache } from './memory.ts'
export declare function deviceCache(personal: boolean): DeviceCache
export declare function openInBrowser(meta: CacheMeta, bytes: Uint8Array): Promise<{ ok: true } | { ok: false; error: string }>
