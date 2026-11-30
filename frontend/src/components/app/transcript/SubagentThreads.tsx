import { useMemo, useState, type ReactNode } from 'react'
import { DropdownMenu } from 'radix-ui'
import { ChevronDown, ChevronLeft, ChevronRight, Columns2, X } from 'lucide-react'

import { Button } from '@/components/ui/button'
import { subagentReply } from '@/components/app/transcript/groupTranscript'
import { SubagentStatusDot, subagentLiveStatus, subagentStats } from '@/components/app/transcript/SegmentRows'
import { SubagentThreadsContext, Transcript } from '@/components/app/transcript/Transcript'
import { entryParentCallId, lastSubagentMessage } from '@/features/projects/model/conversationTimeline'
import type { ConversationTimelineEntry } from '@/features/projects/model/types'
import { cn } from '@/lib/utils'

// A transcript's subagents as threads beside the main one. With none, this adds nothing.
// With some, a slim bar pinned above the transcript lists Main and each subagent; picking one
// shows it as a full read-only conversation (its prompt, thinking, tool calls, messages and
// reply) in place of the main one, or beside it when split on a wide enough surface.

type Entry = ConversationTimelineEntry
type SubagentEntry = Extract<Entry, { kind: 'tool_call' }>

/** How many subagents the bar names before the rest go under "All". */
// ponytail: a fixed count; measure the bar if titles routinely overflow it.
const UPFRONT = 4

const isSubagent = (entry: Entry): entry is SubagentEntry => entry.kind === 'tool_call' && entry.toolCall.kind === 'subagent'

const subagentLabel = (entry: SubagentEntry) => (
    entry.toolCall.subagentType ? `${entry.toolCall.subagentType} · ${entry.toolCall.title}` : entry.toolCall.title
)

/**
 * A subagent's conversation as a transcript: its prompt as the opening message, then every entry
 * it (or a subagent of its own) made, then its reply unless its last message already said it.
 * A subagent comes before its own entries, as in groupTranscript.
 */
export function subagentConversation(entries: readonly Entry[], subagent: SubagentEntry): Entry[] {
    const id = subagent.toolCall.id
    const owners = new Set([id])
    const own: Entry[] = []
    for (const entry of entries) {
        const parent = entryParentCallId(entry)
        if (!parent || !owners.has(parent)) continue
        own.push(entry)
        if (isSubagent(entry)) owners.add(entry.toolCall.id)
    }
    const at = subagent.timestamp
    const prompt: Entry[] = subagent.toolCall.prompt
        ? [{ id: `${id}:prompt`, kind: 'message', role: 'user', content: subagent.toolCall.prompt, timestamp: at, status: 'complete' }]
        : []
    const lastMessage = lastSubagentMessage(own, id)
    const reply = subagentReply(subagent.toolCall)
    const replies: Entry[] = reply && lastMessage?.trim() !== reply.trim()
        ? [{ id: `${id}:reply`, kind: 'message', role: 'assistant', content: reply, timestamp: at, status: 'complete' }]
        : []
    return [...prompt, ...own, ...replies]
}

function ThreadTab({ selected, onClick, title, testId, children }: { selected: boolean; onClick: () => void; title?: string; testId: string; children: ReactNode }) {
    return (
        <button
            type="button"
            data-testid={testId}
            aria-current={selected ? 'true' : undefined}
            title={title}
            onClick={onClick}
            className={cn(
                'inline-flex h-6 min-w-0 shrink items-center gap-1.5 rounded-md px-2 outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring',
                selected ? 'bg-muted text-foreground' : 'text-muted-foreground hover:text-foreground',
            )}
        >
            {children}
        </button>
    )
}

export function SubagentThreads({
    entries,
    showThinking,
    formatTimestamp,
    testIdPrefix,
    conversation,
    className,
    insetClassName,
    children,
}: {
    entries: Entry[]
    showThinking: boolean
    formatTimestamp: (value: string) => string
    testIdPrefix: string
    conversation?: { id: string; projectPath: string }
    className?: string
    /** The surface's side padding, for the bar and the subagent's view. */
    insetClassName?: string
    /** The main transcript, with any scroll container and composer it has. */
    children: ReactNode
}) {
    const [selectedId, setSelectedId] = useState<string | null>(null)
    const [split, setSplit] = useState(false)
    const threads = useMemo(() => ({
        open: (toolCallId: string, nextSplit: boolean) => {
            setSelectedId(toolCallId)
            setSplit(nextSplit)
        },
    }), [])

    const subagents = entries.filter(isSubagent)
    // A subagent no longer in the transcript, such as one of another chat, is not shown.
    const selected = subagents.find((entry) => entry.toolCall.id === selectedId) ?? null
    const selectedIndex = selected ? subagents.indexOf(selected) : -1

    // Running ones and the latest turn's lead the bar; the rest wait under "All".
    let latestTurnStart = -1
    entries.forEach((entry, index) => { if (entry.kind === 'message' && entry.role === 'user' && !entry.parentCallId) latestTurnStart = index })
    const current = subagents.filter((entry) => entry.toolCall.status === 'running' || entries.indexOf(entry) > latestTurnStart)
    const upfront = (current.length > 0 ? current : subagents).slice(-UPFRONT)
    if (selected && !upfront.includes(selected)) upfront.push(selected)

    const toolCount = (entry: SubagentEntry) => Math.max(
        entries.filter((child) => child.kind === 'tool_call' && child.toolCall.parentCallId === entry.toolCall.id).length,
        entry.toolCall.toolUses ?? 0,
    )
    const focused = selected ? subagentConversation(entries, selected) : null
    const stats = selected ? subagentStats(selected.toolCall, toolCount(selected)) : []

    return (
        <SubagentThreadsContext.Provider value={threads}>
            <div className={cn('@container/threads flex min-w-0 flex-col', className)}>
                {subagents.length > 0 ? (
                    <nav
                        aria-label="Subagents"
                        data-testid={`${testIdPrefix}-subagent-bar`}
                        className={cn('sticky top-0 z-10 flex min-w-0 shrink-0 items-center gap-1 overflow-hidden whitespace-nowrap border-b border-border bg-background py-1.5 text-xs', insetClassName)}
                    >
                        <ThreadTab testId={`${testIdPrefix}-subagent-tab-main`} selected={!selected} onClick={() => setSelectedId(null)}>
                            Main
                        </ThreadTab>
                        {upfront.map((entry) => (
                            <ThreadTab
                                key={entry.toolCall.id}
                                testId={`${testIdPrefix}-subagent-tab-${entry.toolCall.id}`}
                                selected={entry === selected}
                                title={subagentLabel(entry)}
                                onClick={() => setSelectedId(entry.toolCall.id)}
                            >
                                <SubagentStatusDot status={entry.toolCall.status} />
                                <span className="min-w-0 max-w-48 truncate">{subagentLabel(entry)}</span>
                                {entry.toolCall.status === 'running' && toolCount(entry) > 0 ? (
                                    <span className="shrink-0 tabular-nums text-muted-foreground">{toolCount(entry)}</span>
                                ) : null}
                            </ThreadTab>
                        ))}
                        {subagents.length > upfront.length ? (
                            <DropdownMenu.Root>
                                <DropdownMenu.Trigger asChild>
                                    <Button type="button" variant="ghost" size="xs" data-testid={`${testIdPrefix}-subagent-all`} className="shrink-0 text-muted-foreground">
                                        All ({subagents.length})
                                        <ChevronDown aria-hidden="true" />
                                    </Button>
                                </DropdownMenu.Trigger>
                                <DropdownMenu.Portal>
                                    <DropdownMenu.Content align="start" sideOffset={4} collisionPadding={8} className="z-50 max-h-80 w-72 max-w-[calc(100vw-1rem)] overflow-y-auto rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md">
                                        {subagents.map((entry) => (
                                            <DropdownMenu.Item
                                                key={entry.toolCall.id}
                                                onSelect={() => setSelectedId(entry.toolCall.id)}
                                                className="flex cursor-default select-none items-center gap-2 rounded-sm px-2 py-1.5 text-xs outline-none focus:bg-accent focus:text-accent-foreground"
                                            >
                                                <SubagentStatusDot status={entry.toolCall.status} />
                                                <span className="min-w-0 truncate">{subagentLabel(entry)}</span>
                                            </DropdownMenu.Item>
                                        ))}
                                    </DropdownMenu.Content>
                                </DropdownMenu.Portal>
                            </DropdownMenu.Root>
                        ) : null}
                        {selected ? (
                            <Button
                                type="button"
                                variant="ghost"
                                size="xs"
                                data-testid={`${testIdPrefix}-subagent-split-toggle`}
                                aria-pressed={split}
                                onClick={() => setSplit((value) => !value)}
                                className="ml-auto hidden shrink-0 text-muted-foreground aria-pressed:text-foreground @3xl/threads:inline-flex"
                            >
                                <Columns2 aria-hidden="true" />
                                Split
                            </Button>
                        ) : null}
                    </nav>
                ) : null}
                <div className="flex min-h-0 min-w-0 flex-1 gap-6">
                    {/* Kept mounted while hidden, so its scroll position and composer survive a look at a subagent. */}
                    <div
                        data-testid={`${testIdPrefix}-main-thread`}
                        className={cn('flex min-h-0 min-w-0 flex-1 basis-0 flex-col', selected && (split ? '@max-3xl/threads:hidden' : 'hidden'))}
                    >
                        {children}
                    </div>
                    {selected && focused ? (
                        <section
                            aria-label={`Subagent: ${selected.toolCall.title}`}
                            data-testid={`${testIdPrefix}-subagent-view`}
                            data-split={split ? 'true' : undefined}
                            className={cn('flex min-h-0 min-w-0 flex-1 basis-0 flex-col gap-4 overflow-y-auto py-4', split && '@3xl/threads:border-l @3xl/threads:border-border', insetClassName)}
                        >
                            <header className="flex min-w-0 items-center gap-2 text-xs">
                                <SubagentStatusDot status={selected.toolCall.status} />
                                {selected.toolCall.subagentType ? <span className="shrink-0 font-medium text-foreground">{selected.toolCall.subagentType}</span> : null}
                                <span className="min-w-0 truncate text-foreground/80" title={selected.toolCall.title}>{selected.toolCall.title}</span>
                                {stats.length > 0 ? <span className="min-w-0 shrink truncate text-muted-foreground">{stats.join(' · ')}</span> : null}
                                <span className="ml-auto flex shrink-0 items-center gap-0.5 text-muted-foreground">
                                    {subagents.length > 1 ? (
                                        <>
                                            <Button type="button" variant="ghost" size="icon-xs" aria-label="Previous subagent" disabled={selectedIndex <= 0}
                                                onClick={() => setSelectedId(subagents[selectedIndex - 1].toolCall.id)}>
                                                <ChevronLeft aria-hidden="true" />
                                            </Button>
                                            <span data-testid={`${testIdPrefix}-subagent-position`} className="tabular-nums">{selectedIndex + 1} of {subagents.length}</span>
                                            <Button type="button" variant="ghost" size="icon-xs" aria-label="Next subagent" disabled={selectedIndex >= subagents.length - 1}
                                                onClick={() => setSelectedId(subagents[selectedIndex + 1].toolCall.id)}>
                                                <ChevronRight aria-hidden="true" />
                                            </Button>
                                        </>
                                    ) : null}
                                    <Button type="button" variant="ghost" size="icon-xs" aria-label="Close subagent" data-testid={`${testIdPrefix}-subagent-close`}
                                        onClick={() => setSelectedId(null)}>
                                        <X aria-hidden="true" />
                                    </Button>
                                </span>
                            </header>
                            <Transcript
                                testIdPrefix={`${testIdPrefix}-subagent`}
                                turns={false}
                                entries={focused}
                                showThinking={showThinking}
                                formatTimestamp={formatTimestamp}
                                conversation={conversation}
                                empty="This subagent has not said anything yet."
                            />
                            {selected.toolCall.status === 'running' ? (
                                <p data-testid={`${testIdPrefix}-subagent-view-live`} className="text-xs italic text-muted-foreground">{subagentLiveStatus(selected.toolCall)}</p>
                            ) : null}
                        </section>
                    ) : null}
                </div>
            </div>
        </SubagentThreadsContext.Provider>
    )
}
