// Unit & static guardrail tests for Issue #194:
// T3-Code-inspired borderless WorkLog + live elapsed timers, type-to-focus composer guards,
// visible editable queued-message bar, and persisted per-thread drafts with bounded capacity.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Input, Item, Run, Task, Thread } from '../../../protocol/api/entities.ts'
import type { WriteResult } from '../../shared/src/conn/writes.ts'
import type { TimelineRow } from '../../shared/src/store/store.ts'
import {
  DRAFT_STORAGE_KEY,
  KEY_ARG_BY_TOOL,
  MAX_DRAFT_CHARS,
  MAX_DRAFT_THREADS,
  MAX_TOTAL_DRAFT_CHARS,
  canSteerTaskThread,
  createDraftStore,
  executeQueuedAction,
  fmtDurationMs,
  fmtLiveElapsed,
  formatThinkingElapsed,
  friendlyToolName,
  hasBlockingOverlay,
  mergeWithdrawnIntoDraft,
  selectQueuedInputs,
  shouldAutoFocusComposer,
  summarizeQueuedInput,
  summarizeWorkLog,
  toolHeadline,
  type StorageLike,
} from '../src/lib/chat-ergonomics.ts'

const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src')
const FORBIDDEN_TERM = '\u4e3b\u4eba'

function mkToolItem(over: Partial<Item> = {}): Item {
  return {
    id: 'it-1',
    lane: 'console:main',
    run_id: 'run-1',
    kind: 'tool',
    status: 'done',
    ts: 1_700_000_000_000,
    ended: 1_700_000_002_500,
    name: 'kb_search',
    call_id: 'call-1',
    body: { args: { query: '本周会议纪要' }, result: 'ok' },
    blob: null,
    truncated: false,
    live_key: null,
    ...over,
  }
}

function mkInput(over: Partial<Input> = {}): Input {
  return {
    id: '1001',
    lane: 'console:main',
    kind: 'user',
    source: 'device:d1',
    status: 'received',
    run_id: null,
    device_id: 'd1',
    text: '顺便把周五的汇报大纲也整理一下',
    sender_name: null,
    owner: true,
    ts: 1_700_000_005_000,
    ...over,
  }
}

function mkInputRow(inp: Input): TimelineRow {
  return { entity: 'input', id: inp.id, ts: inp.ts, rec: { data: inp, seq: 1 } }
}

function makeMemoryStorage(): StorageLike & { raw: Map<string, string> } {
  const raw = new Map<string, string>()
  return {
    raw,
    getItem: (k: string) => raw.get(k) ?? null,
    setItem: (k: string, v: string) => { raw.set(k, v) },
    removeItem: (k: string) => { raw.delete(k) },
  }
}

describe('WorkLog tool headlines (#186 alignment), elapsed timers, and summaries (#194)', () => {
  it('aligns KEY_ARG_BY_TOOL with #186 task_steer / task_stop / task_cancel and extracts task_id + message', () => {
    assert.deepEqual(KEY_ARG_BY_TOOL.task_steer, ['task_id', 'message', 'text', 'id'])
    assert.deepEqual(KEY_ARG_BY_TOOL.task_stop, ['task_id', 'id'])
    assert.deepEqual(KEY_ARG_BY_TOOL.task_cancel, ['task_id', 'id'])

    const steerFull = toolHeadline(
      mkToolItem({ name: 'task_steer', body: { args: { task_id: 'tk-42', message: '顺便跑一下 lint 和 typecheck' } } }),
    )
    assert.equal(steerFull.arg, 'tk-42 · 顺便跑一下 lint 和 typecheck')

    const steerLong = toolHeadline(
      mkToolItem({
        name: 'task_steer',
        body: { args: { task_id: 'tk-long-99', message: '请务必在修改完成后把全部亮暗主题页面都截图验证一遍并且检查控制台没有报错输出' } },
      }),
    )
    assert.ok(steerLong.arg?.startsWith('tk-long-99 · '))
    assert.ok((steerLong.arg?.length ?? 0) <= 56)

    const steerLegacy = toolHeadline(
      mkToolItem({ name: 'task_steer', body: { args: { id: 'tk-7', text: '改成只跑单测' } } }),
    )
    assert.equal(steerLegacy.arg, 'tk-7 · 改成只跑单测')

    const stopHead = toolHeadline(mkToolItem({ name: 'task_stop', body: { args: { task_id: 'tk-88' } } }))
    assert.equal(stopHead.arg, 'tk-88')

    const cancelHead = toolHeadline(mkToolItem({ name: 'task_cancel', body: { args: { task_id: 'tk-99' } } }))
    assert.equal(cancelHead.arg, 'tk-99')

    const mcpHead = toolHeadline(mkToolItem({ name: 'mcp_untread_kb_search', body: { args: { query: '季度复盘' } } }))
    assert.equal(mcpHead.arg, '季度复盘')
    assert.equal(friendlyToolName('mcp_untread_kb_search'), '搜知识库')

    // All 6 historical built-in MCP prefixes + historical kb_read render clean Chinese labels without raw prefixes
    for (const rawName of [
      'mcp_sbot_kb_read',
      'mcp_untread_lens_read',
      'mcp__sbot__kb_read',
      'mcp__untread__lens_read',
      'mcp_ut_kb_read',
      'mcp__ut__lens_read',
      'lens_read',
      'kb_read',
    ]) {
      const label = friendlyToolName(rawName)
      assert.equal(label, '读镜头材料', rawName)
      assert.equal(/mcp_|mcp__|sbot|kb_read/i.test(label), false)
      const head = toolHeadline(mkToolItem({ name: rawName, body: { args: { path: 'job.md' } } }))
      assert.equal(head.arg, 'job.md', `${rawName} extracts path arg`)
    }
    const historicalRunning = summarizeWorkLog(
      [mkToolItem({ id: 'it-hist', name: 'mcp_sbot_kb_read', status: 'running', ts: 1_700_000_000_000, ended: null })],
      1_700_000_003_200,
    )
    assert.equal(historicalRunning.headlineText, '正在读镜头材料 · 3s')
    assert.equal(historicalRunning.headlineText.includes('mcp_sbot_'), false)
  })

  it('formats finished durations and live ticking elapsed seconds accurately', () => {
    const t0 = 1_700_000_000_000
    assert.equal(fmtDurationMs(t0, t0), '0ms')
    assert.equal(fmtDurationMs(t0, t0 + 420), '420ms')
    assert.equal(fmtDurationMs(t0, t0 + 11_200), '11.2s')
    assert.equal(fmtDurationMs(t0, t0 + 65_000), '1m5s')
    assert.equal(fmtDurationMs(t0, t0 + 119_800), '2m0s')
    assert.equal(fmtDurationMs(t0, t0 - 10), null)
    assert.equal(fmtDurationMs(t0, null), null)

    assert.equal(fmtLiveElapsed(t0, t0 + 200), '0s')
    assert.equal(fmtLiveElapsed(t0, t0 + 6_400), '6s')
    assert.equal(fmtLiveElapsed(t0, t0 + 65_900), '1m5s')
    assert.equal(fmtLiveElapsed(t0, t0 + 3_720_000), '1h02m')
    assert.equal(fmtLiveElapsed(t0 + 5_000, t0), '0s')
    assert.equal(fmtLiveElapsed(null, t0), null)
  })

  it('produces quiet borderless WorkLog summaries for running, finished, and errored steps', () => {
    const t0 = 1_700_000_000_000
    const running = summarizeWorkLog(
      [mkToolItem({ id: 'it-r', name: 'kb_search', status: 'running', ts: t0, ended: null })],
      t0 + 6_300,
    )
    assert.equal(running.running, true)
    assert.equal(running.liveElapsed, '6s')
    assert.equal(running.headlineText, '正在搜知识库 · 6s')

    const multiRunning = summarizeWorkLog(
      [
        mkToolItem({ id: 'it-1', name: 'kb_search', status: 'done', ts: t0, ended: t0 + 2_000 }),
        mkToolItem({ id: 'it-2', name: 'task_steer', status: 'running', ts: t0 + 2_100, ended: null }),
      ],
      t0 + 8_200,
    )
    assert.equal(multiRunning.headlineText, '正在给后台任务插话（第 2 步） · 8s')

    const finished = summarizeWorkLog(
      [
        mkToolItem({ id: 'it-1', ts: t0, ended: t0 + 2_000 }),
        mkToolItem({ id: 'it-2', ts: t0 + 2_000, ended: t0 + 5_000 }),
        mkToolItem({ id: 'it-3', ts: t0 + 5_000, ended: t0 + 8_000 }),
        mkToolItem({ id: 'it-4', ts: t0 + 8_000, ended: t0 + 11_200 }),
      ],
      t0 + 20_000,
    )
    assert.equal(finished.running, false)
    assert.equal(finished.totalDur, '11.2s')
    assert.equal(finished.headlineText, '已处理 4 步 · 11.2s')

    const withErr = summarizeWorkLog(
      [
        mkToolItem({ id: 'it-1', ts: t0, ended: t0 + 1_200, status: 'done' }),
        mkToolItem({ id: 'it-2', ts: t0 + 1_200, ended: t0 + 4_500, status: 'error' }),
      ],
      t0 + 10_000,
    )
    assert.equal(withErr.failed, 1)
    assert.equal(withErr.headlineText, '已处理 2 步（1 步异常） · 4.5s')
  })

  it('computes live thinking elapsed seconds and highlights slow waits', () => {
    const t0 = 1_700_000_000_000
    const run = { started: t0 } as Pick<Run, 'started'>
    assert.deepEqual(formatThinkingElapsed(run, t0 + 5_000, t0 + 8_400), { elapsed: '8s', slow: false })
    assert.deepEqual(formatThinkingElapsed(run, t0 + 5_000, t0 + 35_000), { elapsed: '35s', slow: true })
    assert.deepEqual(formatThinkingElapsed({ started: null }, t0, t0 + 12_000), { elapsed: '12s', slow: false })
  })
})

describe('Type-to-focus composer guard matrix (#194)', () => {
  it('allows printable single characters when focus is outside editable controls and overlays', () => {
    for (const key of ['a', 'Z', '8', '/', '?', '你']) {
      assert.equal(
        shouldAutoFocusComposer({
          key,
          shiftKey: key === 'Z' || key === '?',
          activeElement: { tagName: 'BODY', isContentEditable: false, role: null },
          hasOpenOverlay: false,
          composerAvailable: true,
        }),
        true,
        `expected key "${key}" to trigger auto-focus`,
      )
    }
    // Focusing a regular sidebar/timeline button then typing a letter should jump straight into composer
    assert.equal(
      shouldAutoFocusComposer({
        key: 'h',
        activeElement: { tagName: 'BUTTON', isContentEditable: false, role: null },
        hasOpenOverlay: false,
        composerAvailable: true,
      }),
      true,
    )
  })

  it('blocks shortcuts, IME composing, non-printable/Space keys, editable elements, and open overlays', () => {
    const blockedCases: Array<[string, Parameters<typeof shouldAutoFocusComposer>[0]]> = [
      ['meta shortcut', { key: 'k', metaKey: true }],
      ['ctrl shortcut', { key: 'c', ctrlKey: true }],
      ['alt shortcut', { key: 'a', altKey: true }],
      ['IME isComposing', { key: 'n', isComposing: true }],
      ['IME keyCode 229', { key: 'n', keyCode: 229 }],
      ['IME Process key', { key: 'Process' }],
      ['Dead key', { key: 'Dead' }],
      ['Space key', { key: ' ' }],
      ['Enter key', { key: 'Enter' }],
      ['Escape key', { key: 'Escape' }],
      ['Tab key', { key: 'Tab' }],
      ['ArrowDown key', { key: 'ArrowDown' }],
      ['Backspace key', { key: 'Backspace' }],
      ['defaultPrevented', { key: 'a', defaultPrevented: true }],
      ['composer unavailable', { key: 'a', composerAvailable: false }],
      ['open dialog/menu overlay', { key: 'a', hasOpenOverlay: true }],
      ['focused INPUT', { key: 'a', activeElement: { tagName: 'INPUT' } }],
      ['focused TEXTAREA', { key: 'a', activeElement: { tagName: 'TEXTAREA' } }],
      ['focused SELECT', { key: 'a', activeElement: { tagName: 'SELECT' } }],
      ['focused contenteditable', { key: 'a', activeElement: { tagName: 'DIV', isContentEditable: true } }],
      ['focused role=textbox', { key: 'a', activeElement: { tagName: 'DIV', role: 'textbox' } }],
      ['focused role=combobox', { key: 'a', activeElement: { tagName: 'DIV', role: 'combobox' } }],
      ['focused role=menuitem', { key: 'a', activeElement: { tagName: 'BUTTON', role: 'menuitem' } }],
      ['focused role=listbox', { key: 'a', activeElement: { tagName: 'DIV', role: 'listbox' } }],
    ]

    for (const [label, input] of blockedCases) {
      assert.equal(shouldAutoFocusComposer(input), false, `expected "${label}" to be blocked`)
    }
  })

  it('detects blocking overlays via document.querySelector safely', () => {
    assert.equal(hasBlockingOverlay(null), false)
    assert.equal(hasBlockingOverlay({ querySelector: () => null }), false)
    let seenSelector = ''
    assert.equal(
      hasBlockingOverlay({
        querySelector: (sel) => {
          seenSelector = sel
          return {}
        },
      }),
      true,
    )
    assert.ok(seenSelector.includes('dialog[open]'))
    assert.ok(seenSelector.includes('[role="menu"]'))
    assert.ok(seenSelector.includes('[role="listbox"]'))
  })
})

describe('Visible queued-message bar selection, draft merge & actions (#194)', () => {
  it('selects queued inputs for active runs and active task threads while filtering optimistic/non-owner rows', () => {
    const q1 = mkInput({ id: '101', text: '第一条排队' })
    const q2 = mkInput({ id: 'op:temp', text: '乐观发送中' })
    const q3 = mkInput({ id: '102', text: '别人发的', owner: false })
    const q4 = mkInput({ id: '103', text: '已经处理完', status: 'done' })
    const rows = [mkInputRow(q1), mkInputRow(q2), mkInputRow(q3), mkInputRow(q4)]

    assert.deepEqual(
      selectQueuedInputs(rows, { hasActiveRun: true }).map((i) => i.id),
      ['101'],
    )
    assert.deepEqual(selectQueuedInputs(rows, { hasActiveRun: false }), [])
    assert.deepEqual(
      selectQueuedInputs(rows, { hasActiveRun: false, isTaskThread: true, taskStatus: 'running' }).map((i) => i.id),
      ['101'],
    )
    assert.deepEqual(
      selectQueuedInputs(rows, { hasActiveRun: false, isTaskThread: true, taskStatus: 'done' }),
      [],
    )
  })

  it('summarizes queued messages and merges withdrawn text back into existing drafts without losing text', () => {
    assert.deepEqual(summarizeQueuedInput(mkInput({ text: '第一行\n  第二行' })), {
      preview: '第一行 第二行',
      attachmentCount: 0,
    })
    assert.deepEqual(
      summarizeQueuedInput(
        mkInput({
          text: '',
          attachments: [{ name: 'a.png', mime: 'image/png', size: 1200 }],
        }),
      ),
      { preview: '（含 1 个附件）', attachmentCount: 1 },
    )

    assert.equal(mergeWithdrawnIntoDraft('', '排队原话'), '排队原话')
    assert.equal(mergeWithdrawnIntoDraft('正在敲的草稿', '排队原话'), '排队原话\n正在敲的草稿')
    assert.equal(mergeWithdrawnIntoDraft('保留草稿', ''), '保留草稿')
  })

  it('enables task steer only on non-cancelled task threads and orchestrates edit/delete/steer safely', async () => {
    const taskThread = { kind: 'task', task_id: 'tk-1' } as Pick<Thread, 'kind' | 'task_id'>
    const chatThread = { kind: 'general', task_id: null } as Pick<Thread, 'kind' | 'task_id'>
    assert.equal(canSteerTaskThread(taskThread, { status: 'running' } as Pick<Task, 'status'>), true)
    assert.equal(canSteerTaskThread(taskThread, { status: 'cancelled' } as Pick<Task, 'status'>), false)
    assert.equal(canSteerTaskThread(chatThread, undefined), false)

    // 1. Edit: withdraws first, then merges into draft and focuses composer
    const calls: string[] = []
    let draft = '补充一句'
    let focused = false
    const editOk = await executeQueuedAction('edit', mkInput({ id: '501', text: '先改这里' }), {
      withdrawInput: async (id) => {
        calls.push(`withdraw:${id}`)
        return { ok: true, body: {} } as WriteResult
      },
      getCurrentDraft: () => draft,
      setDraft: (next) => {
        calls.push(`draft:${next}`)
        draft = next
      },
      focusComposer: () => {
        focused = true
      },
    })
    assert.equal(editOk.ok, true)
    assert.deepEqual(calls, ['withdraw:501', 'draft:先改这里\n补充一句'])
    assert.equal(focused, true)

    // 2. Edit fails if withdrawInput fails: draft untouched
    draft = '原草稿'
    let focusedFail = false
    const editFail = await executeQueuedAction('edit', mkInput({ id: '502', text: '已开始处理' }), {
      withdrawInput: async () => ({ ok: false, error: '已经在处理了' }) as WriteResult,
      getCurrentDraft: () => draft,
      setDraft: (next) => { draft = next },
      focusComposer: () => { focusedFail = true },
    })
    assert.equal(editFail.ok, false)
    assert.equal(draft, '原草稿')
    assert.equal(focusedFail, false)

    // 3. Delete withdraws without touching draft
    draft = '不动我'
    const delOk = await executeQueuedAction('delete', mkInput({ id: '503', text: '删掉这条' }), {
      withdrawInput: async () => ({ ok: true, body: {} }) as WriteResult,
      getCurrentDraft: () => draft,
      setDraft: (next) => { draft = next },
    })
    assert.equal(delOk.ok, true)
    assert.equal(draft, '不动我')

    // 4. Steer succeeds: withdraws then calls steerTask and returns human feedback
    const steerCalls: string[] = []
    const steerOk = await executeQueuedAction(
      'steer',
      mkInput({ id: '504', text: '直接改用方案 B' }),
      {
        withdrawInput: async (id) => {
          steerCalls.push(`withdraw:${id}`)
          return { ok: true, body: {} } as WriteResult
        },
        steerTask: async (tid, text) => {
          steerCalls.push(`steer:${tid}:${text}`)
          return { ok: true, body: { applied: true, queued: false } } as WriteResult
        },
        getCurrentDraft: () => '',
        setDraft: () => {},
      },
      'tk-1',
    )
    assert.deepEqual(steerCalls, ['withdraw:504', 'steer:tk-1:直接改用方案 B'])
    assert.deepEqual(steerOk, { ok: true, feedback: '插进这一轮了' })

    // 5. Steer fails after withdraw: restores withdrawn text back into draft so nothing is lost
    let rescuedDraft = ''
    let rescuedFocus = false
    const steerFail = await executeQueuedAction(
      'steer',
      mkInput({ id: '505', text: '别丢这句话' }),
      {
        withdrawInput: async () => ({ ok: true, body: {} }) as WriteResult,
        steerTask: async () => ({ ok: false, error: '节点离线' }) as WriteResult,
        getCurrentDraft: () => rescuedDraft,
        setDraft: (next) => { rescuedDraft = next },
        focusComposer: () => { rescuedFocus = true },
      },
      'tk-1',
    )
    assert.equal(steerFail.ok, false)
    assert.equal(rescuedDraft, '别丢这句话')
    assert.equal(rescuedFocus, true)
  })
})

describe('Persisted per-thread draft store with capacity limits & error fallback (#194)', () => {
  it('persists drafts per thread across simulated restarts and removes empty drafts', () => {
    const storage = makeMemoryStorage()
    let clock = 1000
    const s1 = createDraftStore({ storage, now: () => ++clock })

    assert.deepEqual(s1.set('th-a', '明天确认一下排期'), { ok: true, warning: null })
    assert.deepEqual(s1.set('th-b', '第二条会话草稿'), { ok: true, warning: null })

    // Simulate client restart with a brand new store instance reading the same localStorage
    const s2 = createDraftStore({ storage, now: () => ++clock })
    assert.equal(s2.get('th-a'), '明天确认一下排期')
    assert.equal(s2.get('th-b'), '第二条会话草稿')

    // Clearing a draft deletes it; clearing the last one cleans the key
    s2.set('th-a', '')
    assert.equal(s2.get('th-a'), '')
    assert.ok(storage.getItem(DRAFT_STORAGE_KEY)?.includes('th-b'))
    s2.set('th-b', '')
    assert.equal(storage.getItem(DRAFT_STORAGE_KEY), null)
  })

  it('enforces LRU thread cap and character caps while protecting the active thread', () => {
    const storage = makeMemoryStorage()
    let clock = 1000
    const store = createDraftStore({
      storage,
      now: () => ++clock,
      maxThreads: 3,
      maxChars: 10,
      maxTotalChars: 24,
    })

    store.set('t1', '11111')
    store.set('t2', '22222')
    store.set('t3', '33333')
    store.set('t4', '44444') // evicts oldest t1 from persisted payload

    const reloaded = createDraftStore({ storage, maxThreads: 3, maxChars: 10, maxTotalChars: 24 })
    assert.equal(reloaded.get('t1'), '')
    assert.equal(reloaded.get('t2'), '22222')
    assert.equal(reloaded.get('t3'), '33333')
    assert.equal(reloaded.get('t4'), '44444')

    // Single draft exceeding maxChars keeps full copy in memory, truncates persisted copy, and surfaces a warning
    const huge = 'abcdefghijklmno'
    const truncRes = store.set('t4', huge)
    assert.equal(truncRes.ok, true)
    assert.ok(truncRes.warning && truncRes.warning.includes('上限'))
    assert.equal(store.get('t4'), huge)

    const reloadedTrunc = createDraftStore({ storage })
    assert.equal(reloadedTrunc.get('t4'), 'abcdefghij')

    // Verify default production caps are reasonable constants
    assert.equal(MAX_DRAFT_THREADS, 30)
    assert.equal(MAX_DRAFT_CHARS, 20_000)
    assert.equal(MAX_TOTAL_DRAFT_CHARS, 120_000)
  })

  it('recovers from corrupt storage JSON and surfaces non-blocking warnings when setItem throws', () => {
    const corrupt = makeMemoryStorage()
    corrupt.raw.set(DRAFT_STORAGE_KEY, '{broken-json')
    const sCorrupt = createDraftStore({ storage: corrupt })
    assert.equal(sCorrupt.get('th-1'), '')
    assert.ok(sCorrupt.lastWarning()?.includes('异常'))

    // First setItem throws QuotaExceededError, retry with active-only succeeds
    let attempts = 0
    const tightBacking = makeMemoryStorage()
    const tightStorage: StorageLike = {
      getItem: (k) => tightBacking.getItem(k),
      removeItem: (k) => tightBacking.removeItem(k),
      setItem: (k, v) => {
        attempts += 1
        if (attempts === 2) throw new Error('QuotaExceededError')
        tightBacking.setItem(k, v)
      },
    }
    const sTight = createDraftStore({ storage: tightStorage })
    sTight.set('old', '旧会话')
    const tightRes = sTight.set('active', '当前草稿')
    assert.equal(tightRes.ok, true)
    assert.ok(tightRes.warning && tightRes.warning.includes('空间较紧'))
    const reloadedTight = createDraftStore({ storage: tightBacking })
    assert.equal(reloadedTight.get('active'), '当前草稿')
    assert.equal(reloadedTight.get('old'), '')

    // Permanent write failure keeps full text in memory and surfaces warning without throwing; clears on recovery
    let failWrites = true
    const flakyBacking = makeMemoryStorage()
    const flakyStorage: StorageLike = {
      getItem: (k) => flakyBacking.getItem(k),
      removeItem: (k) => flakyBacking.removeItem(k),
      setItem: (k, v) => {
        if (failWrites) throw new Error('storage disabled')
        flakyBacking.setItem(k, v)
      },
    }
    const sFlaky = createDraftStore({ storage: flakyStorage })
    const failed = sFlaky.set('th-x', '不能静默丢失')
    assert.equal(failed.ok, false)
    assert.equal(failed.warning, 'storage disabled')
    assert.equal(sFlaky.get('th-x'), '不能静默丢失')

    failWrites = false
    const recovered = sFlaky.set('th-x', '恢复写入了')
    assert.deepEqual(recovered, { ok: true, warning: null })
    assert.equal(sFlaky.lastWarning(), null)
  })
})

describe('Static UI structure, render safety & PD-02 tone guardrails (#194)', () => {
  const files = [
    ['chat-ergonomics.ts', path.join(webSrc, 'lib/chat-ergonomics.ts')],
    ['ToolActionsGroup.tsx', path.join(webSrc, 'components/chat/ToolActionsGroup.tsx')],
    ['ChatTimeline.tsx', path.join(webSrc, 'views/chat/ChatTimeline.tsx')],
    ['ChatComposer.tsx', path.join(webSrc, 'views/chat/ChatComposer.tsx')],
    ['ChatView.tsx', path.join(webSrc, 'views/ChatView.tsx')],
  ] as const

  const srcByName = new Map(files.map(([name, file]) => [name, readFileSync(file, 'utf8')]))

  it('keeps WorkLog borderless with thin left rail, thinking timer, visible queued bar, and persisted drafts', () => {
    const worklog = srcByName.get('ToolActionsGroup.tsx')!
    assert.ok(worklog.includes('data-testid="tool-actions-group"'))
    assert.ok(worklog.includes('data-testid="worklog-toggle"'))
    assert.ok(worklog.includes('data-testid="worklog-elapsed"'))
    assert.ok(worklog.includes('data-testid="worklog-steps"'))
    assert.ok(worklog.includes('border-l border-['), 'expanded WorkLog must use a subtle 1px left rail')
    assert.equal(worklog.includes('border-l-2'), false, 'WorkLog should avoid heavy 2px left border')
    assert.equal(
      worklog.includes('border-[var(--border-subtle)]/80 bg-[var(--bg-subtle)]/40'),
      false,
      'WorkLog toggle must be borderless instead of a boxed gray card',
    )

    const timeline = srcByName.get('ChatTimeline.tsx')!
    assert.ok(timeline.includes('data-testid="run-thinking"'))
    assert.ok(timeline.includes('data-testid="run-thinking-elapsed"'))
    assert.ok(timeline.includes('formatThinkingElapsed'))

    const composer = srcByName.get('ChatComposer.tsx')!
    for (const hook of [
      'data-testid="queued-msg-badge"',
      'queued-msg-item-',
      'queued-msg-preview-',
      'queued-msg-edit-',
      'queued-msg-delete-',
      'queued-msg-steer-',
      'data-testid="draft-storage-warning"',
    ]) {
      assert.ok(composer.includes(hook), `ChatComposer.tsx missing ${hook}`)
    }

    const chatView = srcByName.get('ChatView.tsx')!
    assert.equal(chatView.includes('const draftByThread = new Map'), false, 'ChatView must replace memory-only draft Map')
    assert.ok(chatView.includes('chatDraftStore'))
    assert.ok(chatView.includes('shouldAutoFocusComposer'))
    assert.ok(chatView.includes('hasBlockingOverlay'))
    assert.ok(chatView.includes('executeQueuedAction'))
  })

  it('enforces zero raw HTML injection and PD-02 banned term hygiene across all #194 files', () => {
    for (const [name, src] of srcByName) {
      assert.equal(src.includes(FORBIDDEN_TERM), false, `${name} must not contain banned honorific`)
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
      assert.equal(/<iframe[\s>]/i.test(src), false, `${name} must not embed iframes`)
      assert.equal(/<a[\s>]/.test(src), false, `${name} must not render raw <a> links`)
    }
  })
})
