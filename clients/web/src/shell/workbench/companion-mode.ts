// Pure helpers for Progressive Workspace Mode ("素净陪伴" calm vs "专业工作台" pro).
// Kept React/DOM-free so `node --test` verifies defaults, visibility matrix, inspector collapse,
// and SSR-safe persistence directly.

export type WorkbenchMode = 'calm' | 'pro'

export const WORKBENCH_MODE_STORAGE_KEY = 'ut.workbenchMode'
export const DEFAULT_WORKBENCH_MODE: WorkbenchMode = 'pro'

export type SidebarVisibilityContext = {
  hasActiveTasks: boolean
  hasRooms: boolean
  hasSpecialists: boolean
}

export type SidebarVisibility = {
  /** Primary nav tabs (`nav-chat`, `nav-work`, `nav-reflect`, `nav-self`, `nav-settings`). Always visible. */
  showNav: true
  /** `sidebar-core-section` (主对话 / 核心渠道). Always visible. */
  showCoreSection: true
  /** `sidebar-topics-section` (话题与主线). Always visible. */
  showTopicsSection: true
  /** `conn-status-pill` in titlebar. Always visible. */
  showConnStatusPill: true
  /** `composer-toolbar` in chat. Always visible. */
  showComposerToolbar: true
  /** `chat-pending-approval-dock` in chat. Always visible. */
  showPendingApprovalDock: true
  /** `sidebar-specialists-section` (专项幕僚). Hidden in calm mode. */
  showSpecialists: boolean
  /** `sidebar-rooms-section` (协作作战室). Hidden in calm mode. */
  showRooms: boolean
  /** `sidebar-tasks-section` (干活线程). Shown in pro mode; auto-shown in calm mode whenever tasks exist. */
  showTasks: boolean
  /** `sidebar-service-card` (本机/远端主节点服务卡). Hidden in calm mode. */
  showServiceCard: boolean
  /** Subtle 1-click footer link to switch back to Pro Workbench when in calm mode. */
  showSwitchToProHint: boolean
  /** Whether calm mode is currently concealing engineering workbench chrome. */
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
 * Resolve sidebar section visibility for `'calm'` (素净陪伴) vs `'pro'` (专业工作台).
 * - In `'pro'` mode: preserves existing workbench layout untouched.
 * - In `'calm'` mode: keeps core nav/chat/topics/connection/composer/approval controls visible,
 *   hides heavy engineering chrome (specialists, war rooms, service status card),
 *   and auto-shows `sidebar-tasks-section` whenever `ctx.hasActiveTasks` is true.
 */
export function resolveSidebarVisibility(
  mode: WorkbenchMode,
  ctx: SidebarVisibilityContext,
): SidebarVisibility {
  const isCalm = mode === 'calm'
  return {
    showNav: true,
    showCoreSection: true,
    showTopicsSection: true,
    showConnStatusPill: true,
    showComposerToolbar: true,
    showPendingApprovalDock: true,
    showSpecialists: !isCalm,
    showRooms: !isCalm,
    showTasks: isCalm ? ctx.hasActiveTasks : true,
    showServiceCard: !isCalm,
    showSwitchToProHint: isCalm,
    hasConcealedProChrome: isCalm && (ctx.hasRooms || ctx.hasSpecialists || !ctx.hasActiveTasks),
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
