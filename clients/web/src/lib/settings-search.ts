// Settings search (plan §6 S5): the box above the settings nav finds panes by title and keywords and, below them,
// single fields of the structured config forms by their label or YAML key, so "思考预算" or "max_tokens" lands on the
// field instead of on a pane you then have to read through.
import type { FormField, FormSpec } from '../../../../protocol/api/config-form.ts'
import { keyPath, type Path } from '../../../shared/src/w5/form.ts'

export type FieldHit = {
  file: string
  fileTitle: string
  /** dotted form path, the same key FormFieldRenderer puts in `ff-field-<pk>` */
  pk: string
  label: string
  /** YAML key of the field itself (last segment) */
  key: string
  /** where it sits: section, then the groups above it */
  trail: string[]
  /** hidden until 「高级字段」 is on (the field, a group above it, or its section is advanced) */
  advanced: boolean
}

/**
 * Every field of a form with its place, depth first. Lists and maps are one entry each: what is inside them is a
 * template per row, not a field you can scroll to.
 */
export function indexFormFields(spec: FormSpec): FieldHit[] {
  const out: FieldHit[] = []
  const walk = (fs: readonly FormField[], base: Path, trail: string[], adv: boolean) => {
    for (const f of fs) {
      const path = [...base, ...keyPath(f)]
      const advanced = adv || Boolean(f.advanced)
      if (path.length > 0) {
        out.push({
          file: spec.file,
          fileTitle: spec.title,
          pk: path.map(String).join('.'),
          label: f.label,
          key: String(path[path.length - 1]),
          trail,
          advanced,
        })
      }
      if (f.type === 'group' && f.fields) walk(f.fields, path, f.label ? [...trail, f.label] : trail, advanced)
    }
  }
  for (const s of spec.sections) walk(s.fields, [], [s.title], Boolean(s.advanced))
  return out
}

/**
 * Fields whose label or key contains the query (case-insensitive). Label prefix first, then label anywhere, then key;
 * ties keep form order.
 */
export function matchFields(index: readonly FieldHit[], query: string, limit = 12): FieldHit[] {
  const q = query.trim().toLowerCase()
  if (!q) return []
  const scored: { hit: FieldHit; score: number; i: number }[] = []
  index.forEach((hit, i) => {
    const label = hit.label.toLowerCase()
    const key = hit.key.toLowerCase()
    const score = label.startsWith(q) ? 0 : label.includes(q) ? 1 : key === q ? 2 : key.includes(q) || hit.pk.toLowerCase() === q ? 3 : -1
    if (score >= 0) scored.push({ hit, score, i })
  })
  scored.sort((a, b) => a.score - b.score || a.i - b.i)
  return scored.slice(0, limit).map((s) => s.hit)
}

function placeParts(hit: FieldHit): string[] {
  // a section and its only group often share a title (四档模型 › 档位 › 档位): say it once
  return [hit.fileTitle, ...hit.trail].filter((p, i, a) => i === 0 || p !== a[i - 1])
}

/** "闸门与推送 › 主动找你 › 什么时候推给你": the file, section and groups, without the field itself */
export function fieldPlace(hit: FieldHit): string {
  return placeParts(hit).join(' › ')
}

/**
 * The two innermost places ("档位 › 执行"): what tells same-named fields apart (five tiers each have 单次输出上限) and
 * still fits the narrow nav; the full place goes in the tooltip.
 */
export function fieldPlaceShort(hit: FieldHit): string {
  return placeParts(hit).slice(-2).join(' › ')
}
