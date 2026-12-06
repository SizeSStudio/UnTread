// In-app inline Generative UI widget renderer for UnTread.
// Dual-runtime: stages into Electron's isolated `ut-artifact://` origin via `bridge.artifact.stageWidget`
// when available, and falls back seamlessly to a sandboxed `<iframe srcDoc>` in Vite dev browser.
import { Code2, Globe, Maximize2, ShieldOff } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { bridge, type StagedArtifact } from '../../../../shared/src/bridge.ts'
import { Icon } from '../../lib/icons.tsx'
import { useTheme } from '../../lib/theme.ts'
import { CodeBlock } from '../../render/CodeBlock.tsx'
import { ArtifactPreviewModal } from './ArtifactPreviewModal.tsx'
import {
  buildFallbackWidgetDoc,
  parseWidgetHostMessage,
  readLiveThemeVars,
  WIDGET_DEFAULT_HEIGHT,
  WIDGET_IFRAME_SANDBOX,
  WIDGET_MAX_HEIGHT,
} from './widget-helpers.ts'

export type InlineWidgetFrameProps = {
  id: string
  html: string
  title?: string
  /** Defaults to true (external CDN scripts/images/fetches enabled, toggleable live). */
  initialAllowNetwork?: boolean
  /** Optional upper height clamp (defaults to 1200px). */
  maxHeight?: number
  /** Invoked when the widget calls `window.sendPrompt(text)` to prefill the composer without sending. */
  onSendPrompt?: (text: string) => void
  /** Optional custom fullscreen handler; if omitted, opens built-in ArtifactPreviewModal. */
  onExpandFullscreen?: () => void
  /** Optional extra compact controls rendered in the header toolbar. */
  extraActions?: ReactNode
  /** Optional compact styling when embedded inside a narrower inspector pane. */
  compact?: boolean
  className?: string
}

export function InlineWidgetFrame({
  id,
  html,
  title = '交互视图',
  initialAllowNetwork = true,
  maxHeight = WIDGET_MAX_HEIGHT,
  onSendPrompt,
  onExpandFullscreen,
  extraActions,
  compact = false,
  className = '',
}: InlineWidgetFrameProps) {
  const { resolved: resolvedTheme } = useTheme()
  const iframeRef = useRef<HTMLIFrameElement>(null)
  const stagedTokenRef = useRef<string | null>(null)
  const onSendPromptRef = useRef(onSendPrompt)
  onSendPromptRef.current = onSendPrompt

  const [allowNetwork, setAllowNetwork] = useState(initialAllowNetwork)
  const [showSource, setShowSource] = useState(false)
  const [copied, setCopied] = useState(false)
  const [height, setHeight] = useState<number>(WIDGET_DEFAULT_HEIGHT)
  const [staged, setStaged] = useState<StagedArtifact | null>(null)
  const [stageErr, setStageErr] = useState<string | null>(null)
  const [reloadNonce, setReloadNonce] = useState(0)
  const [fullscreenOpen, setFullscreenOpen] = useState(false)

  const hasDesktopBridge = Boolean(bridge?.artifact?.stageWidget)

  // Snapshot initial theme vars per mount/content key so toggling light/dark syncs live via postMessage
  // without remounting the iframe and losing interactive widget state (sliders, charts, form inputs).
  const initialThemeRef = useRef<{ theme: 'light' | 'dark'; vars: Record<string, string> } | null>(null)
  if (!initialThemeRef.current) {
    initialThemeRef.current = { theme: resolvedTheme, vars: readLiveThemeVars(resolvedTheme) }
  }

  const revokeStaged = useCallback(() => {
    const tok = stagedTokenRef.current
    stagedTokenRef.current = null
    if (tok && bridge?.artifact?.revoke) {
      void bridge.artifact.revoke(tok).catch(() => {})
    }
  }, [])

  // Stage widget into Electron's `ut-artifact://` origin when desktop bridge is present.
  useEffect(() => {
    if (!hasDesktopBridge || !bridge?.artifact?.stageWidget) {
      setStaged(null)
      setStageErr(null)
      return
    }
    let alive = true
    setStageErr(null)
    revokeStaged()

    const themeVars = readLiveThemeVars(resolvedTheme)
    void bridge.artifact
      .stageWidget({
        id,
        html,
        themeVars,
        theme: resolvedTheme,
        allowNetwork,
      })
      .then((res) => {
        if (!alive) {
          void bridge?.artifact?.revoke(res.token).catch(() => {})
          return
        }
        stagedTokenRef.current = res.token
        setStaged(res)
      })
      .catch((e) => {
        if (!alive) return
        setStageErr(e instanceof Error ? e.message : '隔离视图加载失败')
      })

    return () => {
      alive = false
      revokeStaged()
    }
    // Intentionally exclude `resolvedTheme` and `allowNetwork` so theme switches sync via postMessage
    // and network toggles use `bridge.artifact.setNetwork` without re-staging files from scratch.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasDesktopBridge, id, html, revokeStaged])

  // Sync live UnTread CSS theme variables into the iframe on theme changes (and initial load).
  const pushThemeToFrame = useCallback(() => {
    const win = iframeRef.current?.contentWindow
    if (!win) return
    const themeVars = readLiveThemeVars(resolvedTheme)
    win.postMessage({ type: 'ut:widget-theme', theme: resolvedTheme, themeVars }, '*')
  }, [resolvedTheme])

  useEffect(() => {
    pushThemeToFrame()
  }, [pushThemeToFrame])

  // Listen to `ut:widget-height` and `ut:widget-prompt` messages originating strictly from this iframe.
  useEffect(() => {
    const onMessage = (ev: MessageEvent) => {
      const frameWin = iframeRef.current?.contentWindow
      if (frameWin && ev.source !== frameWin) return
      const parsed = parseWidgetHostMessage(ev.data, id, maxHeight)
      if (!parsed) return
      if (parsed.kind === 'height') {
        setHeight(parsed.height)
      } else if (parsed.kind === 'prompt') {
        onSendPromptRef.current?.(parsed.text)
      }
    }
    window.addEventListener('message', onMessage)
    return () => window.removeEventListener('message', onMessage)
  }, [id, maxHeight])

  // Browser fallback document (only rebuilt when widget content or network mode changes).
  const fallbackSrcDoc = useMemo(() => {
    if (hasDesktopBridge) return null
    const snap = initialThemeRef.current ?? { theme: resolvedTheme, vars: readLiveThemeVars(resolvedTheme) }
    return buildFallbackWidgetDoc(html, snap.vars, {
      id,
      theme: snap.theme,
      allowNetwork,
    })
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hasDesktopBridge, id, html, allowNetwork])

  const handleToggleNetwork = async () => {
    const next = !allowNetwork
    setAllowNetwork(next)
    if (stagedTokenRef.current && bridge?.artifact?.setNetwork) {
      await bridge.artifact.setNetwork(stagedTokenRef.current, next).catch(() => false)
      setReloadNonce((n) => n + 1)
    }
  }

  const handleCopy = () => {
    void navigator.clipboard?.writeText(html).then(() => {
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1600)
    })
  }

  const handleFullscreen = () => {
    if (onExpandFullscreen) onExpandFullscreen()
    else setFullscreenOpen(true)
  }

  const displayTitle = title.trim() || '交互视图'

  return (
    <div
      data-testid={`inline-widget-${id}`}
      className={`my-2.5 rounded-[var(--r-card)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] shadow-[var(--shadow-sm)] overflow-hidden ${className}`}
    >
      {/* Compact Header Toolbar */}
      <div className="px-3 py-1.5 border-b border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55 flex items-center justify-between gap-2 flex-wrap">
        <div className="flex items-center gap-1.5 min-w-0 flex-1">
          <Icon name="sparkle" size={12} className="text-[var(--accent)] shrink-0" />
          <span
            data-testid="widget-title"
            title={displayTitle}
            className="text-xs font-medium text-[var(--ink-primary)] truncate"
          >
            {displayTitle}
          </span>
        </div>

        <div className="flex items-center gap-1 shrink-0">
          <button
            type="button"
            data-testid="widget-network-toggle"
            onClick={() => void handleToggleNetwork()}
            title={allowNetwork ? '联网模式（允许外部脚本/图片/接口），点击切换离线' : '离线模式（已阻断外部请求），点击切换联网'}
            className={`px-2 py-0.5 rounded-[var(--r-micro)] border text-[11px] font-medium inline-flex items-center gap-1 transition-colors ${
              allowNetwork
                ? 'bg-[var(--status-online-bg)] text-[var(--status-ok)] border-[var(--status-ok)]/25 hover:opacity-90'
                : 'bg-[var(--bg-surface)] text-[var(--ink-secondary)] border-[var(--border-subtle)] hover:text-[var(--ink-primary)]'
            }`}
          >
            {allowNetwork ? <Globe size={11} /> : <ShieldOff size={11} />}
            <span>{allowNetwork ? '联网' : '离线'}</span>
          </button>

          <button
            type="button"
            data-testid="widget-source-toggle"
            onClick={() => setShowSource((v) => !v)}
            title={showSource ? '切换回可视化预览' : '查看 HTML 源码'}
            className={`px-1.5 py-0.5 rounded-[var(--r-micro)] text-[11px] inline-flex items-center gap-1 transition-colors ${
              showSource
                ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                : 'text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-surface)]'
            }`}
          >
            <Code2 size={11} />
            {!compact ? <span>{showSource ? '预览' : '源码'}</span> : null}
          </button>

          <button
            type="button"
            data-testid="widget-copy-btn"
            onClick={handleCopy}
            title="复制 HTML 源码"
            className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-surface)] inline-flex items-center gap-1 transition-colors"
          >
            <Icon name={copied ? 'check' : 'copy'} size={11} className={copied ? 'text-[var(--status-ok)]' : ''} />
            {!compact ? (
              <span className={copied ? 'text-[var(--status-ok)]' : ''}>{copied ? '已复制' : '复制 HTML'}</span>
            ) : null}
          </button>

          <button
            type="button"
            data-testid="widget-fullscreen-btn"
            onClick={handleFullscreen}
            title="全屏展开预览"
            className="px-1.5 py-0.5 rounded-[var(--r-micro)] text-[11px] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-surface)] inline-flex items-center gap-1 transition-colors"
          >
            <Maximize2 size={11} />
            {!compact ? <span>全屏</span> : null}
          </button>

          {extraActions}
        </div>
      </div>

      {/* Body: Source View OR Sandboxed Widget Frame */}
      {showSource ? (
        <div data-testid="widget-source-view" className="px-3 py-1 bg-[var(--bg-canvas)] max-h-[480px] overflow-y-auto">
          <CodeBlock text={html} lang="html" />
        </div>
      ) : stageErr ? (
        <div
          data-testid="widget-stage-error"
          className="px-3.5 py-3 text-xs text-[var(--status-danger)] bg-[var(--status-danger-bg)]"
        >
          {stageErr}
        </div>
      ) : hasDesktopBridge ? (
        staged ? (
          <iframe
            key={`${staged.token}:${reloadNonce}`}
            ref={iframeRef}
            data-testid="widget-iframe"
            title={displayTitle}
            src={staged.url}
            sandbox={WIDGET_IFRAME_SANDBOX}
            referrerPolicy="no-referrer"
            onLoad={pushThemeToFrame}
            style={{ height: `${height}px` }}
            className="block w-full border-0 bg-transparent transition-[height] duration-150 ease-out"
          />
        ) : (
          <div className="py-6 flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)]">
            <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
            <span>正在渲染隔离视图…</span>
          </div>
        )
      ) : (
        <iframe
          key={`fallback:${allowNetwork ? 'on' : 'off'}:${reloadNonce}`}
          ref={iframeRef}
          data-testid="widget-iframe"
          title={displayTitle}
          srcDoc={fallbackSrcDoc ?? ''}
          sandbox={WIDGET_IFRAME_SANDBOX}
          referrerPolicy="no-referrer"
          onLoad={pushThemeToFrame}
          style={{ height: `${height}px` }}
          className="block w-full border-0 bg-transparent transition-[height] duration-150 ease-out"
        />
      )}

      {!onExpandFullscreen && fullscreenOpen ? (
        <ArtifactPreviewModal
          open={fullscreenOpen}
          onClose={() => setFullscreenOpen(false)}
          inlineHtml={{ id, title: displayTitle, html, allowNetwork }}
          onAllowNetworkChange={(next) => {
            if (next !== allowNetwork) void handleToggleNetwork()
          }}
        />
      ) : null}
    </div>
  )
}
