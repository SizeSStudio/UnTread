// 今天 (P5 #47, §触6.1 第 4 条, §觉2, §寸6): the morning brief is a message in the conversation; this is it opened up —
// the brief itself, frozen readings due for reality-check today (due_revisits), today's reading, today's 留意,
// what came in the night, and what waits (整理, 建议, 提醒). Private (PRIVACY morning: owner): only in clients.
import { useMemo, useState } from 'react'
import { Link } from 'expo-router'
import { Pressable, Text, View } from 'react-native'
import { MorningRes } from '../../../protocol/api/ledgers.ts'
import {
  filterDueRevisits,
  isOverdueRevisit,
  readingChartTag,
} from '../src/components/lens/helpers.ts'
import { store } from '../src/conn/client.ts'
import { Icon } from '../src/ui/Icon'
import { Btn, Row } from '../src/ui/kit.tsx'
import { GetLine, Go, Md, Muted, Page, Section, Txt } from '../src/ui/page.tsx'
import { OutlookCard } from '../src/w5ui/Outlook.tsx'
import { addDays, localDate, when } from '../src/w5/dates.ts'
import { intoStore } from '../src/w5/fetch.ts'
import { lensMethodName, lensName } from '../src/w5/labels.ts'
import { useGet } from '../src/w5/useGet.ts'

const CAT: Record<string, string> = { wait: '等我回', approval: '审批', task: '任务', fyi: '知道就好' }

export default function Today() {
  const [date, setDate] = useState(() => localDate(Date.now()))
  const g = useGet('/api/v1/morning', MorningRes, { date }, (d) => {
    intoStore(store, 'reading', d.readings, d.seq); intoStore(store, 'outlook', d.outlooks, d.seq); intoStore(store, 'timer', d.timers, d.seq)
  })
  const d = g.data
  const isToday = date === localDate(Date.now())
  const dueRevisits = useMemo(() => filterDueRevisits(d?.due_revisits, date), [d?.due_revisits, date])

  return (
    <Page title={isToday ? '今天' : date} back={{ href: '/', label: '对话' }} testID="today"
      right={<Row><Btn small variant="ghost" label="‹ 前一天" onPress={() => setDate(addDays(date, -1))} />{!isToday ? <Btn small variant="ghost" label="后一天 ›" onPress={() => setDate(addDays(date, 1))} /> : null}</Row>}>
      <GetLine g={g} has={!!d} />
      {d ? (
        <>
          <Section title="早报">
            {d.brief ? (
              <>
                <Muted>{when(d.brief.ts)}</Muted>
                {d.brief.thread_id ? <Link href={{ pathname: '/thread/[id]', params: { id: d.brief.thread_id } }} className="text-foreground underline">在对话里看全文</Link> : <Muted>早报在主对话里</Muted>}
              </>
            ) : <Muted>还没发</Muted>}
            {d.ease_line ? <Txt>{d.ease_line}</Txt> : null}
            {d.ease?.on ? <Muted>省心第 {d.ease.day ?? '?'} 天</Muted> : null}
          </Section>

          {/* Frozen Readings Due for Reality-Check Today */}
          {dueRevisits.length > 0 ? (
            <Section title={`到期回看（${dueRevisits.length}）`} testID="today-due-revisits">
              <Muted>当时冻结写下的断语到了回看日，点开对照现实写下你的感受。</Muted>
              {dueRevisits.map((item) => {
                const overdue = isOverdueRevisit(item, date)
                const methodLabel = lensMethodName(item.lens, item.method)
                return (
                  <Link
                    key={`${item.reading_id}:${item.claim_idx}`}
                    href={{ pathname: '/can/reading/[id]', params: { id: item.reading_id } }}
                    asChild
                  >
                    <Pressable
                      testID="due-revisit-row"
                      className="rounded-xl border border-border bg-background/70 p-3 gap-1.5 hover:bg-secondary/70 active:opacity-80"
                    >
                      <View className="flex-row items-center justify-between gap-2">
                        <View className="flex-row items-center flex-wrap gap-1.5 flex-1">
                          <View className="px-2 py-0.5 rounded-full bg-muted border border-border">
                            <Text className="text-foreground text-[11px] font-medium">
                              {lensName(item.lens)}{methodLabel ? ` · ${methodLabel}` : ''}
                            </Text>
                          </View>
                          <View className={`px-2 py-0.5 rounded-full border ${
                            overdue ? 'bg-warning/15 border-warning/35' : 'bg-primary/12 border-primary/30'
                          }`}>
                            <Text className={`text-[10px] font-semibold ${overdue ? 'text-warning' : 'text-primary'}`}>
                              {overdue ? `已过回看日 ${item.revisit_at}` : '今日回看'}
                            </Text>
                          </View>
                          {item.frozen_hash ? (
                            <Text className="text-success text-[10px] font-medium">
                              #{item.frozen_hash.slice(0, 8)}
                            </Text>
                          ) : null}
                        </View>
                        <View className="text-muted-foreground"><Icon name="chevron" size={14} /></View>
                      </View>

                      <Text className="text-foreground text-[13px] font-medium leading-5">{item.claim}</Text>

                      {item.question || item.look_for ? (
                        <Text numberOfLines={2} className="text-muted-foreground text-xs leading-4">
                          {[item.question ? `原问：${item.question}` : null, item.look_for ? `看：${item.look_for}` : null].filter(Boolean).join(' · ')}
                        </Text>
                      ) : null}
                    </Pressable>
                  </Link>
                )
              })}
            </Section>
          ) : null}

          {d.readings.length ? (
            <Section title="今日一卦">
              {d.readings.map((r) => {
                const liveReading = store.get('reading', r.id)?.data ?? r
                const tag = readingChartTag(liveReading.chart_data)
                return (
                  <View key={r.id} className="gap-1.5">
                    <View className="flex-row items-center flex-wrap gap-1.5">
                      <Muted>
                        {r.lens_name ?? lensName(r.lens)}
                        {r.method ? ` · ${lensMethodName(r.lens, r.method)}` : ''}
                      </Muted>
                      {tag ? (
                        <View className="px-2 py-0.5 rounded-full bg-primary/10 border border-primary/25">
                          <Text className="text-primary text-[10px] font-medium">{tag}</Text>
                        </View>
                      ) : null}
                    </View>
                    <Md text={liveReading.reading} />
                    <Link href={{ pathname: '/can/reading/[id]', params: { id: r.id } }} className="text-foreground underline text-xs">打开这一卦</Link>
                  </View>
                )
              })}
            </Section>
          ) : null}
          {d.outlooks.length ? <Section title="今天的留意">{d.outlooks.map((o) => <OutlookCard key={o.id} o={store.get('outlook', o.id)?.data ?? o} />)}</Section> : null}
          {d.night.length ? <Section title="夜里来的">{d.night.map((n) => <Muted key={n.cat}>{CAT[n.cat] ?? n.cat}：{n.n}</Muted>)}</Section> : null}
          {d.fyi ? <Muted>知道就好：{d.fyi} 条</Muted> : null}
          {d.timers.length ? <Section title="今天到点的">{d.timers.map((t) => <Muted key={t.id}>{when(t.due_at)} · {t.note ?? '再看一眼'}</Muted>)}</Section> : null}
          <Go href="/ban/tidy" label="每日整理" hint={d.tidy_pending ? `${d.tidy_pending} 个待整理` : '没有'} testID="today-tidy" />
          <Go href="/ban/suggestions" label="建议" hint={d.suggestions_new ? `${d.suggestions_new} 条新的` : '没有'} />
        </>
      ) : null}
    </Page>
  )
}
