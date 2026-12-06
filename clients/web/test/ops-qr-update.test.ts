// Unit & contract tests for Wave 3 Ops, QR Pairing, Update Freeze, Usage/Quota & MCP Connectivity Test UI.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import {
  DiagnosticsBundleRes,
  DiagnosticsLogsRes,
  DiagnosticsOverviewRes,
  DiagnosticsProblemsRes,
  McpTestReq,
  McpTestRes,
} from '../../../protocol/api/diagnostics.ts'
import { agentProbesOf, quotaLines } from '../../shared/src/task/status.ts'
import { encodeQrMatrix } from '../src/lib/qrMatrix.ts'
import { summarizeMcpRegistry } from '../src/views/settings/connectors/helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webSrc = path.resolve(here, '../src')
const readWebSrc = (rel: string) => readFileSync(path.join(webSrc, rel), 'utf8')
const BANNED_TERM = '\u4e3b\u4eba'

const OWNED_FILES = [
  'views/settings/system/AddDeviceSection.tsx',
  'components/UpdateFreezeOverlay.tsx',
  'lib/runtime.tsx',
  'views/settings/system/UsageQuotaSection.tsx',
  'views/settings/system/StatusPane.tsx',
  'views/settings/connectors/McpRegistrySection.tsx',
] as const

describe('1. QR Pairing in AddDeviceSection.tsx', () => {
  const src = readWebSrc('views/settings/system/AddDeviceSection.tsx')

  it('reuses QrSvg, provides click-to-reveal toggle, and auto-clears after 10-minute expiry', () => {
    assert.ok(src.includes("from '../../../components/QrSvg.tsx'"), 'must import existing QrSvg component')
    assert.ok(src.includes('<QrSvg'), 'must render QrSvg inside reveal card')
    assert.ok(src.includes('PAIRING_TTL_MS = 10 * 60_000'), 'must enforce 10-minute pairing expiry window')
    assert.ok(src.includes('显示二维码') && src.includes('隐藏二维码'), 'must support click-to-reveal toggle labels')
    assert.ok(src.includes('useState(false)') && src.includes('qrVisible'), 'QR card should start collapsed until revealed')
    assert.ok(src.includes('setCode(null)') && src.includes('setQrVisible(false)') && src.includes('setExpiredNotice(true)'), 'must auto-clear code & QR when countdown expires')

    for (const tid of [
      'add-device',
      'add-device-kind-${k.id}',
      'add-device-create',
      'add-device-phone-reason',
      'add-device-phone-offline',
      'add-device-error',
      'add-device-code',
      'add-device-countdown',
      'add-device-qr-toggle',
      'add-device-qr-card',
      'add-device-expired',
    ]) {
      assert.ok(src.includes(tid), `AddDeviceSection missing required data-testid: ${tid}`)
    }
  })

  it('encodes standard UnTread pairing links cleanly with encodeQrMatrix', () => {
    const link = 'untread://pair#v1.eyJob3N0IjoicmVsYXkudW50cmVhZC5sb2NhbCIsImtleSI6ImFiY2RlZmdoIn0'
    const matrix = encodeQrMatrix(link)
    assert.ok(matrix.size >= 25 && matrix.modules.length === matrix.size * matrix.size)
  })
})

describe('2. Active-Work Confirmation & Non-Dismissible Fullscreen Update Freeze', () => {
  const overlaySrc = readWebSrc('components/UpdateFreezeOverlay.tsx')
  const runtimeSrc = readWebSrc('lib/runtime.tsx')

  it('UpdateFreezeOverlay renders a non-dismissible z-[500] fullscreen modal blocking Escape and backdrop clicks', () => {
    assert.ok(overlaySrc.includes('z-[500]'), 'overlay must sit at z-[500]')
    assert.ok(overlaySrc.includes('role="alertdialog"') && overlaySrc.includes('aria-modal="true"'))
    assert.ok(overlaySrc.includes("e.key === 'Escape'") && overlaySrc.includes('e.preventDefault()') && overlaySrc.includes('e.stopPropagation()'), 'must block Escape key while frozen')
    assert.ok(overlaySrc.includes("window.addEventListener('keydown', blockEscape, true)"), 'must intercept Escape in capture phase')
    assert.ok(overlaySrc.includes('data-testid="update-freeze-overlay"'))
    assert.ok(overlaySrc.includes('data-testid="update-freeze-elapsed"'))
    assert.ok(overlaySrc.includes('data-testid="update-freeze-steps"'))

    for (const stepLabel of ['下载校验', '停服备份', '替换重启', '校验恢复']) {
      assert.ok(overlaySrc.includes(stepLabel), `UpdateFreezeOverlay missing checklist step: ${stepLabel}`)
    }
  })

  it('UpdateBusyConfirmModal lists active runs, active tasks, and localHub warning', () => {
    assert.ok(overlaySrc.includes('export function UpdateBusyConfirmModal('))
    for (const tid of [
      'update-busy-modal',
      'update-busy-localhub-warn',
      'update-busy-runs',
      'update-busy-tasks',
      'update-busy-cancel',
      'update-busy-confirm',
    ]) {
      assert.ok(overlaySrc.includes(tid), `UpdateBusyConfirmModal missing testid: ${tid}`)
    }
  })

  it('runtime.tsx checks store runs/tasks before update, supports quitAndInstall, and mounts UpdateFreezeOverlay', () => {
    assert.ok(runtimeSrc.includes("useList(store, 'run', (r) => r.data.status === 'running')"), 'must inspect active runs')
    assert.ok(
      runtimeSrc.includes("useList(store, 'task', (r) => r.data.status === 'running' || r.data.status === 'queued')"),
      'must inspect running and queued tasks',
    )
    assert.ok(runtimeSrc.includes('bridge?.localHub'), 'must observe localHub status')
    assert.ok(runtimeSrc.includes('bridge?.bootstrap'), 'must observe bootstrap progress for hub upgrade/restart freeze')
    assert.ok(runtimeSrc.includes('quitAndInstall'), 'must wire bridge.updater.quitAndInstall')
    assert.ok(runtimeSrc.includes("state?.status === 'installing' || state?.status === 'ready'"), 'must freeze when installing or ready')
    assert.ok(runtimeSrc.includes('<UpdateBusyConfirmModal'), 'must mount UpdateBusyConfirmModal')
    assert.ok(runtimeSrc.includes('<UpdateFreezeOverlay'), 'must mount UpdateFreezeOverlay')
    assert.ok(runtimeSrc.includes('data-testid="update-banner"') && runtimeSrc.includes('data-testid="update-now"'), 'must preserve existing banner testids')
  })
})

describe('3. Usage Trends, CLI Subscription Quotas & Diagnostics/Data Console', () => {
  const usageSrc = readWebSrc('views/settings/system/UsageQuotaSection.tsx')
  const statusSrc = readWebSrc('views/settings/system/StatusPane.tsx')

  it('UsageQuotaSection supports 7d/14d/30d switcher, pure SVG trend chart, model breakdown & CLI quota cards with elapsed tick', () => {
    assert.ok(usageSrc.includes("useHubGet<UsageRes>('/api/v1/usage'"), 'must query /api/v1/usage')
    assert.ok(usageSrc.includes("value: '7'") && usageSrc.includes("value: '14'") && usageSrc.includes("value: '30'"), 'must offer 7d/14d/30d window switcher')
    assert.ok(usageSrc.includes('data-testid="usage-trend-chart"') && usageSrc.includes('<svg'), 'must render pure SVG daily spend mini bar chart')
    assert.ok(usageSrc.includes('var(--accent)') && usageSrc.includes('var(--border-subtle)'), 'SVG chart must use UnTread CSS tokens')
    assert.ok(usageSrc.includes('data-testid="usage-model-breakdown"'), 'must render model cost breakdown')
    assert.ok(usageSrc.includes("useList(store, 'node')"), 'must read connected nodes from store')
    assert.ok(usageSrc.includes('agentProbesOf') && usageSrc.includes('quotaLines'), 'must reuse shared node probe & quota helpers')
    assert.ok(usageSrc.includes('data-testid="cli-quota-cards"'))
    assert.ok(usageSrc.includes('data-testid="quota-elapsed-tick"'), 'must render vertical elapsed-time tick marker')
    assert.ok(usageSrc.includes('data-testid="quota-reset-countdown"'), 'must render reset countdown')
    assert.ok(usageSrc.includes('data-testid={`cli-quota-host-${card.agentKey}`}'), 'must render node host label')
  })

  it('StatusPane embeds UsageQuotaSection and wires Diagnostics overview/problems/logs/bundle & openDataDir with graceful degradation', () => {
    assert.ok(statusSrc.includes("import { UsageQuotaSection } from './UsageQuotaSection.tsx'"))
    assert.ok(statusSrc.includes('<UsageQuotaSection'))
    assert.ok(statusSrc.includes("'/api/v1/diagnostics/overview'"))
    assert.ok(statusSrc.includes("'/api/v1/diagnostics/problems'"))
    assert.ok(statusSrc.includes("'/api/v1/diagnostics/logs'"))
    assert.ok(statusSrc.includes("'/api/v1/diagnostics/bundle'"))
    assert.ok(statusSrc.includes('bridge?.app?.openDataDir'), 'must wire Electron openDataDir button')
    assert.ok(statusSrc.includes('body.redacted !== true'), 'must verify bundle declares redacted: true before download')
    assert.ok(statusSrc.includes('unclean_shutdown'), 'must surface unclean shutdown warning')
    assert.ok(statusSrc.includes('logs.sqlite'), 'must display logs.sqlite storage size')

    for (const tid of [
      'diagnostics-section',
      'diagnostics-unavailable',
      'diagnostics-overview-strip',
      'diagnostics-unclean-banner',
      'diagnostics-export-bundle-btn',
      'diagnostics-open-datadir-btn',
      'diagnostics-tabs',
      'diagnostics-problems-list',
      'diagnostics-logs-panel',
      'diagnostics-logs-level',
      'diagnostics-logs-source',
      'diagnostics-logs-search',
      'diagnostics-logs-list',
    ]) {
      assert.ok(statusSrc.includes(tid), `StatusPane missing diagnostics testid: ${tid}`)
    }
  })

  it('diagnostics protocol schemas & shared node quota/probe helpers align cleanly', () => {
    const ov = DiagnosticsOverviewRes.parse({
      version: '0.27.0',
      db_version: 6,
      uptime_ms: 7_200_000,
      db_bytes: 2_097_152,
      logs_bytes: 524_288,
      log_errors_24h: 2,
      log_warns_24h: 5,
      problem_count: 1,
      unclean_shutdown: true,
      backups: [{ name: 'pre-migrate-v5.db', bytes: 1_048_576, mtime: 1_700_000_000_000, schema_version: 5 }],
      checks: [{ name: 'pulse', ok: false, detail: '2 stalls in 24h' }],
    })
    assert.equal(ov.unclean_shutdown, true)
    assert.equal(ov.logs_bytes, 524_288)

    const probs = DiagnosticsProblemsRes.parse({
      problems: [
        {
          id: 'p1',
          severity: 'warn',
          category: 'pulse',
          title: 'Event-loop stall',
          detail: 'Main thread blocked for 2400ms',
          fingerprint: 'fp_pulse_1',
          count: 3,
          last_ts: 1_700_000_000_000,
        },
      ],
      error_count: 0,
      warn_count: 1,
    })
    assert.equal(probs.problems.length, 1)

    const logs = DiagnosticsLogsRes.parse({
      entries: [
        { id: '1', ts: 1_700_000_000_000, level: 'warn', source: 'pulse', message: 'event-loop blocked 2400ms' },
      ],
      total: 1,
      has_more: false,
    })
    assert.equal(logs.entries[0]?.source, 'pulse')

    const bundle = DiagnosticsBundleRes.parse({
      ok: true,
      filename: 'untread-diagnose-2026.json',
      generated_at: 1_700_000_000_000,
      size: 2048,
      redacted: true,
      content: '{"ok":true}',
    })
    assert.equal(bundle.redacted, true)

    const lines = quotaLines({ quotas: { claude: { left: 72, resets_at: 1_700_000_000_000 } } })
    assert.equal(lines.length, 1)
    assert.ok(lines[0]!.includes('claude'))

    const probes = agentProbesOf({
      agents: [{ kind: 'claude', version: '2.0.0' }],
      agent_probes: [{ kind: 'claude', available: true, version: '2.0.0' }],
    })
    assert.equal(probes[0]?.available, true)
  })
})

describe('4. One-Click MCP Connectivity Test in McpRegistrySection.tsx', () => {
  const src = readWebSrc('views/settings/connectors/McpRegistrySection.tsx')

  it('wires POST /api/v1/mcp/test, spinner, ok badge with expandable tools, red stage+error diagnostics, and 1-click estimated_tools sync', () => {
    assert.ok(src.includes("conn.request('POST', '/api/v1/mcp/test'"), 'must call POST /api/v1/mcp/test')
    assert.ok(src.includes('测试连接') && src.includes('测试中…') && src.includes('animate-spin'), 'must show button & inline spinner')
    assert.ok(src.includes('已连通 ·') && src.includes('个工具') && src.includes('ms'), 'must show green badge with tool count and latency')
    assert.ok(src.includes('展开工具') && src.includes('收起工具列表'), 'must allow expanding discovered tool list')
    assert.ok(src.includes("w5.saveConfigForm('mcp.yaml'"), 'must sync estimated_tools back to mcp.yaml via w5.saveConfigForm')
    assert.ok(src.includes('estimated_tools: targetCount'), 'must update server estimated_tools field')

    for (const tid of [
      'connectors-mcp-section',
      'connectors-mcp-card',
      'connectors-mcp-jump-btn',
      'connectors-mcp-server-list',
      'mcp-server-row-${srv.id}',
      'mcp-test-btn-${srv.id}',
      'mcp-test-ok-${srv.id}',
      'mcp-test-err-${srv.id}',
      'mcp-test-tools-toggle-${srv.id}',
      'mcp-test-tools-${srv.id}',
      'mcp-sync-tools-${srv.id}',
    ]) {
      assert.ok(src.includes(tid), `McpRegistrySection missing testid: ${tid}`)
    }
  })

  it('validates McpTestReq/McpTestRes schemas and estimated_tools registry recalculation', () => {
    const req = McpTestReq.parse({ server_id: 'github-work', timeout_ms: 10_000 })
    assert.equal(req.server_id, 'github-work')

    const okRes = McpTestRes.parse({
      ok: true,
      server_id: 'github-work',
      tool_count: 14,
      tools: ['list_issues', 'get_pr'],
      latency_ms: 215,
      stage: 'done',
    })
    assert.equal(okRes.ok, true)
    assert.equal(okRes.tool_count, 14)

    const failRes = McpTestRes.parse({
      ok: false,
      server_id: 'broken-mcp',
      tool_count: 0,
      latency_ms: 42,
      stage: 'initialize',
      error: 'connection refused',
    })
    assert.equal(failRes.ok, false)
    assert.equal(failRes.stage, 'initialize')

    const summary = summarizeMcpRegistry({
      inject_untread: true,
      servers: [{ id: 'github-work', enabled: true, group: 'code', transport: 'stdio', estimated_tools: 14 }],
    })
    assert.equal(summary.servers[0]?.estimatedTools, 14)
    assert.equal(summary.estimatedTools, 32)
  })
})

describe('5. Cross-file Render Safety, Import Boundaries & PD-02 Guardrails', () => {
  it('enforces zero raw HTML sinks, zero raw <a>/<img>, zero remote URLs, zero clients/app refs, and PD-02 naming across all owned files', () => {
    const appRefRe = new RegExp(`${['app', 'src'].join('/')}|${['@ut-clients', 'app'].join('/')}|\\.\\./${'app'}`)
    for (const rel of OWNED_FILES) {
      const src = readWebSrc(rel)
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${rel} must not use raw HTML sinks`)
      assert.equal(/<a[\s>]/.test(src), false, `${rel} must not render raw <a>`)
      assert.equal(/<img[\s>]/.test(src), false, `${rel} must not render raw <img>`)
      assert.equal(/https?:\/\//.test(src), false, `${rel} must not embed remote URLs`)
      assert.equal(src.includes(BANNED_TERM), false, `${rel} violates PD-02 naming`)
      assert.equal(appRefRe.test(src), false, `${rel} must not reference clients/app`)
    }
  })
})
