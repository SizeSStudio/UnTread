// Unit & static guardrail tests for Issue #284 (Calm Companion vs Pro Workbench progressive mode).
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import {
  DEFAULT_WORKBENCH_MODE,
  normalizeWorkbenchMode,
  readWorkbenchMode,
  resolveSidebarVisibility,
  shouldShowInspectorPane,
  toggleWorkbenchMode,
  WORKBENCH_MODE_STORAGE_KEY,
  writeWorkbenchMode,
  type WorkbenchMode,
} from '../src/shell/workbench/companion-mode.ts'

const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src')
const BANNED_HONORIFIC = '\u4e3b\u4eba'

function makeMemoryStorage(initial: Record<string, string> = {}) {
  const map = new Map<string, string>(Object.entries(initial))
  return {
    getItem(key: string): string | null {
      return map.has(key) ? map.get(key)! : null
    },
    setItem(key: string, value: string): void {
      map.set(key, value)
    },
    dump(): Record<string, string> {
      return Object.fromEntries(map.entries())
    },
  }
}

test('defaults to pro mode when unset, SSR, invalid, or storage throws (preserves E2E & visual baselines)', () => {
  assert.equal(WORKBENCH_MODE_STORAGE_KEY, 'ut.workbenchMode')
  assert.equal(DEFAULT_WORKBENCH_MODE, 'pro')

  // SSR / missing localStorage
  assert.equal(readWorkbenchMode(null), 'pro')
  assert.equal(readWorkbenchMode(), 'pro')

  // Empty or unrecognized values
  const emptyStore = makeMemoryStorage()
  assert.equal(readWorkbenchMode(emptyStore), 'pro')
  assert.equal(normalizeWorkbenchMode(null), 'pro')
  assert.equal(normalizeWorkbenchMode(''), 'pro')
  assert.equal(normalizeWorkbenchMode('CALM'), 'pro')
  assert.equal(normalizeWorkbenchMode('minimal'), 'pro')
  assert.equal(normalizeWorkbenchMode('pro'), 'pro')
  assert.equal(normalizeWorkbenchMode('calm'), 'calm')

  const invalidStore = makeMemoryStorage({ [WORKBENCH_MODE_STORAGE_KEY]: 'unknown-mode' })
  assert.equal(readWorkbenchMode(invalidStore), 'pro')

  // Throwing storage must never crash
  const brokenStorage = {
    getItem(): string | null {
      throw new Error('SecurityError: storage denied')
    },
    setItem(): void {
      throw new Error('QuotaExceededError: storage full')
    },
  }
  assert.equal(readWorkbenchMode(brokenStorage), 'pro')
  assert.doesNotThrow(() => writeWorkbenchMode('calm', brokenStorage))
  assert.doesNotThrow(() => writeWorkbenchMode('calm', null))
})

test('persists calm/pro mode round-trip via ut.workbenchMode and toggles cleanly', () => {
  const storage = makeMemoryStorage()
  assert.equal(readWorkbenchMode(storage), 'pro')

  const toggledToCalm = toggleWorkbenchMode(readWorkbenchMode(storage))
  assert.equal(toggledToCalm, 'calm')
  writeWorkbenchMode(toggledToCalm, storage)
  assert.equal(storage.dump()[WORKBENCH_MODE_STORAGE_KEY], 'calm')
  assert.equal(readWorkbenchMode(storage), 'calm')

  const toggledBackToPro = toggleWorkbenchMode(readWorkbenchMode(storage))
  assert.equal(toggledBackToPro, 'pro')
  writeWorkbenchMode(toggledBackToPro, storage)
  assert.equal(storage.dump()[WORKBENCH_MODE_STORAGE_KEY], 'pro')
  assert.equal(readWorkbenchMode(storage), 'pro')

  // Verify globalThis.localStorage path as well (restoring cleanly afterward)
  const prevDesc = Object.getOwnPropertyDescriptor(globalThis, 'localStorage')
  try {
    Object.defineProperty(globalThis, 'localStorage', {
      configurable: true,
      writable: true,
      value: makeMemoryStorage(),
    })
    assert.equal(readWorkbenchMode(), 'pro')
    writeWorkbenchMode('calm')
    assert.equal(readWorkbenchMode(), 'calm')
    writeWorkbenchMode('pro')
    assert.equal(readWorkbenchMode(), 'pro')
  } finally {
    if (prevDesc) Object.defineProperty(globalThis, 'localStorage', prevDesc)
    else delete (globalThis as { localStorage?: unknown }).localStorage
  }
})

test('resolveSidebarVisibility keeps pro layout untouched and applies calm-mode visibility matrix', () => {
  const bools = [false, true] as const

  for (const hasActiveTasks of bools) {
    for (const hasRooms of bools) {
      for (const hasSpecialists of bools) {
        const ctx = { hasActiveTasks, hasRooms, hasSpecialists }

        // Pro mode: 100% existing behavior
        const pro = resolveSidebarVisibility('pro', ctx)
        assert.equal(pro.showNav, true)
        assert.equal(pro.showCoreSection, true)
        assert.equal(pro.showTopicsSection, true)
        assert.equal(pro.showConnStatusPill, true)
        assert.equal(pro.showComposerToolbar, true)
        assert.equal(pro.showPendingApprovalDock, true)
        assert.equal(pro.showSpecialists, true)
        assert.equal(pro.showRooms, true)
        assert.equal(pro.showTasks, true)
        assert.equal(pro.showServiceCard, true)
        assert.equal(pro.showSwitchToProHint, false)
        assert.equal(pro.hasConcealedProChrome, false)

        // Calm mode: always keeps core navigation/chat/topics/connection/composer/approval visible,
        // hides heavy engineering chrome, and auto-shows tasks whenever any task exists.
        const calm = resolveSidebarVisibility('calm', ctx)
        assert.equal(calm.showNav, true)
        assert.equal(calm.showCoreSection, true)
        assert.equal(calm.showTopicsSection, true)
        assert.equal(calm.showConnStatusPill, true)
        assert.equal(calm.showComposerToolbar, true)
        assert.equal(calm.showPendingApprovalDock, true)
        assert.equal(calm.showSpecialists, false)
        assert.equal(calm.showRooms, false)
        assert.equal(calm.showServiceCard, false)
        assert.equal(calm.showTasks, hasActiveTasks)
        assert.equal(calm.showSwitchToProHint, true)
      }
    }
  }
})

test('shouldShowInspectorPane preserves pro behavior and auto-collapses unselected inspector in calm mode', () => {
  const cases: readonly [WorkbenchMode, boolean, boolean, boolean][] = [
    // Pro mode: exact inspectorOpen pass-through
    ['pro', true, false, true],
    ['pro', true, true, true],
    ['pro', false, false, false],
    ['pro', false, true, false],
    // Calm mode: inspectorOpen && hasSelection
    ['calm', true, false, false],
    ['calm', true, true, true],
    ['calm', false, false, false],
    ['calm', false, true, false],
  ]

  for (const [mode, inspectorOpen, hasSelection, expected] of cases) {
    assert.equal(
      shouldShowInspectorPane(mode, inspectorOpen, hasSelection),
      expected,
      `shouldShowInspectorPane(${mode}, ${inspectorOpen}, ${hasSelection}) should be ${expected}`,
    )
  }
})

test('static guardrails: shell wiring, titlebar height safety, testids, and strict CSP hygiene', () => {
  const helperSrc = readFileSync(path.join(webSrc, 'shell/workbench/companion-mode.ts'), 'utf8')
  const shellSrc = readFileSync(path.join(webSrc, 'shell/WorkbenchShell.tsx'), 'utf8')
  const sidebarSrc = readFileSync(path.join(webSrc, 'shell/workbench/WorkbenchSidebar.tsx'), 'utf8')
  const titlebarSrc = readFileSync(path.join(webSrc, 'shell/workbench/WorkbenchTitlebar.tsx'), 'utf8')

  // Shell wiring
  assert.ok(shellSrc.includes('readWorkbenchMode()'), 'WorkbenchShell must initialize mode via readWorkbenchMode()')
  assert.ok(shellSrc.includes('writeWorkbenchMode('), 'WorkbenchShell must persist mode via writeWorkbenchMode()')
  assert.ok(
    shellSrc.includes('shouldShowInspectorPane(workbenchMode, baseInspectorShown, selection !== null)'),
    'WorkbenchShell must apply shouldShowInspectorPane to InspectorPane visibility',
  )
  assert.ok(shellSrc.includes('workbenchMode={workbenchMode}'))
  assert.ok(shellSrc.includes('onToggleWorkbenchMode={handleToggleWorkbenchMode}'))

  // Titlebar toggle & height invariance (protects e2-4-timeline visual snapshots)
  assert.ok(titlebarSrc.includes('h-[42px]'), 'WorkbenchTitlebar must keep fixed h-[42px] height')
  assert.ok(titlebarSrc.includes('data-testid="titlebar-mode-toggle"'))
  assert.ok(titlebarSrc.includes('切换素净陪伴 / 专业工作台视图'))
  assert.ok(titlebarSrc.includes('素净'))
  assert.ok(titlebarSrc.includes('工作台'))
  assert.ok(titlebarSrc.includes('data-testid="conn-status-pill"'), 'conn-status-pill must remain always visible')

  // Sidebar visibility gating & 1-click return to pro mode
  assert.ok(sidebarSrc.includes('resolveSidebarVisibility(workbenchMode,'))
  assert.ok(sidebarSrc.includes('pairing && visibility.showSpecialists'))
  assert.ok(sidebarSrc.includes('pairing && visibility.showRooms'))
  assert.ok(sidebarSrc.includes('pairing && visibility.showTasks'))
  assert.ok(sidebarSrc.includes('pairing && visibility.showServiceCard'))
  assert.ok(sidebarSrc.includes('data-testid="sidebar-switch-to-pro"'))
  assert.ok(sidebarSrc.includes('切到专业工作台'))
  // Always-visible sections must remain present
  for (const tid of [
    'data-testid={`nav-${item.id}`}',
    'data-testid="sidebar-core-section"',
    'data-testid="sidebar-topics-section"',
    'data-testid="nav-settings"',
  ]) {
    assert.ok(sidebarSrc.includes(tid), `WorkbenchSidebar must keep ${tid}`)
  }

  // Strict CSP & tone guardrails across all 4 owned source files
  const ownedFiles = [
    ['companion-mode.ts', helperSrc],
    ['WorkbenchShell.tsx', shellSrc],
    ['WorkbenchSidebar.tsx', sidebarSrc],
    ['WorkbenchTitlebar.tsx', titlebarSrc],
  ] as const

  for (const [name, src] of ownedFiles) {
    assert.equal(src.includes(BANNED_HONORIFIC), false, `${name} must not contain banned honorific`)
    assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${name} must not inject raw HTML`)
    assert.equal(/<iframe[\s>]/i.test(src), false, `${name} must not embed iframes`)
    assert.equal(/<a[\s>]/i.test(src), false, `${name} must not render raw <a> links`)
    assert.equal(/https?:\/\//i.test(src), false, `${name} must not embed remote http(s) URLs`)
    assert.equal(/\bwindow\.(?:confirm|alert|prompt)\b/.test(src), false, `${name} must not use window dialogs`)
  }
})
