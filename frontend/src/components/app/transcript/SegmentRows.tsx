import { memo, type ComponentProps, type ReactNode } from 'react'
import { ClaudeCodeReconnect } from '@/features/settings/ClaudeCodeConnectionSettings'
import { CodexReconnect } from '@/features/settings/CodexConnectionSettings'
import { isClaudeCodeAuthError } from '@/features/settings/services/claudeCodeConnection'
import { isCodexAuthError } from '@/features/settings/services/codexConnection'
import { ChevronRight, FileText, Play, Terminal } from 'lucide-react'
import { ProjectConversationMarkdown } from '@/features/projects/components/ProjectConversationMarkdown'
import { formatAttachmentSize } from '@/features/projects/hooks/useComposerAttachments'
import { Button } from '@/components/ui/button'
import { DiffBlock } from '@/components/app/diff-block'
import type { ToolCallFileChange } from '@/lib/api/conversationsApi'
import { cn } from '@/lib/utils'
import { formatCompactCount } from '@/features/runs/model/runOverviewModel'
import { formatElapsed } from '@/features/runs/model/shared'
import { StatusDot, statusTextClassName, type StatusTone } from '../status'
import { stripShellWrapper } from './displayCommand'
import { plural, subagentReply, type ToolGroupSummary } from './groupTranscript'
import { TranscriptCopyButton } from './TranscriptCopyButton'

// Shared presentational rows for agent transcripts. A chat turn, a mission log and a
// run node are the same activity — inference, tool calls, and thinking interspersed —
// so all three surfaces render these rows; interactivity that only makes sense in one
// surface (lazy tool-output fetches, flow run request review) arrives through optional props.
//
// Grammar: consecutive tool calls fold into a ToolCallGroupRow (see groupTranscript.ts)
// whose expanded body lists each call as a compact ToolCallRow variant="line"; thinking
// follows the Show thinking preference and its ShowThinkingToggle; assistant turns open with an
// AssistantTurnHeader; things that happen to a mission or chat are EventLines or RunCards.

export type SurfaceTone = 'neutral' | 'info' | 'success' | 'warning' | 'danger'

/** A small bordered status word in the tone's colour (sentence case, no tracking). */
export const getSurfaceToneClassName = (tone: SurfaceTone) => (
    `rounded-md border border-border px-1.5 py-0.5 text-xs font-medium ${statusTextClassName(tone)}`
)

export interface TranscriptToolCall {
    id: string
    kind: 'command_execution' | 'file_change' | 'dynamic_tool' | 'subagent'
    status: 'running' | 'completed' | 'failed' | 'yielded'
    completionReason?: string | null
    title: string
    command?: string | null
    output?: string | null
    outputSize?: number | null
    outputTruncated?: boolean
    /** Where a truncated output is stored in full, relative to its transcript's store. */
    outputArtifact?: string | null
    filePaths: string[]
    fileChanges?: ToolCallFileChange[]
    /** The subagent call this call was made under; it renders nested there. */
    parentCallId?: string | null
    subagentType?: string | null
    prompt?: string | null
    /** A subagent's latest progress, or its final summary. */
    progress?: string | null
    /** A finished subagent's own summary of its work. */
    summary?: string | null
    /** The subagent's own count of its tool calls, which may exceed the calls received. */
    toolUses?: number | null
    model?: string | null
    durationMs?: number | null
    totalTokens?: number | null
    /** The tool a running subagent used last. */
    lastToolName?: string | null
    runInBackground?: boolean
}


export interface TranscriptAttachment {
    id: string
    filename: string
    media_type: string
    size_bytes: number
}

export interface TranscriptMessageEntry {
    id: string
    /** The assistant turn this entry belongs to. */
    turnId?: string
    role: 'user' | 'assistant'
    content: string
    timestamp: string
    status: string
    error?: string | null
    presentation?: 'default' | 'thinking'
    attachments?: TranscriptAttachment[]
}

const INLINE_IMAGE_TYPES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp']

/** A sent message's files: image previews and download links. */
function MessageAttachments({
    attachments,
    attachmentUrl,
}: {
    attachments: TranscriptAttachment[]
    attachmentUrl: (attachmentId: string) => string
}) {
    return (
        <ul aria-label="Attachments" data-testid="message-attachments" className="mt-1.5 flex flex-wrap gap-2">
            {attachments.map((attachment) => {
                const url = attachmentUrl(attachment.id)
                return (
                    <li key={attachment.id} className="min-w-0">
                        {INLINE_IMAGE_TYPES.includes(attachment.media_type) ? (
                            <a href={url} target="_blank" rel="noreferrer" title={attachment.filename}>
                                <img src={url} alt={attachment.filename} loading="lazy" className="max-h-48 max-w-full rounded-md border border-border object-contain" />
                            </a>
                        ) : (
                            <a
                                href={url}
                                download={attachment.filename}
                                className="inline-flex max-w-full items-center gap-1.5 rounded-md border border-border bg-background px-2 py-1 text-xs underline-offset-2 hover:underline"
                            >
                                <FileText aria-hidden="true" className="size-3.5 shrink-0" />
                                <span className="truncate">{attachment.filename}</span>
                                <span className="shrink-0 text-muted-foreground">{formatAttachmentSize(attachment.size_bytes)}</span>
                            </a>
                        )}
                    </li>
                )
            })}
        </ul>
    )
}

export interface TranscriptToolCallEntry {
    id: string
    timestamp: string
    toolCall: TranscriptToolCall
}

export const getToolCallStatusPresentation = (status: 'running' | 'completed' | 'failed' | 'yielded') => {
    if (status === 'running') {
        return { label: 'Running', tone: 'info' as const }
    }
    if (status === 'failed') {
        return { label: 'Failed', tone: 'danger' as const }
    }
    if (status === 'yielded') {
        return { label: 'Yielded', tone: 'neutral' as const }
    }
    return { label: 'Completed', tone: 'success' as const }
}

export const summarizeToolCallDetail = (toolCall: TranscriptToolCall): string | null => {
    if (toolCall.command) {
        return toolCall.command
    }
    if (toolCall.filePaths.length > 0) {
        return toolCall.filePaths[0]
    }
    if (toolCall.progress) {
        return toolCall.progress
    }
    if (toolCall.output) {
        return toolCall.output.split(/\r?\n/, 1)[0]?.trim() || null
    }
    return null
}

export const parseThinkingSummaryContent = (content: string): { heading: string | null; details: string } => {
    const trimmed = content.trim()
    const headingMatch = trimmed.match(/^\*\*(.+?)\*\*(?:\s*[\r\n]+|\s+|$)/)
    if (!headingMatch) {
        return {
            heading: null,
            details: content,
        }
    }
    const heading = headingMatch[1]?.trim() || null
    const details = trimmed.slice(headingMatch[0].length).trim()
    return { heading, details }
}

const FILE_CHANGE_LABELS: Record<NonNullable<ToolCallFileChange['kind']>, string> = {
    add: 'Added',
    delete: 'Deleted',
    update: 'Updated',
    move: 'Moved',
}

/** The expanded body of a tool call: the full command, touched files, their diffs and output. */
function ToolCallDetails({
    entry,
    fullOutput,
    isLoadingFullOutput,
    loadFullOutputError,
    className,
}: {
    entry: TranscriptToolCallEntry
    fullOutput: string | null
    isLoadingFullOutput: boolean
    loadFullOutputError: string | null
    className?: string
}) {
    const displayedOutput = fullOutput ?? entry.toolCall.output
    const hasPreviewOnly = entry.toolCall.outputTruncated === true && fullOutput === null
    const fileChanges = entry.toolCall.fileChanges ?? []
    // Older ACP execute segments stored the full command only in `title`.
    const displayedCommand = entry.toolCall.command
        ?? (entry.toolCall.kind === 'command_execution' && entry.toolCall.title.trim() ? entry.toolCall.title : null)
    const showFullTitle = !displayedCommand && (entry.toolCall.title.includes('\n') || entry.toolCall.title.length > 120)
    // A path a diff below already names is not listed again.
    const filePaths = entry.toolCall.filePaths.filter((path) => !fileChanges.some((change) => change.path === path || change.move_from === path))
    return (
        <div className={cn('mt-1.5 mb-2 space-y-2', className)}>
            {entry.toolCall.prompt ? (
                <p className="whitespace-pre-wrap break-words rounded-md bg-muted px-2 py-1 text-xs text-foreground [overflow-wrap:anywhere]">
                    {entry.toolCall.prompt}
                </p>
            ) : null}
            {displayedCommand ? (
                <p className="whitespace-pre-wrap break-words rounded-md bg-muted px-2 py-1 font-mono text-xs text-foreground [overflow-wrap:anywhere]">
                    {displayedCommand}
                </p>
            ) : showFullTitle ? (
                <p className="whitespace-pre-wrap break-words rounded-md bg-muted px-2 py-1 text-xs text-foreground [overflow-wrap:anywhere]">
                    {entry.toolCall.title}
                </p>
            ) : null}
            {filePaths.length > 0 ? (
                <ul className="space-y-1">
                    {filePaths.map((path) => (
                        <li key={path} className="break-words font-mono text-xs text-muted-foreground [overflow-wrap:anywhere]">
                            {path}
                        </li>
                    ))}
                </ul>
            ) : null}
            {fileChanges.length > 0 ? (
                <ul className="space-y-2">
                    {fileChanges.map((change, index) => (
                        <li key={index} className="space-y-1">
                            <p className="flex flex-wrap items-center gap-1.5 break-words font-mono text-xs text-muted-foreground [overflow-wrap:anywhere]">
                                {change.kind ? <span className={cn(getSurfaceToneClassName('neutral'), 'font-sans')}>{FILE_CHANGE_LABELS[change.kind]}</span> : null}
                                <span>{change.move_from ? `${change.move_from} → ${change.path}` : change.path}</span>
                            </p>
                            {change.truncated ? <p className="text-xs text-muted-foreground">Preview truncated</p> : null}
                            {change.diff ? <DiffBlock diff={change.diff} label={`Diff of ${change.path}`} className="max-h-60" /> : null}
                        </li>
                    ))}
                </ul>
            ) : null}
            {displayedOutput ? (
                <pre className="max-h-40 max-w-full overflow-x-hidden overflow-y-auto whitespace-pre-wrap break-words rounded-md bg-muted px-2 py-1 font-mono text-xs text-muted-foreground [overflow-wrap:anywhere]">
                    {displayedOutput}
                </pre>
            ) : null}
            {hasPreviewOnly || isLoadingFullOutput || loadFullOutputError ? (
                <p className="text-xs text-muted-foreground">
                    {isLoadingFullOutput
                        ? 'Loading full output...'
                        : loadFullOutputError
                            ? loadFullOutputError
                            : `Showing preview${entry.toolCall.outputSize ? ` of ${entry.toolCall.outputSize.toLocaleString()} bytes` : ''}.`}
                </p>
            ) : null}
        </div>
    )
}

/**
 * One tool call. `variant="row"` (default) is the standalone chevron row; `variant="line"`
 * is the compact monospace line inside an expanded ToolCallGroupRow. Both show the
 * command without its shell wrapper, keep the full command in the tooltip and the
 * expanded body, and mark anything that did not simply complete. A subagent call renders
 * as a SubagentRow instead.
 */
export const ToolCallRow = memo(function ToolCallRow({
    entry,
    fullOutput = null,
    isLoadingFullOutput = false,
    isExpanded,
    loadFullOutputError = null,
    onToggleToolCallExpanded,
    testIdPrefix = 'project',
    variant = 'row',
}: {
    entry: TranscriptToolCallEntry
    fullOutput?: string | null
    isLoadingFullOutput?: boolean
    isExpanded: boolean
    loadFullOutputError?: string | null
    onToggleToolCallExpanded: (toolCallId: string) => void
    testIdPrefix?: string
    variant?: 'row' | 'line'
}) {
    const statusPresentation = getToolCallStatusPresentation(entry.toolCall.status)
    const command = entry.toolCall.command
        ?? (entry.toolCall.kind === 'command_execution' && entry.toolCall.title.trim() ? entry.toolCall.title : null)
    const summaryDetail = command
        ? stripShellWrapper(command)
        : summarizeToolCallDetail(entry.toolCall)
    const isCommand = entry.toolCall.kind === 'command_execution' && Boolean(command)
    const statusMark = entry.toolCall.status === 'completed' ? null : (
        <span className={`shrink-0 font-sans ${statusTextClassName(statusPresentation.tone)}`}>
            {statusPresentation.label}
        </span>
    )
    const details = isExpanded ? (
        <ToolCallDetails
            entry={entry}
            fullOutput={fullOutput}
            isLoadingFullOutput={isLoadingFullOutput}
            loadFullOutputError={loadFullOutputError}
            className={variant === 'row' ? 'pl-5' : undefined}
        />
    ) : null

    if (variant === 'line') {
        return (
            <li className="min-w-0">
                <button
                    type="button"
                    data-testid={`${testIdPrefix}-tool-call-toggle-${entry.toolCall.id}`}
                    aria-expanded={isExpanded}
                    title={command ?? entry.toolCall.title}
                    onClick={() => onToggleToolCallExpanded(entry.toolCall.id)}
                    className="flex w-full min-w-0 items-center gap-2.5 rounded-sm text-left font-mono text-xs leading-6 text-foreground/80 outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
                >
                    {isCommand ? null : (
                        <span className="min-w-0 max-w-[60%] truncate font-sans text-muted-foreground">{entry.toolCall.title}</span>
                    )}
                    <span className="min-w-0 flex-1 truncate">
                        {summaryDetail ?? (entry.toolCall.status === 'running' ? '' : 'No additional details')}
                    </span>
                    {statusMark}
                </button>
                {details}
            </li>
        )
    }

    return (
        <li className="min-w-0">
            <button
                type="button"
                data-testid={`${testIdPrefix}-tool-call-toggle-${entry.toolCall.id}`}
                aria-expanded={isExpanded}
                title={command ?? entry.toolCall.title}
                onClick={() => onToggleToolCallExpanded(entry.toolCall.id)}
                className="group flex w-full min-w-0 items-center gap-2 text-left text-xs"
            >
                <ChevronRight className={`h-3 w-3 shrink-0 text-muted-foreground/50 transition-transform ${isExpanded ? 'rotate-90' : ''}`} />
                {isCommand ? null : (
                    <span className="min-w-0 max-w-[60%] truncate text-muted-foreground">{entry.toolCall.title}</span>
                )}
                <span className="min-w-0 flex-1 truncate font-mono text-muted-foreground group-hover:text-foreground">
                    {summaryDetail ?? (entry.toolCall.status === 'running' ? '' : 'No additional details')}
                </span>
                {statusMark}
            </button>
            {details}
        </li>
    )
})

/**
 * "Ran 6 commands · 2 failed" with a chevron; when expanded, renders its children (the
 * calls as `<ToolCallRow variant="line">`, and thinking rows when shown) in a muted well.
 * A group with a running call also says "Running…".
 */
export function ToolCallGroupRow({
    summary,
    isExpanded,
    onToggle,
    testId,
    className,
    children,
}: {
    summary: ToolGroupSummary
    isExpanded: boolean
    onToggle: () => void
    testId?: string
    className?: string
    children?: ReactNode
}) {
    return (
        <li className={cn('min-w-0', className)}>
            <button
                type="button"
                data-testid={testId}
                aria-expanded={isExpanded}
                onClick={onToggle}
                className="inline-flex h-7.5 max-w-full items-center gap-2 rounded-lg border border-border bg-background px-2.5 text-xs text-muted-foreground outline-none transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
            >
                <Terminal aria-hidden="true" className="size-3.5 shrink-0" />
                <span className="truncate">{summary.label}</span>
                {summary.failed > 0 ? <span className="shrink-0 text-destructive">· {summary.failed} failed</span> : null}
                {summary.running ? <span className="shrink-0 text-info">· Running…</span> : null}
                <ChevronRight aria-hidden="true" className={cn('size-3.5 shrink-0 transition-transform', isExpanded && 'rotate-90')} />
            </button>
            {isExpanded ? (
                <ul className="mt-2 flex min-w-0 flex-col gap-0.5 rounded-lg bg-muted px-3 py-2">{children}</ul>
            ) : null}
        </li>
    )
}

/** A subagent's facts for its header: "4 tool calls · 1m 05s · 12k tokens · haiku · background". */
export const subagentStats = (toolCall: TranscriptToolCall, toolCount: number): string[] => [
    toolCount > 0 ? plural(toolCount, 'tool call') : null,
    toolCall.durationMs ? formatElapsed(toolCall.durationMs) : null,
    toolCall.totalTokens ? `${formatCompactCount(toolCall.totalTokens)} tokens` : null,
    toolCall.model || null,
    toolCall.runInBackground ? 'background' : null,
].filter((part): part is string => part !== null)

/** A running subagent's latest step. */
export const subagentLiveStatus = (toolCall: TranscriptToolCall): string => (
    toolCall.progress || (toolCall.lastToolName ? `Using ${toolCall.lastToolName}` : 'Working…')
)

/** The subagent's status dot: pulsing while it runs. */
export function SubagentStatusDot({ status }: { status: TranscriptToolCall['status'] }) {
    return <StatusDot tone={getToolCallStatusPresentation(status).tone} className={status === 'running' ? 'animate-pulse' : undefined} />
}

/**
 * A finished subagent's reply as Markdown with a copy button. A preview of a longer output
 * offers the rest; a reply that repeats its last message shows once, though a preview keeps
 * its control until the full reply can be compared.
 */
export function SubagentReply({
    toolCall,
    lastMessage = null,
    fullOutput = null,
    isLoadingFullOutput = false,
    loadFullOutputError = null,
    onLoadFullOutput,
    testId,
}: {
    toolCall: TranscriptToolCall
    lastMessage?: string | null
    fullOutput?: string | null
    isLoadingFullOutput?: boolean
    loadFullOutputError?: string | null
    onLoadFullOutput?: () => void
    testId?: string
}) {
    const reply = fullOutput ?? subagentReply(toolCall)
    if (!reply) return null
    const isPreview = toolCall.outputTruncated === true && fullOutput === null && reply === toolCall.output
    const repeats = reply.trim() === lastMessage?.trim()
    if (repeats && !isPreview) return null
    return (
        <div data-testid={testId} className="group relative min-w-0 max-w-[72ch] text-foreground">
            {repeats ? null : (
                <>
                    <div className="absolute -top-1 right-0 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
                        <TranscriptCopyButton label="Copy subagent reply" text={reply} />
                    </div>
                    <ProjectConversationMarkdown content={reply} enableCodeCopy />
                </>
            )}
            {isPreview ? (
                <p className="mt-1 flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                    {isLoadingFullOutput
                        ? 'Loading full output...'
                        : loadFullOutputError
                            ?? `Showing preview${toolCall.outputSize ? ` of ${toolCall.outputSize.toLocaleString()} bytes` : ''}.`}
                    {onLoadFullOutput && !isLoadingFullOutput ? (
                        <Button type="button" variant="link" size="xs" className="h-auto p-0" onClick={onLoadFullOutput}>
                            {loadFullOutputError ? 'Retry' : 'Show full output'}
                        </Button>
                    ) : null}
                </p>
            ) : null}
        </div>
    )
}

/**
 * A subagent as an open conversation inline in the transcript: no card, a hairline spine on
 * the left, a compact header, its delegated prompt as a quiet brief, its own entries
 * (`children`, rendered by the transcript) and its final reply as Markdown. Open by default;
 * the chevron folds it. `onOpen`/`onSplit` show it as a full conversation beside or instead of the main one.
 */
export function SubagentRow({
    entry,
    toolCount,
    isOpen,
    onToggle,
    lastMessage = null,
    fullOutput = null,
    isLoadingFullOutput = false,
    loadFullOutputError = null,
    onLoadFullOutput,
    onOpen,
    onSplit,
    testIdPrefix = 'project',
    children,
}: {
    entry: TranscriptToolCallEntry
    /** Its tool calls: the reported count or the calls received, whichever is more. */
    toolCount: number
    isOpen: boolean
    onToggle: () => void
    /** Its last message; a reply that only repeats it is not shown twice. */
    lastMessage?: string | null
    fullOutput?: string | null
    isLoadingFullOutput?: boolean
    loadFullOutputError?: string | null
    onLoadFullOutput?: () => void
    onOpen?: () => void
    onSplit?: () => void
    testIdPrefix?: string
    children?: ReactNode
}) {
    const { toolCall } = entry
    const running = toolCall.status === 'running'
    const status = getToolCallStatusPresentation(toolCall.status)
    const stats = subagentStats(toolCall, toolCount)
    const hasChildren = Array.isArray(children) ? children.length > 0 : Boolean(children)
    return (
        <li
            data-testid={`${testIdPrefix}-subagent-${toolCall.id}`}
            data-status={toolCall.status}
            className={cn('min-w-0 border-l-2 pl-3', running ? 'border-info/50' : 'border-border')}
        >
            <div className="flex min-w-0 items-center gap-2 text-xs">
                <button
                    type="button"
                    data-testid={`${testIdPrefix}-subagent-toggle-${toolCall.id}`}
                    aria-expanded={isOpen}
                    aria-label={`${isOpen ? 'Fold' : 'Unfold'} subagent ${toolCall.title}`}
                    onClick={onToggle}
                    className="flex min-w-0 flex-1 items-center gap-2 rounded-sm text-left outline-none focus-visible:ring-2 focus-visible:ring-ring"
                >
                    <SubagentStatusDot status={toolCall.status} />
                    {toolCall.subagentType ? <span className="shrink-0 font-medium text-foreground">{toolCall.subagentType}</span> : null}
                    <span className="min-w-0 truncate text-foreground/80" title={toolCall.title}>{toolCall.title}</span>
                    {stats.length > 0 ? <span className="min-w-0 shrink truncate text-muted-foreground">{stats.join(' · ')}</span> : null}
                    {toolCall.status === 'completed' || running ? null : (
                        <span className={cn('shrink-0', statusTextClassName(status.tone))}>{status.label}</span>
                    )}
                    <ChevronRight aria-hidden="true" className={cn('size-3 shrink-0 text-muted-foreground/60 transition-transform', isOpen && 'rotate-90')} />
                </button>
                {onOpen ? (
                    <Button type="button" variant="ghost" size="xs" data-testid={`${testIdPrefix}-subagent-open-${toolCall.id}`} onClick={onOpen} className="shrink-0 text-muted-foreground">
                        Open
                    </Button>
                ) : null}
                {onSplit ? (
                    <Button type="button" variant="ghost" size="xs" data-testid={`${testIdPrefix}-subagent-split-${toolCall.id}`} onClick={onSplit} className="hidden shrink-0 text-muted-foreground @3xl/threads:inline-flex">
                        Split
                    </Button>
                ) : null}
            </div>
            {isOpen ? (
                <div className="mt-2 flex min-w-0 flex-col gap-3">
                    {toolCall.prompt ? (
                        <div data-testid={`${testIdPrefix}-subagent-prompt-${toolCall.id}`} className="max-w-[72ch] text-sm text-muted-foreground">
                            <ProjectConversationMarkdown content={toolCall.prompt} />
                        </div>
                    ) : null}
                    {hasChildren ? <ol className="flex min-w-0 flex-col gap-3">{children}</ol> : null}
                    {running ? (
                        <p data-testid={`${testIdPrefix}-subagent-live-${toolCall.id}`} className="text-xs italic text-muted-foreground">{subagentLiveStatus(toolCall)}</p>
                    ) : null}
                    <SubagentReply
                        toolCall={toolCall}
                        lastMessage={lastMessage}
                        fullOutput={fullOutput}
                        isLoadingFullOutput={isLoadingFullOutput}
                        loadFullOutputError={loadFullOutputError}
                        onLoadFullOutput={onLoadFullOutput}
                        testId={`${testIdPrefix}-subagent-reply-${toolCall.id}`}
                    />
                </div>
            ) : null}
        </li>
    )
}

/** The per-transcript toggle that reveals thinking rows; its label names what a click does. */
export function ShowThinkingToggle({
    pressed,
    onPressedChange,
    className,
    ...props
}: Omit<ComponentProps<typeof Button>, 'onClick' | 'children'> & { pressed: boolean; onPressedChange: (next: boolean) => void }) {
    return (
        <Button
            type="button"
            variant="ghost"
            size="xs"
            onClick={() => onPressedChange(!pressed)}
            className={cn('text-muted-foreground', pressed && 'text-foreground', className)}
            {...props}
        >
            {pressed ? 'Hide thinking' : 'Show thinking'}
        </Button>
    )
}

/** The Spark mark: the app icon at 22px. */
export function SparkMark({ className }: { className?: string }) {
    return (
        <img
            src="/assets/spark-app-icon.png"
            alt=""
            aria-hidden="true"
            width={22}
            height={22}
            className={cn('size-5.5 shrink-0 rounded-md', className)}
        />
    )
}

/** Opens an assistant turn: the mark, "Spark", and muted meta such as "Oct 1 · worked 39s". */
export function AssistantTurnHeader({ meta, className, ...props }: ComponentProps<'div'> & { meta?: ReactNode }) {
    return (
        <div className={cn('flex items-center gap-2', className)} {...props}>
            <SparkMark />
            <span className="text-sm font-semibold text-foreground">Spark</span>
            {meta ? <span className="truncate text-xs text-muted-foreground">{meta}</span> : null}
        </div>
    )
}

/**
 * A quiet line for something that happened to a mission or chat (started, a run ended,
 * a mode change). Wrap it in the list's `<li>`. Links and `<b>` inside read in the
 * foreground colour so the subject stands out from the verb.
 */
/** A message sent while a turn ran: queued behind it, delivered into it, or not sent. */
export const messageDelivery = (entry: Pick<TranscriptMessageEntry, 'role' | 'status' | 'error'>): string | null => entry.role !== 'user' ? null
    : entry.status === 'queued' ? 'Queued · starts when the current turn ends'
        : entry.status === 'delivered' ? 'Sent into the running turn'
            : entry.status === 'delivery_pending' ? 'Sending into the running turn…'
                : entry.status === 'failed' ? (entry.error || 'Not sent')
                    : null

export function EventLine({
    icon,
    at,
    className,
    children,
    ...props
}: ComponentProps<'div'> & { icon?: ReactNode; at?: ReactNode }) {
    return (
        <div className={cn('flex min-w-0 items-center gap-2.5 py-1 text-xs text-muted-foreground', className)} {...props}>
            <span aria-hidden="true" className="flex size-4 shrink-0 items-center justify-center [&_svg]:size-3.5">{icon}</span>
            <span className="min-w-0 flex-1 truncate [&_a]:text-foreground [&_a:hover]:underline [&_b]:font-normal [&_b]:text-foreground">{children}</span>
            {at ? <span className="shrink-0 tabular-nums">{at}</span> : null}
        </div>
    )
}

/** An event line's detail under it, in full: a run's failure reason, a question, a message's text. */
export function EventDetail({ children }: { children: ReactNode }) {
    return <p className="ml-6.5 whitespace-pre-wrap border-l border-border pl-3 text-sm text-muted-foreground [overflow-wrap:anywhere]">{children}</p>
}

/**
 * A launched run as a bordered card: run icon, kicker ("Launched run · Implement
 * Change"), the title (pass the surface's own link), and live status with duration.
 * Wrap it in the list's `<li>`.
 */
export function RunCard({
    kicker,
    title,
    tone,
    status,
    duration,
    className,
    ...props
}: Omit<ComponentProps<'div'>, 'title'> & { kicker: ReactNode; title: ReactNode; tone: StatusTone; status: ReactNode; duration?: ReactNode }) {
    return (
        <div className={cn('flex items-center gap-3 rounded-xl border border-border bg-background px-3 py-2.5', className)} {...props}>
            <span aria-hidden="true" className="flex size-7 shrink-0 items-center justify-center rounded-lg bg-muted text-primary">
                <Play className="size-3.5" />
            </span>
            <span className="flex min-w-0 flex-1 flex-col">
                <span className="truncate text-xs text-muted-foreground">{kicker}</span>
                <span className="truncate text-sm font-medium text-foreground [&_a]:text-foreground [&_a:hover]:underline">{title}</span>
            </span>
            <span className={cn('inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap text-xs', statusTextClassName(tone))}>
                <StatusDot tone={tone} className="size-1.5" />
                {status}
                {duration ? <span className="text-muted-foreground"> · {duration}</span> : null}
            </span>
        </div>
    )
}

export const ThinkingRow = memo(function ThinkingRow({
    entry,
    formatConversationTimestamp,
    isExpanded,
    onToggleThinkingEntryExpanded,
    testIdPrefix = 'project',
}: {
    entry: TranscriptMessageEntry
    formatConversationTimestamp: (value: string) => string
    isExpanded: boolean
    onToggleThinkingEntryExpanded: (entryId: string) => void
    testIdPrefix?: string
}) {
    const parsedThinking = parseThinkingSummaryContent(entry.content)
    const heading = parsedThinking.heading || 'Thinking'
    const details = parsedThinking.details
    const isExpandable = details.length > 0

    return (
        <li className="min-w-0 font-sans text-xs text-muted-foreground" title={formatConversationTimestamp(entry.timestamp)}>
            {isExpandable ? (
                <button
                    type="button"
                    data-testid={`${testIdPrefix}-thinking-toggle-${entry.id}`}
                    aria-expanded={isExpanded}
                    onClick={() => onToggleThinkingEntryExpanded(entry.id)}
                    className="max-w-full truncate text-left italic hover:text-foreground"
                >
                    {heading}
                </button>
            ) : (
                <p className="italic">{heading}</p>
            )}
            {isExpanded && details ? (
                <div className="mt-1 mb-2 border-l border-border pl-3 text-sm">
                    <ProjectConversationMarkdown content={details} />
                </div>
            ) : null}
        </li>
    )
})

export const MessageRow = memo(function MessageRow({
    entry,
    enableCopy = false,
    formatConversationTimestamp,
    attachmentUrl,
    onRetryTurn,
}: {
    entry: TranscriptMessageEntry
    enableCopy?: boolean
    formatConversationTimestamp: (value: string) => string
    /** Where a message's attachments download from; without it they are not shown. */
    attachmentUrl?: (attachmentId: string) => string
    /** Resends a failed turn's message; without it failed turns offer no retry. */
    onRetryTurn?: (turnId: string) => void
}) {
    const shouldRenderAssistantMarkdown =
        entry.role === 'assistant'
        && entry.presentation !== 'thinking'
        && entry.status !== 'failed'
        && (entry.status === 'complete' || entry.content.trim().length > 0)
    const literalContent =
        entry.role === 'assistant' && entry.status !== 'complete' && !entry.content.trim()
            ? entry.status === 'failed'
                ? (entry.error || 'Response failed.')
                : 'Thinking...'
            : entry.content
    const needsCodexLogin = entry.role === 'assistant' && entry.status === 'failed'
        && isCodexAuthError(entry.error || entry.content)
    const needsClaudeLogin = entry.role === 'assistant' && entry.status === 'failed'
        && isClaudeCodeAuthError(entry.error || entry.content)
    // A sign-in failure reads as what to do, not the CLI's raw text.
    const failureText = (text: string) => needsCodexLogin && isCodexAuthError(text)
        ? 'Your Codex connection needs sign-in. Your conversation is saved.'
        : needsClaudeLogin && isClaudeCodeAuthError(text)
            ? 'Claude Code needs sign-in. Your conversation is saved.' : text
    // A failed turn's error shows below the partial answer it wrote, unless that answer is the error.
    const partialAnswerError = entry.role === 'assistant' && entry.status === 'failed' && entry.content.trim() && entry.error?.trim()
        && failureText(entry.error.trim()) !== failureText(entry.content.trim())
        ? failureText(entry.error.trim()) : null
    const turnId = entry.turnId
    const retry = entry.role === 'assistant' && entry.status === 'failed' && turnId && onRetryTurn
        ? () => onRetryTurn(turnId) : undefined
    const delivery = messageDelivery(entry)
    const canCopy = enableCopy && (
        (entry.role === 'user' && entry.content.length > 0)
        || (
            entry.role === 'assistant'
            && entry.status === 'complete'
            && entry.presentation !== 'thinking'
            && entry.content.length > 0
        )
    )

    return (
        <li className={`flex min-w-0 ${entry.role === 'user' ? 'justify-end' : 'justify-start'}`}>
            <div
                title={formatConversationTimestamp(entry.timestamp)}
                className={`group relative min-w-0 ${
                    entry.role === 'user'
                        ? 'max-w-[80%] rounded-xl rounded-br-sm bg-accent px-3.5 py-2.5 text-foreground'
                        : entry.presentation === 'thinking'
                            ? 'max-w-[72ch] text-muted-foreground'
                            : entry.status === 'failed'
                                ? 'max-w-[72ch] text-destructive'
                                : 'max-w-[72ch] text-foreground'
                }`}
            >
                {canCopy ? (
                    <div className="absolute -top-1 right-0 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
                        <TranscriptCopyButton label="Copy message" text={entry.content} />
                    </div>
                ) : null}
                <span className="sr-only">{entry.role === 'user' ? 'You' : entry.presentation === 'thinking' ? 'Thinking' : 'Spark'}: </span>
                {shouldRenderAssistantMarkdown ? (
                    <ProjectConversationMarkdown content={entry.content} enableCodeCopy={enableCopy && entry.status === 'complete'} />
                ) : entry.role === 'user' && entry.content.trim() ? (
                    // As typed: every character, line and indent kept, its code and math formatted, flush with the bubble's edges.
                    <div className="[&_.conversation-markdown>:first-child]:mt-0 [&_.conversation-markdown>:last-child]:mb-0">
                        <ProjectConversationMarkdown content={entry.content} typed />
                    </div>
                ) : literalContent ? (
                    <p
                        className={`whitespace-pre-wrap text-sm leading-6 [overflow-wrap:anywhere] ${
                            entry.presentation === 'thinking' ? 'italic' : ''
                        }`}
                    >
                        {failureText(literalContent)}
                    </p>
                ) : null}
                {partialAnswerError ? (
                    <p data-testid="message-error" className="mt-1 whitespace-pre-wrap text-sm leading-6 [overflow-wrap:anywhere]">{partialAnswerError}</p>
                ) : null}
                {entry.attachments?.length && attachmentUrl ? (
                    <MessageAttachments attachments={entry.attachments} attachmentUrl={attachmentUrl} />
                ) : null}
                {delivery ? (
                    <p data-testid="message-delivery" className={`mt-1 text-xs ${entry.status === 'failed' ? 'text-destructive' : 'text-muted-foreground'}`}>
                        {delivery}
                    </p>
                ) : null}
                {(needsCodexLogin || needsClaudeLogin || retry) && <div className="flex flex-wrap gap-2">
                    {needsCodexLogin && <CodexReconnect />}
                    {needsClaudeLogin && <ClaudeCodeReconnect onRetry={retry} />}
                    {retry && <Button size="sm" variant="outline" className="mt-2" onClick={retry}>Retry</Button>}
                </div>}
            </div>
        </li>
    )
})
