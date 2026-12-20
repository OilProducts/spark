import { useEffect, useState } from 'react'
import { Background, BaseEdge, Controls, Handle, MarkerType, Position, ReactFlow, type Edge, type EdgeProps, type Node, type NodeProps } from '@xyflow/react'
import '@xyflow/react/dist/style.css'
import { Popover } from 'radix-ui'
import { useActiveEnvironment } from '@/lib/activeEnvironment'
import { ArrowRight, Monitor, Network } from 'lucide-react'

import { openChat, openPeerConversation, useAttentionItems } from '@/app/useAttention'
import { SegmentedControl } from '@/components/app/segmented-control'
import { useNarrowViewport } from '@/lib/useNarrowViewport'
import { StatusPill } from '@/components/app/status'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle, DialogTrigger } from '@/components/ui/dialog'
import { NativeSelect, NativeSelectOption } from '@/components/ui/native-select'
import { useAgentData, useAgentGraph, type AgentData } from './hooks/useAgentGraph'
import { cn } from '@/lib/utils'
import { buildRoundedPolylinePath } from '@/lib/edgeRouting'
import { useStore } from '@/store'
import { projectLabel } from '@/features/projects/model/projectChoices'
import { formatConversationAgeShort, formatConversationTimestamp } from '@/features/projects/model/projectsHomeState'
import { computeElkLayout } from './model/agentLayout'
import { agentName, requestGraph, type agentGraph, type Agent } from './model/agentGraph'

type Graph = ReturnType<typeof agentGraph>
type Open = (agent: Agent) => void
type Card = Node<{ agent: Agent; focus: boolean; open: Open; due?: number }, 'agent'>

function RequestCount({ count }: { count: number }) {
    return <span className="text-xs font-medium text-primary">{count} {count === 1 ? 'request' : 'requests'} to handle</span>
}

function AgentCard({ data: { agent, focus, open, due } }: NodeProps<Card>) {
    const project = useStore(state => projectLabel(agent.machine ? {} : state.projectRegistry, agent.project))
    const state = agent.userRequest ? 'Needs you' : agent.state
    const tone = state === 'Working' ? 'info' : state === 'Needs you' ? 'warning' : 'muted'
    return (
        <>
            <Handle type="target" position={Position.Top} className="invisible" />
            <button type="button" onClick={() => open(agent)} title={agent.title} disabled={state === 'Unavailable'}
                className={cn('pointer-events-auto nodrag flex size-full cursor-pointer flex-col gap-2 rounded-xl border bg-background p-3 text-left shadow-sm enabled:hover:border-primary disabled:cursor-default focus-visible:ring-2 focus-visible:ring-ring',
                    focus && 'border-primary ring-2 ring-primary/15')}>
                <span className="flex w-full items-center justify-between gap-2 text-xs">
                    <StatusPill tone={tone}>{state}</StatusPill>
                    {agent.machine && <span title={agent.machine.label} className="flex max-w-[45%] shrink-0 items-center gap-1 rounded bg-muted px-1.5 py-0.5">
                        <Monitor aria-hidden className="size-3 shrink-0" /><span className="truncate">{agent.machine.label}</span>
                    </span>}
                    {agent.project && <span className="truncate text-muted-foreground">{agent.handle || project}</span>}
                </span>
                <strong className="line-clamp-2 w-full break-words text-sm">{agent.title}</strong>
                {due ? <RequestCount count={due} /> : <span className="line-clamp-2 w-full break-words text-xs leading-4 text-muted-foreground">{agent.preview}</span>}
                <span className="mt-auto flex w-full gap-2 text-xs text-muted-foreground">
                    <span className="flex-1 truncate">{agent.project ? project : 'Last message'}</span>
                    {agent.inboxPaused && <span className="shrink-0 font-medium text-warning">Inbox paused</span>}
                    <time title={formatConversationTimestamp(agent.updated)}>{formatConversationAgeShort(agent.updated)}</time>
                </span>
            </button>
            <Handle type="source" position={Position.Bottom} className="invisible" />
        </>
    )
}

const nodeTypes = { agent: AgentCard }
// Use the routes ELK already computed. A fixed bottom-to-top curve hides
// return arrows behind the cards in a cycle.
const edgeTypes = {
    routed: ({ data, markerEnd, style }: EdgeProps<Edge<{ path: string }>>) =>
        <BaseEdge path={data!.path} markerEnd={markerEnd} style={style} />,
}

// The parent keys this canvas by topology. Preserve the viewport when only text or status changes.
function Canvas({ graph, agents, open }: { graph: Graph; agents: Map<string, Agent>; open: Open }) {
    const [edges] = useState<Edge[]>(() => graph.connections.map(({ source, target, directed }) => ({
        id: JSON.stringify([source, target]), source, target,
        markerEnd: directed ? { type: MarkerType.ArrowClosed, color: 'hsl(var(--primary))' } : undefined,
        style: directed ? { stroke: 'hsl(var(--primary))', strokeWidth: 1.8 } : { stroke: 'hsl(var(--muted-foreground))', strokeDasharray: '5 4' },
    })))
    const [boxes] = useState(() => [...graph.members].sort().map(id => ({
        id, type: 'agent' as const, width: 270, height: 166, position: { x: 0, y: 0 }, data: {},
    })))
    const [placed, setPlaced] = useState<{ nodes: typeof boxes; edges: Edge[] }>()
    const [failed, setFailed] = useState(false)
    useEffect(() => {
        let disposed = false
        void computeElkLayout(boxes, edges).then(({ layoutMap, routes }) => {
            if (disposed) return
            const sections = new Map(routes.map(edge => [edge.id, edge.sections?.[0]]))
            setPlaced({
                nodes: boxes.map(box => {
                    const point = layoutMap.get(box.id)
                    return { ...box, position: { x: point?.x ?? 0, y: point?.y ?? 0 } }
                }),
                edges: edges.map(edge => {
                    const section = sections.get(edge.id)
                    if (!section) throw new Error('Missing agent connection route')
                    const path = buildRoundedPolylinePath([section.startPoint, ...section.bendPoints ?? [], section.endPoint])
                    return { ...edge, type: 'routed', data: { path } }
                }),
            })
        }).catch(() => { if (!disposed) setFailed(true) })
        return () => { disposed = true }
    }, [boxes, edges])
    if (failed) return <p role="alert" className="p-4 text-destructive">Couldn’t lay out the graph.</p>
    if (!placed) return <p role="status" className="p-4">Drawing graph…</p>
    const nodes: Card[] = placed.nodes.map(box => ({
        ...box, data: { agent: agents.get(box.id)!, focus: box.id === graph.focus, open, due: graph.due.get(box.id) },
    }))
    return (
        <ReactFlow nodes={nodes} edges={placed.edges} nodeTypes={nodeTypes} edgeTypes={edgeTypes} fitView fitViewOptions={{ maxZoom: 1, padding: 0.12 }}
            minZoom={0.05} nodesDraggable={false} nodesConnectable={false} elementsSelectable={false}
            nodesFocusable={false} edgesFocusable={false} deleteKeyCode={null}>
            <Background gap={22} size={1} />
            <Controls showInteractive={false} orientation="horizontal" />
        </ReactFlow>
    )
}

export function openAgent(agent: Agent) {
    if (agent.machine) return openPeerConversation({
        environmentId: agent.machine.environmentId, environmentLabel: agent.machine.label,
        conversationId: agent.machine.conversationId, projectPath: agent.project,
    })
    openChat(agent.project, agent.id)
}

export function OpenRequests({ requests: openRequests, agents, open }: { requests: Graph['openRequests']; agents: Map<string, Agent>; open: Open }) {
    const name = (id: string) => agentName(agents.get(id)!)
    return openRequests.length > 0 && (
        <section aria-label="Open requests" className="mb-3">
            <h3 className="font-medium">Open requests ({openRequests.length})</h3>
            {openRequests.map(request => (
                <button type="button" key={request.id} onClick={() => open(agents.get(request.assignee)!)}
                    className="flex w-full cursor-pointer flex-col gap-1 border-b py-2 text-left wrap-anywhere hover:bg-muted focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring">
                    <span className="flex w-full flex-wrap justify-between gap-x-3 text-xs">
                        <span>{name(request.requester)} asked {name(request.assignee)}</span>
                        <strong className="text-primary">Open {name(request.assignee)}</strong>
                    </span>
                    {request.update && <span className="whitespace-pre-wrap">{request.update}</span>}
                    <span className={request.update ? 'line-clamp-2 text-xs text-muted-foreground' : 'line-clamp-3'}>{request.message}</span>
                </button>
            ))}
        </section>
    )
}

function ChatNetwork({ initial, open }: { initial?: string; open: Open }) {
    const data = useAgentData(useAttentionItems())
    return <AgentNetwork initial={initial} open={open} data={data} />
}

function ChatControls({ chats, controlChats }: { chats: Agent[]; controlChats: ReturnType<typeof useAgentGraph>['controlChats'] }) {
    const [selected, setSelected] = useState<string[]>([])
    const [confirmStop, setConfirmStop] = useState(false)
    const [saving, setSaving] = useState(false)
    const [outcome, setOutcome] = useState<{ message: string; errors: string[] }>()
    const targets = chats.filter(chat => selected.includes(chat.id))
    const running = targets.filter(chat => chat.state === 'Working')
    async function apply(action: 'pause' | 'resume' | 'interrupt') {
        const chosen = action === 'interrupt' ? running : targets
        setSaving(true)
        setConfirmStop(false)
        setOutcome(undefined)
        const errors = await controlChats(chosen, action)
        const label = action === 'interrupt' ? 'Requested stop' : action === 'pause' ? 'Paused delivery' : 'Resumed delivery'
        setOutcome({ message: `${label} for ${chosen.length - errors.length} of ${chosen.length}.`, errors })
        setSelected([])
        setSaving(false)
    }
    return (
        <Popover.Root onOpenChange={() => { setSelected([]); setOutcome(undefined); setConfirmStop(false) }}>
            <Popover.Trigger asChild>
                <Button type="button" size="sm" variant="outline">Chat controls</Button>
            </Popover.Trigger>
            <Popover.Portal>
                <Popover.Content align="start" sideOffset={6} collisionPadding={8} aria-label="Chat controls"
                    className="z-50 flex max-h-[var(--radix-popover-content-available-height)] w-96 max-w-[calc(100vw-1rem)] flex-col gap-3 overflow-auto rounded-lg border bg-popover p-3 text-sm text-popover-foreground shadow-md">
                    <p>Pausing queues new inbox events. Active turns continue and you can still send messages manually. Resuming allows queued events to run.</p>
                    <fieldset disabled={saving || confirmStop} className="min-w-0 divide-y">
                        <legend className="font-medium">Choose chats</legend>
                        {chats.map(chat => (
                            <label key={chat.id} className="flex cursor-pointer items-center gap-2 py-2">
                                <input type="checkbox" className="accent-primary" checked={selected.includes(chat.id)}
                                    onChange={e => setSelected(e.target.checked ? [...selected, chat.id] : selected.filter(id => id !== chat.id))} />
                                <span className="min-w-0 flex-1 wrap-anywhere">{chat.title}
                                    <span className="block text-xs text-muted-foreground">{chat.handle || chat.id}</span>
                                </span>
                                {chat.state === 'Working' && <span className="text-xs text-info">Working</span>}
                                {chat.inboxPaused && <span className="text-xs text-warning">Paused</span>}
                            </label>
                        ))}
                    </fieldset>
                    {confirmStop ? <>
                        <p>Interrupt the current turn in {running.map(chat => chat.handle || chat.title).join(', ') || 'no remaining chats'}? Queued messages and separate runs can still proceed.</p>
                        <div className="flex gap-2">
                            <Button type="button" size="sm" variant="destructive" disabled={!running.length} onClick={() => apply('interrupt')}>Confirm interrupt</Button>
                            <Button type="button" size="sm" variant="outline" onClick={() => setConfirmStop(false)}>Cancel</Button>
                        </div>
                    </> : <div className="flex flex-wrap gap-2">
                        <Button type="button" size="sm" disabled={saving || !targets.length} onClick={() => apply('pause')}>Pause ({targets.length})</Button>
                        <Button type="button" size="sm" variant="outline" disabled={saving || !targets.length} onClick={() => apply('resume')}>Resume ({targets.length})</Button>
                        {running.length > 0 && <Button type="button" size="sm" variant="outline" disabled={saving} onClick={() => setConfirmStop(true)}>Interrupt ({running.length})</Button>}
                    </div>}
                    <span role="status" className="empty:hidden">{saving ? 'Updating…' : outcome?.message}</span>
                    {outcome?.errors.map(error => <p key={error} role="alert" className="wrap-anywhere text-destructive">{error}</p>)}
                </Popover.Content>
            </Popover.Portal>
        </Popover.Root>
    )
}

function AgentNetwork({ initial, open, data }: { initial?: string; open: Open; data: AgentData }) {
    const registry = useStore(state => state.projectRegistry)
    const local = useActiveEnvironment().activeEnvironmentId === null
    const { graph: group, controlChats, agents, links, error, requestsLoading, requestsFailed, setSelected, selected, loaded, failed, retry } = useAgentGraph(data, initial)
    const [requestsOnly, setRequestsOnly] = useState(false)
    const graph = requestsOnly ? requestGraph(group) : group
    const { choices, members, focus, connections, messages, openRequests, due } = graph
    const narrow = useNarrowViewport()
    const [view, setView] = useState<'graph' | 'list'>()
    const list = view ? view === 'list' : narrow
    const requestList = requestsOnly && list && members.size > 0
    const chats = local ? [...members].map(id => agents.get(id)!).filter(chat => !chat.machine) : []
    const name = (id: string) => agentName(agents.get(id)!)
    return (
        <>
            <div className="flex flex-wrap items-center gap-3 px-5 pb-3 text-sm">
                <NativeSelect aria-label="Focus conversation" className="max-w-[min(65vw,26rem)] truncate" value={focus ?? ''} onChange={e => setSelected(e.target.value)}>
                    {!group.members.size && <NativeSelectOption value={focus ?? ''}>Choose a conversation</NativeSelectOption>}
                    {choices.map(agent => <NativeSelectOption key={agent.id} value={agent.id}>
                        {agent.title} · {agent.machine && `${agent.machine.label} · `}{agent.project && `${agent.handle || projectLabel(agent.machine ? {} : registry, agent.project)} · `}{agent.state}
                    </NativeSelectOption>)}
                </NativeSelect>
                <span>{members.size} {members.size === 1 ? 'conversation' : 'conversations'}</span>
                <SegmentedControl aria-label="Agent view" options={[
                    { key: 'graph', label: 'Graph', pressed: !list, onPress: () => setView('graph') },
                    { key: 'list', label: 'List', pressed: list, onPress: () => setView('list') },
                ]} />
                <label className="flex cursor-pointer items-center gap-1.5 text-xs">
                    <input type="checkbox" className="accent-primary" checked={requestsOnly} onChange={e => setRequestsOnly(e.target.checked)} />
                    Open requests only
                </label>
                {chats.length > 0 && <ChatControls key={focus} chats={chats} controlChats={controlChats} />}
                {!list && <span className="flex items-center gap-1.5 text-xs text-muted-foreground"><ArrowRight className="size-4 text-primary" /> {requestsOnly ? 'Requester to assignee' : 'Created'}</span>}
                {!list && !requestsOnly && <span className="flex items-center gap-1.5 text-xs text-muted-foreground"><span className="w-4 border-t border-dashed border-muted-foreground" /> Messaged</span>}
            </div>
            {failed && <p role="alert" className="px-5 pb-2 text-sm text-destructive">Chat list may be incomplete. <button className="underline" onClick={retry}>Try again</button></p>}
            {error && <p role="alert" className="px-5 pb-2 text-sm text-destructive">Couldn’t refresh peer messages. Connections may be out of date.</p>}
            {data.machinesLoading && <p role="status" className="px-5 pb-2 text-sm text-muted-foreground">Checking linked machines…</p>}
            {data.unavailable.length > 0 && <p role="status" className="px-5 pb-2 text-sm text-warning">Graph incomplete. Couldn’t load {data.unavailable.join(', ')}.</p>}
            {!requestList && <div className="min-h-0 flex-1 overflow-auto border-y bg-muted/30">
                {!group.members.size ? (
                    <p className="p-5 text-sm">{failed ? 'Couldn’t load this group.' : !loaded ? 'Loading chats…' : selected ? 'This conversation is unavailable.' : 'Start a conversation to see it here.'}</p>
                ) : !members.size ? (
                    <p role="status" className="p-5 text-sm">{requestsFailed ? 'Open requests are unavailable.'
                        : failed || error || data.unavailable.length ? 'Couldn’t verify open requests for this group.'
                        : requestsLoading || data.machinesLoading || !loaded || !links ? 'Loading requests…' : 'No open requests in this group.'}</p>
                ) : list ? (
                    <ul className="divide-y">
                        {[...members].map(id => {
                            const agent = agents.get(id)!
                            return (
                                <li key={id}>
                                    <button type="button" disabled={agent.state === 'Unavailable'} className="flex w-full cursor-pointer flex-col gap-1 px-5 py-3 text-left text-sm enabled:hover:bg-muted disabled:cursor-default focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring" onClick={() => open(agent)}>
                                        <strong className="break-words">{agent.title}</strong>
                                        <span className="text-xs text-muted-foreground">{agent.state} · {name(id)}{agent.parent && members.has(agent.parent) && ` · Created by ${name(agent.parent)}`}</span>
                                        {agent.inboxPaused && <span className="text-xs font-medium text-warning">Inbox paused</span>}
                                        {agent.userRequest && <span className="line-clamp-2 wrap-anywhere text-xs text-warning">Needs you · {agent.userRequest.question || agent.userRequest.title}</span>}
                                        {due.has(id) && <RequestCount count={due.get(id)!} />}
                                        <span className="line-clamp-2 break-words">{agent.preview}</span>
                                    </button>
                                </li>
                            )
                        })}
                    </ul>
                ) : <Canvas key={JSON.stringify([connections, connections.length ? null : focus])} graph={graph} agents={agents} open={open} />}
            </div>}
            <div className={cn('overflow-auto px-5 py-3 text-sm empty:hidden', requestList ? 'min-h-0 flex-1 border-t' : 'max-h-[34dvh]')}>
                {!requestsOnly && requestsLoading && <p className="mb-2 text-muted-foreground">Loading requests…</p>}
                {!requestsOnly && requestsFailed && <p role="alert" className="mb-2 text-destructive">Open requests are unavailable.</p>}
                <OpenRequests requests={openRequests} agents={agents} open={open} />
                {!requestsOnly && <h3 className="mb-1 font-medium">Peer messages</h3>}
                {!requestsOnly && !messages.length && !error && !data.unavailable.length && <p className="text-muted-foreground">{links && !data.machinesLoading ? 'No messages between these agents yet.' : 'Loading messages…'}</p>}
                {messages.map(link => (
                    <div key={JSON.stringify([link.source, link.target])} className="flex items-center gap-2 py-1 text-xs">
                        <button className="cursor-pointer truncate text-primary enabled:hover:underline disabled:cursor-default disabled:text-muted-foreground" disabled={agents.get(link.source)?.state === 'Unavailable'} onClick={() => open(agents.get(link.source)!)}>{name(link.source)}</button>
                        <span className="text-muted-foreground">to</span>
                        <button className="cursor-pointer truncate text-primary hover:underline" onClick={() => open(agents.get(link.target)!)}>{name(link.target)}</button>
                        <span className="ml-auto shrink-0 text-muted-foreground">{link.count} {link.count === 1 ? 'message' : 'messages'}</span>
                        <time className="w-10 shrink-0 text-right" title={formatConversationTimestamp(link.last_at)}>{formatConversationAgeShort(link.last_at)}</time>
                    </div>
                ))}
            </div>
        </>
    )
}

export function AgentGraph({
    conversationId,
    data,
    open: controlledOpen,
    onOpenChange,
    showTrigger = true,
}: {
    conversationId?: string
    data?: AgentData
    open?: boolean
    onOpenChange?: (open: boolean) => void
    showTrigger?: boolean
}) {
    const label = conversationId && data ? `Agent graph for ${data.network.agents.get(conversationId)?.title}` : 'Agent graph'
    const [uncontrolledOpen, setUncontrolledOpen] = useState(false)
    const shown = controlledOpen ?? uncontrolledOpen
    const setShown = (next: boolean) => {
        if (controlledOpen === undefined) setUncontrolledOpen(next)
        onOpenChange?.(next)
    }
    const open = (agent: Agent) => {
        setShown(false)
        openAgent(agent)
    }
    return (
        <Dialog open={shown} onOpenChange={setShown}>
            {showTrigger ? (
                <DialogTrigger asChild>
                    <Button type="button" className={data ? 'max-sm:min-h-11 max-sm:min-w-11' : undefined} size={conversationId ? data ? 'icon' : 'icon-xs' : 'default'} variant={conversationId ? 'ghost' : 'outline'} aria-label={label} title={label}>
                        <Network aria-hidden />{!conversationId && 'Agent graph'}
                    </Button>
                </DialogTrigger>
            ) : null}
            <DialogContent className="flex h-[90dvh] flex-col gap-0 overflow-hidden p-0 sm:max-w-[min(94vw,80rem)]">
                <DialogTitle className="px-5 pt-4 font-semibold">Agent graph</DialogTitle>
                <DialogDescription className="px-5 pb-3 pt-1">Connected conversations across linked machines. Open a card to join the conversation on its machine.</DialogDescription>
                {data ? <AgentNetwork initial={conversationId} open={open} data={data} />
                    : <ChatNetwork initial={conversationId} open={open} />}
            </DialogContent>
        </Dialog>
    )
}
