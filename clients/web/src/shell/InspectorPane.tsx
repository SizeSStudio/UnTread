import { useEffect, useState } from 'react'
import { store } from '../conn/client.ts'
import { useEntity } from '../store/hooks.ts'
import { TraceInspector } from '../components/ActionTracePanel.tsx'
import { ApprovalCard } from '../components/ApprovalCard.tsx'
import { WorkspaceFilesPane } from '../components/chat/WorkspaceFilesPane.tsx'
import { Icon } from '../lib/icons.tsx'
import type { InspectorSelection, NavTab, OpenSettingsHandler } from '../lib/workbench.ts'
import { ArtifactInspector } from './inspector/ArtifactInspector.tsx'
import { DefaultFocusSummary } from './inspector/DefaultFocusSummary.tsx'
import { EventInspector } from './inspector/EventInspector.tsx'
import { MatterInspector } from './inspector/MatterInspector.tsx'
import { ProposalInspector } from './inspector/ProposalInspector.tsx'
import { ReflectInspector } from './inspector/ReflectInspector.tsx'
import { SelfItemInspector } from './inspector/SelfItemInspector.tsx'
import { TaskInspector } from './inspector/TaskInspector.tsx'

export { ProposalInspector }

const SELECTION_TITLES: Record<NonNullable<InspectorSelection>['kind'], string> = {
  approval: '审批详情',
  matter: '事项详情',
  task: '任务执行详情',
  event: '事件详情',
  crosscheck: '互参对照详情',
  reading: '视角读盘详情',
  outlook: '前瞻回看详情',
  review: '复盘详情',
  self_item: '觉察项详情',
  proposal: '提案详情',
  trace: '行为轨迹详情',
  artifact: '交付物预览',
}

type InspectorTab = 'details' | 'files'

export function InspectorPane({
  selection,
  activeMatterId,
  onClear,
  onClose,
  onSelect,
  onNavigate,
  onSelectThread,
  onOpenTaskThread,
  onOpenMatter,
  onOpenSettings,
}: {
  selection: InspectorSelection
  activeMatterId?: string | null
  onClear: () => void
  onClose: () => void
  onSelect: (sel: InspectorSelection) => void
  onNavigate: (tab: NavTab) => void
  onSelectThread: (tid: string) => void
  onOpenTaskThread?: (taskId: string, threadId: string | null) => void
  onOpenMatter?: (matterId: string) => void
  onOpenSettings?: OpenSettingsHandler
}) {
  const approval = useEntity(store, 'approval', selection?.kind === 'approval' ? selection.id : undefined)?.data
  const [paneTab, setPaneTab] = useState<InspectorTab>('details')

  // Switching to a newly inspected entity brings the Details view into focus automatically.
  const selectionKey = selection ? `${selection.kind}:${selection.id}` : null
  useEffect(() => {
    if (selectionKey) setPaneTab('details')
  }, [selectionKey])

  return (
    <aside
      data-testid="inspector-pane"
      tabIndex={-1}
      aria-label="检查器"
      className="h-full flex flex-col bg-[var(--bg-rail)] border-l border-[var(--border-subtle)] select-none outline-none"
    >
      <div className="h-[42px] shrink-0 px-3 flex items-center justify-between gap-2 border-b border-[var(--border-subtle)]">
        {/* Compact Inspector Mode Toggle: 详情 | 工作区文件 */}
        <div
          data-testid="inspector-mode-tabs"
          className="inline-flex items-center p-0.5 rounded-[var(--r-micro)] bg-[var(--bg-track)] border border-[var(--border-subtle)] shrink-0"
        >
          <button
            type="button"
            data-testid="inspector-tab-details"
            aria-pressed={paneTab === 'details'}
            onClick={() => setPaneTab('details')}
            className={`px-2 py-0.5 rounded-[4px] text-xs font-medium transition-colors ${
              paneTab === 'details'
                ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] shadow-[var(--shadow-sm)]'
                : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
            }`}
          >
            详情
          </button>
          <button
            type="button"
            data-testid="inspector-tab-files"
            aria-pressed={paneTab === 'files'}
            onClick={() => setPaneTab('files')}
            className={`px-2 py-0.5 rounded-[4px] text-xs font-medium transition-colors ${
              paneTab === 'files'
                ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] shadow-[var(--shadow-sm)]'
                : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
            }`}
          >
            工作区文件
          </button>
        </div>

        <button
          type="button"
          data-testid="inspector-close"
          onClick={onClose}
          title="收起检查器 (⌘\)"
          aria-label="收起检查器"
          className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] shrink-0"
        >
          <Icon name="close" size={14} />
        </button>
      </div>

      {/* Contextual sub-header when in Details tab */}
      {paneTab === 'details' ? (
        <div className="shrink-0 px-3.5 py-2 flex items-center gap-1.5 border-b border-[var(--border-subtle)]/70 bg-[var(--bg-surface)]/35 text-xs">
          {selection ? (
            <>
              <button
                type="button"
                onClick={onClear}
                className="text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] transition-colors shrink-0"
              >
                概览
              </button>
              <span className="text-[var(--ink-tertiary)]">/</span>
            </>
          ) : null}
          <span className="font-semibold text-[var(--ink-primary)] truncate">
            {selection ? SELECTION_TITLES[selection.kind] : '当下焦点'}
          </span>
        </div>
      ) : null}

      {/* Keyed by tab + selection: switching items fades the new body in (panel stays opaque, no
          ghosting) and drops per-item draft state such as a half-typed steer/note. */}
      <div
        key={paneTab === 'files' ? 'workspace-files' : selection ? `${selection.kind}:${selection.id}` : 'focus'}
        className="ut-fade flex-1 overflow-y-auto p-3.5 select-text"
      >
        {paneTab === 'files' ? (
          <WorkspaceFilesPane />
        ) : !selection ? (
          <DefaultFocusSummary
            onSelect={onSelect}
            onNavigate={onNavigate}
            onOpenMatter={onOpenMatter}
            onOpenTaskThread={onOpenTaskThread}
          />
        ) : selection.kind === 'approval' ? (
          approval ? <ApprovalCard approval={approval} /> : <div className="text-xs text-[var(--ink-tertiary)]">审批不存在</div>
        ) : selection.kind === 'task' ? (
          <TaskInspector id={selection.id} onSelect={onSelect} />
        ) : selection.kind === 'event' ? (
          <EventInspector id={selection.id} onSelect={onSelect} onOpenMatter={onOpenMatter} />
        ) : selection.kind === 'matter' ? (
          activeMatterId != null ? (
            <div className="p-3 rounded-[var(--r-inset)] bg-[var(--bg-subtle)]/60 text-xs text-[var(--ink-tertiary)] leading-relaxed">
              单事全貌已在主画布展开；点击时间线中的具体任务、审批或事件可在此查看细项。
            </div>
          ) : (
            <MatterInspector id={selection.id} onSelect={onSelect} onSelectThread={(tid) => { onSelectThread(tid); onNavigate('chat') }} />
          )
        ) : selection.kind === 'self_item' ? (
          <SelfItemInspector id={selection.id} onDeleted={onClear} />
        ) : selection.kind === 'proposal' ? (
          <ProposalInspector id={selection.id} />
        ) : selection.kind === 'trace' ? (
          <TraceInspector id={selection.id} onSelect={onSelect} onOpenSettings={onOpenSettings} />
        ) : selection.kind === 'artifact' ? (
          <ArtifactInspector artifact={selection} onSelect={onSelect} />
        ) : selection.kind === 'crosscheck' || selection.kind === 'reading' || selection.kind === 'outlook' || selection.kind === 'review' ? (
          <ReflectInspector kind={selection.kind} id={selection.id} onSelect={onSelect} />
        ) : (
          <div className="text-xs text-[var(--ink-tertiary)]">选择一项查看详情</div>
        )}
      </div>
    </aside>
  )
}
