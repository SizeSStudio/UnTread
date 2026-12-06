// E2-2 输入框 (plan §6 S2): three lines make the composer taller and the send button stays whole and inside the
// box; a long draft stops growing and scrolls inside; at the 820px minimum window the toolbar stays on one line
// without overflow, with the stop and send buttons both full size while a reply is running.
import type { Locator, Page } from '@playwright/test'
import { test, expect } from '../harness/fixtures.ts'
import { mainThreadId, seedChat } from '../harness/seed.ts'

const box = async (l: Locator) => {
  const b = await l.boundingBox()
  if (!b) throw new Error('not laid out')
  return b
}
const inside = (inner: { x: number; y: number; width: number; height: number }, outer: typeof inner) =>
  inner.x >= outer.x - 0.5 && inner.y >= outer.y - 0.5 &&
  inner.x + inner.width <= outer.x + outer.width + 0.5 && inner.y + inner.height <= outer.y + outer.height + 0.5

async function typeLines(page: Page, lines: string[]) {
  const ta = page.getByTestId('chat-composer')
  await ta.click()
  for (const [i, l] of lines.entries()) {
    if (i > 0) await page.keyboard.press('Shift+Enter')
    await page.keyboard.type(l)
  }
}

async function toolbarFits(page: Page) {
  const bar = page.getByTestId('composer-toolbar')
  const m = await bar.evaluate((el) => ({ sw: el.scrollWidth, cw: el.clientWidth, h: el.getBoundingClientRect().height }))
  expect(m.sw, 'toolbar overflows').toBeLessThanOrEqual(m.cw + 1)
  // one row: the 32px buttons, not two stacked rows
  expect(m.h).toBeLessThan(48)
  const composer = await box(page.getByTestId('composer-box'))
  for (const id of ['chat-send', 'composer-attach', 'thinking-toggle', 'tier-switcher-trigger']) {
    expect(inside(await box(page.getByTestId(id)), composer), `${id} inside the composer`).toBe(true)
  }
}

test('E2-2 three lines grow the composer; the send button stays whole and inside', async ({ paired }) => {
  const ta = paired.getByTestId('chat-composer')
  const h0 = (await box(ta)).height
  await typeLines(paired, ['第一行：周五前给林演示最终版', '第二行：先别发演示项目群', '第三行：记进待办'])
  await expect.poll(async () => (await box(ta)).height).toBeGreaterThan(h0 * 2)
  const send = await box(paired.getByTestId('chat-send'))
  expect(send.width).toBeGreaterThanOrEqual(32)
  expect(send.height).toBeGreaterThanOrEqual(32)
  // the send button sits below the text, not on top of it
  expect(send.y).toBeGreaterThanOrEqual((await box(ta)).y + (await box(ta)).height - 0.5)
  await expect(paired.getByTestId('chat-send')).toBeEnabled()
  await toolbarFits(paired)

  // a long draft caps out (40% of the window at most) and scrolls inside instead of pushing the box off screen
  await typeLines(paired, Array.from({ length: 30 }, (_, i) => `第 ${i + 4} 行`))
  const capped = await box(ta)
  expect(capped.height).toBeLessThanOrEqual(800 * 0.4 + 1)
  expect(await ta.evaluate((el) => el.scrollHeight > el.clientHeight)).toBe(true)
  expect(inside(await box(paired.getByTestId('chat-send')), { x: 0, y: 0, width: 1280, height: 800 })).toBe(true)
})

test('E2-2b at 820px wide the toolbar stays on one line; stop and send are both full size during a reply', async ({ paired, hub }) => {
  await paired.setViewportSize({ width: 820, height: 800 })
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  await seedChat(hub, { open: true, reply: '正在看演示仓库……' })
  await expect(paired.getByTestId('stop-run')).toBeVisible()
  await typeLines(paired, ['排队的一句', '第二行'])
  await expect(paired.getByTestId('chat-send')).toBeVisible()
  await toolbarFits(paired)
  for (const id of ['stop-run', 'chat-send']) {
    const b = await box(paired.getByTestId(id))
    expect(b.width, `${id} squeezed`).toBeGreaterThanOrEqual(32)
    expect(b.height).toBeGreaterThanOrEqual(32)
  }
  // the last message is not hidden under the taller composer
  const last = paired.locator('[data-testid^="msg-assistant-"]').last()
  await expect(last).toBeVisible()
  expect((await box(last)).y + (await box(last)).height).toBeLessThanOrEqual((await box(paired.getByTestId('composer-box'))).y)
})
