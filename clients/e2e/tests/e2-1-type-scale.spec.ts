// E2-1 字号 (plan §6 S2): on a fictional conversation with my message, a reply, a tool-call group and plan steps,
// every visible text node in the conversation area and the composer is at least 12px, and conversation text (my
// message, the reply's prose) at least 15px. The 字号 preference still moves the whole scale.
import type { Page } from '@playwright/test'
import { test, expect } from '../harness/fixtures.ts'
import { mainThreadId, seedChat } from '../harness/seed.ts'

const REPLY = `今天演示仓库有 **三处改动**，测试都过了：

1. \`hub/src/outbox.ts\`：未授权时留置等授权
2. 卡片文案改成“已发 1，卡住 2”

## 下一步

- 周五前给林演示最终版

\`\`\`ts
const n = cards.length
\`\`\`
`

type Census = { small: { px: number; text: string }[]; bodySmall: { px: number; text: string }[]; bodyPx: number[]; nodes: number }

/** Computed font size of every visible text node under the given test ids; `body` ids also get the 15px floor. */
async function census(page: Page, roots: string[], body: string[]): Promise<Census> {
  return page.evaluate(({ roots, body }) => {
    const out: Census = { small: [], bodySmall: [], bodyPx: [], nodes: 0 }
    const bodyEls = body.flatMap((id) => [...document.querySelectorAll(`[data-testid="${id}"]`)])
    for (const id of roots) {
      for (const root of document.querySelectorAll(`[data-testid="${id}"]`)) {
        const w = document.createTreeWalker(root, NodeFilter.SHOW_TEXT)
        for (let n = w.nextNode(); n; n = w.nextNode()) {
          const text = (n.textContent ?? '').trim()
          const el = n.parentElement
          if (!text || !el) continue
          const cs = getComputedStyle(el)
          if (cs.visibility === 'hidden' || cs.display === 'none' || el.getClientRects().length === 0) continue
          const px = parseFloat(cs.fontSize)
          out.nodes++
          if (px < 12) out.small.push({ px, text: text.slice(0, 30) })
          // conversation prose: code (monospace) and controls inside a message (a code block's 复制) keep their own steps
          if (bodyEls.some((b) => b.contains(el)) && !/mono/i.test(cs.fontFamily) && !el.closest('button')) {
            out.bodyPx.push(px)
            if (px < 15) out.bodySmall.push({ px, text: text.slice(0, 30) })
          }
        }
      }
    }
    return out
  }, { roots, body })
}

async function seedScene(page: Page, hub: Parameters<typeof seedChat>[0]) {
  await page.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  await seedChat(hub, { user: '帮我看看演示仓库今天的改动', tools: [{ name: 'bash' }, { name: 'read_file' }], reply: REPLY })
  await expect(page.locator('[data-testid^="msg-assistant-"]')).toHaveCount(1)
  // unfold the plan, the work log and one tool call so their inner text is measured too
  await page.getByTestId('task-steps-toggle').first().click()
  await page.getByTestId('worklog-toggle').first().click()
  await page.locator('[data-testid^="tool-row-"]').first().click()
  await expect(page.getByTestId('task-steps-list').first()).toBeVisible()
  await page.getByTestId('chat-composer').fill('第二行\n第三行')
}

const ROOTS = ['chat-timeline-scroll', 'composer-box']
const BODY = ['user-bubble', 'assistant-body', 'chat-composer']

test('E2-1 no text in the conversation or composer under 12px; conversation text at least 15px', async ({ paired, hub }) => {
  await seedScene(paired, hub)
  const c = await census(paired, ROOTS, BODY)
  expect(c.nodes).toBeGreaterThan(20)
  expect(c.small, 'text under 12px').toEqual([])
  expect(c.bodySmall, 'conversation text under 15px').toEqual([])
  // the composer's text (a textarea has no text nodes) sits on the same step as the messages
  const composerPx = await paired.getByTestId('chat-composer').evaluate((el) => parseFloat(getComputedStyle(el).fontSize))
  expect(composerPx).toBeGreaterThanOrEqual(15)
  expect(new Set(c.bodyPx).size, 'one size for conversation prose (headings aside)').toBeLessThanOrEqual(4)
})

for (const [pref, chat, floor] of [['compact', 15, 12], ['default', 16, 12], ['comfortable', 17.5, 14]] as const) {
  test(`E2-1b 字号 ${pref}: messages ${chat}px, nothing under ${floor}px`, async ({ paired, hub }) => {
    await paired.evaluate((p) => localStorage.setItem('ut.prefs.v1', JSON.stringify({ fontSize: p, density: 'comfortable', sendKey: 'enter' })), pref)
    await paired.reload()
    await expect(paired.getByTestId('conn-status-pill')).toHaveAttribute('data-conn', 'live', { timeout: 20_000 })
    await seedScene(paired, hub)
    const c = await census(paired, ROOTS, BODY)
    expect(c.small.filter((s) => s.px < floor)).toEqual([])
    const bubble = await paired.getByTestId('user-bubble').first().evaluate((el) => parseFloat(getComputedStyle(el).fontSize))
    expect(bubble).toBe(chat)
  })
}
