// S3 外发卡可信: a batch of approved sends gets one line 「已发 N，卡住 M」 with the reasons, and 「全部重试」
// re-queues only the approved cards that didn't go out — it approves nothing (a pending card stays pending).
// Fictional data; the fake feishu channel sends nothing anywhere.
import { test, expect } from '../harness/fixtures.ts'
import { deliveryOf, mainThreadId, seedSendCard, seedSendCards, setFeishuChannel, setFeishuFlaky } from '../harness/seed.ts'

test('E3-2 三张卡两张发送失败：一句「已发 1，卡住 2」和原因，全部重试有回执且不批准新卡', async ({ paired, hub }) => {
  await setFeishuFlaky(hub, '第 [23] 条') // cards 2 and 3 fail for good, card 1 goes out
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  const cards = await seedSendCards(hub, 3)
  await expect(paired.getByTestId('waiting-count')).toHaveText('3')
  await paired.getByTestId('toggle-approval-dock').click()

  // one card, one decision
  for (const id of cards) {
    await paired.getByTestId(`approve-${id}`).click()
    await expect.poll(async () => (await deliveryOf(hub, id))?.status).toMatch(/^(sent|failed)$/)
  }
  // a fresh card waiting for approval: 全部重试 must leave it alone
  const pending = await seedSendCard(hub, { draft: '第 4 条：这张还没批。' })

  const bar = paired.getByTestId('delivery-batch')
  await expect(bar).toHaveAttribute('data-sent', '1')
  await expect(bar).toHaveAttribute('data-stuck', '2')
  await expect(bar).toHaveAttribute('data-retryable', '2')
  await expect(paired.getByTestId('delivery-batch-line')).toHaveText('已发 1，卡住 2')
  await expect(paired.getByTestId('delivery-batch-reasons')).toContainText('飞书接口返回 500')
  await expect(paired.getByTestId('retry-stuck')).toBeVisible()

  // the channel is healthy again; 全部重试 re-queues the two stuck cards, slowly enough to see them leave
  await setFeishuChannel(hub, 'ok', 800)
  await paired.getByTestId('retry-stuck').click()
  const receipt = paired.getByTestId('retry-stuck-receipt')
  await expect(receipt).toHaveAttribute('data-ok', 'true')
  await expect(receipt).toContainText('已重新排队 2 张')

  for (const id of cards) await expect.poll(async () => (await deliveryOf(hub, id))?.status, { timeout: 10_000 }).toBe('sent')
  await expect(bar).toHaveAttribute('data-sent', '3')
  await expect(bar).toHaveAttribute('data-stuck', '0')
  // nothing was approved by 全部重试
  expect(await deliveryOf(hub, pending)).toBeNull()
  await expect(paired.getByTestId(`approval-card-${pending}`)).toHaveAttribute('data-state', 'pending')
  await expect(paired.getByTestId('waiting-count')).toHaveText('1')
})
