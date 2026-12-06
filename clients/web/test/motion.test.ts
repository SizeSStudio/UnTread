// Continuity motion (#109): pure FLIP math + static guards on the CSS/TS motion layer.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { DUR, EASE_UI, invertBox, MAX_STAGGER_STEPS, scaleDuration, staggerDelay } from '../src/lib/motion.ts'

const webRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const css = readFileSync(path.join(webRoot, 'src/styles/workbench.css'), 'utf8')
const motionSrc = readFileSync(path.join(webRoot, 'src/lib/motion.ts'), 'utf8')

test('invertBox maps the new layout box back onto the old one (0px jump at the first frame)', () => {
  const from = { x: 0, y: 32, w: 200, h: 30 }
  const to = { x: 0, y: 96, w: 100, h: 30 }
  const inv = invertBox(from, to, true)
  assert.deepEqual(inv, { dx: 0, dy: -64, sx: 2, sy: 1 })
  // Applying the inverse (origin top-left) to `to` reproduces `from` exactly.
  assert.equal(to.x + inv!.dx, from.x)
  assert.equal(to.y + inv!.dy, from.y)
  assert.equal(to.w * inv!.sx, from.w)
  assert.equal(to.h * inv!.sy, from.h)
})

test('invertBox skips sub-pixel moves, degenerate boxes, and ignores size when scale is off', () => {
  assert.equal(invertBox({ x: 0, y: 0, w: 10, h: 10 }, { x: 0.3, y: -0.2, w: 10, h: 10 }, true), null)
  assert.equal(invertBox({ x: 0, y: 0, w: 0, h: 10 }, { x: 40, y: 0, w: 10, h: 10 }, true), null)
  assert.equal(invertBox({ x: 0, y: 0, w: 10, h: 10 }, { x: 40, y: 0, w: 0, h: 10 }, true), null)
  assert.deepEqual(invertBox({ x: 0, y: 0, w: 300, h: 80 }, { x: 0, y: 50, w: 100, h: 20 }, false), { dx: 0, dy: -50, sx: 1, sy: 1 })
})

test('durations stay in the tool-style 150–240ms band; keyboard runs shorter; stagger ≤ 24ms, capped', () => {
  for (const ms of [DUR.fast, DUR.base, DUR.slow]) assert.ok(ms >= 150 && ms <= 240, `${ms}ms out of band`)
  assert.ok(DUR.reduced <= 150)
  assert.ok(DUR.stagger <= 30)
  assert.ok(scaleDuration(DUR.base, true) < DUR.base)
  assert.equal(scaleDuration(DUR.base, false), DUR.base)
  assert.equal(staggerDelay(0), 0)
  assert.equal(staggerDelay(2), 2 * DUR.stagger)
  assert.equal(staggerDelay(99), MAX_STAGGER_STEPS * DUR.stagger)
  assert.equal(staggerDelay(-3), 0)
  assert.equal(EASE_UI, 'cubic-bezier(0.32, 0.72, 0, 1)')
  assert.match(css, /--ease-ui:\s*cubic-bezier\(0\.32, 0\.72, 0, 1\)/)
})

test('motion layer only animates compositor properties (transform / opacity)', () => {
  const layoutProps = /\b(width|height|top|left|right|bottom|margin[a-z-]*|padding[a-z-]*)\b/
  for (const m of css.matchAll(/transition(?:-property)?:\s*([^;]+);/g)) {
    const value = m[1]!
    // Pre-existing native <dialog> entry/exit uses discrete display/overlay, not layout boxes.
    assert.equal(layoutProps.test(value), false, `CSS transition animates a layout property: ${value}`)
  }
  for (const m of motionSrc.matchAll(/\.animate\(\s*([\s\S]*?)\{\s*(?:id|duration)/g)) {
    assert.equal(/\b(width|height|top|left|margin)\s*:/.test(m[1]!), false, `WAAPI keyframes animate layout: ${m[1]}`)
  }
})

test('prefers-reduced-motion: global fallback drops translate/scale, suppresses .animate-pulse, and keeps short fades', () => {
  const blocks = [...css.matchAll(/@media \(prefers-reduced-motion: reduce\) \{([\s\S]*?)\n\}/g)].map((m) => m[1]!)
  const global = blocks.find((b) => b.includes('.ut-pop'))
  assert.ok(global, 'global reduced-motion block covering .ut-pop/.ut-panel missing')
  assert.match(global, /\.ut-panel/)
  assert.match(global, /transform:\s*none !important/)
  assert.match(global, /\.animate-pulse\s*\{\s*animation:\s*none !important;\s*\}/)
  assert.match(global, /--dur-base:\s*150ms/)
  assert.match(motionSrc, /prefersReducedMotion\(\)/)
  // One-shot calm settled cue (#253) exists and animates opacity only.
  assert.match(css, /\.ut-settled::after\s*\{/)
  assert.match(css, /@keyframes utSettledFade\s*\{\s*0%\s*\{\s*opacity:\s*1;\s*\}\s*100%\s*\{\s*opacity:\s*0;\s*\}\s*\}/)
  // Window resize / breakpoint changes never animate.
  assert.match(css, /:root\[data-motion="off"\][^{]*\{\s*transition:\s*none !important;/)
})

test('#109 adds no animation dependency', () => {
  const pkg = JSON.parse(readFileSync(path.join(webRoot, 'package.json'), 'utf8')) as {
    dependencies?: Record<string, string>
    devDependencies?: Record<string, string>
  }
  const names = Object.keys({ ...pkg.dependencies, ...pkg.devDependencies })
  for (const banned of ['framer-motion', 'motion', 'react-spring', '@react-spring/web', 'gsap', 'animejs', 'auto-animate', '@formkit/auto-animate']) {
    assert.equal(names.includes(banned), false, `unexpected animation dependency ${banned}`)
  }
})
