// 看文件 (08 §触6.4): a screenshot, a markdown file, a text file or an HTML page an agent pointed at, pulled over the
// connection (cached by sha, opened offline from the cache) and shown in the app, with 批注 that goes back to where
// it came from. Every failure is a sentence on the screen, never a blank page.
import { useMemo, useState } from 'react'
import { Pressable, ScrollView, Text, View } from 'react-native'
import { useRouter } from 'expo-router'
import { htmlBaseUrl, textOf, type Pulled, type Source } from '../../../shared/src/files/pull.ts'
import type { AnnotationAnchor, AnnotationFile } from '../../../shared/src/files/annotate.ts'
import type { LocalFileRef } from '../../../shared/src/files/refs.ts'
import { Markdown } from '../render/Markdown.tsx'
import { parseMarkdown } from '../render/md.ts'
import { FileHooksCtx, type FileHooks } from '../render/files.ts'
import { KeyboardRoom } from '../ui/KeyboardRoom.tsx'
import { Btn } from '../ui/kit.tsx'
import { AnnotateBar } from './AnnotateBar.tsx'
import { openInBrowser } from './cache'
import { HtmlView, SvgView } from './HtmlView'
import { LocalPicture } from './LocalPicture.tsx'
import { FileOriginCtx, fileHref, paramsOfRef, sourceOf, type FileOrigin, type FileParams } from './open.ts'
import { useFile } from './useFile.ts'
import { ZoomImage } from './ZoomImage.tsx'

type Params = Partial<Record<keyof FileParams, string>>

const KIND_NAME: Record<string, string> = { markdown: 'Markdown', html: '网页', text: '文本', image: '图片' }
const HINT: Record<string, string> = { markdown: '点一段文字引用它，再写批注', text: '点一段文字引用它，再写批注', image: '点图上一个位置，再写批注', html: '对整页写批注' }

/** a text file in paragraphs, so a tap can quote one (and a 5 MB log isn't one giant Text) */
function TextBody({ text, onBlock }: { text: string; onBlock?: (t: string) => void }) {
  const paras = useMemo(() => text.split(/\n{2,}/).filter((p) => p.trim()), [text])
  return (
    <ScrollView testID="file-text" className="flex-1" contentContainerClassName="px-4 py-3">
      {paras.map((p, i) => (
        <Text key={i} testID={onBlock ? 'md-block' : undefined} selectable onPress={onBlock ? () => onBlock(p.trim()) : undefined}
          className="text-foreground text-[13px] my-1" style={{ fontFamily: 'Menlo, Consolas, monospace', lineHeight: 20 }}>{p}</Text>
      ))}
    </ScrollView>
  )
}

function MarkdownBody({ text, hooks }: { text: string; hooks: FileHooks }) {
  const tree = useMemo(() => parseMarkdown(text), [text])
  return (
    <FileHooksCtx.Provider value={hooks}>
      <ScrollView testID="file-markdown" className="flex-1" contentContainerClassName="w-full max-w-[780px] self-center px-4 py-3">
        <Markdown tree={tree} />
      </ScrollView>
    </FileHooksCtx.Provider>
  )
}

function Body({ got, uri, src, annotating, anchor, setAnchor, origin, open }: {
  got: Pulled; uri: string; src: Source; annotating: boolean; anchor: AnnotationAnchor | null
  setAnchor: (a: AnnotationAnchor) => void; origin: FileOrigin | null; open: (r: LocalFileRef) => void
}) {
  const kind = got.meta.kind
  const quote = annotating ? (t: string) => setAnchor({ kind: 'quote', text: t }) : undefined
  const text = useMemo(() => (kind === 'image' && got.meta.mime !== 'image/svg+xml' ? '' : textOf(got.bytes)), [got, kind])
  if (kind === 'image') {
    if (got.meta.mime === 'image/svg+xml') return <SvgView svg={text} />
    return <ZoomImage uri={uri} onPoint={annotating ? (p) => setAnchor({ kind: 'point', ...p }) : undefined} point={anchor?.kind === 'point' ? anchor : null} />
  }
  if (kind === 'html') return <HtmlView html={text} baseUrl={htmlBaseUrl(src)} />
  if (kind === 'markdown') {
    const hooks: FileHooks = { open, Picture: LocalPicture, ...(src.via === 'file' ? { base: src.path } : {}), ...(quote ? { onBlock: quote } : {}) }
    return <FileOriginCtx.Provider value={origin}><MarkdownBody text={text} hooks={hooks} /></FileOriginCtx.Provider>
  }
  return <TextBody text={text} onBlock={quote} />
}

export function FileViewer({ params }: { params: Params }) {
  const router = useRouter()
  const src = sourceOf(params)
  const personal = params.personal === '1'
  const origin: FileOrigin | null = params.lane ? { lane: params.lane, personal } : null
  const f = useFile(src, personal)
  const [annotating, setAnnotating] = useState(false)
  const [anchor, setAnchor] = useState<AnnotationAnchor | null>(null)
  const [msg, setMsg] = useState('')
  const name = params.name ?? '文件'
  const kind = f.s === 'ok' ? f.got.meta.kind : params.kind ?? ''
  const file: AnnotationFile = src?.via === 'blob' ? { blob: src.sha, name } : { path: src?.path, name }
  const open = (r: LocalFileRef) => {
    const p = paramsOfRef(r, origin)
    router.push(fileHref(personal ? { ...p, personal: '1' } : p) as never)
  }
  const startAnnotate = () => { setAnnotating(true); setAnchor(kind === 'html' || (f.s === 'ok' && f.got.meta.mime === 'image/svg+xml') ? { kind: 'page' } : null) }
  const browser = () => {
    if (f.s !== 'ok') return
    setMsg('…')
    void openInBrowser(f.got.meta, f.got.bytes).then((r) => setMsg(r.ok ? '' : r.error), (e: Error) => setMsg(`没打开：${e.message}`))
  }
  const back = () => (router.canGoBack() ? router.back() : router.replace('/'))
  const permanent = f.s === 'fail' && (f.code === 'remote_node' || f.code === 'refused' || f.code === 'too_big')

  return (
    <View testID="file-viewer" className="flex-1 bg-background">
      <View className="flex-row items-center gap-2 px-3 py-2 border-b border-border">
        <Pressable testID="file-back" onPress={back} accessibilityRole="button" hitSlop={12} className="px-2 py-1 -ml-1"><Text className="text-muted-foreground text-lg">‹</Text></Pressable>
        <View className="flex-1 min-w-0">
          <Text testID="file-name" className="text-foreground font-semibold" numberOfLines={1}>{name}</Text>
          <Text className="text-muted-foreground text-[11px]" numberOfLines={1}>{KIND_NAME[kind] ?? '文件'}{src?.via === 'file' ? ` · ${src.path}` : ''}</Text>
        </View>
        {f.s === 'ok' && (kind === 'html' || f.got.meta.mime === 'image/svg+xml') ? <Btn small label="用浏览器打开" onPress={browser} testID="file-browser" /> : null}
        {f.s === 'ok' && !annotating ? <Btn small variant="primary" label="批注" onPress={startAnnotate} testID="file-annotate" /> : null}
      </View>
      {/* the 批注 bar stays above the soft keyboard (edge-to-edge Android doesn't resize the window) */}
      <KeyboardRoom>
        {msg ? <Text testID="file-msg" className="text-muted-foreground text-xs px-4 py-1">{msg}</Text> : null}
        {f.s === 'ok' && f.got.offline ? <Text testID="file-offline" className="text-warning text-xs px-4 py-1 bg-secondary">没连上主：显示的是这台设备上缓存的副本，可能不是最新</Text> : null}
        {f.s === 'loading' ? <Text testID="file-loading" className="text-muted-foreground p-6">正在拉 {name}…</Text>
          : f.s === 'fail' ? (
            <View className="p-6 gap-3">
              <Text testID="file-error" className="text-destructive">{f.error}</Text>
              {src?.via === 'file' ? <Text selectable className="text-muted-foreground text-xs">{src.path}</Text> : null}
              {!permanent ? <Btn small label="重试" onPress={f.retry} testID="file-retry" /> : null}
            </View>
          ) : src ? (
            <View className="flex-1">
              <Body got={f.got} uri={f.uri} src={src} annotating={annotating} anchor={anchor} setAnchor={setAnchor} origin={origin} open={open} />
            </View>
          ) : null}
        {annotating ? <AnnotateBar file={file} anchor={anchor} hint={HINT[kind] ?? '写批注'} lane={params.lane} onDone={() => { setAnnotating(false); setAnchor(null) }} /> : null}
      </KeyboardRoom>
    </View>
  )
}
