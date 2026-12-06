import { memo, type ReactNode } from 'react'
import type { LinkVerdict } from '../../../shared/src/render/links.ts'
import type { MdNode } from '../../../shared/src/render/md.ts'
import { useLinkGate } from '../shell/LinkGate.tsx'
import { LocalMarkdownImage } from '../components/LocalMarkdownImage.tsx'
import { parseLocalImageSrc } from '../lib/local-image.ts'
import { CodeBlock } from './CodeBlock.tsx'

type AskLink = (v: LinkVerdict, text?: string) => void

function plainText(nodes: MdNode[]): string {
  return nodes
    .map((n) => (n.t === 'text' || n.t === 'code' ? n.text : 'c' in n ? plainText(n.c) : ''))
    .join('')
}

function renderInline(nodes: MdNode[], ask: AskLink): ReactNode[] {
  return nodes.map((n, i) => {
    switch (n.t) {
      case 'text':
        return n.text
      case 'br':
        return n.soft ? ' ' : <br key={i} />
      case 'strong':
        return <strong key={i} className="font-semibold text-[var(--ink-primary)]">{renderInline(n.c, ask)}</strong>
      case 'em':
        return <em key={i} className="italic">{renderInline(n.c, ask)}</em>
      case 's':
        return <del key={i} className="line-through opacity-65">{renderInline(n.c, ask)}</del>
      case 'code':
        return (
          <code
            key={i}
            className="px-1.5 py-0.5 mx-0.5 rounded-[var(--r-micro)] bg-[var(--bg-subtle)] border border-[var(--border-subtle)] font-mono text-[0.87em] text-[var(--ink-primary)]"
          >
            {n.text}
          </code>
        )
      case 'link': {
        const label = plainText(n.c)
        return (
          <button
            key={i}
            type="button"
            onClick={() => ask(n.verdict, label)}
            className="inline underline decoration-[var(--accent)]/50 underline-offset-2 text-[var(--accent)] hover:decoration-[var(--accent)] cursor-pointer text-left"
          >
            {renderInline(n.c, ask)}
          </button>
        )
      }
      case 'image': {
        const local = parseLocalImageSrc(n.src)
        if (local.kind === 'ok') {
          return (
            <LocalMarkdownImage
              key={i}
              localPath={local.localPath}
              alt={n.alt}
              streaming={n.verdict.reason === 'streaming'}
            />
          )
        }
        if (local.kind === 'unsupported_ext') {
          return (
            <LocalMarkdownImage
              key={i}
              localPath={local.localPath}
              alt={n.alt}
              unsupported
            />
          )
        }
        return (
          <button
            key={i}
            type="button"
            onClick={() => ask(n.verdict, n.alt || n.src)}
            className="inline-flex items-center gap-1 px-2 py-0.5 mx-0.5 rounded-[var(--r-micro)] border border-[var(--border-subtle)] bg-[var(--bg-subtle)] text-xs text-[var(--ink-secondary)] hover:text-[var(--accent)]"
          >
            <span>[图片: {n.alt || '未命名'}]</span>
          </button>
        )
      }
      default:
        return null
    }
  })
}

function renderBlock(n: MdNode, i: number, ask: AskLink): ReactNode {
  switch (n.t) {
    case 'h': {
      const cls =
        n.level === 1
          ? 'text-h1 font-semibold mt-4 mb-1.5 tracking-tight text-[var(--ink-primary)]'
          : n.level === 2
            ? 'text-h2 font-semibold mt-3.5 mb-1 tracking-tight text-[var(--ink-primary)]'
            : 'text-h3 font-semibold mt-3 mb-1 text-[var(--ink-primary)]'
      return (
        <div key={i} role="heading" aria-level={n.level} className={cls}>
          {renderInline(n.c, ask)}
        </div>
      )
    }
    case 'p':
      return (
        <p key={i} className="my-1.5 leading-[1.68] text-chat text-[var(--ink-primary)]">
          {renderInline(n.c, ask)}
        </p>
      )
    case 'pre':
      // fenced code ends with a newline; drawn as-is it adds an empty last line to every block
      return <CodeBlock key={i} text={n.text.replace(/\n+$/, '')} lang={n.lang} open={n.open} />
    case 'quote':
      return (
        <blockquote
          key={i}
          className="my-2.5 pl-3.5 border-l-2 border-[var(--accent)]/40 text-[var(--ink-secondary)]"
        >
          {n.c.map((c, j) => renderBlock(c, j, ask))}
        </blockquote>
      )
    case 'ul':
      return (
        <ul key={i} className="my-1.5 pl-5 list-disc space-y-1 text-chat leading-[1.65]">
          {n.c.map((li, j) => (
            <li key={j}>{li.t === 'li' ? li.c.map((c, k) => renderBlock(c, k, ask)) : renderBlock(li, j, ask)}</li>
          ))}
        </ul>
      )
    case 'ol':
      return (
        <ol key={i} start={n.start} className="my-1.5 pl-5 list-decimal space-y-1 text-chat leading-[1.65]">
          {n.c.map((li, j) => (
            <li key={j}>{li.t === 'li' ? li.c.map((c, k) => renderBlock(c, k, ask)) : renderBlock(li, j, ask)}</li>
          ))}
        </ol>
      )
    case 'hr':
      return <hr key={i} className="my-3.5 border-t border-[var(--border-subtle)]" />
    case 'table':
      return (
        <div key={i} className="my-2.5 overflow-x-auto rounded-[var(--r-inset)] border border-[var(--border-subtle)]">
          <table className="w-full text-left text-sm border-collapse">
            {n.c.map((sec, sIdx) => {
              if (sec.t === 'thead') {
                return (
                  <thead key={sIdx} className="bg-[var(--bg-subtle)] border-b border-[var(--border-subtle)]">
                    {sec.c.map((tr, rIdx) => (
                      <tr key={rIdx}>
                        {tr.t === 'tr'
                          ? tr.c.map((cell, cIdx) => (
                              <th
                                key={cIdx}
                                className="px-3 py-1.5 font-medium text-[var(--ink-secondary)]"
                                style={cell.t === 'th' && cell.align ? { textAlign: cell.align as 'left' | 'center' | 'right' } : undefined}
                              >
                                {'c' in cell ? renderInline(cell.c, ask) : null}
                              </th>
                            ))
                          : null}
                      </tr>
                    ))}
                  </thead>
                )
              }
              if (sec.t === 'tbody') {
                return (
                  <tbody key={sIdx} className="divide-y divide-[var(--border-subtle)]">
                    {sec.c.map((tr, rIdx) => (
                      <tr key={rIdx} className="hover:bg-[var(--bg-subtle)]/50">
                        {tr.t === 'tr'
                          ? tr.c.map((cell, cIdx) => (
                              <td
                                key={cIdx}
                                className="px-3 py-1.5"
                                style={cell.t === 'td' && cell.align ? { textAlign: cell.align as 'left' | 'center' | 'right' } : undefined}
                              >
                                {'c' in cell ? renderInline(cell.c, ask) : null}
                              </td>
                            ))
                          : null}
                      </tr>
                    ))}
                  </tbody>
                )
              }
              return null
            })}
          </table>
        </div>
      )
    case 'li':
      return <div key={i}>{n.c.map((c, j) => renderBlock(c, j, ask))}</div>
    case 'root':
      return <div key={i}>{n.c.map((c, j) => renderBlock(c, j, ask))}</div>
    default:
      return (
        <span key={i} className="text-chat">
          {renderInline([n], ask)}
        </span>
      )
  }
}

export const Markdown = memo(function Markdown({ tree }: { tree: MdNode }) {
  const ask = useLinkGate()
  if (tree.t !== 'root') return null
  return <div className="min-w-0 break-words select-text">{tree.c.map((c, i) => renderBlock(c, i, ask))}</div>
})
