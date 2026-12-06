// E5-1 / E5-2 (plan §6 S5): 设置 › 模型与档位 opens on one table, a row per tier with the model and thought level it
// runs on, editable in place; a change saves by itself and the chat composer's tier switcher follows it.
import { test, expect } from '../harness/fixtures.ts'
import { mainThreadId, seedAgyHarness } from '../harness/seed.ts'

const TIERS = ['chat', 'work', 'light', 'expert', 'bulk'] as const

test('E5-1 模型与档位 opens on the tier table: one row per tier with its model and thought level', async ({ paired, hub }) => {
  await seedAgyHarness(hub)
  await paired.keyboard.press('ControlOrMeta+Comma')
  await paired.getByTestId('settings-pane-models').click()

  const table = paired.getByTestId('tier-table')
  await expect(table).toBeInViewport()
  for (const t of TIERS) {
    await expect(paired.getByTestId(`tier-row-${t}`)).toBeVisible()
    await expect(paired.getByTestId(`tier-engine-${t}`)).toContainText('agy')
  }
  // chat: fic-alpha at the default (high); light: fic-gamma at low; bulk follows light; expert follows chat
  await expect(paired.getByTestId('tier-row-chat')).toHaveAttribute('data-model', 'fic-alpha')
  await expect(paired.getByTestId('tier-row-chat')).toHaveAttribute('data-thought', 'high')
  await expect(paired.getByTestId('tier-model-select-chat')).toHaveValue('fic-alpha')
  await expect(paired.getByTestId('tier-row-light')).toHaveAttribute('data-model', 'fic-gamma')
  await expect(paired.getByTestId('tier-row-light')).toHaveAttribute('data-thought', 'low')
  await expect(paired.getByTestId('tier-row-bulk')).toHaveAttribute('data-model', 'fic-gamma')
  await expect(paired.getByTestId('tier-row-expert')).toHaveAttribute('data-model', 'fic-alpha')
  // the detected catalog fills the choices
  await expect(paired.getByTestId('tier-model-select-work').locator('option[value="fic-beta"]')).toHaveCount(1)
  await expect(paired.getByTestId('tier-row-light').getByTestId('tier-thought-select-light')).toHaveValue('low')
})

test('E5-2 switching chat to another model saves in place and the composer tier switcher shows it', async ({ paired, hub }) => {
  await seedAgyHarness(hub)
  await paired.keyboard.press('ControlOrMeta+Comma')
  await paired.getByTestId('settings-pane-models').click()
  await expect(paired.getByTestId('tier-row-chat')).toHaveAttribute('data-model', 'fic-alpha')

  // the third click: pick the model; no separate save
  await paired.getByTestId('tier-model-select-chat').selectOption('fic-beta')
  await expect(paired.getByTestId('tier-row-chat')).toHaveAttribute('data-model', 'fic-beta')
  await expect(paired.getByTestId('save-harness-btn')).toHaveCount(0)

  // reload the pane from the hub: the change is saved, not just drawn
  await paired.getByTestId('settings-pane-status').click()
  await paired.getByTestId('settings-pane-models').click()
  await expect(paired.getByTestId('tier-model-select-chat')).toHaveValue('fic-beta')

  await paired.getByTestId(`thread-row-${await mainThreadId(hub)}`).click()
  await expect(paired.getByTestId('tier-switcher-trigger')).toContainText('fic-beta')
})
