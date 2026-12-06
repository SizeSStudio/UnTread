// 参 (§触6.1, §参, P5 #28): the lenses — ask one now (八字 / 紫微 / 六爻), quick cast & revisit presets,
// frozen readings list with compact chart tags & revisit badges, and 互参 / 对不上.
// Reading text is agent output: markdown whitelist only, no HTML, no remote images.
import { useEffect, useMemo, useState } from 'react'
import { Link } from 'expo-router'
import { Pressable, Text, View } from 'react-native'
import { LensesRes, ReadingsRes, type Lens } from '../../../../protocol/api/ledgers.ts'
import { Reading as ReadingSchema, type Reading } from '../../../../protocol/api/entities.ts'
import { store, w5 } from '../../src/conn/client.ts'
import {
  CANONICAL_LENSES,
  CAST_METHOD_CHOICES,
  REVISIT_QUICK_OPTIONS,
  computeRevisitDate,
  defaultMethodForLens,
  defaultQuestionFor,
  horizonForMethod,
  isReadingFrozen,
  methodsForLens,
  readingChartTag,
  readingRevisitPending,
  type CastMethodChoice,
  type RevisitQuickKey,
} from '../../src/components/lens/helpers.ts'
import { useList } from '../../src/store/hooks.ts'
import { Icon } from '../../src/ui/Icon'
import { Btn, Row } from '../../src/ui/kit.tsx'
import { Chips, Field, GetLine, Go, Muted, Page, Section, TargetRefusal, useTarget } from '../../src/ui/page.tsx'
import { localDate, when } from '../../src/w5/dates.ts'
import { intoStore } from '../../src/w5/fetch.ts'
import { horizonName, lensMethodName, lensName, readingStatus } from '../../src/w5/labels.ts'
import { useGet } from '../../src/w5/useGet.ts'

type LensEntry = {
  id: string
  label: string
  on: boolean
  methods: string[]
  unavailable: string | null
  needsBirth: boolean
}

function buildLensEntries(hubLenses: readonly Lens[] | undefined): LensEntry[] {
  const byId = new Map<string, Lens>()
  for (const l of hubLenses ?? []) byId.set(l.id, l)

  const seen = new Set<string>()
  const out: LensEntry[] = []

  for (const c of CANONICAL_LENSES) {
    seen.add(c.id)
    const hub = byId.get(c.id)
    out.push({
      id: c.id,
      label: lensName(c.id) || hub?.name || c.label,
      on: hub ? hub.on : true,
      methods: hub && hub.methods.length > 0 ? hub.methods : [...c.methods],
      unavailable: hub?.unavailable ?? null,
      needsBirth: hub ? hub.needs_birth : c.needsBirth,
    })
  }

  for (const hub of hubLenses ?? []) {
    if (seen.has(hub.id)) continue
    seen.add(hub.id)
    out.push({
      id: hub.id,
      label: lensName(hub.id) || hub.name,
      on: hub.on,
      methods: hub.methods,
      unavailable: hub.unavailable,
      needsBirth: hub.needs_birth,
    })
  }

  return out
}

export default function Can() {
  const lenses = useGet('/api/v1/lenses', LensesRes)
  const [lens, setLens] = useState('')
  const [before, setBefore] = useState<string | undefined>(undefined)
  const g = useGet('/api/v1/readings', ReadingsRes, { lens: lens || undefined, before }, (d) => intoStore(store, 'reading', d.readings, d.seq))
  const rows = useList(store, 'reading', (r) => !lens || r.data.lens === lens)
  const list = useMemo(() => rows.map((r) => r.data).sort((a, b) => b.ts - a.ts), [rows])

  const entries = useMemo(() => buildLensEntries(lenses.data?.lenses), [lenses.data?.lenses])
  const enabledEntries = useMemo(() => entries.filter((e) => e.on), [entries])
  const lensOpts = useMemo(
    () => [{ v: '', label: '全部' }, ...entries.map((e) => ({ v: e.id, label: e.label }))],
    [entries],
  )

  return (
    <Page title="参" testID="can" right={<Go href="/can/crosschecks" label="互参" testID="go-crosschecks" />}>
      <Ask lenses={enabledEntries} onCreated={() => g.reload()} />
      <Go href="/can/disagreements" label="对不上" hint="说的和做的、几方说法" testID="go-disagreements" />
      <Section title="解读">
        <Chips options={lensOpts} value={lens} onChange={(v) => { setLens(v); setBefore(undefined) }} testID="reading-filter-lenses" />
        <GetLine g={g} has={list.length > 0} empty="还没有解读" />
        {list.map((r) => <ReadingLine key={r.id} r={r} />)}
        {g.data?.next_before ? <Btn small variant="ghost" label="更早的" onPress={() => setBefore(g.data!.next_before!)} /> : null}
      </Section>
    </Page>
  )
}

export function ReadingLine({ r }: { r: Reading }) {
  const today = localDate(Date.now())
  const title = r.question ?? `${r.lens_name ?? lensName(r.lens)}${r.horizon ? ` · ${horizonName(r.horizon)}` : ''}`
  const chartTag = readingChartTag(r.chart_data)
  const frozen = isReadingFrozen(r)
  const pendingRevisit = readingRevisitPending(r, today)
  const methodLabel = r.method_label ?? (r.method ? lensMethodName(r.lens, r.method) : '')
  const meta = [
    methodLabel || null,
    r.horizon ? horizonName(r.horizon) : null,
    r.status !== 'done' ? readingStatus(r.status) : null,
    when(r.ts),
  ].filter(Boolean).join(' · ')

  return (
    <Link href={{ pathname: '/can/reading/[id]', params: { id: r.id } }} asChild>
      <Pressable
        testID="reading-row"
        className="rounded-xl border border-border bg-background/60 px-3.5 py-3 gap-2 hover:bg-secondary/70 active:opacity-80"
      >
        <View className="flex-row items-center gap-2">
          <Text numberOfLines={2} className="text-foreground text-[14px] font-medium flex-1 leading-5">
            {title}
          </Text>
          <View className="text-muted-foreground"><Icon name="chevron" size={14} /></View>
        </View>

        <View className="flex-row flex-wrap items-center gap-1.5">
          <View className="px-2 py-0.5 rounded-full bg-muted border border-border">
            <Text className="text-foreground text-[11px] font-medium">{r.lens_name ?? lensName(r.lens)}</Text>
          </View>
          {chartTag ? (
            <View testID="reading-chart-tag" className="px-2 py-0.5 rounded-full bg-primary/10 border border-primary/25 max-w-full">
              <Text numberOfLines={1} className="text-primary text-[11px] font-medium">{chartTag}</Text>
            </View>
          ) : null}
          {frozen ? (
            <View testID="reading-frozen-badge" className="px-2 py-0.5 rounded-full bg-success/12 border border-success/30">
              <Text className="text-success text-[11px] font-medium">已冻结</Text>
            </View>
          ) : null}
          {pendingRevisit ? (
            <View testID="reading-revisit-badge" className="px-2 py-0.5 rounded-full bg-warning/15 border border-warning/35">
              <Text className="text-warning text-[11px] font-semibold">待回看</Text>
            </View>
          ) : null}
          {r.revisits.length > 0 ? (
            <View className="px-2 py-0.5 rounded-full bg-secondary border border-border">
              <Text className="text-muted-foreground text-[11px]">回看 {r.revisits.length}</Text>
            </View>
          ) : null}
        </View>

        {meta ? <Text className="text-muted-foreground text-[11px]">{meta}</Text> : null}
      </Pressable>
    </Link>
  )
}

function Ask({ lenses, onCreated }: { lenses: LensEntry[]; onCreated: () => void }) {
  const [lens, setLens] = useState<string>(() => lenses.find((l) => !l.unavailable)?.id ?? lenses[0]?.id ?? 'liuyao')
  const activeLens = useMemo(() => lenses.find((l) => l.id === lens) ?? lenses[0] ?? null, [lenses, lens])
  const methodOpts = useMemo(
    () => (activeLens ? methodsForLens(activeLens.id, activeLens.methods) : []),
    [activeLens],
  )
  const [method, setMethod] = useState<string>(() => defaultMethodForLens(lens, activeLens?.methods))
  const [castMethod, setCastMethod] = useState<CastMethodChoice>('coins')
  const [revisitPreset, setRevisitPreset] = useState<RevisitQuickKey>('')
  const [q, setQ] = useState('')
  const [msg, setMsg] = useState<string | null>(null)
  const [createdId, setCreatedId] = useState<string | null>(null)
  const { busy } = useTarget('reading-ask')

  useEffect(() => {
    if (!activeLens) return
    if (!methodOpts.some((o) => o.v === method)) {
      setMethod(defaultMethodForLens(activeLens.id, activeLens.methods))
    }
  }, [activeLens, methodOpts, method])

  if (!lenses.length) return null

  const revisitAt = computeRevisitDate(revisitPreset)
  const blocked = Boolean(activeLens?.unavailable)
  const askLabel = activeLens?.id === 'liuyao' ? '一键起卦' : '排盘解读'

  const submit = () => {
    if (!activeLens || blocked) return
    setMsg(null)
    setCreatedId(null)
    const horizon = horizonForMethod(method)
    const question = q.trim() || defaultQuestionFor(activeLens.id, method)
    void w5.askReading({
      lens: activeLens.id,
      question,
      mode: 'auto',
      ...(method ? { method } : {}),
      ...(activeLens.id === 'liuyao' ? { cast_method: castMethod } : {}),
      ...(horizon ? { horizon } : {}),
      ...(revisitAt ? { revisit_at: revisitAt } : {}),
    }).then((r) => {
      if (!r.ok) return
      setQ('')
      const body = r.body as { reading?: unknown; seq?: number } | undefined
      const parsed = body?.reading ? ReadingSchema.safeParse(body.reading) : null
      if (parsed?.success) {
        store.current('reading', parsed.data, typeof body?.seq === 'number' ? body.seq : undefined)
        setCreatedId(parsed.data.id)
        setMsg(parsed.data.status === 'done' ? '排盘好了，已落档冻结' : '排上了，好了会出现在下面')
      } else {
        setMsg('排上了，好了会出现在下面')
        onCreated()
      }
    })
  }

  return (
    <Section title="问一个视角" testID="can-ask-section">
      {/* Lens Picker: 八字 / 紫微 / 六爻 */}
      <Chips
        testID="ask-lens-picker"
        options={lenses.map((l) => ({ v: l.id, label: l.label }))}
        value={activeLens?.id ?? null}
        onChange={(next) => {
          setLens(next)
          const target = lenses.find((l) => l.id === next)
          setMethod(defaultMethodForLens(next, target?.methods))
          setMsg(null)
          setCreatedId(null)
        }}
      />

      {/* Method Picker: 本命 / 流月 / 紫占 / 起卦 */}
      {methodOpts.length > 0 ? (
        <View className="gap-1">
          <Muted>方式</Muted>
          <Chips testID="ask-method-picker" options={methodOpts} value={method} onChange={setMethod} />
        </View>
      ) : null}

      {/* Casting Method Selector for 六爻 */}
      {activeLens?.id === 'liuyao' ? (
        <View className="gap-1">
          <Muted>起卦法</Muted>
          <Chips
            testID="ask-cast-method-picker"
            options={CAST_METHOD_CHOICES}
            value={castMethod}
            onChange={setCastMethod}
          />
        </View>
      ) : null}

      {/* Birth requirement warning when selected lens is unavailable */}
      {blocked ? (
        <View className="rounded-xl border border-warning/35 bg-warning/10 p-3 gap-2">
          <Text className="text-warning text-xs leading-5">{activeLens?.unavailable}</Text>
          {activeLens?.needsBirth ? (
            <Go href="/du/chart" label="去命盘填写出生信息" />
          ) : null}
        </View>
      ) : null}

      {/* Question Input */}
      <Field
        value={q}
        onChange={setQ}
        placeholder={activeLens?.id === 'liuyao' ? '写下此刻所问（留空则直接起卦）' : '想看什么（留空则按所选方式直接排盘）'}
        max={1000}
        multiline
        testID="reading-q"
      />

      {/* Optional revisit_at quick chips: 3天后 / 1周后 / 1个月后 */}
      <View className="gap-1">
        <Muted>约定回看日{revisitAt ? `（${revisitAt}）` : '（可选）'}</Muted>
        <Chips
          testID="ask-revisit-chips"
          options={REVISIT_QUICK_OPTIONS.map((o) => ({ v: o.v, label: o.label }))}
          value={revisitPreset}
          onChange={setRevisitPreset}
        />
      </View>

      <Row wrap>
        <Btn
          variant="primary"
          label={askLabel}
          busy={busy}
          disabled={!activeLens || blocked}
          testID="reading-ask"
          onPress={submit}
        />
      </Row>

      {msg ? <Muted>{msg}</Muted> : null}
      {createdId ? (
        <Go href={{ pathname: '/can/reading/[id]', params: { id: createdId } }} label="打开刚生成的解读" testID="open-created-reading" />
      ) : null}
      <TargetRefusal target="reading-ask" />
    </Section>
  )
}
