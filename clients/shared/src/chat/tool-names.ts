// Unified built-in MCP tool-name normalization and Chinese display labels shared by Web and App clients.
// Zero-framework pure TypeScript (satisfies import-check for clients/shared/).

export const TOOL_LABEL_ZH: Record<string, string> = {
  memory_read: '读记忆',
  memory_write: '写记忆',
  memory_search: '查记忆',
  kb_overview: '看知识库概览',
  kb_search: '搜知识库',
  kb_browse: '浏览知识库',
  kb_claims: '核对事实声明',
  kb_read_chunk: '读知识片段',
  kb_outline: '看文档大纲',
  kb_timeline: '看知识时间线',
  kb_people: '查人物脉络',
  kb_recent: '看近期更新',
  kb_views: '看知识视图',
  lens_read: '读镜头材料',
  // Historical lens material tool name before renaming to lens_read; kept for old transcripts.
  kb_read: '读镜头材料',
  submit_reading: '提交镜头解读',
  read_file: '读文件',
  write_file: '写文件',
  bash: '执行命令',
  dispatch_task: '派发后台任务',
  task_start: '派发后台任务',
  task_list: '查看后台任务',
  task_steer: '给后台任务插话',
  task_stop: '暂停后台任务',
  task_cancel: '取消后台任务',
  matter_list: '查事项列表',
  matter_update: '更新事项',
  lens_reading: '排盘解读',
  readings_query: '查解读账本',
  reading_revisit: '记解读回看',
  crosscheck_submit: '写互参对照',
  send: '起草外发',
  reply: '回复',
  submit_report: '提交汇报',
  ask: '向你确认',
}

const MCP_WRAPPER_RE = /^(?:run\s+)?mcp\s+tool\s+(.+)$/i

// Strip all 6 built-in MCP server prefixes (`mcp_sbot_`, `mcp_untread_`, `mcp__sbot__`, `mcp__untread__`,
// `mcp_ut_`, `mcp__ut__`), their `-kb` siblings, and ACP/Codex server separators (`:` / `.`).
// External MCP server prefixes (e.g. `mcp__github-work__*`, `github-work:*`) are preserved verbatim.
const OWN_MCP_PREFIX_RE =
  /^(?:mcp__(?:untread-kb|untread|sbot-kb|sbot|ut-kb|ut)__|mcp_(?:untread-kb|untread|sbot-kb|sbot|ut-kb|ut)_|(?:untread-kb|untread|sbot-kb|sbot|ut-kb|ut)[:.])(.+)$/i

/** Strip built-in UnTread/legacy MCP server prefixes and ACP wrapper phrases from a tool name. */
export function bareToolName(name: string): string {
  const trimmed = name.trim()
  if (!trimmed) return ''
  const unwrapped = MCP_WRAPPER_RE.exec(trimmed)?.[1]?.trim() ?? trimmed
  const stripped = OWN_MCP_PREFIX_RE.exec(unwrapped)?.[1]?.trim()
  return stripped || unwrapped
}

/** Map a raw or prefixed built-in tool name to its clean Chinese UI label (falling back to bare name). */
export function friendlyToolName(name: string): string {
  const bare = bareToolName(name)
  if (!bare) return ''
  return TOOL_LABEL_ZH[bare] ?? bare
}

/** Format a task inspector timeline row label without exposing raw built-in MCP prefixes. */
export function formatTaskStepLabel(
  entity: string,
  id: string,
  data: Record<string, unknown>,
): string {
  if (entity === 'input') return String(data.text ?? '')
  if (entity === 'item') {
    const rawName = typeof data.name === 'string' && data.name.trim() ? data.name : null
    const displayName =
      data.kind === 'tool' && rawName
        ? friendlyToolName(rawName)
        : String(rawName ?? data.kind ?? '步骤')
    return `${displayName} · ${String(data.status ?? '')}`
  }
  return `${entity} #${id}`
}
