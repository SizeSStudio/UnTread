// S6 派活与进度 (PD-04, #186/#187): the main agent hands the work to a background task and stays free to talk; the
// task's end comes back into 主对话; a question from the task joins 「等你」 and an answer lets it go on. The hub's real
// Dispatcher, task_start tool and task engine run; the model is the harness's script (`main_agent`) and the node is
// the fake one. Fictional data.
import type { Page } from '@playwright/test'
import { test, expect } from '../harness/fixtures.ts'
import type { Hub } from '../harness/hub.ts'
import { mainThreadId, seedSendCard } from '../harness/seed.ts'

type TaskRow = { id: string; status: string; origin_lane: string | null; goal: string; session_ref: string | null }

async function tasks(hub: Hub): Promise<TaskRow[]> {
  return (await hub.ctl('tasks')).tasks as TaskRow[]
}

/** The one task the main agent dispatched, once the fake node has opened its session. */
async function dispatchedTask(hub: Hub): Promise<TaskRow> {
  let row: TaskRow | undefined
  await expect.poll(async () => {
    row = (await tasks(hub)).find((t) => t.origin_lane === 'console:main')
    return row?.status === 'running' && !!row.session_ref
  }, { timeout: 10_000 }).toBe(true)
  return row!
}

/** 主对话 open, the scripted main agent on, the node online. */
async function openMain(page: Page, hub: Hub): Promise<void> {
  await hub.ctl('main_agent')
  await hub.ctl('node_hello', { steer: true })
  await page.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
}

async function say(page: Page, text: string): Promise<void> {
  const ta = page.getByTestId('chat-composer')
  await ta.fill(text)
  await page.getByTestId('chat-send').click()
  await expect(ta).toHaveValue('')
}

const assistantMessages = (page: Page) => page.getByTestId('chat-virtual-list').locator('[data-testid^="msg-assistant-"]')

/** 主对话发一句派活 → 后台任务跑起来；returns its id. */
async function dispatch(page: Page, hub: Hub): Promise<string> {
  await openMain(page, hub)
  await say(page, '帮我跑一下演示仓库的测试')
  const t = await dispatchedTask(hub)
  expect(t.goal).toContain('演示仓库的测试')
  return t.id
}

test('E6-1 主对话派活：侧栏后台任务出现运行中一行，输入框立刻能发下一条', async ({ paired, hub }) => {
  const id = await dispatch(paired, hub)

  const row = paired.getByTestId(`sidebar-task-row-${id}`)
  await expect(row).toBeVisible()
  await expect(row).toHaveAttribute('data-task-stage', 'running')
  // the main agent said so and its turn is over: nothing holds the conversation while the task runs
  await expect(assistantMessages(paired)).toHaveCount(1)
  await expect(paired.getByTestId('stop-run')).toHaveCount(0)

  await say(paired, '顺便问一下，周五的会是几点？')
  await expect(assistantMessages(paired)).toHaveCount(2)
  await expect(assistantMessages(paired).last()).toContainText('周五的会是几点')
  await expect(row).toHaveAttribute('data-task-stage', 'running')
})

test('E6-2 假节点报完成：主对话出现回报，任务行变已完成', async ({ paired, hub }) => {
  const id = await dispatch(paired, hub)
  await expect(paired.getByTestId(`sidebar-task-row-${id}`)).toHaveAttribute('data-task-stage', 'running')
  await expect(assistantMessages(paired)).toHaveCount(1)

  await hub.ctl('node_events', { task: id, events: [
    { k: 'message', item: 'm_e6_done', text: '演示仓库 42 个用例全部通过。' },
    { k: 'turn_end', stop: 'done' },
  ] })

  // the engine wakes 主对话 with the result; the main agent reports it there
  await expect(assistantMessages(paired)).toHaveCount(2, { timeout: 10_000 })
  await expect(assistantMessages(paired).last()).toContainText('42 个用例全部通过')
  // the engine's instruction to the main agent is not drawn as something I said: my one line is the only bubble
  await expect(paired.getByTestId('chat-virtual-list').locator('[data-testid^="msg-user-"]')).toHaveCount(1)
  // finished rows fold under 已完成, with the unread light until I open it
  await paired.getByTestId('toggle-completed-tasks').click()
  await expect(paired.getByTestId(`sidebar-task-row-${id}`)).toHaveAttribute('data-task-stage', 'done')
  await expect(paired.getByTestId(`task-status-${id}`)).toHaveAttribute('data-status', 'unread')
})

test('E6-3 假节点提问：等你计数加 1，在卡上作答后任务继续', async ({ paired, hub }) => {
  await seedSendCard(hub) // something already waiting, so the question shows as +1
  const id = await dispatch(paired, hub)
  await expect(paired.getByTestId('waiting-count')).toHaveText('1')
  await expect(paired.getByTestId('nav-work-badge')).toHaveText('1')

  const r = await hub.ctl('node_permission', {
    task: id, kind: 'ask', request_id: 'ask-e6-1', title: '它在问你',
    detail: { questions: [{ question: '失败的用例要不要先跳过？', options: [{ label: '先跳过' }, { label: '不跳过' }] }] }, options: [],
  })
  expect(r.status).toBe(200)
  const ask = Number(r.approval_id)

  await expect(paired.getByTestId('waiting-count')).toHaveText('2')
  await expect(paired.getByTestId('nav-work-badge')).toHaveText('2')
  const row = paired.getByTestId(`sidebar-task-row-${id}`)
  await expect(row).toHaveAttribute('data-task-stage', 'waiting_you')

  await paired.getByTestId('toggle-approval-dock').click()
  const card = paired.getByTestId('waiting-list').getByTestId(`approval-card-${ask}`)
  await expect(card).toBeVisible()
  // the option buttons have no test id yet (ApprovalCard belongs to another stream this week); the label is our own
  // fixture's, not UI copy
  await card.getByRole('button', { name: '先跳过' }).click()
  await paired.getByTestId(`approve-${ask}`).click()

  // answered: off the list, the answer went down to the node, the task goes on
  await expect(paired.getByTestId('waiting-count')).toHaveText('1')
  await expect(paired.getByTestId('nav-work-badge')).toHaveText('1')
  await expect(row).toHaveAttribute('data-task-stage', 'running')
  await expect.poll(async () => {
    const got = (await hub.ctl('node_sent', { re: '^POST /node/v1/permissions/' })).got as { body: unknown }[]
    return JSON.stringify(got.map((g) => g.body))
  }).toContain('先跳过')

  await hub.ctl('node_events', { task: id, events: [
    { k: 'message', item: 'm_e6_ask', text: '跳过 2 个不稳定用例后其余全部通过。' },
    { k: 'turn_end', stop: 'done' },
  ] })
  await expect(assistantMessages(paired).last()).toContainText('其余全部通过', { timeout: 10_000 })
})

test('E6-3b 从侧栏任务行直入主画布：等你点头一栏直达那张卡，作答后任务继续', async ({ paired, hub }) => {
  const id = await dispatch(paired, hub)
  const r = await hub.ctl('node_permission', {
    task: id, kind: 'ask', request_id: 'ask-e6-2', title: '它在问你',
    detail: { questions: [{ question: '要不要顺便更新快照？', options: [{ label: '更新' }, { label: '不更新' }] }] }, options: [],
  })
  const ask = Number(r.approval_id)
  const row = paired.getByTestId(`sidebar-task-row-${id}`)
  await expect(row).toHaveAttribute('data-task-stage', 'waiting_you')

  await row.click()
  await expect(paired.getByTestId('task-canvas-header')).toBeVisible()
  await expect(paired.getByTestId('task-waiting-approval')).toBeVisible()
  await paired.getByTestId('task-waiting-approval-open').click()
  const card = paired.getByTestId(`approval-card-${ask}`)
  await expect(card).toBeVisible()
  await card.getByRole('button', { name: '更新', exact: true }).click()
  await card.getByTestId(`approve-${ask}`).click()

  await expect(row).toHaveAttribute('data-task-stage', 'running')
  await expect(paired.getByTestId('waiting-count')).toHaveCount(0)
})
