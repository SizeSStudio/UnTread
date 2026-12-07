// Pure helpers for Progressive Workspace Mode ("素净陪伴" calm vs "专业工作台" pro).
// Updated for PD-08 M2 (#308): sidebar converged to 3 blocks (Pinned / Projects / Ungrouped).
// Kept React/DOM-free so `node --test` verifies defaults, visibility matrix, inspector collapse,
// and SSR-safe persistence directly.

export type WorkbenchMode = 'calm' | 'pro'

export const WORKBENCH_MODE_STORAGE_KEY = 'ut.workbenchMode'
export const DEFAULT_WORKBENCH_MODE: WorkbenchMode = 'pro'

export type SidebarVisibilityContext = {
  hasActiveTasks?: boolean
  hasProjects?: boolean
}

export type SidebarVisibility = {
  /** Primary nav tabs (`nav-chat`, `nav-work`, `nav-reflect`, `nav-self`, `nav-settings`). Always visible. */
  showNav: true
  /** `sidebar-core-section` (置顶：主对话 + 等你). Always visible. */
  showCoreSection: true
  /** `sidebar-projects-section` (项目树：Projects → 并行线程/Agent). Always visible. */
  showProjectsSection: true
  /** `sidebar-ungrouped-section` (未归类：临时对话与零散线程). Always visible. */
  showUngroupedSection: true
  /** `conn-status-pill` in titlebar. Always visible. */
  showConnStatusPill: true
  /** `composer-toolbar` in chat. Always visible. */
  showComposerToolbar: true
  /** `chat-pending-approval-dock` in chat. Always visible. */
  showPendingApprovalDock: true
  /** `sidebar-service-card` (本机/远端主节点服务卡). Hidden in calm mode. */
  showServiceCard: boolean
  /** Subtle 1-click footer link to switch back to Pro Workbench when in calm mode. */
  showSwitchToProHint: boolean
  /** Whether calm mode is currently concealing auxiliary workbench chrome. */
  hasConcealedProChrome: boolean
}

type StorageReader = Pick<Storage, 'getItem'>
type StorageWriter = Pick<Storage, 'setItem'>

function resolveStorage(): Storage | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage : null
  } catch {
    return null
  }
}

export function normalizeWorkbenchMode(raw: unknown): WorkbenchMode {
  return raw === 'calm' ? 'calm' : DEFAULT_WORKBENCH_MODE
}

/**
 * SSR-safe reader for `ut.workbenchMode`.
 * Defaults to `'pro'` when unset or unreadable so fresh loads preserve all existing E2E & visual baselines.
 */
export function readWorkbenchMode(storage?: StorageReader | null): WorkbenchMode {
  const target = storage === undefined ? resolveStorage() : storage
  if (!target) return DEFAULT_WORKBENCH_MODE
  try {
    return normalizeWorkbenchMode(target.getItem(WORKBENCH_MODE_STORAGE_KEY))
  } catch {
    return DEFAULT_WORKBENCH_MODE
  }
}

/** SSR-safe writer for `ut.workbenchMode`. Silently ignores storage unavailability or quota errors. */
export function writeWorkbenchMode(mode: WorkbenchMode, storage?: StorageWriter | null): void {
  const target = storage === undefined ? resolveStorage() : storage
  if (!target) return
  try {
    target.setItem(WORKBENCH_MODE_STORAGE_KEY, mode)
  } catch {
    /* ignore storage errors */
  }
}

export function toggleWorkbenchMode(mode: WorkbenchMode): WorkbenchMode {
  return mode === 'calm' ? 'pro' : 'calm'
}

/**
 * Resolve sidebar visibility for `'calm'` (素净陪伴) vs `'pro'` (专业工作台).
 * Under PD-08 M2 both modes keep the clean 3-block sidebar (Pinned / Projects / Ungrouped);
 * `'calm'` further hides the bottom runtime service card and auto-collapses unselected InspectorPane.
 */
export function resolveSidebarVisibility(
  mode: WorkbenchMode,
  _ctx: SidebarVisibilityContext = {},
): SidebarVisibility {
  const isCalm = mode === 'calm'
  return {
    showNav: true,
    showCoreSection: true,
    showProjectsSection: true,
    showUngroupedSection: true,
    showConnStatusPill: true,
    showComposerToolbar: true,
    showPendingApprovalDock: true,
    showServiceCard: !isCalm,
    showSwitchToProHint: isCalm,
    hasConcealedProChrome: isCalm,
  }
}

/**
 * Resolve whether the right-hand InspectorPane should be shown for the active workspace mode.
 * - In `'pro'` mode: exact existing `inspectorOpen` behavior.
 * - In `'calm'` mode: auto-collapses when nothing is selected (`inspectorOpen && hasSelection`)
 *   so Chat keeps a spacious reading canvas and opens immediately on clicking a reading/matter/event.
 */
export function shouldShowInspectorPane(
  mode: WorkbenchMode,
  inspectorOpen: boolean,
  hasSelection: boolean,
): boolean {
  if (mode === 'calm') return inspectorOpen && hasSelection
  return inspectorOpen
}
