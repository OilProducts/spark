import { AgentGraph, OpenRequests, openAgent } from './AgentGraph'
import { cn } from '@/lib/utils'
import { useNow } from '@/lib/useNow'
import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { Activity, ArrowDown, ArrowRight, Check, ChevronRight, FolderPlus, History, Inbox, MessageSquare, Plus, UsersRound } from 'lucide-react'

import { SectionHeading } from '@/components/app/section-heading'
import { StatusDot } from '@/components/app/status'
import { Well } from '@/components/app/well'
import { Button } from '@/components/ui/button'
import { useStore } from '@/store'
import { ATTENTION_KIND_LABELS, attentionTimes, attentionTitle, openAttentionItem, openChat, openTrigger, partitionAttentionItems, refreshAttention, triggerKey, useCanAnswerUserRequest, useAttentionFailed, useAttentionItems, useSnoozedAttention } from '@/app/useAttention'
import { triggerProblem } from '@/features/triggers/model/triggerForm'
import { ProjectPicker } from '@/features/projects/components/ProjectPicker'
import { projectLabel } from '@/features/projects/model/projectChoices'
import { useAgentData, type AgentData } from './hooks/useAgentGraph'
import type { Collaboration } from './model/agentGraph'
import { formatDate } from '@/lib/format'
import { chatPreview, lastChat, markAttentionSeen, timeOf, type Chat } from './model/overviewModel'

const when = (at: number, now: number) => (at ? formatDate(new Date(at).toISOString(), now) : '')

function Section({ heading, icon, count, testId, children }: {
    heading: string; icon: ReactNode; count?: number; testId: string; children: ReactNode
}) {
    return (
        <section data-testid={testId} className="flex min-w-0 flex-col gap-3">
            <SectionHeading id={testId} tabIndex={-1} className="flex scroll-mt-5 items-center gap-2 rounded text-base focus-visible:outline-ring [&_svg]:size-4.5">
                {icon}{heading}{' '}
                {!!count && <span className="rounded-md bg-muted px-1.5 text-sm font-medium text-muted-foreground">{count}</span>}
            </SectionHeading>
            {children}
        </section>
    )
}

const listPanelClass = 'divide-y divide-border overflow-hidden rounded-xl border border-border'
const rowClass = 'flex w-full cursor-pointer items-center gap-3 px-3 py-3 text-left hover:bg-muted/70 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring sm:px-4'
const NEEDS_YOU_LIMIT = 3

function jumpToRunning() {
    const heading = document.getElementById('overview-running')
    heading?.focus({ preventScroll: true })
    heading?.scrollIntoView({ block: 'start' })
}

function ChatRow({ chat, now, first = false, compact = false }: { chat: Chat; now: number; first?: boolean; compact?: boolean }) {
    const project = useStore(state => projectLabel(state.projectRegistry, chat.project_path))
    const preview = !compact && chatPreview(chat)
    return (
        <li data-testid={chat.running ? 'overview-running-item' : undefined}>
            <button type="button" className={rowClass} data-testid={first ? 'overview-continue' : undefined}
                onClick={() => openChat(chat.project_path, chat.conversation_id)}>
                {chat.running ? <StatusDot tone="info" /> : <MessageSquare aria-hidden className="size-4 shrink-0 text-muted-foreground" />}
                <span className="flex min-w-0 flex-1 flex-col gap-1">
                    <span className="flex items-baseline gap-2">
                        <span data-testid={first ? 'overview-last-chat-title' : undefined} data-conversation-id={chat.conversation_id}
                            className="min-w-0 flex-1 truncate text-sm font-medium">{chat.title}</span>
                        <span className="shrink-0 text-xs text-muted-foreground">{formatDate(chat.updated_at, now)}</span>
                    </span>
                    {preview && <span className="line-clamp-2 text-sm wrap-anywhere text-muted-foreground">
                        {preview}
                    </span>}
                    <span className="flex items-center gap-2 text-xs">
                        <span className="min-w-0 flex-1 truncate text-muted-foreground">{project}{chat.inbox_paused && ' · Inbox paused'}</span>
                        {!chat.running && <span className="flex shrink-0 items-center gap-1 font-medium text-primary">Continue <ArrowRight aria-hidden className="size-3.5" /></span>}
                    </span>
                </span>
            </button>
        </li>
    )
}

function CollaborationRow({ group, data, now }: { group: Collaboration; data: AgentData; now: number }) {
    const [expanded, setExpanded] = useState(false)
    const [allPeers, setAllPeers] = useState(false)
    const { lead, working, attention, peers, openRequests } = group
    const registry = useStore(state => state.projectRegistry)
    const projects = new Set(peers.filter(peer => peer.project).map(peer => JSON.stringify([peer.machine?.environmentId, peer.project])))
    const machines = new Set(peers.map(peer => peer.machine?.environmentId))
    const title = lead.title === 'New thread'
        ? peers.find(peer => peer.title !== 'New thread')?.title || openRequests[0]?.message || lead.handle || lead.title
        : lead.title
    return (
        <li>
            <button type="button" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}
                className={rowClass}>
                <ChevronRight aria-hidden className={cn('size-4 shrink-0', expanded && 'rotate-90')} />
                <span className="min-w-0 flex-1">
                    <span className="flex items-baseline gap-2">
                        <strong className="min-w-0 flex-1 truncate text-sm font-medium">{title}</strong>
                        <span className="shrink-0 text-xs text-muted-foreground">{when(group.updated, now)}</span>
                    </span>
                    <span className="my-1 block truncate text-xs text-muted-foreground">
                        {projects.size > 1 ? `${projects.size} projects` : projectLabel(registry, peers.find(peer => !peer.machine)?.project)} · {peers.length} conversations
                        {machines.size > 1 && ` · ${machines.size} machines`}
                    </span>
                    <span className="flex flex-wrap gap-x-3 text-xs text-muted-foreground">
                        {!working && !attention && !openRequests.length && <span>Idle</span>}
                        {working > 0 && <span className="text-info">{working} working</span>}
                        {openRequests.length > 0 && <span>{openRequests.length} open {openRequests.length === 1 ? 'request' : 'requests'}</span>}
                        {attention > 0 && <span className="text-warning">{attention} {attention === 1 ? 'needs' : 'need'} you</span>}
                    </span>
                </span>
            </button>
            {expanded && <div className="max-h-[45dvh] overflow-y-auto border-t bg-muted/20 px-4 py-1 text-sm">
                {openRequests.length > 0 && <div className="pt-2">
                    <OpenRequests requests={openRequests} agents={data.network.agents} open={openAgent} />
                </div>}
                <ul className="divide-y">
                    {(allPeers ? peers : peers.slice(0, 8)).map(peer => (
                        <li key={peer.id} className="flex items-center gap-2">
                            <div className="min-w-0 flex-1 py-2">
                                <button type="button" disabled={peer.state === 'Unavailable'} className="block min-h-11 w-full cursor-pointer rounded text-left enabled:hover:text-primary disabled:cursor-default focus-visible:outline-ring" onClick={() => openAgent(peer)}>
                                    <span className="block truncate font-medium">{peer.title}</span>
                                    <span className="block truncate text-xs text-muted-foreground">{peer.machine && `${peer.machine.label} · `}{peer.project && `${peer.handle || peer.project} · `}{peer.userRequest && peer.state === 'Idle' ? 'Waiting for reply' : peer.state}{peer.inboxPaused && ' · Inbox paused'}</span>
                                </button>
                                {peer.userRequest && <button type="button" className="line-clamp-2 min-h-9 cursor-pointer text-left text-sm wrap-anywhere text-warning hover:underline"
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
            </div>}
        </li>
    )
}

function Collaborations({ data, now }: { data: AgentData; now: number }) {
    const [all, setAll] = useState(false)
    const { groups, agents } = data.network
    const incomplete = data.error || data.requestsFailed || data.failed || data.unavailable.length > 0
    if (!groups.length && (!incomplete || agents.size < 2)) return null
    return (
        <Section icon={<UsersRound aria-hidden className="text-muted-foreground" />} heading="Collaborations" testId="overview-collaborations" count={groups.length || undefined}>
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
    const canAnswer = useCanAnswerUserRequest()
    const selectedId = useStore(state => state.activeProjectPath && state.projectSessionsByPath[state.activeProjectPath]?.conversationId)
    const snoozed = useSnoozedAttention()
    const attention = useMemo(() => partitionAttentionItems(loadedAttention ?? [], snoozed).active, [loadedAttention, snoozed])
    const registry = useStore((state) => state.projectRegistry)
    const data = useAgentData(loadedAttention)
    const { chats, loaded, failed: chatsFailed, retry: retryChats } = data
    const [showAllNeedsYou, setShowAllNeedsYou] = useState(false)
    useEffect(() => { markAttentionSeen(attention) }, [attention])
    const running = useMemo(() => chats.filter(chat => chat.running && !chat.needs_attention)
        .sort((a, b) => timeOf(b.updated_at) - timeOf(a.updated_at)), [chats])
    const now = useNow(running.length > 0)
    const attentionTime = attentionTimes(attention, now)
    // A trigger that can't run, or whose firings fail, quietly starts nothing: it needs you too.
    const triggers = useStore((state) => state.triggersSession.triggers)
    const failingTriggers = triggers.flatMap((trigger) => {
        const problem = triggerProblem(trigger)
        return problem ? [{ trigger, problem }] : []
    })

    const fresh = loaded && !chatsFailed && !chats.length && loadedAttention?.length === 0 && !attentionFailed && !failingTriggers.length
    const total = attention.length + failingTriggers.length
    const visibleLimit = showAllNeedsYou ? total : NEEDS_YOU_LIMIT
    const visibleTriggers = failingTriggers.slice(0, Math.max(0, visibleLimit - attention.length))
    const busy = !!(data.network.groups.length || running.length)
    const recent = useMemo(() => {
        const waiting = new Set(attention.map(item => item.conversation_id))
        const available = chats.filter(chat => !chat.running && !waiting.has(chat.conversation_id))
        const first = lastChat(available)
        if (!first) return []
        // Keep a way back to the selected chat even when other chats update in the background.
        const others = available.filter(chat => chat !== first).sort((a, b) =>
            Number(b.conversation_id === selectedId) - Number(a.conversation_id === selectedId)
            || timeOf(b.updated_at) - timeOf(a.updated_at))
        return [first, ...others.slice(0, busy ? 1 : 2)]
    }, [attention, busy, chats, selectedId])

    const newChat = (
        <ProjectPicker heading="New chat in" testId="overview-new-chat-picker" onPick={(projectPath) => {
            useStore.getState().setViewMode('home')
            window.dispatchEvent(new CustomEvent('spark:new-chat', { detail: projectPath }))
        }}>
            <Button type="button" data-testid="overview-new-chat" className="max-sm:h-11"><Plus aria-hidden />New chat</Button>
        </ProjectPicker>
    )
    return (
        <div data-testid="overview-view" className="h-full overflow-y-auto">
            <div className={cn('mx-auto flex w-full flex-col gap-6 px-4 pt-5 pb-12 sm:gap-8 sm:px-8 sm:pt-8', busy ? 'max-w-6xl' : 'max-w-3xl')}>
                <header className="flex flex-wrap items-center justify-between gap-3 border-b pb-4 sm:pb-6">
                    <div className="flex items-center justify-between gap-4 max-sm:w-full">
                        <div>
                            <h1 className="text-2xl font-semibold tracking-tight">Overview</h1>
                            <p className="mt-0.5 text-sm text-muted-foreground">Across all projects</p>
                        </div>
                        {running.length > 0 && <Button type="button" variant="ghost" onClick={jumpToRunning} aria-controls="overview-running"
                            className="rounded-full bg-accent text-accent-foreground hover:bg-primary/15 max-sm:h-11">
                            <Activity aria-hidden />{running.length} running<ArrowDown aria-hidden className="size-3.5" />
                        </Button>}
                    </div>
                    {!fresh && <div data-testid="overview-start" className="flex flex-wrap gap-2">
                        <AgentGraph data={data} />
                        {newChat}
                    </div>}
                </header>
                {fresh && <section data-testid="overview-get-started" className="flex flex-col items-center gap-4 py-8 text-center sm:py-16">
                    <img src={window.__SPARK_PREVIEW__ ? '/assets/spark-preview.svg' : '/assets/spark-app-icon.png'} alt="" className="size-14 rounded-2xl" />
                    <h2 className="text-xl font-semibold">New to Spark?</h2>
                    <p className="max-w-sm text-sm leading-relaxed text-muted-foreground">
                        Choose Home in New chat to start right away. You can also add a project to work in a specific folder.
                    </p>
                    <div className="flex flex-wrap justify-center gap-2">
                        {newChat}
                        <Button type="button" variant="outline" className="max-sm:h-11" data-testid="overview-add-project" onClick={() => {
                            useStore.getState().setViewMode('home')
                            window.dispatchEvent(new Event('spark:add-project'))
                        }}>
                            <FolderPlus aria-hidden />Add a project
                        </Button>
                    </div>
                </section>}
                <div className={cn('grid items-start gap-6 sm:gap-8', busy && 'lg:grid-cols-[1.16fr_1fr]')}>
                    {!fresh && <Section testId="overview-needs-you" heading="Needs you" icon={<Inbox aria-hidden className={total ? 'text-warning' : 'text-muted-foreground'} />} count={loadedAttention ? total : undefined}>
                        {/* A failed check is not an all-clear: say so, and keep what was last known. */}
                        {attentionFailed ? (
                            <Well data-testid="overview-needs-you-error" role="alert" className="flex flex-wrap items-center justify-between gap-2 py-3 text-sm text-destructive">
                                {loadedAttention ? 'Couldn’t refresh what is waiting on you; this may be out of date.' : 'Couldn’t check what is waiting on you.'}
                                <Button type="button" size="sm" variant="outline" onClick={refreshAttention}>Try again</Button>
                            </Well>
                        ) : null}
                        {!loadedAttention && !attentionFailed && <Well className="py-3.5 text-sm text-muted-foreground">Checking what is waiting on you…</Well>}
                        {loadedAttention && !attentionFailed && !total && (
                            <Well className="flex items-center gap-2 py-3 text-sm" data-testid="overview-needs-you-empty"><Check aria-hidden className="size-4 text-success" />Nothing is waiting on you.</Well>
                        )}
                        {total > 0 && (
                            <ul className={listPanelClass}>
                                {attention.slice(0, visibleLimit).map((item) => (
                                    <li key={`${item.kind}:${item.id}`}>
                                        <button
                                            type="button"
                                            data-testid="overview-needs-you-item"
                                            onClick={() => openAttentionItem(item)}
                                            className={cn(rowClass, 'bg-warning/[0.035]')}
                                        >
                                            <span className="flex min-w-0 flex-1 flex-col gap-1">
                                                <span className="flex items-baseline gap-2">
                                                    <span className="min-w-0 flex-1 truncate text-sm text-muted-foreground">{attentionTitle(item)}</span>{' '}
                                                    <span data-testid="overview-needs-you-time" className="shrink-0 text-xs text-muted-foreground">{attentionTime(item)}</span>{' '}
                                                </span>
                                                <span className="line-clamp-3 text-sm font-medium wrap-anywhere">{item.question || ATTENTION_KIND_LABELS[item.kind]}</span>{' '}
                                                <span className="flex items-center gap-2 text-xs">
                                                    <span className="min-w-0 flex-1 truncate text-muted-foreground">{projectLabel(registry, item.project_path)}</span>{' '}
                                                    <span className="flex shrink-0 items-center gap-1 font-medium text-primary">
                                                        {item.kind === 'user_request' ? canAnswer ? 'Reply in Inbox' : 'View in Inbox' : canAnswer ? 'Answer in chat' : 'Open chat'}<ArrowRight aria-hidden className="size-3.5" />
                                                    </span>
                                                </span>
                                            </span>
                                        </button>
                                    </li>
                                ))}
                                {visibleTriggers.map(({ trigger, problem }) => (
                                    <li key={`trigger:${triggerKey(trigger)}`}>
                                        <button
                                            type="button"
                                            data-testid="overview-needs-you-trigger"
                                            onClick={() => openTrigger(trigger.project_path, trigger.id)}
                                            className={rowClass}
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
                                                        <span className="truncate">{projectLabel(registry, trigger.project_path)}</span>
                                                    </span>
                                                </span>
                                            </span>
                                            <span className="min-w-12 shrink-0 text-right text-xs text-muted-foreground">{trigger.state.last_fired_at ? formatDate(trigger.state.last_fired_at, now) : ''}</span>
                                        </button>
                                    </li>
                                ))}
                            </ul>
                        )}
                        {total > NEEDS_YOU_LIMIT ? (
                            <Button type="button" variant="ghost" size="sm" data-testid="overview-needs-you-show-all" aria-expanded={showAllNeedsYou} onClick={() => setShowAllNeedsYou((value) => !value)} className="self-start max-sm:h-11">
                                {showAllNeedsYou ? 'Show fewer' : `Show ${total - NEEDS_YOU_LIMIT} more`}
                            </Button>
                        ) : null}
                    </Section>}

                    {(recent.length > 0 || chatsFailed || !loaded) && <Section testId="overview-last-chat" heading="Recent chats" icon={<History aria-hidden className="text-muted-foreground" />}>
                        {chatsFailed ? (
                            <Well data-testid="overview-chats-error" role="alert" className="flex flex-wrap items-center justify-between gap-2 py-3 text-sm text-destructive">
                                Couldn’t load your chats.
                                <Button type="button" size="sm" variant="outline" onClick={retryChats}>Try again</Button>
                            </Well>
                        ) : !loaded && !recent.length ? (
                            <Well className="py-3.5 text-sm text-muted-foreground">Loading chats…</Well>
                        ) : null}
                        {recent.length > 0 && <ul className={listPanelClass}>
                            {recent.map((chat, index) => <ChatRow key={chat.conversation_id} chat={chat} now={now} first={index === 0} compact={busy && index > 0} />)}
                        </ul>}
                    </Section>}

                    <Collaborations data={data} now={now} />

                    {running.length > 0 && (
                        <Section testId="overview-running" heading="Running now" count={running.length} icon={<Activity aria-hidden className="text-info" />}>
                            <ul className={listPanelClass}>
                                {running.map(chat => <ChatRow key={chat.conversation_id} chat={chat} now={now} />)}
                            </ul>
                        </Section>
                    )}
                </div>
            </div>
        </div>
    )
}
