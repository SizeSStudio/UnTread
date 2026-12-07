// Unit & static contract tests for Wave 3 Chat Ergonomics, Global Search,
// Sequential 「等你」 Triage, Workspace Files Browser, War Rooms Shell Integration & ReconnectingBanner.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import { CompactRes, ContextUsageRes } from '../../../protocol/api/diagnostics.ts'
import { RoomsRes } from '../../../protocol/api/rooms.ts'
import { SearchRes, WorkspaceListRes, WorkspaceReadRes } from '../../../protocol/api/search.ts'
import {
  PASTE_FOLD_MAX_CHARS,
  PASTE_FOLD_MAX_LINES,
  RECENT_VISITED_KEY,
  clampLightboxZoom,
  clampTriageIndex,
  composeDraftWithFoldedPastes,
  contextRingTone,
  countTextLines,
  createFoldedPaste,
  createQuotePressGuard,
  directoryBreadcrumbs,
  filterWorkspaceEntries,
  formatFileMention,
  formatQuoteMarkdown,
  formatTokenCount,
  highlightMatchSegments,
  inferCodeLangFromPath,
  isSafeLightboxSrc,
  loadRecentVisited,
  mergeFailedIntoDraft,
  mergeQuoteIntoDraft,
  parentWorkspacePath,
  parseSearchHitRef,
  parseSearchPrefix,
  recordRecentVisited,
  shouldFoldPaste,
  shouldShowReconnectingBanner,
  stepTriageIndex,
} from '../src/lib/workbench.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webSrc = path.resolve(here, '../src')
const readWebSrc = (rel: string) => readFileSync(path.join(webSrc, rel), 'utf8')
const BANNED_TERM = '\u4e3b\u4eba'

function makeMemoryStorage() {
  const map = new Map<string, string>()
  return {
    map,
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => {
      map.set(k, v)
    },
    removeItem: (k: string) => {
      map.delete(k)
    },
  }
}

describe('QuoteSelectionOverlay helpers & press-start guard', () => {
  it('formats single-line and multi-line selections into Markdown blockquotes and merges without clobbering draft', () => {
    assert.equal(formatQuoteMarkdown('   '), '')
    assert.equal(formatQuoteMarkdown('核心结论'), '> 核心结论\n\n')
    assert.equal(formatQuoteMarkdown('第一行\r\n\r\n第三行'), '> 第一行\n>\n> 第三行\n\n')

    assert.equal(mergeQuoteIntoDraft('', '请核对配置'), '> 请核对配置\n\n')
    assert.equal(mergeQuoteIntoDraft('我补充一点：', '第一段'), '我补充一点：\n\n> 第一段\n\n')
  })

  it('defers empty selectionchange while pressing Quote button and clears on aborted press release', async () => {
    const guard = createQuotePressGuard()
    assert.equal(guard.isPressing(), false)
    assert.equal(guard.onSelectionEmpty(), false)

    guard.pressStart()
    assert.equal(guard.isPressing(), true)
    assert.equal(guard.onSelectionEmpty(), true, 'empty selection during press must be deferred')

    let cleared = false
    guard.pressEnd(() => {
      cleared = true
    })
    assert.equal(cleared, false, 'clear must be deferred past synchronous click dispatch')
    await new Promise((r) => setTimeout(r, 10))
    assert.equal(cleared, true, 'aborted press clears after release tick')
    assert.equal(guard.isPressing(), false)

    // Clicking Quote calls reset() synchronously before release timer fires
    let clearedAfterReset = false
    guard.pressStart()
    guard.onSelectionEmpty()
    guard.pressEnd(() => {
      clearedAfterReset = true
    })
    guard.reset()
    await new Promise((r) => setTimeout(r, 10))
    assert.equal(clearedAfterReset, false)
  })
})

describe('FoldedPasteChip thresholds & payload composition', () => {
  it('folds pastes exceeding 6 lines or 800 characters and keeps short text inline', () => {
    assert.equal(PASTE_FOLD_MAX_LINES, 6)
    assert.equal(PASTE_FOLD_MAX_CHARS, 800)

    const sixLines = 'a\nb\nc\nd\ne\nf'
    const sevenLines = 'a\nb\nc\nd\ne\nf\ng'
    assert.equal(countTextLines(sixLines), 6)
    assert.equal(shouldFoldPaste(sixLines), false)
    assert.equal(shouldFoldPaste(sevenLines), true)

    assert.equal(shouldFoldPaste('x'.repeat(800)), false)
    assert.equal(shouldFoldPaste('x'.repeat(801)), true)
    assert.equal(shouldFoldPaste(''), false)
  })

  it('composes draft and multiple folded paste chips cleanly without truncation', () => {
    const p1 = createFoldedPaste('line1\nline2\nline3\nline4\nline5\nline6\nline7', 1, 'p1')
    const p2 = createFoldedPaste('log-a\r\nlog-b\r\nlog-c\r\nlog-d\r\nlog-e\r\nlog-f\r\nlog-g', 2, 'p2')
    assert.equal(p1.lines, 7)
    assert.equal(p2.lines, 7)
    assert.equal(p2.text.includes('\r'), false)

    const full = composeDraftWithFoldedPastes('请帮我排查这两段日志：', [p1, p2])
    assert.equal(full, `请帮我排查这两段日志：\n\n${p1.text}\n\n${p2.text}`)

    const onlyPastes = composeDraftWithFoldedPastes('   ', [p1])
    assert.equal(onlyPastes, p1.text)
  })
})

describe('ContextRing thresholds, formatting & protocol schemas', () => {
  it('classifies warning (>=75%) and danger (>=90%) tones and formats token counts cleanly', () => {
    assert.equal(contextRingTone(0), 'normal')
    assert.equal(contextRingTone(74.9), 'normal')
    assert.equal(contextRingTone(75), 'warn')
    assert.equal(contextRingTone(89.9), 'warn')
    assert.equal(contextRingTone(90), 'danger')
    assert.equal(contextRingTone(100), 'danger')

    assert.equal(formatTokenCount(420), '420')
    assert.equal(formatTokenCount(2400), '2.4k')
    assert.equal(formatTokenCount(128_000), '128k')
    assert.equal(formatTokenCount(1_250_000), '1.3M')
  })

  it('parses valid ContextUsageRes and CompactRes payloads', () => {
    const usage = ContextUsageRes.safeParse({
      lane: 'console:main',
      used: 84_000,
      window: 100_000,
      pct: 84,
      compacting: false,
      source: 'pi',
    })
    assert.equal(usage.success, true)

    const compact = CompactRes.safeParse({
      ok: true,
      lane: 'console:main',
      before_tokens: 84_000,
      after_tokens: 21_000,
      summary: '已保留最近 8 轮对话与关键决策',
    })
    assert.equal(compact.success, true)
  })
})

describe('ImageLightbox zoom bounds, MIME allowlist & failed send recovery', () => {
  it('clamps zoom smoothly and strictly allows only safe same-origin blob:/bitmap data: URLs', () => {
    assert.equal(clampLightboxZoom(0.1), 0.5)
    assert.equal(clampLightboxZoom(1.25), 1.25)
    assert.equal(clampLightboxZoom(9.5), 4)
    assert.equal(clampLightboxZoom(Number.NaN), 1)

    assert.equal(isSafeLightboxSrc('blob:null/abc-123'), true)
    assert.equal(isSafeLightboxSrc('data:image/png;base64,iVBORw0KGgo='), true)
    assert.equal(isSafeLightboxSrc('data:image/jpeg;base64,/9j/4AAQ'), true)
    assert.equal(isSafeLightboxSrc('data:image/webp;base64,UklGRg=='), true)
    assert.equal(isSafeLightboxSrc('data:image/gif;base64,R0lGODlh'), true)

    assert.equal(isSafeLightboxSrc('data:image/svg+xml;base64,PHN2Zz4='), false)
    assert.equal(isSafeLightboxSrc('data:text/html;base64,PHNjcmlwdD4='), false)
    assert.equal(isSafeLightboxSrc('javascript:alert(1)'), false)
    assert.equal(isSafeLightboxSrc(''), false)
  })

  it('merges failed message text back into composer draft without losing in-progress edits', () => {
    assert.equal(mergeFailedIntoDraft('', '失败的消息'), '失败的消息')
    assert.equal(mergeFailedIntoDraft('正在写的新内容', '失败的消息'), '失败的消息\n\n正在写的新内容')
  })
})

describe('Global ⌘K Search prefixes, highlighting, refs & Recent storage', () => {
  it('parses #, @, and > scope prefixes and extracts clean queries', () => {
    assert.deepEqual(parseSearchPrefix('#测试修复'), { scope: 'tasks', query: '测试修复' })
    assert.deepEqual(parseSearchPrefix('@ 支付重构'), { scope: 'rooms', query: '支付重构' })
    assert.deepEqual(parseSearchPrefix('> 主题'), { scope: 'actions', query: '主题' })
    assert.deepEqual(parseSearchPrefix('普通关键词'), { scope: null, query: '普通关键词' })
  })

  it('splits snippet text into safe highlight segments without regex injection', () => {
    const segs = highlightMatchSegments('修复 WebSocket (v2) 重连逻辑', 'websocket (v2)')
    assert.deepEqual(
      segs.filter((s) => s.match).map((s) => s.text),
      ['WebSocket', '(v2)'],
    )
    assert.equal(segs.map((s) => s.text).join(''), '修复 WebSocket (v2) 重连逻辑')
    assert.deepEqual(highlightMatchSegments('纯文本', '   '), [{ text: '纯文本', match: false }])
  })

  it('parses navigation refs and tracks bounded deduplicated Recent history in storage', () => {
    assert.deepEqual(parseSearchHitRef('thread:th-42'), { kind: 'thread', id: 'th-42' })
    assert.deepEqual(parseSearchHitRef('room:rm-7'), { kind: 'room', id: 'rm-7' })
    assert.deepEqual(parseSearchHitRef('page:docs/guide.md'), { kind: 'page', id: 'docs/guide.md' })
    assert.equal(parseSearchHitRef('invalid-ref'), null)

    const storage = makeMemoryStorage()
    recordRecentVisited({ kind: 'thread', id: 't1', title: '架构讨论', ts: 100 }, storage)
    recordRecentVisited({ kind: 'room', id: 'r1', title: '压测作战室', ts: 200 }, storage)
    recordRecentVisited({ kind: 'thread', id: 't1', title: '架构讨论（新）', ts: 300 }, storage)

    const recent = loadRecentVisited(storage)
    assert.equal(recent.length, 2)
    assert.deepEqual(
      recent.map((x) => `${x.kind}:${x.id}:${x.title}`),
      ['thread:t1:架构讨论（新）', 'room:r1:压测作战室'],
    )

    // Corrupt JSON fails gracefully to empty array
    storage.map.set(RECENT_VISITED_KEY, '{not-json')
    assert.deepEqual(loadRecentVisited(storage), [])
  })

  it('validates SearchRes & RoomsRes protocol schemas', () => {
    const search = SearchRes.safeParse({
      q: '支付回调',
      scope: 'all',
      hits: [
        {
          kind: 'room_message',
          id: 'rm-1',
          title: '支付回调重构作战室',
          snippet: '已完成幂等锁压测',
          ref: 'room:room-1',
          ts: 1_750_000_000_000,
        },
      ],
    })
    assert.equal(search.success, true)

    const rooms = RoomsRes.safeParse({ seq: 12, rooms: [] })
    assert.equal(rooms.success, true)
  })
})

describe('WorkspaceFilesPane, WaitingTriageModal & ReconnectingBanner helpers', () => {
  it('computes breadcrumbs, parent paths, sorted filtering, code langs, and @mentions cleanly', () => {
    assert.deepEqual(directoryBreadcrumbs('clients/web/src'), [
      { label: 'clients', path: 'clients' },
      { label: 'web', path: 'clients/web' },
      { label: 'src', path: 'clients/web/src' },
    ])
    assert.equal(parentWorkspacePath('clients/web/src'), 'clients/web')
    assert.equal(parentWorkspacePath('clients'), '')
    assert.equal(parentWorkspacePath(''), '')

    const sorted = filterWorkspaceEntries(
      [
        { name: 'zeta.ts', path: 'src/zeta.ts', kind: 'file' },
        { name: 'components', path: 'src/components', kind: 'dir' },
        { name: 'alpha.ts', path: 'src/alpha.ts', kind: 'file' },
      ],
      '',
    )
    assert.deepEqual(
      sorted.map((e) => e.name),
      ['components', 'alpha.ts', 'zeta.ts'],
    )
    assert.equal(filterWorkspaceEntries(sorted, 'alpha').length, 1)

    assert.equal(inferCodeLangFromPath('src/App.tsx'), 'tsx')
    assert.equal(inferCodeLangFromPath('Dockerfile'), 'dockerfile')
    assert.equal(formatFileMention('/src/index.ts', 42), '@src/index.ts:42 ')
    assert.equal(formatFileMention('README.md'), '@README.md ')

    assert.equal(
      WorkspaceListRes.safeParse({
        root: 'main',
        path: 'src',
        entries: [{ name: 'index.ts', path: 'src/index.ts', kind: 'file', size: 120 }],
      }).success,
      true,
    )
    assert.equal(
      WorkspaceReadRes.safeParse({
        root: 'main',
        path: 'src/index.ts',
        size: 120,
        truncated: false,
        content: 'export const ok = true\n',
        total_lines: 1,
        start_line: 1,
      }).success,
      true,
    )
  })

  it('steps triage index cyclically and guards ReconnectingBanner visibility accurately', () => {
    assert.equal(clampTriageIndex(5, 3), 2)
    assert.equal(clampTriageIndex(-1, 3), 0)
    assert.equal(clampTriageIndex(2, 0), 0)
    assert.equal(stepTriageIndex(0, 1, 3), 1)
    assert.equal(stepTriageIndex(2, 1, 3), 0)
    assert.equal(stepTriageIndex(0, -1, 3), 2)

    // Silent on cold start before any live session
    assert.equal(
      shouldShowReconnectingBanner({ connState: 'connecting', hadLiveSession: false, hasPairing: true }),
      false,
    )
    // Shown when a live session drops
    assert.equal(
      shouldShowReconnectingBanner({ connState: 'retry', hadLiveSession: true, hasPairing: true }),
      true,
    )
    // Shown on explicit uncached action failure even before live
    assert.equal(
      shouldShowReconnectingBanner({
        connState: 'waiting_hub',
        hadLiveSession: false,
        uncachedFailure: true,
        hasPairing: true,
      }),
      true,
    )
    // Never shown while live or unpaired
    assert.equal(
      shouldShowReconnectingBanner({ connState: 'live', hadLiveSession: true, hasPairing: true }),
      false,
    )
    assert.equal(
      shouldShowReconnectingBanner({ connState: 'retry', hadLiveSession: true, hasPairing: false }),
      false,
    )
  })
})

describe('Wave 3 UI integration, security & PD-02 hygiene contracts', () => {
  const ownedFiles = [
    'components/chat/QuoteSelectionOverlay.tsx',
    'components/chat/FoldedPasteChip.tsx',
    'components/chat/ContextRing.tsx',
    'components/chat/ImageLightbox.tsx',
    'components/chat/LocalFilePreviewModal.tsx',
    'components/chat/WorkspaceFilesPane.tsx',
    'components/WaitingTriageModal.tsx',
    'components/ReconnectingBanner.tsx',
    'views/chat/ChatComposer.tsx',
    'views/chat/ChatTimeline.tsx',
    'views/ChatView.tsx',
    'shell/CommandPalette.tsx',
    'shell/workbench/WorkbenchSidebar.tsx',
    'shell/workbench/WorkbenchTitlebar.tsx',
    'shell/InspectorPane.tsx',
    'shell/WorkbenchShell.tsx',
    'lib/workbench.ts',
  ] as const

  const sources = new Map(ownedFiles.map((rel) => [rel, readWebSrc(rel)]))

  it('wires all Chat ergonomics, Global Search, Triage, Workspace Files, War Rooms & ReconnectingBanner contracts', () => {
    const quoteSrc = sources.get('components/chat/QuoteSelectionOverlay.tsx')!
    assert.ok(quoteSrc.includes('onMouseDown'))
    assert.ok(quoteSrc.includes('e.preventDefault()'))
    assert.ok(quoteSrc.includes('pressStart'))
    assert.ok(quoteSrc.includes('data-testid="quote-selection-btn"'))

    const pasteSrc = sources.get('components/chat/FoldedPasteChip.tsx')!
    assert.ok(pasteSrc.includes('粘贴文本 #'))
    assert.ok(pasteSrc.includes('data-testid="folded-paste-bar"'))

    const ringSrc = sources.get('components/chat/ContextRing.tsx')!
    assert.ok(ringSrc.includes('/context'))
    assert.ok(ringSrc.includes('/compact'))
    assert.ok(ringSrc.includes('立即压缩上下文 (/compact)'))

    const lightboxSrc = sources.get('components/chat/ImageLightbox.tsx')!
    assert.ok(lightboxSrc.includes('data-testid="image-lightbox"'))
    assert.ok(lightboxSrc.includes('isSafeLightboxSrc'))

    const filePreviewSrc = sources.get('components/chat/LocalFilePreviewModal.tsx')!
    assert.ok(filePreviewSrc.includes('/api/v1/workspace/file'))
    assert.ok(filePreviewSrc.includes('data-highlighted='))

    const filesPaneSrc = sources.get('components/chat/WorkspaceFilesPane.tsx')!
    assert.ok(filesPaneSrc.includes('/api/v1/workspace/files'))
    assert.ok(filesPaneSrc.includes('LocalFilePreviewModal'))

    const timelineSrc = sources.get('views/chat/ChatTimeline.tsx')!
    assert.ok(timelineSrc.includes('onSendPrompt={onPrefillPrompt}'))
    assert.ok(timelineSrc.includes('QuoteSelectionOverlay'))
    assert.ok(timelineSrc.includes('放回编辑'))
    assert.ok(timelineSrc.includes('丢弃'))

    const chatViewSrc = sources.get('views/ChatView.tsx')!
    assert.ok(chatViewSrc.includes('<ContextRing'))
    assert.ok(chatViewSrc.includes('<ImageLightbox'))
    assert.ok(chatViewSrc.includes('composeDraftWithFoldedPastes'))

    const paletteSrc = sources.get('shell/CommandPalette.tsx')!
    assert.ok(paletteSrc.includes('/api/v1/search'))
    assert.ok(paletteSrc.includes('data-testid="cmd-scope-chips"'))
    assert.ok(paletteSrc.includes('180'))
    assert.ok(paletteSrc.includes('最近访问'))

    const triageSrc = sources.get('components/WaitingTriageModal.tsx')!
    assert.ok(triageSrc.includes('data-testid="waiting-triage-modal"'))
    assert.ok(triageSrc.includes('⌘⇧W'))

    const bannerSrc = sources.get('components/ReconnectingBanner.tsx')!
    assert.ok(bannerSrc.includes("position: 'absolute'"))
    assert.ok(bannerSrc.includes('立即重连'))

    const inspectorSrc = sources.get('shell/InspectorPane.tsx')!
    assert.ok(inspectorSrc.includes('data-testid="inspector-tab-files"'))
    assert.ok(inspectorSrc.includes('<WorkspaceFilesPane'))

    const sidebarSrc = sources.get('shell/workbench/WorkbenchSidebar.tsx')!
    // PD-08 M2: sidebar removes War Rooms / Specialists / Background Tasks standalone drawers in favor of 3 blocks
    assert.equal(sidebarSrc.includes('data-testid="sidebar-rooms-section"'), false)
    assert.ok(sidebarSrc.includes('data-testid="sidebar-core-section"'))
    assert.ok(sidebarSrc.includes('data-testid="sidebar-projects-section"'))
    assert.ok(sidebarSrc.includes('data-testid="sidebar-ungrouped-section"'))

    const shellSrc = sources.get('shell/WorkbenchShell.tsx')!
    assert.ok(shellSrc.includes('/api/v1/projects'))
    assert.ok(shellSrc.includes('<ProjectModal'))
    assert.ok(shellSrc.includes('<NewProjectThreadModal'))
    assert.ok(shellSrc.includes('<WaitingTriageModal'))
    assert.ok(shellSrc.includes('<ReconnectingBanner'))
  })

  it('enforces zero raw HTML sinks, zero iframes, zero raw <a> links, zero hardcoded URLs, and zero banned PD-02 honorific', () => {
    for (const [rel, src] of sources) {
      assert.equal(src.includes(BANNED_TERM), false, `${rel} must not contain banned honorific`)
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${rel} must not inject raw HTML`)
      assert.equal(/<iframe[\s>]/i.test(src), false, `${rel} must not embed iframes`)
      assert.equal(/<a[\s>]/.test(src), false, `${rel} must not render raw <a> links`)
      assert.equal(/https?:\/\//i.test(src), false, `${rel} must not embed hardcoded http(s) URLs`)
    }
  })
})
