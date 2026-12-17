import { expect, it } from 'vitest'
import { agentGraph, agentsById } from '../model/agentGraph'

const chat = (id: string, parent?: string) => ({
    conversation_id: id, title: id, created_by_conversation_id: parent, revision: '1',
    created_at: '', updated_at: '', project_path: '/notes',
})
const link = (source: string, target: string, second: number) => ({
    source, target, count: 1, last_at: '2026-12-17T01:01:0' + second + 'Z',
})

it('keeps creator direction distinct from message traffic, even with cycles and missing peers', () => {
    const agents = agentsById([chat('a'), chat('b', 'a'), chat('c'), chat('d', 'absent')], [])
    const graph = agentGraph(agents, [
        link('b', 'a', 3), link('a', 'b', 1), link('b', 'c', 4), link('c', 'a', 2),
        link('absent', 'c', 6), link('d', 'absent', 5),
    ], 'c')
    expect(graph.members).toEqual(new Set(['a', 'b', 'c']))
    expect(graph.connections).toEqual([
        { source: 'a', target: 'b', created: true },
        { source: 'b', target: 'c', created: false },
        { source: 'c', target: 'a', created: false },
    ])
    expect(graph.messages.map(m => [m.source, m.target])).toEqual([['b', 'c'], ['b', 'a'], ['c', 'a'], ['a', 'b']])
    expect(agentGraph(agents, [], 'absent').members.size).toBe(0)
})

it('uses the mission conversation identity across projects and opens a waiting chat ahead of busy peers', () => {
    const agents = agentsById([
        { ...chat('lead'), running: true },
        { ...chat('expert', 'mission-chat'), needs_attention: true, running: true },
    ], [{
        id: 'mission', conversation_id: 'mission-chat', project_path: '/archive', source_conversation_id: 'lead',
        status: 'running', waiting: true, wait_reason: 'Next shipment', revision: 1,
        fields: { title: 'Exhibits', description: '', archived: false }, activity: [],
    }])
    const graph = agentGraph(agents, [])
    expect(graph.focus).toBe('expert')
    expect(graph.members).toEqual(new Set(['lead', 'expert', 'mission-chat']))
    expect(agents.get('mission-chat')).toMatchObject({ state: 'Waiting', project: '/archive', missionId: 'mission' })
})
