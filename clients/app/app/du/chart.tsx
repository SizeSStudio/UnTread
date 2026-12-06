// 读 › 命盘 (P5 #30, §读5.1): searchable city quick-fill (fetchCities), birth info & lens switches (self.yaml)
// via FormEditor, live 八字 / 紫微 natal preview (previewLens), and frozen fact charts.
// Mine only: never in notifications (src/w5/privacy.ts). Chart summaries are agent text: markdown whitelist only.
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import {
  ChartsRes,
  LensesRes,
  ProfileRes,
  SelfPagesRes,
  type CityItem,
  type LensPreviewRes,
} from '../../../../protocol/api/ledgers.ts'
import { LensChartView } from '../../src/components/lens/LensChartView.tsx'
import {
  FALLBACK_CITIES,
  applyCityToProfileValues,
  extractBirthDraft,
  formatLongitude,
  formatTimezone,
  isBirthPreviewReady,
  mergeCityResults,
  type FallbackCityItem,
} from '../../src/components/lens/helpers.ts'
import { conn, useConn, w5 } from '../../src/conn/client.ts'
import { Btn } from '../../src/ui/kit.tsx'
import { Chips, Field, GetLine, Go, Md, Muted, Page, Section, Txt } from '../../src/ui/page.tsx'
import { chartPages } from '../../src/w5/charts.ts'
import { when } from '../../src/w5/dates.ts'
import { fetchCities, previewLens } from '../../src/w5/fetch.ts'
import { lensName } from '../../src/w5/labels.ts'
import { useGet } from '../../src/w5/useGet.ts'
import { FormEditor, type ExternalFormPatch } from '../../src/w5ui/FormEditor.tsx'

const PREVIEW_TABS = [
  { v: 'bazi', label: '八字本命' },
  { v: 'ziwei', label: '紫微本命' },
] as const
type PreviewTab = (typeof PREVIEW_TABS)[number]['v']

export default function Chart() {
  const live = useConn().s === 'live'
  const profile = useGet('/api/v1/self/profile', ProfileRes)
  const charts = useGet('/api/v1/self/charts', ChartsRes)
  const lenses = useGet('/api/v1/lenses', LensesRes)
  const pages = useGet('/api/v1/self/pages', SelfPagesRes)

  // Live birth draft mirrored from FormEditor so city quick-fill & natal preview stay in sync
  const [liveValues, setLiveValues] = useState<unknown>(null)
  const [cityPatch, setCityPatch] = useState<ExternalFormPatch | null>(null)
  const patchSeqRef = useRef(0)

  const [cityQuery, setCityQuery] = useState('')
  const [remoteCities, setRemoteCities] = useState<CityItem[]>([])
  const [cityFeedback, setCityFeedback] = useState<string | null>(null)

  const [previewTab, setPreviewTab] = useState<PreviewTab>('bazi')
  const [previewData, setPreviewData] = useState<LensPreviewRes | null>(null)
  const [previewLoading, setPreviewLoading] = useState(false)
  const [previewError, setPreviewError] = useState<string | null>(null)
  const [previewTick, setPreviewTick] = useState(0)

  // Live searchable city lookup via GET /api/v1/lenses/cities merged with built-in fallback
  useEffect(() => {
    if (!live) return
    let cancelled = false
    const timer = setTimeout(() => {
      void fetchCities(conn, { q: cityQuery.trim() || undefined, limit: 12 }).then((res) => {
        if (cancelled) return
        if (res.ok) setRemoteCities(res.data.cities)
      })
    }, cityQuery.trim() ? 180 : 0)
    return () => { cancelled = true; clearTimeout(timer) }
  }, [live, cityQuery])

  const visibleCities = useMemo(
    () => mergeCityResults(remoteCities, FALLBACK_CITIES, cityQuery, 8),
    [remoteCities, cityQuery],
  )

  const effectiveValues = liveValues ?? profile.data?.values ?? null
  const birthDraft = useMemo(() => extractBirthDraft(effectiveValues), [effectiveValues])
  const birthReady = useMemo(() => isBirthPreviewReady(birthDraft), [birthDraft])
  const birthKey = useMemo(() => (birthReady && birthDraft ? JSON.stringify(birthDraft) : ''), [birthReady, birthDraft])

  const handlePickCity = useCallback((city: FallbackCityItem) => {
    patchSeqRef.current += 1
    const seq = patchSeqRef.current
    setCityPatch({ seq, apply: (cur) => applyCityToProfileValues(cur, city) })
    setCityFeedback(`已填入 ${city.name}（${formatLongitude(city.lon)} · ${formatTimezone(city.tz)}），点下方「保存」生效。`)
  }, [])

  // Instant live 八字 / 紫微 natal preview once birth info is ready
  useEffect(() => {
    if (!live || !birthReady || !birthDraft) {
      setPreviewData(null)
      setPreviewError(null)
      setPreviewLoading(false)
      return
    }
    let cancelled = false
    setPreviewLoading(true)
    setPreviewError(null)
    const timer = setTimeout(() => {
      void previewLens(conn, { lens: previewTab, method: 'natal', birth: birthDraft }).then((res) => {
        if (cancelled) return
        setPreviewLoading(false)
        if (res.ok) {
          setPreviewData(res.data)
          setPreviewError(null)
        } else {
          setPreviewData(null)
          setPreviewError(res.error)
        }
      })
    }, 240)
    return () => { cancelled = true; clearTimeout(timer) }
    // `birthKey` captures every field change in `birthDraft` cleanly
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [live, birthKey, previewTab, previewTick])

  const currentPlace = typeof birthDraft?.place === 'string' ? birthDraft.place : ''
  const currentLon = typeof birthDraft?.longitude === 'number' ? birthDraft.longitude : null
  const currentTz = typeof birthDraft?.timezone === 'number' ? birthDraft.timezone : undefined

  return (
    <Page title="命盘" back={{ href: '/du', label: '读' }} testID="chart">
      <Muted>出生信息只在主上的 self.yaml 里，只给我看。</Muted>

      {/* Searchable City Quick-Fill Picker */}
      <Section title="出生地速填（真太阳时经度）" testID="city-quick-fill">
        <Muted>搜索并点选城市，自动填入出生地、经度与时区，无需手动查经纬度。</Muted>
        {currentPlace || currentLon !== null ? (
          <View className="flex-row flex-wrap items-center gap-1.5">
            <View className="px-2.5 py-1 rounded-full bg-primary/12 border border-primary/30">
              <Text className="text-primary text-xs font-medium">
                当前：{currentPlace || '自定义坐标'}
                {currentLon !== null ? ` · ${formatLongitude(currentLon)}` : ''}
                {` · ${formatTimezone(currentTz)}`}
              </Text>
            </View>
          </View>
        ) : null}
        <Field
          testID="city-search"
          value={cityQuery}
          onChange={setCityQuery}
          placeholder="搜城市（中文 / 拼音 / 简拼，如 杭州 / hangzhou / hz）"
          max={80}
        />
        <View className="flex-row flex-wrap gap-1.5">
          {visibleCities.map((c) => {
            const active = currentPlace === c.name
            return (
              <Pressable
                key={`${c.name}-${c.lon}`}
                testID={`city-chip-${c.name}`}
                accessibilityRole="button"
                accessibilityState={{ selected: active }}
                onPress={() => handlePickCity(c)}
                className={`px-2.5 py-1.5 rounded-xl border ${
                  active ? 'bg-primary border-primary' : 'bg-background border-border hover:bg-muted'
                }`}
              >
                <Text className={`text-xs font-medium ${active ? 'text-primary-foreground' : 'text-foreground'}`}>
                  {c.name}
                  <Text className={`text-[10px] ${active ? 'text-primary-foreground/80' : 'text-muted-foreground'}`}>
                    {c.province && c.province !== c.name ? `·${c.province}` : ''} {formatLongitude(c.lon)}
                  </Text>
                </Text>
              </Pressable>
            )
          })}
        </View>
        {visibleCities.length === 0 ? <Muted>没找到对应城市，可以直接在下方表单里手动填写地名和经度。</Muted> : null}
        {cityFeedback ? <Muted>{cityFeedback}</Muted> : null}
      </Section>

      {/* Birth & Lens Profile Form */}
      <Section title="出生信息和视角开关">
        <GetLine g={profile} has={!!profile.data} />
        {profile.data ? (
          <FormEditor
            form={profile.data}
            onDraftChange={setLiveValues}
            externalPatch={cityPatch}
            io={{
              target: 'profile',
              save: (values, hash, ack) => w5.saveProfile(values, hash, ack),
              rollback: (sha, ack) => w5.rollbackProfile(sha, ack),
              reload: profile.reload,
            }}
          />
        ) : null}
      </Section>

      {/* Instant Live 八字 / 紫微 Natal Preview */}
      <Section
        title="即时本命排盘预览"
        testID="natal-preview-section"
        right={
          birthReady ? (
            <Btn small variant="ghost" label="刷新" onPress={() => setPreviewTick((n) => n + 1)} />
          ) : null
        }
      >
        <Chips
          testID="natal-preview-tabs"
          options={PREVIEW_TABS}
          value={previewTab}
          onChange={setPreviewTab}
        />
        {!birthReady ? (
          <Muted>填好出生日期、时间、性别与出生地后，这里会即时生成八字 / 紫微本命盘预览（不写库）。</Muted>
        ) : !live ? (
          <Muted>连上主之后显示实时排盘预览。</Muted>
        ) : previewLoading && !previewData ? (
          <Muted>正在排盘…</Muted>
        ) : previewError ? (
          <Muted>暂无法预览：{previewError}</Muted>
        ) : previewData ? (
          <View className="gap-2">
            <LensChartView chart={previewData.chart_data} />
            {previewData.summary ? <Muted>{previewData.summary}</Muted> : null}
          </View>
        ) : null}
      </Section>

      <Section title="视角">
        <GetLine g={lenses} has={!!lenses.data?.lenses.length} empty="没有视角" />
        {lenses.data?.lenses.map((l) => (
          <Muted key={l.id}>{l.on ? '● ' : '○ '}{lensName(l.id) || l.name}{l.needs_birth ? ' · 要出生信息' : ''}{l.unavailable ? ` · 用不了：${l.unavailable}` : ''}</Muted>
        ))}
      </Section>

      <Section title="事实盘（定下来的）">
        <GetLine g={charts} has={!!charts.data?.charts.length} empty="还没有排过盘" />
        <GetLine g={pages} has={!!pages.data} />
        {charts.data?.charts.map((c) => (
          <Section key={`${c.lens}:${c.profile_version}:${c.path}`} title={c.lens_name ?? lensName(c.lens)}>
            <Muted>{[c.profile_version ? `版本 ${c.profile_version}` : null, c.at ? when(c.at) : null].filter(Boolean).join(' · ')}</Muted>
            {c.summary ? <Md text={c.summary} /> : null}
            {chartPages(pages.data?.pages ?? [], c.path).map((p) => (
              <Go key={p.path} href={{ pathname: '/du/page', params: { path: p.path } }} label={p.path.slice(c.path.length + 1)} />
            ))}
          </Section>
        ))}
      </Section>
      {charts.data && !charts.data.charts.length && profile.data?.exists === false ? <Txt>先填出生信息，才排得了盘。</Txt> : null}
    </Page>
  )
}
