// Unit, Store/Writes integration, SSR smoke, and strict CSP/security/hygiene tests
// for Wave 2-C 3-Pane Project Knowledge Workbench (`clients/web/src/views/kb/*` & `KbWorkbenchPanel.tsx`).
// Fictional test data only.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { after, before, describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import { gzipSync } from 'node:zlib'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { createServer, type ViteDevServer } from 'vite'
import type { KbDocSummary } from '../../../protocol/api/kb.ts'
import { Writes } from '../../shared/src/conn/writes.ts'
import { Store } from '../../shared/src/store/store.ts'
import { makeW5Actions } from '../../shared/src/w5/actions.ts'
import {
  isEditableEventTarget,
  KB_AUTO_COLLAPSE_SIDEBAR_MAX_WIDTH,
  resolveWorkbenchNavShortcut,
  shouldAutoCollapseSidebarForKb,
} from '../src/lib/workbench.ts'
import {
  buildKbDocsQueryParams,
  classifyViewerFormat,
  computeFreshEntityIds,
  consumePendingKbOpen,
  createOfficePdfPreviewController,
  DEFAULT_KB_DOC_FILTERS,
  dispatchOpenKb,
  DOC_CLASS_LIST,
  extractArtCitations,
  filterAndFoldDocs,
  filterSessionTurns,
  formatVersionBadge,
  groupEntitiesForTree,
  gunzipBytesToText,
  hasPdfMagicBytes,
  hasPendingKbOpen,
  inferSuggestedRule,
  isOfficePreviewableDoc,
  KB_BROWSER_HTML_SANDBOX,
  KB_DESKTOP_ARTIFACT_SANDBOX,
  KB_HTML_STRICT_META_CSP,
  OFFICE_PREVIEW_RPC_TIMEOUT_MS,
  OFFICE_PREVIEW_UNAVAILABLE_NOTICE,
  paginateSessionTurns,
  parseCsvPreview,
  parseOnlineSnapshot,
  parseRawSessionJsonl,
  pullKbOriginal,
  SESSION_TURNS_PER_PAGE,
  splitArtCitationSegments,
  synthesizeEntitiesFromDocs,
  validateRulePattern,
  withStrictMetaCsp,
  type WikiEntityCard,
} from '../src/views/kb/kb-helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const readWeb = (rel: string) => readFileSync(path.join(webRoot, rel), 'utf8')
const BANNED_HONORIFIC = '\u4e3b\u4eba'

function makeDoc(over: Partial<KbDocSummary> = {}): KbDocSummary {
  return {
    id: 'art:demo:1',
    entity_id: 'work:alpha',
    domain: 'work:main',
    kind: 'markdown',
    title: 'Alpha 架构方案',
    uri: 'file:///demo/projects/alpha/方案汇报_v1.md',
    doc_class: 'proposal_deck',
    lifecycle_status: 'canonical',
    lifecycle_source: 'auto',
    superseded_by: null,
    doc_family_id: 'fam:alpha:arch',
    version_label: 'v21',
    version_count: 1,
    pin_canonical: false,
    inbox_state: 'resolved',
    classification_source: 'l2_rule',
    entity_confidence: 1,
    vault_status: 'stored',
    blob_mime: 'text/markdown',
    original_bytes: 12_400,
    mtime: 1_760_000_000_000,
    ...over,
  }
}

function makeEntity(over: Partial<WikiEntityCard> = {}): WikiEntityCard {
  return {
    id: 'work:alpha',
    kind: 'project',
    domain: 'work:main',
    name: 'Alpha 平台',
    path: 'projects/alpha.md',
    visibility: 'work',
    exists: true,
    dirty: false,
    compiled_at: '2026-12-06T12:00:00Z',
    commit_sha: 'abc1234',
    canonical_doc_count: 12,
    last_doc_mtime: 1_760_000_000_000,
    matter_count: 2,
    ...over,
  }
}

describe('KB Workbench family folding, draft/legacy default hiding & 8-class filters', () => {
  it('folds same-family versions into 1 canonical row and formats version pill accurately', () => {
    const docs: KbDocSummary[] = [
      makeDoc({
        id: 'art:v19',
        title: 'Alpha 方案 v19',
        doc_family_id: 'fam:alpha:proposal',
        version_label: 'v19',
        lifecycle_status: 'superseded',
        mtime: 1_760_000_100_000,
        version_count: 1,
      }),
      makeDoc({
        id: 'art:v21',
        title: 'Alpha 方案 v21 最终版',
        doc_family_id: 'fam:alpha:proposal',
        version_label: 'v21',
        lifecycle_status: 'canonical',
        mtime: 1_760_000_500_000,
        version_count: 6,
      }),
      makeDoc({
        id: 'art:v20',
        title: 'Alpha 方案 v20',
        doc_family_id: 'fam:alpha:proposal',
        version_label: 'v20',
        lifecycle_status: 'superseded',
        mtime: 1_760_000_300_000,
        version_count: 1,
      }),
    ]

    const folded = filterAndFoldDocs(docs, {
      showDrafts: DEFAULT_KB_DOC_FILTERS.showDrafts,
      showLegacy: DEFAULT_KB_DOC_FILTERS.showLegacy,
    })
    assert.equal(folded.length, 1, 'same doc_family_id must fold into 1 canonical row')
    assert.equal(folded[0]!.id, 'art:v21')
    assert.equal(folded[0]!.version_count, 6)
    assert.equal(formatVersionBadge(folded[0]!), 'v21 · 共 6 版')

    // Explicit pin_canonical overrides a newer mtime sibling
    const pinnedWinner = filterAndFoldDocs(
      [
        makeDoc({
          id: 'art:pinned',
          doc_family_id: 'fam:pin',
          version_label: 'v3',
          pin_canonical: true,
          mtime: 1000,
        }),
        makeDoc({
          id: 'art:newer',
          doc_family_id: 'fam:pin',
          version_label: 'v4',
          pin_canonical: false,
          mtime: 9000,
        }),
      ],
      { showDrafts: false, showLegacy: false },
    )
    assert.equal(pinnedWinner.length, 1)
    assert.equal(pinnedWinner[0]!.id, 'art:pinned')
    assert.equal(pinnedWinner[0]!.version_count, 2)
    assert.equal(formatVersionBadge(pinnedWinner[0]!), 'v3 · 共 2 版')
  })

  it('hides drafts and legacy docs by default, reveals them on toggle, and builds exact API query params', () => {
    assert.equal(DEFAULT_KB_DOC_FILTERS.showDrafts, false)
    assert.equal(DEFAULT_KB_DOC_FILTERS.showLegacy, false)

    // Default query parameters for entity view
    const defaultQuery = buildKbDocsQueryParams({ kind: 'entity', entityId: 'work:alpha' }, DEFAULT_KB_DOC_FILTERS)
    assert.equal(defaultQuery.entity_id, 'work:alpha')
    assert.equal(defaultQuery.lifecycle, 'canonical')
    assert.equal(defaultQuery.grouped, '1')

    // Toggling showDrafts or showLegacy switches lifecycle to 'all'
    const withDraftsQuery = buildKbDocsQueryParams(
      { kind: 'entity', entityId: 'work:alpha' },
      { ...DEFAULT_KB_DOC_FILTERS, showDrafts: true },
    )
    assert.equal(withDraftsQuery.lifecycle, 'all')

    const withLegacyQuery = buildKbDocsQueryParams(
      { kind: 'entity', entityId: 'work:alpha' },
      { ...DEFAULT_KB_DOC_FILTERS, showLegacy: true },
    )
    assert.equal(withLegacyQuery.lifecycle, 'all')

    // Inbox & Legacy Archive targets build exact dedicated queries
    const inboxQuery = buildKbDocsQueryParams({ kind: 'inbox' }, DEFAULT_KB_DOC_FILTERS)
    assert.equal(inboxQuery.inbox, '1')
    assert.equal(inboxQuery.lifecycle, 'all')
    assert.equal(inboxQuery.grouped, '0')
    const legacyQuery = buildKbDocsQueryParams({ kind: 'legacy_all' }, DEFAULT_KB_DOC_FILTERS)
    assert.equal(legacyQuery.lifecycle, 'legacy')
    assert.equal(legacyQuery.grouped, '1')

    // Client-side filter behavior across canonical / draft / legacy
    const mixed: KbDocSummary[] = [
      makeDoc({ id: 'd_canon', doc_family_id: 'fam:1', lifecycle_status: 'canonical', doc_class: 'decision_final' }),
      makeDoc({ id: 'd_draft', doc_family_id: 'fam:2', lifecycle_status: 'draft', doc_class: 'draft_scratch' }),
      makeDoc({ id: 'd_legacy', doc_family_id: 'fam:3', lifecycle_status: 'legacy', doc_class: 'tech_spec' }),
    ]

    assert.deepEqual(
      filterAndFoldDocs(mixed, { showDrafts: false, showLegacy: false }).map((d) => d.id),
      ['d_canon'],
    )
    assert.deepEqual(
      filterAndFoldDocs(mixed, { showDrafts: true, showLegacy: false }).map((d) => d.id),
      ['d_canon', 'd_draft'],
    )
    assert.deepEqual(
      filterAndFoldDocs(mixed, { showDrafts: false, showLegacy: true }).map((d) => d.id),
      ['d_canon', 'd_legacy'],
    )

    // 8 semantic doc_class definitions match the spec cleanly
    assert.deepEqual(
      DOC_CLASS_LIST.map((c) => c.label),
      [
        '定稿与决策',
        '方案与汇报',
        '架构与技术',
        '调研与参考',
        '会议、邮件与讨论',
        '数据与台账',
        '代码库与 PR',
        '过程草稿与素材',
      ],
    )
    assert.deepEqual(
      filterAndFoldDocs(mixed, { showDrafts: false, showLegacy: true, docClass: 'tech_spec' }).map((d) => d.id),
      ['d_legacy'],
    )
  })

  it('groups entities cleanly into work, studies, external, and legacy buckets and handles 404 fallback synthesis', () => {
    const entities: WikiEntityCard[] = [
      makeEntity({ id: 'work:beta', name: 'Beta 项目', domain: 'work:main', last_doc_mtime: 2000 }),
      makeEntity({ id: 'work:alpha', name: 'Alpha 平台', domain: 'work:main', last_doc_mtime: 5000 }),
      makeEntity({ id: 'studies/bazi', name: '八字研习', domain: 'study:personal', path: 'studies/bazi.md', visibility: 'owner', last_doc_mtime: 4000 }),
      makeEntity({ id: 'ref:external:rfc', name: '外部规范', domain: 'ref:external', last_doc_mtime: 1000 }),
      makeEntity({ id: 'legacy:2024-old', name: '旧归档项目', domain: 'archive:legacy', last_doc_mtime: 500 }),
    ]

    const grouped = groupEntitiesForTree(entities, '')
    assert.deepEqual(grouped.work.map((e) => e.id), ['work:alpha', 'work:beta'])
    assert.deepEqual(grouped.studies.map((e) => e.id), ['studies/bazi'])
    assert.deepEqual(grouped.external.map((e) => e.id), ['ref:external:rfc'])
    assert.deepEqual(grouped.legacy.map((e) => e.id), ['legacy:2024-old'])

    const filtered = groupEntitiesForTree(entities, '八字')
    assert.equal(filtered.work.length, 0)
    assert.deepEqual(filtered.studies.map((e) => e.id), ['studies/bazi'])

    // 404 fallback synthesis from /api/v1/kb/docs items
    const synth = synthesizeEntitiesFromDocs(
      [
        makeDoc({ id: 'a1', entity_id: 'work:gamma', lifecycle_status: 'canonical', mtime: 3000 }),
        makeDoc({ id: 'a2', entity_id: 'work:gamma', lifecycle_status: 'draft', mtime: 4000 }),
        makeDoc({ id: 'a3', entity_id: null, inbox_state: 'pending' }),
      ],
      1,
      42,
    )
    assert.equal(synth.inbox_pending, 1)
    assert.equal(synth.entities.length, 1)
    assert.equal(synth.entities[0]!.id, 'work:gamma')
    assert.equal(synth.entities[0]!.canonical_doc_count, 1)
  })
})

describe('POST /api/v1/kb/doc-meta mutations, Inbox remember_rule & real-time Store events', () => {
  it('sends exact payloads via w5.updateKbDocMeta for Pin Canonical, Mark Legacy, and Inbox triage with remember_rule', async () => {
    const store = new Store()
    const captured: { method: string; path: string; body: unknown }[] = []
    const fakeConn = {
      live: true,
      request: async (method: string, reqPath: string, opts?: { body?: unknown }) => {
        captured.push({ method, path: reqPath, body: opts?.body })
        const seq = captured.length
        // Simulate hub stream cursor catching up right after write answer
        queueMicrotask(() => store.beat(seq))
        return {
          t: 'res' as const,
          id: `req_${seq}`,
          status: 200,
          seq,
          body: { ok: true, seq, artifact_id: 'art:1', rule_id: 'rule_1', rule_applied_count: 1 },
        }
      },
      subscribe: () => () => {},
    }
    const writes = new Writes({ conn: fakeConn as never, store })
    const w5 = makeW5Actions(writes, store)

    // 1. 1-click Pin Canonical
    const rPin = await w5.updateKbDocMeta({
      artifact_id: 'art:v20',
      pin_canonical: true,
      lifecycle_status: 'canonical',
    })
    assert.equal(rPin.ok, true)
    assert.equal(captured[0]!.method, 'POST')
    assert.equal(captured[0]!.path, '/api/v1/kb/doc-meta')
    assert.deepEqual(captured[0]!.body, {
      artifact_id: 'art:v20',
      pin_canonical: true,
      lifecycle_status: 'canonical',
    })

    // 2. 1-click Mark Legacy
    const rLegacy = await w5.updateKbDocMeta({
      artifact_id: 'art:old',
      lifecycle_status: 'legacy',
      pin_canonical: false,
    })
    assert.equal(rLegacy.ok, true)
    assert.deepEqual(captured[1]!.body, {
      artifact_id: 'art:old',
      lifecycle_status: 'legacy',
      pin_canonical: false,
    })

    // 3. Inbox triage reassign + remember_rule
    const inboxDoc = makeDoc({
      id: 'art:inbox:1',
      uri: 'file:///demo/docs/alpha-roadmap/q4-plan.pdf',
      entity_id: null,
      inbox_state: 'pending',
    })
    const suggested = inferSuggestedRule(inboxDoc)
    assert.equal(suggested.match_field, 'path_prefix')
    assert.ok(suggested.pattern.includes('/alpha-roadmap/'))
    assert.equal(validateRulePattern(suggested.pattern), null)
    assert.ok(validateRulePattern('***') !== null, 'wildcard-only pattern must be rejected')
    assert.ok(validateRulePattern('ab') !== null, 'too-short pattern must be rejected')

    const rTriage = await w5.updateKbDocMeta({
      artifact_id: inboxDoc.id,
      entity_id: 'work:alpha',
      doc_class: 'proposal_deck',
      remember_rule: {
        match_field: suggested.match_field,
        pattern: suggested.pattern,
      },
    })
    assert.equal(rTriage.ok, true)
    assert.deepEqual(captured[2]!.body, {
      artifact_id: 'art:inbox:1',
      entity_id: 'work:alpha',
      doc_class: 'proposal_deck',
      remember_rule: {
        match_field: 'path_prefix',
        pattern: suggested.pattern,
      },
    })
  })

  it('tracks live kb_doc and wiki_entity Store events and computes fresh "刚更新" entity IDs', () => {
    const store = new Store()
    store.ev({
      t: 'ev',
      seq: 101,
      op: 'upsert',
      entity: 'kb_doc',
      id: 'art:live:1',
      data: {
        id: 'art:live:1',
        entity_id: 'work:alpha',
        domain: 'work:main',
        title: '最新架构定稿',
        doc_class: 'decision_final',
        lifecycle_status: 'canonical',
        doc_family_id: 'fam:live',
        inbox_state: 'resolved',
        vault_status: 'stored',
        version_label: 'v2',
        version_count: 2,
        mtime: 1_760_000_999_000,
        ts: 1_760_000_999_000,
      },
    })
    store.ev({
      t: 'ev',
      seq: 102,
      op: 'upsert',
      entity: 'wiki_entity',
      id: 'work:beta',
      data: {
        id: 'work:beta',
        path: 'projects/beta.md',
        title: 'Beta 项目',
        visibility: 'work',
        compiled_at: '2026-12-07T08:00:00Z',
        dirty: false,
        commit_sha: 'def5678',
        ts: 1_760_001_000_000,
      },
    })

    assert.equal(store.list('kb_doc').length, 1)
    assert.equal(store.list('wiki_entity').length, 1)

    const fresh = computeFreshEntityIds({
      manualFreshIds: new Set(['studies/bazi']),
      liveKbDocs: store.list('kb_doc'),
      liveWikiEntities: store.list('wiki_entity'),
      mountTs: 1_760_000_500_000,
    })
    assert.equal(fresh.has('work:alpha'), true)
    assert.equal(fresh.has('work:beta'), true)
    assert.equal(fresh.has('studies/bazi'), true)

    // Clicking an entity records its seenEntityTs watermark and immediately clears its "刚更新" dot
    const afterDismissAlpha = computeFreshEntityIds({
      manualFreshIds: new Set(['studies/bazi']),
      liveKbDocs: store.list('kb_doc'),
      liveWikiEntities: store.list('wiki_entity'),
      mountTs: 1_760_000_500_000,
      seenEntityTs: new Map([['work:alpha', 1_760_000_999_000]]),
    })
    assert.equal(afterDismissAlpha.has('work:alpha'), false, 'dismissed entity must not stay lit from old events')
    assert.equal(afterDismissAlpha.has('work:beta'), true)

    // A brand-new event arriving strictly after seenEntityTs re-lights the entity
    store.ev({
      t: 'ev',
      seq: 103,
      op: 'upsert',
      entity: 'kb_doc',
      id: 'art:live:2',
      data: {
        id: 'art:live:2',
        entity_id: 'work:alpha',
        domain: 'work:main',
        title: '二次更新文档',
        doc_class: 'decision_final',
        lifecycle_status: 'canonical',
        doc_family_id: 'fam:live2',
        inbox_state: 'resolved',
        vault_status: 'stored',
        version_label: 'v3',
        version_count: 3,
        mtime: 1_760_002_000_000,
        ts: 1_760_002_000_000,
      },
    })
    const afterNewEvent = computeFreshEntityIds({
      manualFreshIds: new Set(),
      liveKbDocs: store.list('kb_doc'),
      liveWikiEntities: store.list('wiki_entity'),
      mountTs: 1_760_000_500_000,
      seenEntityTs: new Map([['work:alpha', 1_760_000_999_000]]),
    })
    assert.equal(afterNewEvent.has('work:alpha'), true, 'newer event past seenEntityTs must re-light entity')

    // Cross-view jump bridge helpers work cleanly
    dispatchOpenKb({ entityId: 'work:alpha', artifactId: 'art:live:1' })
    assert.equal(hasPendingKbOpen(), true)
    assert.deepEqual(consumePendingKbOpen(), { entityId: 'work:alpha', artifactId: 'art:live:1' })
    assert.equal(hasPendingKbOpen(), false)
  })
})

describe('HTML strict sandbox="" & Meta CSP injection, PDF safety & format classification', () => {
  it('enforces empty browser sandbox="" (no scripts, no same-origin) and strips attacker CSP/base tags', () => {
    assert.equal(KB_BROWSER_HTML_SANDBOX, '')
    assert.equal(KB_BROWSER_HTML_SANDBOX.includes('allow-scripts'), false)
    assert.equal(KB_BROWSER_HTML_SANDBOX.includes('allow-same-origin'), false)
    assert.equal(KB_DESKTOP_ARTIFACT_SANDBOX.includes('allow-same-origin'), false)
    assert.equal(
      KB_HTML_STRICT_META_CSP,
      "default-src 'none'; style-src 'unsafe-inline'; img-src data:",
    )

    const hostileHtml = [
      '<!doctype html><html><head>',
      '<meta http-equiv="Content-Security-Policy" content="default-src * \'unsafe-inline\' \'unsafe-eval\'">',
      '<meta http-equiv="refresh" content="0;url=https://evil.invalid/phish">',
      '<meta content="0;url=https://evil.invalid/rev" http-equiv=refresh>',
      '<base href="https://evil.invalid/">',
      '<title>Report</title>',
      '</head><body><h1>Hello</h1><script>alert(1)</script></body></html>',
    ].join('')

    const safeDoc = withStrictMetaCsp(hostileHtml)
    assert.equal(safeDoc.includes('evil.invalid'), false, 'attacker <base> and meta refresh tags must be stripped')
    assert.equal(safeDoc.includes('unsafe-eval'), false, 'attacker CSP meta tag must be stripped')
    assert.equal(/http-equiv\s*=\s*["']?refresh/i.test(safeDoc), false, '<meta http-equiv="refresh"> must be stripped')
    assert.ok(
      safeDoc.includes(
        `<meta http-equiv="Content-Security-Policy" content="${KB_HTML_STRICT_META_CSP}">`,
      ),
      'strict meta CSP must be injected inside <head>',
    )

    // Leading HTML comment containing fake <head> / <html> must NOT trap our CSP meta inside the comment!
    const commentedAttack =
      '<!-- preview <head><title>fake</title></head> -->\n<!doctype html><html><head><title>Real</title></head><body>Hi</body></html>'
    const safeCommented = withStrictMetaCsp(commentedAttack)
    const commentEnd = safeCommented.indexOf('-->')
    const cspIdx = safeCommented.indexOf(`content="${KB_HTML_STRICT_META_CSP}"`)
    assert.ok(commentEnd > 0 && cspIdx > commentEnd, 'strict meta CSP must be injected outside leading HTML comment')
    assert.ok(
      safeCommented.slice(0, commentEnd).includes('Content-Security-Policy') === false,
      'CSP meta must never be placed inside an HTML comment',
    )

    // Fragment with ONLY a commented <head> wraps cleanly with a real <head> carrying strict meta CSP
    const commentOnlyFrag = '<!-- <head><html> --><div>body only</div>'
    const safeCommentOnly = withStrictMetaCsp(commentOnlyFrag)
    const realHeadIdx = safeCommentOnly.indexOf('<head>')
    const realCspIdx = safeCommentOnly.indexOf(`content="${KB_HTML_STRICT_META_CSP}"`)
    assert.ok(realHeadIdx >= 0 && realCspIdx > realHeadIdx && realCspIdx < safeCommentOnly.indexOf('<!-- <head>'))

    // Fragment without <head> gets wrapped cleanly with strict meta CSP
    const frag = withStrictMetaCsp('<p>plain fragment</p>')
    assert.ok(frag.includes('<!doctype html>'))
    assert.ok(frag.includes('<head>'))
    assert.ok(frag.includes(KB_HTML_STRICT_META_CSP))
    assert.ok(frag.includes('<p>plain fragment</p>'))
  })

  it('classifies all supported original document formats accurately', () => {
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'markdown', blob_mime: 'text/markdown', uri: 'notes.md' })), 'markdown')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'txt', blob_mime: 'text/plain', uri: 'readme.txt' })), 'text')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'csv', blob_mime: 'text/csv', uri: 'ledger.csv' })), 'csv')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'feishu_doc', blob_mime: 'application/json', uri: 'feishu://doc/1' })), 'online_snapshot')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'pdf', blob_mime: 'application/pdf', uri: 'spec.pdf' })), 'pdf')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'html', blob_mime: 'text/html', uri: 'deck.html' })), 'html')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'docx', blob_mime: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document', uri: 'contract.docx' })), 'office')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'doc', blob_mime: 'application/msword', uri: 'legacy-brief.doc' })), 'office')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'pptx', blob_mime: 'application/vnd.openxmlformats-officedocument.presentationml.presentation', uri: 'pitch.pptx' })), 'office')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'ppt', blob_mime: 'application/vnd.ms-powerpoint', uri: 'deck-2025.ppt' })), 'office')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'xlsx', blob_mime: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet', uri: 'budget.xlsx' })), 'office')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'xls', blob_mime: 'application/vnd.ms-excel', uri: 'ledger-old.xls' })), 'office')
    assert.equal(classifyViewerFormat(makeDoc({ kind: 'session_digest', blob_mime: 'application/x-ndjson', uri: 'session.jsonl.gz' })), 'session')

    // False-positive guards: Feishu snapshot or PDF with Office-like title must NOT be classified as Office
    assert.equal(
      isOfficePreviewableDoc(makeDoc({ kind: 'feishu_doc', blob_mime: 'application/json', uri: 'feishu://doc/9', title: '方案定稿.docx' })),
      false,
    )
    assert.equal(
      classifyViewerFormat(makeDoc({ kind: 'pdf', blob_mime: 'application/pdf', uri: 'file:///demo/spec.docx.pdf', title: 'spec.docx.pdf' })),
      'pdf',
    )
  })

  it('parses Feishu/online ut-online-snapshot/1 JSON and CSV previews gracefully', () => {
    const snap = parseOnlineSnapshot(
      JSON.stringify({
        schema: 'ut-online-snapshot/1',
        source: 'feishu',
        kind: 'feishu_doc',
        title: '周会纪要',
        link: '',
        ts: '2026-12-06T10:00:00Z',
        people: ['研发组'],
        summary: '本周发布确认',
        text: '## 结论\n- 本周发布',
      }),
    )
    assert.ok(snap !== null)
    assert.equal(snap.title, '周会纪要')
    assert.equal(snap.text, '## 结论\n- 本周发布')
    assert.deepEqual(snap.people, ['研发组'])

    const csv = parseCsvPreview('名称,状态,备注\n"Alpha,一期",进行中,"含""引号"""\nBeta,已完成,正常')
    assert.deepEqual(csv.headers, ['名称', '状态', '备注'])
    assert.deepEqual(csv.rows[0], ['Alpha,一期', '进行中', '含"引号"'])
    assert.equal(csv.rows.length, 2)
  })
})

describe('Chunked Vault original pull, gzip decompression & 100% lossless AI session JSONL pagination', () => {
  it('pulls multi-chunk base64 payloads via GET /api/v1/kb/original?decompress=0 and decompresses gzip verbatim', async () => {
    const rawJsonl = [
      JSON.stringify({
        type: 'user',
        timestamp: '2026-12-06T09:00:00Z',
        message: { role: 'user', content: '请检查这段 diff 和测试 stderr' },
      }),
      JSON.stringify({
        type: 'assistant',
        timestamp: '2026-12-06T09:00:12Z',
        message: {
          role: 'assistant',
          content: [
            {
              type: 'text',
              text: '```diff\n- const oldVal = 1;\n+ const newVal = 2;\n```',
            },
            {
              type: 'tool_use',
              name: 'bash',
              input: { command: 'npm test' },
            },
          ],
        },
      }),
      JSON.stringify({
        type: 'user',
        timestamp: '2026-12-06T09:00:18Z',
        message: {
          role: 'user',
          content: [
            {
              type: 'tool_result',
              is_error: true,
              content: `AssertionError: mismatch\n${'E'.repeat(1200)}\nstderr tail marker`,
            },
          ],
        },
      }),
      // Codex response_item record
      JSON.stringify({
        type: 'response_item',
        timestamp: '2026-12-06T09:01:00Z',
        payload: {
          type: 'function_call_output',
          call_id: 'call_42',
          output: `git diff output:\n${'D'.repeat(900)}\nEOF_MARKER`,
        },
      }),
    ].join('\n')

    const gz = gzipSync(Buffer.from(rawJsonl, 'utf8'))
    const mid = Math.floor(gz.length / 2)
    const chunks = [gz.subarray(0, mid), gz.subarray(mid)]
    const queries: Record<string, string>[] = []

    const fakeReq = async (_method: 'GET', _path: string, opts?: { query?: Record<string, string> }) => {
      const q = opts?.query ?? {}
      queries.push(q)
      const off = Number(q.offset ?? 0)
      const part = off === 0 ? chunks[0]! : chunks[1]!
      const next = off === 0 ? chunks[0]!.length : null
      return {
        status: 200,
        body: {
          artifact_id: 'art:sess:1',
          sha256: 'a'.repeat(64),
          mime: 'application/x-ndjson',
          filename: 'session.jsonl.gz',
          content_encoding: 'gzip',
          lifecycle_status: 'canonical',
          total: gz.length,
          offset: off,
          next_offset: next,
          data_b64: part.toString('base64'),
          etag: '"demo-etag-1"',
        },
      }
    }

    const progressEvents: number[] = []
    const pulled = await pullKbOriginal(
      {
        artifactId: 'art:sess:1',
        decompress: false,
        onProgress: (loaded) => progressEvents.push(loaded),
      },
      fakeReq,
    )

    assert.equal(pulled.ok, true)
    assert.equal(queries.length, 2)
    assert.equal(queries[0]!.decompress, '0')
    assert.equal(queries[1]!.offset, String(mid))
    assert.equal(pulled.contentEncoding, 'gzip')
    assert.equal(pulled.bytes.byteLength, gz.length)
    assert.deepEqual(progressEvents, [mid, gz.length])

    // Browser-standard DecompressionStream('gzip') restores the exact original JSONL text
    const decompressed = await gunzipBytesToText(pulled.bytes)
    assert.equal(decompressed.ok, true)
    assert.equal(decompressed.text, rawJsonl)

    // Parse full turns with 100% lossless code blocks, diffs, stderr & >1000 char tool output
    const parsed = parseRawSessionJsonl(decompressed.text)
    assert.equal(parsed.turns.length, 4)
    assert.equal(parsed.turns[0]!.role, 'user')
    assert.equal(parsed.turns[1]!.role, 'assistant')
    assert.ok(parsed.turns[1]!.text.includes('```diff'))
    assert.ok(parsed.turns[1]!.blocks.some((b) => b.kind === 'tool_call' && b.name === 'bash'))

    const errBlock = parsed.turns[2]!.blocks.find((b) => b.kind === 'tool_result')
    assert.ok(errBlock, 'tool_result must be preserved')
    assert.equal(errBlock!.isError, true)
    assert.ok(errBlock!.content.includes('E'.repeat(1200)), 'must NOT truncate tool stderr at 480 chars')
    assert.ok(errBlock!.content.includes('stderr tail marker'))
    assert.equal(errBlock!.content.includes('[code]'), false)

    const codexBlock = parsed.turns[3]!.blocks.find((b) => b.kind === 'tool_result')
    assert.ok(codexBlock?.content.includes('D'.repeat(900)))
    assert.ok(codexBlock?.content.includes('EOF_MARKER'))

    // Aborting mid-pull stops cleanly without fetching remaining chunks
    const abortCtrl = new AbortController()
    let abortedCalls = 0
    const abortRes = await pullKbOriginal(
      {
        artifactId: 'art:sess:abort',
        decompress: false,
        signal: abortCtrl.signal,
      },
      async (_m, _p, opts) => {
        abortedCalls += 1
        abortCtrl.abort()
        return fakeReq(_m, _p, opts)
      },
    )
    assert.equal(abortRes.ok, false)
    if (!abortRes.ok) assert.equal(abortRes.code, 'aborted')
    assert.equal(abortedCalls, 1, 'aborted pull must not issue second chunk request')
  })

  it('paginates raw session turns at 50 per page and filters by role/keyword', () => {
    assert.equal(SESSION_TURNS_PER_PAGE, 50)
    const lines: string[] = []
    for (let i = 0; i < 125; i++) {
      lines.push(
        JSON.stringify({
          role: i % 2 === 0 ? 'user' : 'assistant',
          content: i === 77 ? '特殊关键字: ARCH_DECISION_TRACE' : `turn content #${i}`,
        }),
      )
    }
    const parsed = parseRawSessionJsonl(lines.join('\n'))
    assert.equal(parsed.turns.length, 125)

    const p1 = paginateSessionTurns(parsed.turns, 1)
    assert.equal(p1.page, 1)
    assert.equal(p1.totalPages, 3)
    assert.equal(p1.items.length, 50)
    assert.equal(p1.startIndex, 0)
    assert.equal(p1.endIndex, 50)

    const p3 = paginateSessionTurns(parsed.turns, 3)
    assert.equal(p3.page, 3)
    assert.equal(p3.items.length, 25)
    assert.equal(p3.startIndex, 100)
    assert.equal(p3.endIndex, 125)

    const kwMatches = filterSessionTurns(parsed.turns, 'ARCH_DECISION_TRACE', 'all')
    assert.equal(kwMatches.length, 1)
    assert.equal(kwMatches[0]!.index, 78)
  })

  it('splits Zone B [art:...] citations accurately for clickable Right-Pane doc chips', () => {
    const md = '架构定稿见 [art:arch_v3] 与测试报告 [art:qa_01]，其余无引用。'
    assert.deepEqual(extractArtCitations(md), ['art:arch_v3', 'art:qa_01'])
    const segs = splitArtCitationSegments(md)
    assert.deepEqual(
      segs.filter((s) => s.kind === 'art').map((s) => (s.kind === 'art' ? s.artifactId : '')),
      ['art:arch_v3', 'art:qa_01'],
    )
  })
})

describe('SSR smoke render & strict CSP / zero-jargon / hygiene guardrails', () => {
  let server: ViteDevServer
  let treeMod: Record<string, any>
  let docsMod: Record<string, any>
  let briefMod: Record<string, any>
  let wrapperMod: Record<string, any>

  before(async () => {
    server = await createServer({
      root: webRoot,
      configFile: false,
      appType: 'custom',
      logLevel: 'silent',
      optimizeDeps: { noDiscovery: true },
      server: { middlewareMode: true, hmr: false, watch: null },
    })
    treeMod = await server.ssrLoadModule('/src/views/kb/KbEntityTree.tsx')
    docsMod = await server.ssrLoadModule('/src/views/kb/KbDocsListTab.tsx')
    briefMod = await server.ssrLoadModule('/src/views/kb/KbWikiBriefTab.tsx')
    wrapperMod = await server.ssrLoadModule('/src/components/KbWorkbenchPanel.tsx')
  })

  after(async () => {
    await server?.close()
  })

  it('renders KbEntityTree, KbDocsListTab, ZoneBMarkdown, and KbWorkbenchPanel cleanly via SSR', () => {
    const ents = [
      makeEntity({ id: 'work:alpha', name: 'Alpha 平台', canonical_doc_count: 8, matter_count: 3 }),
      makeEntity({ id: 'studies/ziwei', name: '紫微研习', domain: 'study:personal', path: 'studies/ziwei.md', visibility: 'owner', canonical_doc_count: 4 }),
    ]
    const treeHtml = renderToStaticMarkup(
      React.createElement(treeMod.KbEntityTree, {
        entities: ents,
        loading: false,
        connected: true,
        inboxPending: 5,
        legacyTotalCount: 9,
        selectedTarget: { kind: 'entity', entityId: 'work:alpha' },
        freshEntityIds: new Set(['work:alpha']),
        onSelectTarget: () => {},
        onOpenSearch: () => {},
        onRefresh: () => {},
      }),
    )
    assert.ok(treeHtml.includes('data-testid="kb-entity-tree"'))
    assert.ok(treeHtml.includes('待归类收件箱'))
    assert.ok(treeHtml.includes('data-testid="kb-inbox-pending-pill"'))
    assert.ok(treeHtml.includes('Alpha 平台'))
    assert.ok(treeHtml.includes('紫微研习'))
    assert.ok(treeHtml.includes('data-testid="kb-entity-fresh-work:alpha"'))

    const docsHtml = renderToStaticMarkup(
      React.createElement(docsMod.KbDocsListTab, {
        target: { kind: 'entity', entityId: 'work:alpha' },
        entities: ents,
        docs: [
          makeDoc({
            id: 'art:1',
            title: 'Alpha 知识库总体架构规范与实施细则 v21',
            version_label: 'v21',
            version_count: 6,
          }),
        ],
        counts: { canonical: 1, draft: 2, superseded: 5, legacy: 3, inbox_pending: 0 },
        total: 1,
        loading: false,
        loadingMore: false,
        hasMore: false,
        error: null,
        filters: DEFAULT_KB_DOC_FILTERS,
        selectedDocId: 'art:1',
        freshDocIds: new Set(),
        onChangeFilters: () => {},
        onSelectDoc: () => {},
        onLoadMore: () => {},
        onMutated: () => {},
      }),
    )
    assert.ok(docsHtml.includes('data-testid="kb-docs-list-tab"'))
    assert.ok(docsHtml.includes('定稿与决策'))
    assert.ok(docsHtml.includes('方案与汇报'))
    assert.ok(docsHtml.includes('过程草稿与素材'))
    assert.ok(docsHtml.includes('v21 · 共 6 版'))
    assert.ok(docsHtml.includes('原件已存档'))
    assert.ok(docsHtml.includes('显示草稿'))
    assert.ok(docsHtml.includes('含 Legacy 归档'))
    // Wave 4 UI Polish: 8 semantic doc_class chips wrap cleanly in tidy rows (no horizontal clipping)
    const chipsMatch = docsHtml.match(/<div[^>]*data-testid="kb-doc-class-chips"[^>]*>/)?.[0] ?? ''
    assert.ok(chipsMatch.includes('flex-wrap'), 'doc_class filter chips must wrap cleanly instead of clipping horizontally')
    assert.equal(chipsMatch.includes('overflow-x-auto'), false, 'doc_class filter chips must not horizontally clip categories')
    // Wave 4 UI Polish: document title renders with 2-line clamp on its own row without premature truncation
    assert.ok(docsHtml.includes('data-testid="kb-doc-title-art:1"'))
    const titleSpan = docsHtml.match(/<span[^>]*data-testid="kb-doc-title-art:1"[^>]*>/)?.[0] ?? ''
    assert.ok(titleSpan.includes('line-clamp-2'), 'document title must use line-clamp-2 so full titles stay readable')

    const zoneBHtml = renderToStaticMarkup(
      React.createElement(briefMod.ZoneBMarkdown, {
        markdown: '## 当前状态\n核心架构结论见 [art:arch_v3]，无额外冲突。',
        docTitleById: new Map([['art:arch_v3', 'Alpha 核心架构定稿']]),
        onOpenDoc: () => {},
      }),
    )
    assert.ok(zoneBHtml.includes('data-testid="wiki-art-chip-art:arch_v3"'))
    assert.ok(zoneBHtml.includes('Alpha 核心架构定稿'))
    assert.ok(zoneBHtml.includes('当前状态'))

    const panelHtml = renderToStaticMarkup(React.createElement(wrapperMod.KbWorkbenchPanel))
    assert.ok(panelHtml.includes('data-testid="reflect-kb-panel"'))
  })

  it('enforces strict CSP sandbox, blob URL revoke, zero raw HTML/<a>/hex/URLs, and zero engineering jargon', () => {
    const kbFiles = [
      'src/components/KbWorkbenchPanel.tsx',
      'src/views/KbView.tsx',
      'src/views/kb/kb-helpers.ts',
      'src/views/kb/KbWorkbench.tsx',
      'src/views/kb/KbEntityTree.tsx',
      'src/views/kb/KbWikiBriefTab.tsx',
      'src/views/kb/KbDocsListTab.tsx',
      'src/views/kb/KbOriginalViewer.tsx',
      'src/views/kb/KbSearchModal.tsx',
    ] as const

    for (const rel of kbFiles) {
      const src = readWeb(rel)
      assert.equal(src.includes(BANNED_HONORIFIC), false, `${rel} must not contain banned honorific`)
      assert.equal(/dangerouslySetInnerHTML|\.innerHTML\b/.test(src), false, `${rel} must not inject raw HTML`)
      assert.equal(/<a[\s>]/.test(src), false, `${rel} must not render raw <a> links`)
      assert.equal(/https?:\/\//i.test(src), false, `${rel} must not embed remote http(s) URLs`)
      assert.equal(/\bwindow\.(?:confirm|alert|prompt)\b/.test(src), false, `${rel} must not call window dialogs`)
      assert.equal(
        /(?:bg-\[#|text-\[#|border-\[#|fill=["']#|stroke=["']#|color:\s*#|background(?:-color)?:\s*#)/i.test(src),
        false,
        `${rel} must use UnTread CSS tokens (no hardcoded hex colors)`,
      )
      // Never set allow-same-origin on any iframe sandbox attribute
      assert.equal(
        /sandbox\s*=\s*["'][^"']*allow-same-origin/i.test(src),
        false,
        `${rel} must never set iframe allow-same-origin`,
      )
      // Zero legacy engineering jargon in UI labels
      for (const jargon of ['5 原语引擎', '§读5.1', 'kb_claims', 'Claims 主张']) {
        assert.equal(src.includes(jargon), false, `${rel} must not expose engineering jargon: ${jargon}`)
      }
    }

    // Specific security & concurrency-safety invariants in KbOriginalViewer.tsx
    const viewerSrc = readWeb('src/views/kb/KbOriginalViewer.tsx')
    assert.ok(viewerSrc.includes('sandbox={KB_BROWSER_HTML_SANDBOX}'), 'Browser HTML preview must enforce sandbox=""')
    assert.ok(viewerSrc.includes('srcDoc={strictBrowserHtml}'), 'Browser HTML preview must render strictBrowserHtml')
    assert.ok(viewerSrc.includes('withStrictMetaCsp(origText)'), 'Browser HTML preview must inject strict meta CSP')
    assert.ok(viewerSrc.includes('bridge?.artifact?.stageSite'), 'Desktop HTML preview must use ut-artifact:// bridge')
    assert.ok(
      viewerSrc.includes("res.contentEncoding === 'gzip' ? new TextEncoder().encode(decodedText) : res.bytes"),
      'Desktop HTML staging must pass decompressed UTF-8 bytes when vault payload is gzipped',
    )
    assert.ok(viewerSrc.includes('allowNetwork: false'), 'Desktop HTML staging must default offline per document')
    assert.ok(viewerSrc.includes('setHtmlAllowNetwork(false)'), 'Switching docs/versions must reset htmlAllowNetwork')
    assert.ok(viewerSrc.includes('sessionAbortRef'), 'Raw session expansion must abort on doc switch/unmount')
    assert.ok(viewerSrc.includes('detailReqSeqRef'), 'Document detail loader must guard against stale responses')
    assert.ok(viewerSrc.includes('URL.createObjectURL('), 'PDF preview must render from memory Blob URL')
    assert.ok(viewerSrc.includes('URL.revokeObjectURL('), 'PDF preview MUST revoke Blob URL on unmount/change')
    assert.ok(viewerSrc.includes('展开完整原始对话'), 'AI session viewer must provide full raw conversation expansion')
    assert.ok(viewerSrc.includes('decompress: false'), 'AI session viewer must pull compressed .jsonl.gz with decompress=0')

    // Specific security & concurrency-safety invariants in KbWorkbench.tsx & KbWikiBriefTab.tsx
    const wbSrc = readWeb('src/views/kb/KbWorkbench.tsx')
    assert.ok(wbSrc.includes("useList(store, 'kb_doc')"), 'KbWorkbench must subscribe to live kb_doc store events')
    assert.ok(wbSrc.includes("useList(store, 'wiki_entity')"), 'KbWorkbench must subscribe to live wiki_entity store events')
    assert.ok(wbSrc.includes('docsReqSeqRef'), 'KbWorkbench loadDocs must guard against out-of-order responses')
    assert.ok(wbSrc.includes('seenEntityTs'), 'KbWorkbench must persist per-entity seen watermark so clicking clears fresh dot')
    assert.ok(wbSrc.includes('defaultSize="220px"'), 'KbWorkbench left entity rail should default to compact 220px')
    assert.ok(wbSrc.includes('minSize="380px"'), 'KbWorkbench center doc list should keep generous >=380px breathing room')
    assert.ok(wbSrc.includes('defaultSize="47%"'), 'KbWorkbench right original viewer should stay spacious (~47%)')

    // Wave 4 Office PDF preview toggle & top-level ⌘5 知识 navigation guardrails
    assert.ok(viewerSrc.includes('data-testid="kb-viewer-mode-office-pdf"'), 'Office viewer must render 原版排版 (PDF) tab toggle')
    assert.ok(viewerSrc.includes('原版排版 (PDF)'), 'Office viewer must label PDF preview toggle cleanly')
    assert.ok(viewerSrc.includes('data-testid="kb-office-pdf-iframe"'), 'Office PDF preview must render memory blob iframe')
    assert.ok(viewerSrc.includes('data-testid="kb-office-pdf-notice"'), 'Office PDF fallback must render calm inline notice')
    assert.ok(viewerSrc.includes('createOfficePdfPreviewController'), 'Office PDF preview must use AbortController + seq + revokeObjectURL controller')
    assert.ok(viewerSrc.includes('OFFICE_PREVIEW_UNAVAILABLE_NOTICE'), 'Office PDF fallback must use calm Chinese notice constant')

    const appSrc = readWeb('src/App.tsx')
    const shellSrc = readWeb('src/shell/WorkbenchShell.tsx')
    const sidebarSrc = readWeb('src/shell/workbench/WorkbenchSidebar.tsx')
    const reflectSrc = readWeb('src/views/ReflectView.tsx')
    assert.ok(appSrc.includes("activeTab === 'kb'"), 'App.tsx must mount top-level KbView for activeTab === kb')
    assert.ok(shellSrc.includes('resolveWorkbenchNavShortcut('), 'WorkbenchShell must route ⌘1–⌘5 via focus-safe shortcut helper')
    assert.ok(shellSrc.includes('shouldAutoCollapseSidebarForKb('), 'WorkbenchShell must auto-collapse outer sidebar for 知识 view on <=1500px')
    assert.ok(sidebarSrc.includes("{ id: 'kb', label: '知识', icon: 'book', shortcut: '⌘5' }"), 'WorkbenchSidebar must expose 知识 (⌘5) nav item')
    assert.ok(reflectSrc.includes('data-testid="reflect-tab-kb"'), 'ReflectView must preserve 知识工作台 sub-tab seamlessly')
    assert.ok(reflectSrc.includes('<KbWorkbenchPanel'), 'ReflectView must keep rendering KbWorkbenchPanel')

    const wikiSrc = readWeb('src/views/kb/KbWikiBriefTab.tsx')
    assert.ok(wikiSrc.includes("'/api/v1/wiki/curate'"))
    assert.ok(wikiSrc.includes("'/api/v1/wiki/compile'"))
    assert.ok(wikiSrc.includes('w5.rollbackMemory('))
    assert.ok(wikiSrc.includes('briefReqSeqRef'), 'KbWikiBriefTab loadEntityBrief must guard against cross-entity races')
  })
})

describe('Wave 4 UI Polish: ⌘5 知识 navigation shortcut & Office PDF preview toggle lifecycle', () => {
  it('routes ⌘5 / Ctrl+5 to kb without stealing input focus inside editable fields or conflicting with Shift/Alt/IME', () => {
    assert.equal(resolveWorkbenchNavShortcut({ key: '1', metaKey: true }), 'chat')
    assert.equal(resolveWorkbenchNavShortcut({ key: '2', metaKey: true }), 'work')
    assert.equal(resolveWorkbenchNavShortcut({ key: '3', metaKey: true }), 'reflect')
    assert.equal(resolveWorkbenchNavShortcut({ key: '4', metaKey: true }), 'self')
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true }), 'kb')
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', ctrlKey: true }), 'kb')

    // Never fire without Cmd/Ctrl, or with Shift/Alt (e.g. macOS ⌘⇧5 screenshot), or during IME / defaultPrevented
    assert.equal(resolveWorkbenchNavShortcut({ key: '5' }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, shiftKey: true }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, altKey: true }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, isComposing: true }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, keyCode: 229 }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, defaultPrevented: true }), null)

    // Never steal keyboard focus when target or activeElement is an editable control
    const inputEl = { tagName: 'INPUT', isContentEditable: false }
    const textareaEl = { tagName: 'TEXTAREA', isContentEditable: false }
    const selectEl = { tagName: 'SELECT', isContentEditable: false }
    const editableDiv = { tagName: 'DIV', isContentEditable: true }
    const editableAttrDiv = { tagName: 'DIV', getAttribute: (n: string) => (n === 'contenteditable' ? 'true' : null) }
    const nestedInEditable = { tagName: 'SPAN', closest: () => ({ tagName: 'DIV' }) }
    const regularBtn = { tagName: 'BUTTON', isContentEditable: false }

    assert.equal(isEditableEventTarget(inputEl), true)
    assert.equal(isEditableEventTarget(textareaEl), true)
    assert.equal(isEditableEventTarget(selectEl), true)
    assert.equal(isEditableEventTarget(editableDiv), true)
    assert.equal(isEditableEventTarget(editableAttrDiv), true)
    assert.equal(isEditableEventTarget(nestedInEditable), true)
    assert.equal(isEditableEventTarget(regularBtn), false)

    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, target: inputEl }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', ctrlKey: true, target: textareaEl }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, target: selectEl }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, target: editableDiv }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, target: nestedInEditable }), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, target: regularBtn }, textareaEl), null)
    assert.equal(resolveWorkbenchNavShortcut({ key: '5', metaKey: true, target: regularBtn }, regularBtn), 'kb')

    // Outer sidebar auto-collapse threshold for full-width 知识 view
    assert.equal(KB_AUTO_COLLAPSE_SIDEBAR_MAX_WIDTH, 1500)
    assert.equal(shouldAutoCollapseSidebarForKb({ activeTab: 'kb', viewportWidth: 1280 }), true)
    assert.equal(shouldAutoCollapseSidebarForKb({ activeTab: 'kb', viewportWidth: 1500 }), true)
    assert.equal(shouldAutoCollapseSidebarForKb({ activeTab: 'kb', viewportWidth: 1501 }), false)
    assert.equal(shouldAutoCollapseSidebarForKb({ activeTab: 'kb', viewportWidth: 1920 }), false)
    assert.equal(shouldAutoCollapseSidebarForKb({ activeTab: 'chat', viewportWidth: 1280 }), false)
    assert.equal(shouldAutoCollapseSidebarForKb({ activeTab: 'reflect', viewportWidth: 1280 }), false)
  })

  it('passes exact preview=pdf query params across chunks, caches per doc/sha, and revokes blob URLs on reset', async () => {
    const pdfBytes = Buffer.from('%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n', 'utf8')
    const splitAt = 16
    const chunks = [pdfBytes.subarray(0, splitAt), pdfBytes.subarray(splitAt)]
    const queries: Record<string, string>[] = []
    const timeouts: (number | undefined)[] = []
    const sha = 'b'.repeat(64)

    const fakeReq = async (
      _m: 'GET',
      reqPath: string,
      opts?: { query?: Record<string, string>; timeoutMs?: number },
    ) => {
      assert.equal(reqPath, '/api/v1/kb/original')
      const q = opts?.query ?? {}
      queries.push(q)
      timeouts.push(opts?.timeoutMs)
      const off = Number(q.offset ?? 0)
      const part = off === 0 ? chunks[0]! : chunks[1]!
      const next = off === 0 ? chunks[0]!.length : null
      return {
        status: 200,
        body: {
          data_b64: part.toString('base64'),
          total: pdfBytes.length,
          next_offset: next,
          mime: 'application/pdf',
          filename: 'q4-roadmap.pptx.pdf',
          content_encoding: 'identity',
          sha256: sha,
          lifecycle_status: 'canonical',
          etag: '"pdf-etag-1"',
        },
      }
    }

    const createdUrls: string[] = []
    const revokedUrls: string[] = []
    const ctrl = createOfficePdfPreviewController({
      request: fakeReq,
      createObjectURL: (blob) => {
        assert.equal(blob.type, 'application/pdf')
        assert.equal(blob.size, pdfBytes.length)
        const u = `blob:office-preview-${createdUrls.length + 1}`
        createdUrls.push(u)
        return u
      },
      revokeObjectURL: (u) => revokedUrls.push(u),
    })

    const progress: number[] = []
    const first = await ctrl.load({
      artifactId: 'art:deck:q4',
      sha,
      onProgress: (loaded) => progress.push(loaded),
    })
    assert.equal(first.outcome, 'ready')
    if (first.outcome === 'ready') {
      assert.equal(first.cached, false)
      assert.equal(first.blobUrl, 'blob:office-preview-1')
    }
    assert.equal(queries.length, 2)
    assert.equal(queries[0]!.artifact_id, 'art:deck:q4')
    assert.equal(queries[0]!.sha, sha)
    assert.equal(queries[0]!.preview, 'pdf')
    assert.equal(queries[0]!.offset, '0')
    assert.ok(Number(queries[0]!.len) > 0)
    assert.equal(queries[1]!.preview, 'pdf')
    assert.equal(queries[1]!.offset, String(splitAt))
    assert.ok(OFFICE_PREVIEW_RPC_TIMEOUT_MS >= 45_000, 'preview=pdf RPC timeout must be >= 45s for cold soffice conversion')
    assert.equal(timeouts[0], OFFICE_PREVIEW_RPC_TIMEOUT_MS)
    assert.equal(timeouts[1], OFFICE_PREVIEW_RPC_TIMEOUT_MS)
    assert.deepEqual(progress, [splitAt, pdfBytes.length])

    // Toggling back and forth on the same doc + sha reuses the cached blob URL without re-requesting
    const second = await ctrl.load({ artifactId: 'art:deck:q4', sha })
    assert.equal(second.outcome, 'ready')
    if (second.outcome === 'ready') {
      assert.equal(second.cached, true)
      assert.equal(second.blobUrl, 'blob:office-preview-1')
    }
    assert.equal(queries.length, 2, 'cached preview toggle must not fire duplicate network requests')

    // Reset (doc/version switch or unmount) MUST revoke the allocated blob URL cleanly
    ctrl.reset()
    assert.equal(ctrl.getBlobUrl(), null)
    assert.deepEqual(revokedUrls, createdUrls)
  })

  it('falls back calmly to structured text on 503 preview_unavailable and 413 without crashing or leaking blobs', async () => {
    const createdUrls: string[] = []
    const revokedUrls: string[] = []

    const ctrl503 = createOfficePdfPreviewController({
      request: async () => ({
        status: 503,
        body: { code: 'preview_unavailable', error: 'soffice binary not installed on node' },
      }),
      createObjectURL: () => {
        createdUrls.push('should-not-create')
        return 'blob:never'
      },
      revokeObjectURL: (u) => revokedUrls.push(u),
    })

    const r503 = await ctrl503.load({ artifactId: 'art:docx:1', sha: 'c'.repeat(64) })
    assert.equal(r503.outcome, 'fallback')
    if (r503.outcome === 'fallback') {
      assert.equal(r503.status, 503)
      assert.equal(r503.code, 'preview_unavailable')
      assert.equal(r503.notice, OFFICE_PREVIEW_UNAVAILABLE_NOTICE)
      assert.equal(r503.notice.includes('{'), false, 'fallback notice must never expose raw JSON')
    }
    assert.equal(createdUrls.length, 0)

    const ctrl413 = createOfficePdfPreviewController({
      request: async () => ({
        status: 413,
        body: { code: 'preview_source_too_large', error: 'exceeds 50 MiB limit' },
      }),
      createObjectURL: () => {
        createdUrls.push('should-not-create')
        return 'blob:never'
      },
      revokeObjectURL: (u) => revokedUrls.push(u),
    })

    const r413 = await ctrl413.load({ artifactId: 'art:pptx:huge', sha: 'd'.repeat(64) })
    assert.equal(r413.outcome, 'fallback')
    if (r413.outcome === 'fallback') {
      assert.equal(r413.status, 413)
      assert.equal(r413.code, 'preview_source_too_large')
      assert.equal(r413.notice, OFFICE_PREVIEW_UNAVAILABLE_NOTICE)
    }
    assert.equal(createdUrls.length, 0)
    assert.equal(revokedUrls.length, 0)
  })

  it('rejects un-upgraded Hub 200 raw Office bytes, non-PDF magic, non-identity encoding, and truncated PDFs > maxBytes with 0 blob leaks', async () => {
    assert.equal(hasPdfMagicBytes(Buffer.from('%PDF-1.7\n')), true)
    assert.equal(hasPdfMagicBytes(Buffer.from('PK\x03\x04\x14\x00')), false)
    assert.equal(hasPdfMagicBytes(Buffer.from('%PDF')), false)

    const createdUrls: string[] = []
    const noCreate = () => {
      createdUrls.push('leaked')
      return 'blob:never'
    }

    // (a) Un-upgraded legacy Hub strips unknown `preview=pdf` and returns HTTP 200 with raw .pptx ZIP bytes across multiple chunks
    let legacyCalls = 0
    const zipChunk0 = Buffer.from([0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x06, 0x00])
    const ctrlLegacyHub = createOfficePdfPreviewController({
      request: async () => {
        legacyCalls += 1
        return {
          status: 200,
          body: {
            data_b64: zipChunk0.toString('base64'),
            total: 20 * 1024 * 1024,
            next_offset: zipChunk0.length,
            mime: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
            filename: 'deck.pptx',
            content_encoding: 'identity',
            sha256: '1'.repeat(64),
            lifecycle_status: 'canonical',
            etag: '"legacy-1"',
          },
        }
      },
      createObjectURL: noCreate,
      revokeObjectURL: () => {},
    })
    const rLegacy = await ctrlLegacyHub.load({ artifactId: 'art:pptx:legacy-hub', sha: '1'.repeat(64) })
    assert.equal(legacyCalls, 1, 'must fail fast on chunk 0 without pulling remaining chunks of raw Office file')
    assert.equal(rLegacy.outcome, 'fallback')
    if (rLegacy.outcome === 'fallback') {
      assert.equal(rLegacy.status, 503)
      assert.equal(rLegacy.code, 'preview_unavailable')
      assert.equal(rLegacy.notice, OFFICE_PREVIEW_UNAVAILABLE_NOTICE)
    }

    // (b) Lying mime=application/pdf with non-%PDF- magic bytes fails fast on chunk 0
    let badMagicCalls = 0
    const ctrlBadMagic = createOfficePdfPreviewController({
      request: async () => {
        badMagicCalls += 1
        return {
          status: 200,
          body: {
            data_b64: zipChunk0.toString('base64'),
            total: 1024,
            next_offset: zipChunk0.length,
            mime: 'application/pdf',
            filename: 'spoof.pdf',
            content_encoding: 'identity',
            sha256: '2'.repeat(64),
            lifecycle_status: 'canonical',
            etag: '"bad-magic"',
          },
        }
      },
      createObjectURL: noCreate,
      revokeObjectURL: () => {},
    })
    const rBadMagic = await ctrlBadMagic.load({ artifactId: 'art:pptx:bad-magic', sha: '2'.repeat(64) })
    assert.equal(badMagicCalls, 1)
    assert.equal(rBadMagic.outcome, 'fallback')
    if (rBadMagic.outcome === 'fallback') {
      assert.equal(rBadMagic.status, 503)
      assert.equal(rBadMagic.code, 'preview_unavailable')
    }

    // (c) Unexpected content_encoding !== 'identity' fails fast on chunk 0
    let gzipCalls = 0
    const ctrlGzip = createOfficePdfPreviewController({
      request: async () => {
        gzipCalls += 1
        return {
          status: 200,
          body: {
            data_b64: Buffer.from('%PDF-1.7\n').toString('base64'),
            total: 1024,
            next_offset: null,
            mime: 'application/pdf',
            filename: 'gz.pdf',
            content_encoding: 'gzip',
            sha256: '3'.repeat(64),
            lifecycle_status: 'canonical',
            etag: '"gz-pdf"',
          },
        }
      },
      createObjectURL: noCreate,
      revokeObjectURL: () => {},
    })
    const rGzip = await ctrlGzip.load({ artifactId: 'art:pptx:gz', sha: '3'.repeat(64) })
    assert.equal(gzipCalls, 1)
    assert.equal(rGzip.outcome, 'fallback')
    if (rGzip.outcome === 'fallback') {
      assert.equal(rGzip.status, 503)
      assert.equal(rGzip.code, 'preview_unavailable')
    }

    // (d) Oversized PDF with total > maxBytes fails fast on chunk 0 without downloading full payload
    let oversizedTotalCalls = 0
    const pdfChunk = Buffer.from('%PDF-1.7\n1234567890')
    const ctrlOversizedTotal = createOfficePdfPreviewController({
      request: async () => {
        oversizedTotalCalls += 1
        return {
          status: 200,
          body: {
            data_b64: pdfChunk.toString('base64'),
            total: 60 * 1024 * 1024,
            next_offset: pdfChunk.length,
            mime: 'application/pdf',
            filename: 'huge.pdf',
            content_encoding: 'identity',
            sha256: '4'.repeat(64),
            lifecycle_status: 'canonical',
            etag: '"huge-pdf"',
          },
        }
      },
      createObjectURL: noCreate,
      revokeObjectURL: () => {},
    })
    const rOversizedTotal = await ctrlOversizedTotal.load({
      artifactId: 'art:pptx:huge-total',
      sha: '4'.repeat(64),
      maxBytes: 1024,
    })
    assert.equal(oversizedTotalCalls, 1, 'chunk.total > maxBytes must fail fast on chunk 0')
    assert.equal(rOversizedTotal.outcome, 'fallback')
    if (rOversizedTotal.outcome === 'fallback') {
      assert.equal(rOversizedTotal.status, 503)
      assert.equal(rOversizedTotal.code, 'preview_unavailable')
    }

    // (e) Stream with unknown total (null) that gets truncated at maxBytes is rejected before createObjectURL
    const ctrlTruncated = createOfficePdfPreviewController({
      request: async (_m, _p, opts) => {
        const off = Number(opts?.query?.offset ?? 0)
        const part = off === 0 ? Buffer.from('%PDF-1.7\n1234567') : Buffer.from('0123456789abcdef')
        return {
          status: 200,
          body: {
            data_b64: part.toString('base64'),
            total: null,
            next_offset: off + part.length,
            mime: 'application/pdf',
            filename: 'streamed.pdf',
            content_encoding: 'identity',
            sha256: '5'.repeat(64),
            lifecycle_status: 'canonical',
            etag: '"trunc-pdf"',
          },
        }
      },
      createObjectURL: noCreate,
      revokeObjectURL: () => {},
    })
    const rTruncated = await ctrlTruncated.load({
      artifactId: 'art:pptx:trunc',
      sha: '5'.repeat(64),
      maxBytes: 24,
    })
    assert.equal(rTruncated.outcome, 'fallback')
    if (rTruncated.outcome === 'fallback') {
      assert.equal(rTruncated.status, 503)
      assert.equal(rTruncated.code, 'preview_unavailable')
      assert.equal(rTruncated.notice, OFFICE_PREVIEW_UNAVAILABLE_NOTICE)
    }

    assert.equal(createdUrls.length, 0, 'invalid or truncated PDF previews must allocate zero Blob URLs')
  })

  it('aborts in-flight PDF preview on doc switch and drops late stale responses with zero cross-doc contamination or blob leaks', async () => {
    const createdUrls: string[] = []
    const revokedUrls: string[] = []
    let resolveDocA!: (res: { status: number; body: unknown }) => void
    const docAPromise = new Promise<{ status: number; body: unknown }>((resolve) => {
      resolveDocA = resolve
    })

    const docBPdf = Buffer.from('%PDF-1.7\nDocB\n%%EOF\n', 'utf8')
    const ctrl = createOfficePdfPreviewController({
      request: async (_m, _p, opts) => {
        const id = opts?.query?.artifact_id
        if (id === 'art:pptx:A') return docAPromise
        return {
          status: 200,
          body: {
            data_b64: docBPdf.toString('base64'),
            total: docBPdf.length,
            next_offset: null,
            mime: 'application/pdf',
            filename: 'doc-b.docx.pdf',
            content_encoding: 'identity',
            sha256: 'e'.repeat(64),
            lifecycle_status: 'canonical',
            etag: '"etag-b"',
          },
        }
      },
      createObjectURL: () => {
        const u = `blob:doc-${createdUrls.length + 1}`
        createdUrls.push(u)
        return u
      },
      revokeObjectURL: (u) => revokedUrls.push(u),
    })

    // Start pulling Doc A's PDF preview
    const loadA = ctrl.load({ artifactId: 'art:pptx:A', sha: 'a'.repeat(64) })
    const signalA = ctrl.getInFlightSignal()
    const seqA = ctrl.getSeq()
    assert.ok(signalA !== null)
    assert.equal(signalA.aborted, false)

    // User switches to Doc B mid-render -> resets & aborts Doc A immediately
    ctrl.reset()
    assert.equal(signalA.aborted, true, 'switching docs mid-render MUST abort Doc A AbortController')
    assert.ok(ctrl.getSeq() > seqA, 'monotonic seq MUST advance on doc switch')

    // User opens Doc B's PDF preview and it resolves cleanly
    const resB = await ctrl.load({ artifactId: 'art:docx:B', sha: 'e'.repeat(64) })
    assert.equal(resB.outcome, 'ready')
    if (resB.outcome === 'ready') {
      assert.equal(resB.blobUrl, 'blob:doc-1')
    }

    // Now Doc A's stale response arrives late — MUST be ignored without touching Doc B or allocating a blob!
    const docAPdf = Buffer.from('%PDF-1.7\nDocA-STALE\n%%EOF\n', 'utf8')
    resolveDocA({
      status: 200,
      body: {
        data_b64: docAPdf.toString('base64'),
        total: docAPdf.length,
        next_offset: null,
        mime: 'application/pdf',
        filename: 'doc-a.pptx.pdf',
        content_encoding: 'identity',
        sha256: 'a'.repeat(64),
        lifecycle_status: 'canonical',
        etag: '"etag-a"',
      },
    })

    const resA = await loadA
    assert.equal(resA.outcome, 'aborted')
    assert.equal(ctrl.getBlobUrl(), 'blob:doc-1', 'late stale Doc A response must never overwrite Doc B')
    assert.equal(createdUrls.length, 1, 'late stale Doc A response must never allocate a leaked blob URL')

    // Final unmount cleanup revokes Doc B's blob URL cleanly
    ctrl.reset()
    assert.deepEqual(revokedUrls, createdUrls)
  })
})
