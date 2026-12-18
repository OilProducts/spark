import { AgentGraph, OpenRequests, openAgent } from './AgentGraph'
import { cn } from '@/lib/utils'
import { useNow } from '@/lib/useNow'
import { useEffect, useMemo, useState, type ComponentProps, type ReactNode } from 'react'
import { Check, ChevronRight, FolderPlus, MessageSquare } from 'lucide-react'

import { SectionHeading } from '@/components/app/section-heading'
import { StatusDot } from '@/components/app/status'
import { Well } from '@/components/app/well'
import { Button } from '@/components/ui/button'
import { useStore } from '@/store'
import { ATTENTION_KIND_LABELS, attentionTimes, attentionTitle, openAttentionItem, openChat, openTrigger, partitionAttentionItems, refreshAttention, triggerKey, useAttentionFailed, useAttentionItems, useSnoozedAttention } from '@/app/useAttention'
import { triggerProblem } from '@/features/triggers/model/triggerForm'
import { ProjectPicker } from '@/features/projects/components/ProjectPicker'
import { projectLabel } from '@/features/projects/model/projectChoices'
import { useAgentData, type AgentData } from './hooks/useAgentGraph'
import type { Collaboration } from './model/agentGraph'
import { formatDate } from '@/lib/format'
import { lastChat, markAttentionSeen, timeOf } from './model/overviewModel'

const when = (at: number, now: number) => (at ? formatDate(new Date(at).toISOString(), now) : '')

function MetaLine({ lead, project }: { lead: string; project: string | null }) {
    return (
        <span className="flex min-w-0 items-baseline text-xs text-muted-foreground">
            <span className="min-w-0 shrink-[100] truncate whitespace-pre">{lead}</span>
            {/* The lead gives way first; the project truncates only past the row's whole width. */}
            {project ? <span data-testid="overview-row-project" className="max-w-full shrink-0 truncate whitespace-pre">{lead ? ' · ' : ''}{project}</span> : null}
        </span>
    )
}

function Section({ heading, count, testId, children }: { heading: ReactNode; count?: ReactNode; testId: string; children: ReactNode }) {
    return (
        <section data-testid={testId} className="flex flex-col gap-2.5">
            <SectionHeading className="text-base" count={count}>{heading}</SectionHeading>
            {children}
        </section>
    )
}

/** A one-line empty state: a well, with a check when nothing left to do is good news. */
function EmptyWell({ children, check = true, ...props }: ComponentProps<'div'> & { check?: boolean }) {
    return (
        <Well className={cn('flex items-center gap-2.5 py-3.5 text-sm', !check && 'text-muted-foreground')} {...props}>
            {check ? <Check aria-hidden="true" className="size-4 shrink-0 text-success" /> : null}
            {children}
        </Well>
    )
}

const listPanelClass = 'divide-y divide-border overflow-hidden rounded-xl border border-border'
// Rows Needs you shows before "Show more"; the Inbox lists every one.
const NEEDS_YOU_LIMIT = 6

/**
 * A row title that opens its chat: navigation in the foreground colour, underlined on
 * hover. Its hit area covers the whole `relative` row; anything else clickable in the row sits above it.
 */
function TitleLink({ onClick, children }: { onClick: () => void; children: ReactNode }) {
    return (
        <Button type="button" variant="link" onClick={onClick} className="h-auto min-w-0 max-w-full shrink justify-start p-0 text-left text-sm font-medium text-foreground after:absolute after:inset-0">
            <span className="min-w-0 truncate">{children}</span>
        </Button>
    )
}

function CollaborationRow({ group, data, now }: { group: Collaboration; data: AgentData; now: number }) {
    const [expanded, setExpanded] = useState(false)
    const [allPeers, setAllPeers] = useState(false)
    const { lead, working, attention, peers, openRequests } = group
    const title = lead.title === 'New thread'
        ? peers.find(peer => peer.title !== 'New thread')?.title || openRequests[0]?.message || lead.handle || lead.title
        : lead.title
    return (
        <li>
            <button type="button" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}
                className="flex w-full items-center gap-3 px-4 py-3 text-left hover:bg-muted/60 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring">
                <ChevronRight aria-hidden className={cn('size-4 shrink-0', expanded && 'rotate-90')} />
                <span className="min-w-0 flex-1">
                    <strong className="block truncate text-sm font-medium">{title}</strong>
                    <span className="flex flex-wrap gap-x-3 text-xs text-muted-foreground">
                        <span>{peers.length} conversations</span>
                        {working > 0 && <span className="text-info">{working} working</span>}
                        {openRequests.length > 0 && <span>{openRequests.length} open {openRequests.length === 1 ? 'request' : 'requests'}</span>}
                        {attention > 0 && <span className="text-warning">{attention} {attention === 1 ? 'needs' : 'need'} you</span>}
                    </span>
                </span>
                <span className="shrink-0 text-xs text-muted-foreground">{when(group.updated, now)}</span>
            </button>
            {expanded && <div className="max-h-[45dvh] overflow-y-auto border-t bg-muted/20 px-4 text-sm">
                <ul className="divide-y">
                    {(allPeers ? peers : peers.slice(0, 8)).map(peer => (
                        <li key={peer.id} className="flex items-center gap-2">
                            <div className="min-w-0 flex-1 py-2">
                                <button type="button" className="block w-full text-left hover:text-primary" onClick={() => openAgent(peer)}>
                                    <span className="block truncate font-medium">{peer.title}</span>
                                    <span className="block truncate text-xs text-muted-foreground">{peer.handle || peer.project} · {peer.state}{peer.inboxPaused && ' · Inbox paused'}</span>
                                </button>
                                {peer.userRequest && <button type="button" className="line-clamp-2 wrap-anywhere text-left text-xs text-warning hover:underline"
                                    onClick={() => openAttentionItem(peer.userRequest!)}>
                                    Needs you · {peer.userRequest.question || peer.userRequest.title}
                                </button>}
                            </div>
                            <AgentGraph conversationId={peer.id} data={data} />
                        </li>
                    ))}
                </ul>
                {peers.length > 8 && <Button type="button" variant="ghost" size="sm" aria-expanded={allPeers} onClick={() => setAllPeers(!allPeers)}>
                    {allPeers ? 'Show fewer' : `Show ${peers.length - 8} more conversations`}
                </Button>}
                <OpenRequests requests={openRequests} agents={data.network.agents} open={openAgent} />
            </div>}
        </li>
    )
}

function Collaborations({ data, now }: { data: AgentData; now: number }) {
    const [all, setAll] = useState(false)
    const { groups, agents } = data.network
    const incomplete = data.error || data.requestsFailed || data.failed
    if (!groups.length && (!incomplete || agents.size < 2)) return null
    return (
        <Section heading="Collaborations" testId="overview-collaborations" count={groups.length || undefined}>
            {incomplete && <p role="alert" className="text-xs text-destructive">Some connections or open requests may be missing.</p>}
            {groups.length > 0 && <ul className={listPanelClass}>
                {(all ? groups : groups.slice(0, 4)).map(group => (
                    <CollaborationRow key={group.lead.id} group={group} data={data} now={now} />
                ))}
            </ul>}
            {groups.length > 4 && <Button type="button" variant="ghost" size="sm" className="self-start" aria-expanded={all} onClick={() => setAll(!all)}>
                {all ? 'Show fewer' : `Show ${groups.length - 4} more`}
            </Button>}
        </Section>
    )
}

export function OverviewPanel() {
    const loadedAttention = useAttentionItems()
    const attentionFailed = useAttentionFailed()
    const snoozed = useSnoozedAttention()
    const attention = useMemo(() => partitionAttentionItems(loadedAttention ?? [], snoozed).active, [loadedAttention, snoozed])
    const registry = useStore((state) => state.projectRegistry)
    const data = useAgentData(loadedAttention)
    const { chats, loaded, failed: chatsFailed, retry: retryChats } = data
    const [showAllNeedsYou, setShowAllNeedsYou] = useState(false)
    useEffect(() => { markAttentionSeen(attention) }, [attention])
    const running = chats.filter((chat) => chat.running && !chat.needs_attention)
        .sort((a, b) => timeOf(b.updated_at) - timeOf(a.updated_at))
    const now = useNow(running.length > 0)
    const attentionTime = attentionTimes(attention, now)
    // A trigger that can't run, or whose firings fail, quietly starts nothing: it needs you too.
    const triggers = useStore((state) => state.triggersSession.triggers)
    const failingTriggers = triggers.flatMap((trigger) => {
        const problem = triggerProblem(trigger)
        return problem ? [{ trigger, problem }] : []
    })

    const last = lastChat(chats)

    return (
        <div data-testid="overview-view" className="h-full overflow-y-auto">
            <div className="mx-auto flex w-full max-w-4xl flex-col gap-9 px-6 pb-12 pt-8 lg:px-8">
                <header className="flex flex-wrap items-end justify-between gap-x-6 gap-y-4">
                    <div>
                        <h1 className="text-xl font-semibold tracking-tight">Pick up where you left off</h1>
                        <p className="mt-1 text-sm text-muted-foreground">Across all projects</p>
                    </div>
                    <div data-testid="overview-start" className="flex flex-wrap gap-2">
                        <AgentGraph data={data} />
                        <ProjectPicker
                            heading="New chat in"
                            testId="overview-new-chat-picker"
                            onPick={(projectPath) => {
                                useStore.getState().setViewMode('home')
                                window.dispatchEvent(new CustomEvent('spark:new-chat', { detail: projectPath }))
                            }}
                        >
                            <Button type="button" data-testid="overview-new-chat">New chat</Button>
                        </ProjectPicker>
                    </div>
                </header>

                {/* A fresh install has nothing to pick up: point at the first step. */}
                {loaded && !chatsFailed && chats.length === 0 ? (
                    <Well data-testid="overview-get-started" className="flex flex-wrap items-center justify-between gap-3 py-3.5 text-sm">
                        <p className="min-w-0 flex-1 basis-64">
                            <span className="font-medium">New to Spark?</span>{' '}
                            <span className="text-muted-foreground">Add the folder of a project for agents to work in, then start a chat from the buttons above.</span>
                        </p>
                        <Button
                            type="button"
                            size="sm"
                            data-testid="overview-add-project"
                            onClick={() => {
                                useStore.getState().setViewMode('home')
                                window.dispatchEvent(new Event('spark:add-project'))
                            }}
                        >
                            <FolderPlus aria-hidden="true" />
                            Add a project
                        </Button>
                    </Well>
                ) : null}

                <Section testId="overview-needs-you" heading="Needs you" count={loadedAttention ? attention.length + failingTriggers.length : undefined}>
                    {/* A failed check is not an all-clear: say so, and keep what was last known. */}
                    {attentionFailed ? (
                        <Well data-testid="overview-needs-you-error" role="alert" className="flex flex-wrap items-center justify-between gap-2 py-3 text-sm text-destructive">
                            {loadedAttention ? 'Couldn’t refresh what is waiting on you; this may be out of date.' : 'Couldn’t check what is waiting on you.'}
                            <Button type="button" size="sm" variant="outline" onClick={refreshAttention}>Try again</Button>
                        </Well>
                    ) : null}
                    {!loadedAttention ? (
                        attentionFailed ? null : <Well className="py-3.5 text-sm text-muted-foreground">Checking what is waiting on you…</Well>
                    ) : attention.length === 0 && failingTriggers.length === 0 ? (
                        attentionFailed ? null : <EmptyWell data-testid="overview-needs-you-empty">Nothing is waiting on you.</EmptyWell>
                    ) : (
                        <ul className={listPanelClass}>
                            {(showAllNeedsYou ? attention : attention.slice(0, NEEDS_YOU_LIMIT)).map((item) => (
                                <li key={`${item.kind}:${item.id}`}>
                                    <button
                                        type="button"
                                        data-testid="overview-needs-you-item"
                                        onClick={() => openAttentionItem(item)}
                                        className="flex w-full items-center gap-3 px-4 py-3 text-left outline-none transition-colors hover:bg-muted/60 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
                                    >
                                        <StatusDot tone="warning" />
                                        <span className="flex min-w-0 flex-1 flex-col gap-px">
                                            <span className="truncate text-sm font-medium">{attentionTitle(item)}</span>
                                            <span className="flex min-w-0 text-xs text-muted-foreground max-sm:flex-col">
                                                <span className="min-w-0 truncate max-sm:line-clamp-2 max-sm:whitespace-normal">{item.question || ATTENTION_KIND_LABELS[item.kind]}</span>
                                                <span className="flex min-w-0 shrink-0 max-sm:shrink">
                                                    <span className="whitespace-pre max-sm:hidden"> · </span>
                                                    <MetaLine lead="" project={projectLabel(registry, item.project_path)} />
                                                </span>
                                            </span>
                                        </span>
                                        <span data-testid="overview-needs-you-time" className="min-w-12 shrink-0 text-right text-xs text-muted-foreground">{attentionTime(item)}</span>
                                    </button>
                                </li>
                            ))}
                            {failingTriggers.map(({ trigger, problem }) => (
                                <li key={`trigger:${triggerKey(trigger)}`}>
                                    <button
                                        type="button"
                                        data-testid="overview-needs-you-trigger"
                                        onClick={() => openTrigger(trigger.project_path, trigger.id)}
                                        className="flex w-full items-center gap-3 px-4 py-3 text-left outline-none transition-colors hover:bg-muted/60 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
                                    >
                                        <StatusDot tone="destructive" />
                                        <span className="flex min-w-0 flex-1 flex-col gap-px">
                                            <span className="truncate text-sm font-medium">{trigger.name}</span>
                                            <span className="flex min-w-0 text-xs text-muted-foreground max-sm:flex-col">
                                                <span className="min-w-0 truncate max-sm:line-clamp-2 max-sm:whitespace-normal" title={problem.detail}>
                                                    <span className="text-destructive">Trigger · {problem.label}</span>: {problem.detail}
                                                </span>
                                                <span className="flex min-w-0 shrink-0 max-sm:shrink">
                                                    <span className="whitespace-pre max-sm:hidden"> · </span>
                                                    <MetaLine lead="" project={projectLabel(registry, trigger.project_path)} />
                                                </span>
                                            </span>
                                        </span>
                                        <span className="min-w-12 shrink-0 text-right text-xs text-muted-foreground">{trigger.state.last_fired_at ? formatDate(trigger.state.last_fired_at, now) : ''}</span>
                                    </button>
                                </li>
                            ))}
                        </ul>
                    )}
                    {attention.length > NEEDS_YOU_LIMIT ? (
                        <Button type="button" variant="ghost" size="sm" data-testid="overview-needs-you-show-all" aria-expanded={showAllNeedsYou} onClick={() => setShowAllNeedsYou((value) => !value)} className="self-start">
                            {showAllNeedsYou ? 'Show fewer' : `Show ${attention.length - NEEDS_YOU_LIMIT} more`}
                        </Button>
                    ) : null}
                </Section>

                <Collaborations data={data} now={now} />


                {running.length > 0 && (
                    <Section testId="overview-running" heading="Running now" count={running.length}>
                        <ul className={listPanelClass}>
                            {running.map((chat) => (
                                <li key={chat.conversation_id} data-testid="overview-running-item" className="relative flex items-center gap-3 px-4 py-3 hover:bg-muted/60">
                                    <StatusDot tone="info" />
                                    <div className="flex min-w-0 flex-1 flex-col items-start">
                                        <TitleLink onClick={() => openChat(chat.project_path, chat.conversation_id)}>{chat.title}</TitleLink>
                                        <MetaLine lead="Chat" project={projectLabel(registry, chat.project_path)} />
                                    </div>
                                    <span className="shrink-0 text-xs text-muted-foreground">{formatDate(chat.updated_at, now)}</span>
                                </li>
                            ))}
                        </ul>
                    </Section>
                )}

                <Section testId="overview-last-chat" heading="You were last in">
                    {last ? (
                        <div className="flex flex-wrap items-center justify-between gap-4 rounded-xl border border-border px-4 py-4">
                            <div className="flex min-w-0 flex-1 basis-80 items-start gap-3">
                                <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground"><MessageSquare aria-hidden="true" className="size-4" /></span>
                                <div className="flex min-w-0 flex-col gap-0.5">
                                    <p data-testid="overview-last-chat-title" data-conversation-id={last.conversation_id} className="truncate text-base font-medium">{last.title}</p>
                                    <p className="truncate text-xs text-muted-foreground">
                                        Chat · {projectLabel(registry, last.project_path)} · {formatDate(last.updated_at, now)}
                                    </p>
                                </div>
                            </div>
                            <div className="flex shrink-0 gap-2">
                                <Button type="button" size="sm" variant="outline" data-testid="overview-continue" onClick={() => openChat(last.project_path, last.conversation_id)}>Continue</Button>
                            </div>
                        </div>
                    ) : chatsFailed ? (
                        <Well data-testid="overview-chats-error" role="alert" className="flex flex-wrap items-center justify-between gap-2 py-3 text-sm text-destructive">
                            Couldn’t load your chats.
                            <Button type="button" size="sm" variant="outline" onClick={retryChats}>Try again</Button>
                        </Well>
                    ) : loaded ? (
                        <EmptyWell check={false}>No chats yet.</EmptyWell>
                    ) : (
                        <Well className="py-3.5 text-sm text-muted-foreground">Loading chats…</Well>
                    )}
                </Section>
            </div>
        </div>
    )
}
