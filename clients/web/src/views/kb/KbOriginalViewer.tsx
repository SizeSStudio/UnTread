// Right Pane: Safe Full-Format Original Viewer + Lossless AI Session Drawer + Version & Governance Bar.
// Enforces AGENTS.md & Nginx CSP invariants:
// - Markdown / TXT / CSV / Feishu Snapshot -> pure React AST (<Markdown>) + PageIndex outline + raw view
// - PDF -> chunked decompress=0 Blob + URL.createObjectURL (always revoked on cleanup!) + mobile open/download fallback
// - HTML -> Electron `bridge.artifact.stageSite` (`ut-artifact://`) OR Browser `<iframe sandbox="" srcDoc={withStrictMetaCsp(html)}>`
// - DOCX / DOC / PPTX / PPT / XLSX / XLS -> structured text + PageIndex outline + on-demand 「原版排版 (PDF)」 (`?preview=pdf`) toggle + download original
// - AI Session (`session_digest`) -> compact digest default + 「展开完整原始对话」 pulling `.jsonl.gz` via
//   decompress=0 + DecompressionStream("gzip") (falling back to <=4 MiB decompress=1) with 50 turns/page pagination.
import {
  Archive,
  ChevronLeft,
  ChevronRight,
  Code2,
  Download,
  ExternalLink,
  FileText,
  Globe,
  History,
  Layers,
  ListTree,
  MessageSquareText,
  Pin,
  RotateCcw,
  ShieldOff,
  SlidersHorizontal,
  Table2,
  Terminal,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  KbDocRes,
  type DocClass,
  type KbDocMetaReq,
  type KbDocMetaRes,
  type KbDocVersion,
  type RuleMatchField,
} from '../../../../../protocol/api/kb.ts'
import { bridge, type StagedArtifact } from '../../../../shared/src/bridge.ts'
import { parseMarkdown } from '../../../../shared/src/render/md.ts'
import { SelectField, Switch, toast } from '../../components/ui.tsx'
import { conn, useConn, w5 } from '../../conn/client.ts'
import { Icon } from '../../lib/icons.tsx'
import { matterStatusMeta } from '../../lib/matter-detail.ts'
import { CodeBlock } from '../../render/CodeBlock.tsx'
import { Markdown } from '../../render/Markdown.tsx'
import {
  classifyViewerFormat,
  classificationSourceLabel,
  createOfficePdfPreviewController,
  decodeUtf8Bytes,
  DOC_CLASS_LIST,
  docClassLabel,
  docKindLabel,
  filterSessionTurns,
  formatEntityDisplayName,
  formatFileSize,
  formatRelativeTimeZh,
  groupEntitiesForTree,
  gunzipBytesToText,
  inferSuggestedRule,
  isMobilePdfBrowser,
  KB_BROWSER_HTML_SANDBOX,
  KB_DESKTOP_ARTIFACT_SANDBOX,
  LIFECYCLE_META,
  OFFICE_PREVIEW_UNAVAILABLE_NOTICE,
  paginateSessionTurns,
  parseCsvPreview,
  parseOnlineSnapshot,
  parseRawSessionJsonl,
  pullKbOriginal,
  relationTypeLabel,
  RULE_MATCH_FIELD_OPTIONS,
  SERVER_DECOMPRESS_PREVIEW_CAP,
  SESSION_TURNS_PER_PAGE,
  validateRulePattern,
  withStrictMetaCsp,
  type OfficePdfPreviewController,
  type ParsedSessionTranscript,
  type SessionTurn,
  type WikiEntityCard,
} from './kb-helpers.ts'

function triggerSafeBlobDownload(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob)
  try {
    const link = document.createElement('a')
    link.href = url
    link.download = filename
    link.rel = 'noopener'
    document.body.appendChild(link)
    link.click()
    link.remove()
  } finally {
    window.setTimeout(() => URL.revokeObjectURL(url), 1500)
  }
}

function versionOptionValue(v: KbDocVersion): string {
  return `${v.source}:${v.artifact_id}:${v.blob_sha256}`
}

// ── Lossless Raw Session Turn Card (preserves 100% code blocks, diffs, stderr, tool calls/outputs) ───────────

function RawSessionTurnCard({ turn }: { turn: SessionTurn }) {
  const [expandedBlocks, setExpandedBlocks] = useState<Record<number, boolean>>({})
  const mdTree = useMemo(() => (turn.text ? parseMarkdown(turn.text) : null), [turn.text])

  const roleLabel =
    turn.role === 'user'
      ? '我说'
      : turn.role === 'assistant'
        ? '助手回复'
        : turn.role === 'tool'
          ? '工具输出'
          : '系统记录'

  const roleTone =
    turn.role === 'user'
      ? 'bg-[var(--accent-soft)] text-[var(--accent)]'
      : turn.role === 'tool'
        ? 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
        : turn.role === 'system'
          ? 'bg-[var(--status-pending-bg)] text-[var(--status-warn)]'
          : 'bg-[var(--status-online-bg)] text-[var(--status-ok)]'

  return (
    <article
      data-testid={`kb-session-turn-${turn.index}`}
      className="ut-card p-3.5 flex flex-col gap-2"
    >
      <div className="flex items-center justify-between gap-2 text-xs">
        <div className="flex items-center gap-2">
          <span className="font-mono text-[11px] text-[var(--ink-tertiary)] ut-num">#{turn.index}</span>
          <span className={`px-2 py-0.5 rounded-full text-[11px] font-medium ${roleTone}`}>{roleLabel}</span>
        </div>
        {turn.timestamp ? (
          <span className="font-mono text-[11px] text-[var(--ink-tertiary)] ut-num">{turn.timestamp}</span>
        ) : null}
      </div>

      {mdTree ? (
        <div className="text-[13px]">
          <Markdown tree={mdTree} />
        </div>
      ) : null}

      {turn.blocks.length > 0 ? (
        <div className="flex flex-col gap-1.5">
          {turn.blocks.map((blk, bIdx) => {
            const isLong = blk.content.length > 600 || blk.content.split('\n').length > 12
            const open = expandedBlocks[bIdx] ?? !isLong
            const badge =
              blk.kind === 'tool_call'
                ? '调用'
                : blk.kind === 'stderr'
                  ? '错误输出'
                  : blk.kind === 'thinking'
                    ? '思考'
                    : '结果'
            return (
              <div
                key={bIdx}
                className={`rounded-[var(--r-inset)] border overflow-hidden ${
                  blk.isError
                    ? 'border-[var(--status-danger)]/35 bg-[var(--status-danger-bg)]/35'
                    : 'border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55'
                }`}
              >
                <button
                  type="button"
                  onClick={() => setExpandedBlocks((prev) => ({ ...prev, [bIdx]: !open }))}
                  className="w-full px-2.5 py-1.5 flex items-center justify-between gap-2 text-left text-xs hover:bg-[var(--bg-subtle)] transition-colors"
                >
                  <span className="inline-flex items-center gap-1.5 min-w-0">
                    <Terminal size={11} className="text-[var(--ink-tertiary)] shrink-0" aria-hidden="true" />
                    <span className="px-1.5 py-px rounded-[4px] bg-[var(--bg-surface)] border border-[var(--border-subtle)] text-[10.5px] text-[var(--ink-secondary)] shrink-0">
                      {badge}
                    </span>
                    <span className="font-mono text-[11.5px] text-[var(--ink-primary)] truncate">{blk.name}</span>
                  </span>
                  <span className="text-[11px] text-[var(--ink-tertiary)] shrink-0">
                    {open ? '收起' : `展开 (${blk.content.length} 字)`}
                  </span>
                </button>
                {open ? (
                  <div className="px-2.5 pb-2.5">
                    <CodeBlock text={blk.content} lang={blk.kind === 'tool_call' ? 'json' : 'text'} />
                  </div>
                ) : null}
              </div>
            )
          })}
        </div>
      ) : null}
    </article>
  )
}

// ── Main Original Viewer Component ────────────────────────────────────────────────────────────────────────────

export interface KbOriginalViewerProps {
  artifactId: string | null
  selectedVersionSha: string | null
  entities: readonly WikiEntityCard[]
  refreshNonce: number
  onSelectDoc: (artifactId: string, versionSha?: string | null) => void
  onSelectVersionSha: (sha: string | null) => void
  onJumpEntityBrief: (entityId: string) => void
  onOpenMatter?: (matterId: string) => void
  onMutated: () => void
  onClose?: () => void
}

export function KbOriginalViewer({
  artifactId,
  selectedVersionSha,
  entities,
  refreshNonce,
  onSelectDoc,
  onSelectVersionSha,
  onJumpEntityBrief,
  onOpenMatter,
  onMutated,
  onClose,
}: KbOriginalViewerProps) {
  const connState = useConn()
  const [detail, setDetail] = useState<KbDocRes | null>(null)
  const [detailLoading, setDetailLoading] = useState(false)
  const [detailError, setDetailError] = useState<string | null>(null)

  // Governance & meta editing state
  const [metaBusy, setMetaBusy] = useState(false)
  const [editMetaOpen, setEditMetaOpen] = useState(false)
  const [editEntityId, setEditEntityId] = useState<string>('')
  const [editDocClass, setEditDocClass] = useState<DocClass>('research_ref')
  const [editRememberRule, setEditRememberRule] = useState(false)
  const [editRuleField, setEditRuleField] = useState<RuleMatchField>('path_prefix')
  const [editRulePattern, setEditRulePattern] = useState('')
  const [editRuleErr, setEditRuleErr] = useState<string | null>(null)
  const [relationsOpen, setRelationsOpen] = useState(false)

  // Original payload state
  const [viewMode, setViewMode] = useState<'rendered' | 'office_pdf' | 'outline' | 'raw'>('rendered')
  const [origLoading, setOrigLoading] = useState(false)
  const [origProgress, setOrigProgress] = useState<{ loaded: number; total: number | null } | null>(null)
  const [origError, setOrigError] = useState<string | null>(null)
  const [origText, setOrigText] = useState<string | null>(null)
  const [origFilename, setOrigFilename] = useState<string>('')
  const [origTruncated, setOrigTruncated] = useState(false)

  // PDF Blob URL state (always revoked cleanly on unmount/change)
  const [pdfBlobUrl, setPdfBlobUrl] = useState<string | null>(null)
  const [mobileInlinePdf, setMobileInlinePdf] = useState(false)
  const isMobilePdf = useMemo(() => isMobilePdfBrowser(), [])

  // Office on-demand PDF preview state (AbortController + monotonic seq + URL.revokeObjectURL lifecycle)
  const officePdfCtrlRef = useRef<OfficePdfPreviewController | null>(null)
  if (!officePdfCtrlRef.current) {
    officePdfCtrlRef.current = createOfficePdfPreviewController({
      request: (m, p, o) => conn.request(m, p, o),
      createObjectURL: (blob) => URL.createObjectURL(blob),
      revokeObjectURL: (url) => URL.revokeObjectURL(url),
    })
  }
  const [officePdfBlobUrl, setOfficePdfBlobUrl] = useState<string | null>(null)
  const [officePdfLoading, setOfficePdfLoading] = useState(false)
  const [officePdfProgress, setOfficePdfProgress] = useState<{ loaded: number; total: number | null } | null>(null)
  const [officePdfNotice, setOfficePdfNotice] = useState<string | null>(null)
  const [officePdfMobileInline, setOfficePdfMobileInline] = useState(false)

  // HTML Electron isolated staging state (always revoked cleanly on unmount/change)
  const stagedTokenRef = useRef<string | null>(null)
  const [stagedHtml, setStagedHtml] = useState<StagedArtifact | null>(null)
  const [htmlAllowNetwork, setHtmlAllowNetwork] = useState(false)
  const [htmlReloadNonce, setHtmlReloadNonce] = useState(0)

  // Download busy state
  const [downloading, setDownloading] = useState(false)

  // Lossless AI Session (.jsonl.gz) state + abort/sequence refs preventing cross-doc races
  const detailReqSeqRef = useRef(0)
  const prevArtifactIdRef = useRef<string | null>(null)
  const sessionAbortRef = useRef<AbortController | null>(null)
  const sessionReqSeqRef = useRef(0)
  const [sessionExpanded, setSessionExpanded] = useState(false)
  const [sessionLoading, setSessionLoading] = useState(false)
  const [sessionProgress, setSessionProgress] = useState<{ loaded: number; total: number | null } | null>(null)
  const [sessionError, setSessionError] = useState<string | null>(null)
  const [sessionFallbackPreview, setSessionFallbackPreview] = useState(false)
  const [sessionTranscript, setSessionTranscript] = useState<ParsedSessionTranscript | null>(null)
  const [sessionQuery, setSessionQuery] = useState('')
  const [sessionRoleFilter, setSessionRoleFilter] = useState<'all' | 'user' | 'assistant' | 'tool'>('all')
  const [sessionPage, setSessionPage] = useState(1)

  const resetOfficePdfPreview = useCallback(() => {
    officePdfCtrlRef.current?.reset()
    setOfficePdfBlobUrl(null)
    setOfficePdfLoading(false)
    setOfficePdfProgress(null)
    setOfficePdfNotice(null)
    setOfficePdfMobileInline(false)
  }, [])

  const abortSessionPull = useCallback(() => {
    sessionAbortRef.current?.abort()
    sessionAbortRef.current = null
    sessionReqSeqRef.current += 1
  }, [])

  const revokeStagedHtml = useCallback(() => {
    const tok = stagedTokenRef.current
    stagedTokenRef.current = null
    if (tok && bridge?.artifact?.revoke) {
      void bridge.artifact.revoke(tok).catch(() => {})
    }
  }, [])

  // 1. Load document detail (`GET /api/v1/kb/doc?artifact_id=...`) with monotonic seq guard
  const loadDetail = useCallback(async () => {
    const reqSeq = ++detailReqSeqRef.current
    if (!artifactId || connState.s !== 'live') {
      setDetail(null)
      setDetailLoading(false)
      return
    }
    setDetailLoading(true)
    setDetailError(null)
    try {
      const res = await conn.request('GET', '/api/v1/kb/doc', {
        query: { artifact_id: artifactId },
      })
      if (detailReqSeqRef.current !== reqSeq) return
      if (res.status >= 200 && res.status < 300) {
        const parsed = KbDocRes.safeParse(res.body)
        if (parsed.success) {
          setDetail(parsed.data)
          setEditEntityId(parsed.data.doc.entity_id ?? '')
          setEditDocClass(parsed.data.doc.doc_class)
          const suggested = inferSuggestedRule(parsed.data.doc)
          setEditRuleField(suggested.match_field)
          setEditRulePattern(suggested.pattern)
        } else {
          setDetailError('文档详情格式与协议不匹配')
        }
      } else {
        const msg = (res.body as { error?: string } | null)?.error
        setDetailError(msg || `读取文档详情失败（状态码 ${res.status}）`)
      }
    } catch (e) {
      if (detailReqSeqRef.current !== reqSeq) return
      setDetailError(e instanceof Error ? e.message : '连接中断，无法读取文档详情')
    } finally {
      if (detailReqSeqRef.current === reqSeq) setDetailLoading(false)
    }
  }, [artifactId, connState.s])

  useEffect(() => {
    const docChanged = prevArtifactIdRef.current !== artifactId
    prevArtifactIdRef.current = artifactId
    if (docChanged) {
      abortSessionPull()
      resetOfficePdfPreview()
      setDetail(null)
      setEditMetaOpen(false)
      setEditRememberRule(false)
      setEditRuleErr(null)
      setViewMode('rendered')
      setMobileInlinePdf(false)
      setHtmlAllowNetwork(false)
      setSessionExpanded(false)
      setSessionLoading(false)
      setSessionProgress(null)
      setSessionTranscript(null)
      setSessionError(null)
      setSessionFallbackPreview(false)
      setSessionQuery('')
      setSessionRoleFilter('all')
      setSessionPage(1)
    }
    void loadDetail()
    return () => {
      detailReqSeqRef.current += 1
    }
  }, [artifactId, loadDetail, refreshNonce, abortSessionPull, resetOfficePdfPreview])

  const doc = detail?.doc ?? null
  const viewerFormat = useMemo(() => (doc ? classifyViewerFormat(doc) : 'text'), [doc])
  const activeSha = selectedVersionSha || detail?.vault.blob_sha256 || null

  // Reset per-document network permission & cancel in-flight raw session / Office PDF pulls whenever doc or version changes (and on unmount)
  useEffect(() => {
    setHtmlAllowNetwork(false)
    abortSessionPull()
    resetOfficePdfPreview()
    setViewMode((prev) => (prev === 'office_pdf' ? 'rendered' : prev))
    setSessionExpanded(false)
    setSessionLoading(false)
    setSessionProgress(null)
    setSessionTranscript(null)
    setSessionError(null)
    setSessionFallbackPreview(false)
    setSessionPage(1)
    return () => {
      abortSessionPull()
      resetOfficePdfPreview()
    }
  }, [artifactId, activeSha, abortSessionPull, resetOfficePdfPreview])

  // 2. Pull archived original bytes when format requires it (Markdown/TXT/CSV/Snapshot/PDF/HTML).
  //    Always cleans up AbortController, PDF URL.createObjectURL, and Electron ut-artifact:// staged token!
  useEffect(() => {
    if (!doc || !detail || connState.s !== 'live') return
    // Office uses outline + extracted text; Session stays compact until user clicks 「展开完整原始对话」.
    if (viewerFormat === 'office' || viewerFormat === 'session' || viewerFormat === 'binary') {
      setOrigText(null)
      setOrigError(null)
      setOrigLoading(false)
      setPdfBlobUrl(null)
      revokeStagedHtml()
      setStagedHtml(null)
      return
    }
    if (!detail.vault.stored) {
      setOrigText(null)
      setOrigError(null)
      setOrigLoading(false)
      setPdfBlobUrl(null)
      revokeStagedHtml()
      setStagedHtml(null)
      return
    }

    const ctrl = new AbortController()
    let alive = true
    let createdPdfUrl: string | null = null

    setOrigLoading(true)
    setOrigError(null)
    setOrigProgress(null)
    setOrigText(null)
    setOrigTruncated(false)
    setPdfBlobUrl(null)
    revokeStagedHtml()
    setStagedHtml(null)

    const maxBytes = viewerFormat === 'pdf' ? 40 * 1024 * 1024 : 12 * 1024 * 1024

    void pullKbOriginal(
      {
        artifactId: doc.id,
        sha: activeSha,
        decompress: false,
        maxBytes,
        signal: ctrl.signal,
        onProgress: (loaded, total) => {
          if (alive) setOrigProgress({ loaded, total })
        },
      },
      (m, p, o) => conn.request(m, p, o),
    ).then(async (res) => {
      if (!alive) return
      if (!res.ok) {
        if (res.code !== 'aborted') setOrigError(res.error)
        setOrigLoading(false)
        return
      }
      setOrigFilename(res.filename)
      setOrigTruncated(res.truncated)

      if (viewerFormat === 'pdf') {
        const copy = new Uint8Array(res.bytes.byteLength)
        copy.set(res.bytes)
        const blob = new Blob([copy], { type: 'application/pdf' })
        createdPdfUrl = URL.createObjectURL(blob)
        if (!alive) {
          URL.revokeObjectURL(createdPdfUrl)
          return
        }
        setPdfBlobUrl(createdPdfUrl)
        setOrigLoading(false)
        return
      }

      let decodedText = ''
      if (res.contentEncoding === 'gzip') {
        const uz = await gunzipBytesToText(res.bytes)
        if (!alive) return
        if (uz.ok) {
          decodedText = uz.text
        } else {
          setOrigError(uz.error)
          setOrigLoading(false)
          return
        }
      } else {
        decodedText = decodeUtf8Bytes(res.bytes)
      }

      setOrigText(decodedText)

      if (viewerFormat === 'html' && bridge?.artifact?.stageSite) {
        try {
          // Always pass decompressed UTF-8 bytes when vault payload is gzip-encoded, and default offline per doc
          const htmlBytes =
            res.contentEncoding === 'gzip' ? new TextEncoder().encode(decodedText) : res.bytes
          const st = await bridge.artifact.stageSite({
            id: `kb-${doc.id.slice(0, 40)}-${(res.sha256 || 'cur').slice(0, 12)}`,
            entry: 'index.html',
            files: [{ path: 'index.html', bytes: htmlBytes, mime: 'text/html; charset=utf-8' }],
            allowNetwork: false,
          })
          if (!alive) {
            void bridge.artifact.revoke(st.token).catch(() => {})
            return
          }
          stagedTokenRef.current = st.token
          setStagedHtml(st)
          setHtmlAllowNetwork(false)
        } catch {
          // Fall back cleanly to strict browser `<iframe sandbox="" srcDoc>`
          setStagedHtml(null)
        }
      }

      if (alive) setOrigLoading(false)
    })

    return () => {
      alive = false
      ctrl.abort()
      if (createdPdfUrl) URL.revokeObjectURL(createdPdfUrl)
      revokeStagedHtml()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [doc?.id, activeSha, detail?.vault.stored, viewerFormat, connState.s, revokeStagedHtml])

  // 3. Expand full lossless `.jsonl.gz` AI Session on demand (with AbortController & monotonic seq guard)
  const handleExpandRawSession = async () => {
    if (!doc || sessionLoading) return
    abortSessionPull()
    const ctrl = new AbortController()
    sessionAbortRef.current = ctrl
    const reqSeq = sessionReqSeqRef.current
    const isStale = () => ctrl.signal.aborted || sessionReqSeqRef.current !== reqSeq

    setSessionExpanded(true)
    setSessionLoading(true)
    setSessionError(null)
    setSessionFallbackPreview(false)
    setSessionProgress(null)
    setSessionPage(1)

    try {
      // Pull compressed stream via decompress=0 first (zero server CPU amplification, supports full sessions)
      const res = await pullKbOriginal(
        {
          artifactId: doc.id,
          sha: activeSha,
          decompress: false,
          maxBytes: 64 * 1024 * 1024,
          signal: ctrl.signal,
          onProgress: (loaded, total) => {
            if (!isStale()) setSessionProgress({ loaded, total })
          },
        },
        (m, p, o) => conn.request(m, p, o),
      )
      if (isStale()) return
      if (!res.ok) {
        if (res.code !== 'aborted') setSessionError(res.error)
        return
      }
      setOrigFilename(res.filename)

      if (res.contentEncoding === 'gzip') {
        const uz = await gunzipBytesToText(res.bytes)
        if (isStale()) return
        if (uz.ok) {
          setSessionTranscript(parseRawSessionJsonl(uz.text))
          return
        }
        if (uz.unsupported) {
          // Fallback to server-side bounded preview (`decompress=1`, capped at <= 4 MiB)
          const fb = await pullKbOriginal(
            {
              artifactId: doc.id,
              sha: activeSha,
              decompress: true,
              maxBytes: SERVER_DECOMPRESS_PREVIEW_CAP,
              signal: ctrl.signal,
              onProgress: (loaded, total) => {
                if (!isStale()) setSessionProgress({ loaded, total })
              },
            },
            (m, p, o) => conn.request(m, p, o),
          )
          if (isStale()) return
          if (!fb.ok) {
            if (fb.code !== 'aborted') setSessionError(fb.error)
            return
          }
          setSessionFallbackPreview(true)
          setSessionTranscript(parseRawSessionJsonl(decodeUtf8Bytes(fb.bytes)))
          return
        }
        setSessionError(uz.error)
        return
      }

      setSessionTranscript(parseRawSessionJsonl(decodeUtf8Bytes(res.bytes)))
    } finally {
      if (sessionAbortRef.current === ctrl) sessionAbortRef.current = null
      if (sessionReqSeqRef.current === reqSeq) setSessionLoading(false)
    }
  }

  // 3B. On-demand Office -> PDF preview (`GET /api/v1/kb/original?preview=pdf`) with AbortController, monotonic seq, and Blob URL cleanup
  const handleSwitchToOfficeStructured = useCallback(() => {
    if (officePdfLoading) {
      officePdfCtrlRef.current?.cancelInFlight()
      setOfficePdfLoading(false)
      setOfficePdfProgress(null)
    }
    setViewMode('rendered')
  }, [officePdfLoading])

  const handleOpenOfficePdfPreview = useCallback(async () => {
    if (!doc || !detail) return
    if (!detail.vault.stored) {
      setOfficePdfNotice('该文档原件尚未完成存档，已保留结构化正文与章节大纲')
      setViewMode('rendered')
      return
    }
    const ctrl = officePdfCtrlRef.current
    if (!ctrl) return
    if (officePdfBlobUrl) {
      setOfficePdfNotice(null)
      setViewMode('office_pdf')
      return
    }
    if (officePdfLoading) {
      setViewMode('office_pdf')
      return
    }

    setViewMode('office_pdf')
    setOfficePdfLoading(true)
    setOfficePdfNotice(null)
    setOfficePdfProgress(null)

    const res = await ctrl.load({
      artifactId: doc.id,
      sha: activeSha,
      maxBytes: 48 * 1024 * 1024,
      onProgress: (loaded, total) => {
        setOfficePdfProgress({ loaded, total })
      },
    })

    if (res.outcome === 'aborted' || res.outcome === 'stale') {
      return
    }
    setOfficePdfLoading(false)
    if (res.outcome === 'fallback') {
      setOfficePdfNotice(res.notice || OFFICE_PREVIEW_UNAVAILABLE_NOTICE)
      setViewMode((cur) => (cur === 'office_pdf' ? 'rendered' : cur))
      return
    }
    setOfficePdfBlobUrl(res.blobUrl)
  }, [doc, detail, activeSha, officePdfBlobUrl, officePdfLoading])

  // 4. Download archived original bytes safely
  const handleDownloadOriginal = async () => {
    if (!doc || downloading) return
    setDownloading(true)
    try {
      const res = await pullKbOriginal(
        {
          artifactId: doc.id,
          sha: activeSha,
          decompress: false,
          maxBytes: 128 * 1024 * 1024,
        },
        (m, p, o) => conn.request(m, p, o),
      )
      if (!res.ok) {
        toast.error(res.error)
        return
      }
      const copy = new Uint8Array(res.bytes.byteLength)
      copy.set(res.bytes)
      const isGzip = res.contentEncoding === 'gzip'
      const fname = isGzip && !res.filename.endsWith('.gz') ? `${res.filename}.gz` : res.filename
      const mime = isGzip ? 'application/gzip' : res.mime || 'application/octet-stream'
      triggerSafeBlobDownload(new Blob([copy], { type: mime }), fname)
      toast.success(`已开始下载「${fname}」`)
    } finally {
      setDownloading(false)
    }
  }

  // 5. 1-click Governance Actions (`POST /api/v1/kb/doc-meta`)
  const handlePinCanonical = async () => {
    if (!doc || metaBusy) return
    setMetaBusy(true)
    try {
      const nextPin = !doc.pin_canonical || doc.lifecycle_status !== 'canonical'
      const res = await w5.updateKbDocMeta({
        artifact_id: doc.id,
        pin_canonical: nextPin,
      })
      if (res.ok) {
        toast.success(nextPin ? `已将「${doc.title}」设为现行权威版` : '已取消置顶，恢复自动版本裁决')
        onMutated()
        void loadDetail()
      } else {
        toast.error(res.error || '设为现行版失败')
      }
    } finally {
      setMetaBusy(false)
    }
  }

  const handleToggleLegacy = async () => {
    if (!doc || metaBusy) return
    setMetaBusy(true)
    try {
      const isLegacy = doc.lifecycle_status === 'legacy'
      const req: KbDocMetaReq = isLegacy
        ? { artifact_id: doc.id, pin_canonical: true }
        : { artifact_id: doc.id, lifecycle_status: 'legacy', pin_canonical: false }
      const res = await w5.updateKbDocMeta(req)
      if (res.ok) {
        toast.success(
          isLegacy
            ? `已将「${doc.title}」恢复为现行版`
            : `已将「${doc.title}」标为 Legacy 过期（不再参与简报与默认检索）`,
        )
        onMutated()
        void loadDetail()
      } else {
        toast.error(res.error || '更新文档状态失败')
      }
    } finally {
      setMetaBusy(false)
    }
  }

  const handleSaveMetaEdit = async () => {
    if (!doc || metaBusy) return
    let rulePayload: KbDocMetaReq['remember_rule'] | undefined
    if (editRememberRule) {
      const err = validateRulePattern(editRulePattern)
      if (err) {
        setEditRuleErr(err)
        return
      }
      setEditRuleErr(null)
      rulePayload = { match_field: editRuleField, pattern: editRulePattern.trim() }
    }
    setMetaBusy(true)
    try {
      const req: KbDocMetaReq = {
        artifact_id: doc.id,
        entity_id: editEntityId ? editEntityId : null,
        doc_class: editDocClass,
        ...(rulePayload ? { remember_rule: rulePayload } : {}),
      }
      const res = await w5.updateKbDocMeta(req)
      if (res.ok) {
        const body = res.body as KbDocMetaRes | undefined
        const extra =
          body && body.rule_applied_count > 0 ? `，规则同步归类 ${body.rule_applied_count} 篇` : ''
        toast.success(`已更新项目与分类${extra}`)
        setEditMetaOpen(false)
        setEditRememberRule(false)
        onMutated()
        void loadDetail()
      } else {
        toast.error(res.error || '保存分类修改失败')
      }
    } finally {
      setMetaBusy(false)
    }
  }

  const handleToggleElectronHtmlNetwork = async () => {
    const next = !htmlAllowNetwork
    setHtmlAllowNetwork(next)
    if (stagedTokenRef.current && bridge?.artifact?.setNetwork) {
      await bridge.artifact.setNetwork(stagedTokenRef.current, next).catch(() => false)
      setHtmlReloadNonce((n) => n + 1)
    }
  }

  // Derived views
  const groupedEntities = useMemo(() => groupEntitiesForTree(entities, ''), [entities])
  const strictBrowserHtml = useMemo(
    () => (viewerFormat === 'html' && origText && !stagedHtml ? withStrictMetaCsp(origText) : null),
    [viewerFormat, origText, stagedHtml],
  )
  const snapshotDoc = useMemo(
    () => (viewerFormat === 'online_snapshot' && origText ? parseOnlineSnapshot(origText) : null),
    [viewerFormat, origText],
  )
  const csvTable = useMemo(
    () => (viewerFormat === 'csv' && origText ? parseCsvPreview(origText) : null),
    [viewerFormat, origText],
  )
  const renderedMdTree = useMemo(() => {
    if (snapshotDoc) {
      const body = snapshotDoc.text || snapshotDoc.summary
      return body ? parseMarkdown(body) : null
    }
    const mdSource =
      viewerFormat === 'markdown'
        ? (origText ?? detail?.preview_text ?? '')
        : (detail?.preview_text ?? '')
    return mdSource ? parseMarkdown(mdSource) : null
  }, [snapshotDoc, viewerFormat, origText, detail?.preview_text])

  const filteredSessionTurns = useMemo(
    () =>
      sessionTranscript ? filterSessionTurns(sessionTranscript.turns, sessionQuery, sessionRoleFilter) : [],
    [sessionTranscript, sessionQuery, sessionRoleFilter],
  )
  const pagedSession = useMemo(
    () => paginateSessionTurns(filteredSessionTurns, sessionPage, SESSION_TURNS_PER_PAGE),
    [filteredSessionTurns, sessionPage],
  )

  const totalRelationsCount = detail
    ? detail.relations.wiki_refs.length +
      detail.relations.matters.length +
      detail.relations.family_and_exports.length +
      detail.relations.people_and_repos.length
    : 0

  if (!artifactId) {
    return (
      <section
        data-testid="kb-original-viewer-empty"
        aria-label="原件阅览器"
        className="h-full flex flex-col items-center justify-center p-6 text-center bg-[var(--bg-canvas)] border-l border-[var(--border-subtle)]"
      >
        <div className="w-10 h-10 rounded-[var(--r-card)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)] text-[var(--ink-tertiary)] flex items-center justify-center mb-3">
          <FileText size={18} aria-hidden="true" />
        </div>
        <div className="text-[13.5px] font-semibold text-[var(--ink-primary)]">选择一篇文档阅览原件</div>
        <p className="text-xs text-[var(--ink-tertiary)] mt-1 max-w-[260px] leading-relaxed">
          支持在隔离沙箱中查看原版 PDF、网页方案、Markdown、飞书快照与完整无损 AI 历史对话，随时切换任意历史版本。
        </p>
      </section>
    )
  }

  if (detailLoading && !detail) {
    return (
      <section
        data-testid="kb-original-viewer"
        className="h-full flex items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)] bg-[var(--bg-canvas)] border-l border-[var(--border-subtle)]"
      >
        <span className="w-1.5 h-1.5 rounded-full bg-[var(--accent)] animate-pulse" />
        <span>正在加载文档详情与原件…</span>
      </section>
    )
  }

  if (detailError || !detail || !doc) {
    return (
      <section
        data-testid="kb-original-viewer"
        className="h-full flex flex-col items-center justify-center p-6 text-center gap-3 bg-[var(--bg-canvas)] border-l border-[var(--border-subtle)]"
      >
        <div className="text-sm font-medium text-[var(--status-danger)]">无法打开该文档</div>
        <div className="text-xs text-[var(--ink-secondary)] max-w-sm break-words">
          {detailError || '文档不存在或无权访问'}
        </div>
        <button type="button" onClick={() => void loadDetail()} className="ut-btn-sec px-3 py-1.5 text-xs">
          重新加载
        </button>
      </section>
    )
  }

  const lifeMeta = LIFECYCLE_META[doc.lifecycle_status]
  const currentVersionOption =
    detail.versions.find(
      (v) =>
        (selectedVersionSha && v.blob_sha256 === selectedVersionSha && v.artifact_id === doc.id) ||
        (!selectedVersionSha && v.artifact_id === doc.id && v.blob_sha256 === detail.vault.blob_sha256),
    ) ?? detail.versions[0]

  return (
    <section
      data-testid="kb-original-viewer"
      aria-label="原件安全阅览器"
      className="h-full min-h-0 flex flex-col overflow-hidden bg-[var(--bg-canvas)] border-l border-[var(--border-subtle)]"
    >
      {/* Top Document Header & Governance Toolbar */}
      <header className="shrink-0 px-4 py-3 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] flex flex-col gap-2.5">
        <div className="flex items-start justify-between gap-2">
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5 flex-wrap">
              <h3 className="text-[14.5px] font-semibold text-[var(--ink-primary)] break-words leading-snug">
                {doc.title}
              </h3>
              <span
                className={`px-2 py-0.5 rounded-full text-[11px] font-medium shrink-0 ${
                  lifeMeta.tone === 'ok'
                    ? 'bg-[var(--status-online-bg)] text-[var(--status-ok)]'
                    : lifeMeta.tone === 'danger'
                      ? 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
                      : lifeMeta.tone === 'warn'
                        ? 'bg-[var(--status-pending-bg)] text-[var(--status-warn)]'
                        : 'bg-[var(--bg-subtle)] text-[var(--ink-secondary)]'
                }`}
              >
                {lifeMeta.label}
              </span>
              <span className="px-2 py-0.5 rounded-full text-[11px] bg-[var(--bg-subtle)] text-[var(--ink-secondary)] shrink-0">
                {docClassLabel(doc.doc_class)}
              </span>
            </div>
            <div className="text-[11px] text-[var(--ink-tertiary)] mt-1 flex items-center gap-2 flex-wrap ut-num">
              <span>{docKindLabel(doc.kind)}</span>
              {detail.vault.stored ? (
                <span className="text-[var(--status-ok)]">· 原件已存档 ({formatFileSize(detail.vault.original_bytes || doc.original_bytes)})</span>
              ) : (
                <span>· 仅索引摘要</span>
              )}
              <span>· {classificationSourceLabel(detail.classification.source)}</span>
              {doc.mtime > 0 ? <span>· 更新于 {formatRelativeTimeZh(doc.mtime)}</span> : null}
            </div>
          </div>

          {onClose ? (
            <button
              type="button"
              aria-label="关闭原件阅览器"
              onClick={onClose}
              className="p-1 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] shrink-0"
            >
              <Icon name="close" size={14} />
            </button>
          ) : null}
        </div>

        {/* Action Strip: Version Switcher + 1-Click Pin / Legacy / Edit Meta / Download */}
        <div className="flex items-center gap-1.5 flex-wrap">
          {detail.versions.length > 0 ? (
            <div className="inline-flex items-center gap-1 min-w-0 max-w-[240px]">
              <History size={12} className="text-[var(--ink-tertiary)] shrink-0" aria-hidden="true" />
              <select
                data-testid="kb-version-select"
                aria-label="切换历史版本"
                value={currentVersionOption ? versionOptionValue(currentVersionOption) : ''}
                onChange={(e) => {
                  const chosen = detail.versions.find((v) => versionOptionValue(v) === e.target.value)
                  if (!chosen) return
                  if (chosen.source === 'family_sibling' && chosen.artifact_id !== doc.id) {
                    onSelectDoc(chosen.artifact_id, chosen.blob_sha256 || null)
                  } else {
                    onSelectVersionSha(
                      chosen.blob_sha256 === detail.vault.blob_sha256 ? null : chosen.blob_sha256,
                    )
                  }
                }}
                className="max-w-[215px] pl-2 pr-6 py-1 rounded-[var(--r-btn)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)] hover:border-[var(--border-strong)] text-xs text-[var(--ink-primary)] focus:border-[var(--accent)] focus:outline-none truncate"
              >
                {detail.versions.map((v) => {
                  const tag = v.source === 'in_place' ? `修订 ${v.version_label || `r${v.version_no ?? 1}`}` : `同族 ${v.version_label || v.title.slice(0, 14)}`
                  const st = LIFECYCLE_META[v.lifecycle_status]?.shortLabel ?? ''
                  return (
                    <option key={versionOptionValue(v)} value={versionOptionValue(v)}>
                      {tag} · {st} · {formatRelativeTimeZh(v.mtime) || formatFileSize(v.original_bytes)}
                    </option>
                  )
                })}
              </select>
            </div>
          ) : null}

          <button
            type="button"
            data-testid="kb-pin-canonical-btn"
            disabled={metaBusy}
            onClick={() => void handlePinCanonical()}
            className={`px-2.5 py-1 rounded-[var(--r-btn)] border text-xs font-medium inline-flex items-center gap-1 transition-colors ${
              doc.pin_canonical && doc.lifecycle_status === 'canonical'
                ? 'bg-[var(--accent-soft)] border-[var(--accent)]/40 text-[var(--accent)]'
                : 'ut-btn-sec'
            }`}
          >
            <Pin size={11.5} aria-hidden="true" />
            <span>{doc.pin_canonical && doc.lifecycle_status === 'canonical' ? '已置顶现行' : '设为现行版'}</span>
          </button>

          <button
            type="button"
            data-testid="kb-mark-legacy-btn"
            disabled={metaBusy}
            onClick={() => void handleToggleLegacy()}
            className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1"
          >
            {doc.lifecycle_status === 'legacy' ? (
              <>
                <RotateCcw size={11.5} aria-hidden="true" />
                <span>恢复为现行版</span>
              </>
            ) : (
              <>
                <Archive size={11.5} aria-hidden="true" />
                <span>标为 Legacy 过期</span>
              </>
            )}
          </button>

          <button
            type="button"
            data-testid="kb-edit-meta-btn"
            onClick={() => setEditMetaOpen((v) => !v)}
            className={`ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1 ${
              editMetaOpen ? 'border-[var(--accent)] text-[var(--accent)]' : ''
            }`}
          >
            <SlidersHorizontal size={11.5} aria-hidden="true" />
            <span>改项目 / 改分类</span>
          </button>

          {detail.vault.stored ? (
            <button
              type="button"
              data-testid="kb-download-original-btn"
              disabled={downloading}
              onClick={() => void handleDownloadOriginal()}
              className="ut-btn-sec px-2.5 py-1 text-xs inline-flex items-center gap-1 ml-auto"
            >
              <Download size={11.5} aria-hidden="true" />
              <span>{downloading ? '下载中…' : '下载原件'}</span>
            </button>
          ) : null}
        </div>

        {/* Inline Edit Project / Doc Class / Rule Panel */}
        {editMetaOpen ? (
          <div
            data-testid="kb-edit-meta-panel"
            className="p-3 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/55 flex flex-col gap-2.5 text-xs"
          >
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
              <div className="flex flex-col gap-1">
                <span className="text-[11px] text-[var(--ink-tertiary)]">归属项目或研习</span>
                <SelectField
                  value={editEntityId}
                  onChange={setEditEntityId}
                  disabled={metaBusy}
                  ariaLabel="修改归属项目"
                >
                  <option value="">移回待归类收件箱</option>
                  {groupedEntities.work.length > 0 ? (
                    <optgroup label="工作项目">
                      {groupedEntities.work.map((e) => (
                        <option key={e.id} value={e.id}>
                          {formatEntityDisplayName(e)}
                        </option>
                      ))}
                    </optgroup>
                  ) : null}
                  {groupedEntities.studies.length > 0 ? (
                    <optgroup label="个人研习">
                      {groupedEntities.studies.map((e) => (
                        <option key={e.id} value={e.id}>
                          {formatEntityDisplayName(e)}
                        </option>
                      ))}
                    </optgroup>
                  ) : null}
                  {groupedEntities.external.length > 0 ? (
                    <optgroup label="外部参考">
                      {groupedEntities.external.map((e) => (
                        <option key={e.id} value={e.id}>
                          {formatEntityDisplayName(e)}
                        </option>
                      ))}
                    </optgroup>
                  ) : null}
                </SelectField>
              </div>
              <div className="flex flex-col gap-1">
                <span className="text-[11px] text-[var(--ink-tertiary)]">文档语义角色</span>
                <SelectField
                  value={editDocClass}
                  onChange={(v) => setEditDocClass(v as DocClass)}
                  disabled={metaBusy}
                  ariaLabel="修改语义分类"
                >
                  {DOC_CLASS_LIST.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.label}
                    </option>
                  ))}
                </SelectField>
              </div>
            </div>

            <div className="flex items-center justify-between gap-2 flex-wrap">
              <label className="inline-flex items-center gap-2 cursor-pointer text-[var(--ink-secondary)]">
                <Switch
                  checked={editRememberRule}
                  onChange={(v) => {
                    setEditRememberRule(v)
                    setEditRuleErr(null)
                  }}
                  label="记住此类路径/关键词规则"
                />
                <span>记住此类路径/关键词规则</span>
              </label>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => setEditMetaOpen(false)}
                  className="ut-btn-ghost px-2.5 py-1 text-xs"
                >
                  取消
                </button>
                <button
                  type="button"
                  data-testid="kb-edit-meta-save-btn"
                  disabled={metaBusy}
                  onClick={() => void handleSaveMetaEdit()}
                  className="ut-btn-primary px-3 py-1 text-xs font-medium"
                >
                  {metaBusy ? '保存中…' : '保存更改'}
                </button>
              </div>
            </div>

            {editRememberRule ? (
              <div className="grid grid-cols-1 sm:grid-cols-[150px_1fr] gap-2">
                <SelectField
                  value={editRuleField}
                  onChange={(v) => setEditRuleField(v as RuleMatchField)}
                  ariaLabel="规则匹配维度"
                >
                  {RULE_MATCH_FIELD_OPTIONS.map((opt) => (
                    <option key={opt.id} value={opt.id}>
                      {opt.label}
                    </option>
                  ))}
                </SelectField>
                <input
                  type="text"
                  value={editRulePattern}
                  onChange={(e) => {
                    setEditRulePattern(e.target.value)
                    setEditRuleErr(null)
                  }}
                  placeholder="输入匹配前缀或关键词…"
                  className="px-2.5 py-1 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs font-mono text-[var(--ink-primary)] focus:border-[var(--accent)] focus:outline-none"
                />
                {editRuleErr ? (
                  <div className="sm:col-span-2 text-[11px] text-[var(--status-danger)]">{editRuleErr}</div>
                ) : null}
              </div>
            ) : null}
          </div>
        ) : null}

        {/* Cross-Link Relations Strip (collapsible) */}
        {totalRelationsCount > 0 ? (
          <div className="pt-1 border-t border-[var(--border-subtle)]/80">
            <button
              type="button"
              data-testid="kb-relations-toggle"
              aria-expanded={relationsOpen}
              onClick={() => setRelationsOpen((v) => !v)}
              className="w-full flex items-center gap-1.5 text-[11.5px] text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]"
            >
              <Icon name={relationsOpen ? 'chevronDown' : 'chevron'} size={11} />
              <Layers size={11} aria-hidden="true" />
              <span>关联图谱（{totalRelationsCount} 条互跳链接）</span>
            </button>
            {relationsOpen ? (
              <div className="mt-2 flex flex-wrap gap-1.5 text-[11px]">
                {detail.relations.wiki_refs.map((w) => (
                  <button
                    key={`wiki-${w.path}`}
                    type="button"
                    onClick={() => {
                      if (doc.entity_id) onJumpEntityBrief(doc.entity_id)
                    }}
                    className="px-2 py-0.5 rounded-full border border-[var(--accent)]/30 bg-[var(--accent-soft)] text-[var(--accent)] hover:border-[var(--accent)]"
                  >
                    简报引用 · {w.title || w.path}
                  </button>
                ))}
                {detail.relations.matters.map((m) => (
                  <button
                    key={`mat-${m.id}`}
                    type="button"
                    onClick={() => onOpenMatter?.(m.id)}
                    className="px-2 py-0.5 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-subtle)] text-[var(--ink-primary)] hover:border-[var(--accent)]"
                  >
                    事项 · {m.title || `#${m.id}`} ({matterStatusMeta(m.status).label})
                  </button>
                ))}
                {detail.relations.family_and_exports.map((rel) => (
                  <button
                    key={`fam-${rel.id}-${rel.rel_type}`}
                    type="button"
                    onClick={() => onSelectDoc(rel.id, null)}
                    className="px-2 py-0.5 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--ink-secondary)] hover:text-[var(--accent)] hover:border-[var(--accent)]"
                  >
                    {relationTypeLabel(rel.rel_type)} · {rel.title}
                  </button>
                ))}
                {detail.relations.people_and_repos.map((rel) => (
                  <span
                    key={`pr-${rel.id}-${rel.rel_type}`}
                    className="px-2 py-0.5 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/65 text-[var(--ink-secondary)]"
                  >
                    {relationTypeLabel(rel.rel_type)} · {rel.title}
                  </span>
                ))}
              </div>
            ) : null}
          </div>
        ) : null}
      </header>

      {/* Format-Specific Mode Bar */}
      {viewerFormat !== 'session' ? (
        <div className="shrink-0 px-4 py-1.5 border-b border-[var(--border-subtle)] bg-[var(--bg-subtle)]/40 flex items-center justify-between gap-2 flex-wrap text-xs">
          <div className="flex items-center gap-1" role="tablist" aria-label="阅览模式">
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === 'rendered'}
              data-testid="kb-viewer-mode-rendered"
              onClick={() => {
                if (viewerFormat === 'office') handleSwitchToOfficeStructured()
                else setViewMode('rendered')
              }}
              className={`px-2.5 py-1 rounded-[var(--r-micro)] transition-colors ${
                viewMode === 'rendered'
                  ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)]'
                  : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
              }`}
            >
              {viewerFormat === 'pdf'
                ? '原版 PDF'
                : viewerFormat === 'html'
                  ? '沙箱预览'
                  : viewerFormat === 'csv'
                    ? '表格视图'
                    : viewerFormat === 'office'
                      ? '结构化正文'
                      : '阅读视图'}
            </button>
            {viewerFormat === 'office' ? (
              <button
                type="button"
                role="tab"
                aria-selected={viewMode === 'office_pdf'}
                data-testid="kb-viewer-mode-office-pdf"
                onClick={() => void handleOpenOfficePdfPreview()}
                className={`px-2.5 py-1 rounded-[var(--r-micro)] inline-flex items-center gap-1 transition-colors ${
                  viewMode === 'office_pdf'
                    ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)]'
                    : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                }`}
              >
                <FileText size={11.5} aria-hidden="true" />
                <span>原版排版 (PDF)</span>
              </button>
            ) : null}
            {detail.outline.length > 0 ? (
              <button
                type="button"
                role="tab"
                aria-selected={viewMode === 'outline'}
                data-testid="kb-viewer-mode-outline"
                onClick={() => setViewMode('outline')}
                className={`px-2.5 py-1 rounded-[var(--r-micro)] inline-flex items-center gap-1 transition-colors ${
                  viewMode === 'outline'
                    ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)]'
                    : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                }`}
              >
                <ListTree size={11.5} aria-hidden="true" />
                <span>大纲目录 ({detail.outline.length})</span>
              </button>
            ) : null}
            {viewerFormat === 'markdown' ||
            viewerFormat === 'text' ||
            viewerFormat === 'csv' ||
            viewerFormat === 'html' ||
            viewerFormat === 'online_snapshot' ? (
              <button
                type="button"
                role="tab"
                aria-selected={viewMode === 'raw'}
                data-testid="kb-viewer-mode-raw"
                onClick={() => setViewMode('raw')}
                className={`px-2.5 py-1 rounded-[var(--r-micro)] inline-flex items-center gap-1 transition-colors ${
                  viewMode === 'raw'
                    ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)]'
                    : 'text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]'
                }`}
              >
                <Code2 size={11.5} aria-hidden="true" />
                <span>{viewerFormat === 'html' ? '查看源码' : '原始文本'}</span>
              </button>
            ) : null}
          </div>

          {/* Right-side format-specific controls (PDF new tab / HTML CSP badge) */}
          <div className="flex items-center gap-1.5">
            {(viewerFormat === 'pdf' && pdfBlobUrl) ||
            (viewerFormat === 'office' && viewMode === 'office_pdf' && officePdfBlobUrl) ? (
              <button
                type="button"
                data-testid="kb-pdf-open-tab-btn"
                onClick={() => {
                  const url = viewerFormat === 'office' ? officePdfBlobUrl : pdfBlobUrl
                  if (url) window.open(url, '_blank', 'noopener,noreferrer')
                }}
                className="ut-btn-ghost px-2 py-0.5 text-xs inline-flex items-center gap-1 text-[var(--accent)]"
              >
                <ExternalLink size={11.5} aria-hidden="true" />
                <span>新标签打开 PDF</span>
              </button>
            ) : null}

            {viewerFormat === 'html' && stagedHtml ? (
              <button
                type="button"
                data-testid="kb-html-network-toggle"
                onClick={() => void handleToggleElectronHtmlNetwork()}
                className={`px-2 py-0.5 rounded-[var(--r-micro)] border text-[11px] inline-flex items-center gap-1 ${
                  htmlAllowNetwork
                    ? 'bg-[var(--status-online-bg)] text-[var(--status-ok)] border-[var(--status-ok)]/25'
                    : 'bg-[var(--bg-surface)] text-[var(--ink-secondary)] border-[var(--border-subtle)]'
                }`}
              >
                {htmlAllowNetwork ? <Globe size={11} aria-hidden="true" /> : <ShieldOff size={11} aria-hidden="true" />}
                <span>{htmlAllowNetwork ? '独立沙箱 · 联网' : '独立沙箱 · 离线'}</span>
              </button>
            ) : viewerFormat === 'html' && strictBrowserHtml ? (
              <span className="inline-flex items-center gap-1 text-[11px] text-[var(--ink-tertiary)]">
                <ShieldOff size={11} aria-hidden="true" />
                <span>浏览器静态沙箱（已禁脚本）</span>
              </span>
            ) : null}
          </div>
        </div>
      ) : null}

      {/* Main Viewer Body */}
      <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
        {/* CASE 1: AI Session (`session_digest`) */}
        {viewerFormat === 'session' ? (
          <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
            {/* Session Mode Switch Header */}
            <div className="shrink-0 px-4 py-2.5 border-b border-[var(--border-subtle)] bg-[var(--bg-subtle)]/45 flex items-center justify-between gap-2 flex-wrap">
              <div className="flex items-center gap-2 text-xs">
                <MessageSquareText size={13} className="text-[var(--accent)] shrink-0" aria-hidden="true" />
                <span className="font-medium text-[var(--ink-primary)]">
                  {sessionExpanded ? '完整无损原始对话' : '会话精简纪要'}
                </span>
                {sessionTranscript ? (
                  <span className="text-[var(--ink-tertiary)] ut-num">
                    共 {sessionTranscript.turns.length} 轮（100% 保留代码块、报错与工具输出）
                  </span>
                ) : detail.vault.stored ? (
                  <span className="text-[var(--ink-tertiary)] ut-num">
                    完整原件 {formatFileSize(detail.vault.original_bytes || doc.original_bytes)} 已无损存档
                  </span>
                ) : null}
              </div>

              <div className="flex items-center gap-1.5">
                {!sessionExpanded ? (
                  <button
                    type="button"
                    data-testid="kb-session-expand-raw-btn"
                    disabled={!detail.vault.stored || sessionLoading}
                    onClick={() => void handleExpandRawSession()}
                    className="ut-btn-primary px-3 py-1 text-xs font-medium inline-flex items-center gap-1.5"
                  >
                    <Terminal size={12} aria-hidden="true" />
                    <span>{detail.vault.stored ? '展开完整原始对话' : '原件尚未归档'}</span>
                  </button>
                ) : (
                  <button
                    type="button"
                    data-testid="kb-session-back-digest-btn"
                    onClick={() => setSessionExpanded(false)}
                    className="ut-btn-sec px-2.5 py-1 text-xs"
                  >
                    返回精简纪要
                  </button>
                )}
              </div>
            </div>

            {!sessionExpanded ? (
              <div className="flex-1 min-h-0 overflow-y-auto px-5 py-4 flex flex-col gap-4">
                {renderedMdTree ? (
                  <Markdown tree={renderedMdTree} />
                ) : (
                  <div className="text-xs text-[var(--ink-tertiary)]">暂无会话纪要正文，可点击上方「展开完整原始对话」直接查看全量记录。</div>
                )}
              </div>
            ) : sessionLoading ? (
              <div className="flex-1 flex flex-col items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)] p-6">
                <span className="w-2 h-2 rounded-full bg-[var(--accent)] animate-pulse" />
                <span>
                  正在拉取并流式解压完整原始对话…
                  {sessionProgress
                    ? ` (${formatFileSize(sessionProgress.loaded)}${sessionProgress.total ? ` / ${formatFileSize(sessionProgress.total)}` : ''})`
                    : ''}
                </span>
              </div>
            ) : sessionError ? (
              <div className="p-5 flex flex-col gap-3">
                <div className="p-3 rounded-[var(--r-inset)] bg-[var(--status-danger-bg)] text-xs text-[var(--status-danger)]">
                  {sessionError}
                </div>
                <div className="flex items-center gap-2">
                  <button type="button" onClick={() => void handleExpandRawSession()} className="ut-btn-sec px-3 py-1.5 text-xs">
                    重试加载
                  </button>
                  <button type="button" onClick={() => void handleDownloadOriginal()} className="ut-btn-primary px-3 py-1.5 text-xs">
                    下载完整原始记录
                  </button>
                </div>
              </div>
            ) : sessionTranscript ? (
              <div data-testid="kb-session-raw-transcript" className="flex-1 min-h-0 flex flex-col overflow-hidden">
                {/* In-Session Search, Role Filter & 50/Page Pagination Controls */}
                <div className="shrink-0 px-4 py-2 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] flex items-center gap-2 flex-wrap text-xs">
                  <div className="flex-1 min-w-[150px] flex items-center gap-1.5 px-2 py-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-canvas)] focus-within:border-[var(--accent)]">
                    <Icon name="search" size={11} className="text-[var(--ink-tertiary)] shrink-0" />
                    <input
                      type="text"
                      data-testid="kb-session-search-input"
                      value={sessionQuery}
                      onChange={(e) => {
                        setSessionQuery(e.target.value)
                        setSessionPage(1)
                      }}
                      placeholder="在对话中搜代码、报错或关键词…"
                      className="flex-1 min-w-0 bg-transparent text-xs text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
                    />
                  </div>
                  <div className="flex items-center gap-1">
                    {([
                      { id: 'all', label: '全部' },
                      { id: 'user', label: '我说' },
                      { id: 'assistant', label: '助手' },
                      { id: 'tool', label: '工具' },
                    ] as const).map((r) => (
                      <button
                        key={r.id}
                        type="button"
                        onClick={() => {
                          setSessionRoleFilter(r.id)
                          setSessionPage(1)
                        }}
                        className={`px-2 py-0.5 rounded-full text-[11px] border transition-colors ${
                          sessionRoleFilter === r.id
                            ? 'bg-[var(--accent-soft)] border-[var(--accent)] text-[var(--accent)] font-medium'
                            : 'border-[var(--border-subtle)] text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)]'
                        }`}
                      >
                        {r.label}
                      </button>
                    ))}
                  </div>
                  <div className="flex items-center gap-1 ml-auto ut-num text-[11px] text-[var(--ink-secondary)]">
                    <button
                      type="button"
                      data-testid="kb-session-prev-page"
                      disabled={pagedSession.page <= 1}
                      onClick={() => setSessionPage((p) => Math.max(1, p - 1))}
                      className="p-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] disabled:opacity-40 hover:bg-[var(--bg-subtle)]"
                      aria-label="上一页"
                    >
                      <ChevronLeft size={12} aria-hidden="true" />
                    </button>
                    <span data-testid="kb-session-page-info">
                      第 {pagedSession.page} / {pagedSession.totalPages} 页（共 {pagedSession.totalTurns} 轮）
                    </span>
                    <button
                      type="button"
                      data-testid="kb-session-next-page"
                      disabled={pagedSession.page >= pagedSession.totalPages}
                      onClick={() => setSessionPage((p) => Math.min(pagedSession.totalPages, p + 1))}
                      className="p-1 rounded-[var(--r-micro)] border border-[var(--border-subtle)] disabled:opacity-40 hover:bg-[var(--bg-subtle)]"
                      aria-label="下一页"
                    >
                      <ChevronRight size={12} aria-hidden="true" />
                    </button>
                  </div>
                </div>

                {sessionFallbackPreview ? (
                  <div className="shrink-0 px-4 py-1.5 bg-[var(--status-pending-bg)] text-[11.5px] text-[var(--status-warn)] border-b border-[var(--border-subtle)]">
                    当前浏览器不支持本地流式解压，已展示前 4 MB 服务端解压预览；点击右上角「下载原件」可获取全量文件。
                  </div>
                ) : null}

                <div className="flex-1 min-h-0 overflow-y-auto px-4 py-3 flex flex-col gap-2.5">
                  {pagedSession.items.length === 0 ? (
                    <div className="py-8 text-center text-xs text-[var(--ink-tertiary)]">
                      当前筛选下没有匹配的对话轮次
                    </div>
                  ) : (
                    pagedSession.items.map((turn) => <RawSessionTurnCard key={turn.index} turn={turn} />)
                  )}
                </div>
              </div>
            ) : null}
          </div>
        ) : viewMode === 'outline' ? (
          /* PageIndex Outline View */
          <div data-testid="kb-viewer-outline" className="flex-1 min-h-0 overflow-y-auto px-5 py-4 flex flex-col gap-2">
            {detail.outline.map((sec) => (
              <div
                key={sec.cid}
                className="ut-card px-3.5 py-2.5 flex flex-col gap-1"
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[13px] font-semibold text-[var(--ink-primary)]">
                    {sec.ord + 1}. {sec.heading}
                  </span>
                  <span className="text-[11px] text-[var(--ink-tertiary)] ut-num shrink-0">
                    约 {sec.est_tokens} 字元
                  </span>
                </div>
                {sec.preview ? (
                  <p className="text-xs text-[var(--ink-secondary)] leading-relaxed line-clamp-3">
                    {sec.preview}
                  </p>
                ) : null}
              </div>
            ))}
          </div>
        ) : viewMode === 'raw' ? (
          /* Raw Source Text View */
          <div data-testid="kb-viewer-raw" className="flex-1 min-h-0 overflow-y-auto px-4 py-3">
            {origLoading ? (
              <div className="py-8 text-center text-xs text-[var(--ink-tertiary)]">正在拉取原文…</div>
            ) : (
              <CodeBlock
                text={origText ?? detail.preview_text ?? ''}
                lang={
                  viewerFormat === 'html'
                    ? 'html'
                    : viewerFormat === 'online_snapshot'
                      ? 'json'
                      : viewerFormat === 'markdown'
                        ? 'markdown'
                        : 'text'
                }
              />
            )}
          </div>
        ) : viewerFormat === 'office' ? (
          /* CASE 4: DOCX / DOC / PPTX / PPT / XLSX / XLS — Structured Text default + On-Demand 「原版排版 (PDF)」 Toggle */
          viewMode === 'office_pdf' ? (
            <div data-testid="kb-viewer-office-pdf" className="flex-1 min-h-0 flex flex-col overflow-hidden">
              {officePdfLoading ? (
                <div className="flex-1 flex flex-col items-center justify-center gap-2.5 text-xs text-[var(--ink-tertiary)] p-6">
                  <span className="w-2 h-2 rounded-full bg-[var(--accent)] animate-pulse" />
                  <span>
                    正在生成并加载原版排版 PDF…
                    {officePdfProgress
                      ? ` (${formatFileSize(officePdfProgress.loaded)}${officePdfProgress.total ? ` / ${formatFileSize(officePdfProgress.total)}` : ''})`
                      : ''}
                  </span>
                  <button
                    type="button"
                    onClick={handleSwitchToOfficeStructured}
                    className="ut-btn-ghost px-2.5 py-1 text-xs"
                  >
                    先看结构化正文
                  </button>
                </div>
              ) : officePdfBlobUrl && (!isMobilePdf || officePdfMobileInline) ? (
                <iframe
                  data-testid="kb-office-pdf-iframe"
                  title={`${doc.title} 原版排版预览`}
                  src={officePdfBlobUrl}
                  referrerPolicy="no-referrer"
                  className="w-full h-full border-0 bg-[var(--bg-surface)]"
                />
              ) : officePdfBlobUrl ? (
                /* Mobile Office PDF Fallback: New-Tab / Download + Optional Inline + Structured Text */
                <div className="flex-1 min-h-0 overflow-y-auto px-5 py-4 flex flex-col gap-4">
                  <div className="ut-card p-4 flex flex-col gap-3">
                    <div className="text-[13.5px] font-semibold text-[var(--ink-primary)]">
                      移动浏览器原版排版 PDF 阅览
                    </div>
                    <p className="text-xs text-[var(--ink-secondary)] leading-relaxed">
                      移动端浏览器对内嵌 PDF 支持有限，推荐使用新标签全屏翻阅或直接下载原件查看。
                    </p>
                    <div className="flex items-center gap-2 flex-wrap">
                      <button
                        type="button"
                        onClick={() => window.open(officePdfBlobUrl, '_blank', 'noopener,noreferrer')}
                        className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
                      >
                        <ExternalLink size={12} aria-hidden="true" />
                        <span>新标签打开原版 PDF</span>
                      </button>
                      {detail.vault.stored ? (
                        <button
                          type="button"
                          disabled={downloading}
                          onClick={() => void handleDownloadOriginal()}
                          className="ut-btn-sec px-3 py-1.5 text-xs inline-flex items-center gap-1.5"
                        >
                          <Download size={12} aria-hidden="true" />
                          <span>下载 {docKindLabel(doc.kind)} 原件</span>
                        </button>
                      ) : null}
                      <button
                        type="button"
                        onClick={() => setOfficePdfMobileInline(true)}
                        className="ut-btn-ghost px-2.5 py-1.5 text-xs"
                      >
                        仍尝试页内嵌入
                      </button>
                    </div>
                  </div>
                  {renderedMdTree ? <Markdown tree={renderedMdTree} /> : null}
                </div>
              ) : (
                <div className="flex-1 flex flex-col items-center justify-center gap-2.5 text-xs text-[var(--ink-tertiary)] p-6">
                  <span>尚未加载原版排版 PDF 预览</span>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      onClick={() => void handleOpenOfficePdfPreview()}
                      className="ut-btn-primary px-3 py-1.5 text-xs font-medium"
                    >
                      加载原版排版 (PDF)
                    </button>
                    <button
                      type="button"
                      onClick={handleSwitchToOfficeStructured}
                      className="ut-btn-ghost px-2.5 py-1.5 text-xs"
                    >
                      返回结构化正文
                    </button>
                  </div>
                </div>
              )}
            </div>
          ) : (
            <div data-testid="kb-viewer-office" className="flex-1 min-h-0 overflow-y-auto px-5 py-4 flex flex-col gap-4">
              {officePdfNotice ? (
                <div
                  role="status"
                  data-testid="kb-office-pdf-notice"
                  className="px-3.5 py-2.5 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)]/75 text-xs text-[var(--ink-secondary)] flex items-center justify-between gap-2"
                >
                  <span>{officePdfNotice}</span>
                  <button
                    type="button"
                    aria-label="关闭提示"
                    onClick={() => setOfficePdfNotice(null)}
                    className="p-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] shrink-0"
                  >
                    <Icon name="close" size={12} />
                  </button>
                </div>
              ) : null}
              <div className="ut-card px-4 py-3 flex items-center justify-between gap-3 flex-wrap">
                <div className="min-w-0">
                  <div className="text-xs font-semibold text-[var(--ink-primary)]">
                    {docKindLabel(doc.kind)} 结构化阅览
                  </div>
                  <div className="text-[11.5px] text-[var(--ink-tertiary)] mt-0.5">
                    已即时展示章节大纲、正文与表格；可按需切换「原版排版 (PDF)」或下载原件查看。
                  </div>
                </div>
                {detail.vault.stored ? (
                  <div className="flex items-center gap-1.5 shrink-0 flex-wrap">
                    <button
                      type="button"
                      data-testid="kb-office-open-pdf-btn"
                      onClick={() => void handleOpenOfficePdfPreview()}
                      className="ut-btn-sec px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
                    >
                      <FileText size={12} aria-hidden="true" />
                      <span>原版排版 (PDF)</span>
                    </button>
                    <button
                      type="button"
                      disabled={downloading}
                      onClick={() => void handleDownloadOriginal()}
                      className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
                    >
                      <Download size={12} aria-hidden="true" />
                      <span>{downloading ? '下载中…' : `下载 ${docKindLabel(doc.kind)} 原件`}</span>
                    </button>
                  </div>
                ) : null}
              </div>
              {renderedMdTree ? (
                <Markdown tree={renderedMdTree} />
              ) : (
                <div className="text-xs text-[var(--ink-tertiary)]">该文档暂无可展示的提取正文。</div>
              )}
            </div>
          )
        ) : origLoading ? (
          /* Loading Original Stream Progress */
          <div className="flex-1 flex flex-col items-center justify-center gap-2 text-xs text-[var(--ink-tertiary)] p-6">
            <span className="w-2 h-2 rounded-full bg-[var(--accent)] animate-pulse" />
            <span>
              正在安全拉取原件…
              {origProgress
                ? ` (${formatFileSize(origProgress.loaded)}${origProgress.total ? ` / ${formatFileSize(origProgress.total)}` : ''})`
                : ''}
            </span>
          </div>
        ) : viewerFormat === 'pdf' ? (
          /* CASE 2: PDF Viewer (Desktop blob: iframe + Mobile New-Tab/Download & Outline fallback) */
          <div data-testid="kb-viewer-pdf" className="flex-1 min-h-0 flex flex-col overflow-hidden">
            {origError ? (
              <div className="p-4 flex flex-col gap-3">
                <div className="p-3 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)]">
                  {origError}
                </div>
                {renderedMdTree ? (
                  <div className="overflow-y-auto px-1">
                    <Markdown tree={renderedMdTree} />
                  </div>
                ) : null}
              </div>
            ) : pdfBlobUrl && (!isMobilePdf || mobileInlinePdf) ? (
              <iframe
                data-testid="kb-pdf-iframe"
                title={doc.title}
                src={pdfBlobUrl}
                referrerPolicy="no-referrer"
                className="w-full h-full border-0 bg-[var(--bg-surface)]"
              />
            ) : (
              /* Mobile PDF Fallback or Unarchived PDF: Prominent Open / Download + PageIndex Outline */
              <div className="flex-1 min-h-0 overflow-y-auto px-5 py-4 flex flex-col gap-4">
                <div className="ut-card p-4 flex flex-col gap-3">
                  <div className="text-[13.5px] font-semibold text-[var(--ink-primary)]">
                    {pdfBlobUrl ? '移动浏览器原版 PDF 阅览' : 'PDF 原件大纲与摘录'}
                  </div>
                  <p className="text-xs text-[var(--ink-secondary)] leading-relaxed">
                    {pdfBlobUrl
                      ? '移动端浏览器对内嵌 PDF 支持有限，推荐使用新标签全屏翻阅或直接下载到本地阅读。'
                      : '该 PDF 尚未完成全量存档，下方展示已索引的章节大纲与正文摘录。'}
                  </p>
                  <div className="flex items-center gap-2 flex-wrap">
                    {pdfBlobUrl ? (
                      <button
                        type="button"
                        onClick={() => window.open(pdfBlobUrl, '_blank', 'noopener,noreferrer')}
                        className="ut-btn-primary px-3 py-1.5 text-xs font-medium inline-flex items-center gap-1.5"
                      >
                        <ExternalLink size={12} aria-hidden="true" />
                        <span>新标签打开原版 PDF</span>
                      </button>
                    ) : null}
                    {detail.vault.stored ? (
                      <button
                        type="button"
                        disabled={downloading}
                        onClick={() => void handleDownloadOriginal()}
                        className="ut-btn-sec px-3 py-1.5 text-xs inline-flex items-center gap-1.5"
                      >
                        <Download size={12} aria-hidden="true" />
                        <span>下载 PDF 原件</span>
                      </button>
                    ) : null}
                    {pdfBlobUrl && isMobilePdf ? (
                      <button
                        type="button"
                        onClick={() => setMobileInlinePdf(true)}
                        className="ut-btn-ghost px-2.5 py-1.5 text-xs"
                      >
                        仍尝试页内嵌入
                      </button>
                    ) : null}
                  </div>
                </div>
                {renderedMdTree ? <Markdown tree={renderedMdTree} /> : null}
              </div>
            )}
          </div>
        ) : viewerFormat === 'html' ? (
          /* CASE 3: HTML Viewer (Electron ut-artifact:// OR Browser strict `<iframe sandbox="" srcDoc={withStrictMetaCsp(html)}>`) */
          <div data-testid="kb-viewer-html" className="flex-1 min-h-0 flex flex-col overflow-hidden">
            {origError ? (
              <div className="p-4 text-xs text-[var(--status-danger)]">{origError}</div>
            ) : stagedHtml ? (
              <iframe
                key={`${stagedHtml.token}:${htmlReloadNonce}`}
                data-testid="kb-html-desktop-iframe"
                title={doc.title}
                src={stagedHtml.url}
                sandbox={KB_DESKTOP_ARTIFACT_SANDBOX}
                referrerPolicy="no-referrer"
                className="w-full h-full border-0 bg-[var(--bg-surface)]"
              />
            ) : strictBrowserHtml ? (
              <iframe
                data-testid="kb-html-browser-iframe"
                title={doc.title}
                srcDoc={strictBrowserHtml}
                sandbox={KB_BROWSER_HTML_SANDBOX}
                referrerPolicy="no-referrer"
                className="w-full h-full border-0 bg-[var(--bg-surface)]"
              />
            ) : (
              <div className="flex-1 min-h-0 overflow-y-auto px-5 py-4">
                {renderedMdTree ? (
                  <Markdown tree={renderedMdTree} />
                ) : (
                  <div className="text-xs text-[var(--ink-tertiary)]">暂无可预览的网页内容</div>
                )}
              </div>
            )}
          </div>
        ) : viewerFormat === 'csv' && csvTable ? (
          /* CASE 5: CSV Table Preview */
          <div data-testid="kb-viewer-csv" className="flex-1 min-h-0 overflow-auto px-4 py-3 flex flex-col gap-2">
            <div className="flex items-center gap-1.5 text-xs text-[var(--ink-tertiary)]">
              <Table2 size={12} aria-hidden="true" />
              <span>
                共展示 {csvTable.rows.length} 行 × {csvTable.headers.length} 列
                {csvTable.truncated || origTruncated ? '（已按预览上限截断，下载原件查看全部）' : ''}
              </span>
            </div>
            <div className="overflow-x-auto rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
              <table className="w-full text-left text-xs border-collapse">
                {csvTable.headers.length > 0 ? (
                  <thead className="bg-[var(--bg-subtle)] border-b border-[var(--border-subtle)]">
                    <tr>
                      {csvTable.headers.map((h, i) => (
                        <th key={i} className="px-2.5 py-1.5 font-semibold text-[var(--ink-primary)] whitespace-nowrap">
                          {h}
                        </th>
                      ))}
                    </tr>
                  </thead>
                ) : null}
                <tbody className="divide-y divide-[var(--border-subtle)]">
                  {csvTable.rows.map((row, rIdx) => (
                    <tr key={rIdx} className="hover:bg-[var(--bg-subtle)]/50">
                      {row.map((cell, cIdx) => (
                        <td key={cIdx} className="px-2.5 py-1.5 text-[var(--ink-secondary)] whitespace-nowrap max-w-[260px] truncate">
                          {cell}
                        </td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        ) : (
          /* CASE 6: Markdown / TXT / Feishu Online Snapshot / Binary Fallback */
          <div data-testid="kb-viewer-markdown" className="flex-1 min-h-0 overflow-y-auto px-5 py-4 flex flex-col gap-3">
            {origError ? (
              <div className="p-2.5 rounded-[var(--r-inset)] bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)]">
                {origError}
              </div>
            ) : null}

            {snapshotDoc ? (
              <div className="ut-card px-3.5 py-2.5 flex flex-col gap-1 text-xs">
                <div className="flex items-center justify-between gap-2">
                  <span className="font-semibold text-[var(--ink-primary)]">
                    {docKindLabel(snapshotDoc.kind || doc.kind)}原件快照
                  </span>
                  {snapshotDoc.ts ? (
                    <span className="text-[11px] text-[var(--ink-tertiary)] ut-num">{snapshotDoc.ts}</span>
                  ) : null}
                </div>
                {snapshotDoc.people.length > 0 ? (
                  <div className="text-[11.5px] text-[var(--ink-secondary)]">
                    参与人：{snapshotDoc.people.join('、')}
                  </div>
                ) : null}
              </div>
            ) : null}

            {origTruncated ? (
              <div className="px-3 py-1.5 rounded-[var(--r-micro)] bg-[var(--status-pending-bg)] text-xs text-[var(--status-warn)]">
                原件体积较大，当前已截断预览；可点击右上角「下载原件」获取完整文件（{origFilename || doc.title}）。
              </div>
            ) : null}

            {viewerFormat === 'text' && origText !== null ? (
              <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-relaxed text-[var(--ink-primary)] select-text">
                {origText}
              </pre>
            ) : renderedMdTree ? (
              <Markdown tree={renderedMdTree} />
            ) : (
              <div className="text-xs text-[var(--ink-tertiary)]">
                该原件为二进制格式，暂不支持页内直接预览；请点击右上角「下载原件」在本地应用打开。
              </div>
            )}
          </div>
        )}
      </div>
    </section>
  )
}
