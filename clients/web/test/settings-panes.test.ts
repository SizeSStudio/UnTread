// Unit & static contract tests for ModelsPane (#197 five-tier agy layout) & ConnectorsPane (#151 MCP registry).
import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import {
  summarizeMcpRegistry,
} from '../src/views/settings/connectors/helpers.ts'
import {
  buildHarnessTierSaveDraft,
  composeTierModelSpec,
  describeTierDefault,
  effectiveTier,
  ensureModelChoices,
  formatModelOptionLabel,
  initTierDrafts,
  splitTierModelSpec,
  TIER_ORDER,
} from '../src/views/settings/models/helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const FORBIDDEN_TERM = '\u4e3b\u4eba'

function collectModuleFiles(entryRel: string, dirRel: string): Array<{ name: string; src: string }> {
  const out: Array<{ name: string; src: string }> = [
    { name: entryRel, src: readFileSync(path.join(webRoot, entryRel), 'utf8') },
  ]
  const absDir = path.join(webRoot, dirRel)
  for (const ent of readdirSync(absDir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    if (ent.isFile() && /\.(ts|tsx)$/.test(ent.name)) {
      const rel = path.join(dirRel, ent.name)
      out.push({ name: rel, src: readFileSync(path.join(webRoot, rel), 'utf8') })
    }
  }
  return out
}

describe('ModelsPane five-tier pure helpers (models/helpers.ts)', () => {
  it('splitTierModelSpec and composeTierModelSpec handle effort suffixes and orchestrator ids cleanly', () => {
    assert.deepEqual(splitTierModelSpec('gemini-4-hydrogen-low'), {
      model: 'gemini-4-hydrogen',
      thought: 'low',
    })
    assert.deepEqual(splitTierModelSpec('gemini-pro-orchestrator-neon'), {
      model: 'gemini-pro-orchestrator-neon',
      thought: '',
    })
    assert.deepEqual(splitTierModelSpec(''), { model: '', thought: '' })

    assert.equal(composeTierModelSpec('gemini-4-neon', ''), 'gemini-4-neon')
    assert.equal(composeTierModelSpec('gemini-4-neon', 'xhigh'), 'gemini-4-neon-xhigh')
    assert.equal(composeTierModelSpec('gemini-4-neon-low', 'high'), 'gemini-4-neon-high')
    assert.equal(composeTierModelSpec('', 'high'), '')
  })

  it('initTierDrafts hydrates from tier_models and falls back to harness.model / triage_model', () => {
    const legacy = initTierDrafts({
      kind: 'agy-acp',
      binary: 'agy',
      model: 'gemini-4-neon',
      thought_level: 'high',
      tier_models: {},
      triage_via_harness: true,
      triage_model: 'gemini-4-hydrogen-low',
      sandbox: false,
      include_default_customizations: true,
      agy_available: true,
      agy_version: '0.1.0',
      agy_models: [],
    })
    assert.deepEqual(legacy, {
      chat: { model: 'gemini-4-neon', thought: '' },
      work: { model: '', thought: '' },
      light: { model: 'gemini-4-hydrogen', thought: 'low' },
      expert: { model: '', thought: '' },
      bulk: { model: '', thought: '' },
    })

    const explicit = initTierDrafts({
      kind: 'agy-acp',
      binary: 'agy',
      model: 'gemini-4-neon',
      thought_level: 'medium',
      tier_models: {
        chat: 'gemini-pro-orchestrator-neon',
        work: 'gemini-4-carbon-high',
        light: 'gemini-4-hydrogen-medium',
        expert: 'claude-opus-5-5-xhigh',
        bulk: 'gemini-pro-orchestrator-argon',
      },
      triage_via_harness: true,
      triage_model: 'gemini-4-hydrogen-low',
      sandbox: false,
      include_default_customizations: true,
      agy_available: true,
      agy_version: '0.1.0',
      agy_models: [],
    })
    assert.deepEqual(explicit, {
      chat: { model: 'gemini-pro-orchestrator-neon', thought: '' },
      work: { model: 'gemini-4-carbon', thought: 'high' },
      light: { model: 'gemini-4-hydrogen', thought: 'medium' },
      expert: { model: 'claude-opus-5-5', thought: 'xhigh' },
      bulk: { model: 'gemini-pro-orchestrator-argon', thought: '' },
    })
  })

  it('buildHarnessTierSaveDraft syncs tier_models + model=chat + triage_model=light and never overrides PD-01 fields', () => {
    const draft = buildHarnessTierSaveDraft({
      tiers: {
        chat: { model: 'gemini-pro-orchestrator-neon', thought: 'high' },
        work: { model: 'gemini-4-carbon', thought: 'medium' },
        light: { model: 'gemini-4-hydrogen', thought: 'low' },
        expert: { model: '', thought: '' },
        bulk: { model: 'gemini-pro-orchestrator-argon', thought: '' },
      },
      defaultThought: 'high',
      triageViaHarness: true,
    })
    assert.equal(draft.kind, 'agy-acp')
    assert.equal(draft.model, 'gemini-pro-orchestrator-neon')
    assert.equal(draft.triage_model, 'gemini-4-hydrogen-low')
    assert.equal(draft.thought_level, 'high')
    assert.equal(draft.triage_via_harness, true)
    assert.deepEqual(draft.tier_models, {
      chat: 'gemini-pro-orchestrator-neon-high',
      work: 'gemini-4-carbon-medium',
      light: 'gemini-4-hydrogen-low',
      expert: '',
      bulk: 'gemini-pro-orchestrator-argon',
    })
    // PD-01: sandbox and include_default_customizations belong in advanced models.yaml, never overwritten here
    assert.equal('sandbox' in draft, false)
    assert.equal('include_default_customizations' in draft, false)
  })

  it('ensureModelChoices preserves custom configured models and formats labels without ambiguity', () => {
    const detected = [
      { id: 'gemini-4-neon', name: 'Gemini 4 Neon' },
      { id: 'gemini-pro-orchestrator-neon', name: 'Orchestrator (Neon)' },
    ]
    const drafts = initTierDrafts(undefined)
    drafts.work = { model: 'custom-preview-v2', thought: '' }
    const merged = ensureModelChoices(detected, drafts)
    assert.deepEqual(
      merged.map((m) => m.id),
      ['gemini-4-neon', 'gemini-pro-orchestrator-neon', 'custom-preview-v2'],
    )
    assert.equal(formatModelOptionLabel(merged[0]!, merged), 'Gemini 4 Neon')
    assert.equal(
      formatModelOptionLabel(
        { id: 'm-a', name: 'Same' },
        [{ id: 'm-a', name: 'Same' }, { id: 'm-b', name: 'Same' }],
      ),
      'Same (m-a)',
    )
    drafts.chat = { model: 'gemini-pro-orchestrator-neon', thought: '' }
    assert.equal(describeTierDefault('expert', drafts, merged), '同主对话')
    assert.equal(describeTierDefault('bulk', drafts, merged), '同轻量档')
    assert.deepEqual([...TIER_ORDER], ['chat', 'work', 'light', 'expert', 'bulk'])
  })
})

describe('effectiveTier mirrors the hub fallback (resolveAgyTierModel) for the S5 tier table', () => {
  const empty = { model: '', thought: '' } as const
  it('uses a tier\'s own entry, else chat/expert → chat, light/bulk → light, work → carbon', () => {
    const tiers = {
      chat: { model: 'fic-alpha', thought: '' as const },
      work: { ...empty },
      light: { model: 'fic-gamma', thought: 'low' as const },
      expert: { ...empty },
      bulk: { model: 'fic-beta', thought: 'medium' as const },
    }
    assert.deepEqual(effectiveTier('chat', tiers, 'high'), { model: 'fic-alpha', thought: 'high', inherited: false })
    assert.deepEqual(effectiveTier('expert', tiers, 'high'), { model: 'fic-alpha', thought: 'high', inherited: true })
    assert.deepEqual(effectiveTier('work', tiers, 'medium'), { model: 'gemini-4-carbon', thought: 'medium', inherited: true })
    assert.deepEqual(effectiveTier('light', tiers, 'high'), { model: 'fic-gamma', thought: 'low', inherited: false })
    assert.deepEqual(effectiveTier('bulk', tiers, 'high'), { model: 'fic-beta', thought: 'medium', inherited: false })
    // bulk empty: follows light, including light's thought suffix
    assert.deepEqual(effectiveTier('bulk', { ...tiers, bulk: { ...empty } }, 'high'), { model: 'fic-gamma', thought: 'low', inherited: true })
  })
  it('falls back to the built-in defaults when chat and light are empty too', () => {
    const none = { chat: { ...empty }, work: { ...empty }, light: { ...empty }, expert: { ...empty }, bulk: { ...empty } }
    assert.deepEqual(effectiveTier('chat', none, 'high'), { model: 'gemini-4-neon', thought: 'high', inherited: true })
    assert.deepEqual(effectiveTier('light', none, 'high'), { model: 'gemini-4-hydrogen', thought: 'low', inherited: true })
  })
})

describe('ConnectorsPane MCP registry summary (connectors/helpers.ts)', () => {
  it('returns safe defaults for empty or malformed mcp.yaml values', () => {
    const empty = summarizeMcpRegistry(null)
    assert.equal(empty.injectUntread, true)
    assert.equal(empty.conflictPolicy, 'untread')
    assert.equal(empty.softToolLimit, 40)
    assert.equal(empty.totalCount, 0)
    assert.equal(empty.enabledCount, 0)
    assert.equal(empty.estimatedTools, 18)
    assert.equal(empty.overSoftLimit, false)
    assert.deepEqual(empty.servers, [])
  })

  it('counts enabled/disabled servers, write_capable, conflict_policy, and soft_tool_limit warning accurately', () => {
    const summary = summarizeMcpRegistry({
      inject_untread: true,
      conflict_policy: 'native',
      soft_tool_limit: 25,
      servers: [
        { id: 'github-work', enabled: true, group: 'code', transport: 'stdio', write_capable: true, estimated_tools: 12 },
        { id: 'calendar-ro', enabled: false, group: 'calendar', transport: 'http', write_capable: false, estimated_tools: 6 },
        { id: '   ', enabled: true },
        null,
      ],
    })
    assert.equal(summary.injectUntread, true)
    assert.equal(summary.conflictPolicy, 'native')
    assert.equal(summary.softToolLimit, 25)
    assert.equal(summary.totalCount, 2)
    assert.equal(summary.enabledCount, 1)
    assert.equal(summary.writeCapableCount, 1)
    assert.equal(summary.estimatedTools, 30)
    assert.equal(summary.overSoftLimit, true)
    assert.deepEqual(
      summary.servers.map((s) => ({ id: s.id, enabled: s.enabled, group: s.group, transport: s.transport })),
      [
        { id: 'github-work', enabled: true, group: 'code', transport: 'stdio' },
        { id: 'calendar-ro', enabled: false, group: 'calendar', transport: 'http' },
      ],
    )
  })
})

describe('Settings pane contracts, five-tier models UX (#197), MCP entry (#151), and security guards', () => {
  const settingsViewSrc = readFileSync(path.join(webRoot, 'src/views/SettingsView.tsx'), 'utf8')
  const modelsFiles = collectModuleFiles('src/views/settings/ModelsPane.tsx', 'src/views/settings/models')
  const connectorsFiles = collectModuleFiles('src/views/settings/ConnectorsPane.tsx', 'src/views/settings/connectors')
  const modelsAll = modelsFiles.map((f) => f.src).join('\n')
  const connectorsAll = connectorsFiles.map((f) => f.src).join('\n')

  it('renames the settings nav item and page header to 模型与档位 and preserves facade prop signatures', () => {
    const modelsFacade = modelsFiles[0]!.src
    const connectorsFacade = connectorsFiles[0]!.src
    assert.match(settingsViewSrc, /id:\s*'models'[\s\S]*label:\s*'模型与档位'/)
    assert.equal(settingsViewSrc.includes("label: '模型与供应商'"), false)
    assert.match(modelsFacade, /title="模型与档位"/)
    assert.match(modelsFacade, /export function ModelsPane\s*\(\s*\{[\s\S]*onJumpSecret[\s\S]*onJumpConfig/)
    assert.match(connectorsFacade, /export function ConnectorsPane\s*\(\s*\{[\s\S]*onJumpSecret[\s\S]*onJumpConfig/)
    assert.ok(modelsFiles.length >= 4, 'ModelsPane should remain cleanly split under models/')
    assert.ok(connectorsFiles.length >= 5, 'ConnectorsPane should be split into cohesive submodules under connectors/')
  })

  it('exposes five-tier model selectors, executor routing, and quiet models.yaml escape hatch with zero legacy provider noise', () => {
    for (const token of [
      'refresh-agy-models-btn',
      'harness-selector-card',
      'tier-table',
      'tier-row-',
      'tier-engine-',
      'tier-model-select-',
      'tier-thought-select-',
      'triage-via-harness-switch',
      'save-harness-btn',
      'executor-routing-card',
      'lens-executor-blocked-banner',
      'save-executors-btn',
      'executor-probe-grid',
      'models-advanced-config-link',
      "onJumpConfig('models.yaml')",
      'widen-ack-confirm',
    ]) {
      assert.equal(modelsAll.includes(token), true, `ModelsPane module tree missing ${token}`)
    }

    // #197: Zero custom-provider / Pi / sandbox noise on the main foreground page
    for (const forbidden of [
      'add-provider-btn',
      'ModelVaultCard',
      'EndpointsSection',
      '展开传统 API 端点配置',
      '添加供应商',
      '内置 Pi（API Key）',
      '启用终端沙箱',
      '隔离全局编程插件',
    ]) {
      assert.equal(modelsAll.includes(forbidden), false, `ModelsPane module tree must not expose legacy noise: ${forbidden}`)
    }
  })

  it('preserves all ConnectorsPane data-testid contracts and wires the MCP registry entry card', () => {
    for (const token of [
      'add-source-btn',
      'configure-feishu-btn',
      'manage-feishu-groups',
      'feishu-lark-detected-card',
      'feishu-sync-lark-btn',
      'feishu-sync-ack-confirm',
      'feishu-observer-card',
      'connectors-feishu-review-always',
      'connectors-feishu-review-mention',
      'connectors-sources-form',
      'sources-form-reset',
      'sources-form-save',
      'edit-source-',
      'delete-source-',
      'feishu-modal-lark-card',
      'feishu-modal-sync-lark-btn',
      'feishu-modal-sync-ack-confirm',
      'feishu-reuse-panel',
      'feishu-qr-panel',
      'feishu-qr-start',
      'feishu-qr-apply',
      'feishu-qr-ack-confirm',
      // #151 & S3: Unified MCP tool registry entry
      'connectors-mcp-section',
      'connectors-mcp-card',
      'connectors-mcp-jump-btn',
      'connectors-mcp-server-list',
    ]) {
      assert.equal(connectorsAll.includes(token), true, `ConnectorsPane module tree missing ${token}`)
    }
    assert.equal(
      connectorsAll.includes('/api/v1/config/mcp.yaml/form'),
      true,
      'ConnectorsPane should load /api/v1/config/mcp.yaml/form for MCP registry overview',
    )
    assert.equal(
      connectorsAll.includes("onJumpConfig('mcp.yaml')"),
      true,
      'ConnectorsPane MCP entry card must jump to mcp.yaml via onJumpConfig',
    )
  })

  it('enforces zero raw HTML sinks, zero remote image tags, zero clients/app refs, and PD-02 naming', () => {
    const appRefRe = new RegExp(`${['app', 'src'].join('/')}|${['@ut-clients', 'app'].join('/')}|\\.\\./${'app'}`)
    for (const file of [{ name: 'src/views/SettingsView.tsx', src: settingsViewSrc }, ...modelsFiles, ...connectorsFiles]) {
      assert.equal(file.src.includes('dangerouslySetInnerHTML'), false, `${file.name} must not use dangerouslySetInnerHTML`)
      assert.equal(file.src.includes('.innerHTML'), false, `${file.name} must not touch .innerHTML`)
      assert.equal(/<img\b[^>]*https?:\/\//i.test(file.src), false, `${file.name} must not load remote images`)
      assert.equal(file.src.includes(FORBIDDEN_TERM), false, `${file.name} violates PD-02 naming`)
      assert.equal(appRefRe.test(file.src), false, `${file.name} must not reference clients/app`)
    }
  })
})
