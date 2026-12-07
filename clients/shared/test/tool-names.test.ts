// Unit tests for unified built-in MCP tool-name prefix stripping and Chinese display labels.
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  TOOL_LABEL_ZH,
  bareToolName,
  formatTaskStepLabel,
  friendlyToolName,
} from '../src/chat/tool-names.ts'

const SIX_PREFIXES = [
  'mcp_sbot_',
  'mcp_untread_',
  'mcp__sbot__',
  'mcp__untread__',
  'mcp_ut_',
  'mcp__ut__',
] as const

describe('clients/shared tool-names stripping and Chinese display labels (W0-A)', () => {
  it('strips all 6 historical prefixes and maps both lens_read and historical kb_read to 读镜头材料', () => {
    for (const prefix of SIX_PREFIXES) {
      assert.equal(bareToolName(`${prefix}lens_read`), 'lens_read', `${prefix}lens_read`)
      assert.equal(bareToolName(`${prefix}kb_read`), 'kb_read', `${prefix}kb_read`)
      assert.equal(friendlyToolName(`${prefix}lens_read`), '读镜头材料', `${prefix}lens_read label`)
      assert.equal(friendlyToolName(`${prefix}kb_read`), '读镜头材料', `${prefix}kb_read label`)
      assert.equal(friendlyToolName(`${prefix}submit_reading`), '提交镜头解读', `${prefix}submit_reading label`)
      assert.equal(friendlyToolName(`${prefix}kb_search`), '搜知识库', `${prefix}kb_search label`)
    }
    assert.equal(friendlyToolName('lens_read'), '读镜头材料')
    assert.equal(friendlyToolName('kb_read'), '读镜头材料')
    assert.equal(friendlyToolName('submit_reading'), '提交镜头解读')
    assert.equal(TOOL_LABEL_ZH.lens_read, '读镜头材料')
    assert.equal(TOOL_LABEL_ZH.kb_read, '读镜头材料')
  })

  it('strips -kb variants, ACP colon / Codex dot prefixes, case variations, and Run MCP tool wrappers', () => {
    assert.equal(bareToolName('mcp_untread-kb_kb_search'), 'kb_search')
    assert.equal(friendlyToolName('mcp_untread-kb_kb_search'), '搜知识库')
    assert.equal(friendlyToolName('mcp__sbot-kb__kb_read_chunk'), '读知识片段')
    assert.equal(friendlyToolName('mcp_ut-kb_kb_overview'), '看知识库概览')

    assert.equal(friendlyToolName('sbot:kb_read'), '读镜头材料')
    assert.equal(friendlyToolName('untread:lens_read'), '读镜头材料')
    assert.equal(friendlyToolName('ut:submit_reading'), '提交镜头解读')
    assert.equal(friendlyToolName('untread.submit_report'), '提交汇报')
    assert.equal(friendlyToolName('sbot.ask'), '向你确认')

    assert.equal(friendlyToolName('Run MCP tool mcp_sbot_kb_read'), '读镜头材料')
    assert.equal(friendlyToolName('Run MCP tool mcp__untread__lens_read'), '读镜头材料')
    assert.equal(friendlyToolName('MCP tool lens_read'), '读镜头材料')
    assert.equal(friendlyToolName('MCP_SBOT_kb_read'), '读镜头材料')
    assert.equal(friendlyToolName('  mcp__UT__lens_read  '), '读镜头材料')
  })

  it('preserves external MCP server prefixes and native tool names verbatim', () => {
    assert.equal(bareToolName('mcp__github-work__kb_read'), 'mcp__github-work__kb_read')
    assert.equal(friendlyToolName('mcp__github-work__kb_read'), 'mcp__github-work__kb_read')
    assert.equal(bareToolName('mcp_github_search'), 'mcp_github_search')
    assert.equal(friendlyToolName('github-work:ask'), 'github-work:ask')
    assert.equal(friendlyToolName('Run MCP tool github-work:lens_read'), 'github-work:lens_read')
    assert.equal(friendlyToolName('Bash'), 'Bash')
    assert.equal(bareToolName('mcp_sbot_'), 'mcp_sbot_')
    assert.equal(bareToolName(''), '')
    assert.equal(friendlyToolName('   '), '')
  })

  it('formats TaskInspector step labels cleanly for both new and historical lens transcripts', () => {
    assert.equal(
      formatTaskStepLabel('item', 'i1', { kind: 'tool', name: 'mcp_sbot_kb_read', status: 'done' }),
      '读镜头材料 · done',
    )
    assert.equal(
      formatTaskStepLabel('item', 'i2', { kind: 'tool', name: 'lens_read', status: 'done' }),
      '读镜头材料 · done',
    )
    assert.equal(
      formatTaskStepLabel('item', 'i3', { kind: 'tool', name: 'mcp__untread__submit_reading', status: 'done' }),
      '提交镜头解读 · done',
    )
    assert.equal(
      formatTaskStepLabel('item', 'i4', { kind: 'assistant', name: null, status: 'done' }),
      'assistant · done',
    )
    assert.equal(formatTaskStepLabel('input', 'in1', { text: '开始解读' }), '开始解读')
    assert.equal(formatTaskStepLabel('approval', 'a9', {}), 'approval #a9')
  })
})
