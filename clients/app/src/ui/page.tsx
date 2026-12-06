// Shared page layout & form primitives used across all 40+ screens.
// Centered editorial reading column on desktop (max-w-[820px]), refined card sections, tactile grouped rows,
// and untrusted markdown rendering (render/md.ts whitelist, never HTML).
import { useMemo, useState, type ReactNode } from 'react'
import { Link, useRouter, type Href } from 'expo-router'
import { Pressable, RefreshControl, ScrollView, Text, TextInput, View } from 'react-native'
import { bridge } from '../bridge.ts'
import { Markdown } from '../render/Markdown.tsx'
import { parseMarkdown } from '../render/md.ts'
import { useWrites } from '../store/hooks.ts'
import { writes } from '../conn/client.ts'
import { Icon } from './Icon'
import { Btn, Refusal, Row } from './kit.tsx'

export function Page({ title, subtitle, back, right, children, testID, onRefresh, refreshing }: {
  title: string
  subtitle?: string
  back?: { href: Href; label: string }
  right?: ReactNode
  children: ReactNode
  testID?: string
  onRefresh?: () => void
  refreshing?: boolean
}) {
  const router = useRouter()
  return (
    <View className="flex-1 bg-background">
      {/* Subtle draggable top strip so macOS hiddenInset windows stay easy to grab on every subpage */}
      <View className="mac-drag h-3" />
      <ScrollView
        testID={testID ?? 'screen'}
        className="flex-1 bg-background"
        contentContainerClassName="px-6 pt-3 pb-20 items-center"
        keyboardShouldPersistTaps="handled"
        refreshControl={onRefresh ? <RefreshControl refreshing={Boolean(refreshing)} onRefresh={onRefresh} /> : undefined}
      >
        <View className="w-full max-w-[820px] gap-4">
          {back ? (
            <Pressable
              accessibilityRole="button"
              onPress={() => { if (router.canGoBack()) router.back(); else router.push(back.href) }}
              className="mac-no-drag self-start flex-row items-center gap-1 px-2 py-1 -ml-2 rounded-lg hover:bg-muted"
            >
              <View className="text-muted-foreground"><Icon name="back" size={14} /></View>
              <Text className="text-muted-foreground text-xs font-medium">{back.label}</Text>
            </Pressable>
          ) : null}
          <View className="flex-row items-center gap-3 pb-1">
            <View className="flex-1 gap-0.5">
              <Text className="text-foreground text-[20px] font-semibold tracking-tight">{title}</Text>
              {subtitle ? <Text className="text-muted-foreground text-xs">{subtitle}</Text> : null}
            </View>
            {right}
          </View>
          {children}
        </View>
      </ScrollView>
    </View>
  )
}

/** Calm unpaired empty card shared across tabs when no Hub is paired yet (prevents red useGet errors). */
export function UnpairedNotice({ hint }: { hint: string }) {
  const router = useRouter()
  const hasBootstrap = Boolean(bridge?.bootstrap)
  return (
    <View testID="unpaired-notice" className="rounded-xl border border-border bg-card p-5 gap-3">
      <Text className="text-foreground text-[14px] font-semibold">还没连上你的主实例</Text>
      <Text className="text-muted-foreground text-xs leading-5">{hint}</Text>
      <Row wrap>
        {hasBootstrap ? <Btn small variant="primary" label="首装 / 连接 VPS" onPress={() => router.push('/setup')} /> : null}
        <Btn small variant={hasBootstrap ? 'outline' : 'primary'} label="用配对码连接" onPress={() => router.push('/pair')} />
      </Row>
    </View>
  )
}

export function Section({ title, right, children, testID }: { title?: string; right?: ReactNode; children: ReactNode; testID?: string }) {
  return (
    <View testID={testID} className="rounded-2xl border border-border bg-card p-4 gap-3">
      {title || right ? (
        <Row>
          <Text className="text-foreground text-[14px] font-semibold tracking-tight flex-1">{title}</Text>
          {right}
        </Row>
      ) : null}
      {children}
    </View>
  )
}

export const Muted = ({ children, n }: { children: ReactNode; n?: number }) => (
  <Text selectable numberOfLines={n} className="text-muted-foreground text-xs leading-5">{children}</Text>
)
export const Txt = ({ children, n, bold }: { children: ReactNode; n?: number; bold?: boolean }) => (
  <Text selectable numberOfLines={n} className={`text-foreground text-[14px] leading-6 ${bold ? 'font-semibold' : ''}`}>{children}</Text>
)

/** A read's state: loading, refused, or nothing yet. */
export function GetLine({ g, empty, has }: { g: { loading: boolean; error: string | null }; empty?: string; has?: boolean }) {
  if (g.error) return <Text testID="get-error" className="text-destructive text-xs">{g.error}</Text>
  if (g.loading && !has) return <Muted>正在同步主的数据…</Muted>
  if (!has && empty) {
    return (
      <View className="rounded-2xl border border-dashed border-border bg-secondary/40 px-5 py-8 items-center">
        <Text className="text-muted-foreground text-sm">{empty}</Text>
      </View>
    )
  }
  return null
}

/** Agent-written text (readings, reviews, memory pages…): the markdown whitelist, never HTML. */
export function Md({ text }: { text: string | null | undefined }) {
  const tree = useMemo(() => parseMarkdown(text ?? ''), [text])
  if (!text) return null
  return <Markdown tree={tree} />
}

export function Field({ value, onChange, placeholder, multiline, testID, secure, mono, max, editable = true }: {
  value: string; onChange: (s: string) => void; placeholder?: string; multiline?: boolean; testID?: string; secure?: boolean; mono?: boolean; max?: number; editable?: boolean
}) {
  return (
    <TextInput
      testID={testID}
      value={value}
      onChangeText={onChange}
      placeholder={placeholder}
      placeholderTextColorClassName="accent-muted-foreground"
      multiline={multiline}
      secureTextEntry={secure}
      maxLength={max}
      editable={editable}
      autoCapitalize="none"
      autoCorrect={!secure && !mono}
      {...(secure ? { autoComplete: 'off' as const, importantForAutofill: 'no' as const, textContentType: 'none' as const } : {})}
      style={mono ? { fontFamily: 'Menlo, Consolas, monospace', fontSize: 12.5 } : undefined}
      className={`bg-background border border-border rounded-xl px-3.5 py-2.5 text-foreground text-[14px] ${multiline ? 'min-h-24' : ''} ${!editable ? 'opacity-60' : ''}`}
    />
  )
}

export function Chips<T extends string>({ options, value, onChange, testID }: { options: readonly { v: T; label: string }[]; value: T | null; onChange: (v: T) => void; testID?: string }) {
  return (
    <View testID={testID} className="flex-row flex-wrap gap-1.5">
      {options.map((o) => (
        <Pressable
          key={o.v}
          accessibilityRole="button"
          accessibilityState={{ selected: o.v === value }}
          onPress={() => onChange(o.v)}
          className={`px-3 py-1.5 rounded-full border ${o.v === value ? 'bg-primary border-primary' : 'bg-card border-border hover:bg-muted'}`}
        >
          <Text className={`text-xs font-medium ${o.v === value ? 'text-primary-foreground' : 'text-foreground'}`}>{o.label}</Text>
        </Pressable>
      ))}
    </View>
  )
}

/** Compact inline link for Section/Page header `right` slots (preserves testIDs without bulky card padding). */
export function ActionLink({ href, label, testID }: { href: Href; label: string; testID?: string }) {
  return (
    <Link href={href} asChild>
      <Pressable
        testID={testID}
        accessibilityRole="link"
        className="mac-no-drag flex-row items-center gap-1 px-2.5 py-1 rounded-lg hover:bg-muted active:opacity-75"
      >
        <Text className="text-primary text-xs font-medium">{label}</Text>
        <View className="text-primary"><Icon name="chevron" size={13} /></View>
      </Pressable>
    </Link>
  )
}

/** A clean elevated navigation row to another screen. */
export function Go({ href, label, hint, testID }: { href: Href; label: string; hint?: string; testID?: string }) {
  return (
    <Link href={href} asChild>
      <Pressable
        testID={testID}
        className="rounded-2xl border border-border bg-card px-4 py-3.5 flex-row items-center gap-3 hover:bg-secondary/70 active:opacity-80"
      >
        <Text className="text-foreground text-[14px] font-medium flex-1">{label}</Text>
        {hint ? (
          <View className="px-2 py-0.5 rounded-full bg-muted">
            <Text className="text-muted-foreground text-xs">{hint}</Text>
          </View>
        ) : null}
        <View className="text-muted-foreground"><Icon name="chevron" size={15} /></View>
      </Pressable>
    </Link>
  )
}

/** The busy op and refusal of one write target, and the refusal line. */
export function useTarget(target: string) {
  return useWrites(writes, (w) => ({ busy: w.busy(target), refusal: w.refusal(target) }))
}
export function TargetRefusal({ target }: { target: string }) {
  const { refusal } = useTarget(target)
  return <Refusal op={refusal} onDismiss={(id) => writes.dismiss(id)} />
}

/**
 * Widening (§底3): the hub said this save loosens these limits. Shown in full; the resend button stays off until I tick
 * the box, and it resends with exactly these keys. Cancel keeps my edits.
 */
export function WidenAck({ keys, notes, onAck, onCancel, busy }: { keys: string[]; notes?: Record<string, string>; onAck: (keys: string[]) => void; onCancel: () => void; busy?: boolean }) {
  const [ticked, setTicked] = useState(false)
  return (
    <View testID="widen-ack" className="rounded-2xl border border-destructive/60 bg-destructive/5 p-4 gap-2.5">
      <Text className="text-destructive text-sm font-semibold">这次改动属于权限放宽</Text>
      <Text className="text-foreground text-xs leading-5">保存后它能做的范围会变大，主列出放宽了以下项：</Text>
      {keys.map((k) => <Text key={k} selectable className="text-foreground text-xs font-mono">· {k}{notes?.[k] ? `：${notes[k]}` : ''}</Text>)}
      <Pressable testID="widen-tick" accessibilityRole="checkbox" accessibilityState={{ checked: ticked }} onPress={() => setTicked((t) => !t)} className="flex-row items-center gap-2.5 py-1">
        <View className={`w-5 h-5 rounded-md border items-center justify-center ${ticked ? 'bg-destructive border-destructive' : 'bg-card border-border'}`}>
          {ticked ? <Icon name="check" size={13} color="#ffffff" strokeWidth={2.5} /> : null}
        </View>
        <Text className="text-foreground text-sm">我知道这是放宽，确实要这样改</Text>
      </Pressable>
      <Row>
        <Btn variant="destructive" label="确认放宽并保存" disabled={!ticked || busy} onPress={() => onAck(keys)} testID="widen-confirm" />
        <Btn variant="ghost" label="先不改" onPress={onCancel} />
      </Row>
    </View>
  )
}

/** Yes / no before a write that can't be taken back here. */
export function useConfirm(): [ReactNode, (q: string, go: () => void) => void] {
  const [ask, setAsk] = useState<{ q: string; go: () => void } | null>(null)
  const node = ask ? (
    <View testID="confirm" className="rounded-2xl border border-border p-4 gap-3 bg-secondary">
      <Text className="text-foreground text-sm leading-6">{ask.q}</Text>
      <Row>
        <Btn variant="primary" label="确定" onPress={() => { const g = ask.go; setAsk(null); g() }} testID="confirm-yes" />
        <Btn variant="ghost" label="算了" onPress={() => setAsk(null)} />
      </Row>
    </View>
  ) : null
  return [node, (q, go) => setAsk({ q, go })]
}
