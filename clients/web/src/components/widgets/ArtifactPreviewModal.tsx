// Full-window in-app HTML artifact & multi-file site preview modal.
// Supports Electron isolated `ut-artifact://` staging (via bridge.artifact.stageSite / stageWidget),
// browser sandboxed srcDoc fallback, version switching (v1/v2/...), live online/offline CSP toggle,
// source code inspection, print/PDF export, single-HTML or multi-file ZIP download, and OS browser fallback.
import { Code2, Download, Globe, Printer, ShieldOff } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { ArtifactBundleRes, ArtifactsRes, type Artifact, type ArtifactBundleFile } from '../../../../../protocol/api/artifacts.ts'
import { bridge, type StagedArtifact } from '../../../../shared/src/bridge.ts'
import { HTML_MAX, pullAndOpenHtml, pullBlob } from '../../../../shared/src/html/pull.ts'
import { decodeText } from '../../../../shared/src/task/diff.ts'
import { conn } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { usePresence } from '../../lib/motion.ts'
import { useTheme } from '../../lib/theme.ts'
import { CodeBlock } from '../../render/CodeBlock.tsx'
import { fmtBytes } from '../chat/attachments.ts'
import { SelectField, toast } from '../ui.tsx'
import {
  buildFallbackWidgetDoc,
  buildStoreZip,
  decodeBase64ToBytes,
  decodeBase64Utf8,
  readLiveThemeVars,
  sanitizeDownloadFilename,
  WIDGET_IFRAME_SANDBOX,
} from './widget-helpers.ts'

export type ArtifactPreviewModalProps = {
  open: boolean
  onClose: () => void
  /** Hub v0.27 versioned Artifact (multi-file site or widget). */
  artifact?: Artifact | null
  /** Optional artifact id when only an id reference is known. */
  artifactId?: string | null
  /** Optional pre-loaded versions list for the v1/v2 selector. */
  versions?: readonly Artifact[]
  /** Legacy single HTML blob from `/api/v1/blobs/:sha`. */
  blobHtml?: { sha: string; name: string; size?: number } | null
  /** Direct inline HTML widget payload (expanded from InlineWidgetFrame). */
  inlineHtml?: { id: string; title: string; html: string; allowNetwork?: boolean } | null
  /** Optional callback when user toggles allowNetwork inside the modal. */
  onAllowNetworkChange?: (next: boolean) => void
}

type LoadedPayload = {
  title: string
  entry: string
  html: string
  files: ArtifactBundleFile[]
  blobSha?: string
  size?: number
  artifact?: Artifact
}

function guessLangFromPath(filePath: string): string {
  const lower = filePath.toLowerCase()
  if (lower.endsWith('.html') || lower.endsWith('.htm')) return 'html'
  if (lower.endsWith('.css')) return 'css'
  if (lower.endsWith('.js') || lower.endsWith('.mjs')) return 'js'
  if (lower.endsWith('.ts') || lower.endsWith('.tsx')) return 'ts'
  if (lower.endsWith('.json')) return 'json'
  if (lower.endsWith('.svg') || lower.endsWith('.xml')) return 'xml'
  if (lower.endsWith('.md')) return 'markdown'
  return 'text'
}

function triggerBlobDownload(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob)
  try {
    const el = document.createElement('a')
    el.href = url
    el.download = filename
    el.rel = 'noopener'
    document.body.appendChild(el)
    el.click()
    el.remove()
  } finally {
    window.setTimeout(() => URL.revokeObjectURL(url), 1000)
  }
}

export function ArtifactPreviewModal({
  open,
  onClose,
  artifact = null,
  artifactId = null,
  versions: initialVersions,
  blobHtml = null,
  inlineHtml = null,
  onAllowNetworkChange,
}: ArtifactPreviewModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null)
  const iframeRef = useRef<HTMLIFrameElement>(null)
  const stagedTokenRef = useRef<string | null>(null)
  const { mounted } = usePresence(open, 200)
  const { resolved: resolvedTheme } = useTheme()

  const rootArtifactId = artifact?.id ?? artifactId ?? null
  const [selectedId, setSelectedId] = useState<string | null>(rootArtifactId)
  const [versions, setVersions] = useState<Artifact[]>(() =>
    initialVersions ? [...initialVersions] : artifact ? [artifact] : [],
  )
  const [allowNetwork, setAllowNetwork] = useState<boolean>(() => {
    if (inlineHtml?.allowNetwork !== undefined) return inlineHtml.allowNetwork
    if (artifact?.allow_network !== undefined) return artifact.allow_network
    return true
  })
  const [showSource, setShowSource] = useState(false)
  const [selectedSourcePath, setSelectedSourcePath] = useState<string>('')
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [payload, setPayload] = useState<LoadedPayload | null>(null)
  const [staged, setStaged] = useState<StagedArtifact | null>(null)
  const [reloadNonce, setReloadNonce] = useState(0)
  const [extBusy, setExtBusy] = useState(false)
  const [extErr, setExtErr] = useState<string | null>(null)

  const revokeCurrent = useCallback(() => {
    const tok = stagedTokenRef.current
    stagedTokenRef.current = null
    if (tok && bridge?.artifact?.revoke) {
      void bridge.artifact.revoke(tok).catch(() => {})
    }
  }, [])

  // Sync native <dialog> top-layer open state.
  useEffect(() => {
    const d = dialogRef.current
    if (!d) return
    if (open && !d.open) d.showModal()
    else if (!open && d.open) d.close()
  }, [open])

  // Reset modal selection when target changes or modal re-opens.
  useEffect(() => {
    if (!open) {
      revokeCurrent()
      setStaged(null)
      return
    }
    setSelectedId(rootArtifactId)
    setShowSource(false)
    setExtErr(null)
    if (initialVersions && initialVersions.length > 0) {
      setVersions([...initialVersions].sort((a, b) => b.version - a.version))
    } else if (artifact) {
      setVersions([artifact])
    } else {
      setVersions([])
    }
    if (inlineHtml?.allowNetwork !== undefined) setAllowNetwork(inlineHtml.allowNetwork)
    else if (artifact?.allow_network !== undefined) setAllowNetwork(artifact.allow_network)
    else setAllowNetwork(true)
  }, [open, rootArtifactId, artifact, initialVersions, inlineHtml?.id, inlineHtml?.allowNetwork, blobHtml?.sha, revokeCurrent])

  // Fetch sibling artifact versions (`v1/v2/...`) by name when previewing a Hub Artifact.
  useEffect(() => {
    if (!open || !artifact?.name) return
    if (initialVersions && initialVersions.length > 1) return
    let alive = true
    void conn
      .request('GET', '/api/v1/artifacts', { query: { name: artifact.name, limit: '25' } })
      .then((res) => {
        if (!alive || res.status !== 200) return
        const parsed = ArtifactsRes.safeParse(res.body)
        if (!parsed.success) return
        const sorted = [...parsed.data.artifacts].sort((a, b) => b.version - a.version)
        if (sorted.length > 0) setVersions(sorted)
      })
      .catch(() => {})
    return () => {
      alive = false
    }
  }, [open, artifact?.name, initialVersions])

  // Load payload (Hub bundle, legacy blob, or inline HTML) and stage into isolated `ut-artifact://` when on Electron.
  useEffect(() => {
    if (!open) return
    let alive = true
    setLoading(true)
    setError(null)
    setExtErr(null)
    revokeCurrent()
    setStaged(null)

    const load = async () => {
      try {
        if (selectedId) {
          const res = await conn.request('GET', `/api/v1/artifacts/${encodeURIComponent(selectedId)}/bundle`)
          if (!alive) return
          if (res.status !== 200) {
            const msg = (res.body as { error?: string } | null)?.error
            throw new Error(msg ? `拉取产物失败（${res.status}）：${msg}` : `拉取产物失败（${res.status}）`)
          }
          const bundle = ArtifactBundleRes.parse(res.body)
          const entryFile = bundle.files.find((f) => f.path === bundle.entry) ?? bundle.files[0]
          const htmlText = bundle.html ?? (entryFile ? decodeBase64Utf8(entryFile.data_b64) : '')
          const nextAllowNet = bundle.artifact.allow_network
          const loaded: LoadedPayload = {
            title: bundle.artifact.title?.trim() || bundle.artifact.name,
            entry: bundle.entry,
            html: htmlText,
            files: bundle.files,
            blobSha: bundle.artifact.blob_sha,
            size: bundle.artifact.size,
            artifact: bundle.artifact,
          }
          setPayload(loaded)
          setSelectedSourcePath(bundle.entry || bundle.files[0]?.path || 'index.html')
          setAllowNetwork(nextAllowNet)

          if (bridge?.artifact?.stageSite && bundle.files.length > 0) {
            const st = await bridge.artifact.stageSite({
              id: bundle.artifact.id,
              version: bundle.artifact.version,
              entry: bundle.entry,
              files: bundle.files.map((f) => ({ path: f.path, base64: f.data_b64, mime: f.mime })),
              allowNetwork: nextAllowNet,
            })
            if (!alive) {
              void bridge.artifact.revoke(st.token).catch(() => {})
              return
            }
            stagedTokenRef.current = st.token
            setStaged(st)
          }
          setLoading(false)
          return
        }

        if (blobHtml) {
          const pulled = await pullBlob(blobHtml.sha, HTML_MAX, {
            request: (m, p, o) => conn.request(m, p, o),
          })
          if (!alive) return
          if (!pulled.ok) throw new Error(pulled.error)
          const htmlText = decodeText(pulled.bytes)
          const loaded: LoadedPayload = {
            title: blobHtml.name,
            entry: 'index.html',
            html: htmlText,
            files: [],
            blobSha: blobHtml.sha,
            size: pulled.bytes.byteLength,
          }
          setPayload(loaded)
          setSelectedSourcePath('index.html')

          if (bridge?.artifact?.stageSite) {
            const st = await bridge.artifact.stageSite({
              id: `blob-${blobHtml.sha.slice(0, 16)}`,
              entry: 'index.html',
              files: [{ path: 'index.html', bytes: pulled.bytes, mime: 'text/html; charset=utf-8' }],
              allowNetwork,
            })
            if (!alive) {
              void bridge.artifact.revoke(st.token).catch(() => {})
              return
            }
            stagedTokenRef.current = st.token
            setStaged(st)
          }
          setLoading(false)
          return
        }

        if (inlineHtml) {
          const loaded: LoadedPayload = {
            title: inlineHtml.title || '交互视图',
            entry: 'index.html',
            html: inlineHtml.html,
            files: [],
            size: new TextEncoder().encode(inlineHtml.html).byteLength,
          }
          setPayload(loaded)
          setSelectedSourcePath('index.html')

          if (bridge?.artifact?.stageWidget) {
            const themeVars = readLiveThemeVars(resolvedTheme)
            const st = await bridge.artifact.stageWidget({
              id: `${inlineHtml.id}:modal`,
              html: inlineHtml.html,
              themeVars,
              theme: resolvedTheme,
              allowNetwork,
            })
            if (!alive) {
              void bridge.artifact.revoke(st.token).catch(() => {})
              return
            }
            stagedTokenRef.current = st.token
            setStaged(st)
          }
          setLoading(false)
          return
        }

        setPayload(null)
        setLoading(false)
      } catch (e) {
        if (!alive) return
        setError(e instanceof Error ? e.message : '加载预览失败')
        setLoading(false)
      }
    }

    void load()
    return () => {
      alive = false
      revokeCurrent()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, selectedId, blobHtml?.sha, inlineHtml?.id, inlineHtml?.html, revokeCurrent])

  // Sync live theme changes to widget/iframe when theme switches while modal is open.
  useEffect(() => {
    if (!open || !iframeRef.current?.contentWindow) return
    const themeVars = readLiveThemeVars(resolvedTheme)
    iframeRef.current.contentWindow.postMessage(
      { type: 'ut:widget-theme', theme: resolvedTheme, themeVars },
      '*',
    )
  }, [open, resolvedTheme])

  const fallbackSrcDoc = useMemo(() => {
    if (!payload?.html || staged) return null
    const themeVars = readLiveThemeVars(resolvedTheme)
    return buildFallbackWidgetDoc(payload.html, themeVars, {
      id: inlineHtml?.id ? `${inlineHtml.id}:modal` : selectedId ?? blobHtml?.sha ?? 'artifact',
      theme: resolvedTheme,
      allowNetwork,
    })
  }, [payload?.html, staged, resolvedTheme, inlineHtml?.id, selectedId, blobHtml?.sha, allowNetwork])

  const handleToggleNetwork = async () => {
    const next = !allowNetwork
    setAllowNetwork(next)
    onAllowNetworkChange?.(next)

    if (stagedTokenRef.current && bridge?.artifact?.setNetwork) {
      await bridge.artifact.setNetwork(stagedTokenRef.current, next).catch(() => false)
      setReloadNonce((n) => n + 1)
    }
    if (selectedId) {
      void conn
        .request('PATCH', `/api/v1/artifacts/${encodeURIComponent(selectedId)}`, {
          body: { allow_network: next },
        })
        .catch(() => {})
    }
  }

  const handlePrint = () => {
    const win = iframeRef.current?.contentWindow
    if (!win) return
    try {
      win.focus()
      win.print()
    } catch {
      // Sandboxed opaque iframe without allow-same-origin: signal the frame's print handler.
      win.postMessage({ type: 'ut:artifact-print' }, '*')
    }
  }

  const handleDownload = () => {
    if (!payload) return
    const versionSuffix = payload.artifact ? `-v${payload.artifact.version}` : ''
    if (payload.files.length > 1) {
      const zipBytes = buildStoreZip(
        payload.files.map((f) => ({ path: f.path, bytes: decodeBase64ToBytes(f.data_b64) })),
      )
      const copy = new Uint8Array(zipBytes.byteLength)
      copy.set(zipBytes)
      triggerBlobDownload(
        new Blob([copy], { type: 'application/zip' }),
        sanitizeDownloadFilename(`${payload.title}${versionSuffix}`, '.zip'),
      )
      toast.success('已开始下载站点源码包（ZIP）')
      return
    }
    triggerBlobDownload(
      new Blob([payload.html], { type: 'text/html; charset=utf-8' }),
      sanitizeDownloadFilename(`${payload.title}${versionSuffix}`, '.html'),
    )
    toast.success('已开始下载 HTML 源码')
  }

  const handleOpenExternal = async () => {
    const sha = payload?.blobSha ?? blobHtml?.sha
    if (!sha || extBusy) return
    setExtBusy(true)
    setExtErr(null)
    const r = await pullAndOpenHtml(
      { sha, name: payload?.title || blobHtml?.name || 'artifact.html', size: payload?.size ?? blobHtml?.size ?? 0 },
      { request: (m, p, o) => conn.request(m, p, o), open: bridge?.html?.open },
    )
    setExtBusy(false)
    if (!r.ok) setExtErr(r.error)
  }

  const activeSourceContent = useMemo(() => {
    if (!payload) return ''
    if (payload.files.length > 0) {
      const found = payload.files.find((f) => f.path === selectedSourcePath) ?? payload.files[0]
      if (!found) return payload.html
      if (found.path === payload.entry && payload.html) return payload.html
      return decodeBase64Utf8(found.data_b64)
    }
    return payload.html
  }, [payload, selectedSourcePath])

  const displayTitle =
    payload?.title ||
    artifact?.title ||
    artifact?.name ||
    blobHtml?.name ||
    inlineHtml?.title ||
    'HTML 产物预览'
  const canOpenExternal = Boolean(payload?.blobSha || blobHtml?.sha)

  return (
    <dialog
      ref={dialogRef}
      closedby="any"
      aria-label={displayTitle}
      data-testid="artifact-preview-modal"
      className="ut-dialog ut-dialog-scale m-auto w-[min(1280px,calc(100vw-32px))] h-[min(860px,calc(100vh-32px))]"
      onClose={onClose}
      onClick={(e) => {
        if (e.target !== dialogRef.current || !dialogRef.current.open) return
        const r = dialogRef.current.getBoundingClientRect()
        if (e.clientY < r.top || e.clientY > r.bottom || e.clientX < r.left || e.clientX > r.right) onClose()
      }}
    >
      {mounted ? (
        <div className="ut-card h-full flex flex-col overflow-hidden">
          {/* Header Toolbar */}
          <div className="px-4 py-2.5 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center justify-between gap-3 flex-wrap shrink-0">
            <div className="flex items-center gap-2.5 min-w-0 flex-1">
              <div className="w-7 h-7 rounded-[var(--r-inset)] bg-[var(--accent-soft)] text-[var(--accent)] flex items-center justify-center shrink-0">
                <Icon name="sparkle" size={14} />
              </div>
              <div className="min-w-0">
                <div className="flex items-center gap-2 min-w-0">
                  <h3 className="text-sm font-semibold text-[var(--ink-primary)] truncate">{displayTitle}</h3>
                  {payload?.files.length && payload.files.length > 1 ? (
                    <span className="px-1.5 py-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] text-[11px] text-[var(--ink-secondary)] ut-num shrink-0">
                      {payload.files.length} 个文件
                    </span>
                  ) : null}
                  {typeof payload?.size === 'number' && payload.size > 0 ? (
                    <span className="text-[11px] text-[var(--ink-tertiary)] ut-num shrink-0">
                      {fmtBytes(payload.size)}
                    </span>
                  ) : null}
                </div>
                <div className="text-[11px] text-[var(--ink-tertiary)] truncate">
                  {staged ? '隔离沙箱 ut-artifact:// · 独立源渲染' : '隔离沙箱预览（无宿主权限）'}
                  {payload?.entry ? ` · ${payload.entry}` : ''}
                </div>
              </div>
            </div>

            <div className="flex items-center gap-1.5 flex-wrap shrink-0">
              {versions.length > 1 && selectedId ? (
                <SelectField
                  value={selectedId}
                  onChange={setSelectedId}
                  ariaLabel="切换产物版本"
                  className="w-[104px]"
                >
                  {versions.map((v) => (
                    <option key={v.id} value={v.id}>
                      v{v.version}
                    </option>
                  ))}
                </SelectField>
              ) : null}

              <button
                type="button"
                data-testid="artifact-modal-network-toggle"
                onClick={() => void handleToggleNetwork()}
                title={allowNetwork ? '当前允许加载外部脚本/图片/接口，点击切换离线' : '当前已阻断外部网络请求，点击切换联网'}
                className={`px-2.5 py-1 rounded-[var(--r-btn)] border text-xs font-medium inline-flex items-center gap-1.5 transition-colors ${
                  allowNetwork
                    ? 'bg-[var(--status-online-bg)] text-[var(--status-ok)] border-[var(--status-ok)]/25 hover:opacity-90'
                    : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)] border-[var(--border-subtle)] hover:text-[var(--ink-primary)]'
                }`}
              >
                {allowNetwork ? <Globe size={12} /> : <ShieldOff size={12} />}
                <span>{allowNetwork ? '联网' : '离线'}</span>
              </button>

              <button
                type="button"
                data-testid="artifact-modal-source-toggle"
                onClick={() => setShowSource((v) => !v)}
                disabled={!payload}
                className={`ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1.5 ${
                  showSource ? 'border-[var(--accent)]/50 text-[var(--accent)]' : ''
                }`}
              >
                <Code2 size={12} />
                <span>{showSource ? '返回预览' : '查看源码'}</span>
              </button>

              <button
                type="button"
                data-testid="artifact-modal-print-btn"
                onClick={handlePrint}
                disabled={loading || !payload || showSource}
                title="打印或导出为 PDF"
                className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1.5"
              >
                <Printer size={12} />
                <span>打印 / PDF</span>
              </button>

              <button
                type="button"
                data-testid="artifact-modal-download-btn"
                onClick={handleDownload}
                disabled={!payload}
                className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1.5"
              >
                <Download size={12} />
                <span>{payload && payload.files.length > 1 ? '下载 ZIP' : '下载 HTML'}</span>
              </button>

              {canOpenExternal ? (
                <button
                  type="button"
                  data-testid="artifact-modal-external-btn"
                  disabled={extBusy}
                  onClick={() => void handleOpenExternal()}
                  className="ut-btn-ghost px-2.5 py-1 text-xs inline-flex items-center gap-1"
                  title="在系统默认浏览器中打开"
                >
                  <Icon name="external" size={12} />
                  <span>{extBusy ? '打开中…' : '系统浏览器'}</span>
                </button>
              ) : null}

              <button
                type="button"
                aria-label="关闭全屏预览"
                data-testid="artifact-modal-close"
                onClick={onClose}
                className="p-1.5 rounded-[var(--r-inset)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)]"
              >
                <Icon name="close" size={15} />
              </button>
            </div>
          </div>

          {extErr ? (
            <div className="px-4 py-1.5 bg-[var(--status-danger-bg)] border-b border-[var(--status-danger)]/20 text-xs text-[var(--status-danger)] shrink-0">
              {extErr}
            </div>
          ) : null}

          {/* Body Area */}
          <div className="flex-1 min-h-0 flex flex-col bg-[var(--bg-canvas)] overflow-hidden">
            {loading ? (
              <div className="flex-1 flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)]">
                <span className="w-2 h-2 rounded-full bg-[var(--accent)] animate-pulse" />
                <span>正在准备隔离渲染环境…</span>
              </div>
            ) : error ? (
              <div className="flex-1 flex flex-col items-center justify-center p-6 text-center gap-3">
                <div className="text-sm font-medium text-[var(--status-danger)]">预览加载失败</div>
                <div className="text-xs text-[var(--ink-secondary)] max-w-md break-words">{error}</div>
                {canOpenExternal ? (
                  <button
                    type="button"
                    onClick={() => void handleOpenExternal()}
                    className="ut-btn-primary px-3 py-1.5 text-xs inline-flex items-center gap-1.5"
                  >
                    <Icon name="external" size={12} />
                    <span>改为在系统浏览器打开</span>
                  </button>
                ) : null}
              </div>
            ) : showSource && payload ? (
              <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
                {payload.files.length > 1 ? (
                  <div className="px-3 py-2 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center gap-1.5 overflow-x-auto shrink-0">
                    {payload.files.map((f) => {
                      const active = f.path === selectedSourcePath
                      return (
                        <button
                          key={f.path}
                          type="button"
                          onClick={() => setSelectedSourcePath(f.path)}
                          className={`px-2.5 py-1 rounded-[var(--r-micro)] font-mono text-xs whitespace-nowrap transition-colors ${
                            active
                              ? 'bg-[var(--accent-soft)] text-[var(--accent)] font-medium'
                              : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                          }`}
                        >
                          {f.path}
                        </button>
                      )
                    })}
                  </div>
                ) : null}
                <div className="flex-1 overflow-y-auto px-4 py-2">
                  <CodeBlock text={activeSourceContent} lang={guessLangFromPath(selectedSourcePath || 'index.html')} />
                </div>
              </div>
            ) : staged ? (
              <iframe
                key={`${staged.token}:${reloadNonce}`}
                ref={iframeRef}
                title={displayTitle}
                src={staged.url}
                sandbox={WIDGET_IFRAME_SANDBOX}
                referrerPolicy="no-referrer"
                className="w-full h-full border-0 bg-[var(--bg-surface)]"
              />
            ) : fallbackSrcDoc ? (
              <iframe
                key={`fallback:${allowNetwork ? 'on' : 'off'}:${reloadNonce}`}
                ref={iframeRef}
                title={displayTitle}
                srcDoc={fallbackSrcDoc}
                sandbox={WIDGET_IFRAME_SANDBOX}
                referrerPolicy="no-referrer"
                className="w-full h-full border-0 bg-[var(--bg-surface)]"
              />
            ) : (
              <div className="flex-1 flex items-center justify-center text-xs text-[var(--ink-tertiary)]">
                暂无可预览的 HTML 内容
              </div>
            )}
          </div>
        </div>
      ) : null}
    </dialog>
  )
}
