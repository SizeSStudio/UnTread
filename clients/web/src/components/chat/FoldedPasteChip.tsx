// Interactive folded long-paste chips shown above the composer textarea when a paste exceeds 6 lines or 800 chars.
import { FileText } from 'lucide-react'
import { useState } from 'react'
import { Icon } from '../../lib/icons.tsx'
import {
  composeDraftWithFoldedPastes,
  createFoldedPaste,
  PASTE_FOLD_MAX_CHARS,
  PASTE_FOLD_MAX_LINES,
  shouldFoldPaste,
  type FoldedPaste,
} from '../../lib/workbench.ts'

export {
  composeDraftWithFoldedPastes,
  createFoldedPaste,
  PASTE_FOLD_MAX_CHARS,
  PASTE_FOLD_MAX_LINES,
  shouldFoldPaste,
  type FoldedPaste,
}

export function FoldedPasteChip({
  paste,
  expanded,
  onToggleExpand,
  onRemove,
}: {
  paste: FoldedPaste
  expanded: boolean
  onToggleExpand: () => void
  onRemove: () => void
}) {
  return (
    <div
      data-testid={`folded-paste-chip-${paste.id}`}
      className={`inline-flex items-center gap-1.5 pl-2 pr-1.5 py-1 rounded-[var(--r-inset)] border text-xs transition-colors max-w-full ${
        expanded
          ? 'border-[var(--accent)]/55 bg-[var(--accent-soft)] text-[var(--accent)]'
          : 'border-[var(--border-subtle)] bg-[var(--bg-subtle)]/75 text-[var(--ink-primary)] hover:border-[var(--border-strong)]'
      }`}
    >
      <button
        type="button"
        data-testid={`folded-paste-toggle-${paste.id}`}
        aria-expanded={expanded}
        onClick={onToggleExpand}
        title={`点击预览粘贴文本（共 ${paste.lines} 行 · ${paste.chars} 字符）`}
        className="inline-flex items-center gap-1.5 min-w-0 text-left"
      >
        <FileText size={12} className="text-[var(--accent)] shrink-0" />
        <span className="font-medium truncate">
          粘贴文本 #{paste.index} · {paste.lines} 行
        </span>
      </button>
      <button
        type="button"
        data-testid={`folded-paste-remove-${paste.id}`}
        aria-label={`移除粘贴文本 #${paste.index}`}
        title="移除"
        onClick={onRemove}
        className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--status-danger)] hover:bg-[var(--bg-surface)]/70 transition-colors shrink-0"
      >
        <Icon name="close" size={11} />
      </button>
    </div>
  )
}

export function FoldedPasteBar({
  pastes,
  onRemove,
  onExpandToDraft,
}: {
  pastes: readonly FoldedPaste[]
  onRemove: (id: string) => void
  onExpandToDraft?: (paste: FoldedPaste) => void
}) {
  const [previewId, setPreviewId] = useState<string | null>(null)
  if (pastes.length === 0) return null

  const activePreview = pastes.find((p) => p.id === previewId) ?? null

  return (
    <div data-testid="folded-paste-bar" className="flex flex-col gap-1.5 pb-1">
      <div className="flex flex-wrap items-center gap-1.5">
        {pastes.map((p) => (
          <FoldedPasteChip
            key={p.id}
            paste={p}
            expanded={activePreview?.id === p.id}
            onToggleExpand={() => setPreviewId((cur) => (cur === p.id ? null : p.id))}
            onRemove={() => {
              if (previewId === p.id) setPreviewId(null)
              onRemove(p.id)
            }}
          />
        ))}
      </div>

      {activePreview ? (
        <div
          data-testid={`folded-paste-preview-${activePreview.id}`}
          className="ut-reveal rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] overflow-hidden"
        >
          <div className="px-2.5 py-1.5 border-b border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55 flex items-center justify-between gap-2 text-xs">
            <span className="text-[var(--ink-secondary)] font-medium ut-num truncate">
              粘贴文本 #{activePreview.index} · {activePreview.lines} 行 · {activePreview.chars} 字
            </span>
            <div className="flex items-center gap-1.5 shrink-0">
              {onExpandToDraft ? (
                <button
                  type="button"
                  data-testid={`folded-paste-inline-${activePreview.id}`}
                  onClick={() => {
                    setPreviewId(null)
                    onExpandToDraft(activePreview)
                  }}
                  className="ut-btn-ghost px-1.5 py-0.5 text-xs text-[var(--accent)]"
                >
                  展开到输入框
                </button>
              ) : null}
              <button
                type="button"
                onClick={() => setPreviewId(null)}
                className="ut-btn-ghost px-1.5 py-0.5 text-xs"
              >
                收起
              </button>
            </div>
          </div>
          <pre className="m-0 max-h-[160px] overflow-auto px-3 py-2 font-mono text-xs leading-[1.55] text-[var(--ink-primary)] whitespace-pre-wrap break-words select-text">
            {activePreview.text}
          </pre>
        </div>
      ) : null}
    </div>
  )
}
