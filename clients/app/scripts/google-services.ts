// Before `expo prebuild`: copy this instance's google-services.json from ~/.config/ut/ (falling back to legacy
// ~/.config/sbot/; 07: instance config lives there, never in the repo) next to app.config.ts, or remove a stale copy.
// No file = a build without FCM.
import { copyFileSync, existsSync, rmSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'

export type GoogleServicesSource = 'ut' | 'sbot'
export type GoogleServicesResult =
  | { copied: true; source: GoogleServicesSource; src: string; dst: string }
  | { copied: false; dst: string }

/** Resolve ~/.config/ut/google-services.json first, falling back to legacy ~/.config/sbot/google-services.json. */
export function resolveGoogleServicesPath(homeDir = os.homedir()): { source: GoogleServicesSource; path: string } | null {
  const utPath = path.join(homeDir, '.config', 'ut', 'google-services.json')
  if (existsSync(utPath)) return { source: 'ut', path: utPath }
  const legacyPath = path.join(homeDir, '.config', 'sbot', 'google-services.json')
  if (existsSync(legacyPath)) return { source: 'sbot', path: legacyPath }
  return null
}

/** Sync instance google-services.json next to app.config.ts, or remove a stale copy when absent. */
export function syncGoogleServices(
  homeDir = os.homedir(),
  dst = path.join(import.meta.dirname, '..', 'google-services.json'),
): GoogleServicesResult {
  const found = resolveGoogleServicesPath(homeDir)
  if (found) {
    copyFileSync(found.path, dst)
    return { copied: true, source: found.source, src: found.path, dst }
  }
  rmSync(dst, { force: true })
  return { copied: false, dst }
}

if (import.meta.main) {
  const res = syncGoogleServices()
  if (res.copied) console.log(`FCM: google-services.json copied in from ~/.config/${res.source}`)
  else console.log('FCM: no google-services.json in ~/.config/ut or ~/.config/sbot, building without push')
}
