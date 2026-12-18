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
}

export function agentsById(chats: Chat[], missions: Mission[]) {
    const agents = new Map<string, Agent>()
    for (const chat of chats) {
        agents.set(chat.conversation_id, {
            id: chat.conversation_id, parent: chat.created_by_conversation_id,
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
    return agents
}

type Connection = { source: string; target: string; directed: boolean }

// Keep one connector per pair. A reply never changes who created whom.
export function agentGraph(agents: Map<string, Agent>, links: PeerLink[], selected?: string, requests: PeerRequest[] = []) {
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
        + (agent.state === 'Needs you' ? 2 : agent.state === 'Working' ? 1 : 0)
    const choices = [...agents.values()].sort((a, b) => priority(b) - priority(a) || timeOf(b.updated) - timeOf(a.updated))
    const focus = selected ?? choices[0]?.id
    const members = new Set<string>()
    if (focus && agents.has(focus)) members.add(focus)
    for (const id of members) for (const peer of neighbors.get(id) ?? []) members.add(peer)
    const messages = links.filter(link => members.has(link.source) && members.has(link.target))
        .sort((a, b) => timeOf(b.last_at) - timeOf(a.last_at))
    const connections = edges.filter(edge => members.has(edge.source))
        .sort((a, b) => a.source.localeCompare(b.source) || a.target.localeCompare(b.target))
    const openRequests = requests.filter(r => members.has(r.requester) && members.has(r.assignee))
        .sort((a, b) => timeOf(b.updated_at) - timeOf(a.updated_at))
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
