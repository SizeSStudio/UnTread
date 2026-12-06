// S3 外发卡可信: sending as me without the personal identity. Before approving, the card says so and links to
// 设置 › 外部连接; once approved it waits for authorisation (等授权), never shown as a failure. One card, one decision.
// Fictional data; the fake feishu channel and the stand-in lark-cli send nothing anywhere.
import { test, expect } from '../harness/fixtures.ts'
import { deliveryOf, mainThreadId, seedSendCard, setFeishuChannel, setFeishuUser } from '../harness/seed.ts'

test('E3-1 个人身份未授权：卡上写明并给去授权入口，批准后显示等授权而不是失败', async ({ paired, hub }) => {
  await setFeishuUser(hub, false)
  await setFeishuChannel(hub, 'awaiting_auth') // what the hub's feishu plugin does when sending as me isn't authorised
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  const id = await seedSendCard(hub)

  await expect(paired.getByTestId('waiting-count')).toHaveText('1')
  await paired.getByTestId('toggle-approval-dock').click()
  const cond = paired.getByTestId(`send-condition-${id}`)
  await expect(cond).toHaveAttribute('data-block', 'user_auth_missing')
  await expect(paired.getByTestId(`send-condition-text-${id}`)).toContainText('飞书个人身份未授权')
  await expect(paired.getByTestId(`send-condition-fix-${id}`)).toBeVisible()
  await expect(paired.getByTestId(`approve-note-${id}`)).toContainText('授权后自动发送')

  await paired.getByTestId(`approve-${id}`).click()
  const card = paired.getByTestId(`approval-card-${id}`)
  await expect(card).toHaveAttribute('data-delivery', 'awaiting_auth')
  await expect(card).toHaveAttribute('data-state', 'approved')
  await expect(paired.getByTestId(`delivery-banner-${id}`)).toHaveAttribute('data-delivery', 'awaiting_auth')
  await expect(paired.getByTestId(`delivery-await-auth-${id}`)).toContainText('等授权，授权后自动发出')
  expect((await deliveryOf(hub, id))?.status).toBe('awaiting_auth')
  // still waiting on me, and the pre-approval line is gone (it is approved now)
  await expect(paired.getByTestId('waiting-count')).toHaveText('1')
  await expect(cond).toHaveCount(0)

  // 去授权 opens 设置 › 外部连接
  await paired.getByTestId(`delivery-fix-${id}`).click()
  await expect(paired.getByTestId('configure-feishu-btn')).toBeVisible()
})

test('E3-1b 发送条件跟着授权走：没装 lark-cli 时说明原因，授权恢复后提示消失', async ({ paired, hub }) => {
  await setFeishuUser(hub, false, { cli: false })
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  const id = await seedSendCard(hub)
  const bot = await seedSendCard(hub, { as_identity: 'bot', draft: '机器人身份发的这条不看个人授权。' })
  await paired.getByTestId('toggle-approval-dock').click()

  const cond = paired.getByTestId(`send-condition-${id}`)
  await expect(cond).toHaveAttribute('data-block', 'lark_cli_missing')
  await expect(paired.getByTestId(`approval-card-${bot}`)).toBeVisible()
  await expect(paired.getByTestId(`send-condition-${bot}`)).toHaveCount(0)

  // authorised now: coming back to the window reads the status again and the line goes away
  await setFeishuUser(hub, true)
  await expect
    .poll(async () => {
      await paired.evaluate(() => window.dispatchEvent(new Event('focus')))
      return cond.count()
    }, { timeout: 15_000 })
    .toBe(0)
  await expect(paired.getByTestId(`approve-note-${id}`)).toHaveCount(0)
  await expect(paired.getByTestId(`approval-card-${id}`)).toHaveAttribute('data-state', 'pending')
})
