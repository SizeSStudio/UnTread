// Unit, store-integration & static contract tests for Issue #254:
// Cold start & perceived latency, RAM-only SWR cache, optimistic UI / write-queue wiring,
// WarRoom resilience, progressive disclosure, navigation targets, and copy/IA hygiene.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Event } from '../../../protocol/api/entities.ts'
import type { Live } from '../../shared/src/store/store.ts'
import { Store } from '../../shared/src/store/store.ts'
import { Writes } from '../../shared/src/conn/writes.ts'
import { makeW5Actions } from '../../shared/src/w5/actions.ts'
import {
  HUB_GET_CACHE_LIMIT,
  WORK_TAB_EVENT,
  approvalKindLabel,
  createMemorySwrCache,
  defaultWarRoomMembersOpen,
  mergeFailedAttachments,
  mergeStoreEvents,
  scrollToBottomPillMeta,
  selectAssistantLiveStreams,
  type FailedSendAttachment,
} from '../src/lib/workbench.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const desktopRoot = path.resolve(here, '../../desktop')
const readWeb = (rel: string) => readFileSync(path.join(webRoot, rel), 'utf8')
const readDesktop = (rel: string) => readFileSync(path.join(desktopRoot, rel), 'utf8')
const BANNED_TERM = '\u4e3b\u4eba'

describe('RAM-only bounded SWR cache for useHubGet (#254)', () => {
  it('hits, touches LRU order on get (not peek), evicts oldest past cap, and clears cleanly', () => {
    assert.equal(HUB_GET_CACHE_LIMIT, 64)
    const cache = createMemorySwrCache<string>(3)
    assert.deepEqual(cache.get('missing'), { hit: false })
    assert.deepEqual(cache.peek('missing'), { hit: false })

    cache.set('a', 'A')
    cache.set('b', 'B')
    cache.set('c', 'C')
    assert.equal(cache.size(), 3)

    // peek does not refresh LRU order; get promotes 'a' ahead of 'b'
    assert.deepEqual(cache.peek('b'), { hit: true, value: 'B' })
    assert.deepEqual(cache.get('a'), { hit: true, value: 'A' })

    // Adding 'd' must evict 'b' (the oldest untouched entry), keeping 'c', 'a', 'd'
    cache.set('d', 'D')
    assert.equal(cache.size(), 3)
    assert.deepEqual(cache.peek('b'), { hit: false })
    assert.deepEqual(cache.peek('a'), { hit: true, value: 'A' })
    assert.deepEqual(cache.peek('c'), { hit: true, value: 'C' })
    assert.deepEqual(cache.peek('d'), { hit: true, value: 'D' })

    cache.delete('c')
    assert.equal(cache.size(), 2)
    cache.clear()
    assert.equal(cache.size(), 0)
  })

  it('never writes SWR cache to localStorage and clears it when connection stops/unpairs', () => {
    const src = readWeb('src/lib/workbench.ts')
    assert.ok(src.includes('createMemorySwrCache'))
    assert.ok(src.includes("if (s.s === 'stopped') hubGetCache.clear()"))
    const swrSlice = src.slice(
      src.indexOf('export const HUB_GET_CACHE_LIMIT'),
      src.indexOf('export function localDateStr'),
    )
    assert.equal(swrSlice.includes('localStorage'), false, 'SWR cache must stay strictly RAM-only')
    assert.equal(swrSlice.includes('sessionStorage'), false, 'SWR cache must not touch sessionStorage')
  })
})

describe('FailedSend attachment recovery, live stream filtering & scroll pill cues (#254)', () => {
  const mkAtt = (id: string, name: string): FailedSendAttachment => ({
    id,
    name,
    mime: 'image/png',
    data_b64: 'AAAA',
    size: 1024,
    previewDataUrl: 'data:image/png;base64,AAAA',
  })

  it('merges failed attachments back into draft without duplicates and enforces cap', () => {
    const a1 = mkAtt('a1', 'shot1.png')
    const a2 = mkAtt('a2', 'shot2.png')
    const a3 = mkAtt('a3', 'doc.md')
    const a4 = mkAtt('a4', 'spec.pdf')
    const a5 = mkAtt('a5', 'extra.txt')

    const merged = mergeFailedAttachments([a1], [a1, a2, a3, a4, a5], 4)
    assert.deepEqual(
      merged.map((a) => a.id),
      ['a1', 'a2', 'a3', 'a4'],
    )
    assert.deepEqual(mergeFailedAttachments([a1], undefined), [a1])
  })

  it('filters tool live streams out of assistant LiveStreamBubble and computes scroll pill states', () => {
    const streams: Live[] = [
      { run: 'r1', item: 'i1', text: '正在回答…', chunks: 3, stale: false },
      { run: 'r1', item: 'i2', text: 'stdout chunk', chunks: 1, stale: false, tool: 'bash' },
      { run: 'r1', item: 'i3', text: '', chunks: null, stale: true },
    ]
    const assistantOnly = selectAssistantLiveStreams(streams)
    assert.deepEqual(
      assistantOnly.map((s) => s.item),
      ['i1', 'i3'],
    )

    assert.deepEqual(scrollToBottomPillMeta({ isStreaming: true, unreadCount: 0 }), {
      label: '正在回复',
      highlight: true,
    })
    assert.deepEqual(scrollToBottomPillMeta({ isStreaming: false, unreadCount: 2 }), {
      label: '有新消息',
      highlight: true,
    })
    assert.deepEqual(scrollToBottomPillMeta({ isStreaming: false, unreadCount: 0 }), {
      label: '回到底部',
      highlight: false,
    })
  })
})

describe('Store optimistic event overlays & IA helpers (#254)', () => {
  it('reflects w5.patchEvent immediately via Store overlay + mergeStoreEvents before reload()', async () => {
    const store = new Store()
    let resolveReq!: (res: { status: number; body: unknown; seq: number }) => void
    const fakeConn = {
      live: true,
      request: () =>
        new Promise<{ status: number; body: unknown; seq: number }>((r) => {
          resolveReq = r
        }),
      subscribe: () => () => {},
    }
    const writes = new Writes({ conn: fakeConn as never, store })
    const w5 = makeW5Actions(writes, store)

    const fetched: Event[] = [
      {
        id: '101',
        ts: 1_700_000_000_000,
        source: 'feishu',
        ref: 'feishu:msg:101',
        place: '产品群',
        actor: '同事A',
        kind: 'ask',
        level: 'reply',
        summary: '请确认下周排期',
        link: null,
        domain: 'work',
        matter_id: 7,
        topic: null,
        state: 'open',
        done_at: null,
        done_by: null,
      },
    ]

    for (const ev of fetched) store.current('event', ev, 10)
    const pending = w5.patchEvent('101', { state: 'done' })

    // Immediately after w5.patchEvent (before hub answers), store overlay reflects state='done'
    const mergedImmediate = mergeStoreEvents(fetched, store.list('event'))
    assert.equal(mergedImmediate[0]?.state, 'done')
    assert.equal(mergedImmediate[0]?.done_by, 'owner@client')

    // On hub refusal, overlay rolls back cleanly to 'open'
    resolveReq({ status: 403, body: { error: 'denied' }, seq: 11 })
    const res = await pending
    assert.equal(res.ok, false)
    const mergedAfterRollback = mergeStoreEvents(fetched, store.list('event'))
    assert.equal(mergedAfterRollback[0]?.state, 'open')
  })

  it('maps approval kinds to Chinese labels and collapses WarRoom members rail when Inspector is open', () => {
    assert.equal(approvalKindLabel('send'), '发消息确认')
    assert.equal(approvalKindLabel('plan'), '行动方案确认')
    assert.equal(approvalKindLabel('glance'), '节点授权')
    assert.equal(approvalKindLabel('ask'), '节点提问')
    assert.equal(approvalKindLabel('proposal'), '改进提案')
    assert.equal(approvalKindLabel('rollback'), '回滚确认')
    assert.equal(approvalKindLabel('custom'), 'custom')

    assert.equal(defaultWarRoomMembersOpen({ inspectorOpenProp: true }), false)
    assert.equal(defaultWarRoomMembersOpen({ inspectorOpenProp: false }), true)
    assert.equal(defaultWarRoomMembersOpen({ hasInspectorDom: true, persistedInspectorRaw: '0' }), false)
    assert.equal(defaultWarRoomMembersOpen({ hasInspectorDom: false, persistedInspectorRaw: '0' }), true)
    assert.equal(defaultWarRoomMembersOpen({ hasInspectorDom: false, persistedInspectorRaw: null }), false)
    assert.equal(WORK_TAB_EVENT, 'ut:work-tab')
  })
})

describe('Issue #254 static architecture, UX resilience & PD-02 hygiene contracts', () => {
  const mainTs = readDesktop('main.ts')
  const clientSrc = readWeb('src/conn/client.ts')
  const appSrc = readWeb('src/App.tsx')
  const chatViewSrc = readWeb('src/views/ChatView.tsx')
  const timelineSrc = readWeb('src/views/chat/ChatTimeline.tsx')
  const warRoomSrc = readWeb('src/views/rooms/WarRoomView.tsx')
  const workViewSrc = readWeb('src/views/WorkView.tsx')
  const runtimeStripSrc = readWeb('src/views/work/WorkRuntimeStrip.tsx')
  const tasksTabSrc = readWeb('src/views/work/TasksTab.tsx')
  const tidyTabSrc = readWeb('src/views/work/TidyEventsTab.tsx')
  const mattersTabSrc = readWeb('src/views/work/MattersTab.tsx')
  const matterDetailSrc = readWeb('src/components/MatterDetailView.tsx')
  const kbPanelSrc = readWeb('src/components/KbWorkbenchPanel.tsx')
  const kbViewerSrc = readWeb('src/views/kb/KbOriginalViewer.tsx')
  const kbDocsSrc = readWeb('src/views/kb/KbDocsListTab.tsx')
  const tierSwitcherSrc = readWeb('src/components/chat/TierSwitcher.tsx')
  const contextRingSrc = readWeb('src/components/chat/ContextRing.tsx')
  const inlineWidgetSrc = readWeb('src/components/widgets/InlineWidgetFrame.tsx')
  const artifactModalSrc = readWeb('src/components/widgets/ArtifactPreviewModal.tsx')
  const disagreementsSrc = readWeb('src/components/DisagreementsSection.tsx')
  const capsuleSrc = readWeb('src/components/TaskStatusCapsule.tsx')
  const sidebarSrc = readWeb('src/shell/workbench/WorkbenchSidebar.tsx')
  const titlebarSrc = readWeb('src/shell/workbench/WorkbenchTitlebar.tsx')
  const paletteSrc = readWeb('src/shell/CommandPalette.tsx')
  const focusSrc = readWeb('src/shell/inspector/DefaultFocusSummary.tsx')
  const matterInspSrc = readWeb('src/shell/inspector/MatterInspector.tsx')

  it('starts local Hub+Relay asynchronously in desktop/main.ts without blocking createWindow()', () => {
    assert.equal(mainTs.includes('await getLocalHub().ensureStarted()'), false)
    assert.ok(mainTs.includes('void getLocalHub()'))
    assert.ok(mainTs.includes('.ensureStarted()'))
    assert.ok(mainTs.includes("backend = SELFTEST ? 'mock-keychain' :"))
  })

  it('wires cold-start boot placeholder, store.loaded guard, loadOlder finally, and live stale cue', () => {
    assert.ok(clientSrc.includes('export function useBooted('))
    assert.ok(chatViewSrc.includes('useBooted()'))
    assert.ok(chatViewSrc.includes('data-testid="chat-boot-placeholder"'))
    assert.ok(chatViewSrc.includes('if (!store.loaded)'))
    assert.ok(chatViewSrc.includes('finally {\n      setPaging(false)'))
    assert.ok(chatViewSrc.includes('mergeFailedAttachments('))
    assert.ok(timelineSrc.includes('selectAssistantLiveStreams(live)'))
    assert.ok(timelineSrc.includes('data-testid="live-stream-stale"'))
    assert.ok(timelineSrc.includes('正在续接…'))
    assert.ok(timelineSrc.includes('disabled={!storeLoaded}'))
    assert.ok(timelineSrc.includes('failed-send-attachments-${item.id}'))
    assert.ok(timelineSrc.includes('scrollToBottomPillMeta('))
  })

  it('preserves ContextRing usage across reconnects, degrades InlineWidgetFrame on stageErr, and hardens WarRoomView', () => {
    assert.ok(contextRingSrc.includes('w5.compactThread('))
    assert.ok(contextRingSrc.includes('USAGE_SOURCE_LABELS'))
    assert.ok(inlineWidgetSrc.includes('!hasDesktopBridge || Boolean(stageErr)'))
    assert.equal(inlineWidgetSrc.includes('data-testid="widget-stage-error"'), false)
    assert.ok(artifactModalSrc.includes('w5.patchArtifact('))

    assert.ok(warRoomSrc.includes('w5.patchRoom('))
    assert.ok(warRoomSrc.includes('w5.postRoomMessage('))
    assert.ok(warRoomSrc.includes('defaultWarRoomMembersOpen('))
    assert.ok(warRoomSrc.includes('data-testid="room-scroll-to-bottom"'))
    // Reset effect must only depend on [roomId], never connState.s
    assert.match(warRoomSrc, /setMessages\(\[\]\)\s*\n\s*\}, \[roomId\]\)/)
  })

  it('wires w5 write queue, store event overlays, progressive disclosure, navigation targets, and clean copy', () => {
    assert.ok(tasksTabSrc.includes('areAllExecutorsHealthy'))
    assert.ok(tasksTabSrc.includes('data-testid="tasks-executor-toggle"'))
    assert.ok(mattersTabSrc.includes('w5.regroup('))
    assert.ok(kbPanelSrc.includes('KbWorkbench'))
    assert.ok(kbViewerSrc.includes('w5.updateKbDocMeta('))
    assert.ok(kbDocsSrc.includes('w5.updateKbDocMeta('))

    // Store event overlays in all 3 event surfaces
    assert.ok(workViewSrc.includes('mergeStoreEvents(eventsRes?.events, storeEvents)'))
    assert.ok(matterDetailSrc.includes('mergeStoreEvents(data?.events, storeEvents)'))
    assert.ok(matterInspSrc.includes('mergeStoreEvents(data?.events, storeEvents)'))

    // Progressive disclosure & Titlebar ease toggle
    assert.ok(runtimeStripSrc.includes('useState(false)'))
    assert.ok(runtimeStripSrc.includes('data-testid="work-runtime-strip-toggle"'))
    assert.ok(titlebarSrc.includes('data-testid="titlebar-ease-toggle"'))
    assert.ok(tierSwitcherSrc.includes('showEaseInMenu = false'))

    // Navigation targets & clickable TidyEventsTab
    assert.ok(appSrc.includes('WORK_TAB_EVENT'))
    assert.ok(appSrc.includes('requestedTab={workTabReq.tab}'))
    assert.ok(sidebarSrc.includes("dispatchWorkTab('tasks')"))
    assert.ok(focusSrc.includes("dispatchWorkTab('tasks')"))
    assert.ok(focusSrc.includes('useWaiting(store)'))
    assert.ok(focusSrc.includes('approvalKindLabel('))
    assert.equal(focusSrc.includes('{r.data.kind}'), false)
    assert.ok(paletteSrc.includes("dispatchWorkTab('tasks')"))
    assert.ok(paletteSrc.includes("dispatchWorkTab('approvals')"))
    assert.ok(tidyTabSrc.includes("onSelect({ kind: 'event', id: ev.id })"))

    // Sidebar archive icon & copy cleanup
    assert.ok(sidebarSrc.includes('Archive'))
    assert.equal(workViewSrc.includes('胶水层'), false)
    assert.ok(workViewSrc.includes('执行与审计轨迹'))
    assert.equal(disagreementsSrc.includes('（§0.2）'), false)
    assert.equal(titlebarSrc.includes('Noise NK'), false)
    assert.ok(titlebarSrc.includes('已加密连通'))
    assert.ok(titlebarSrc.includes('切浅色'))
    assert.ok(titlebarSrc.includes('切深色'))
    assert.equal(capsuleSrc.includes('看摘要'), false)
    assert.ok(capsuleSrc.includes('查看详情'))
    assert.ok(matterInspSrc.includes('matterStatusMeta(matter.status).label'))
    assert.ok(matterInspSrc.includes('matterDomainLabel(matter.domain)'))
    assert.ok(paletteSrc.includes('capsuleStage(t.data).label'))
    assert.ok(paletteSrc.includes('matterStatusMeta(m.data.status).label'))
    assert.equal(kbPanelSrc.includes('§读5.1'), false)
  })

  it('enforces zero raw HTML sinks, zero raw <a> links, zero hardcoded remote URLs, and zero banned honorific', () => {
    const ownedWebFiles: readonly [string, string][] = [
      ['conn/client.ts', clientSrc],
      ['App.tsx', appSrc],
      ['views/ChatView.tsx', chatViewSrc],
      ['views/chat/ChatTimeline.tsx', timelineSrc],
      ['views/rooms/WarRoomView.tsx', warRoomSrc],
      ['views/WorkView.tsx', workViewSrc],
      ['views/work/WorkRuntimeStrip.tsx', runtimeStripSrc],
      ['views/work/TasksTab.tsx', tasksTabSrc],
      ['views/work/TidyEventsTab.tsx', tidyTabSrc],
      ['views/work/MattersTab.tsx', mattersTabSrc],
      ['components/MatterDetailView.tsx', matterDetailSrc],
      ['components/KbWorkbenchPanel.tsx', kbPanelSrc],
      ['components/chat/TierSwitcher.tsx', tierSwitcherSrc],
      ['components/chat/ContextRing.tsx', contextRingSrc],
      ['components/widgets/InlineWidgetFrame.tsx', inlineWidgetSrc],
      ['components/widgets/ArtifactPreviewModal.tsx', artifactModalSrc],
      ['components/DisagreementsSection.tsx', disagreementsSrc],
      ['components/TaskStatusCapsule.tsx', capsuleSrc],
      ['shell/workbench/WorkbenchSidebar.tsx', sidebarSrc],
      ['shell/workbench/WorkbenchTitlebar.tsx', titlebarSrc],
      ['shell/CommandPalette.tsx', paletteSrc],
      ['shell/inspector/DefaultFocusSummary.tsx', focusSrc],
      ['shell/inspector/MatterInspector.tsx', matterInspSrc],
    ]
    for (const [name, src] of ownedWebFiles) {
      assert.equal(src.includes(BANNED_TERM), false, `${name} must not contain banned honorific`)
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
      assert.equal(/<a[\s>]/.test(src), false, `${name} must not render raw <a> links`)
      assert.equal(/https?:\/\//i.test(src), false, `${name} must not embed remote http(s) URLs`)
    }
  })
})
