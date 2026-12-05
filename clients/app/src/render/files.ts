// What the renderer may do with local files (08 §触6.4 「看文件」), handed in from outside: src/render itself still
// has no component that loads anything (test/render.test.ts). The screen that shows markdown (a timeline, the file
// viewer) provides these; without a provider local paths stay plain text as before.
import { createContext, useContext, type ComponentType } from 'react'
import { localFileRefOf, resolveAgainst, type LocalFileRef } from '../../../shared/src/files/refs.ts'

export type FileHooks = {
  /** open a local file in the viewer */
  open: (ref: LocalFileRef) => void
  /** the thumbnail for a local picture (src/files/LocalPicture) */
  Picture: ComponentType<{ refOf: LocalFileRef; alt: string }>
  /** the markdown file being read: its relative links and pictures resolve against it */
  base?: string
  /** 批注 mode: tapping a paragraph quotes it */
  onBlock?: (text: string) => void
}

export const FileHooksCtx = createContext<FileHooks | null>(null)
export const useFileHooks = () => useContext(FileHooksCtx)

/** A link or picture address as a local file I can open, or null (web links, unknown types, other schemes). */
export function localRef(hooks: FileHooks | null, href: string): LocalFileRef | null {
  if (!hooks) return null
  return hooks.base ? resolveAgainst(hooks.base, href) : localFileRefOf(href)
}
