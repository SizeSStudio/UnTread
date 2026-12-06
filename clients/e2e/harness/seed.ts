// Fictional data and the seeding helpers other streams build their scenes from. Everything here is made up: no real
// chats, people, ids or hosts (the repo is public; scripts/leak-guard.sh runs on it).
import type { Hub } from './hub.ts'

/** The fictional cast. Scenes use these names so assertions and screenshots read the same everywhere. */
export const FICTION = {
  owner: '小测',
  group: '演示项目群',
  contact: '林演示',
  repo: '/home/demo/repo',
  /** the desktop's main conversation (hub/src/api/writes.ts MAIN_LANE) */
  mainLane: 'console:main',
} as const

/** The id of the main conversation's thread (the harness creates it on start, as the hub does). */
export async function mainThreadId(hub: Hub): Promise<string> {
  const t = (await hub.state()).threads.find((x) => x.lane === FICTION.mainLane)
  if (!t) throw new Error('the harness has no main thread')
  return t.id
}

export type SendCardSeed = {
  draft?: string
  chat_name?: string
  sender_name?: string
  trigger_text?: string
  title?: string
  /** 'user' (default): sent as me; 'bot': as the bot */
  as_identity?: 'user' | 'bot'
  /** origin lane of the card (default triage, as 飞书分拣 drafts them) */
  lane?: string
}

/** A pending 外发卡 (send approval) to 演示项目群 replying to 林演示. Returns the approval id. */
export async function seedSendCard(hub: Hub, s: SendCardSeed = {}): Promise<number> {
  const r = await hub.ctl('send_card', { chat_name: FICTION.group, sender_name: FICTION.contact, ...s })
  return Number(r.approval_id)
}

/**
 * What an approved send card meets (call before approving): `ok` a fake feishu channel that sends after `delayMs`,
 * `awaiting_auth` one that parks it as not authorised, `off` no channel (the default: it settles as unrouted).
 */
export async function setFeishuChannel(hub: Hub, mode: 'ok' | 'awaiting_auth' | 'off', delayMs = 0): Promise<void> {
  await hub.ctl('feishu_channel', { mode, delay_ms: delayMs })
}

/** Several send cards at once, distinct drafts; returns their ids in order. */
export async function seedSendCards(hub: Hub, n: number, s: SendCardSeed = {}): Promise<number[]> {
  const ids: number[] = []
  for (let i = 1; i <= n; i++) ids.push(await seedSendCard(hub, { draft: `第 ${i} 条：收到，周五前给你最终版。`, ...s }))
  return ids
}

export type AskTaskSeed = {
  goal?: string
  title?: string
  questions?: { question: string; multiSelect?: boolean; options: { label: string }[] }[]
}

/**
 * A background task on the (fake) node that is waiting for my answer: the node says hello, a task is started on it
 * and the node posts an `ask` (问我) card. Returns the task id and the approval id of the question.
 */
export async function seedAskTask(hub: Hub, s: AskTaskSeed = {}): Promise<{ task: string; approval: number }> {
  await hub.ctl('node_hello', { steer: true })
  const { task } = await hub.ctl('task_start', { goal: s.goal ?? '跑一下演示仓库的测试', repo: FICTION.repo })
  await waitTask(hub, String(task), (t) => t.status === 'running' && !!t.session_ref)
  const qs = s.questions ?? [{ question: '失败的用例要不要先跳过？', options: [{ label: '先跳过' }, { label: '不跳过' }] }]
  const n = Math.random().toString(36).slice(2, 8)
  const r = await hub.ctl('node_permission', {
    task: task, kind: 'ask', request_id: `ask-e2e-${n}`, title: s.title ?? '它在问你', detail: { questions: qs }, options: [],
  })
  if (r.status !== 200) throw new Error(`node_permission answered ${r.status}`)
  return { task: String(task), approval: Number(r.approval_id) }
}

/** A running task with no question (for progress scenes); the node said hello first. */
export async function seedTask(hub: Hub, goal = '把示例仓库的 README 改通顺'): Promise<string> {
  await hub.ctl('node_hello', { steer: true })
  const { task } = await hub.ctl('task_start', { goal, repo: FICTION.repo })
  await waitTask(hub, String(task), (t) => t.status === 'running' && !!t.session_ref)
  return String(task)
}

async function waitTask(hub: Hub, id: string, ok: (t: Record<string, unknown>) => boolean, ms = 10_000) {
  const end = Date.now() + ms
  for (;;) {
    const t = (await hub.ctl('task', { task: id })).task as Record<string, unknown> | null
    if (t && ok(t)) return t
    if (Date.now() > end) throw new Error(`task ${id} never got there: ${JSON.stringify(t)}`)
    await new Promise((r) => setTimeout(r, 50))
  }
}

export type PlanStepSeed = { title: string; status: 'pending' | 'in_progress' | 'done' | 'failed' | 'skipped' }
export type ChatSeed = {
  /** default: the main conversation */
  lane?: string
  /** my message (comes in like a 飞书 DM from the owner); null: none */
  user?: string | null
  /** tool calls of the reply, each started and finished */
  tools?: { name: string }[]
  /** the reply's plan steps (#195) */
  plan?: PlanStepSeed[]
  /** the assistant's reply text */
  reply?: string
  /** leave the run running (plan as given, no end_run), e.g. to look at a live plan */
  open?: boolean
}

/**
 * A conversation turn: my line, then a run with tool calls, plan steps and the reply. Returns the run id. Defaults
 * give one of each on the main conversation.
 */
export async function seedChat(hub: Hub, s: ChatSeed = {}): Promise<{ run: string; lane: string }> {
  const lane = s.lane ?? FICTION.mainLane
  if (s.user !== null) await hub.ctl('say', { lane, text: s.user ?? '帮我看看演示仓库今天的改动' })
  const { run } = await hub.ctl('run', { lane })
  const plan = s.plan ?? [
    { title: '读最近的提交', status: 'done' },
    { title: '跑一遍测试', status: 'done' },
    { title: '写一句总结', status: 'in_progress' },
  ]
  if (plan.length) await hub.ctl('plan', { run, lane, steps: plan })
  for (const t of s.tools ?? [{ name: 'bash' }]) {
    const { item } = await hub.ctl('tool_start', { run, lane, name: t.name })
    await hub.ctl('tool_end', { item })
  }
  if (plan.length && !s.open) await hub.ctl('plan', { run, lane, steps: plan.map((p) => ({ ...p, status: p.status === 'in_progress' || p.status === 'pending' ? 'done' : p.status })) })
  await hub.ctl('message', { run, lane, text: s.reply ?? '今天有三处改动，测试都过了。' })
  if (!s.open) await hub.ctl('end_run', { run })
  return { run: String(run), lane }
}

/** The hub on the agy harness with a fake `agy` listing fictional models (fic-alpha / fic-beta / fic-gamma); chat on
 *  fic-alpha, light on fic-gamma at low. Returns the model ids the hub detected. */
export async function seedAgyHarness(hub: Hub): Promise<string[]> {
  const r = await hub.ctl('agy_harness')
  if (!r.available) throw new Error('the fake agy was not detected')
  return r.models as string[]
}

/**
 * Whether sending as me is authorised, as the hub's connector status reads it (a stand-in lark-cli in the harness;
 * default ready). `cli: false`: no lark-cli on the hub at all.
 */
export async function setFeishuUser(hub: Hub, ready: boolean, opts: { cli?: boolean } = {}): Promise<void> {
  await hub.ctl('feishu_user', { ready, cli: opts.cli ?? true })
}

/** A feishu channel where an approved card whose text matches `fail` (regex source) fails for good; others go out. */
export async function setFeishuFlaky(hub: Hub, fail: string): Promise<void> {
  await hub.ctl('feishu_flaky', { fail })
}

/** The outbox status behind an approval (null before it is approved). */
export async function deliveryOf(hub: Hub, approval: number): Promise<{ status: string; error: string | null } | null> {
  return ((await hub.ctl('delivery', { approval })).delivery ?? null) as { status: string; error: string | null } | null
}
