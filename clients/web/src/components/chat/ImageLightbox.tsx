// Fullscreen zoomable & pannable image viewer modal for safe same-origin blob:/data:image/* images.
// Uses native <dialog> top-layer for Escape dismissal, zoom in/out/reset, drag-to-pan, and local download.
import { Download, RotateCcw, ZoomIn, ZoomOut } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { Icon } from '../../lib/icons.tsx'
import {
  clampLightboxZoom,
  isSafeLightboxSrc,
  LIGHTBOX_MAX_ZOOM,
  LIGHTBOX_MIN_ZOOM,
  LIGHTBOX_ZOOM_STEP,
} from '../../lib/workbench.ts'

export { clampLightboxZoom, isSafeLightboxSrc }

export function ImageLightbox({
  open,
  src,
  filename,
  onClose,
}: {
  open: boolean
  src: string | null
  filename?: string
  onClose: () => void
}) {
  const dlgRef = useRef<HTMLDialogElement>(null)
  const [zoom, setZoom] = useState(1)
  const [offset, setOffset] = useState<{ x: number; y: number }>({ x: 0, y: 0 })
  const [dragging, setDragging] = useState(false)
  const dragOriginRef = useRef<{ x: number; y: number; ox: number; oy: number } | null>(null)

  const safeSrc = open && isSafeLightboxSrc(src) ? src! : null
  const displayName = filename?.trim() || '图片预览'

  const resetView = useCallback(() => {
    setZoom(1)
    setOffset({ x: 0, y: 0 })
  }, [])

  useEffect(() => {
    const d = dlgRef.current
    if (!d) return
    if (safeSrc) {
      resetView()
      if (!d.open) d.showModal()
    } else if (d.open) {
      d.close()
    }
  }, [safeSrc, resetView])

  useEffect(() => {
    if (!safeSrc) return
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === '+' || e.key === '=') {
        e.preventDefault()
        setZoom((z) => clampLightboxZoom(z + LIGHTBOX_ZOOM_STEP))
      } else if (e.key === '-') {
        e.preventDefault()
        setZoom((z) => {
          const next = clampLightboxZoom(z - LIGHTBOX_ZOOM_STEP)
          if (next <= 1) setOffset({ x: 0, y: 0 })
          return next
        })
      } else if (e.key === '0') {
        e.preventDefault()
        resetView()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [safeSrc, resetView])

  const handleDownload = () => {
    if (!safeSrc || typeof document === 'undefined') return
    const link = document.createElement('a')
    link.href = safeSrc
    link.download = filename?.trim() || 'image.png'
    document.body.appendChild(link)
    link.click()
    link.remove()
  }

  return (
    <dialog
      ref={dlgRef}
      closedby="any"
      data-testid="image-lightbox"
      aria-label={displayName}
      onClose={onClose}
      onClick={(e) => {
        if (e.target === dlgRef.current) onClose()
      }}
      className="ut-dialog m-0 w-screen h-screen max-w-none max-h-none bg-black/82 text-white backdrop:bg-black/75"
    >
      {safeSrc ? (
        <div
          className="w-full h-full flex flex-col select-none"
          onClick={(e) => {
            if (e.target === e.currentTarget) onClose()
          }}
        >
          {/* Floating Top Controls */}
          <div className="shrink-0 h-12 px-4 flex items-center justify-between gap-3 bg-black/45 border-b border-white/10 backdrop-blur-md">
            <span
              data-testid="lightbox-filename"
              className="text-xs font-medium text-white/90 truncate max-w-[42vw]"
              title={displayName}
            >
              {displayName}
            </span>
            <div className="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                data-testid="lightbox-zoom-out"
                aria-label="缩小"
                title="缩小 (-)"
                disabled={zoom <= LIGHTBOX_MIN_ZOOM}
                onClick={() =>
                  setZoom((z) => {
                    const next = clampLightboxZoom(z - LIGHTBOX_ZOOM_STEP)
                    if (next <= 1) setOffset({ x: 0, y: 0 })
                    return next
                  })
                }
                className="p-1.5 rounded-[var(--r-micro)] text-white/80 hover:text-white hover:bg-white/10 disabled:opacity-35 transition-colors"
              >
                <ZoomOut size={15} />
              </button>
              <span
                data-testid="lightbox-zoom-pct"
                className="min-w-[44px] text-center font-mono text-xs ut-num text-white/85"
              >
                {Math.round(zoom * 100)}%
              </span>
              <button
                type="button"
                data-testid="lightbox-zoom-in"
                aria-label="放大"
                title="放大 (+)"
                disabled={zoom >= LIGHTBOX_MAX_ZOOM}
                onClick={() => setZoom((z) => clampLightboxZoom(z + LIGHTBOX_ZOOM_STEP))}
                className="p-1.5 rounded-[var(--r-micro)] text-white/80 hover:text-white hover:bg-white/10 disabled:opacity-35 transition-colors"
              >
                <ZoomIn size={15} />
              </button>
              <button
                type="button"
                data-testid="lightbox-zoom-reset"
                aria-label="重置缩放"
                title="重置 (0)"
                onClick={resetView}
                className="p-1.5 rounded-[var(--r-micro)] text-white/80 hover:text-white hover:bg-white/10 transition-colors"
              >
                <RotateCcw size={14} />
              </button>
              <div className="h-4 w-px bg-white/15 mx-1" />
              <button
                type="button"
                data-testid="lightbox-download"
                aria-label="下载图片"
                title="下载图片"
                onClick={handleDownload}
                className="inline-flex items-center gap-1 px-2.5 py-1 rounded-[var(--r-micro)] text-xs text-white/90 hover:bg-white/12 transition-colors"
              >
                <Download size={13} />
                <span>下载</span>
              </button>
              <button
                type="button"
                data-testid="lightbox-close"
                aria-label="关闭预览"
                title="关闭 (ESC)"
                onClick={onClose}
                className="p-1.5 rounded-[var(--r-micro)] text-white/80 hover:text-white hover:bg-white/15 transition-colors"
              >
                <Icon name="close" size={16} />
              </button>
            </div>
          </div>

          {/* Interactive Stage */}
          <div
            className={`flex-1 min-h-0 flex items-center justify-center overflow-hidden p-6 ${
              zoom > 1 ? (dragging ? 'cursor-grabbing' : 'cursor-grab') : 'cursor-zoom-in'
            }`}
            onClick={(e) => {
              if (e.target === e.currentTarget) onClose()
            }}
            onWheel={(e) => {
              e.preventDefault()
              const delta = e.deltaY < 0 ? LIGHTBOX_ZOOM_STEP : -LIGHTBOX_ZOOM_STEP
              setZoom((z) => {
                const next = clampLightboxZoom(z + delta)
                if (next <= 1) setOffset({ x: 0, y: 0 })
                return next
              })
            }}
            onPointerDown={(e) => {
              if (zoom <= 1) return
              e.currentTarget.setPointerCapture(e.pointerId)
              setDragging(true)
              dragOriginRef.current = { x: e.clientX, y: e.clientY, ox: offset.x, oy: offset.y }
            }}
            onPointerMove={(e) => {
              const orig = dragOriginRef.current
              if (!orig) return
              setOffset({
                x: orig.ox + (e.clientX - orig.x),
                y: orig.oy + (e.clientY - orig.y),
              })
            }}
            onPointerUp={() => {
              setDragging(false)
              dragOriginRef.current = null
            }}
            onPointerCancel={() => {
              setDragging(false)
              dragOriginRef.current = null
            }}
          >
            <img
              src={safeSrc}
              alt={displayName}
              draggable={false}
              referrerPolicy="no-referrer"
              onDoubleClick={() => {
                if (zoom > 1) resetView()
                else setZoom(2)
              }}
              style={{
                transform: `translate3d(${offset.x}px, ${offset.y}px, 0) scale(${zoom})`,
                transition: dragging ? 'none' : 'transform 140ms ease',
              }}
              className="max-w-[90vw] max-h-[82vh] object-contain rounded-[var(--r-inset)] shadow-2xl"
            />
          </div>
        </div>
      ) : null}
    </dialog>
  )
}
