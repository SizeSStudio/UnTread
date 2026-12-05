// 批注 (08 §触6.4 「看文件」): what I write on a file I'm viewing goes back as an ordinary message of mine to the task
// or conversation the file came from — the same path as 插话 or sending a message, no new approval kind, no gate
// loosened. The message names the file and quotes what I pointed at, so the agent can find the spot. Pure TS.

export type AnnotationAnchor =
  | { kind: 'quote'; text: string }               // a markdown / text paragraph I tapped
  | { kind: 'point'; x: number; y: number }       // a spot on an image, relative to its width and height (0..1)
  | { kind: 'page' }                              // a whole HTML page

export type AnnotationFile = { path?: string; blob?: string; name: string }

export const QUOTE_MAX = 400
export const NOTE_MAX = 4000

const clamp01 = (n: number) => Math.min(1, Math.max(0, Number.isFinite(n) ? n : 0))
const pct = (n: number) => `${Math.round(clamp01(n) * 1000) / 10}%`

/** The message text. Blank `note` is null: nothing is sent. */
export function annotationText(file: AnnotationFile, anchor: AnnotationAnchor, note: string): string | null {
  const said = note.trim().slice(0, NOTE_MAX)
  if (!said) return null
  const where = file.path ?? (file.blob ? `${file.name}（blob:${file.blob}）` : file.name)
  const lines = [`【批注】${where}`]
  if (anchor.kind === 'quote') {
    const q = anchor.text.replace(/\s+/g, ' ').trim()
    const cut = q.length > QUOTE_MAX ? q.slice(0, QUOTE_MAX) + '…' : q
    if (cut) lines.push(`引用：「${cut}」`)
  } else if (anchor.kind === 'point') {
    lines.push(`位置：图片上 x ${pct(anchor.x)}、y ${pct(anchor.y)}（从左上角量）`)
  } else {
    lines.push('范围：整页')
  }
  lines.push(`我的批注：${said}`)
  return lines.join('\n')
}

/** Where it goes: the task's 插话 for a task lane, else a message into the thread that owns the lane. */
export function annotationRoute(lane: string): { to: 'task'; id: string } | { to: 'thread'; lane: string } {
  const m = /^task:(t\d{1,15})$/.exec(lane)
  return m ? { to: 'task', id: m[1]! } : { to: 'thread', lane }
}
