import type { AttentionItem } from '@/lib/api/attentionApi'
import type { PeerLink, PeerRequest } from '@/lib/api/conversationsApi'
import { chatPreview, timeOf, type Chat } from './overviewModel'

export type Agent = {
    id: string
    machine?: { environmentId: string; label: string; conversationId: string }
    parent?: string | null
    project: string
    title: string
    handle?: string | null
    state: 'Working' | 'Needs you' | 'Idle' | 'Unavailable'
    preview?: string | null
    updated: string
    userRequest?: AttentionItem
    inboxPaused: boolean
}

type GraphSnapshot = { chats: Chat[]; links: PeerLink[]; requests: PeerRequest[] }
export type LinkedGraph = GraphSnapshot & { environmentId: string; label: string }

// Only graph keys are namespaced. Navigation always uses the original chat ID.
export function linkedAgentNetwork(activeId: string, active: GraphSnapshot, others: LinkedGraph[], attention: AttentionItem[]) {
    const agents = agentsById(active.chats, attention)
    const localIds = new Set(agents.keys())
    const loaded = new Set([activeId, ...others.map(other => other.environmentId)])
    const links: PeerLink[] = []
    const requests: PeerRequest[] = []
    function key(machine: string, id: string) {
        if (machine === activeId) return localIds.has(id) ? id : undefined
        let name = `@${encodeURIComponent(machine)}/${encodeURIComponent(id)}`
        // Conversation IDs can be supplied by clients, even ones resembling graph keys.
        while (localIds.has(name)) name = '@' + name
        return name
    }
    function merge(snapshot: GraphSnapshot, environmentId: string, label?: string) {
        const here = (id: string) => key(environmentId, id)
        const rows = environmentId === activeId ? agents : agentsById(snapshot.chats)
        for (const chat of snapshot.chats) {
            const agent = rows.get(chat.conversation_id)!
            const creator = chat.remote_creator
            agent.parent = creator ? key(creator.environmentId, creator.conversationId)
                : agent.parent ? here(agent.parent) : undefined
            if (label !== undefined) {
                agent.machine = { environmentId, label, conversationId: agent.id }
                agent.id = here(agent.id)!
                agents.set(agent.id, agent)
            }
        }
        for (const link of snapshot.links) {
            const source = key(link.source_environment_id ?? environmentId, link.source)
            const target = here(link.target)
            if (!source || !target) continue
            links.push({ ...link, source, target })
            // Pairing is one-way. A received message proves contact even if we
            // cannot read the sender's current status. Respect known deletions.
            const sender = link.source_environment_id
            if (sender && !loaded.has(sender) && link.source_handle) {
                if (timeOf(agents.get(source)?.updated) > timeOf(link.last_at)) continue
                agents.set(source, {
                    id: source, title: link.source_handle, state: 'Unavailable', project: '',
                    preview: 'This machine needs a working link to open the sender’s chat.',
                    updated: link.last_at, inboxPaused: false,
                    machine: { environmentId: sender, label: link.source_environment_label || sender.slice(0, 8), conversationId: link.source },
                })
            }
        }
        for (const request of snapshot.requests) {
            const requester = here(request.requester)
            const assignee = here(request.assignee)
            if (requester && assignee) requests.push({ ...request, id: JSON.stringify([environmentId, request.id]), requester, assignee })
        }
    }
    merge(active, activeId)
    for (const other of others) merge(other, other.environmentId, other.label)
    return agentNetwork(agents, links, requests)
}

export function agentName(agent: Agent) {
    const name = agent.handle || agent.title
    return agent.machine ? `${name} · ${agent.machine.label}` : name
}

export function agentsById(chats: Chat[], attention: AttentionItem[] = []) {
    const agents = new Map<string, Agent>()
    for (const chat of chats) {
        agents.set(chat.conversation_id, {
            id: chat.conversation_id, parent: chat.created_by_conversation_id,
            inboxPaused: chat.inbox_paused ?? false,
            project: chat.project_path, title: chat.title, handle: chat.conversation_handle,
            state: chat.needs_attention ? 'Needs you' : chat.running ? 'Working' : 'Idle',
            preview: chatPreview(chat),
            updated: chat.updated_at,
        })
    }
    for (const item of attention) {
        if (item.kind !== 'user_request' || !item.conversation_id) continue
        const agent = agents.get(item.conversation_id)
        if (agent) agent.userRequest ??= item
    }
    return agents
}

type Connection = { source: string; target: string; directed: boolean }

export type Collaboration = {
    members: Set<string>
    lead: Agent
    working: number
    attention: number
    peers: Agent[]
    openRequests: PeerRequest[]
    updated: number
}

function needsYou(agent: Agent) {
    return agent.state === 'Needs you' || Boolean(agent.userRequest)
}

// Keep one connector per pair. A reply never changes who created whom.
export function agentNetwork(agents: Map<string, Agent>, links: PeerLink[], requests: PeerRequest[] = []) {
    const neighbors = new Map<string, Set<string>>()
    const edges: Connection[] = []
    function connect(source: string, target: string, directed: boolean) {
        if (source === target || !agents.has(source) || !agents.has(target) || neighbors.get(source)?.has(target)) return
        if (!neighbors.has(source)) neighbors.set(source, new Set())
        if (!neighbors.has(target)) neighbors.set(target, new Set())
        neighbors.get(source)!.add(target)
        neighbors.get(target)!.add(source)
        edges.push({ source, target, directed })
    }
    for (const agent of agents.values()) if (agent.parent) connect(agent.parent, agent.id, true)
    for (const { source, target } of links) connect(source, target, false)

    // The two feeds refresh independently. A request itself proves the connection.
    for (const { requester, assignee } of requests) connect(requester, assignee, false)

    // Follow delegation across machines, but keep unrelated linked chats out of
    // the active workspace's picker and collaboration groups.
    const visible = new Set([...agents.values()].filter(agent => !agent.machine).map(agent => agent.id))
    for (const id of visible) for (const peer of neighbors.get(id) ?? []) visible.add(peer)
    for (const id of agents.keys()) if (!visible.has(id)) agents.delete(id)

    const priority = (agent: Agent) => Number(neighbors.has(agent.id)) * 4
        + (needsYou(agent) ? 2 : agent.state === 'Working' ? 1 : 0)
    const choices = [...agents.values()].sort((a, b) => priority(b) - priority(a) || timeOf(b.updated) - timeOf(a.updated))
    // Walk each connected group once, retaining the priority order for its rows.
    const parents = new Set(choices.map(agent => agent.parent))
    const creator = (agent: Agent) => parents.has(agent.id) && (!agent.parent || !agents.has(agent.parent))
    const byId = new Map<string, Collaboration>()
    const groups: Collaboration[] = []
    for (const agent of choices) {
        if (!neighbors.has(agent.id)) continue
        let group = byId.get(agent.id)
        if (!group) {
            const members = new Set([agent.id])
            group = { members, lead: agent, working: 0, attention: 0, peers: [], openRequests: [], updated: 0 }
            groups.push(group)
            for (const id of members) {
                byId.set(id, group)
                for (const peer of neighbors.get(id)!) members.add(peer)
            }
        }
        // Prefer a creator as the title. Break ties independently of live activity.
        const prefer = creator(agent) === creator(group.lead) ? agent.id < group.lead.id : creator(agent)
        if (prefer) group.lead = agent
        if (agent.state === 'Working') group.working++
        if (needsYou(agent)) group.attention++
        group.peers.push(agent)
        group.updated = Math.max(group.updated, timeOf(agent.updated), timeOf(agent.userRequest?.updated_at))
    }
    for (const link of links) {
        const group = byId.get(link.source)
        if (group?.members.has(link.target)) group.updated = Math.max(group.updated, timeOf(link.last_at))
    }
    for (const request of requests) {
        const group = byId.get(request.requester)
        if (!group?.members.has(request.assignee) || request.requester === request.assignee) continue
        group.openRequests.push(request)
        group.updated = Math.max(group.updated, timeOf(request.updated_at))
    }
    for (const group of groups) group.openRequests.sort((a, b) => timeOf(b.updated_at) - timeOf(a.updated_at))
    const rank = (group: Collaboration) => group.attention ? 2 : group.openRequests.length || group.working ? 1 : 0
    groups.sort((a, b) => rank(b) - rank(a) || b.updated - a.updated)
    return { agents, groups, byId, choices, edges, links }
}

export function agentGraph(network: ReturnType<typeof agentNetwork>, selected?: string) {
    const { agents, byId, choices, edges, links } = network
    const focus = selected ?? choices[0]?.id
    const group = focus ? byId.get(focus) : undefined
    const members = group?.members ?? new Set(focus && agents.has(focus) ? [focus] : [])
    const openRequests = group?.openRequests ?? []
    const messages = links.filter(link => members.has(link.source) && members.has(link.target))
        .sort((a, b) => timeOf(b.last_at) - timeOf(a.last_at))
    const connections = edges.filter(edge => members.has(edge.source))
        .sort((a, b) => a.source.localeCompare(b.source) || a.target.localeCompare(b.target))
    const due = new Map<string, number>()
    for (const { assignee } of openRequests) due.set(assignee, (due.get(assignee) ?? 0) + 1)
    return { choices, focus, members, connections, messages, openRequests, due }
}

// Filter after finding the group. Its focus may not be a request participant.
export function requestGraph(graph: ReturnType<typeof agentGraph>) {
    const members = new Set<string>()
    const pairs = new Map<string, Connection>()
    for (const { requester: source, assignee: target } of graph.openRequests) {
        members.add(source)
        members.add(target)
        pairs.set(JSON.stringify([source, target]), { source, target, directed: true })
    }
    return { ...graph, members, connections: [...pairs.values()], messages: [] }
}
