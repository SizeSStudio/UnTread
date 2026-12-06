// E0-1 冒烟 (plan §6 S0): open the page → pair with the harness's code → the sidebar shows 主对话 and the
// connection is live. Elements are found by data-testid only.
import { test, expect } from '../harness/fixtures.ts'
import { mainThreadId, seedAskTask, seedChat, seedSendCard } from '../harness/seed.ts'

test('E0-1 pair through the welcome screen; the sidebar shows 主对话 and the connection is live', async ({ app, hub, main }) => {
  await expect(app.getByTestId('pair-code-input')).toBeVisible()
  await expect(app.getByTestId('pair-submit')).toBeVisible()

  const link = await hub.invite()
  await app.getByTestId('pair-code-input').fill(link)
  await app.getByTestId('pair-submit').click()

  await expect(app.getByTestId('conn-status-pill')).toHaveAttribute('data-conn', 'live', { timeout: 20_000 })
  const main_ = await mainThreadId(hub)
  await expect(app.getByTestId('sidebar-core-section').getByTestId(`thread-row-${main_}`)).toBeVisible()

  // the hub has this device, the code was used once, and the page kept only the pairing (no secret)
  const st = await hub.state()
  expect(st.invites_used).toBe(1)
  expect(st.devices).toHaveLength(1)
  expect(Object.keys(main.pairing ?? {}).sort()).toEqual(['device_id', 'hub_pk', 'relay', 'role'])
})

test('E0-1b a reload reconnects with the stored pairing; seeded turns, cards and tasks reach the page', async ({ paired, hub }) => {
  await paired.reload()
  await expect(paired.getByTestId('conn-status-pill')).toHaveAttribute('data-conn', 'live', { timeout: 20_000 })
  expect((await hub.state()).invites_used).toBe(1)

  // the seeding helpers other streams build on: a turn with plan steps, a tool call and a reply on 主对话
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  await seedChat(hub)
  await expect(paired.locator('[data-testid^="msg-user-"]')).toHaveCount(1)
  await expect(paired.locator('[data-testid^="msg-assistant-"]')).toHaveCount(1)
  // folded by default: the plan's header (步骤 3/3) and the work log (已处理 1 步)
  await expect(paired.getByTestId('task-steps-toggle').first()).toBeVisible()
  await expect(paired.getByTestId('worklog-toggle').first()).toBeVisible()

  // a send card and a task asking me something: both pending on the page
  const card = await seedSendCard(hub)
  const { approval } = await seedAskTask(hub)
  await expect(paired.getByTestId('chat-pending-approval-dock')).toBeVisible()
  expect(approval).toBeGreaterThan(card)
})
