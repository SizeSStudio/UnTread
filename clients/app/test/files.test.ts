// 看文件 (08 §触6.4) on the app side: the WebView that shows agent HTML has no way back into the app and no file
// access, the SVG one runs no script, nothing else in the app embeds a WebView, and the viewer's routing pieces
// (where a link goes, which pull a screen asks for) are what they say.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { localRef, type FileHooks } from '../src/render/files.ts'
import { paramsOfBlob, paramsOfRef, sourceOf, taskOfLane } from '../src/files/open.ts'

const src = fileURLToPath(new URL('../src/', import.meta.url))
const code = (f: string) => readFileSync(join(src, f), 'utf8').replace(/\/\/.*$/gm, '').replace(/\/\*[\s\S]*?\*\//g, '')

test('agent HTML WebView: no bridge, no injected script, no file or content access, no popups', () => {
  const s = code('files/HtmlView.native.tsx')
  for (const bad of [/onMessage/, /injectedJavaScript/, /injectJavaScript/, /ReactNativeWebView/, /allow\w*Access\w*(?!=\{false\})=/, /allowingReadAccessToURL/, /\buri\s*:/]) {
    assert.ok(!bad.test(s), String(bad))
  }
  for (const need of ['allowFileAccess={false}', 'allowFileAccessFromFileURLs={false}', 'allowUniversalAccessFromFileURLs={false}',
    'mixedContentMode="never"', 'setSupportMultipleWindows={false}', 'javaScriptCanOpenWindowsAutomatically={false}',
    'thirdPartyCookiesEnabled={false}', 'geolocationEnabled={false}', 'onShouldStartLoadWithRequest']) {
    assert.ok(s.includes(need), need)
  }
  // the SVG view runs nothing
  const svg = s.slice(s.indexOf('export function SvgView'))
  assert.ok(svg.includes('javaScriptEnabled={false}'))
})

test('only src/files/HtmlView.native.tsx embeds a WebView', () => {
  const hits: string[] = []
  const walk = (d: string) => {
    for (const f of readdirSync(d)) {
      const p = join(d, f)
      if (statSync(p).isDirectory()) walk(p)
      else if (/\.tsx?$/.test(f) && /react-native-webview/.test(readFileSync(p, 'utf8'))) hits.push(p.slice(src.length))
    }
  }
  walk(src)
  assert.deepEqual(hits, ['files/HtmlView.native.tsx'])
})

const hooks = (base?: string): FileHooks => ({ open: () => {}, Picture: () => null, ...(base ? { base } : {}) })

test('renderer: local links and pictures only with a provider; relative ones only inside a file', () => {
  assert.equal(localRef(null, '/home/demo/notes.md'), null)
  assert.deepEqual(localRef(hooks(), '/home/demo/notes.md'), { path: '/home/demo/notes.md', kind: 'markdown', name: 'notes.md' })
  assert.equal(localRef(hooks(), 'img/a.png'), null)
  assert.equal(localRef(hooks(), 'https://example.com/a.png'), null)
  assert.equal(localRef(hooks(), '/home/demo/run.sh'), null)
  assert.deepEqual(localRef(hooks('/home/demo/doc/readme.md'), 'img/a.png'), { path: '/home/demo/doc/img/a.png', kind: 'image', name: 'a.png' })
  assert.deepEqual(localRef(hooks('/home/demo/doc/readme.md'), '../b.md')?.path, '/home/demo/b.md')
  assert.equal(localRef(hooks('/home/demo/doc/readme.md'), 'https://example.com/x.md'), null)
})

test('viewer params: a task lane names the task; a blob needs a real sha; personal is carried', () => {
  assert.equal(taskOfLane('task:t42'), 't42')
  assert.equal(taskOfLane('console:main'), undefined)
  const ref = { path: '/home/demo/a.md', kind: 'markdown' as const, name: 'a.md' }
  const p = paramsOfRef(ref, { lane: 'task:t42', personal: true })
  assert.deepEqual(p, { via: 'file', kind: 'markdown', name: 'a.md', path: '/home/demo/a.md', lane: 'task:t42', personal: '1' })
  assert.deepEqual(sourceOf(p), { via: 'file', path: '/home/demo/a.md', task: 't42' })
  assert.deepEqual(sourceOf(paramsOfRef(ref, { lane: 'console:main', personal: false })), { via: 'file', path: '/home/demo/a.md' })
  const sha = 'a'.repeat(64)
  const b = paramsOfBlob({ sha, name: 'chart.html', size: 1200 }, null)
  assert.equal(b.personal, undefined)
  assert.deepEqual(sourceOf(b), { via: 'blob', sha, name: 'chart.html', size: 1200 })
  assert.equal(sourceOf({ via: 'blob', sha: 'not-a-sha' }), null)
  assert.equal(sourceOf({ via: 'file' }), null)
  assert.equal(sourceOf({ via: 'elsewhere', path: '/x.md' }), null)
})
