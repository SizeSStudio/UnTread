// E2-3 中文输入法 (plan §6 S2): pressing Enter while an IME composition is open confirms the candidate and does
// not send; after the composition ends, Enter sends once. Uses Chromium's own IME path (CDP Input.imeSetComposition)
// so the keydown carries isComposing like a real 拼音 input; the unit test for the predicate is shared/test.
import { test, expect } from '../harness/fixtures.ts'

test('E2-3 Enter during IME composition does not send; Enter after it does, once', async ({ paired, hub }) => {
  const ta = paired.getByTestId('chat-composer')
  await ta.click()
  const cdp = await paired.context().newCDPSession(paired)
  const inputsBefore = await paired.locator('[data-testid^="msg-user-"]').count()

  // 拼音 "zhoubao" being composed, then Enter (which the IME uses to commit the latin text)
  await cdp.send('Input.imeSetComposition', { text: 'zhoubao', selectionStart: 7, selectionEnd: 7 })
  await expect.poll(() => ta.inputValue()).toBe('zhoubao')
  await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 })
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 })
  // the candidate is chosen: composition commits 周报
  await cdp.send('Input.insertText', { text: '周报' })
  await expect.poll(() => ta.inputValue()).toBe('周报')

  // nothing went out: no new message, the draft is still there
  await paired.waitForTimeout(300) // a send would be immediate (optimistic row); give it a frame to show up
  await expect(paired.locator('[data-testid^="msg-user-"]')).toHaveCount(inputsBefore)
  await expect(ta).toHaveValue('周报')

  // composition over: a plain Enter sends exactly once
  await paired.keyboard.press('Enter')
  await expect(paired.locator('[data-testid^="msg-user-"]')).toHaveCount(inputsBefore + 1)
  await expect(ta).toHaveValue('')
  void hub
})
