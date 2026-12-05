// 看文件 (08 §触6.4): which strings are openable local files, the pull with its sha cache and its failure sentences,
// and what a 批注 message says and where it goes.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { annotationRoute, annotationText } from '../src/files/annotate.ts'
import { cacheKey, htmlBaseUrl, pullLocal, type CacheMeta, type FileCache, type Request } from '../src/files/pull.ts'
import { localFileRefOf, resolveAgainst, splitLocalPaths, toolFileRefs } from '../src/files/refs.ts'

const sha = (b: Uint8Array | string) => createHash('sha256').update(b).digest('hex')
const b64 = (b: Uint8Array) => Buffer.from(b).toString('base64')

test('localFileRefOf: absolute paths and local file URLs with a viewable extension only', () => {
  assert.deepEqual(localFileRefOf('/tmp/out/report.md'), { path: '/tmp/out/report.md', kind: 'markdown', name: 'report.md' })
  assert.equal(localFileRefOf('/tmp/page.HTML')?.kind, 'html')
  assert.equal(localFileRefOf('/tmp/a.htm')?.kind, 'html')
  assert.equal(localFileRefOf('/tmp/log.txt')?.kind, 'text')
  assert.equal(localFileRefOf('/tmp/shot.png')?.kind, 'image')
  assert.equal(localFileRefOf('file:///tmp/%E6%88%AA%E5%9B%BE.jpg')?.path, '/tmp/截图.jpg')
  assert.equal(localFileRefOf('file://localhost/tmp/a.svg')?.kind, 'image')
  assert.equal(localFileRefOf('C:\\work\\a.md')?.kind, 'markdown')
  for (const bad of ['relative/a.md', './a.md', 'https://example.com/a.md', 'file://host/a.md', 'file:///a.md?x=1', '//srv/a.md',
    '/tmp/a.json', '/tmp/secrets.env', '/api/v1/a.png', '/tmp/a\u0000.md', '/tmp/noext', '']) {
    assert.equal(localFileRefOf(bad), null, bad)
  }
})

test('resolveAgainst: relative links in a markdown file resolve against its directory', () => {
  assert.equal(resolveAgainst('/w/docs/r.md', './img/a.png')?.path, '/w/docs/img/a.png')
  assert.equal(resolveAgainst('/w/docs/r.md', 'a.png')?.path, '/w/docs/a.png')
  assert.equal(resolveAgainst('/w/docs/r.md', '../b.md')?.path, '/w/b.md')
  assert.equal(resolveAgainst('/w/docs/r.md', '../../../../x.md')?.path, '/x.md')
  assert.equal(resolveAgainst('/w/docs/r.md', 'img/%E5%9B%BE.png')?.path, '/w/docs/img/图.png')
  assert.equal(resolveAgainst('/w/docs/r.md', 'c.md#part')?.path, '/w/docs/c.md')
  assert.equal(resolveAgainst('/w/docs/r.md', '/abs/c.png')?.path, '/abs/c.png')
  assert.equal(resolveAgainst('C:\\w\\r.md', 'img\\a.png')?.path, 'C:\\w\\img\\a.png')
  for (const bad of ['https://cdn.example/a.png', 'data:image/png;base64,AA', '#top', '//cdn/a.png', 'a.json', 'mailto:a@b']) {
    assert.equal(resolveAgainst('/w/r.md', bad), null, bad)
  }
})

test('splitLocalPaths: paths in prose become tappable, the rest stays as written', () => {
  const parts = splitLocalPaths('已保存到 /tmp/out/report.html，截图在（/tmp/s.png）。另见 https://x.example/a.md 和 /tmp/a.json')
  const refs = parts.filter((p) => 'ref' in p).map((p) => p.text)
  assert.deepEqual(refs, ['/tmp/out/report.html', '/tmp/s.png'])
  assert.equal(parts.map((p) => p.text).join(''), '已保存到 /tmp/out/report.html，截图在（/tmp/s.png）。另见 https://x.example/a.md 和 /tmp/a.json')
  assert.deepEqual(splitLocalPaths('Wrote /tmp/r.md.').filter((p) => 'ref' in p).map((p) => p.text), ['/tmp/r.md'])
  assert.deepEqual(splitLocalPaths('no paths here'), [{ text: 'no paths here' }])
})

test('toolFileRefs: the file a tool call wrote, once', () => {
  assert.deepEqual(toolFileRefs({ file_path: '/tmp/a.md', content: '…' }).map((r) => r.path), ['/tmp/a.md'])
  assert.deepEqual(toolFileRefs({ path: '/tmp/s.png', output: '/tmp/s.png' }).map((r) => r.path), ['/tmp/s.png'])
  assert.deepEqual(toolFileRefs({ command: 'ls' }), [])
  assert.deepEqual(toolFileRefs(null), [])
})

function memCache() {
  const bytes = new Map<string, Uint8Array>(), index = new Map<string, CacheMeta>()
  const c: FileCache & { bytes: typeof bytes; index: typeof index } = {
    bytes, index,
    read: async (s) => bytes.get(s) ?? null,
    write: async (m, b) => { bytes.set(m.sha, b) },
    lookup: async (k) => index.get(k) ?? null,
    remember: async (k, m) => { index.set(k, m) },
  }
  return c
}

/** a fake hub for /api/v1/local-file and local-image over a byte array, counting what it was asked */
function fakeHub(content: Uint8Array, o: { mime?: string; kind?: string; image?: boolean; etag?: string } = {}) {
  const calls: Record<string, string>[] = []
  const request: Request = async (_m, path, opts) => {
    const q = opts?.query ?? {}
    calls.push({ endpoint: path, ...q })
    const offset = Number(q.offset ?? 0), len = Math.min(Number(q.len ?? 512 * 1024), 4)
    const etag = o.etag ?? 'W/"e1"'
    if (offset > 0 && q.if_match !== etag) return { status: 409, body: { error: '文件读取中途发生变化，请重试' } }
    const chunk = content.subarray(offset, offset + len)
    const end = offset + chunk.length
    const body: Record<string, unknown> = { data_b64: b64(chunk), mime: o.mime ?? 'text/markdown', total: content.length, next_offset: end < content.length ? end : null, etag }
    if (!o.image) { body.kind = o.kind ?? 'markdown'; if (offset === 0) body.sha256 = sha(content) }
    return { status: 200, body }
  }
  return { request, calls }
}

test('pullLocal file: probe, chunks with if_match, sha checked, cached; the second open is served by sha', async () => {
  const content = new TextEncoder().encode('# 标题\n\n正文')
  const hub = fakeHub(content)
  const cache = memCache()
  const src = { via: 'file' as const, path: '/tmp/r.md', task: 't3' }
  const r1 = await pullLocal(src, { request: hub.request, live: true, cache })
  assert.ok(r1.ok)
  assert.equal(r1.from, 'hub')
  assert.equal(new TextDecoder().decode(r1.bytes), '# 标题\n\n正文')
  assert.equal(r1.meta.sha, sha(content))
  assert.equal(hub.calls[0]!.len, '0')
  assert.ok(hub.calls.every((c) => c.task === 't3' && c.path === '/tmp/r.md'))
  assert.ok(hub.calls.slice(1).every((c) => c.if_match === 'W/"e1"'))
  const n = hub.calls.length
  const r2 = await pullLocal(src, { request: hub.request, live: true, cache })
  assert.ok(r2.ok)
  assert.equal(r2.from, 'cache')
  assert.equal(hub.calls.length, n + 1, 'only the probe')
  // offline: the last copy for that path, marked
  const r3 = await pullLocal(src, { request: hub.request, live: false, cache })
  assert.ok(r3.ok && r3.offline)
  const r4 = await pullLocal({ via: 'file', path: '/tmp/other.md' }, { request: hub.request, live: false, cache })
  assert.deepEqual(r4, { ok: false, error: '未连上主，这台上也没有缓存过', code: 'offline' })
})

test('pullLocal image via local-image: no sha from the hub, the etag decides whether the cached copy is current', async () => {
  const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3])
  const hub = fakeHub(png, { image: true, mime: 'image/png' })
  const cache = memCache()
  const src = { via: 'image' as const, path: '/tmp/s.png' }
  const r1 = await pullLocal(src, { request: hub.request, live: true, cache })
  assert.ok(r1.ok && r1.meta.kind === 'image' && r1.meta.sha === sha(png))
  assert.ok(hub.calls.every((c) => c.endpoint === "/api/v1/local-image"))
  const n = hub.calls.length
  assert.equal((await pullLocal(src, { request: hub.request, live: true, cache }) as { from: string }).from, 'cache')
  assert.equal(hub.calls.length, n + 1)
  const changed = fakeHub(png, { image: true, mime: 'image/png', etag: 'W/"e2"' })
  assert.equal((await pullLocal(src, { request: changed.request, live: true, cache }) as { from: string }).from, 'hub')
})

test('pullLocal: each refusal is a sentence for the screen', async () => {
  const cache = memCache()
  const answer = (status: number, body: unknown): Request => async () => ({ status, body })
  const src = { via: 'file' as const, path: '/tmp/r.md', task: 't2' }
  const remote = await pullLocal(src, { request: answer(409, { error: '文件在 虚构工作站 上，暂不能远程读', code: 'remote_node', node: '虚构工作站' }), live: true, cache })
  assert.deepEqual(remote, { ok: false, error: '文件在 虚构工作站 上，暂不能远程读', code: 'remote_node' })
  assert.deepEqual(await pullLocal(src, { request: answer(413, { error: '文件 6 MB，超过 5 MB 上限' }), live: true, cache }), { ok: false, error: '文件 6 MB，超过 5 MB 上限', code: 'too_big' })
  assert.deepEqual(await pullLocal(src, { request: answer(403, { error: '该路径受安全策略保护' }), live: true, cache }), { ok: false, error: '被挡下：该路径受安全策略保护', code: 'refused' })
  assert.deepEqual(await pullLocal(src, { request: answer(404, { error: '文件不存在' }), live: true, cache }), { ok: false, error: '文件不存在', code: 'missing' })
  assert.equal((await pullLocal(src, { request: async () => { throw new Error('down') }, live: true, cache }) as { code: string }).code, 'offline')
  assert.equal((await pullLocal(src, { request: answer(200, { nope: 1 }), live: true, cache }) as { code: string }).code, 'bad')
})

test('pullLocal: a sha that does not match what was assembled is refused and not cached', async () => {
  const content = new TextEncoder().encode('abcdefgh')
  const request: Request = async (_m, _p, opts) => {
    const q = opts?.query ?? {}
    const offset = Number(q.offset), len = Math.min(Number(q.len), 4)
    const chunk = content.subarray(offset, offset + len)
    return { status: 200, body: { data_b64: b64(chunk), mime: 'text/plain', kind: 'text', total: 8, next_offset: offset + chunk.length < 8 ? offset + chunk.length : null, etag: 'W/"x"', ...(offset === 0 ? { sha256: sha('different') } : {}) } }
  }
  const cache = memCache()
  const r = await pullLocal({ via: 'file', path: '/tmp/a.txt' }, { request, live: true, cache })
  assert.equal((r as { code: string }).code, 'changed')
  assert.equal(cache.bytes.size, 0)
})

test('pullLocal blob: checked against its sha, cached by it, offline from cache', async () => {
  const html = new TextEncoder().encode('<p>问卷</p>')
  const s = sha(html)
  const request: Request = async () => ({ status: 200, body: { data_b64: b64(html), total: html.length, next_offset: null } })
  const cache = memCache()
  const src = { via: 'blob' as const, sha: s, name: 'survey.html', size: html.length }
  const r = await pullLocal(src, { request, live: true, cache })
  assert.ok(r.ok && r.meta.kind === 'html' && r.from === 'hub')
  assert.equal(cacheKey(src), `blob:${s}`)
  assert.ok((await pullLocal(src, { request, live: false, cache }) as { offline?: boolean }).offline)
  const wrong = await pullLocal({ ...src, sha: 'a'.repeat(64) }, { request, live: true, cache: memCache() })
  assert.equal((wrong as { error: string }).error, '校验没过，没打开')
  const big = await pullLocal({ ...src, sha: 'b'.repeat(64), size: 21 * 1024 * 1024 }, { request, live: true, cache: memCache() })
  assert.equal((big as { code: string }).code, 'too_big')
})

test('htmlBaseUrl: one stable https origin per file', () => {
  const a = htmlBaseUrl({ via: 'file', path: '/tmp/a.html' })
  assert.match(a, /^https:\/\/f-[0-9a-f]{24}\.untread\.invalid\/$/)
  assert.equal(a, htmlBaseUrl({ via: 'file', path: '/tmp/a.html', task: 't1' }))
  assert.notEqual(a, htmlBaseUrl({ via: 'file', path: '/tmp/b.html' }))
  assert.notEqual(a, htmlBaseUrl({ via: 'blob', sha: 'c'.repeat(64), name: 'a.html', size: 1 }))
})

test('annotationText: names the file, quotes the spot, says what I wrote; blank sends nothing', () => {
  assert.equal(
    annotationText({ path: '/tmp/r.md', name: 'r.md' }, { kind: 'quote', text: '第二段\n  讲的是  预算' }, ' 这里数字不对 '),
    '【批注】/tmp/r.md\n引用：「第二段 讲的是 预算」\n我的批注：这里数字不对',
  )
  assert.equal(
    annotationText({ path: '/tmp/s.png', name: 's.png' }, { kind: 'point', x: 0.4219, y: 1.7 }, '按钮歪了'),
    '【批注】/tmp/s.png\n位置：图片上 x 42.2%、y 100%（从左上角量）\n我的批注：按钮歪了',
  )
  assert.equal(
    annotationText({ blob: 'd'.repeat(64), name: 'q.html' }, { kind: 'page' }, '第 3 题选项重复'),
    `【批注】q.html（blob:${'d'.repeat(64)}）\n范围：整页\n我的批注：第 3 题选项重复`,
  )
  assert.equal(annotationText({ path: '/tmp/r.md', name: 'r.md' }, { kind: 'page' }, '   '), null)
  assert.ok(annotationText({ path: '/a.md', name: 'a.md' }, { kind: 'quote', text: '长'.repeat(1000) }, 'x')!.includes('…」'))
})

test('annotationRoute: a task lane goes to 插话, anything else to its thread', () => {
  assert.deepEqual(annotationRoute('task:t12'), { to: 'task', id: 't12' })
  assert.deepEqual(annotationRoute('console:main'), { to: 'thread', lane: 'console:main' })
  assert.deepEqual(annotationRoute('task:evil'), { to: 'thread', lane: 'task:evil' })
})
