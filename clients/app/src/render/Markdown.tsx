// 白名单节点 → RN 组件。不用 Image、WebView、dangerouslySetInnerHTML：网上的图片只显示占位和地址。本机文件
// （08 §触6.4 「看文件」）由外面注入的 FileHooks 处理：路径可点开查看，本机图片用注入的缩略图组件显示。
import { memo, type ReactNode } from 'react'
import { Text, View } from 'react-native'
import { splitLocalPaths } from '../../../shared/src/files/refs.ts'
import { useLinkGate } from '../ui/linkGate.tsx'
import { CodeBlock } from './CodeBlock.tsx'
import { localRef, useFileHooks, type FileHooks } from './files.ts'
import type { MdNode } from './md.ts'

type N = MdNode
type Ctx = { gate: ReturnType<typeof useLinkGate>; hooks: FileHooks | null }

const MONO = { fontFamily: 'Menlo, Consolas, monospace' }

/** the words of a block, for quoting it in a 批注 */
export function plainText(n: N): string {
  switch (n.t) {
    case 'text': case 'code': return n.text
    case 'br': return n.soft ? ' ' : '\n'
    case 'image': return n.alt
    case 'pre': return n.text
    case 'hr': return ''
    default: return 'c' in n ? n.c.map(plainText).join(n.t === 'ul' || n.t === 'ol' || n.t === 'tr' ? '\n' : '') : ''
  }
}

/** a picture in this paragraph that is a local image file (shown as a thumbnail instead of a placeholder) */
const localPicture = (n: N, x: Ctx) =>
  n.t === 'image' && n.verdict.reason !== 'streaming' && x.hooks ? (r => (r?.kind === 'image' ? r : null))(localRef(x.hooks, n.src)) : null

function inline(n: N, k: number, x: Ctx): ReactNode {
  const { gate, hooks } = x
  switch (n.t) {
    case 'text': {
      if (!hooks) return n.text
      const pieces = splitLocalPaths(n.text)
      if (pieces.length === 1 && !('ref' in pieces[0]!)) return n.text
      return (
        <Text key={k}>
          {pieces.map((p, i) => ('ref' in p
            ? <Text key={i} testID="local-path" accessibilityRole="link" className="text-accent underline" onPress={() => hooks.open(p.ref)}>{p.text}</Text>
            : p.text))}
        </Text>
      )
    }
    case 'code': {
      const ref = localRef(hooks, n.text)
      if (ref && hooks) return <Text key={k} testID="local-path" accessibilityRole="link" className="bg-muted rounded px-1 text-accent underline" style={MONO} onPress={() => hooks.open(ref)}>{n.text}</Text>
      return <Text key={k} className="bg-muted rounded px-1" style={MONO}>{n.text}</Text>
    }
    case 'br': return n.soft ? ' ' : '\n'
    case 'em': return <Text key={k} style={{ fontStyle: 'italic' }}>{n.c.map((c, i) => inline(c, i, x))}</Text>
    case 'strong': return <Text key={k} style={{ fontWeight: '700' }}>{n.c.map((c, i) => inline(c, i, x))}</Text>
    case 's': return <Text key={k} style={{ textDecorationLine: 'line-through' }}>{n.c.map((c, i) => inline(c, i, x))}</Text>
    case 'link': {
      const text = n.c.map(c => (c.t === 'text' ? c.text : '')).join('')
      // 流式里补出来的半截链接是死的
      if (n.verdict.reason === 'streaming') return <Text key={k}>{n.c.map((c, i) => inline(c, i, x))}</Text>
      const ref = !n.verdict.ok ? localRef(hooks, n.href) : null
      if (ref && hooks) {
        return (
          <Text key={k} testID="local-link" accessibilityRole="link" className="text-accent underline" onPress={() => hooks.open(ref)}>
            {n.c.map((c, i) => inline(c, i, x))}
          </Text>
        )
      }
      return (
        <Text key={k} accessibilityRole="link" className="text-foreground underline" onPress={() => gate(n.verdict, text)}>
          {n.c.map((c, i) => inline(c, i, x))}
        </Text>
      )
    }
    case 'image': {
      const pic = localPicture(n, x)
      if (pic && hooks) return <Text key={k} testID="local-link" className="text-accent underline" onPress={() => hooks.open(pic)}>{`[图片 ${n.alt || pic.name}]`}</Text>
      return (
        <Text key={k} className="text-muted-foreground border border-border rounded px-1"
          onPress={n.verdict.reason === 'streaming' ? undefined : () => gate(n.verdict, n.alt)}>
          {`[图片 ${n.alt || ''}] ${n.src.length > 120 ? n.src.slice(0, 120) + '…' : n.src}`}
        </Text>
      )
    }
    default: return null
  }
}

/** 批注 mode: a tap on the block quotes it */
const quoteProps = (n: N, x: Ctx) => (x.hooks?.onBlock ? { testID: 'md-block', onPress: () => x.hooks!.onBlock!(plainText(n).trim()) } : {})

const P_CLASS = 'text-foreground text-[14.5px] my-1.5'

/** a paragraph with local pictures: text runs and thumbnails one under the other (a View can't sit inside Text) */
function pictureParagraph(n: { c: N[] }, k: number, x: Ctx): ReactNode {
  const Picture = x.hooks!.Picture
  const out: ReactNode[] = []
  let run: N[] = []
  const flush = () => {
    if (run.some(c => plainText(c).trim())) {
      const r = run
      out.push(<Text key={out.length} selectable className={P_CLASS} style={{ lineHeight: 25 }}>{r.map((c, i) => inline(c, i, x))}</Text>)
    }
    run = []
  }
  for (const c of n.c) {
    const pic = localPicture(c, x)
    if (pic && c.t === 'image') { flush(); out.push(<Picture key={out.length} refOf={pic} alt={c.alt} />) } else run.push(c)
  }
  flush()
  return <View key={k}>{out}</View>
}

function block(n: N, k: number, x: Ctx): ReactNode {
  switch (n.t) {
    case 'p':
      if (x.hooks && n.c.some(c => localPicture(c, x))) return pictureParagraph(n, k, x)
      return <Text key={k} selectable className={P_CLASS} style={{ lineHeight: 25 }} {...quoteProps(n, x)}>{n.c.map((c, i) => inline(c, i, x))}</Text>
    case 'h': return <Text key={k} selectable className="text-foreground font-semibold mt-3 mb-1.5 tracking-tight" style={{ fontSize: 21 - n.level * 2, lineHeight: 29 - n.level * 2 }} {...quoteProps(n, x)}>{n.c.map((c, i) => inline(c, i, x))}</Text>
    case 'pre': return <CodeBlock key={k} text={n.text} lang={n.lang} open={n.open} />
    case 'quote': return <View key={k} className="border-l-2 border-accent/50 pl-3.5 my-2">{n.c.map((c, i) => block(c, i, x))}</View>
    case 'hr': return <View key={k} className="h-px bg-border my-2" />
    case 'ul':
    case 'ol':
      return (
        <View key={k} className="my-1">
          {n.c.map((li, i) => (
            <View key={i} className="flex-row gap-2">
              <Text className="text-muted-foreground" style={{ lineHeight: 24 }}>{n.t === 'ol' ? `${n.start + i}.` : '•'}</Text>
              <View className="flex-1">{'c' in li ? li.c.map((c, j) => block(c, j, x)) : null}</View>
            </View>
          ))}
        </View>
      )
    case 'table':
      return (
        <View key={k} className="border border-border rounded my-1">
          {n.c.flatMap(sec => ('c' in sec ? sec.c : [])).map((tr, i) => (
            <View key={i} className="flex-row border-b border-border">
              {'c' in tr ? tr.c.map((cell, j) => (
                <Text key={j} selectable className={`flex-1 p-1 text-foreground ${cell.t === 'th' ? 'font-semibold' : ''}`}>{'c' in cell ? cell.c.map((c, ci) => inline(c, ci, x)) : null}</Text>
              )) : null}
            </View>
          ))}
        </View>
      )
    case 'root': return <View key={k}>{n.c.map((c, i) => block(c, i, x))}</View>
    default:
      // 行内节点落在块级位置（如 li 里紧挨的文字）：包一层段落
      return <Text key={k} selectable className="text-foreground" style={{ lineHeight: 24 }} {...quoteProps(n, x)}>{inline(n, 0, x)}</Text>
  }
}

export const Markdown = memo(function Markdown({ tree }: { tree: MdNode }) {
  const gate = useLinkGate()
  const hooks = useFileHooks()
  return <View>{block(tree, 0, { gate, hooks })}</View>
})
