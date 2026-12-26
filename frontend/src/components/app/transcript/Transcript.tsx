import { createContext, Fragment, memo, useCallback, useContext, useMemo, useRef, useState, type ComponentProps, type ReactNode } from 'react'
import { TriangleAlert } from 'lucide-react'

import { statusTextClassName } from '@/components/app/status'
import { groupBlocks, subagentTree, type TranscriptBlock, type TranscriptItemClass } from '@/components/app/transcript/groupTranscript'
import {
    AssistantTurnHeader,
    EventLine,
    MessageRow,
    SubagentRow,
    ThinkingRow,
    ToolCallGroupRow,
    ToolCallRow,
} from '@/components/app/transcript/SegmentRows'
import { HoldPlace, useTailFirst } from '@/components/app/transcript/useTailFirst'
import { Empty, EmptyDescription, EmptyHeader } from '@/components/ui/empty'
import { entryParentCallId, isThinkingEntry } from '@/features/projects/model/conversationTimeline'
import type { ConversationTimelineEntry } from '@/features/projects/model/types'
import { formatDate } from '@/lib/format'
import { cn } from '@/lib/utils'

// The one transcript list for chats and subagents, in the shared grammar:
// assistant turns open with a header, consecutive tool calls fold into a group (a lone
// call stays a plain row), and thinking is hidden until asked for. Surface-specific rows
// such as peer messages arrive through `renderEntry`. A subagent is a
// compact anchor (SubagentRow), never folded into a tool group; its conversation reads in its own thread.

type Entry = ConversationTimelineEntry
type MessageEntry = Extract<Entry, { kind: 'message' }>
type ToolCallEntry = Extract<Entry, { kind: 'tool_call' }>

/**
 * Shows a subagent as a full conversation, in place of the main one or beside it (`split`; omitted: as
 * it is now), and names it apart from every other subagent of the thread; provided by SubagentThreads.
 */
export const SubagentThreadsContext = createContext<{ open: (toolCallId: string, split?: boolean) => void; name: (toolCallId: string) => string | undefined } | null>(null)

export interface TranscriptExpansionState {
    expandedToolCalls: Record<string, boolean>
    expandedThinking: Record<string, boolean>
    onToggleToolCall: (toolCallId: string) => void
    onToggleThinking: (entryId: string) => void
}

export function useTranscriptExpansion(): TranscriptExpansionState {
    const [expandedToolCalls, setExpandedToolCalls] = useState<Record<string, boolean>>({})
    const [expandedThinking, setExpandedThinking] = useState<Record<string, boolean>>({})
    const onToggleToolCall = useCallback((toolCallId: string) => {
        setExpandedToolCalls((current) => ({ ...current, [toolCallId]: !current[toolCallId] }))
    }, [])
    const onToggleThinking = useCallback((entryId: string) => {
        setExpandedThinking((current) => ({ ...current, [entryId]: current[entryId] === false }))
    }, [])
    return { expandedToolCalls, expandedThinking, onToggleToolCall, onToggleThinking }
}

// A user message keeps its row from pending to recorded, when its timestamp changes.
const entryKey = (entry: Entry) => entry.kind === 'message' && entry.role === 'user'
    ? `user:${entry.id}`
    : `${entry.kind}:${entry.id}:${entry.timestamp}`

type TranscriptTurn =
    | { kind: 'entry'; entry: Entry }
    | { kind: 'assistant'; id: string; timestamp: string; worked: string | null; entries: Entry[] }

/**
 * Splits the flat timeline into user messages, standalone events (mode changes, notices)
 * and assistant turns. The "Worked for 20s" separator the timeline inserts before a turn's
 * final answer becomes the turn header's meta instead of a row of its own.
 */
function groupTurns(entries: readonly Entry[]): TranscriptTurn[] {
    const turns: TranscriptTurn[] = []
    let open: Extract<TranscriptTurn, { kind: 'assistant' }> | null = null
    for (const entry of entries) {
        const worked = entry.kind === 'final_separator' ? entry.label.match(/^Worked(?: for (.+))?$/) : null
        const isUserMessage = entry.kind === 'message' && entry.role === 'user'
        if (isUserMessage || entry.kind === 'mode_change' || (entry.kind === 'final_separator' && !worked)) {
            open = null
            turns.push({ kind: 'entry', entry })
            continue
        }
        if (!open) {
            open = { kind: 'assistant', id: entry.id, timestamp: entry.timestamp, worked: null, entries: [] }
            turns.push(open)
        }
        if (worked) {
            if (worked[1]) open.worked = `worked ${worked[1]}`
        } else {
            open.entries.push(entry)
        }
    }
    return turns
}

export const classifyTranscriptEntry = (entry: Entry): TranscriptItemClass => (
    entry.kind === 'tool_call' ? { kind: 'tool_call', toolCall: entry.toolCall } : { kind: 'other', parentCallId: entryParentCallId(entry) }
)

/** A thought with no row while thinking is hidden, so the tool calls around it fold together. A thought still in progress (or a turn with nothing yet) keeps a marker so the agent never looks idle. */
const isFinishedThought = (entry: Entry) => (
    isThinkingEntry(entry) && (entry.status === 'complete' || entry.status === 'failed') && entry.content.trim() !== ''
)

/** The transcript's turns, each with its blocks; a flat transcript is one part without a turn. */
function transcriptParts(entries: Entry[], showThinking: boolean, turns: boolean) {
    // Who said what is settled over the whole transcript first, so a subagent keeps its rows
    // even when a message sent into the turn, or the order rows arrived in, falls between them.
    const keep = (entry: Entry) => showThinking || !isFinishedThought(entry)
    const tree = subagentTree(entries, classifyTranscriptEntry)
    const childrenOf = new Map([...tree.childrenOf].map(([id, children]) => [id, children.filter(keep)]))
    const blocksOf = (items: Entry[]) => groupBlocks(items.filter(keep), classifyTranscriptEntry, childrenOf)
    return turns
        ? groupTurns(tree.topLevel).map((turn) => ({
            turn,
            blocks: turn.kind === 'entry' ? [{ kind: 'item' as const, item: turn.entry }] : blocksOf(turn.entries),
        }))
        : [{ turn: null, blocks: blocksOf(tree.topLevel) }]
}

/** The live "Thinking" marker shown while thinking is hidden and the agent is still at it. */
const ThinkingIndicatorRow = memo(function ThinkingIndicatorRow({
    entry,
    formatTimestamp,
}: {
    entry: MessageEntry
    formatTimestamp: (value: string) => string
}) {
    return (
        <li className="min-w-0 text-xs text-muted-foreground" title={formatTimestamp(entry.timestamp)}>
            <p className="italic">Thinking</p>
        </li>
    )
})

/** A truncated tool call's full output: `{}` while loading. */
type FullOutput = { output?: string; error?: string }

/** Where a transcript's truncated tool outputs load from in full. `scope` keys what was loaded, so another transcript reads none of it. */
export interface ToolOutputSource {
    scope: string
    load: (entry: ToolCallEntry) => Promise<string>
}

/** Full outputs loaded from `source`, by entry id, and how to load one; without a source nothing loads. */
export function useToolOutputs(source?: ToolOutputSource) {
    const [loaded, setLoaded] = useState<{ scope: string | null; outputs: Record<string, FullOutput> }>({ scope: null, outputs: {} })
    const outputs = source && loaded.scope === source.scope ? loaded.outputs : {}
    const load = source ? (entry: ToolCallEntry) => {
        const { scope } = source
        setLoaded((current) => ({ scope, outputs: { ...(current.scope === scope ? current.outputs : {}), [entry.id]: {} } }))
        const settle = (output: FullOutput) => setLoaded((current) => (
            current.scope === scope ? { scope, outputs: { ...current.outputs, [entry.id]: output } } : current
        ))
        void source.load(entry)
            .then((output) => settle({ output }))
            .catch(() => settle({ error: 'Unable to load full output.' }))
    } : undefined
    return { outputs, load }
}

/** A loaded output as the row props that show it. */
export const fullOutputProps = (output: FullOutput | undefined) => ({
    fullOutput: output?.output ?? null,
    isLoadingFullOutput: output !== undefined && output.output === undefined && output.error === undefined,
    loadFullOutputError: output?.error ?? null,
})

export function Transcript({
    entries,
    showThinking,
    formatTimestamp,
    testIdPrefix,
    turns = true,
    loading = false,
    empty = 'No conversation history for this thread yet.',
    toolOutput,
    expansion: controlledExpansion,
    attachmentUrl,
    onRetryTurn,
    renderEntry,
    startsAtEnd = false,
    className,
    ...props
}: Omit<ComponentProps<'ol'>, 'children'> & {
    entries: Entry[]
    showThinking: boolean
    formatTimestamp: (value: string) => string
    /** Feeds the row test ids, such as `${testIdPrefix}-tool-group-<call id>`. */
    testIdPrefix: string
    /** Split into user messages, notices and assistant turns with headers. false: one flat list (subagents). */
    turns?: boolean
    /** "Restoring thread history..." while there are no entries. */
    loading?: boolean
    empty?: ReactNode
    /** Enables fetching a truncated tool call's full output when it opens. Absent: no fetch. */
    toolOutput?: ToolOutputSource
    /** Controlled expansion (the chat keeps it per conversation in the store). Absent: local state. */
    expansion?: TranscriptExpansionState
    attachmentUrl?: (attachmentId: string) => string
    onRetryTurn?: (turnId: string) => void
    /** A surface's own rendering for an entry, consulted first for every entry. undefined: the default row; null: hidden. */
    renderEntry?: (entry: Entry) => ReactNode | undefined
    /** Opens scrolled to its end, so the newest rows mount first and the rest right after them. */
    startsAtEnd?: boolean
}) {
    const localExpansion = useTranscriptExpansion()
    const expansion = controlledExpansion ?? localExpansion
    const [openGroups, setOpenGroups] = useState<Record<string, boolean>>({})
    const threads = useContext(SubagentThreadsContext)
    const { outputs, load: loadFullOutput } = useToolOutputs(toolOutput)
    // eslint-disable-next-line react-hooks/purity -- render-time clock for turn dates; the transcript re-renders on every stream update
    const now = Date.now()
    const listRef = useRef<HTMLOListElement>(null)
    const parts = useMemo(() => transcriptParts(entries, showThinking, turns), [entries, showThinking, turns])
    const allBlocks = useMemo(() => parts.flatMap((part) => part.blocks), [parts])
    const { firstBlock, firstId } = useTailFirst(allBlocks, startsAtEnd, listRef)

    if (entries.length === 0) {
        return loading ? (
            <p data-testid={`${testIdPrefix}-conversation-history-loading`} className="text-xs text-muted-foreground" aria-live="polite">
                Restoring thread history...
            </p>
        ) : (
            <Empty>
                <EmptyHeader>
                    <EmptyDescription>{empty}</EmptyDescription>
                </EmptyHeader>
            </Empty>
        )
    }

    const custom = (entry: Entry): ReactNode | undefined => {
        const rendered = renderEntry?.(entry)
        return rendered === undefined ? undefined : <Fragment key={entryKey(entry)}>{rendered}</Fragment>
    }

    // A truncated output is fetched in full the first time its call opens.
    const toggleTruncatedToolCall = (entry: ToolCallEntry) => {
        expansion.onToggleToolCall(entry.toolCall.id)
        if (!expansion.expandedToolCalls[entry.toolCall.id] && !outputs[entry.id]) loadFullOutput?.(entry)
    }

    const renderToolCall = (entry: ToolCallEntry, variant: 'row' | 'line'): ReactNode => {
        const rendered = custom(entry)
        if (rendered !== undefined) return rendered
        const output = outputs[entry.id]
        return (
            <ToolCallRow
                key={entryKey(entry)}
                entry={entry}
                variant={variant}
                testIdPrefix={testIdPrefix}
                isExpanded={expansion.expandedToolCalls[entry.toolCall.id] === true}
                // Only a truncated call needs its own handler; the rest share the stable toggle.
                onToggleToolCallExpanded={loadFullOutput && entry.toolCall.outputTruncated ? () => toggleTruncatedToolCall(entry) : expansion.onToggleToolCall}
                {...fullOutputProps(output)}
            />
        )
    }

    /** A subagent as an anchor where it was delegated to; its own entries read in its thread. */
    const renderSubagent = (block: Extract<TranscriptBlock<Entry>, { kind: 'subagent' }>): ReactNode => {
        const entry = block.item
        if (entry.kind !== 'tool_call') return null
        const rendered = custom(entry)
        if (rendered !== undefined) return rendered
        const id = block.toolCall.id
        return (
            <SubagentRow
                key={entryKey(entry)}
                entry={entry}
                name={threads?.name(id)}
                testIdPrefix={testIdPrefix}
                toolCount={Math.max(block.children.filter((child) => child.kind === 'tool_call').length, block.toolCall.toolUses ?? 0)}
                onOpen={threads ? () => threads.open(id) : undefined}
                onSplit={threads ? () => threads.open(id, true) : undefined}
            />
        )
    }

    const renderRow = (entry: Entry): ReactNode => {
        const rendered = custom(entry)
        if (rendered !== undefined) return rendered
        const key = entryKey(entry)
        switch (entry.kind) {
        case 'message':
            if (isThinkingEntry(entry)) {
                if (showThinking) {
                    return (
                        <ThinkingRow
                            key={key}
                            entry={entry}
                            formatConversationTimestamp={formatTimestamp}
                            isExpanded={expansion.expandedThinking[entry.id] !== false}
                            onToggleThinkingEntryExpanded={expansion.onToggleThinking}
                            testIdPrefix={testIdPrefix}
                        />
                    )
                }
                return <ThinkingIndicatorRow key={key} entry={entry} formatTimestamp={formatTimestamp} />
            }
            return (
                <MessageRow
                    key={key}
                    entry={entry}
                    enableCopy
                    formatConversationTimestamp={formatTimestamp}
                    attachmentUrl={attachmentUrl}
                    onRetryTurn={onRetryTurn}
                />
            )
        case 'plan':
            return <MessageRow key={key} entry={entry} formatConversationTimestamp={formatTimestamp} />
        case 'tool_call':
            return renderToolCall(entry, 'row')
        case 'final_separator':
            return <li key={key}><EventLine data-testid={`${testIdPrefix}-notice-row-${entry.id}`}>{entry.label}</EventLine></li>
        case 'mode_change':
            return (
                <li key={key}>
                    <EventLine data-testid={`${testIdPrefix}-mode-change-row-${entry.id}`}>
                        {entry.mode === 'plan' ? 'Switched to Plan mode' : 'Switched to Chat mode'}
                    </EventLine>
                </li>
            )
        case 'context_compaction':
            return <li key={key}><EventLine data-testid={`${testIdPrefix}-context-compaction-row-${entry.id}`}>{entry.content}</EventLine></li>
        case 'warning':
            return <li key={key}><EventLine data-testid={`${testIdPrefix}-warning-row-${entry.id}`} icon={<TriangleAlert className={statusTextClassName('warning')} />}>{entry.content}</EventLine></li>
        default:
            // Questions are only shown by surfaces that act on them.
            return null
        }
    }

    const renderBlocks = (blocks: TranscriptBlock<Entry>[]): ReactNode[] => blocks.map((block) => {
        if (block.kind === 'item') return renderRow(block.item)
        if (block.kind === 'subagent') return renderSubagent(block)
        const [first] = block.members
        if (block.members.length === 1 && first.item.kind === 'tool_call') {
            return renderToolCall(first.item, 'row')
        }
        return (
            <ToolCallGroupRow
                key={block.id}
                summary={block.summary}
                isExpanded={openGroups[block.id] === true}
                onToggle={() => setOpenGroups((current) => ({ ...current, [block.id]: !current[block.id] }))}
                testId={`${testIdPrefix}-tool-group-${first.toolCall.id}`}
            >
                {block.members.map((member) => member.item.kind === 'tool_call' ? renderToolCall(member.item, 'line') : null)}
            </ToolCallGroupRow>
        )
    })

    let offset = 0
    const mounted = parts.map((part) => {
        const skipped = Math.max(0, firstBlock - offset)
        offset += part.blocks.length
        return { ...part, skipped }
    }).filter(({ blocks, skipped }) => skipped === 0 || skipped < blocks.length)
    return (
        <HoldPlace firstId={firstId} listRef={listRef}>
            <ol ref={listRef} className={cn('flex min-w-0 flex-col', turns ? 'gap-5' : 'gap-3', className)} {...props}>
                {mounted.map(({ turn, blocks, skipped }) => {
                    if (turn?.kind === 'entry') return renderRow(turn.entry)
                    const rows = renderBlocks(blocks.slice(skipped))
                    if (!turn) return rows
                    return (
                        <li key={`turn:${turn.id}`} data-testid={`${testIdPrefix}-assistant-turn-${turn.id}`} className="flex min-w-0 flex-col gap-3">
                            {skipped === 0 ? (
                                <AssistantTurnHeader
                                    meta={[formatDate(turn.timestamp, now), turn.worked].filter(Boolean).join(' · ')}
                                    title={formatTimestamp(turn.timestamp)}
                                />
                            ) : null}
                            <ol className="flex min-w-0 flex-col gap-3 pl-8">{rows}</ol>
                        </li>
                    )
                })}
            </ol>
        </HoldPlace>
    )
}
