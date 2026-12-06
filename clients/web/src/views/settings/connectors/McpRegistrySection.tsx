import { useEffect, useMemo, useState } from 'react'
import type { FormPayload } from '../../../../../../protocol/api/config-form.ts'
import type { McpTestRes } from '../../../../../../protocol/api/diagnostics.ts'
import { SettingsRow, SettingsSection, StatusPill, toast } from '../../../components/ui.tsx'
import { conn, w5 } from '../../../conn/client.ts'
import { Icon } from '../../../lib/icons.tsx'
import { MCP_GROUP_LABELS, summarizeMcpRegistry } from './helpers.ts'

type McpTestRowState =
  | { kind: 'testing' }
  | { kind: 'done'; res: McpTestRes }
  | { kind: 'error'; stage: string; error: string }

const STAGE_LABELS: Readonly<Record<string, string>> = {
  validate: '配置校验',
  connect: '建立连接',
  initialize: '协议握手',
  tools_list: '拉取工具列表',
  done: '完成',
  network: '通道请求',
}

function formatMcpStage(stage: string | null | undefined): string {
  if (!stage) return '连接探测'
  return STAGE_LABELS[stage] ? `${STAGE_LABELS[stage]} (${stage})` : stage
}

function clampEstimatedTools(toolCount: number): number {
  return Math.min(200, Math.max(1, Math.round(toolCount)))
}

export function McpRegistrySection({
  mcpForm,
  onJumpConfig,
  onReload,
}: {
  mcpForm: FormPayload | null
  onJumpConfig: (file: string) => void
  onReload?: () => void
}) {
  const [syncedForm, setSyncedForm] = useState<{ hash: string; values: unknown } | null>(null)
  const [testStates, setTestStates] = useState<Record<string, McpTestRowState>>({})
  const [expandedTools, setExpandedTools] = useState<Record<string, boolean>>({})
  const [syncingId, setSyncingId] = useState<string | null>(null)

  // Reset local override whenever parent reloads a newer mcpForm hash
  useEffect(() => {
    setSyncedForm(null)
  }, [mcpForm?.hash])

  const activeValues = syncedForm ? syncedForm.values : mcpForm?.values
  const activeHash = syncedForm ? syncedForm.hash : mcpForm?.hash ?? null
  const summary = useMemo(() => summarizeMcpRegistry(activeValues), [activeValues])

  const runServerTest = async (serverId: string) => {
    setTestStates((prev) => ({ ...prev, [serverId]: { kind: 'testing' } }))
    try {
      const r = await conn.request('POST', '/api/v1/mcp/test', {
        body: { server_id: serverId },
      })
      if (r.status >= 200 && r.status < 300 && r.body && typeof r.body === 'object') {
        const res = r.body as McpTestRes
        setTestStates((prev) => ({ ...prev, [serverId]: { kind: 'done', res } }))
        return
      }
      const errMsg = (r.body as { error?: string } | null)?.error
      const stage = (r.body as { stage?: string } | null)?.stage ?? (r.status === 404 || r.status === 405 ? 'unsupported' : 'network')
      setTestStates((prev) => ({
        ...prev,
        [serverId]: {
          kind: 'error',
          stage,
          error:
            r.status === 404 || r.status === 405
              ? '当前主节点尚未开启 /api/v1/mcp/test 接口（需要 v0.27+ 主节点）。'
              : errMsg || `连通性测试失败（HTTP ${r.status}）`,
        },
      }))
    } catch (e) {
      setTestStates((prev) => ({
        ...prev,
        [serverId]: {
          kind: 'error',
          stage: 'network',
          error: e instanceof Error ? e.message : '请求主节点失败',
        },
      }))
    }
  }

  const syncEstimatedTools = async (serverId: string, discoveredCount: number) => {
    if (!activeHash || !activeValues || typeof activeValues !== 'object' || Array.isArray(activeValues)) {
      toast.error('当前未加载 mcp.yaml 表单状态，请先刷新后重试')
      return
    }
    const targetCount = clampEstimatedTools(discoveredCount)
    const obj = activeValues as Record<string, unknown>
    const rawServers = Array.isArray(obj.servers) ? obj.servers : []
    let touched = false
    const nextServers = rawServers.map((item) => {
      if (!item || typeof item !== 'object' || Array.isArray(item)) return item
      const rec = item as Record<string, unknown>
      if (typeof rec.id === 'string' && rec.id.trim() === serverId) {
        touched = true
        return { ...rec, estimated_tools: targetCount }
      }
      return item
    })
    if (!touched) {
      toast.error(`在 mcp.yaml 中未找到服务 ${serverId}`)
      return
    }
    setSyncingId(serverId)
    try {
      const nextValues = { ...obj, servers: nextServers }
      const r = await w5.saveConfigForm('mcp.yaml', nextValues, activeHash)
      if (r.ok) {
        const body = r.body as { hash?: string; values?: unknown } | undefined
        setSyncedForm({
          hash: typeof body?.hash === 'string' ? body.hash : activeHash,
          values: body?.values ?? nextValues,
        })
        toast.success(`已将 ${serverId} 的预计工具数同步为 ${targetCount}`)
        onReload?.()
      } else {
        toast.error(r.error || '同步预计工具数失败')
      }
    } catch (e) {
      toast.error(e instanceof Error ? e.message : '同步预计工具数失败')
    } finally {
      setSyncingId(null)
    }
  }

  return (
    <div data-testid="connectors-mcp-section">
      <SettingsSection
        title="统一 MCP 工具清单（mcp.yaml）"
        description="单一真相源维护外部生产力 MCP（日历、邮件、文档、代码库等），切换主对话或派活引擎时自动按协议下发；仅用户亲手轮次生效，他人会话与断网镜头始终隔离。"
        actions={
          <button
            type="button"
            onClick={() => onJumpConfig('mcp.yaml')}
            className="ut-btn-ghost px-2.5 py-1 text-xs"
          >
            打开 mcp.yaml
          </button>
        }
      >
        <div data-testid="connectors-mcp-card">
          <SettingsRow
            icon="sliders"
            title="跨引擎外部 MCP 清单"
            badge={
              <div className="flex items-center gap-1.5 flex-wrap">
                <StatusPill tone={summary.enabledCount > 0 ? 'accent' : 'neutral'} dot={summary.enabledCount > 0}>
                  {summary.totalCount > 0
                    ? `已启用 ${summary.enabledCount} / ${summary.totalCount} 项`
                    : '未添加外部 MCP'}
                </StatusPill>
                <StatusPill tone={summary.injectUntread ? 'ok' : 'neutral'}>
                  UnTread 桥接：{summary.injectUntread ? '开启' : '关闭'}
                </StatusPill>
                <StatusPill tone="neutral">
                  同名冲突：{summary.conflictPolicy === 'native' ? '保留本机原装' : '以清单为准'}
                </StatusPill>
                {summary.overSoftLimit ? (
                  <StatusPill tone="warn" dot>
                    预计 {summary.estimatedTools} 工具（超 {summary.softToolLimit} 提醒线）
                  </StatusPill>
                ) : null}
              </div>
            }
            description={
              mcpForm?.broken
                ? `mcp.yaml 解析失败（请点击右侧按钮在原始 YAML 中修复）：${mcpForm.broken}`
                : summary.totalCount > 0
                  ? `预计单轮暴露约 ${summary.estimatedTools} 个工具（提醒线 ${summary.softToolLimit}）${summary.writeCapableCount > 0 ? ` · 含 ${summary.writeCapableCount} 项可写服务` : ''}；机密凭证仅通过 secrets.env 或节点 host_env_refs 按名引用。`
                  : '在 mcp.yaml 维护一次外部 MCP，agy / claude / codex / pi 自动同步下发；机密凭证只填密钥名，严禁明文写入配置。'
            }
            control={
              <button
                type="button"
                data-testid="connectors-mcp-jump-btn"
                onClick={() => onJumpConfig('mcp.yaml')}
                className="ut-btn-sec px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1"
              >
                <Icon name="sliders" size={12} />
                <span>管理 MCP 清单</span>
              </button>
            }
          >
            {summary.servers.length > 0 ? (
              <div
                data-testid="connectors-mcp-server-list"
                className="flex flex-col gap-2"
              >
                {summary.servers.map((srv) => {
                  const st = testStates[srv.id]
                  const isTesting = st?.kind === 'testing'
                  const testRes = st?.kind === 'done' ? st.res : null
                  const testOk = testRes?.ok === true
                  const discoveredTools = testRes?.tools ?? []
                  const toolsOpen = Boolean(expandedTools[srv.id])
                  const syncTarget = testOk ? clampEstimatedTools(testRes.tool_count) : null
                  const canSyncTools = Boolean(
                    testOk && syncTarget !== null && syncTarget !== srv.estimatedTools && activeHash,
                  )
                  const failureStage =
                    st?.kind === 'error'
                      ? st.stage
                      : testRes && !testRes.ok
                        ? testRes.stage ?? 'connect'
                        : null
                  const failureMsg =
                    st?.kind === 'error'
                      ? st.error
                      : testRes && !testRes.ok
                        ? testRes.error || 'MCP 服务端未返回有效握手响应'
                        : null

                  return (
                    <div
                      key={srv.id}
                      data-testid={`mcp-server-row-${srv.id}`}
                      className={`rounded-[var(--r-inset)] border px-3 py-2.5 flex flex-col gap-2 ${
                        srv.enabled
                          ? 'bg-[var(--bg-surface)] border-[var(--border-subtle)] text-[var(--ink-primary)]'
                          : 'bg-[var(--bg-subtle)]/55 border-[var(--border-subtle)] text-[var(--ink-tertiary)]'
                      }`}
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex items-center gap-2 flex-wrap min-w-0">
                          <span className="font-mono text-xs font-medium">{srv.id}</span>
                          <span className="text-xs text-[var(--ink-tertiary)]">
                            {MCP_GROUP_LABELS[srv.group] ?? srv.group} · {srv.transport} · 预计 {srv.estimatedTools} 工具
                          </span>
                          {!srv.enabled ? (
                            <StatusPill tone="neutral">已停用</StatusPill>
                          ) : srv.writeCapable ? (
                            <StatusPill tone="warn">可写</StatusPill>
                          ) : null}
                        </div>

                        <div className="flex items-center gap-1.5 flex-wrap shrink-0">
                          {testOk ? (
                            <span data-testid={`mcp-test-ok-${srv.id}`}>
                              <StatusPill tone="ok" dot>
                                <span className="ut-num">
                                  已连通 · {testRes.tool_count} 个工具 · {testRes.latency_ms}ms
                                </span>
                              </StatusPill>
                            </span>
                          ) : null}

                          {testOk && discoveredTools.length > 0 ? (
                            <button
                              type="button"
                              data-testid={`mcp-test-tools-toggle-${srv.id}`}
                              aria-expanded={toolsOpen}
                              onClick={() =>
                                setExpandedTools((prev) => ({ ...prev, [srv.id]: !prev[srv.id] }))
                              }
                              className="ut-btn-ghost px-2 py-1 text-xs"
                            >
                              {toolsOpen ? '收起工具列表' : `展开工具 (${discoveredTools.length})`}
                            </button>
                          ) : null}

                          {canSyncTools && syncTarget !== null ? (
                            <button
                              type="button"
                              data-testid={`mcp-sync-tools-${srv.id}`}
                              disabled={syncingId === srv.id}
                              onClick={() => void syncEstimatedTools(srv.id, testRes!.tool_count)}
                              className="ut-btn-sec px-2 py-1 text-xs font-medium"
                            >
                              {syncingId === srv.id
                                ? '同步中…'
                                : `同步预计工具数 (${srv.estimatedTools} → ${syncTarget})`}
                            </button>
                          ) : null}

                          <button
                            type="button"
                            data-testid={`mcp-test-btn-${srv.id}`}
                            disabled={isTesting}
                            onClick={() => void runServerTest(srv.id)}
                            className="ut-btn-sec px-2.5 py-1 text-xs font-medium inline-flex items-center gap-1.5"
                          >
                            {isTesting ? (
                              <>
                                <Icon name="refresh" size={11} className="animate-spin" />
                                <span>测试中…</span>
                              </>
                            ) : (
                              <>
                                <Icon name="play" size={11} />
                                <span>测试连接</span>
                              </>
                            )}
                          </button>
                        </div>
                      </div>

                      {failureMsg ? (
                        <div
                          data-testid={`mcp-test-err-${srv.id}`}
                          className="px-2.5 py-2 rounded-[var(--r-micro)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)] flex flex-wrap items-start gap-1.5 leading-relaxed"
                        >
                          <Icon name="alert" size={13} className="shrink-0 mt-0.5" />
                          <span className="font-mono font-medium shrink-0">[{formatMcpStage(failureStage)}]</span>
                          <span className="break-words min-w-0 flex-1">{failureMsg}</span>
                        </div>
                      ) : null}

                      {testOk && toolsOpen && discoveredTools.length > 0 ? (
                        <div
                          data-testid={`mcp-test-tools-${srv.id}`}
                          className="ut-reveal pt-2 border-t border-[var(--border-subtle)] flex flex-col gap-1.5"
                        >
                          <div className="text-xs text-[var(--ink-tertiary)]">
                            已发现工具（{discoveredTools.length}
                            {testRes!.tool_count > discoveredTools.length ? ` / 共 ${testRes!.tool_count} 个` : ' 个'}，只读探测未调用任何工具）：
                          </div>
                          <div className="flex flex-wrap gap-1.5">
                            {discoveredTools.map((toolName) => (
                              <span
                                key={toolName}
                                className="px-2 py-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)] font-mono text-xs text-[var(--ink-primary)]"
                              >
                                {toolName}
                              </span>
                            ))}
                          </div>
                        </div>
                      ) : null}
                    </div>
                  )
                })}
              </div>
            ) : null}
          </SettingsRow>
        </div>
      </SettingsSection>
    </div>
  )
}

