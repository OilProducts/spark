import { Fragment, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { DropdownMenu } from 'radix-ui'
import { Bot, ChevronDown, ChevronLeft, ChevronRight, Columns2, X } from 'lucide-react'

import { Button } from '@/components/ui/button'
import { statusTextClassName } from '@/components/app/status'
import { subagentReply, subagentTree } from '@/components/app/transcript/groupTranscript'
import {
    getToolCallStatusPresentation,
    ShowThinkingToggle,
    SubagentReply,
    SubagentStatusDot,
    subagentLiveStatus,
    subagentStats,
} from '@/components/app/transcript/SegmentRows'
import {
    classifyTranscriptEntry,
    fullOutputProps,
    SubagentThreadsContext,
    Transcript,
    useToolOutputs,
    type ToolOutputSource,
} from '@/components/app/transcript/Transcript'
import { ProjectConversationMarkdown } from '@/features/projects/components/ProjectConversationMarkdown'
import { isThinkingEntry, lastSubagentMessage } from '@/features/projects/model/conversationTimeline'
import type { ConversationTimelineEntry } from '@/features/projects/model/types'
import { cn } from '@/lib/utils'

// A transcript's subagents as threads beside the main one. With none, this adds nothing.
// With some, a bar pinned above the transcript lists Main and each subagent; picking one, or its
// anchor in the transcript, shows it as a full read-only conversation (its brief, thinking, tool
// calls, messages and reply) in place of the main one, or beside it when split on a wide enough surface.

type Entry = ConversationTimelineEntry
type SubagentEntry = Extract<Entry, { kind: 'tool_call' }>

/**
 * The bar names up to four subagents, fewer as it narrows: the n-th most wanted shows once the
 * bar is this wide, so every label it shows stays readable and the rest wait under "All".
 */
// ponytail: fixed widths for typical labels; measure the bar if titles routinely overflow it.
const SHOWN_FROM = ['', '@max-md/threads:hidden', '@max-xl/threads:hidden', '@max-2xl/threads:hidden']
/** Where "All" can go, once every named subagent shows, by how many it names. */
const ALL_UNTIL = ['', '', '@md/threads:hidden', '@xl/threads:hidden', '@2xl/threads:hidden']

const isSubagent = (entry: Entry): entry is SubagentEntry => entry.kind === 'tool_call' && entry.toolCall.kind === 'subagent'

const subagentLabel = (entry: SubagentEntry) => (
    entry.toolCall.subagentType ? `${entry.toolCall.subagentType} · ${entry.toolCall.title}` : entry.toolCall.title
)

/**
 * A subagent's conversation as a transcript: every entry it, or a subagent of its own, made, in
 * transcript order; its own entries are this transcript's main thread. Its prompt leads and its
 * reply follows outside the list.
 */
export function subagentConversation(entries: readonly Entry[], childrenOf: ReadonlyMap<string, readonly Entry[]>, subagent: SubagentEntry): Entry[] {
    const own = new Set<Entry>()
    const collect = (id: string) => {
        for (const child of childrenOf.get(id) ?? []) {
            // A chain of subagents leading back to one already taken stops there.
            if (own.has(child)) continue
            own.add(child)
            if (isSubagent(child)) collect(child.toolCall.id)
        }
    }
    collect(subagent.toolCall.id)
    const direct = new Set(childrenOf.get(subagent.toolCall.id))
    const asOwn = (entry: Entry): Entry => !direct.has(entry) ? entry
        : entry.kind === 'tool_call' ? { ...entry, toolCall: { ...entry.toolCall, parentCallId: null } }
            : 'parentCallId' in entry ? { ...entry, parentCallId: undefined } : entry
    return entries.filter((entry) => own.has(entry)).map(asOwn)
}

/** The subagents the transcript shows: the main thread's and, within them, their own; one whose parent never loaded, or that only leads back to itself, is not. */
function shownSubagents(entries: readonly Entry[], topLevel: readonly Entry[], childrenOf: ReadonlyMap<string, readonly Entry[]>): SubagentEntry[] {
    const shown = new Set<Entry>()
    const visit = (items: readonly Entry[]) => {
        for (const entry of items) {
            if (!isSubagent(entry) || shown.has(entry)) continue
            shown.add(entry)
            visit(childrenOf.get(entry.toolCall.id) ?? [])
        }
    }
    visit(topLevel)
    return entries.filter((entry): entry is SubagentEntry => shown.has(entry))
}

/** Whether an element scrolls vertically: the page, or a box that lets its content scroll rather than clipping it. */
const scrolls = (element: Element) => element === document.scrollingElement || ['auto', 'scroll'].includes(getComputedStyle(element).overflowY)

/** What of Main is being read, at the top of its view below the bar, and where on screen it stands. */
type Reading = { element: Element; top: number } | null
const readingOf = (main: HTMLElement, bar: HTMLElement | null): Reading => {
    const box = main.getBoundingClientRect()
    const below = Math.max(box.top, bar?.getBoundingClientRect().bottom ?? 0, 0)
    const hit = document.elementFromPoint?.(box.left + box.width / 2, below + 1)
    return hit && main.contains(hit) ? { element: hit, top: hit.getBoundingClientRect().top } : null
}

/**
 * How to put a scroller back where it is now; one scrolled down to its end follows what arrives
 * meanwhile. One that no longer scrolls, its place taken by another past a layout breakpoint, instead brings what was read back to where it stood.
 */
const placeOf = (scroller: HTMLElement, reading: Reading) => {
    const top = scroller.scrollTop
    const atEnd = top > 0 && scroller.scrollHeight > scroller.clientHeight && scroller.scrollHeight - scroller.clientHeight - top <= 4
    return () => {
        if (scrolls(scroller)) {
            scroller.scrollTop = atEnd ? scroller.scrollHeight : top
            return
        }
        if (!reading?.element.isConnected) return
        let parent = reading.element.parentElement
        while (parent && !(scrolls(parent) && parent.scrollHeight > parent.clientHeight)) parent = parent.parentElement
        if (parent) parent.scrollTop += reading.element.getBoundingClientRect().top - reading.top
    }
}

/** Whether Main is laid out: a Split on a surface too narrow for it hides Main all the same. */
const laidOut = (main: HTMLElement) => getComputedStyle(main).display !== 'none'

function ThreadTab({ selected, onClick, title, testId, className, children }: { selected: boolean; onClick: () => void; title?: string; testId: string; className?: string; children: ReactNode }) {
    return (
        <button
            type="button"
            data-testid={testId}
            aria-current={selected ? 'true' : undefined}
            title={title}
            onClick={onClick}
            className={cn(
                'inline-flex h-7 min-w-0 shrink items-center gap-1.5 rounded-md border px-2.5 outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring',
                selected
                    ? 'border-border bg-background font-medium text-foreground shadow-xs'
                    : 'border-transparent text-muted-foreground hover:bg-background/70 hover:text-foreground',
                className,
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
    scope = null,
    toolOutput,
    onShowThinkingChange,
    className,
    insetClassName,
    children,
}: {
    entries: Entry[]
    showThinking: boolean
    formatTimestamp: (value: string) => string
    testIdPrefix: string
    /** Which transcript this is, such as a chat's id; another one opens on Main. */
    scope?: string | null
    toolOutput?: ToolOutputSource
    /** For a surface whose own "Show thinking" sits in the main thread, a copy in the subagent's view. */
    onShowThinkingChange?: (next: boolean) => void
    className?: string
    /** The surface's side padding, for the bar and the subagent's view. Its main thread brings its own. */
    insetClassName?: string
    /** The main transcript, with any scroll container and composer it has. */
    children: ReactNode
}) {
    // Split lasts until the subagent closes.
    const [selection, setSelection] = useState<{ scope: string | null; id: string | null; split: boolean }>({ scope, id: null, split: false })
    const { id: selectedId, split } = selection

    const threadsRef = useRef<HTMLDivElement>(null)
    const barRef = useRef<HTMLElement>(null)
    const mainRef = useRef<HTMLDivElement>(null)
    const viewRef = useRef<HTMLElement>(null)
    const viewScroll = useRef<Record<string, number>>({})
    /** Whether Main is in view, as last committed. */
    const mainShown = useRef(true)
    /**
     * Scrollers seen scrolling Main, its own and those around it (the page, on a phone), each with its
     * place as it last scrolled while Main was laid out; one never scrolled is at its top, where
     * showing Main again leaves it.
     */
    const mainScrollers = useRef(new Map<HTMLElement, () => void>())
    /** Main's place as it was hidden, and which transcript it belongs to. */
    const mainPlace = useRef<{ scope: string | null; restore: (() => void)[] } | null>(null)
    const wasOpen = useRef(false)

    /** Opens a subagent (null: Main), split or not as asked, else as it is now. */
    const select = useCallback((id: string | null, nextSplit?: boolean) => {
        // Main's place is taken while it is still in view: its own scrollers and every element around
        // it (the page, on a phone), so a subagent read in the same scroller cannot move it.
        const main = mainRef.current
        if (mainShown.current && main) {
            const scrollers = new Set([...mainScrollers.current.keys()].filter((scroller) => scroller.isConnected && scrolls(scroller)))
            for (let element = main.parentElement; element; element = element.parentElement) if (scrolls(element)) scrollers.add(element)
            const reading = readingOf(main, barRef.current)
            mainPlace.current = { scope, restore: [...scrollers].map((scroller) => placeOf(scroller, reading)) }
        }
        setSelection((current) => ({ ...current, id, split: id !== null && (nextSplit ?? current.split) }))
    }, [scope])
    const { childrenOf, subagents, names } = useMemo(() => {
        const { topLevel, childrenOf } = subagentTree(entries, classifyTranscriptEntry)
        const subagents = shownSubagents(entries, topLevel, childrenOf)
        // Named by title and place among them all, "Explore the code, subagent 2", so no two anchors
        // in view, Main's or a subagent's own, share a name, whatever their titles.
        const names = new Map(subagents.map((entry, index) => [entry.toolCall.id, `${entry.toolCall.title}, subagent ${index + 1}`]))
        return { childrenOf, subagents, names }
    }, [entries])
    const threads = useMemo(() => ({ open: select, name: (toolCallId: string) => names.get(toolCallId) }), [select, names])

    const { outputs, load: loadFullOutput } = useToolOutputs(toolOutput)
    // A subagent no longer in the transcript, such as one of another chat, is not shown.
    const selected = subagents.find((entry) => entry.toolCall.id === selectedId) ?? null
    const selectedIndex = selected ? subagents.indexOf(selected) : -1
    const openId = selected?.toolCall.id ?? null
    // Another transcript opens on Main; so does one whose open subagent left it,
    // which coming back does not reopen.
    if (selection.scope !== scope || (selectedId !== null && !selected)) setSelection({ scope, id: null, split: false })

    useEffect(() => {
        const main = mainRef.current
        if (!main) return
        // Not while Main is hidden: the page around it then scrolls a subagent, or clamps to one.
        const seen = (event: Event) => {
            const target = event.target === document ? document.scrollingElement : event.target
            if (!(target instanceof HTMLElement) || !(main.contains(target) || target.contains(main)) || !scrolls(target)) return
            if (mainShown.current && laidOut(main)) {
                // Drop snapshots from layouts that no longer scroll, and keep the newest scroll last.
                for (const scroller of mainScrollers.current.keys()) if (!scroller.isConnected || !scrolls(scroller)) mainScrollers.current.delete(scroller)
                mainScrollers.current.delete(target)
                mainScrollers.current.set(target, placeOf(target, readingOf(main, barRef.current)))
            }
        }
        document.addEventListener('scroll', seen, { capture: true, passive: true })
        return () => document.removeEventListener('scroll', seen, { capture: true })
    }, [])

    // Another transcript's subagents start at their tops.
    useLayoutEffect(() => { viewScroll.current = {} }, [scope])

    // Main back in view picks up where it was left, unless it now shows another transcript.
    const showMain = useCallback((shown: boolean) => {
        if (shown && !mainShown.current && mainPlace.current?.scope === scope) mainPlace.current.restore.forEach((restore) => restore())
        mainShown.current = shown
    }, [scope])
    useLayoutEffect(() => {
        const main = mainRef.current
        showMain((!openId || split) && Boolean(main && laidOut(main)))
    }, [openId, split, showMain])
    // A Split the surface narrows past hides Main with no `select` to take its place first; it keeps
    // the place its scrollers last scrolled to, put back as it widens again or the subagent closes.
    useEffect(() => {
        const main = mainRef.current
        if (!main) return
        const observer = new ResizeObserver(() => {
            const shown = laidOut(main)
            if (!shown && mainShown.current) mainPlace.current = { scope, restore: [...mainScrollers.current.values()] }
            showMain(shown)
        })
        observer.observe(main)
        return () => observer.disconnect()
    }, [scope, showMain])

    // Only when the open subagent changes, so streaming, timers and Split never move a reader mid-scroll.
    useLayoutEffect(() => {
        const closed = wasOpen.current && !openId
        wasOpen.current = openId !== null
        const active = document.activeElement
        // A Previous or Next that reached the end is disabled under the reader's focus: as good as lost.
        const focusLost = !active || active === document.body || active.matches(':disabled')
        // Closing took the focused control with it; Main's tab keeps focus in the pane so a second Escape reaches it.
        if (closed && focusLost) barRef.current?.querySelector<HTMLElement>('[aria-current="true"]')?.focus({ preventScroll: true })
        const view = viewRef.current
        if (!openId || !view) return
        view.scrollTop = viewScroll.current[openId] ?? 0
        // Where the page scrolls rather than the view (a phone), the bar is pinned past the top of
        // the threads; the subagent opens at its own top instead of wherever the last one was read.
        const threads = threadsRef.current
        const bar = barRef.current
        if (threads && bar && threads.getBoundingClientRect().top < bar.getBoundingClientRect().top) threads.scrollIntoView({ block: 'start' })
        // Focus left with the row or view that opened it; keep it here so Escape reaches this view.
        if (focusLost || mainRef.current?.contains(active)) view.focus({ preventScroll: true })
    }, [openId])

    // Escape anywhere in the pane the surface dismisses on Escape, marked `data-escape-pane`, closes the subagent first. Captured ahead of
    // the pane's own handlers, which see it handled (defaultPrevented); overlays portaled outside the
    // pane (menus, dialogs) keep their Escape.
    useEffect(() => {
        if (!openId) return
        const onKeyDown = (event: KeyboardEvent) => {
            const pane = threadsRef.current?.closest('[data-escape-pane]') ?? threadsRef.current
            const target = event.target instanceof Node ? event.target : null
            const fromPane = target === document.body ? Boolean(pane?.getClientRects().length) : Boolean(target && pane?.contains(target))
            if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing || !fromPane) return
            // A nested pane or a composer with suggestions gets the first Escape.
            const focusedPane = target instanceof Element && target.closest('[data-escape-pane]')
            if (focusedPane && focusedPane !== pane) return
            if (target instanceof HTMLTextAreaElement && target.hasAttribute('aria-activedescendant')) return
            event.preventDefault()
            select(null)
        }
        window.addEventListener('keydown', onKeyDown, true)
        return () => window.removeEventListener('keydown', onKeyDown, true)
    }, [openId, select])

    // The bar leads with the selected one, then running ones, then the latest turn's newest, then
    // the newest of all, in transcript order; the rest wait under "All".
    let latestTurnStart = -1
    entries.forEach((entry, index) => { if (entry.kind === 'message' && entry.role === 'user' && !entry.parentCallId) latestTurnStart = index })
    const newestFirst = [...subagents].reverse()
    const wanted = [...new Set([
        ...(selected ? [selected] : []),
        ...newestFirst.filter((entry) => entry.toolCall.status === 'running'),
        ...newestFirst.filter((entry) => entries.indexOf(entry) > latestTurnStart),
        ...newestFirst,
    ])].slice(0, SHOWN_FROM.length)
    const upfront = subagents.filter((entry) => wanted.includes(entry))
    const allClassName = subagents.length > wanted.length ? '' : ALL_UNTIL[wanted.length]

    const toolCount = (entry: SubagentEntry) => Math.max(
        (childrenOf.get(entry.toolCall.id) ?? []).filter((child) => child.kind === 'tool_call').length,
        entry.toolCall.toolUses ?? 0,
    )
    const focused = selected ? subagentConversation(entries, childrenOf, selected) : null
    const stats = selected ? subagentStats(selected.toolCall, toolCount(selected)) : []
    const status = selected ? getToolCallStatusPresentation(selected.toolCall.status) : null
    const running = selected?.toolCall.status === 'running'
    // Nothing yet only when there is truly nothing: no brief, no entries, no reply, and not at work.
    const saysNothing = selected !== null && !selected.toolCall.prompt && !focused?.length && !running && !subagentReply(selected.toolCall)

    return (
        <SubagentThreadsContext.Provider value={threads}>
            {/* `data-split` lets the surface's own side content step aside while a subagent shares its width. */}
            <div
                ref={threadsRef}
                data-split={selected && split ? 'true' : undefined}
                className={cn('group/threads @container/threads flex min-w-0 flex-col', className)}
            >
                {subagents.length > 0 ? (
                    <nav
                        ref={barRef}
                        aria-label="Subagents"
                        data-testid={`${testIdPrefix}-subagent-bar`}
                        // Tinted over an opaque base, so a bar pinned over the page never shows it through.
                        className={cn('sticky top-0 z-10 flex min-w-0 shrink-0 items-center gap-1 overflow-hidden whitespace-nowrap border-b border-border bg-background bg-linear-to-r from-muted/60 to-muted/60 py-2 text-xs', insetClassName)}
                    >
                        <Bot aria-hidden="true" className="mr-0.5 size-3.5 shrink-0 text-muted-foreground" />
                        <ThreadTab testId={`${testIdPrefix}-subagent-tab-main`} selected={!selected} onClick={() => select(null)} className="shrink-0">
                            Main
                        </ThreadTab>
                        {upfront.map((entry) => (
                            <ThreadTab
                                key={entry.toolCall.id}
                                testId={`${testIdPrefix}-subagent-tab-${entry.toolCall.id}`}
                                selected={entry === selected}
                                className={SHOWN_FROM[wanted.indexOf(entry)]}
                                title={subagentLabel(entry)}
                                onClick={() => select(entry.toolCall.id)}
                            >
                                <SubagentStatusDot status={entry.toolCall.status} />
                                <span className="min-w-0 max-w-48 truncate">{subagentLabel(entry)}</span>
                                {entry.toolCall.status === 'running' && toolCount(entry) > 0 ? (
                                    <span className="shrink-0 tabular-nums text-muted-foreground">{toolCount(entry)}</span>
                                ) : null}
                            </ThreadTab>
                        ))}
                        {subagents.length > 1 ? (
                            <DropdownMenu.Root>
                                <DropdownMenu.Trigger asChild>
                                    <Button type="button" variant="ghost" size="xs" data-testid={`${testIdPrefix}-subagent-all`} className={cn('shrink-0 text-muted-foreground', allClassName)}>
                                        All ({subagents.length})
                                        <ChevronDown aria-hidden="true" />
                                    </Button>
                                </DropdownMenu.Trigger>
                                <DropdownMenu.Portal>
                                    <DropdownMenu.Content align="start" sideOffset={4} collisionPadding={8} className="z-50 max-h-80 w-72 max-w-[calc(100vw-1rem)] overflow-y-auto rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md">
                                        {subagents.map((entry) => (
                                            <DropdownMenu.Item
                                                key={entry.toolCall.id}
                                                onSelect={() => select(entry.toolCall.id)}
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
                                onClick={() => select(selected.toolCall.id, !split)}
                                className="ml-auto hidden shrink-0 text-muted-foreground aria-pressed:text-foreground @3xl/threads:inline-flex"
                            >
                                <Columns2 aria-hidden="true" />
                                Split
                            </Button>
                        ) : null}
                    </nav>
                ) : null}
                {/* A main thread with its own inset needs no gutter before the divider; one without keeps it even on both sides. */}
                <div className={cn('flex min-h-0 min-w-0 flex-1', !insetClassName && 'gap-6')}>
                    {/* Kept mounted while hidden, so its composer survives a look at a subagent; its scroll is put back above. */}
                    <div
                        ref={mainRef}
                        data-testid={`${testIdPrefix}-main-thread`}
                        className={cn('flex min-h-0 min-w-0 flex-1 basis-0 flex-col', selected && (split ? '@max-3xl/threads:hidden' : 'hidden'))}
                    >
                        {children}
                    </div>
                    {selected && focused && status ? (
                        // One view for every subagent, so stepping through them keeps focus on Previous or Next;
                        // what it shows below its header starts afresh for each.
                        <section
                            ref={viewRef}
                            tabIndex={-1}
                            onScroll={(event) => {
                                viewScroll.current[selected.toolCall.id] = event.currentTarget.scrollTop
                            }}
                            aria-label={`Subagent: ${selected.toolCall.title}`}
                            data-testid={`${testIdPrefix}-subagent-view`}
                            data-split={split ? 'true' : undefined}
                            className={cn('flex min-h-0 min-w-0 flex-1 basis-0 flex-col overflow-y-auto py-4 outline-none', split && '@3xl/threads:border-l @3xl/threads:border-border @3xl/threads:pl-6', insetClassName)}
                        >
                            <div className={cn('flex min-w-0 flex-col gap-4', !split && 'mx-auto w-full max-w-3xl')}>
                                <header className="flex min-w-0 items-center gap-2 text-xs">
                                    <SubagentStatusDot status={selected.toolCall.status} />
                                    {selected.toolCall.subagentType ? <span className="shrink-0 font-medium text-foreground">{selected.toolCall.subagentType}</span> : null}
                                    <span className="min-w-0 truncate text-foreground/80" title={selected.toolCall.title}>{selected.toolCall.title}</span>
                                    {stats.length > 0 ? <span className="min-w-0 shrink truncate text-muted-foreground">{stats.join(' · ')}</span> : null}
                                    {selected.toolCall.status === 'completed' || running ? null : (
                                        <span data-testid={`${testIdPrefix}-subagent-view-status`} className={cn('shrink-0', statusTextClassName(status.tone))}>{status.label}</span>
                                    )}
                                    <span className="ml-auto flex shrink-0 items-center gap-0.5 text-muted-foreground">
                                        {onShowThinkingChange && focused.some(isThinkingEntry) ? (
                                            <ShowThinkingToggle pressed={showThinking} onPressedChange={onShowThinkingChange} data-testid={`${testIdPrefix}-subagent-thinking`} />
                                        ) : null}
                                        {subagents.length > 1 ? (
                                            <>
                                                <Button type="button" variant="ghost" size="icon-xs" aria-label="Previous subagent" disabled={selectedIndex <= 0}
                                                    onClick={() => select(subagents[selectedIndex - 1].toolCall.id)}>
                                                    <ChevronLeft aria-hidden="true" />
                                                </Button>
                                                <span data-testid={`${testIdPrefix}-subagent-position`} className="tabular-nums">{selectedIndex + 1} of {subagents.length}</span>
                                                <Button type="button" variant="ghost" size="icon-xs" aria-label="Next subagent" disabled={selectedIndex >= subagents.length - 1}
                                                    onClick={() => select(subagents[selectedIndex + 1].toolCall.id)}>
                                                    <ChevronRight aria-hidden="true" />
                                                </Button>
                                            </>
                                        ) : null}
                                        <Button type="button" variant="ghost" size="icon-xs" aria-label="Close subagent" data-testid={`${testIdPrefix}-subagent-close`}
                                            onClick={() => select(null)}>
                                            <X aria-hidden="true" />
                                        </Button>
                                    </span>
                                </header>
                                <Fragment key={selected.toolCall.id}>
                                {selected.toolCall.prompt ? (
                                    <div data-testid={`${testIdPrefix}-subagent-view-prompt`} className="min-w-0 rounded-lg border border-border bg-muted/40 px-3.5 py-2.5 text-sm">
                                        <p className="mb-1 text-xs font-medium text-muted-foreground">Brief</p>
                                        <ProjectConversationMarkdown content={selected.toolCall.prompt} />
                                    </div>
                                ) : null}
                                {focused.length > 0 || saysNothing ? (
                                    <Transcript
                                        testIdPrefix={`${testIdPrefix}-subagent`}
                                        turns={false}
                                        entries={focused}
                                        showThinking={showThinking}
                                        formatTimestamp={formatTimestamp}
                                        toolOutput={toolOutput}
                                        empty="This subagent has not said anything yet."
                                    />
                                ) : null}
                                <SubagentReply
                                    toolCall={selected.toolCall}
                                    lastMessage={lastSubagentMessage(childrenOf.get(selected.toolCall.id) ?? [], selected.toolCall.id)}
                                    {...fullOutputProps(outputs[selected.id])}
                                    onLoadFullOutput={loadFullOutput && selected.toolCall.outputTruncated ? () => loadFullOutput(selected) : undefined}
                                    testId={`${testIdPrefix}-subagent-view-reply`}
                                />
                                {running ? (
                                    <p data-testid={`${testIdPrefix}-subagent-view-live`} className="text-xs italic text-muted-foreground">{subagentLiveStatus(selected.toolCall)}</p>
                                ) : null}
                                </Fragment>
                            </div>
                        </section>
                    ) : null}
                </div>
            </div>
        </SubagentThreadsContext.Provider>
    )
}
