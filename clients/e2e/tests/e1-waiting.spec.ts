// S1 「等你」 inbox: one number at the top of the chat, every waiting thing in the list, nothing cut off. Fictional data.
import { test, expect } from '../harness/fixtures.ts'
import { mainThreadId, seedAskTask, seedSendCard, seedSendCards, setFeishuChannel } from '../harness/seed.ts'

test('E1-1 两张外发卡和一个等回答的任务：顶部显示等你 3，展开后 3 项都在', async ({ paired, hub }) => {
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  const cards = await seedSendCards(hub, 2)
  const { approval: ask } = await seedAskTask(hub)

  await expect(paired.getByTestId('waiting-count')).toHaveText('3')
  await paired.getByTestId('toggle-approval-dock').click()
  const list = paired.getByTestId('waiting-list')
  for (const id of [...cards, ask]) await expect(list.getByTestId(`approval-card-${id}`)).toBeVisible()
  await expect(list.locator('[data-testid^="approval-card-"]')).toHaveCount(3)
})

test('E1-1b 批了但没发出去的外发卡仍算在等你里（外发异常）', async ({ paired, hub }) => {
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  // the harness has no feishu channel: an approved card settles as unrouted, i.e. not out and waiting on me
  const id = await seedSendCard(hub)
  await expect(paired.getByTestId('waiting-count')).toHaveText('1')
  await paired.getByTestId('toggle-approval-dock').click()
  await paired.getByTestId(`approve-${id}`).click()

  await expect(paired.getByTestId(`delivery-banner-${id}`)).toBeVisible({ timeout: 10_000 })
  await expect(paired.getByTestId('waiting-count')).toHaveText('1')
  await expect(paired.getByTestId('waiting-summary')).toContainText('外发异常')
})

test('E1-1c 批了但发信身份未授权（等授权）的外发卡也算在等你里', async ({ paired, hub }) => {
  await setFeishuChannel(hub, 'awaiting_auth')
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  const id = await seedSendCard(hub)
  await paired.getByTestId('toggle-approval-dock').click()
  await paired.getByTestId(`approve-${id}`).click()

  await expect(paired.getByTestId(`approval-card-${id}`)).toHaveAttribute('data-state', 'approved')
  await expect(paired.getByTestId('waiting-summary')).toContainText('外发异常', { timeout: 10_000 })
  await expect(paired.getByTestId('waiting-count')).toHaveText('1')
})

test('E1-3 同时有 5 张卡：5 张都能滚动到，没有被截断', async ({ paired, hub }) => {
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  const cards = await seedSendCards(hub, 5)

  await expect(paired.getByTestId('waiting-count')).toHaveText('5')
  await paired.getByTestId('toggle-approval-dock').click()
  const list = paired.getByTestId('waiting-list')
  await expect(list.locator('[data-testid^="approval-card-"]')).toHaveCount(5)
  // the list scrolls rather than growing past the page or cutting cards off
  expect(await list.evaluate((el) => el.scrollHeight > el.clientHeight)).toBe(true)
  for (const id of cards) {
    const card = list.getByTestId(`approval-card-${id}`)
    await card.scrollIntoViewIfNeeded()
    await expect(card).toBeInViewport()
  }
})

test('E1-4 侧栏角标、对话页顶部条、办事页标签三处数字相同', async ({ paired, hub }) => {
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  await seedSendCards(hub, 2)
  await seedAskTask(hub)
  await expect(paired.getByTestId('waiting-count')).toHaveText('3')
  await expect(paired.getByTestId('nav-work-badge')).toHaveText('3')
  await paired.getByTestId('nav-work').click()
  await expect(paired.getByTestId('work-tab-count-approvals')).toHaveText('3')
  await expect(paired.getByTestId('approvals-waiting-count')).toHaveText('3')
})
