// E5-3 (plan §6 S5): the settings search finds a single config field by its name or YAML key, even when no pane title
// or keyword matches, and picking it opens 高级配置 on that field: the right file, 高级字段 on if needed, the groups
// on the way open, the field scrolled into view and marked. Inside a section nesting stops at two levels: a group in a
// group has no header of its own and its fields read 「组 · 字段」.
import { test, expect } from '../harness/fixtures.ts'

test('E5-3 search by field name lands on the field; nesting stops at two levels', async ({ paired }) => {
  await paired.keyboard.press('ControlOrMeta+Comma')
  const search = paired.getByTestId('settings-search')

  // 「缓存读」 is a field label only: no pane matches it, the five tiers' price fields do
  await search.fill('缓存读')
  await expect(paired.locator('[data-testid^="settings-pane-"]')).toHaveCount(0)
  const hits = paired.getByTestId('settings-field-hits')
  await expect(hits.locator('[data-testid^="settings-field-hit-models.yaml:tiers."]')).toHaveCount(5)

  // the YAML key works too; the place line says where the field sits
  await search.fill('max_tokens')
  const hit = paired.getByTestId('settings-field-hit-models.yaml:tiers.work.max_tokens')
  await expect(hit).toContainText('单次输出上限')
  await expect(hit).toContainText('档位 › 执行')
  await expect(hit).toHaveAttribute('title', '模型与 Harness › 四档模型 › 档位 › 执行 › 单次输出上限')
  await hit.click()

  await expect(paired.getByTestId('config-file-models.yaml')).toHaveAttribute('aria-selected', 'true')
  // max_tokens is an advanced field: the switch turned itself on
  await expect(paired.getByTestId('config-advanced-switch')).toHaveAttribute('aria-checked', 'true')
  await expect(paired.getByTestId('ff-group-toggle-tiers.work')).toHaveAttribute('aria-expanded', 'true')
  const field = paired.getByTestId('ff-field-tiers.work.max_tokens')
  await expect(field).toBeInViewport()
  await expect(field).toHaveAttribute('data-search-hit', '')

  // two levels: section › 执行 (group). 价格 inside 执行, and 价格 inside 备用模型, join the rows with their names in front
  const price = paired.getByTestId('ff-field-tiers.work.price')
  await expect(price).toHaveAttribute('data-flattened', '')
  await expect(paired.getByTestId('ff-field-tiers.work.price.in')).toContainText('价格 · 输入')
  await expect(paired.getByTestId('ff-field-tiers.work.fallback')).toHaveAttribute('data-flattened', '')
  await expect(paired.getByTestId('ff-field-tiers.work.fallback.price.in')).toContainText('备用模型 · 价格 · 输入')
  // no group toggle below the tier level
  await expect(paired.locator('[data-testid^="ff-group-toggle-tiers.work."]')).toHaveCount(0)
})
