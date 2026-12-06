// 参 › 一条解读 (P5 #28): the visual chart card + frozen reading, verification seal, interpretation mode,
// per-claim revisits, full revisit history timeline, and quick "与事实对照" crosscheck shortcut.
// Agent text through the markdown whitelist only.
import { useMemo, useState } from 'react'
import { useLocalSearchParams } from 'expo-router'
import { Text, View } from 'react-native'
import { Crosscheck as CrosscheckSchema, type Revisit } from '../../../../../protocol/api/entities.ts'
import { ReadingRes } from '../../../../../protocol/api/ledgers.ts'
import { LensChartView } from '../../../src/components/lens/LensChartView.tsx'
import {
  buildLensSummaryForCrosscheck,
  formatFrozenSeal,
  formatInterpretationLabel,
} from '../../../src/components/lens/helpers.ts'
import { store, w5 } from '../../../src/conn/client.ts'
import { useEntity } from '../../../src/store/hooks.ts'
import { Icon } from '../../../src/ui/Icon'
import { Btn, Row } from '../../../src/ui/kit.tsx'
import { Chips, Field, GetLine, Go, Md, Muted, Page, Section, TargetRefusal, Txt, useTarget } from '../../../src/ui/page.tsx'
import { localDate, when } from '../../../src/w5/dates.ts'
import { feelingName, horizonName, lensMethodName, lensName, readingStatus } from '../../../src/w5/labels.ts'
import { useGet } from '../../../src/w5/useGet.ts'
import { FEELINGS } from '../../../src/w5ui/Outlook.tsx'

export default function ReadingPage() {
  const { id } = useLocalSearchParams<{ id: string }>()
  const g = useGet(id ? `/api/v1/readings/${encodeURIComponent(id)}` : null, ReadingRes, undefined, (d) => store.current('reading', d.reading, d.seq))
  const r = useEntity(store, 'reading', id)?.data

  const [crossOpen, setCrossOpen] = useState(false)
  const [factsText, setFactsText] = useState('')
  const [crossMsg, setCrossMsg] = useState<string | null>(null)
  const [createdCrossId, setCreatedCrossId] = useState<string | null>(null)
  const crossTarget = useTarget('crosscheck-create')

  const today = localDate(Date.now())
  const sealLabel = formatFrozenSeal(r?.frozen_hash)
  const modeLabel = formatInterpretationLabel(r?.interpretation_mode)

  const timelineRevisits = useMemo(() => {
    if (!r) return []
    return [...r.revisits].sort((a, b) => (a.ts ?? 0) - (b.ts ?? 0))
  }, [r])

  const submitCrosscheck = () => {
    if (!r || !factsText.trim()) return
    setCrossMsg(null)
    setCreatedCrossId(null)
    void w5.createCrosscheck({
      kind: r.matter_id ? 'matter' : 'ad_hoc',
      question: r.question ?? `${r.lens_name ?? lensName(r.lens)}解读与事实对照`,
      ...(r.matter_id ? { matter_id: String(r.matter_id) } : {}),
      reading_id: r.id,
      facts_summary: factsText.trim(),
      lens_summary: buildLensSummaryForCrosscheck(r),
    }).then((res) => {
      if (!res.ok) return
      setFactsText('')
      setCrossOpen(false)
      const body = res.body as { crosscheck?: unknown; seq?: number } | undefined
      const parsed = body?.crosscheck ? CrosscheckSchema.safeParse(body.crosscheck) : null
      if (parsed?.success) {
        store.current('crosscheck', parsed.data, typeof body?.seq === 'number' ? body.seq : undefined)
        setCreatedCrossId(parsed.data.id)
      }
      setCrossMsg('已生成事实对照互参，原解读保持冻结不变。')
    })
  }

  return (
    <Page title={r?.lens_name ?? (r?.lens ? lensName(r.lens) : '解读')} back={{ href: '/can', label: '参' }} testID="reading">
      <GetLine g={g} has={!!r} />
      {r ? (
        <>
          {/* Meta + Frozen Hash Verification Seal + Interpretation Mode Pill */}
          <View className="gap-2">
            <Muted>
              {[
                r.horizon ? horizonName(r.horizon) : null,
                r.period,
                r.method_label ?? (r.method ? lensMethodName(r.lens, r.method) : null),
                r.profile_version ? `盘 ${r.profile_version}` : null,
                when(r.ts),
                r.status !== 'done' ? readingStatus(r.status) : null,
              ].filter(Boolean).join(' · ')}
            </Muted>

            {(sealLabel || modeLabel) ? (
              <View className="flex-row flex-wrap items-center gap-1.5">
                {modeLabel ? (
                  <View testID="reading-mode-pill" className="px-2.5 py-1 rounded-full bg-primary/12 border border-primary/30">
                    <Text className="text-primary text-[11px] font-medium">{modeLabel}</Text>
                  </View>
                ) : null}
                {sealLabel ? (
                  <View testID="reading-frozen-seal" className="flex-row items-center gap-1 px-2.5 py-1 rounded-full bg-success/12 border border-success/30">
                    <View className="text-success"><Icon name="shield" size={12} /></View>
                    <Text className="text-success text-[11px] font-medium">{sealLabel}</Text>
                  </View>
                ) : null}
              </View>
            ) : null}
          </View>

          {/* Visual Native Chart Card (Bazi / Ziwei / Liuyao) */}
          {r.chart_data ? (
            <LensChartView
              chart={r.chart_data}
              frozenHash={r.frozen_hash}
              interpretationMode={r.interpretation_mode}
            />
          ) : null}

          {r.question ? <Txt bold>{r.question}</Txt> : null}
          {r.error ? <Txt>✗ {r.error}</Txt> : null}
          {r.matter_id ? <Go href={{ pathname: '/ban/matter/[id]', params: { id: String(r.matter_id) } }} label="这件事" /> : null}

          {r.reading ? <Section title="解读"><Md text={r.reading} /></Section> : null}
          {r.notice.length ? <Section title="留意">{r.notice.map((n, i) => <Txt key={i}>· {n}</Txt>)}</Section> : null}

          {/* Quick "与事实对照" Crosscheck Shortcut */}
          <Section
            title="与事实对照"
            testID="reading-crosscheck-section"
            right={
              !crossOpen ? (
                <Btn
                  small
                  variant="outline"
                  label="与事实对照"
                  testID="reading-crosscheck-btn"
                  onPress={() => { setCrossOpen(true); setCrossMsg(null) }}
                />
              ) : null
            }
          >
            <Muted>把此刻掌握的客观事实和这条冻结解读并排留档，方便复盘分歧与盲点。</Muted>
            {crossOpen ? (
              <View className="gap-2">
                <Field
                  testID="reading-crosscheck-facts"
                  value={factsText}
                  onChange={setFactsText}
                  placeholder="写下目前已知的客观事实、进展或限制条件"
                  max={2000}
                  multiline
                />
                <Row>
                  <Btn
                    small
                    variant="primary"
                    label="生成互参对照"
                    busy={crossTarget.busy}
                    disabled={!factsText.trim()}
                    testID="reading-crosscheck-submit"
                    onPress={submitCrosscheck}
                  />
                  <Btn small variant="ghost" label="算了" onPress={() => setCrossOpen(false)} />
                </Row>
              </View>
            ) : null}
            {crossMsg ? <Muted>{crossMsg}</Muted> : null}
            {createdCrossId ? (
              <Go href={{ pathname: '/can/crosscheck/[id]', params: { id: createdCrossId } }} label="打开这次互参" />
            ) : null}
            <TargetRefusal target="crosscheck-create" />
          </Section>

          {/* Per-Claim Revisit Section */}
          {r.claims.length ? (
            <Section title="可以回看的断语">
              {r.claims.map((c, i) => {
                const claimRevisits = r.revisits.filter((v) => v.claim_idx === i)
                const isDue = Boolean(c.revisit_at && c.revisit_at <= today && claimRevisits.length === 0)
                return (
                  <View key={i} className="gap-1.5 border-b border-border pb-3" testID="claim">
                    <View className="flex-row items-start justify-between gap-2">
                      <View className="flex-1"><Txt>{c.claim}</Txt></View>
                      {isDue ? (
                        <View className="px-2 py-0.5 rounded-full bg-warning/15 border border-warning/35">
                          <Text className="text-warning text-[10px] font-semibold">待回看</Text>
                        </View>
                      ) : null}
                    </View>
                    {c.revisit_at || c.look_for ? (
                      <Muted>{[c.revisit_at ? `${c.revisit_at} 回看` : null, c.look_for ? `看：${c.look_for}` : null].filter(Boolean).join(' · ')}</Muted>
                    ) : null}
                    {claimRevisits.map((v) => <RevisitLine key={v.id} v={v} />)}
                    <RevisitBox readingId={r.id} claimIdx={i} />
                  </View>
                )
              })}
            </Section>
          ) : null}

          {/* Whole-Reading Revisit */}
          <Section title="整条回看">
            {r.revisits.filter((v) => v.claim_idx === null || v.claim_idx === undefined).map((v) => <RevisitLine key={v.id} v={v} />)}
            <RevisitBox readingId={r.id} claimIdx={null} />
          </Section>

          {/* Full Revisits History Timeline */}
          <Section title={`回看时间线（${timelineRevisits.length}）`} testID="revisits-timeline">
            {timelineRevisits.length === 0 ? (
              <Muted>还没有回看记录，到点或事后回来写下自己的感受。</Muted>
            ) : (
              <View className="gap-2.5">
                {timelineRevisits.map((v) => {
                  const targetLabel =
                    typeof v.claim_idx === 'number'
                      ? `断语 #${v.claim_idx + 1}`
                      : '整条解读'
                  return (
                    <View key={v.id} testID="revisit-timeline-item" className="border-l-2 border-primary/40 pl-3 gap-1">
                      <View className="flex-row items-center flex-wrap gap-1.5">
                        <View className="px-2 py-0.5 rounded-full bg-muted">
                          <Text className="text-muted-foreground text-[10px] font-medium">{targetLabel}</Text>
                        </View>
                        {v.feeling ? (
                          <View className="px-2 py-0.5 rounded-full bg-primary/12">
                            <Text className="text-primary text-[10px] font-medium">{feelingName(v.feeling)}</Text>
                          </View>
                        ) : null}
                        {v.ts ? <Muted>{when(v.ts)}</Muted> : null}
                        {v.id.startsWith('op:') ? <Muted>（在发）</Muted> : null}
                      </View>
                      {v.text ? <Txt>{v.text}</Txt> : null}
                    </View>
                  )
                })}
              </View>
            )}
          </Section>

          <TargetRefusal target={`reading:${r.id}`} />
        </>
      ) : null}
    </Page>
  )
}

export function RevisitLine({ v }: { v: Revisit }) {
  return <Muted>{v.ts ? when(v.ts) : ''}{v.feeling ? ` · ${feelingName(v.feeling)}` : ''}{v.text ? `：${v.text}` : ''}{v.id.startsWith('op:') ? '（在发）' : ''}</Muted>
}

function RevisitBox({ readingId, claimIdx }: { readingId: string; claimIdx: number | null }) {
  const [open, setOpen] = useState(false)
  const [text, setText] = useState('')
  const [feeling, setFeeling] = useState<'resonant' | 'neutral' | 'not_yet' | null>(null)
  const { busy } = useTarget(`reading:${readingId}`)
  if (!open) return <Btn small variant="ghost" label="回看一句" onPress={() => setOpen(true)} />
  return (
    <View className="gap-1.5">
      <Chips options={FEELINGS} value={feeling} onChange={setFeeling} />
      <Field value={text} onChange={setText} placeholder="现在看，怎么样" max={2000} multiline />
      <Row>
        <Btn small variant="primary" label="记下" busy={busy} disabled={!text.trim()} onPress={() => {
          void w5.reviseReading(readingId, { claim_idx: claimIdx, text: text.trim(), ...(feeling ? { feeling } : {}) })
          setText(''); setFeeling(null); setOpen(false)
        }} />
        <Btn small variant="ghost" label="算了" onPress={() => setOpen(false)} />
      </Row>
    </View>
  )
}
