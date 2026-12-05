// 批注 (08 §触6.4 「看文件」): what I write goes back as my ordinary message to where the file came from — 插话 for a
// task, a message for a conversation — the same writes as typing it there (offline queue, refusals shown as the hub
// gave them). No new approval kind, no gate loosened.
import { useState } from 'react'
import { Text, TextInput, View } from 'react-native'
import { TaskSteerRes } from '../../../../protocol/api/tasks.ts'
import { annotationRoute, annotationText, NOTE_MAX, type AnnotationAnchor, type AnnotationFile } from '../../../shared/src/files/annotate.ts'
import { actions, store } from '../conn/client.ts'
import { steerOutcome } from '../task/status.ts'
import { Btn, Row } from '../ui/kit.tsx'

const anchorLine = (a: AnnotationAnchor | null, hint: string) =>
  !a ? hint
    : a.kind === 'quote' ? `引用：「${a.text.length > 80 ? a.text.slice(0, 80) + '…' : a.text}」`
    : a.kind === 'point' ? `位置：x ${Math.round(a.x * 100)}%、y ${Math.round(a.y * 100)}%`
    : '整页批注'

export function AnnotateBar({ file, anchor, hint, lane, onDone }: {
  file: AnnotationFile; anchor: AnnotationAnchor | null; hint: string; lane: string | undefined; onDone: () => void
}) {
  const [note, setNote] = useState('')
  const [said, setSaid] = useState<{ ok: boolean; text: string } | null>(null)
  const [busy, setBusy] = useState(false)
  const route = lane ? annotationRoute(lane) : null
  const thread = route?.to === 'thread' ? store.threadByLane(route.lane)?.data : undefined
  const where = !route ? null : route.to === 'task' ? `发到任务 ${route.id}（插话）` : thread ? `发到「${thread.title ?? (thread.lane === 'console:main' ? '主对话' : '这段对话')}」` : null
  const ready = !!anchor && !!note.trim() && !!where && !busy

  const send = async () => {
    if (!route || !anchor) return
    const text = annotationText(file, anchor, note)
    if (!text) return
    setBusy(true)
    const r = route.to === 'task' ? await actions.steerTask(route.id, text) : thread ? await actions.sendMessage(thread, text) : null
    setBusy(false)
    if (!r) { setSaid({ ok: false, text: '找不到这段对话，没发出去' }); return }
    if (!r.ok) { setSaid({ ok: false, text: `没发出去：${r.error}` }); return }
    setNote('')
    const p = route.to === 'task' ? TaskSteerRes.safeParse(r.body) : null
    setSaid({ ok: true, text: route.to === 'task' ? `已发到任务：${steerOutcome(p?.success ? p.data : null)}` : r.status === 0 ? '已排队，连上后补发' : '已发到对话' })
  }

  return (
    <View testID="annotate-bar" className="border-t border-border bg-background px-4 pt-2 pb-4 gap-2">
      <Text testID="annotate-anchor" className="text-muted-foreground text-xs" numberOfLines={2}>{anchorLine(anchor, hint)}</Text>
      {!where ? <Text className="text-destructive text-xs">不知道这个文件来自哪段对话或任务，批注发不回去（从对话或任务里点开才行）</Text> : null}
      <TextInput testID="annotate-input" value={note} onChangeText={(v) => { setNote(v); if (said) setSaid(null) }} multiline maxLength={NOTE_MAX}
        placeholder="写下批注…" placeholderTextColorClassName="accent-muted-foreground"
        className="border border-border rounded-xl px-3 py-2 text-foreground bg-card max-h-32 min-h-[44px]" />
      {said ? <Text testID="annotate-result" className={`text-xs ${said.ok ? 'text-success' : 'text-destructive'}`}>{said.text}</Text> : null}
      <Row>
        <Text className="text-muted-foreground text-[11px] flex-1" numberOfLines={1}>{where ?? ''}</Text>
        <Btn small label="收起" onPress={onDone} testID="annotate-close" />
        <Btn small variant="primary" label={busy ? '发送中…' : '发送批注'} disabled={!ready} onPress={() => void send()} testID="annotate-send" />
      </Row>
    </View>
  )
}
