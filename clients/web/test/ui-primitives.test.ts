// Regression & contract tests for Issue #204 (PD-06 UI primitives glue-ification):
// - exact-pinned light dependencies (@base-ui/react, lucide-react, react-resizable-panels)
// - zero forbidden heavy/unsafe packages & zero raw HTML / PD-02 banned terms
// - Lucide icon migration, Base UI Menu/Popover/Switch/Tooltip/Toast, react-resizable-panels v4
// - SlashPopover keyboard + IME behavior
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import {
  filterSlashCommands,
  handleSlashKeyDown,
} from '../src/components/chat/slash-helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const readWeb = (rel: string) => readFileSync(path.join(webRoot, rel), 'utf8')
const BANNED_TERM = '\u4e3b\u4eba'

describe('Issue #204 / PD-06 dependency pinning & forbidden-library guardrails', () => {
  const pkg = JSON.parse(readWeb('package.json')) as {
    dependencies: Record<string, string>
    devDependencies: Record<string, string>
  }

  it('pins all web dependencies to exact versions without ^ or ~', () => {
    for (const [name, ver] of Object.entries({ ...pkg.dependencies, ...pkg.devDependencies })) {
      assert.equal(/^[~^]/.test(ver), false, `dependency ${name} must be exact-pinned, got ${ver}`)
    }
    assert.equal(pkg.dependencies['@base-ui/react'], '1.9.0')
    assert.equal(pkg.dependencies['lucide-react'], '1.87.0')
    assert.equal(pkg.dependencies['react-resizable-panels'], '4.27.0')
  })

  it('excludes forbidden heavy/unsafe UI libraries (PD-06)', () => {
    const allDeps = Object.keys({ ...pkg.dependencies, ...pkg.devDependencies })
    for (const banned of [
      'assistant-ui',
      '@assistant-ui/react',
      'streamdown',
      'lexical',
      '@lexical/react',
      'xterm',
      '@xterm/xterm',
      'monaco-editor',
      '@monaco-editor/react',
      '@coss/style',
    ]) {
      assert.equal(allDeps.includes(banned), false, `forbidden dependency must not be installed: ${banned}`)
    }
  })
})

describe('Issue #204 UI primitives architecture contracts', () => {
  const iconsSrc = readWeb('src/lib/icons.tsx')
  const uiSrc = readWeb('src/components/ui.tsx')
  const toastSrc = readWeb('src/components/toast.tsx')
  const switcherSrc = readWeb('src/components/chat/TierSwitcher.tsx')
  const slashSrc = readWeb('src/components/chat/SlashPopover.tsx')
  const shellSrc = readWeb('src/shell/WorkbenchShell.tsx')
  const appSrc = readWeb('src/App.tsx')

  it('icons.tsx migrates standard glyphs to named lucide-react imports while retaining BrandMark and feishu', () => {
    assert.ok(iconsSrc.includes("from 'lucide-react'"))
    assert.equal(iconsSrc.includes('import *'), false, 'must use named imports for Vite tree-shaking')
    assert.equal(iconsSrc.includes('const PATHS:'), false, 'legacy hand-copied SVG path map must be removed')
    assert.ok(iconsSrc.includes('export function Icon('))
    assert.ok(iconsSrc.includes('export function BrandMark('))
    assert.ok(iconsSrc.includes("name === 'feishu'"))
  })

  it('ui.tsx and toast.tsx wrap @base-ui/react Switch, Popover, Tooltip, and Toast with UnTread tokens', () => {
    assert.ok(uiSrc.includes("from '@base-ui/react/switch'"))
    assert.ok(uiSrc.includes("from '@base-ui/react/popover'"))
    assert.ok(uiSrc.includes("from '@base-ui/react/tooltip'"))
    assert.ok(uiSrc.includes('export function Switch('))
    assert.ok(uiSrc.includes('export function FloatingPopover('))
    assert.ok(uiSrc.includes('export function Tooltip('))
    assert.ok(uiSrc.includes('closedby="any"'), 'ModalSheet keeps native top-layer <dialog closedby="any">')

    assert.ok(toastSrc.includes("from '@base-ui/react/toast'"))
    assert.ok(toastSrc.includes('Toast.createToastManager'))
    assert.ok(toastSrc.includes('export function AppToaster('))
    assert.ok(toastSrc.includes('success:'))
    assert.ok(toastSrc.includes('error:'))
    assert.ok(toastSrc.includes('message:'))
    assert.ok(appSrc.includes('<AppToaster />'))
    assert.ok(appSrc.includes('<TooltipProvider'))
  })

  it('TierSwitcher and SlashPopover delegate positioning/dismissal to @base-ui/react without manual mousedown listeners', () => {
    assert.ok(switcherSrc.includes("from '@base-ui/react/menu'"))
    assert.ok(switcherSrc.includes('Menu.Root'))
    assert.ok(switcherSrc.includes('Menu.RadioGroup'))
    assert.ok(switcherSrc.includes('Menu.RadioItem'))
    assert.equal(switcherSrc.includes("addEventListener('mousedown'"), false)
    for (const tid of ['tier-switcher-trigger', 'tier-switcher-menu']) {
      assert.ok(switcherSrc.includes(`data-testid="${tid}"`), `TierSwitcher missing ${tid}`)
    }
    assert.ok(switcherSrc.includes('showEaseInMenu = false'), 'TierSwitcher should keep ease toggle out of model dropdown by default')
    const titlebarSrc = readWeb('src/shell/workbench/WorkbenchTitlebar.tsx')
    assert.ok(titlebarSrc.includes('data-testid="titlebar-ease-toggle"'), 'WorkbenchTitlebar must host the dedicated 省心 toggle pill')
    assert.ok(switcherSrc.includes('data-testid={`tier-option-${opt.tier}`}'))

    assert.ok(slashSrc.includes('FloatingPopover'))
    assert.equal(slashSrc.includes("addEventListener('mousedown'"), false)
    assert.ok(slashSrc.includes('initialFocus={false}'))
    assert.ok(slashSrc.includes('finalFocus={false}'))
    assert.ok(slashSrc.includes('isComposingKey'))
    assert.ok(slashSrc.includes('testId="slash-popover"'))
    assert.ok(slashSrc.includes('data-testid={`slash-cmd-${cmd.name}`}'))
  })

  it('WorkbenchShell migrates drag resizers to react-resizable-panels v4 while keeping bounds, persistence, hoverPeek, and narrow overlay', () => {
    assert.ok(shellSrc.includes("from 'react-resizable-panels'"))
    assert.ok(shellSrc.includes('<Group'))
    assert.ok(shellSrc.includes('<Panel'))
    assert.ok(shellSrc.includes('<Separator'))
    assert.equal(shellSrc.includes('setPointerCapture'), false, 'manual pointer drag loop must be removed')
    assert.equal(shellSrc.includes("addEventListener('pointermove'"), false, 'manual pointermove listener must be removed')
    assert.ok(shellSrc.includes('minSize="220px"'))
    assert.ok(shellSrc.includes('maxSize="380px"'))
    assert.ok(shellSrc.includes('DEFAULT_SIDEBAR_WIDTH_PX'))
    assert.ok(shellSrc.includes('minSize="280px"'))
    assert.ok(shellSrc.includes('maxSize="460px"'))
    assert.ok(shellSrc.includes('groupResizeBehavior="preserve-pixel-size"'))
    assert.ok(shellSrc.includes("usePersistedWidth('ut.sidebarW'"))
    assert.ok(shellSrc.includes("usePersistedWidth('ut.inspectorW'"))
    assert.ok(shellSrc.includes('hoverPeek'))
    assert.ok(shellSrc.includes('window.innerWidth < 1040'))
  })

  it('consolidates scattered settings save toast states onto unified toast.*', () => {
    for (const rel of [
      'src/views/settings/ModelsPane.tsx',
      'src/views/settings/ProfilePane.tsx',
      'src/views/settings/system/ConfigPane.tsx',
      'src/views/settings/system/SecretsPane.tsx',
      'src/views/settings/ConnectorsPane.tsx',
      'src/views/settings/JobsMemoryPane.tsx',
      'src/views/settings/system/DevicesPane.tsx',
      'src/views/kb/KbWorkbench.tsx',
    ]) {
      const src = readWeb(rel)
      assert.ok(src.includes('toast.success('), `${rel} should emit feedback via unified toast.*`)
    }
    assert.equal(readWeb('src/views/settings/ModelsPane.tsx').includes('setToast('), false)
    assert.equal(readWeb('src/views/settings/ProfilePane.tsx').includes('setToast('), false)
    assert.equal(readWeb('src/views/settings/system/ConfigPane.tsx').includes('setSaveMsg('), false)
    assert.equal(readWeb('src/views/settings/system/SecretsPane.tsx').includes('setFeedback('), false)
  })

  it('enforces zero raw HTML sinks and PD-02 banned-term zero tolerance across all touched files', () => {
    const files = [
      'src/lib/icons.tsx',
      'src/components/ui.tsx',
      'src/components/toast.tsx',
      'src/components/chat/TierSwitcher.tsx',
      'src/components/chat/SlashPopover.tsx',
      'src/shell/WorkbenchShell.tsx',
      'src/App.tsx',
      'src/views/settings/ModelsPane.tsx',
      'src/views/settings/ProfilePane.tsx',
      'src/views/settings/system/ConfigPane.tsx',
      'src/views/settings/system/SecretsPane.tsx',
      'src/views/settings/ConnectorsPane.tsx',
      'src/views/settings/connectors/SourcesSection.tsx',
      'src/views/settings/connectors/FeishuChannelCard.tsx',
      'src/views/settings/JobsMemoryPane.tsx',
      'src/views/settings/system/DevicesPane.tsx',
      'src/components/KbWorkbenchPanel.tsx',
      'src/views/kb/KbWorkbench.tsx',
      'src/views/kb/KbEntityTree.tsx',
      'src/views/kb/KbWikiBriefTab.tsx',
      'src/views/kb/KbDocsListTab.tsx',
      'src/views/kb/KbOriginalViewer.tsx',
      'src/views/kb/KbSearchModal.tsx',
    ]
    for (const rel of files) {
      const src = readWeb(rel)
      assert.equal(src.includes(BANNED_TERM), false, `${rel} must not contain banned honorific`)
      assert.equal(src.includes('dangerouslySetInnerHTML'), false, `${rel} must not use dangerouslySetInnerHTML`)
      assert.equal(src.includes('.innerHTML'), false, `${rel} must not use .innerHTML`)
      assert.equal(/<img\b[^>]*https?:\/\//i.test(src), false, `${rel} must not load remote images`)
    }
  })
})

describe('SlashPopover keyboard & IME behavior', () => {
  const sampleCommands = [
    { name: 'new', description: '清空当前上下文，开启一段新对话', group: '会话控制' },
    { name: 'work', description: '将本轮切换为干活档 (work) 模型', group: '切换档位' },
    { name: 'expert', description: '将本轮切换为专家档 (expert) 模型', group: '切换档位' },
    { name: 'light', description: '将本轮切换为轻量档 (light) 模型', group: '切换档位' },
    { name: 'models', description: '打开设置 · 模型与供应商路由', group: '快捷跳转' },
  ]

  it('filters commands by name, description, and group', () => {
    assert.equal(filterSlashCommands(sampleCommands, '').length, sampleCommands.length)
    assert.deepEqual(
      filterSlashCommands(sampleCommands, '/mod').map((c) => c.name),
      ['models'],
    )
    assert.equal(filterSlashCommands(sampleCommands, '档位').length, 3)
  })

  it('navigates with Up/Down, confirms with Enter/Tab, closes on Escape, and never intercepts IME composition', () => {
    let idx = 0
    let confirmed = -1
    let closed = 0
    let prevented = 0
    const mkEvt = (key: string, nativeEvent?: Partial<KeyboardEvent>) => ({
      key,
      preventDefault: () => { prevented += 1 },
      nativeEvent: nativeEvent as KeyboardEvent | undefined,
    })
    const opts = () => ({
      open: true,
      filteredCount: 3,
      focusedIndex: idx,
      onFocusedIndexChange: (n: number) => { idx = n },
      onConfirm: (n: number) => { confirmed = n },
      onClose: () => { closed += 1 },
    })

    // IME composing Enter & Escape must NOT be consumed
    assert.equal(handleSlashKeyDown(mkEvt('Enter', { isComposing: true }), opts()), false)
    assert.equal(handleSlashKeyDown(mkEvt('Escape', { isComposing: true }), opts()), false)
    assert.equal(handleSlashKeyDown(mkEvt('Enter', { keyCode: 229 }), opts()), false)
    assert.equal(confirmed, -1)
    assert.equal(closed, 0)
    assert.equal(prevented, 0)

    // Normal navigation & wrap
    assert.equal(handleSlashKeyDown(mkEvt('ArrowDown'), opts()), true)
    assert.equal(idx, 1)
    assert.equal(handleSlashKeyDown(mkEvt('ArrowUp'), opts()), true)
    assert.equal(idx, 0)
    assert.equal(handleSlashKeyDown(mkEvt('ArrowUp'), opts()), true)
    assert.equal(idx, 2)
    assert.equal(handleSlashKeyDown(mkEvt('Enter'), opts()), true)
    assert.equal(confirmed, 2)
    assert.equal(handleSlashKeyDown(mkEvt('Escape'), opts()), true)
    assert.equal(closed, 1)
  })
})
