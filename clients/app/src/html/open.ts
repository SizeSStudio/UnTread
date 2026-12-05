// HTML an agent made (D14, 07 「agent 做的 HTML」). Since 2026-12-06 the Android app shows it inside the app
// (src/files/HtmlView, 08 §触6.4 「看文件」); 「用浏览器打开」 stays as the second way. The desktop pulls the blob over
// the connection and hands the bytes to main (bridge html.open), which checks them against the sha, writes a local file
// and gives it to the system browser. On Android the bytes go to the device's cache (by sha) and the system browser
// gets them through the FileProvider (expo-file-system preview).
import { Platform } from 'react-native'
import { pullLocal } from '../../../shared/src/files/pull.ts'
import { bridge } from '../bridge.ts'
import { conn } from '../conn/client.ts'
import { deviceCache, openInBrowser } from '../files/cache'
import { pullAndOpenHtml, type HtmlRef } from './pull.ts'

export { HTML_MAX, htmlRefOf, type HtmlRef } from './pull.ts'
export const canOpenHtml = () => !!bridge?.html || Platform.OS !== 'web'
/** whether this build shows agent HTML inside the app (the Android app; the desktop hands it to the browser) */
export const showsHtmlInApp = () => Platform.OS !== 'web'

export async function openHtml(h: HtmlRef, personal = true): Promise<{ ok: true } | { ok: false; error: string }> {
  const html = bridge?.html
  const request = (m: 'GET', p: string, o?: { query?: Record<string, string> }) => conn.request(m, p, o)
  if (html || Platform.OS === 'web') return pullAndOpenHtml(h, { request, open: html ? (sha, bytes) => html.open(sha, bytes) : undefined })
  const r = await pullLocal({ via: 'blob', sha: h.sha, name: h.name, size: h.size }, { request, live: conn.state.s === 'live', cache: deviceCache(personal) })
  return r.ok ? openInBrowser(r.meta, r.bytes) : { ok: false, error: r.error }
}
