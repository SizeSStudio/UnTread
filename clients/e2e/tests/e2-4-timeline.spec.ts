// E2-4 时间线构图 (plan §6 S2). Two parts:
//  - E2-4a (runs everywhere): the rhythm that made the old dialog look off, as numbers. My bubble no longer
//    carries an invisible line of actions under it, so the gap to the reply is small and even; a code block has
//    no empty last line; the hover actions sit beside the bubble, not under it.
//  - E2-4 (macOS only, skipped on CI): the conversation column against the reviewed baseline images in
//    e2e/tests/e2-4-timeline.spec.ts-snapshots/. Fonts differ between macOS and the Linux runners, so CI checks
//    the structure above instead. After an intended visual change: npm run e2e:test -- tests/e2-4-timeline.spec.ts
//    --update-snapshots, look at the new images, commit them with the change.
import type { Page } from '@playwright/test'
import { test, expect } from '../harness/fixtures.ts'
import { mainThreadId, seedChat } from '../harness/seed.ts'
import type { Hub } from '../harness/hub.ts'

const REPLY = `今天演示仓库有 **三处改动**，测试都过了：

1. \`hub/src/outbox.ts\`：未授权时留置等授权
2. 卡片文案改成“已发 1，卡住 2”
3. 修了一个时间格式的小问题

## 下一步

- 等你确认要不要把第 2 条发到演示项目群
- 周五前给林演示最终版

\`\`\`ts
const n = cards.filter((c) => c.state === 'stuck').length
\`\`\`
`

async function seedConversation(page: Page, hub: Hub) {
  await page.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  await seedChat(hub, { user: '早，帮我看看演示仓库今天的改动，有没有要我处理的', tools: [{ name: 'bash' }, { name: 'read_file' }, { name: 'grep' }], reply: REPLY })
  // the first turn on screen before the second is said, or under load the second message can land above it
  await expect(page.locator('[data-testid^="msg-assistant-"]')).toHaveCount(1)
  await seedChat(hub, { user: '第 2 条先别发，等我和林演示对一下。另外把周五的事记一下', plan: [], tools: [{ name: 'todo_write' }], reply: '好的，第 2 条先压着。周五给林演示最终版已经记进待办。' })
  await expect.poll(() => page.evaluate(() => [...document.querySelectorAll('[data-testid="user-bubble"], [data-testid="assistant-body"]')]
    .map((el) => (el.getAttribute('data-testid') === 'user-bubble' ? 'u' : 'a')).join(''))).toBe('uaua')
}

const rect = (page: Page, sel: string, i = -1) =>
  page.locator(sel).nth(i).evaluate((el) => { const r = el.getBoundingClientRect(); return { top: r.top, bottom: r.bottom, left: r.left, right: r.right, height: r.height } })

/** The timeline eases to the bottom (stick-to-bottom) and, depending on timing, rests within a pixel of it. Measuring
 *  or shooting while it moves gives numbers and pixels that change run to run, so wait for it to settle, pin it to
 *  the exact bottom and check it stays there. */
async function settleAtBottom(page: Page) {
  const scroller = page.getByTestId('chat-timeline-scroll').first()
  await expect.poll(() => scroller.evaluate(async (el) => {
    const p0 = el.scrollTop
    for (let i = 0; i < 5; i++) await new Promise(requestAnimationFrame)
    if (p0 !== el.scrollTop || el.scrollHeight - el.scrollTop - el.clientHeight >= 2) return false
    el.scrollTop = el.scrollHeight
    for (let i = 0; i < 3; i++) await new Promise(requestAnimationFrame)
    return el.scrollTop === el.scrollHeight - el.clientHeight
  }), { timeout: 10_000 }).toBe(true)
}

/** rects of the last match of each selector, read in one go so nothing moves between them */
const rects = (page: Page, sels: string[]) => page.evaluate((sels) => sels.map((s) => {
  const all = document.querySelectorAll(s), r = all[all.length - 1]!.getBoundingClientRect()
  return { top: r.top, bottom: r.bottom, left: r.left, right: r.right }
}), sels)

test('E2-4a my bubble sits close to the reply, code blocks have no empty last line, actions sit beside the bubble', async ({ paired, hub }) => {
  await seedConversation(paired, hub)
  await paired.mouse.move(0, 0)
  await settleAtBottom(paired)
  const [bubble, worklog] = await rects(paired, ['[data-testid="user-bubble"]', '[data-testid="worklog-toggle"]'])
  // bubble → the reply's first line (its work log): one small step, not a hidden 24px row plus margins
  const gap = worklog.top - bubble.bottom
  expect(gap).toBeGreaterThanOrEqual(8)
  expect(gap).toBeLessThanOrEqual(32)

  // the code block draws one line for one line of code (it used to draw a trailing empty line)
  const lines = await paired.locator('[data-testid="assistant-body"]').first().evaluate((el) => {
    const mono = [...el.querySelectorAll('div')].filter((d) => getComputedStyle(d).whiteSpace === 'pre')
    return mono.map((d) => d.textContent ?? '')
  })
  expect(lines.length).toBe(1)
  expect(lines[0]).toContain('cards.filter')

  // hover actions: hidden until hover, then left of the bubble on its last line, not below it
  const actions = paired.getByTestId('user-msg-actions').last()
  await expect(actions).toHaveCSS('opacity', '0')
  await paired.getByTestId('user-bubble').last().hover()
  await expect(actions).toHaveCSS('opacity', '1')
  const [b, a] = await rects(paired, ['[data-testid="user-bubble"]', '[data-testid="user-msg-actions"]'])
  expect(a.right).toBeLessThanOrEqual(b.left)
  expect(a.bottom).toBeLessThanOrEqual(b.bottom + 0.5)
  expect(a.top).toBeGreaterThanOrEqual(b.top - 0.5)
})

for (const [w, h] of [[1280, 800], [820, 800]] as const) {
  test(`E2-4 conversation column at ${w}×${h} matches the reviewed baseline`, async ({ paired, hub }) => {
    test.skip(!!process.env.CI || process.platform !== 'darwin', 'screenshot baselines are macOS-only; CI runs E2-4a')
    await paired.setViewportSize({ width: w, height: h })
    await seedConversation(paired, hub)
    await paired.getByTestId('chat-composer').fill('再帮我看一下')
    await paired.mouse.move(0, 0)
    await settleAtBottom(paired)
    const t = await rect(paired, '[data-testid="chat-timeline-scroll"]', 0)
    const c = await rect(paired, '[data-testid="composer-box"]', 0)
    await expect(paired).toHaveScreenshot(`e2-4-${w}.png`, {
      clip: { x: t.left, y: t.top, width: t.right - t.left, height: c.bottom - t.top + 16 },
      // durations and times differ run to run
      mask: [paired.getByTestId('worklog-elapsed')],
      maxDiffPixelRatio: 0.01,
    })
  })
}
