// Unit & static regression tests for Issue #302: 6 narrow-screen Android layout & interaction fixes.
// Fictional data only.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'
import type { Approval, Matter } from '../../../protocol/api/entities.ts'
import { Store } from '../../shared/src/store/store.ts'
import { isPairingRoute, shouldHideUnpairedBanner } from '../src/ui/connBannerLogic.ts'
import { NATIVE_ICON_GLYPHS, resolveNativeIconClassName } from '../src/ui/iconNative.ts'
import { COMPACT_BREAKPOINT, isCompactWidth } from '../src/ui/layout.ts'
import { buildWaiting } from '../src/waiting.ts'
import { prefetchOpenMatters, waitingBackLabel } from '../src/waitingSync.ts'
import type { ReadConn } from '../src/w5/fetch.ts'

const APP_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const readApp = (rel: string) => fs.readFileSync(path.join(APP_ROOT, rel), 'utf8')

function mkApproval(id: string): Approval {
  return {
    id, kind: 'send', status: 'pending', origin_lane: 'triage', run_id: null, task_id: null, requester: 'test',
    channel: 'feishu', target: { chat_id: 'oc_fake' }, as_identity: 'user', title: `虚构审批 ${id}`,
    draft: '好的，明早同步。', draft_version: 1, request: null, request_blob: null, options: null, answer: null,
    context: null, context_blob: null, refs: null, checks: null, expires_at: null, decided_by: null, decided_at: null,
    decide_note: null, final_text: null, result: null, matter_id: null, delivery: null, ts: 1000, snooze: null,
    snooze_until: null,
  }
}

function mkMatter(id: string, over: Partial<Matter> = {}): Matter {
  return {
    id, title: `虚构事项 ${id}`, domain: 'work', lane: null, status: 'open', close_condition: null, keys: [],
    parent_id: null, merged_into: null, paused_at: null, last_activity_at: 2000, opened_at: 1000, closed_at: null,
    reviewed_at: null, waiting_on: 'me', wait_since: 1500, ...over,
  }
}

// ── 1. Narrow-screen breakpoint & chat header non-overlap ────────────────────────────────────────────────────

test('302-1: isCompactWidth triggers below 640dp and chat header prevents conn-pill overlap while keeping testIDs', () => {
  assert.equal(COMPACT_BREAKPOINT, 640)
  for (const w of [320, 360, 400, 424, 430, 639]) assert.equal(isCompactWidth(w), true, `width ${w} should be compact`)
  for (const w of [640, 768, 840, 1280]) assert.equal(isCompactWidth(w), false, `width ${w} should not be compact`)

  const indexSrc = readApp('app/(tabs)/index.tsx')
  const chatPart = indexSrc.slice(indexSrc.indexOf('export default function Chat'))
  assert.match(chatPart, /isCompactWidth\(width\)/)
  assert.match(chatPart, /flex-1 min-w-0 overflow-hidden/)
  assert.match(chatPart, /mac-no-drag shrink-0 flex-row items-center/)
  for (const id of ['first-screen', 'conn-pill', 'conn-pill-text', 'today-link', 'waiting-link', 'waiting-link-quiet']) {
    assert.ok(chatPart.includes(`testID="${id}"`), `Chat header must keep testID="${id}"`)
  }
  // Ensure UnpairedWelcome copy aligned with #301 (ut-hub) remains intact
  const welcomePart = indexSrc.slice(0, indexSrc.indexOf('export default function Chat'))
  assert.match(welcomePart, /连上你自己的主实例（ut-hub）即可开始对话/)
})

// ── 2. <Go /> vertical two-line layout on narrow screens ─────────────────────────────────────────────────────

test('302-2: <Go /> stacks label and hint vertically in a min-w-0 column so titles never vanish or wrap one-char per line', () => {
  const pageSrc = readApp('src/ui/page.tsx')
  const goStart = pageSrc.indexOf('export function Go(')
  const goEnd = pageSrc.indexOf('export function useTarget(')
  assert.ok(goStart > 0 && goEnd > goStart)
  const goSrc = pageSrc.slice(goStart, goEnd)

  assert.match(goSrc, /min-w-0/)
  assert.doesNotMatch(goSrc, /rounded-full bg-muted/, 'hint must not sit inside a non-shrinking horizontal pill')
  assert.match(goSrc, /<Icon name="chevron" size=\{15\} className="text-muted-foreground shrink-0" \/>/)

  // Verify key screen entry testIDs remain untouched
  const selfSrc = readApp('app/self/index.tsx')
  assert.match(selfSrc, /testID="go-status"/)
  const jueSrc = readApp('app/(tabs)/jue.tsx')
  assert.match(jueSrc, /testID="go-timeline"/)
  assert.match(jueSrc, /testID="go-disagreements"/)
})

// ── 3. Native Icon explicit color propagation & monochrome non-Emoji glyphs ──────────────────────────────────

test('302-3: Icon.native glyphs avoid color Emoji (U+2600 sun, U+2611 tasks) and resolveNativeIconClassName colors RN Text directly', () => {
  for (const [name, glyph] of Object.entries(NATIVE_ICON_GLYPHS)) {
    assert.ok(glyph.length > 0, `glyph for ${name} must be non-empty`)
    assert.notEqual(glyph, '\u2600', `glyph for ${name} must not use U+2600 color Emoji sun`)
    assert.notEqual(glyph, '\u2611', `glyph for ${name} must not use U+2611 Emoji ballot check`)
  }
  for (const name of ['sun', 'jue', 'tasks'] as const) {
    const g = NATIVE_ICON_GLYPHS[name]
    assert.equal(/\p{Emoji_Presentation}/u.test(g), false, `${name} glyph ${g} must not have Emoji_Presentation`)
    assert.equal(/\p{Extended_Pictographic}/u.test(g), false, `${name} glyph ${g} must not be Extended_Pictographic`)
  }

  // ClassName resolution for RN <Text>
  assert.equal(resolveNativeIconClassName(undefined, undefined), 'text-foreground')
  assert.equal(resolveNativeIconClassName('text-warning-foreground', undefined), 'text-warning-foreground')
  assert.equal(resolveNativeIconClassName('text-primary-foreground shrink-0', undefined), 'text-primary-foreground shrink-0')
  assert.equal(resolveNativeIconClassName('shrink-0', undefined), 'text-foreground shrink-0')
  assert.equal(resolveNativeIconClassName('text-xs shrink-0', undefined), 'text-foreground text-xs shrink-0')
  assert.equal(resolveNativeIconClassName('text-[#ffffff]', undefined), 'text-[#ffffff]')
  assert.equal(resolveNativeIconClassName(undefined, '#1b4b6b'), undefined)
  assert.equal(resolveNativeIconClassName('shrink-0', '#1b4b6b'), 'shrink-0')

  // Key interactive surfaces pass semantic color directly onto <Icon /> rather than wrapping in <View className="text-...">
  const indexChat = readApp('app/(tabs)/index.tsx').slice(readApp('app/(tabs)/index.tsx').indexOf('export default function Chat'))
  assert.match(indexChat, /<Icon name="bell" size=\{14\} className="text-warning-foreground shrink-0" \/>/)
  assert.doesNotMatch(indexChat, /<View className="text-[^"]*"><Icon/)

  for (const rel of ['app/(tabs)/waiting.tsx', 'app/(tabs)/ban.tsx', 'app/(tabs)/tasks.tsx', 'src/chat/Composer.tsx', 'src/chat/Timeline.tsx', 'src/ui/page.tsx']) {
    const src = readApp(rel)
    assert.doesNotMatch(src, /<View className=\{?['"]?text-[^>]*>\s*<Icon/, `${rel} must pass color className directly to <Icon />`)
  }
})

// ── 4. First-screen 「等你 N」 count consistency & /waiting back button label ────────────────────────────────

test('302-4: prefetchOpenMatters hydrates store so first-screen waiting count matches /waiting (3 -> 13 eliminated)', async () => {
  const store = new Store()
  store.bootstrap({
    seq: 10,
    threads: [],
    timelines: {},
    runs: [],
    approvals: [mkApproval('1'), mkApproval('2'), mkApproval('3')],
    tasks: [],
    devices: [],
    nodes: [],
  })

  // Before prefetch: only the 3 bootstrap approvals are visible
  const before = buildWaiting({
    approvals: store.list('approval').map((r) => r.data),
    tasks: store.list('task').map((r) => r.data),
    matters: store.list('matter').map((r) => r.data),
  })
  assert.equal(before.count, 3)

  const calls: Array<{ method: string; path: string; query?: Record<string, string | undefined> }> = []
  const matters = [
    ...Array.from({ length: 10 }, (_, i) => mkMatter(String(100 + i), { waiting_on: 'me' })),
    mkMatter('200', { waiting_on: 'them' }), // open but waiting on someone else: must not inflate count
  ]
  const mockConn: ReadConn = {
    live: true,
    request: async (method, reqPath, opts) => {
      calls.push({ method, path: reqPath, query: opts?.query })
      return { t: 'res', id: 1, status: 200, body: { seq: 11, matters } }
    },
  }

  const res = await prefetchOpenMatters(mockConn, store)
  assert.deepEqual(res, { ok: true, count: 11, seq: 11 })
  assert.deepEqual(calls, [{ method: 'GET', path: '/api/v1/matters', query: { status: 'open' } }])

  const after = buildWaiting({
    approvals: store.list('approval').map((r) => r.data),
    tasks: store.list('task').map((r) => r.data),
    matters: store.list('matter').map((r) => r.data),
  })
  assert.equal(after.count, 13)
  assert.equal(after.byKind.approval, 3)
  assert.equal(after.byKind.matter, 10)

  // Cancelled prefetch must not mutate store
  const store2 = new Store()
  const cancelledRes = await prefetchOpenMatters(mockConn, store2, { cancelled: () => true })
  assert.equal(cancelledRes.ok, false)
  assert.equal(store2.list('matter').length, 0)

  // Error response fails quietly without throwing
  const errConn: ReadConn = { live: true, request: async () => ({ t: 'res', id: 2, status: 500, body: { error: 'boom' } }) }
  const errRes = await prefetchOpenMatters(errConn, store2)
  assert.equal(errRes.ok, false)
  assert.equal(store2.list('matter').length, 0)
})

test('302-4: Root layout prefetches open matters on paired+live and /waiting removes legacy single-char 「办」', () => {
  assert.equal(waitingBackLabel(true), '返回')
  assert.equal(waitingBackLabel(false), '办事')

  const layoutSrc = readApp('app/_layout.tsx')
  assert.match(layoutSrc, /prefetchOpenMatters\(conn, store/)
  assert.match(layoutSrc, /if \(!paired \|\| !live\) return/)

  const waitingSrc = readApp('app/(tabs)/waiting.tsx')
  assert.doesNotMatch(waitingSrc, />办<\/Text>/, 'waiting.tsx must not render legacy single-char 「办」')
  assert.match(waitingSrc, /waitingBackLabel\(/)
  assert.match(waitingSrc, /testID="waiting"/)
  assert.match(waitingSrc, /testID="waiting-tab"/)
  assert.match(waitingSrc, /testID="waiting-back"/)
})

// ── 5. Hide redundant unpaired banner on /pair and /setup ────────────────────────────────────────────────────

test('302-5: ConnBanner hides redundant unpaired prompt on /pair and /setup while keeping real errors visible', () => {
  for (const p of ['/pair', '/pair/', '/pair?next=%2Fitem%2F1', '/setup', '/setup/', '/setup/ssh']) {
    assert.equal(isPairingRoute(p), true, `${p} should match pairing route`)
    assert.equal(shouldHideUnpairedBanner('idle', false, p), true)
    assert.equal(shouldHideUnpairedBanner('stopped', false, p), true)
    assert.equal(shouldHideUnpairedBanner('pair_failed', false, p), false, 'pair_failed must stay visible')
    assert.equal(shouldHideUnpairedBanner('auth_failed', false, p), false, 'auth_failed must stay visible')
    assert.equal(shouldHideUnpairedBanner('retry', false, p), false)
    assert.equal(shouldHideUnpairedBanner('idle', true, p), false, 'hub offline must stay visible')
  }

  for (const p of ['/', '/ban', '/jue', '/gai', '/self', '/pairing', '/setup-guide', null, undefined]) {
    assert.equal(isPairingRoute(p), false, `${String(p)} must not match pairing route`)
    assert.equal(shouldHideUnpairedBanner('idle', false, p), false)
    assert.equal(shouldHideUnpairedBanner('stopped', false, p), false)
  }

  const bannerSrc = readApp('src/ui/ConnBanner.tsx')
  assert.match(bannerSrc, /usePathname/)
  assert.match(bannerSrc, /shouldHideUnpairedBanner\(s\.s, away, pathname\)/)
  assert.match(bannerSrc, /testID=\{away \? 'hub-offline' : 'conn-banner'\}/)
})

// ── 6. Compact full-width assistant message layout on narrow phones ──────────────────────────────────────────

test('302-6: Timeline switches assistant replies (both settled and streaming) to compact top header on narrow phones', () => {
  const timelineSrc = readApp('src/chat/Timeline.tsx')
  assert.match(timelineSrc, /useWindowDimensions/)
  assert.match(timelineSrc, /isCompactWidth\(width\)/)
  assert.match(timelineSrc, /function AssistantMessage/)
  assert.match(timelineSrc, /testID="assistant-header-compact"/)
  // Both ItemRow and LiveRow delegate to AssistantMessage
  const usages = timelineSrc.match(/<AssistantMessage\b/g) ?? []
  assert.equal(usages.length, 2, 'both settled ItemRow and streaming LiveRow must share AssistantMessage')
})
