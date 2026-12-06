// Full-screen image: two fingers zoom, one finger pans once zoomed, double tap toggles 2.5×. In 批注 mode a single tap
// marks a spot, reported relative to the picture (0..1 from its top-left) whatever the zoom. Plain PanResponder: no
// gesture library to set up for one screen.
import { useEffect, useMemo, useRef, useState } from 'react'
import { Image, PanResponder, View, type GestureResponderEvent, type LayoutChangeEvent } from 'react-native'
import { createTapDisambiguator, TAP_DISAMBIGUATE_MS } from './tap.ts'

type Pt = { x: number; y: number }
const dist = (e: GestureResponderEvent) => {
  const [a, b] = e.nativeEvent.touches
  return a && b ? Math.hypot(a.pageX - b.pageX, a.pageY - b.pageY) : 0
}

export function ZoomImage({ uri, onPoint, point }: { uri: string; onPoint?: (p: Pt) => void; point?: Pt | null }) {
  const [box, setBox] = useState({ w: 0, h: 0 })
  const [nat, setNat] = useState({ w: 0, h: 0 })
  const [t, setT] = useState({ s: 1, x: 0, y: 0 })
  const tRef = useRef(t)
  tRef.current = t
  const g = useRef({ start: { s: 1, x: 0, y: 0 }, d0: 0, moved: false })
  const onPointRef = useRef(onPoint)
  onPointRef.current = onPoint

  const tapper = useMemo(() => createTapDisambiguator<Pt>({
    delayMs: TAP_DISAMBIGUATE_MS,
    onDouble: () => setT(tRef.current.s > 1 ? { s: 1, x: 0, y: 0 } : { s: 2.5, x: 0, y: 0 }),
    onSingle: (pt) => onPointRef.current?.(pt),
  }), [])

  useEffect(() => () => tapper.cancel(), [tapper])
  useEffect(() => { if (!onPoint) tapper.cancel() }, [onPoint, tapper])

  useEffect(() => { Image.getSize(uri, (w, h) => setNat({ w, h }), () => {}) }, [uri])

  // the picture's rect inside the box at scale 1 (contain)
  const fit = useMemo(() => {
    if (!box.w || !box.h || !nat.w || !nat.h) return { w: box.w, h: box.h, x: 0, y: 0 }
    const k = Math.min(box.w / nat.w, box.h / nat.h)
    const w = nat.w * k, h = nat.h * k
    return { w, h, x: (box.w - w) / 2, y: (box.h - h) / 2 }
  }, [box, nat])
  const fitRef = useRef(fit)
  fitRef.current = fit

  const pan = useMemo(() => PanResponder.create({
    onStartShouldSetPanResponder: () => true,
    onMoveShouldSetPanResponder: () => true,
    onPanResponderGrant: (e) => {
      g.current.start = { ...tRef.current }
      g.current.d0 = dist(e)
      g.current.moved = false
    },
    onPanResponderMove: (e, gs) => {
      const d = dist(e)
      if (d > 0) {
        if (!g.current.d0) { g.current.d0 = d; g.current.start = { ...tRef.current } }
        const s = Math.min(6, Math.max(1, g.current.start.s * (d / g.current.d0)))
        setT({ ...tRef.current, s, ...(s === 1 ? { x: 0, y: 0 } : {}) })
        g.current.moved = true
        tapper.cancel()
      } else if (tRef.current.s > 1) {
        setT({ s: tRef.current.s, x: g.current.start.x + gs.dx, y: g.current.start.y + gs.dy })
        if (Math.abs(gs.dx) + Math.abs(gs.dy) > 6) {
          g.current.moved = true
          tapper.cancel()
        }
      } else if (Math.abs(gs.dx) + Math.abs(gs.dy) > 6) {
        g.current.moved = true
        tapper.cancel()
      }
    },
    onPanResponderRelease: (e) => {
      if (g.current.moved) return
      let pt: Pt | null = null
      if (onPointRef.current) {
        // undo the transform (scale about the box centre, then translate) to get a point on the scale-1 picture
        const { locationX, locationY } = e.nativeEvent
        const f = fitRef.current, cur = tRef.current
        if (f.w > 0 && f.h > 0) {
          const cx = f.x + f.w / 2, cy = f.y + f.h / 2
          const bx = (locationX - cur.x - cx) / cur.s + cx, by = (locationY - cur.y - cy) / cur.s + cy
          const x = (bx - f.x) / f.w, y = (by - f.y) / f.h
          if (x >= 0 && x <= 1 && y >= 0 && y <= 1) pt = { x, y }
        }
      }
      tapper.tap(pt)
    },
  }), [tapper])

  const onLayout = (e: LayoutChangeEvent) => setBox({ w: e.nativeEvent.layout.width, h: e.nativeEvent.layout.height })
  return (
    <View testID="zoom-image" className="flex-1 bg-black overflow-hidden" onLayout={onLayout} {...pan.panHandlers}>
      <View pointerEvents="none" style={{ position: 'absolute', left: fit.x, top: fit.y, width: fit.w, height: fit.h,
        transform: [{ translateX: t.x }, { translateY: t.y }, { scale: t.s }] }}>
        <Image source={{ uri }} resizeMode="contain" style={{ width: '100%', height: '100%' }} />
        {point ? (
          <View testID="zoom-point" style={{ position: 'absolute', left: point.x * fit.w - 9, top: point.y * fit.h - 9, width: 18, height: 18,
            borderRadius: 9, borderWidth: 3 / t.s, borderColor: '#ff5a36', backgroundColor: 'rgba(255,90,54,0.25)' }} />
        ) : null}
      </View>
    </View>
  )
}
