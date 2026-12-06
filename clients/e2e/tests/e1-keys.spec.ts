// S1 keyboard on approval cards: A approves the focused card only, R opens the reject note, J/K step; typing in a field
// never triggers a shortcut. Fictional data; the fake feishu channel sends nothing anywhere.
import type { Page } from '@playwright/test'
import { test, expect } from '../harness/fixtures.ts'
import { mainThreadId, seedAskTask, seedSendCards, setFeishuChannel } from '../harness/seed.ts'

/** Record every data-state the card with this test id shows, even if React swaps its element. */
async function recordStates(page: Page, testId: string): Promise<void> {
  await page.evaluate((id) => {
    const w = window as unknown as { __states: (string | null)[] }
    const read = () => document.querySelector(`[data-testid="${id}"]`)?.getAttribute('data-state') ?? null
    w.__states = [read()]
    new MutationObserver(() => {
      const v = read()
      if (v !== null && v !== w.__states[w.__states.length - 1]) w.__states.push(v)
    }).observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ['data-state'] })
  }, testId)
}
const states = (page: Page) => page.evaluate(() => (window as unknown as { __states: (string | null)[] }).__states)

test('E1-2 焦点在第一张卡按 A：该卡处理中→已批准，计数变 2，焦点落到下一张', async ({ paired, hub }) => {
  await setFeishuChannel(hub, 'ok', 1500) // approved cards go out (not 外发异常), slowly enough to watch
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  const { approval: ask } = await seedAskTask(hub)
  const [older, newer] = await seedSendCards(hub, 2) // newest first: newer, older, then the task's question

  await expect(paired.getByTestId('waiting-count')).toHaveText('3')
  await paired.getByTestId('toggle-approval-dock').click()
  const first = paired.getByTestId(`approval-card-${newer}`)
  await expect(first).toBeVisible()
  await expect(paired.getByTestId(`approval-keys-hint-${newer}`)).toBeVisible()

  await recordStates(paired, `approval-card-${newer}`)
  await first.focus()
  await expect(first).toBeFocused()
  await paired.keyboard.press('a')

  await expect(paired.getByTestId(`approval-card-${older}`)).toBeFocused()
  await expect(paired.getByTestId('waiting-count')).toHaveText('2')
  await expect.poll(() => states(paired)).toContain('approved')
  const seen = await states(paired)
  expect(seen[0]).toBe('pending')
  expect(seen.indexOf('busy')).toBeGreaterThan(0)
  expect(seen.indexOf('approved')).toBeGreaterThan(seen.indexOf('busy'))
  // one card, one decision: the others are untouched
  await expect(paired.getByTestId(`approval-card-${older}`)).toHaveAttribute('data-state', 'pending')
  await expect(paired.getByTestId(`approval-card-${ask}`)).toHaveAttribute('data-state', 'pending')

  // J / K step between the pending cards
  await paired.keyboard.press('j')
  await expect(paired.getByTestId(`approval-card-${ask}`)).toBeFocused()
  await paired.keyboard.press('k')
  await expect(paired.getByTestId(`approval-card-${older}`)).toBeFocused()
})

test('E1-2b 在拒绝原因里打字不会触发快捷键；R 打开、Esc 回到卡、回车确认拒绝', async ({ paired, hub }) => {
  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  const [id] = await seedSendCards(hub, 1)
  await expect(paired.getByTestId('waiting-count')).toHaveText('1')
  await paired.getByTestId('toggle-approval-dock').click()
  const card = paired.getByTestId(`approval-card-${id}`)
  await card.focus()

  await paired.keyboard.press('r')
  const note = paired.getByTestId(`approval-note-${id}`)
  await expect(note).toBeFocused()
  await paired.keyboard.type('a ar j')
  await expect(note).toHaveValue('a ar j')
  await expect(card).toHaveAttribute('data-state', 'pending')

  await paired.keyboard.press('Escape')
  await expect(note).toHaveCount(0)
  await expect(card).toBeFocused()

  await paired.keyboard.press('r')
  await expect(note).toBeFocused()
  await paired.keyboard.type('先不回')
  await paired.keyboard.press('Enter')
  await expect(paired.getByTestId('chat-pending-approval-dock')).toHaveCount(0)
})
