import type { AttentionItem } from '@/lib/api/attentionApi'
import type { PeerLink, PeerRequest } from '@/lib/api/conversationsApi'
import type { Mission } from '@/features/missions/model/missionApi'
import { missionTime, shortLine } from '@/features/missions/model/missionModel'
import { timeOf, type Chat } from './overviewModel'

export type Agent = {
    id: string
    parent?: string | null
    missionId?: string
    project: string
    title: string
    handle?: string | null
    state: 'Working' | 'Needs you' | 'Idle' | 'Stopped' | 'Waiting' | 'Closed' | 'Draft'
    preview?: string | null
    updated: string
    userRequest?: AttentionItem
    /** Only ordinary chats support inbox delivery controls. */
    inboxPaused?: boolean
}

export function agentsById(chats: Chat[], missions: Mission[], attention: AttentionItem[] = []) {
    const agents = new Map<string, Agent>()
    for (const chat of chats) {
        agents.set(chat.conversation_id, {
            id: chat.conversation_id, parent: chat.created_by_conversation_id,
            inboxPaused: chat.standing_role ? undefined : chat.inbox_paused ?? false,
            project: chat.project_path, title: chat.title, handle: chat.conversation_handle,
            state: chat.needs_attention ? 'Needs you' : chat.running ? 'Working'
                : chat.standing_role?.state === 'stopped' ? 'Stopped' : 'Idle',
            preview: chat.last_message_role === 'user' && chat.last_message_preview
                ? `You · ${chat.last_message_preview}` : chat.last_message_preview,
            updated: chat.updated_at,
        })
    }
    for (const mission of missions) {
        if (!mission.conversation_id || mission.fields.archived) continue
        agents.set(mission.conversation_id, {
            id: mission.conversation_id, parent: mission.source_conversation_id, missionId: mission.id,
            project: mission.project_path, title: mission.fields.title,
            state: mission.status === 'closed' ? 'Closed' : mission.status === 'needs_you' ? 'Needs you'
                : mission.waiting ? 'Waiting' : mission.status === 'running' ? 'Working' : 'Draft',
            preview: shortLine(mission), updated: missionTime(mission.updated_at),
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
