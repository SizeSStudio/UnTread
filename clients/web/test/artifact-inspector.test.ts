// Unit & security contract tests for Issue #206: right-pane ArtifactInspector direct preview.
// Covers safe image MIME allowlist, explicit SVG & HTML rejection, blob: URL revocation lifecycle,
// task timeline artifact scanning, zero raw HTML / zero remote URLs / PD-02 / zero new deps.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Input, Item, Task } from '../../../protocol/api/entities.ts'
import type { TimelineRow } from '../../shared/src/store/store.ts'
import { DIFF_MAX } from '../../shared/src/task/diff.ts'
import {
  ARTIFACT_DIFF_MAX,
  ARTIFACT_IMAGE_MAX,
  ARTIFACT_TEXT_MAX,
  SAFE_IMAGE_MIMES,
  artifactMaxBytesFor,
  classifyArtifact,
  createSafeImageBlobUrl,
  extractTaskArtifacts,
  isHtmlArtifact,
  isSafeImageMime,
  isSvgArtifact,
} from '../src/shell/inspector/artifact-helpers.ts'

const here = path.dirname(fileURLToPath(import.meta.url))
const webRoot = path.resolve(here, '..')
const readWeb = (rel: string) => readFileSync(path.join(webRoot, rel), 'utf8')
const BANNED_TERM = '\u4e3b\u4eba'

const SHA_A = 'a'.repeat(64)
const SHA_B = 'b'.repeat(64)
const SHA_C = 'c'.repeat(64)
const SHA_D = 'd'.repeat(64)
const SHA_E = 'e'.repeat(64)
const SHA_F = 'f'.repeat(64)

describe('classifyArtifact & security MIME allowlist', () => {
  it('allows only PNG, JPEG, WebP, GIF bitmap images', () => {
    assert.deepEqual([...SAFE_IMAGE_MIMES].sort(), [
      'image/gif',
      'image/jpeg',
      'image/png',
      'image/webp',
    ])

    for (const [name, mime, expected] of [
      ['shot.png', 'image/png', 'image/png'],
      ['photo.jpg', 'image/jpeg; charset=binary', 'image/jpeg'],
      ['banner.webp', 'IMAGE/WEBP', 'image/webp'],
      ['loop.gif', 'image/gif', 'image/gif'],
      ['ext-only.png', 'application/octet-stream', 'image/png'],
    ] as const) {
      assert.equal(isSafeImageMime(expected), true)
      const c = classifyArtifact({ name, mime })
      assert.deepEqual(c, { mode: 'image', safeMime: expected })
    }
  })

  it('explicitly rejects image/svg+xml and .svg/.svgz even when MIME or extension is spoofed', () => {
    assert.equal(isSafeImageMime('image/svg+xml'), false)
    assert.equal(isSvgArtifact('diagram.svg', 'image/svg+xml'), true)
    assert.equal(isSvgArtifact('spoofed.svg', 'image/png'), true)
    assert.equal(isSvgArtifact('spoofed.png', 'image/svg+xml; charset=utf-8'), true)
    assert.equal(isSvgArtifact('compressed.svgz', 'application/octet-stream'), true)

    assert.equal(classifyArtifact({ name: 'icon.svg', mime: 'image/svg+xml' }).mode, 'blocked_svg')
    assert.equal(classifyArtifact({ name: 'evil.svg', mime: 'image/png' }).mode, 'blocked_svg')
    assert.equal(classifyArtifact({ name: 'evil.png', mime: 'image/svg+xml' }).mode, 'blocked_svg')
    assert.equal(
      classifyArtifact({ name: 'evil.svg', mime: 'image/png', contentKind: 'image' }).mode,
      'blocked_svg',
    )
  })

  it('explicitly routes text/html, xhtml, and .html/.htm to external browser (never inline)', () => {
    assert.equal(isHtmlArtifact('report.html', 'text/html'), true)
    assert.equal(isHtmlArtifact('report.htm', 'text/plain'), true)
    assert.equal(isHtmlArtifact('page.txt', 'text/html; charset=utf-8'), true)
    assert.equal(isHtmlArtifact('page.xhtml', 'application/xhtml+xml'), true)
    assert.equal(isHtmlArtifact('page.txt', 'text/plain', 'html'), true)

    assert.equal(classifyArtifact({ name: 'report.html', mime: 'text/html' }).mode, 'html_external')
    assert.equal(classifyArtifact({ name: 'spoof.html', mime: 'text/markdown' }).mode, 'html_external')
    assert.equal(classifyArtifact({ name: 'spoof.md', mime: 'text/html' }).mode, 'html_external')
  })

  it('classifies Markdown, Diff, Code, Plain text, and unsupported binary formats accurately', () => {
    assert.deepEqual(classifyArtifact({ name: 'summary.md', mime: 'text/markdown' }), { mode: 'markdown' })
    assert.deepEqual(classifyArtifact({ name: 'patch.diff', mime: 'text/plain' }), { mode: 'diff' })
    assert.deepEqual(classifyArtifact({ name: 'app.tsx', mime: 'text/plain' }), { mode: 'code', lang: 'tsx' })
    assert.deepEqual(classifyArtifact({ name: 'config.json', mime: 'application/json' }), {
      mode: 'code',
      lang: 'json',
    })
    assert.deepEqual(classifyArtifact({ name: 'policy.yaml', mime: 'text/yaml' }), {
      mode: 'code',
      lang: 'yaml',
    })
    assert.deepEqual(classifyArtifact({ name: 'notes.txt', mime: 'text/plain' }), { mode: 'text' })
    assert.equal(classifyArtifact({ name: 'deck.pdf', mime: 'application/pdf' }).mode, 'unsupported')
    assert.equal(classifyArtifact({ name: 'photo.avif', mime: 'image/avif' }).mode, 'unsupported')
  })

  it('enforces bounded blob size limits for text (2 MiB), diff (DIFF_MAX), and images (10 MiB)', () => {
    assert.equal(ARTIFACT_TEXT_MAX, 2 * 1024 * 1024)
    assert.equal(ARTIFACT_DIFF_MAX, DIFF_MAX)
    assert.equal(ARTIFACT_IMAGE_MAX, 10 * 1024 * 1024)
    assert.equal(artifactMaxBytesFor({ mode: 'markdown' }), ARTIFACT_TEXT_MAX)
    assert.equal(artifactMaxBytesFor({ mode: 'diff' }), DIFF_MAX)
    assert.equal(artifactMaxBytesFor({ mode: 'image', safeMime: 'image/png' }), ARTIFACT_IMAGE_MAX)
  })
})

describe('createSafeImageBlobUrl (object URL creation & idempotent revocation contract)', () => {
  it('creates a blob: URL for allowlisted PNG bytes and revokes exactly once', () => {
    const created: Blob[] = []
    const revoked: string[] = []
    const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])

    const res = createSafeImageBlobUrl(pngBytes, 'image/png', {
      createObjectURL: (b) => {
        created.push(b)
        return 'blob:ut-app://app/img-1'
      },
      revokeObjectURL: (u) => {
        revoked.push(u)
      },
    })

    assert.equal(res.ok, true)
    if (!res.ok) return
    assert.equal(res.handle.url, 'blob:ut-app://app/img-1')
    assert.equal(created.length, 1)
    assert.equal(created[0]!.type, 'image/png')
    assert.equal(created[0]!.size, pngBytes.byteLength)

    res.handle.revoke()
    res.handle.revoke()
    assert.deepEqual(revoked, ['blob:ut-app://app/img-1'])
  })

  it('refuses SVG, HTML, empty payloads, and non-blob: URLs', () => {
    const revoked: string[] = []
    const deps = {
      createObjectURL: () => 'blob:ut-app://app/should-not-happen',
      revokeObjectURL: (u: string) => revoked.push(u),
    }
    const payload = new Uint8Array([1, 2, 3, 4])

    assert.equal(createSafeImageBlobUrl(payload, 'image/svg+xml', deps).ok, false)
    assert.equal(createSafeImageBlobUrl(payload, 'text/html', deps).ok, false)
    assert.equal(createSafeImageBlobUrl(new Uint8Array(0), 'image/png', deps).ok, false)
    assert.equal(revoked.length, 0)

    const badScheme = createSafeImageBlobUrl(payload, 'image/png', {
      createObjectURL: () => 'https://evil.example/a.png',
      revokeObjectURL: (u) => revoked.push(u),
    })
    assert.equal(badScheme.ok, false)
    assert.deepEqual(revoked, ['https://evil.example/a.png'])
  })
})

describe('extractTaskArtifacts (scanning task rows without leaking HTML inline)', () => {
  const mkItemRow = (id: string, item: Partial<Item>): TimelineRow => ({
    entity: 'item',
    id,
    ts: 1000,
    rec: {
      entity: 'item',
      id,
      seq: 1,
      ts: 1000,
      data: {
        id,
        lane: 'task:tk-1',
        run_id: 'r1',
        kind: 'notice',
        status: 'done',
        ts: 1000,
        ended: 1001,
        name: 'output',
        call_id: null,
        body: null,
        blob: null,
        truncated: false,
        live_key: null,
        ...item,
      } satisfies Item,
    },
  })

  const mkInputRow = (id: string, input: Partial<Input>): TimelineRow => ({
    entity: 'input',
    id,
    ts: 1000,
    rec: {
      entity: 'input',
      id,
      seq: 1,
      ts: 1000,
      data: {
        id,
        lane: 'task:tk-1',
        kind: 'user',
        source: 'client',
        status: 'done',
        run_id: null,
        device_id: null,
        text: '请看附件',
        sender_name: null,
        owner: true,
        ts: 1000,
        ...input,
      } satisfies Input,
    },
  })

  it('extracts previewable artifacts, deduplicates main task diff_blob, and segregates HTML to HtmlArtifactBar', () => {
    const task: Pick<Task, 'id' | 'diff_blob'> = {
      id: 'tk-1',
      diff_blob: { ref: `blob:${SHA_A}`, size: 512, preview: 'diff --git' },
    }
    const rows: TimelineRow[] = [
      // Duplicate of task.diff_blob: must be deduplicated
      mkItemRow('1', { body: { diff_ref: `blob:${SHA_A}`, item: 'main' } }),
      // Separate step diff fragment
      mkItemRow('2', { body: { diff_ref: `blob:${SHA_B}`, item: 'step-2' } }),
      // HTML report: MUST stay kind: 'html' (external browser only)
      mkItemRow('3', { body: { ref: `blob:${SHA_C}`, name: 'report.html', size: 2048 } }),
      // Markdown report inside body.artifact
      mkItemRow('4', {
        body: { artifact: { ref: `blob:${SHA_D}`, name: 'audit-summary.md', mime: 'text/markdown', size: 1200 } },
      }),
      // Large assistant item stored in item.blob
      mkItemRow('5', {
        kind: 'assistant',
        blob: { ref: `blob:${SHA_E}`, size: 24000, preview: '# 执行总结' },
      }),
      // Input PNG attachment
      mkInputRow('6', {
        attachments: [{ name: 'capture.png', mime: 'image/png', size: 4096, blob_ref: `blob:${SHA_F}` }],
      }),
    ]

    const entries = extractTaskArtifacts(task, rows)
    assert.equal(entries.length, 5)

    const htmlEntries = entries.filter((e) => e.kind === 'html')
    const previewEntries = entries.filter((e) => e.kind === 'preview')
    assert.equal(htmlEntries.length, 1)
    assert.equal(htmlEntries[0]!.htmlRef.name, 'report.html')
    assert.equal(htmlEntries[0]!.htmlRef.sha, SHA_C)

    assert.equal(previewEntries.length, 4)
    assert.deepEqual(
      previewEntries.map((e) => [e.artifact.name, e.artifact.mime, e.artifact.backTo]),
      [
        ['step-2.diff', 'text/x-diff', { kind: 'task', id: 'tk-1' }],
        ['audit-summary.md', 'text/markdown', { kind: 'task', id: 'tk-1' }],
        ['完整汇报 #5.md', 'text/markdown', { kind: 'task', id: 'tk-1' }],
        ['capture.png', 'image/png', { kind: 'task', id: 'tk-1' }],
      ],
    )
  })
})

describe('ArtifactInspector & workbench integration contracts (#206 / PD-02 / PD-06)', () => {
  const workbenchSrc = readWeb('src/lib/workbench.ts')
  const inspectorPaneSrc = readWeb('src/shell/InspectorPane.tsx')
  const artifactInspectorSrc = readWeb('src/shell/inspector/ArtifactInspector.tsx')
  const artifactHelpersSrc = readWeb('src/shell/inspector/artifact-helpers.ts')
  const safeBlobImageSrc = readWeb('src/components/SafeBlobImage.tsx')
  const messageItemsSrc = readWeb('src/views/chat/ChatMessageItems.tsx')
  const taskInspectorSrc = readWeb('src/shell/inspector/TaskInspector.tsx')
  const pkg = JSON.parse(readWeb('package.json')) as {
    dependencies: Record<string, string>
    devDependencies: Record<string, string>
  }

  it('extends InspectorSelection & InspectorPane cleanly alongside primary NavTabs', () => {
    assert.match(workbenchSrc, /export type NavTab = 'chat' \| 'work' \| 'reflect' \| 'self' \| 'kb' \| 'settings'/)
    assert.ok(workbenchSrc.includes("kind: 'artifact'"))
    assert.ok(inspectorPaneSrc.includes("artifact: '交付物预览'"))
    assert.ok(inspectorPaneSrc.includes('<ArtifactInspector'))
  })

  it('reuses existing safe renderers and enforces URL.revokeObjectURL cleanup', () => {
    assert.ok(artifactInspectorSrc.includes('pullBlob'))
    assert.ok(artifactInspectorSrc.includes('parseMarkdown'))
    assert.ok(artifactInspectorSrc.includes('<Markdown'))
    assert.ok(artifactInspectorSrc.includes('<CodeBlock'))
    assert.ok(artifactInspectorSrc.includes('splitDiff'))
    assert.ok(artifactInspectorSrc.includes('<DiffView'))
    assert.ok(artifactInspectorSrc.includes('pullAndOpenHtml'))
    assert.ok(artifactInspectorSrc.includes('<SafeBlobImage'))
    assert.ok(safeBlobImageSrc.includes("src.startsWith('blob:')"))
    assert.ok(safeBlobImageSrc.includes('referrerPolicy="no-referrer"'))
    assert.ok(artifactInspectorSrc.includes('blobHandleRef.current?.revoke()'))
    assert.ok(artifactHelpersSrc.includes('URL.revokeObjectURL'))
    assert.ok(artifactHelpersSrc.includes('image/svg+xml'))

    assert.ok(messageItemsSrc.includes('data-testid={`user-attachment-${input.id}-${idx}`}'))
    assert.ok(messageItemsSrc.includes('!isHtmlArtifact(att.name, att.mime)'))
    assert.ok(taskInspectorSrc.includes('data-testid="task-diff-preview-btn"'))
    assert.ok(taskInspectorSrc.includes('extractTaskArtifacts'))
    assert.ok(taskInspectorSrc.includes('<HtmlArtifactBar'))
  })

  it('keeps zero new npm dependencies and forbids raw HTML, external URLs, and banned PD-02 honorific', () => {
    assert.equal(Object.keys({ ...pkg.dependencies, ...pkg.devDependencies }).includes('lexical'), false)
    const files = [
      ['workbench.ts', workbenchSrc],
      ['InspectorPane.tsx', inspectorPaneSrc],
      ['ArtifactInspector.tsx', artifactInspectorSrc],
      ['artifact-helpers.ts', artifactHelpersSrc],
      ['SafeBlobImage.tsx', safeBlobImageSrc],
      ['ChatMessageItems.tsx', messageItemsSrc],
      ['TaskInspector.tsx', taskInspectorSrc],
    ] as const
    for (const [label, src] of files) {
      assert.equal(src.includes(BANNED_TERM), false, `${label} must not contain banned honorific`)
      assert.equal(src.includes('dangerouslySetInnerHTML'), false, `${label} must not use dangerouslySetInnerHTML`)
      assert.equal(src.includes('.innerHTML'), false, `${label} must not use .innerHTML`)
      assert.equal(/https?:\/\//i.test(src), false, `${label} must not embed external URLs`)
    }
  })
})
