// Edit a hub-described form and save it the way §底3 asks: hash-locked; a stale file reloads (my draft stays); a save
// that widens comes back with `need_ack` and is resent only after the explicit tick in WidenAck, with exactly those
// keys (src/w5/config.ts). Rollback to an older version goes through the same check. Used by config files and by the
// birth-info form (self.yaml).
import { useEffect, useRef, useState } from 'react'
import { View } from 'react-native'
import type { FormFieldError, FormPayload, FormPreview } from '../../../../protocol/api/config-form.ts'
import type { WriteResult } from '../conn/writes.ts'
import { CodeBlock } from '../render/CodeBlock.tsx'
import { Btn, Row } from '../ui/kit.tsx'
import { Muted, Section, TargetRefusal, Txt, WidenAck, useConfirm, useTarget } from '../ui/page.tsx'
import { ackFor, errorLines, outcomeOf } from '../w5/config.ts'
import { when } from '../w5/dates.ts'
import { ConfigForm } from './ConfigForm.tsx'

export type FormIO = {
  target: string
  save: (values: unknown, hash: string, ack?: string[]) => Promise<WriteResult>
  rollback: (sha: string, ack?: string[]) => Promise<WriteResult>
  preview?: (values: unknown, hash: string) => Promise<{ ok: true; data: FormPreview } | { ok: false; error: string }>
  /** the hub's form again (after a save, a stale answer or a rollback) */
  reload: () => void
}

export type ExternalFormPatch = {
  seq: number
  apply: (draft: unknown) => unknown
}

type Pending = { kind: 'save'; values: unknown; hash: string } | { kind: 'rollback'; sha: string }

export function FormEditor({
  form,
  io,
  onDraftChange,
  externalPatch,
}: {
  form: FormPayload
  io: FormIO
  onDraftChange?: (values: unknown) => void
  externalPatch?: ExternalFormPatch | null
}) {
  const [draft, setDraft] = useState<unknown>(form.values)
  const [base, setBase] = useState(form.hash)
  const [dirty, setDirty] = useState(false)
  const [patchRev, setPatchRev] = useState(0)
  const [errors, setErrors] = useState<FormFieldError[]>([])
  const [msg, setMsg] = useState<string | null>(null)
  const [ack, setAck] = useState<{ keys: string[]; pending: Pending } | null>(null)
  const [preview, setPreview] = useState<FormPreview | null>(null)
  const [stale, setStale] = useState(false)
  const { busy } = useTarget(io.target)
  const [confirm, ask] = useConfirm()
  const draftCb = useRef(onDraftChange)
  draftCb.current = onDraftChange
  const lastPatchSeq = useRef(0)

  // a fresh form from the hub: take it unless I have unsaved edits (then only the hash moves on when I choose to)
  useEffect(() => {
    if (!dirty) {
      setDraft(form.values)
      setBase(form.hash)
      setPatchRev((r) => r + 1)
    }
  }, [form, dirty])

  useEffect(() => {
    draftCb.current?.(draft)
  }, [draft])

  useEffect(() => {
    if (!externalPatch || externalPatch.seq === lastPatchSeq.current) return
    lastPatchSeq.current = externalPatch.seq
    setDraft((cur: unknown) => externalPatch.apply(cur))
    setDirty(true)
    setPreview(null)
    setAck(null)
    setPatchRev((r) => r + 1)
  }, [externalPatch])

  const handle = (r: WriteResult, pending: Pending) => {
    const o = outcomeOf(r)
    switch (o.kind) {
      case 'saved': setAck(null); setErrors([]); setDirty(false); setStale(false); setPreview(null); setMsg(pending.kind === 'save' ? '存好了' : '回到那个版本了'); io.reload(); return
      case 'need_ack': setAck({ keys: o.keys, pending }); setMsg(null); return
      case 'stale': setStale(true); setAck(null); setMsg('文件在别处改过了：重新载入后再存（我改的还在）'); return
      case 'invalid': setErrors(o.errors); setAck(null); setMsg(o.error); return
      default: setAck(null); setMsg(o.error)
    }
  }
  const send = async (pending: Pending, keys?: string[]) => {
    setMsg(null)
    const r = pending.kind === 'save' ? await io.save(pending.values, pending.hash, keys) : await io.rollback(pending.sha, keys)
    handle(r, pending)
  }
  const look = async () => {
    if (!io.preview) return
    const r = await io.preview(draft, base)
    if (r.ok) { setPreview(r.data); setErrors(r.data.errors); setStale(r.data.stale) } else setMsg(r.error)
  }
  const ro = !!form.broken
  return (
    <View className="gap-3">
      {form.broken ? <Txt>✗ 这个文件解析不了，表单只读：{form.broken}</Txt> : null}
      {form.unknown.length ? <Muted>表单不认识的键（原样保留）：{form.unknown.map((u) => u.path).join('、')}</Muted> : null}
      <ConfigForm key={patchRev} spec={form.spec} values={draft} context={form.context} readonly={ro} errors={errors}
        onChange={(v) => { setDraft(v); setDirty(true); setPreview(null); setAck(null) }} />
      {errors.length ? <Section title="没过">{errorLines(errors).map((l, i) => <Txt key={i}>✗ {l}</Txt>)}</Section> : null}
      {preview ? (
        <Section title="存了会这样（还没存）" testID="form-preview">
          {!preview.changed ? <Muted>没有变化</Muted> : null}
          {preview.widened.length ? <Txt>会放宽：{preview.widened.join('、')}</Txt> : null}
          {preview.notes.map((n, i) => <Muted key={i}>{n}</Muted>)}
          {preview.diff ? <CodeBlock text={preview.diff} lang="diff" open /> : null}
        </Section>
      ) : null}
      {ack ? (
        <WidenAck keys={ack.keys} busy={!!busy}
          onCancel={() => setAck(null)}
          onAck={(ticked) => { const keys = ackFor(ack.keys, ticked); if (keys) void send(ack.pending, keys) }} />
      ) : null}
      {!ro ? (
        <Row wrap>
          <Btn variant="primary" label="保存" busy={busy} disabled={!dirty || !!ack} testID="form-save" onPress={() => void send({ kind: 'save', values: draft, hash: base })} />
          {io.preview ? <Btn label="先看看会改什么" disabled={!dirty} onPress={() => void look()} testID="form-preview-btn" /> : null}
          {dirty ? <Btn variant="ghost" label="撤掉我的改动" onPress={() => { setDraft(form.values); setBase(form.hash); setDirty(false); setErrors([]); setPreview(null); setAck(null) }} /> : null}
          {stale ? <Btn label="重新载入" onPress={() => io.reload()} /> : null}
        </Row>
      ) : null}
      {stale && form.hash !== base ? <Btn small label="用主上的新版本作底，再存我的改动" onPress={() => { setBase(form.hash); setStale(false) }} /> : null}
      {msg ? <Muted>{msg}</Muted> : null}
      <TargetRefusal target={io.target} />
      {form.history.length ? (
        <Section title="以前的版本">
          {form.history.slice(0, 20).map((h) => (
            <Row key={h.sha}>
              <View className="flex-1"><Muted n={1}>{when(h.at)} · {h.subject}</Muted></View>
              <Btn small variant="ghost" label="回到这版" busy={busy} onPress={() => ask(`回到 ${h.sha.slice(0, 7)} 这一版？会生成一次新的提交。`, () => void send({ kind: 'rollback', sha: h.sha }))} />
            </Row>
          ))}
          {confirm}
        </Section>
      ) : null}
    </View>
  )
}
