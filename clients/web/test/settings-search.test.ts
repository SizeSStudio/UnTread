// Settings search over field names and the two-level nesting cap of the config form (plan §6 S5).
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import type { FormField, FormSpec } from '../../../protocol/api/config-form.ts'
import { flattensGroup, withLabelPrefix } from '../src/lib/form-renderer.ts'
import { fieldPlace, fieldPlaceShort, indexFormFields, matchFields } from '../src/lib/settings-search.ts'

const num = (key: string, label: string, o: Partial<FormField> = {}): FormField => ({ key, type: 'number', label, ...o })

// Shaped like models.yaml: tiers › tier › price, and tier › fallback › price (four levels of groups).
const SPEC: FormSpec = {
  file: 'models.yaml',
  title: '模型',
  summary: '',
  sections: [
    {
      title: '档位',
      fields: [
        {
          key: 'tiers', type: 'group', label: '档位', fields: [
            {
              key: 'chat', type: 'group', label: '主对话', fields: [
                { key: 'model', type: 'text', label: '模型' },
                { key: 'price', type: 'group', label: '价格', fields: [num('in', '输入'), num('out', '输出')] },
                num('max_tokens', '单次输出上限', { advanced: true }),
                {
                  key: 'fallback', type: 'group', label: '备用模型', advanced: true, fields: [
                    { key: 'model', type: 'text', label: '模型' },
                    { key: 'price', type: 'group', label: '价格', fields: [num('in', '输入')] },
                  ],
                },
              ],
            },
          ],
        },
      ],
    },
    {
      title: '端点', advanced: true, fields: [
        { key: 'endpoints', type: 'list', label: '端点', fields: [{ key: 'url', type: 'text', label: '地址' }] },
      ],
    },
  ],
}

describe('indexFormFields', () => {
  const index = indexFormFields(SPEC)

  it('lists every group and field with its dotted path and the labels above it', () => {
    const tok = index.find((h) => h.pk === 'tiers.chat.max_tokens')!
    assert.equal(tok.label, '单次输出上限')
    assert.equal(tok.key, 'max_tokens')
    assert.deepEqual(tok.trail, ['档位', '档位', '主对话'])
    assert.equal(fieldPlace(tok), '模型 › 档位 › 主对话')
    assert.equal(fieldPlaceShort(tok), '档位 › 主对话')
    assert.ok(index.some((h) => h.pk === 'tiers.chat.fallback.price.in'))
  })

  it('a field is advanced when it, a group above it, or its section is', () => {
    const by = (pk: string) => index.find((h) => h.pk === pk)!
    assert.equal(by('tiers.chat.model').advanced, false)
    assert.equal(by('tiers.chat.max_tokens').advanced, true)
    assert.equal(by('tiers.chat.fallback.model').advanced, true)
    assert.equal(by('endpoints').advanced, true)
  })

  it('a list is one entry: its row template is not a field you can scroll to', () => {
    assert.ok(index.some((h) => h.pk === 'endpoints'))
    assert.ok(!index.some((h) => h.pk.startsWith('endpoints.')))
  })
})

describe('matchFields', () => {
  const index = indexFormFields(SPEC)

  it('finds a field by its label', () => {
    assert.deepEqual(matchFields(index, '输出上限').map((h) => h.pk), ['tiers.chat.max_tokens'])
  })

  it('finds a field by its YAML key, case-insensitive', () => {
    assert.deepEqual(matchFields(index, 'MAX_TOKENS').map((h) => h.pk), ['tiers.chat.max_tokens'])
  })

  it('label prefix before label anywhere, form order within each', () => {
    const pks = matchFields(index, '模型').map((h) => h.pk)
    // 「模型」(model) twice by prefix in form order, then 「备用模型」 which only contains it
    assert.deepEqual(pks, ['tiers.chat.model', 'tiers.chat.fallback.model', 'tiers.chat.fallback'])
  })

  it('an empty query matches nothing and the result is capped', () => {
    assert.deepEqual(matchFields(index, '  '), [])
    assert.equal(matchFields(index, '输', 2).length, 2)
  })
})

describe('nesting cap', () => {
  it('groups get a level of their own only at the top of a section', () => {
    assert.equal(flattensGroup(0), false)
    assert.equal(flattensGroup(1), true)
    assert.equal(flattensGroup(2), true)
  })

  it('a flattened field is labelled 「组 · 字段」 and stays the same object across renders', () => {
    const f = num('in', '输入')
    const a = withLabelPrefix(f, '价格 · ')
    assert.equal(a.label, '价格 · 输入')
    assert.equal(a.key, 'in')
    assert.equal(withLabelPrefix(f, '价格 · '), a)
    assert.equal(withLabelPrefix(f, ''), f)
    assert.equal(withLabelPrefix(a, '备用模型 · ').label, '备用模型 · 价格 · 输入')
  })
})
