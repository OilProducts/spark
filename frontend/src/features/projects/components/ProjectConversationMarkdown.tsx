import { createContext, memo, useContext, useEffect, useId, useMemo, useState, type ComponentProps } from 'react'
import ReactMarkdown, { type Components } from 'react-markdown'
import remarkGfm from 'remark-gfm'
import remarkMath from 'remark-math'
import type { PhrasingContent, Root, RootContent } from 'mdast'
import type { Root as HastRoot, Element } from 'hast'
import { isTauri } from '@tauri-apps/api/core'
import { openUrl } from '@tauri-apps/plugin-opener'
import { TranscriptCopyButton } from '@/components/app/transcript/TranscriptCopyButton'
import { MarkdownMermaid } from './MarkdownMermaid'
import './conversation-markdown.css'

const MarkdownContext = createContext(false)

// Math and code highlighting are a third of the app's script: loaded on their own, as soon as the
// app starts, so the app shows first; until then math shows as its source and code plain.
type RichPlugins = NonNullable<ComponentProps<typeof ReactMarkdown>['rehypePlugins']>
let richPlugins: RichPlugins | null = null
const richPluginsLoad = Promise.all([import('rehype-katex'), import('rehype-highlight'), import('katex/dist/katex.min.css')])
    .then(([{ default: rehypeKatex }, { default: rehypeHighlight }]): RichPlugins => {
        // Creating the highlighter registers every grammar; one serves every message.
        const highlight = rehypeHighlight({ detect: false })
        return (richPlugins = [[rehypeKatex, { trust: false, strict: 'error' }], () => highlight])
    })
    .catch(() => null)

function useRichPlugins(): RichPlugins {
    const [plugins, setPlugins] = useState(richPlugins)
    useEffect(() => {
        if (!plugins) void richPluginsLoad.then(setPlugins)
    }, [plugins])
    return plugins ?? []
}

function footnoteLabels(prefix: string) {
    return (tree: HastRoot) => {
        const walk = (parent: HastRoot | Element) => {
            for (const node of parent.children) {
                if (node.type !== 'element') continue
                if (node.properties.id === 'footnote-label') node.properties.id = `${prefix}footnote-label`
                if (Array.isArray(node.properties.ariaDescribedBy)) {
                    node.properties.ariaDescribedBy = node.properties.ariaDescribedBy.map((id) => id === 'footnote-label' ? `${prefix}${id}` : id)
                }
                walk(node)
            }
        }
        walk(tree)
    }
}

/** Options for text that may be plain output rather than Markdown: its HTML, `<br>` included, shows as text. */
type PlainOutput = { literalHtml?: boolean }
const PLAIN_OUTPUT: PlainOutput = { literalHtml: true }

function safeBreaksAndCode(this: { parse: (source: string) => unknown }, { literalHtml = false }: PlainOutput = {}) {
    const parse = this.parse.bind(this)
    return (tree: Root, file: { value: unknown }) => {
        const source = String(file.value)
        // Batch all standalone <br> block breaks in one pass so we reparse the document at most
        // once (preserving definitions and code-block offsets), and convert inline <br> directly.
        const blockBreaks = new Set<number>()
        if (!literalHtml) {
            const edits: Array<{ start: number; end: number; replacement: string }> = []
            const collectBlockBreaks = (node: Root | RootContent, parent?: Root | RootContent) => {
                if (
                    node.type === 'html'
                    && parent
                    && ['root', 'blockquote', 'listItem', 'footnoteDefinition'].includes(parent.type)
                    && /^<br(?: ?\/)?>[ \t]*(?:\r?\n|$)/i.test(node.value)
                    && node.position?.start.offset !== undefined
                    && node.position?.end.offset !== undefined
                ) {
                    const blockStart = node.position.start.offset
                    const blockEnd = node.position.end.offset
                    const maxContainerIndent = (node.position.start.column ?? 1) - 1 + 3
                    const slice = source.slice(blockStart, blockEnd)
                    let activeFence: { char: string; length: number } | null = null
                    let cursor = 0
                    while (cursor < slice.length) {
                        const nlIndex = slice.indexOf('\n', cursor)
                        const lineEnd = nlIndex === -1 ? slice.length : nlIndex
                        const lineText = lineEnd > cursor && slice[lineEnd - 1] === '\r'
                            ? slice.slice(cursor, lineEnd - 1)
                            : slice.slice(cursor, lineEnd)
                        const nextCursor = nlIndex === -1 ? slice.length : nlIndex + 1

                        let prefixLen = 0
                        if (cursor > 0) {
                            if (parent.type === 'blockquote') {
                                prefixLen = /^(?:[ \t]*>[ \t]?)*[ \t]{0,3}/.exec(lineText)![0].length
                            } else if (parent.type === 'listItem' || parent.type === 'footnoteDefinition') {
                                const quoted = /^(?:[ \t]*>[ \t]?)*[ \t]*/.exec(lineText)![0]
                                if (quoted.includes('>')) {
                                    prefixLen = /^(?:[ \t]*>[ \t]?)*[ \t]{0,3}/.exec(lineText)![0].length
                                } else {
                                    prefixLen = Math.min(quoted.length, maxContainerIndent)
                                }
                            } else {
                                prefixLen = /^[ \t]{0,3}/.exec(lineText)![0].length
                            }
                        }
                        const rest = lineText.slice(prefixLen)

                        if (activeFence) {
                            if (new RegExp(`^${activeFence.char}{${activeFence.length},}[ \\t]*$`).test(rest)) {
                                activeFence = null
                            }
                        } else {
                            const fenceMatch = rest.match(/^(`{3,}|~{3,})(.*)$/)
                            if (fenceMatch && !(fenceMatch[1][0] === '`' && fenceMatch[2].includes('`'))) {
                                activeFence = { char: fenceMatch[1][0], length: fenceMatch[1].length }
                            } else {
                                const tagMatch = rest.match(/^(<br(?: ?\/)?>)[ \t]*$/i)
                                if (tagMatch) {
                                    const tag = tagMatch[1]
                                    const tagOffset = blockStart + cursor + prefixLen
                                    blockBreaks.add(tagOffset)
                                    edits.push({
                                        start: tagOffset,
                                        end: tagOffset + tag.length,
                                        replacement: '***'.padEnd(tag.length),
                                    })
                                }
                            }
                        }
                        cursor = nextCursor
                    }
                    return
                }
                if ('children' in node) {
                    for (const child of node.children) collectBlockBreaks(child, node)
                }
            }
            collectBlockBreaks(tree)
            if (edits.length > 0) {
                edits.sort((left, right) => left.start - right.start)
                const chunks: string[] = []
                let pos = 0
                for (const edit of edits) {
                    if (edit.start < pos) continue
                    chunks.push(source.slice(pos, edit.start), edit.replacement)
                    pos = edit.end
                }
                chunks.push(source.slice(pos))
                tree.children = (parse(chunks.join('')) as Root).children
            }
        }
        const definitions = new Map<string, string>()
        const collectDefinitions = (node: Root | RootContent) => {
            if (node.type === 'definition' && !definitions.has(node.identifier)) definitions.set(node.identifier, node.url)
            if ('children' in node) node.children.forEach(collectDefinitions)
        }
        collectDefinitions(tree)
        const walk = (parent: Root | Extract<RootContent, { children: unknown }>, source: string) => {
            parent.children = parent.children.flatMap((node): RootContent | RootContent[] => {
                if (node.type === 'thematicBreak' && blockBreaks.has(node.position!.start.offset!)) return { type: 'break' }
                if (!literalHtml && node.type === 'html' && /^<br(?: ?\/)?>$/i.test(node.value)) return { type: 'break' }
                if (node.type === 'link' || node.type === 'image') {
                    node.data = { ...node.data, hProperties: { literalDestination: node.url } }
                }
                if (node.type === 'linkReference' || node.type === 'imageReference') {
                    node.data = { ...node.data, hProperties: { literalDestination: definitions.get(node.identifier) } }
                }
                if (node.type === 'code') {
                    const start = node.position?.start.offset
                    const end = node.position?.end.offset
                    const raw = start !== undefined && end !== undefined ? source.slice(start, end) : ''
                    const opening = raw.match(/^(`{3,}|~{3,})[^\r\n]*(?:\r\n|\n|\r)/)
                    if (opening) {
                        const body = raw.slice(opening[0].length)
                        const fence = opening[1]
                        const closing = body.match(new RegExp(`(^|\\r\\n|\\n|\\r)[ \\t]{0,3}${fence[0]}{${fence.length},}[ \\t]*$`))
                        // The parser removes list/quote prefixes; recover each original line ending.
                        const endings = body.match(/\r\n|\n|\r/g) ?? []
                        const text = node.position?.start.column === 1
                            ? closing?.index === undefined ? body : body.slice(0, closing.index + closing[1].length)
                            : node.value.split('\n').map((line, index) => line + (endings[index] ?? '')).join('')
                        node.data = { ...node.data, hProperties: { copySource: text } }
                    }
                }
                if ('children' in node) walk(node, source)
                return node
            }) as typeof parent.children
        }
        walk(tree, source)
    }
}

/**
 * Markup that isn't HTML, such as a test report's `<testsuite … />` line, shows as the text it is.
 * Markdown would read it as an HTML block and, with HTML skipped, drop it and the lines after it.
 * Real HTML tags and comments stay hidden, unless `literalHtml` shows them as text too.
 */
function literalNonHtml({ literalHtml = false }: PlainOutput = {}) {
    const isHtml = (value: string) => {
        if (literalHtml) return false
        if (value.startsWith('<!--')) return true
        const name = /^<\/?([a-z][a-z\d-]*)/i.exec(value)?.[1]
        return Boolean(name) && !(document.createElement(name!) instanceof HTMLUnknownElement)
    }
    return (tree: Root) => {
        const walk = (parent: Root | Extract<RootContent, { children: unknown }>) => {
            parent.children = parent.children.flatMap((node): RootContent | RootContent[] => {
                if (node.type === 'html' && !isHtml(node.value)) {
                    if (!['root', 'blockquote', 'listItem', 'footnoteDefinition'].includes(parent.type)) return { type: 'text', value: node.value }
                    // A block keeps its lines.
                    return { type: 'paragraph', children: node.value.split(/\r?\n/).flatMap((value, index): PhrasingContent[] => [
                        ...(index > 0 ? [{ type: 'break' } as const] : []),
                        ...(value ? [{ type: 'text', value } as const] : []),
                    ]) }
                }
                if ('children' in node) walk(node)
                return node
            }) as typeof parent.children
        }
        walk(tree)
    }
}

/**
 * Text a person typed keeps every character they typed: a glob's `*`, a name's `__`, a path's `\`,
 * an `&amp;`, a `# of`, a `<tag>`, a `- item` or a `> quote` stay as they are, in their line, with
 * the indentation that starts it. Only code, math, tables and web addresses format.
 */
function typedText(this: unknown) {
    // remark-parse reads the parser's extensions from the processor's data.
    const data = (this as { data: () => { micromarkExtensions?: object[] } }).data()
    ;(data.micromarkExtensions ??= []).push({ disable: { null: [
        'attention', 'strikethrough', 'characterEscape', 'characterReference', 'hardBreakEscape',
        'headingAtx', 'setextUnderline', 'thematicBreak', 'htmlFlow', 'htmlText', 'autolink', 'list', 'blockQuote', 'codeIndented',
        'labelStartLink', 'labelStartImage', 'definition', 'gfmFootnoteCall', 'gfmPotentialFootnoteCall', 'gfmFootnoteDefinition',
    ] } })
    // The parser drops the whitespace that starts each line of a paragraph; a traceback's or YAML's
    // indentation carries meaning, so each line gets its own back. Its lines show as `pre-wrap` text.
    return (tree: Root, file: { value: unknown }) => {
        const lines = String(file.value).split(/\r\n|\r|\n/)
        const indent = (line: number) => /^[ \t]*/.exec(lines[line - 1] ?? '')![0]
        for (const paragraph of tree.children) {
            if (paragraph.type !== 'paragraph' || !paragraph.position) continue
            let line = paragraph.position.start.line
            let lineStart = true
            paragraph.children = paragraph.children.flatMap((node): PhrasingContent[] => {
                // Text split around a web address has no position; the rest resyncs, as code or math may span lines.
                if (node.position) line = node.position.start.line
                const lead = lineStart ? indent(line) : ''
                lineStart = node.type === 'break'
                if (node.type === 'break') {
                    // Trailing spaces' break ends its line as any line ending does.
                    line++
                    return [{ type: 'text', value: `${lead}\n` }]
                }
                if (node.type === 'text') {
                    // A text node per line: HTML conversion trims the whitespace after a line ending inside one.
                    const parts = node.value.split(/\r\n?|\n/)
                    return parts.map((part, index) => ({ type: 'text', value: `${index ? indent(++line) : lead}${part}${index < parts.length - 1 ? '\n' : ''}` }))
                }
                if (node.position) line = node.position.end.line
                return lead ? [{ type: 'text', value: lead }, node] : [node]
            })
        }
    }
}

/** Every line break is kept, as a tool's plain-text output needs: a single newline doesn't join lines. */
function lineBreaks() {
    return (tree: Root) => {
        const walk = (parent: Root | Extract<RootContent, { children: unknown }>) => {
            parent.children = parent.children.flatMap((node): RootContent | RootContent[] => {
                if (node.type === 'text' && node.value.includes('\n')) {
                    return node.value.split(/\r?\n/).flatMap((value, index): RootContent[] => [
                        ...(index > 0 ? [{ type: 'break' } as const] : []),
                        ...(value ? [{ type: 'text', value } as const] : []),
                    ])
                }
                if ('children' in node) walk(node)
                return node
            }) as typeof parent.children
        }
        walk(tree)
    }
}

function destination(value: string): 'web' | 'anchor' | 'path' | 'unsafe' {
    // Control characters must never reach a navigation or image URL.
    // eslint-disable-next-line no-control-regex
    if (!value || /[\u0000-\u001f\u007f]/.test(value) || value.trim() !== value || value.startsWith('//') || value.startsWith('\\\\')) return 'unsafe'
    if (/^https?:\/\//i.test(value)) {
        try { return new URL(value).hostname ? 'web' : 'unsafe' } catch { return 'unsafe' }
    }
    if (value.startsWith('#')) return 'anchor'
    if (/^[a-z]:[\\/]/i.test(value)) return 'path'
    return /^[a-z][a-z\d+.-]*:/i.test(value) ? 'unsafe' : 'path'
}

function MarkdownLink({ href = '', children, ...props }: ComponentProps<'a'>) {
    const [failed, setFailed] = useState(false)
    const kind = destination(href)
    if (kind === 'web') return <>
        <a {...props} href={href} target="_blank" rel="noopener noreferrer" onClick={(event) => {
            if (isTauri()) {
                event.preventDefault()
                void openUrl(new URL(href).href).then(() => setFailed(false), () => setFailed(true))
            }
        }}>{children}</a>
        {failed ? <span role="status">Could not open link.</span> : null}
    </>
    if (kind === 'anchor') return <a {...props} href={href}>{children}</a>
    return <span>{children}{kind === 'path' ? <TranscriptCopyButton label="Copy path" text={href} /> : null}</span>
}

function MarkdownImage({ src = '', alt = '' }: { src?: string; alt?: string }) {
    const [failedSource, setFailedSource] = useState<string | null>(null)
    const kind = destination(src)
    if (kind === 'web' && failedSource !== src) return <img src={src} alt={alt} loading="lazy" referrerPolicy="no-referrer" onError={() => setFailedSource(src)} />
    return <span>{alt}{kind === 'web' ? <> <MarkdownLink href={src}>{src}</MarkdownLink></> : kind === 'path' ? <TranscriptCopyButton label="Copy path" text={src} /> : null}</span>
}

const markdownComponents: Components = {
    a({ node, ...props }) {
        delete (props as Record<string, unknown>).literalDestination
        return <MarkdownLink {...props} href={typeof node?.properties.literalDestination === 'string' ? node.properties.literalDestination : props.href} />
    },
    img({ node, src, alt }) { return <MarkdownImage src={typeof node?.properties.literalDestination === 'string' ? node.properties.literalDestination : typeof src === 'string' ? src : ''} alt={alt} /> },
    p({ children }) { return <p className="break-words [overflow-wrap:anywhere]">{children}</p> },
    table({ children }) { return <div className="markdown-table"><table>{children}</table></div> },
    pre: function MarkdownPre({ children, node }) {
        const enableCodeCopy = useContext(MarkdownContext)
        const code = node?.children.find((child) => child.type === 'element' && child.tagName === 'code')
        const text = code?.type === 'element' ? code.properties.copySource : undefined
        const mermaid = code?.type === 'element' && Array.isArray(code.properties.className) && code.properties.className.includes('language-mermaid')
        const block = <pre className="overflow-x-auto">{children}</pre>
        return <div className="markdown-code-block">
            {mermaid && typeof text === 'string' ? <MarkdownMermaid source={text}>{block}</MarkdownMermaid> : block}
            {enableCodeCopy && typeof text === 'string' ? <span className="markdown-code-copy"><TranscriptCopyButton label="Copy code" text={text} /></span> : null}
        </div>
    },
    code({ children, className }) { return <code className={className}>{children}</code> },
}

interface ProjectConversationMarkdownProps {
    content: string
    enableCodeCopy?: boolean
    /** Keep single line breaks and show HTML as text, for text that may be plain output rather than Markdown, such as a run's result. */
    keepLineBreaks?: boolean
    /** Text a person typed, such as their chat message: every character, line and indent they typed shows. */
    typed?: boolean
}

function ProjectConversationMarkdownComponent({ content, enableCodeCopy = false, keepLineBreaks = false, typed = false }: ProjectConversationMarkdownProps) {
    const id = useId()
    const remarkRehypeOptions = useMemo(() => ({ clobberPrefix: `markdown-${id}-`, footnoteLabel: 'Footnotes' }), [id])
    const rich = useRichPlugins()
    return <MarkdownContext.Provider value={enableCodeCopy}>
        <div className={`conversation-markdown min-w-0${typed ? ' [&_p]:whitespace-pre-wrap' : ''}`}>
            <ReactMarkdown components={markdownComponents} skipHtml
                remarkPlugins={typed
                    ? [remarkGfm, [remarkMath, { singleDollarTextMath: false }], typedText, [safeBreaksAndCode, PLAIN_OUTPUT]]
                    : keepLineBreaks
                        // Plain output shows every line as written, HTML included.
                        ? [remarkGfm, [remarkMath, { singleDollarTextMath: false }], [safeBreaksAndCode, PLAIN_OUTPUT], [literalNonHtml, PLAIN_OUTPUT], lineBreaks]
                        : [remarkGfm, [remarkMath, { singleDollarTextMath: false }], safeBreaksAndCode, literalNonHtml]}
                rehypePlugins={[[footnoteLabels, `markdown-${id}-`], ...rich]}
                remarkRehypeOptions={remarkRehypeOptions}
                urlTransform={(url) => destination(url) === 'unsafe' ? '' : url}
            >{content}</ReactMarkdown>
        </div>
    </MarkdownContext.Provider>
}

export const ProjectConversationMarkdown = memo(ProjectConversationMarkdownComponent)
