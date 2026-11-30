import type { ConversationSegmentResponse } from '@/lib/api/workspaceApi'
import type { TranscriptToolCall } from './SegmentRows'

// Transcript grammar: consecutive tool calls fold into one group ("Ran 6 commands · 2 failed").
// Everything else, thinking included, stays its own block and ends the group. A subagent call
// never folds: it is its own block holding its own conversation, every entry whose
// `parentCallId` names it (thinking, messages, tool calls, nested subagents); its thread groups them.
// The helper is generic over the consumer's entry type; `classify` says what each is.

export type TranscriptItemClass =
    | { kind: 'tool_call'; toolCall: TranscriptToolCall }
    | { kind: 'other'; parentCallId?: string | null }

export interface TranscriptToolCallNode<T> {
    item: T
    toolCall: TranscriptToolCall
}

export interface ToolGroupSummary {
    commands: number
    files: number
    tools: number
    failed: number
    running: boolean
    /** "Ran 3 commands, edited 2 files"; failures and the running state are reported separately. */
    label: string
}

export type TranscriptBlock<T> =
    | { kind: 'tool_group'; id: string; members: TranscriptToolCallNode<T>[]; summary: ToolGroupSummary }
    /** A subagent call; `children` are its own entries in order. */
    | { kind: 'subagent'; id: string; item: T; toolCall: TranscriptToolCall; children: T[] }
    | { kind: 'item'; item: T }

/** The shared row shape of a segment's tool call. */
export const toTranscriptToolCall = (toolCall: NonNullable<ConversationSegmentResponse['tool_call']>): TranscriptToolCall => ({
    id: toolCall.id,
    kind: toolCall.kind,
    status: toolCall.status,
    completionReason: toolCall.completion_reason ?? null,
    title: toolCall.title,
    command: toolCall.command ?? null,
    output: toolCall.output ?? null,
    outputSize: toolCall.output_size ?? null,
    outputTruncated: toolCall.output_truncated === true,
    filePaths: toolCall.file_paths,
    fileChanges: toolCall.file_changes,
    parentCallId: toolCall.parent_call_id ?? null,
    subagentType: toolCall.subagent_type ?? null,
    prompt: toolCall.prompt ?? null,
    progress: toolCall.summary ?? toolCall.progress ?? null,
    summary: toolCall.summary ?? null,
    outputArtifact: toolCall.output_artifact ?? null,
    toolUses: toolCall.tool_uses ?? null,
    model: toolCall.model ?? null,
    durationMs: toolCall.duration_ms ?? null,
    totalTokens: toolCall.total_tokens ?? null,
    lastToolName: toolCall.last_tool_name ?? null,
    runInBackground: toolCall.run_in_background === true,
})

export const plural = (count: number, noun: string) => `${count} ${noun}${count === 1 ? '' : 's'}`

export function summarizeToolGroup(toolCalls: readonly TranscriptToolCall[]): ToolGroupSummary {
    const commands = toolCalls.filter((call) => call.kind === 'command_execution').length
    const fileCalls = toolCalls.filter((call) => call.kind === 'file_change')
    // Files, not calls: one call can change several files and several calls the same one.
    const files = new Set(fileCalls.flatMap((call, index) => {
        const paths = call.fileChanges?.length ? call.fileChanges.map((change) => change.path) : call.filePaths
        return paths.length > 0 ? paths : [`call:${index}`]
    })).size
    const tools = toolCalls.length - commands - fileCalls.length
    const parts = [
        commands > 0 ? `ran ${plural(commands, 'command')}` : null,
        files > 0 ? `edited ${plural(files, 'file')}` : null,
        tools > 0 ? `used ${plural(tools, 'tool')}` : null,
    ].filter((part): part is string => part !== null)
    const label = parts.join(', ')
    return {
        commands,
        files,
        tools,
        failed: toolCalls.filter((call) => call.status === 'failed').length,
        running: toolCalls.some((call) => call.status === 'running'),
        label: label.charAt(0).toUpperCase() + label.slice(1),
    }
}

/** A subagent's final reply: its output, else its summary; none while it runs. */
export const subagentReply = (toolCall: TranscriptToolCall): string | null => {
    if (toolCall.status === 'running') return null
    return [toolCall.output, toolCall.summary].find((text) => text?.trim()) ?? null
}

/** A transcript split by who said it: the main conversation's own items, and each subagent's. */
export interface SubagentTree<T> {
    topLevel: T[]
    /** By subagent call id, its own items in transcript order. */
    childrenOf: Map<string, T[]>
}

const parentOf = (classified: TranscriptItemClass) => (
    (classified.kind === 'tool_call' ? classified.toolCall.parentCallId : classified.parentCallId) ?? null
)

/**
 * Resolves every item's subagent over the whole transcript, whatever the order its rows
 * arrived in. Only items naming no subagent are the main conversation's: one whose subagent
 * has yet to arrive, or lies outside the loaded history, waits out of view until it loads.
 * A subagent is its first call with that id; a repeat of the id is dropped, not shown twice.
 */
export function subagentTree<T>(items: readonly T[], classify: (item: T) => TranscriptItemClass): SubagentTree<T> {
    const classes = items.map(classify)
    const tree: SubagentTree<T> = { topLevel: [], childrenOf: new Map() }
    const repeats = new Set<number>()
    classes.forEach((classified, index) => {
        if (classified.kind !== 'tool_call' || classified.toolCall.kind !== 'subagent') return
        if (tree.childrenOf.has(classified.toolCall.id)) repeats.add(index)
        else tree.childrenOf.set(classified.toolCall.id, [])
    })
    classes.forEach((classified, index) => {
        if (repeats.has(index)) return
        const parent = parentOf(classified)
        if (!parent) tree.topLevel.push(items[index])
        else tree.childrenOf.get(parent)?.push(items[index])
    })
    return tree
}

/**
 * Groups items of one conversation, each subagent among them taking its own items from `childrenOf`.
 * It does not descend into them, so ids that repeat or cycle cannot recurse.
 */
export function groupBlocks<T>(items: readonly T[], classify: (item: T) => TranscriptItemClass, childrenOf: ReadonlyMap<string, readonly T[]>): TranscriptBlock<T>[] {
    const blocks: TranscriptBlock<T>[] = []
    let open: TranscriptToolCallNode<T>[] | null = null
    const closeGroup = () => {
        if (!open) return
        blocks.push({ kind: 'tool_group', id: `tool-group:${open[0].toolCall.id}`, members: open, summary: summarizeToolGroup(open.map((member) => member.toolCall)) })
        open = null
    }
    for (const item of items) {
        const classified = classify(item)
        if (classified.kind !== 'tool_call') {
            closeGroup()
            blocks.push({ kind: 'item', item })
        } else if (classified.toolCall.kind === 'subagent') {
            closeGroup()
            blocks.push({ kind: 'subagent', id: classified.toolCall.id, item, toolCall: classified.toolCall, children: [...(childrenOf.get(classified.toolCall.id) ?? [])] })
        } else {
            open ??= []
            open.push({ item, toolCall: classified.toolCall })
        }
    }
    closeGroup()
    return blocks
}

export function groupTranscript<T>(items: readonly T[], classify: (item: T) => TranscriptItemClass): TranscriptBlock<T>[] {
    const { topLevel, childrenOf } = subagentTree(items, classify)
    return groupBlocks(topLevel, classify, childrenOf)
}
