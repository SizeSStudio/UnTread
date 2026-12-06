import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react'
import type { ChartData } from '../../../../../protocol/api/entities.ts'
import { Icon } from '../../lib/icons.tsx'
import { useTheme } from '../../lib/theme.ts'
import '../../styles/lens-share.css'
import {
  CLIPBOARD_FALLBACK_HINT,
  buildShareCardFilename,
  copyCanvasToClipboard,
  downloadShareCardPng,
  renderShareCardToCanvas,
  sanitizeSharePayload,
  type ShareCardMirrorHypothesis,
  type ShareCardTheme,
} from './share-card-canvas.ts'

export type ShareLensCardModalProps = {
  open: boolean
  onClose: () => void
  chart?: ChartData | null
  title?: string
  question?: string | null
  notices?: string[]
  frozenHash?: string | null
  revisitNote?: string | null
  mirrorHypotheses?: ShareCardMirrorHypothesis[]
  /** Optional initial card theme override (defaults to current resolved app theme). */
  defaultTheme?: ShareCardTheme
}

type FeedbackState = {
  tone: 'idle' | 'ok' | 'warn'
  message: string
}

/**
 * Restrained Porcelain-Slate modal dialog for 100% local, privacy-stripped PNG share card export.
 * Renders directly onto an HTML5 Canvas 2D surface and exports via Electron CSP-safe `blob:` URLs.
 */
export function ShareLensCardModal({
  open,
  onClose,
  chart,
  title,
  question,
  notices,
  frozenHash,
  revisitNote,
  mirrorHypotheses,
  defaultTheme,
}: ShareLensCardModalProps) {
  const titleId = useId()
  const { resolved: appTheme } = useTheme()
  const canvasRef = useRef<HTMLCanvasElement | null>(null)

  const resolvedQuestion = useMemo(() => {
    const q = question?.trim()
    if (q) return q
    if (chart?.kind === 'liuyao' && chart.question?.trim()) return chart.question.trim()
    return ''
  }, [question, chart])

  const hasQuestion = resolvedQuestion.length > 0
  const hasRevisitNote = Boolean(revisitNote?.trim())

  const [theme, setTheme] = useState<ShareCardTheme>(() => defaultTheme ?? appTheme)
  // Privacy default: question text is strictly OFF until the user explicitly checks the box.
  const [includeQuestion, setIncludeQuestion] = useState(false)
  const [includeRevisit, setIncludeRevisit] = useState(() => hasRevisitNote)
  const [exporting, setExporting] = useState(false)
  const [copying, setCopying] = useState(false)
  const [feedback, setFeedback] = useState<FeedbackState>({ tone: 'idle', message: '' })
  const [dimensions, setDimensions] = useState<{ w: number; h: number } | null>(null)

  // Reset opt-in privacy defaults whenever modal opens fresh.
  useEffect(() => {
    if (!open) return
    setTheme(defaultTheme ?? appTheme)
    setIncludeQuestion(false)
    setIncludeRevisit(hasRevisitNote)
    setFeedback({ tone: 'idle', message: '' })
  }, [open, defaultTheme, appTheme, hasRevisitNote])

  // Close on Escape key while open.
  useEffect(() => {
    if (!open) return
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        onClose()
      }
    }
    window.addEventListener('keydown', handleKeyDown)
    return () => window.removeEventListener('keydown', handleKeyDown)
  }, [open, onClose])

  const payload = useMemo(
    () =>
      sanitizeSharePayload(
        {
          chart,
          title,
          question: resolvedQuestion || null,
          notices,
          frozenHash,
          revisitNote,
          mirrorHypotheses,
        },
        {
          includeQuestion: hasQuestion && includeQuestion,
          includeRevisit: hasRevisitNote && includeRevisit,
        },
      ),
    [
      chart,
      title,
      resolvedQuestion,
      notices,
      frozenHash,
      revisitNote,
      mirrorHypotheses,
      hasQuestion,
      includeQuestion,
      hasRevisitNote,
      includeRevisit,
    ],
  )

  const filename = useMemo(() => buildShareCardFilename(payload), [payload])

  // Re-draw Canvas 2D preview immediately on open, payload, or theme change.
  useEffect(() => {
    if (!open) return
    const canvas = canvasRef.current
    if (!canvas) return
    try {
      const result = renderShareCardToCanvas(canvas, payload, { theme, scale: 2 })
      setDimensions({ w: result.pixelWidth, h: result.pixelHeight })
    } catch {
      setFeedback({ tone: 'warn', message: '预览绘制失败，请重试' })
    }
  }, [open, payload, theme])

  const handleSavePng = useCallback(async () => {
    const canvas = canvasRef.current
    if (!canvas || exporting) return
    setExporting(true)
    setFeedback({ tone: 'idle', message: '' })
    try {
      // Ensure canvas is freshly rendered with latest options right before export.
      renderShareCardToCanvas(canvas, payload, { theme, scale: 2 })
      const res = await downloadShareCardPng(canvas, filename)
      setFeedback({ tone: 'ok', message: `已保存 ${res.filename}` })
    } catch {
      setFeedback({ tone: 'warn', message: '保存图片失败，请重试' })
    } finally {
      setExporting(false)
    }
  }, [canvasRef, exporting, payload, theme, filename])

  const handleCopyImage = useCallback(async () => {
    const canvas = canvasRef.current
    if (!canvas || copying) return
    setCopying(true)
    setFeedback({ tone: 'idle', message: '' })
    try {
      renderShareCardToCanvas(canvas, payload, { theme, scale: 2 })
      const res = await copyCanvasToClipboard(canvas)
      if (res.ok) {
        setFeedback({ tone: 'ok', message: '已复制图片到剪贴板' })
      } else {
        setFeedback({ tone: 'warn', message: res.reason ?? CLIPBOARD_FALLBACK_HINT })
      }
    } finally {
      setCopying(false)
    }
  }, [canvasRef, copying, payload, theme])

  if (!open) return null

  return (
    <div
      className="ut-share-backdrop"
      data-testid="share-card-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose()
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="ut-share-dialog"
        data-testid="share-card-modal"
      >
        <header className="ut-share-header">
          <div className="ut-share-title-group">
            <h2 id={titleId} className="ut-share-title">
              生成本地分享卡片
            </h2>
            <p className="ut-share-subtitle">100% 本机高清绘制 · 不经云端</p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭分享卡片弹窗"
            className="ut-share-close"
            data-testid="share-card-close"
          >
            <Icon name="close" size={16} />
          </button>
        </header>

        <div className="ut-share-body">
          {/* Live scaled high-DPI Canvas preview */}
          <div className="ut-share-preview-stage" data-testid="share-card-preview-stage">
            <div className="ut-share-canvas-frame">
              <canvas
                ref={canvasRef}
                className="ut-share-canvas"
                aria-label={`${payload.title} 分享卡片预览`}
                data-testid="share-card-canvas"
                data-theme={theme}
                data-kind={payload.kind}
              />
            </div>
            <div className="ut-share-preview-meta">
              {dimensions
                ? `2× 高清 PNG · ${dimensions.w} × ${dimensions.h} px`
                : '2× 高清 PNG · 本地实时预览'}
            </div>
          </div>

          {/* Controls sidebar */}
          <aside className="ut-share-controls" data-testid="share-card-controls">
            {/* Strict privacy stripping assurance badge */}
            <div className="ut-share-privacy-badge" data-testid="share-card-privacy-badge">
              <Icon name="shield" size={15} className="ut-share-privacy-icon" />
              <span>已自动剥离出生日期、时辰、城市与个人身份信息</span>
            </div>

            {/* Theme toggle: Light 素瓷浅色 / Dark 寒山深色 */}
            <div className="ut-share-section">
              <span className="ut-share-section-label">卡片纸色</span>
              <div
                className="ut-share-theme-seg"
                role="group"
                aria-label="卡片主题切换"
                data-testid="share-card-theme-toggle"
              >
                <button
                  type="button"
                  className="ut-share-theme-btn"
                  aria-pressed={theme === 'light'}
                  data-active={theme === 'light' ? 'true' : 'false'}
                  data-testid="share-card-theme-light"
                  onClick={() => setTheme('light')}
                >
                  <Icon name="sun" size={13} />
                  <span>素瓷浅色</span>
                </button>
                <button
                  type="button"
                  className="ut-share-theme-btn"
                  aria-pressed={theme === 'dark'}
                  data-active={theme === 'dark' ? 'true' : 'false'}
                  data-testid="share-card-theme-dark"
                  onClick={() => setTheme('dark')}
                >
                  <Icon name="moon" size={13} />
                  <span>寒山深色</span>
                </button>
              </div>
            </div>

            {/* Explicit opt-in toggles */}
            {(hasQuestion || hasRevisitNote) ? (
              <div className="ut-share-section">
                <span className="ut-share-section-label">附带内容</span>
                <div className="ut-share-toggle-list">
                  {hasQuestion ? (
                    <label
                      className="ut-share-checkbox-row"
                      data-testid="share-card-include-question-row"
                    >
                      <input
                        type="checkbox"
                        checked={includeQuestion}
                        onChange={(e) => setIncludeQuestion(e.target.checked)}
                        data-testid="share-card-include-question"
                      />
                      <span className="ut-share-checkbox-copy">
                        <span className="ut-share-checkbox-label">附带所问问题</span>
                        <span className="ut-share-checkbox-hint">
                          默认关闭，勾选后才会将提问内容绘入卡片
                        </span>
                      </span>
                    </label>
                  ) : null}

                  {hasRevisitNote ? (
                    <label
                      className="ut-share-checkbox-row"
                      data-testid="share-card-include-revisit-row"
                    >
                      <input
                        type="checkbox"
                        checked={includeRevisit}
                        onChange={(e) => setIncludeRevisit(e.target.checked)}
                        data-testid="share-card-include-revisit"
                      />
                      <span className="ut-share-checkbox-copy">
                        <span className="ut-share-checkbox-label">附带事后回看对照</span>
                        <span className="ut-share-checkbox-hint">
                          呈现冻结原话与事后回看笔记对照
                        </span>
                      </span>
                    </label>
                  ) : null}
                </div>
              </div>
            ) : null}

            {/* Frozen verification seal summary when present */}
            {payload.frozenSeal ? (
              <div className="ut-share-section">
                <span className="ut-share-section-label">存证印记</span>
                <div className="ut-share-seal-summary" data-testid="share-card-frozen-seal">
                  <Icon name="shield" size={12} />
                  <span>{payload.frozenSeal}</span>
                </div>
              </div>
            ) : null}

            {/* Primary Save PNG + Secondary Copy Image buttons */}
            <div className="ut-share-actions">
              <button
                type="button"
                className="ut-btn-primary ut-share-btn"
                onClick={handleSavePng}
                disabled={exporting}
                data-testid="share-card-save-png"
              >
                <Icon name="arrowDown" size={14} />
                <span>{exporting ? '正在生成 PNG…' : '保存 PNG 图片'}</span>
              </button>

              <button
                type="button"
                className="ut-btn-sec ut-share-btn"
                onClick={handleCopyImage}
                disabled={copying}
                data-testid="share-card-copy-image"
              >
                <Icon name={feedback.tone === 'ok' && feedback.message.includes('复制') ? 'check' : 'copy'} size={14} />
                <span>{copying ? '正在复制…' : '复制图片'}</span>
              </button>

              <p
                role="status"
                aria-live="polite"
                className="ut-share-feedback"
                data-tone={feedback.tone}
                data-testid="share-card-feedback"
              >
                {feedback.message}
              </p>
            </div>
          </aside>
        </div>
      </div>
    </div>
  )
}
