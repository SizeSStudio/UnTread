// Unit & security contract tests for Wave 3 Inline Generative UI Widgets,
// In-App Multi-File HTML Artifact Preview, and Multi-Agent War Room UI.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Item, Node } from '../../../protocol/api/entities.ts'
import type { Room, RoomMessage, RoomParticipant } from '../../../protocol/api/rooms.ts'
import {
  WIDGET_IFRAME_SANDBOX,
  WIDGET_MAX_HEIGHT,
  WIDGET_MIN_HEIGHT,
  buildFallbackWidgetDoc,
  buildStoreZip,
  clampWidgetHeight,
  decodeBase64ToBytes,
  decodeBase64Utf8,
  discoverNodeAgentCandidates,
  extractArtifactRefFromItem,
  extractFencedWidgets,
  extractMessageWidgets,
  filterRoomMentionParticipants,
  indexRoomSteerMessages,
  parseRoomMentions,
  parseWidgetHostMessage,
  participantToneFor,
  readLiveThemeVars,
  resolveLightDarkCssValue,
  resolveRoomWakeTargets,
  sanitizeDownloadFilename,
  sanitizeWidgetThemeVars,
} from '../src/components/widgets/widget-helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const readWeb = (rel: string) => readFileSync(path.join(webRoot, rel), 'utf8')
const BANNED_TERM = '\u4e3b\u4eba'

const mkItem = (overrides: Partial<Item>): Item => ({
  id: 'it-1',
  lane: 'console:main',
  run_id: 'r-1',
  kind: 'assistant',
  status: 'done',
  ts: 1_700_000_000_000,
  ended: 1_700_000_001_000,
  name: null,
  call_id: null,
  body: null,
  blob: null,
  truncated: false,
  live_key: null,
  ...overrides,
})

describe('Inline widget extraction (structured + fenced ut-widget / html-widget)', () => {
  it('extracts fenced ut-widget and html-widget blocks and strips them cleanly from prose', () => {
    const md = [
      '以下是本月开销对比：',
      '',
      '```ut-widget title="月度开销对比"',
      '<div class="card"><h2>支出概览</h2><p>¥12,400</p></div>',
      '```',
      '',
      '另外附上离线架构图：',
      '',
      '```html-widget offline 架构拓扑',
      '<svg viewBox="0 0 640 160"><rect width="120" height="40" /></svg>',
      '```',
      '',
      '如需继续细分请告诉我。',
    ].join('\n')

    const res = extractFencedWidgets(md, 'msg-42')
    assert.equal(res.widgets.length, 2)
    assert.equal(res.widgets[0]!.id, 'msg-42:w0')
    assert.equal(res.widgets[0]!.title, '月度开销对比')
    assert.equal(res.widgets[0]!.allowNetwork, true)
    assert.equal(res.widgets[0]!.source, 'fenced')
    assert.ok(res.widgets[0]!.html.includes('支出概览'))

    assert.equal(res.widgets[1]!.id, 'msg-42:w1')
    assert.equal(res.widgets[1]!.title, '架构拓扑')
    assert.equal(res.widgets[1]!.allowNetwork, false)
    assert.ok(res.widgets[1]!.html.startsWith('<svg'))

    assert.ok(res.markdown.includes('以下是本月开销对比：'))
    assert.ok(res.markdown.includes('如需继续细分请告诉我。'))
    assert.equal(res.markdown.includes('ut-widget'), false)
    assert.equal(res.markdown.includes('支出概览'), false)
  })

  it('keeps unclosed fenced widget blocks untouched while streaming', () => {
    const partial = '正在生成图表：\n```ut-widget\n<div>半截内容'
    const res = extractFencedWidgets(partial, 'msg-stream')
    assert.equal(res.widgets.length, 0)
    assert.equal(res.markdown, partial)
  })

  it('extracts structured widget payloads from item.kind === widget, body.widget, and body.widgets', () => {
    const kindWidget = extractMessageWidgets(
      mkItem({
        id: 'w-1',
        kind: 'widget',
        body: { html: '<h1>任务进度</h1>', allow_network: false },
      }),
    )
    assert.equal(kindWidget.widgets.length, 1)
    assert.equal(kindWidget.widgets[0]!.title, '任务进度')
    assert.equal(kindWidget.widgets[0]!.allowNetwork, false)
    assert.equal(kindWidget.widgets[0]!.source, 'structured')

    const bodyWidgets = extractMessageWidgets(
      mkItem({
        id: 'w-2',
        kind: 'assistant',
        body: {
          text: '结论如下。',
          widget: { id: 'custom-a', title: '指标卡', html: '<div>42</div>' },
          widgets: [{ id: 'custom-b', html: '<svg></svg>', allowNetwork: true }],
        },
      }),
    )
    assert.equal(bodyWidgets.markdown, '结论如下。')
    assert.deepEqual(
      bodyWidgets.widgets.map((w) => [w.id, w.title, w.allowNetwork]),
      [
        ['custom-a', '指标卡', true],
        ['custom-b', '交互视图 #2', true],
      ],
    )
  })

  it('extracts v0.27 Hub Artifact references from item bodies', () => {
    const sha = 'a'.repeat(64)
    const ref = extractArtifactRefFromItem({
      artifact: {
        id: 'art-123',
        kind: 'site',
        name: 'dashboard',
        title: '实时看板',
        version: 3,
        entry: 'index.html',
        blob_sha: sha,
        size: 8192,
        allow_network: true,
      },
    })
    assert.ok(ref)
    assert.equal(ref.artifactId, 'art-123')
    assert.equal(ref.title, '实时看板')
    assert.equal(ref.version, 3)
    assert.equal(ref.blobSha, sha)
    assert.equal(ref.allowNetwork, true)
  })
})

describe('Widget sandbox security, sizing, theme resolution, and fallback doc builder', () => {
  it('enforces strict opaque-origin sandbox without allow-same-origin', () => {
    assert.ok(WIDGET_IFRAME_SANDBOX.includes('allow-scripts'))
    assert.ok(WIDGET_IFRAME_SANDBOX.includes('allow-forms'))
    assert.ok(WIDGET_IFRAME_SANDBOX.includes('allow-popups'))
    assert.ok(WIDGET_IFRAME_SANDBOX.includes('allow-modals'))
    assert.ok(WIDGET_IFRAME_SANDBOX.includes('allow-downloads'))
    assert.equal(WIDGET_IFRAME_SANDBOX.includes('allow-same-origin'), false)
  })

  it('clamps widget heights into [80, 1200] and validates host postMessage events by exact id', () => {
    assert.equal(clampWidgetHeight(20), WIDGET_MIN_HEIGHT)
    assert.equal(clampWidgetHeight(320.2), 321)
    assert.equal(clampWidgetHeight(5000), WIDGET_MAX_HEIGHT)
    assert.equal(clampWidgetHeight(5000, 640), 640)
    assert.equal(clampWidgetHeight(-10), null)
    assert.equal(clampWidgetHeight(Number.NaN), null)
    assert.equal(clampWidgetHeight('300'), null)

    assert.deepEqual(
      parseWidgetHostMessage({ type: 'ut:widget-height', id: 'w1', height: 420 }, 'w1'),
      { kind: 'height', height: 420 },
    )
    assert.equal(
      parseWidgetHostMessage({ type: 'ut:widget-height', id: 'other', height: 420 }, 'w1'),
      null,
    )
    assert.deepEqual(
      parseWidgetHostMessage({ type: 'ut:widget-prompt', id: 'w1', text: '  展开最慢的一步  ' }, 'w1'),
      { kind: 'prompt', text: '展开最慢的一步' },
    )
    assert.equal(
      parseWidgetHostMessage({ type: 'ut:widget-prompt', id: 'w1', text: '   ' }, 'w1'),
      null,
    )
  })

  it('resolves CSS light-dark(...) values including nested rgba() and strips unsafe CSS tokens', () => {
    assert.equal(resolveLightDarkCssValue('light-dark(#f4f6f8, #0e1115)', 'light'), '#f4f6f8')
    assert.equal(resolveLightDarkCssValue('light-dark(#f4f6f8, #0e1115)', 'dark'), '#0e1115')
    assert.equal(
      resolveLightDarkCssValue('light-dark(rgba(27, 75, 107, 0.09), rgba(99, 172, 224, 0.14))', 'dark'),
      'rgba(99, 172, 224, 0.14)',
    )

    const clean = sanitizeWidgetThemeVars({
      '--accent': '#1b4b6b',
      '--bad-semi': '#fff; background: red',
      '--bad-url': 'url(javascript:alert(1))',
      'not-a-var': '#000',
    })
    assert.deepEqual(clean, { '--accent': '#1b4b6b' })

    const liveDark = readLiveThemeVars('dark')
    assert.equal(liveDark['--bg-canvas'], '#0e1115')
    assert.equal(liveDark['--color-text-primary'], '#eef2f6')
    assert.equal(liveDark['--color-text-info'], '#63ace0')
  })

  it('builds responsive fallback HTML documents for fragments and full docs with optional offline CSP', () => {
    const onlineDoc = buildFallbackWidgetDoc(
      '<div>Hello Chart</div>',
      { '--accent': '#1b4b6b' },
      { id: 'w-9', theme: 'light', allowNetwork: true },
    )
    assert.ok(onlineDoc.includes('<!doctype html>'))
    assert.ok(onlineDoc.includes('data-theme="light"'))
    assert.ok(onlineDoc.includes('--accent:#1b4b6b;'))
    assert.ok(onlineDoc.includes('ut:widget-height'))
    assert.ok(onlineDoc.includes('ut:widget-prompt'))
    assert.ok(onlineDoc.includes('ut:widget-theme'))
    assert.ok(onlineDoc.includes('window.sendPrompt'))
    assert.equal(onlineDoc.includes("connect-src 'none'"), false)

    const offlineDoc = buildFallbackWidgetDoc(
      '<!doctype html><html><head><title>Site</title></head><body><h1>Hi</h1></body></html>',
      { '--ink-primary': '#111e28' },
      { id: 'site-1', theme: 'dark', allowNetwork: false },
    )
    assert.ok(offlineDoc.includes("connect-src 'none'"))
    assert.ok(offlineDoc.includes('ut:artifact-print'))
    assert.ok(offlineDoc.includes('<h1>Hi</h1>'))
  })
})

describe('Multi-file ZIP archive builder & download filename helpers', () => {
  it('builds a valid PKZIP store archive and skips unsafe traversal paths', () => {
    const htmlBytes = new TextEncoder().encode('<h1>Index</h1>')
    const cssBytes = new TextEncoder().encode('body { color: #111; }')
    const zip = buildStoreZip([
      { path: 'index.html', bytes: htmlBytes },
      { path: 'assets/app.css', bytes: cssBytes },
      { path: '../escape.txt', bytes: new TextEncoder().encode('nope') },
    ])
    const view = new DataView(zip.buffer, zip.byteOffset, zip.byteLength)
    // Local file header magic PK\x03\x04
    assert.equal(view.getUint32(0, true), 0x04034b50)
    // End of central directory magic PK\x05\x06 at tail - 22
    const eocdOffset = zip.byteLength - 22
    assert.equal(view.getUint32(eocdOffset, true), 0x06054b50)
    // Total entry count = 2 (unsafe ../escape.txt excluded)
    assert.equal(view.getUint16(eocdOffset + 8, true), 2)
    assert.equal(view.getUint16(eocdOffset + 10, true), 2)

    const b64 = Buffer.from('你好 UnTread', 'utf8').toString('base64')
    assert.equal(decodeBase64Utf8(b64), '你好 UnTread')
    assert.equal(decodeBase64ToBytes(b64).byteLength, Buffer.byteLength('你好 UnTread', 'utf8'))

    assert.equal(sanitizeDownloadFilename('Q2 看板 / v2', '.zip'), 'Q2-看板-v2.zip')
    assert.equal(sanitizeDownloadFilename('report.html', '.html'), 'report.html')
  })
})

describe('Multi-Agent War Room routing, @mentions, node discovery, and steer folding', () => {
  const participants: RoomParticipant[] = [
    { agent_id: 'main', kind: 'main', label: '主 Agent', last_seq: 0, status: 'idle', joined_at: 1 },
    {
      agent_id: 'specialist:arch',
      kind: 'specialist',
      label: '架构幕僚',
      specialist_id: 'arch',
      last_seq: 0,
      status: 'working',
      joined_at: 2,
    },
    {
      agent_id: 'mac:claude',
      kind: 'node_agent',
      label: 'Claude Code',
      node_id: 'mac',
      agent_type: 'claude',
      last_seq: 0,
      status: 'idle',
      joined_at: 3,
    },
  ]

  const room: Pick<Room, 'steward_id' | 'participants'> = {
    steward_id: 'main',
    participants,
  }

  it('parses Chinese, multi-word English, and agent_id @mentions while ignoring embedded @ and strangers', () => {
    assert.deepEqual(
      parseRoomMentions('@架构幕僚 请评审一下，然后让 @Claude Code 改代码，抄送 ut@localhost、dev@main 和 @路人甲', participants),
      ['specialist:arch', 'mac:claude'],
    )
    assert.deepEqual(parseRoomMentions('让 @mac:claude 跑测试', participants), ['mac:claude'])
    assert.deepEqual(parseRoomMentions('没有提及任何人', participants), [])
  })

  it('resolves deterministic wake targets (mentions > steward > sole > none)', () => {
    const byMention = resolveRoomWakeTargets('@架构幕僚 看下风险', room)
    assert.equal(byMention.reason, 'mentions')
    assert.deepEqual(byMention.targets.map((t) => t.agent_id), ['specialist:arch'])

    const bySteward = resolveRoomWakeTargets('大家同步一下进展', room)
    assert.equal(bySteward.reason, 'steward')
    assert.deepEqual(bySteward.targets.map((t) => t.agent_id), ['main'])

    const sole = resolveRoomWakeTargets('hi', { steward_id: 'missing', participants: [participants[2]!] })
    assert.equal(sole.reason, 'sole')
    assert.deepEqual(sole.targets.map((t) => t.agent_id), ['mac:claude'])

    const none = resolveRoomWakeTargets('hi', { steward_id: 'missing', participants })
    assert.equal(none.reason, 'none')
    assert.equal(none.targets.length, 0)
  })

  it('filters room participants cleanly and assigns deterministic tones', () => {
    assert.deepEqual(
      filterRoomMentionParticipants(participants, 'claude').map((p) => p.agent_id),
      ['mac:claude'],
    )
    assert.deepEqual(
      filterRoomMentionParticipants(participants, '幕僚').map((p) => p.agent_id),
      ['specialist:arch'],
    )
    assert.equal(participantToneFor('main').id, 'indigo')
    assert.equal(participantToneFor('mac:claude').id, participantToneFor('mac:claude').id)
  })

  it('discovers ready online node agents and excludes offline nodes or unavailable probes', () => {
    const nodes: Node[] = [
      {
        id: 'mac-pro',
        name: 'Mac Studio',
        platform: 'macos',
        os: 'darwin',
        version: '0.27.0',
        sha: null,
        target_sha: null,
        status: 'online',
        status_at: 1,
        agents: [{ kind: 'codex' }, { kind: 'pi', offline: true }],
        agent_probes: [
          { kind: 'claude', available: true, version: '1.0' },
          { kind: 'agy', available: false, reason: 'missing' },
        ],
        caps: null,
        quotas: null,
        max_parallel: 3,
        upgrade_failed: null,
        running: 0,
        cleanable: 0,
      },
      {
        id: 'offline-box',
        name: 'Old VPS',
        platform: 'linux',
        os: 'linux',
        version: '0.26.0',
        sha: null,
        target_sha: null,
        status: 'offline',
        status_at: 1,
        agents: [{ kind: 'claude' }],
        caps: null,
        quotas: null,
        max_parallel: 2,
        upgrade_failed: null,
        running: 0,
        cleanable: 0,
      },
    ]

    const cands = discoverNodeAgentCandidates(nodes)
    assert.deepEqual(
      cands.map((c) => [c.agent_id, c.label, c.agent_type]),
      [
        ['mac-pro:claude', 'Claude Code (Mac Studio)', 'claude'],
        ['mac-pro:codex', 'Codex (Mac Studio)', 'codex'],
      ],
    )
  })

  it('folds anchored steer messages under their target message while keeping orphan steers visible', () => {
    const mkMsg = (id: string, seq: number, partial: Partial<RoomMessage>): RoomMessage => ({
      id,
      room_id: 'rm-1',
      seq,
      author_kind: 'agent',
      author_id: 'mac:claude',
      author_label: 'Claude Code',
      kind: 'message',
      text: 'hello',
      mentions: [],
      reply_to_id: null,
      task_id: null,
      status: 'done',
      meta_json: null,
      ts: seq * 1000,
      ...partial,
    })

    const { rows, steersByAnchor } = indexRoomSteerMessages([
      mkMsg('m1', 1, { status: 'working', text: '正在重构...' }),
      mkMsg('m2', 2, { author_kind: 'owner', author_id: 'owner', author_label: '我', kind: 'steer', reply_to_id: 'm1', text: '别改 public API' }),
      mkMsg('m3', 3, { author_kind: 'owner', author_id: 'owner', author_label: '我', kind: 'steer', reply_to_id: 'missing-old', text: '补充约束' }),
    ])

    assert.deepEqual(rows.map((r) => r.id), ['m1', 'm3'])
    assert.deepEqual(steersByAnchor.get('m1')?.map((r) => r.id), ['m2'])
  })
})

describe('Wave 3 UI integration & security contracts across all owned files', () => {
  const ownedFiles = [
    'src/components/widgets/widget-helpers.ts',
    'src/components/widgets/InlineWidgetFrame.tsx',
    'src/components/widgets/ArtifactPreviewModal.tsx',
    'src/shell/inspector/ArtifactInspector.tsx',
    'src/views/chat/ChatMessageItems.tsx',
    'src/views/rooms/WarRoomView.tsx',
    'src/views/rooms/RoomMembersPanel.tsx',
    'src/views/rooms/CreateRoomModal.tsx',
    'src/views/rooms/AnchoredSteerPopover.tsx',
  ] as const

  it('enforces zero raw HTML sinks, zero banned PD-02 honorific, and zero hardcoded http(s) URLs', () => {
    for (const rel of ownedFiles) {
      const src = readWeb(rel)
      assert.equal(src.includes(BANNED_TERM), false, `${rel} must not contain banned honorific`)
      assert.equal(src.includes('dangerouslySetInnerHTML'), false, `${rel} must not use dangerouslySetInnerHTML`)
      assert.equal(src.includes('.innerHTML'), false, `${rel} must not touch .innerHTML`)
      assert.equal(/https?:\/\//i.test(src), false, `${rel} must not hardcode external http(s) URLs`)
    }
  })

  it('wires dual-runtime staging, live theme sync, print/ZIP/version controls, and War Room APIs', () => {
    const inlineSrc = readWeb('src/components/widgets/InlineWidgetFrame.tsx')
    assert.ok(inlineSrc.includes('bridge?.artifact?.stageWidget'))
    assert.ok(inlineSrc.includes('bridge.artifact.setNetwork'))
    assert.ok(inlineSrc.includes('bridge.artifact.revoke'))
    assert.ok(inlineSrc.includes('buildFallbackWidgetDoc'))
    assert.ok(inlineSrc.includes('ut:widget-theme'))
    assert.ok(inlineSrc.includes('referrerPolicy="no-referrer"'))

    const modalSrc = readWeb('src/components/widgets/ArtifactPreviewModal.tsx')
    assert.ok(modalSrc.includes('bridge?.artifact?.stageSite'))
    assert.ok(modalSrc.includes('bridge.artifact.setNetwork'))
    assert.ok(modalSrc.includes('bridge.artifact.revoke'))
    assert.ok(modalSrc.includes('/bundle'))
    assert.ok(modalSrc.includes('win.print()'))
    assert.ok(modalSrc.includes('buildStoreZip'))
    assert.ok(modalSrc.includes('pullAndOpenHtml'))

    const chatItemsSrc = readWeb('src/views/chat/ChatMessageItems.tsx')
    assert.ok(chatItemsSrc.includes('<InlineWidgetFrame'))
    assert.ok(chatItemsSrc.includes('<ArtifactPreviewModal'))
    assert.ok(chatItemsSrc.includes('onSendPrompt'))

    const warRoomSrc = readWeb('src/views/rooms/WarRoomView.tsx')
    assert.ok(warRoomSrc.includes('/api/v1/rooms/'))
    assert.ok(warRoomSrc.includes('<AnchoredSteerPopover'))
    assert.ok(warRoomSrc.includes('<RoomMembersPanel'))
    assert.ok(warRoomSrc.includes('<CreateRoomModal'))
    assert.ok(warRoomSrc.includes('data-testid="room-wake-target-pill"'))
    assert.ok(warRoomSrc.includes('data-testid="room-decision-toggle"'))

    const steerSrc = readWeb('src/views/rooms/AnchoredSteerPopover.tsx')
    assert.ok(steerSrc.includes("mode: 'steer'"))
    assert.ok(steerSrc.includes('into_message_id: message.id'))

    const membersSrc = readWeb('src/views/rooms/RoomMembersPanel.tsx')
    assert.ok(membersSrc.includes('/members'))
    assert.ok(membersSrc.includes('steward_id'))
    assert.ok(membersSrc.includes('wake_budget'))

    const createSrc = readWeb('src/views/rooms/CreateRoomModal.tsx')
    assert.ok(createSrc.includes("conn.request('POST', '/api/v1/rooms'"))
  })
})
