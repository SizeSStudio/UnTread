// Where a file came from and how to open it in the viewer (app/file.tsx): the lane decides where a 批注 goes, the
// task tells the hub which node the path is on, `personal` keeps it off the disk.
import { createContext, useContext } from 'react'
import type { Source } from '../../../shared/src/files/pull.ts'
import type { LocalFileKind, LocalFileRef } from '../../../shared/src/files/refs.ts'

export type FileOrigin = { lane: string; personal: boolean }
export const FileOriginCtx = createContext<FileOrigin | null>(null)
export const useFileOrigin = () => useContext(FileOriginCtx)

export const taskOfLane = (lane: string) => /^task:(t\d{1,15})$/.exec(lane)?.[1]

export type FileParams = {
  via: 'file' | 'image' | 'blob'
  kind: LocalFileKind
  name: string
  path?: string
  sha?: string
  size?: string
  lane?: string
  personal?: '1'
}

export function paramsOfRef(ref: LocalFileRef, o: FileOrigin | null): FileParams {
  return { via: 'file', kind: ref.kind, name: ref.name, path: ref.path, ...(o ? { lane: o.lane } : {}), ...(o?.personal ? { personal: '1' } : {}) }
}

export function paramsOfBlob(b: { sha: string; name: string; size: number }, o: FileOrigin | null): FileParams {
  return { via: 'blob', kind: 'html', name: b.name, sha: b.sha, size: String(b.size), ...(o ? { lane: o.lane } : {}), ...(o?.personal ? { personal: '1' } : {}) }
}

/** The pull source for the viewer's params; null when they don't describe a file. */
export function sourceOf(p: Partial<Record<keyof FileParams, string>>): Source | null {
  const task = p.lane ? taskOfLane(p.lane) : undefined
  if (p.via === 'blob' && p.sha && /^[0-9a-f]{64}$/.test(p.sha)) return { via: 'blob', sha: p.sha, name: p.name ?? 'page.html', size: Number(p.size ?? 0) || 0 }
  if (p.via === 'file' && p.path) return { via: 'file', path: p.path, ...(task ? { task } : {}) }
  return null
}

export const fileHref = (params: FileParams) => ({ pathname: '/file' as const, params })
