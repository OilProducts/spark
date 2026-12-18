import { act, renderHook } from '@testing-library/react'
import { expect, it, onTestFinished, vi } from 'vitest'
import * as api from '@/lib/api/conversationsApi'
import * as overview from '../hooks/useOverviewChats'
import { useAgentGraph } from '../hooks/useAgentGraph'
import { agentGraph, agentsById, requestGraph } from '../model/agentGraph'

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
        { source: 'a', target: 'b', directed: true },
        { source: 'b', target: 'c', directed: false },
        { source: 'c', target: 'a', directed: false },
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

it('filters after grouping and keeps one arrow per direction, even for peers other than the focus', () => {
    const agents = agentsById([chat('editor'), chat('curator', 'editor'), chat('artist'), chat('guide'), chat('visitor')], [])
    const request = {
        id: 'q', requester: 'curator', assignee: 'artist', message: 'Select a painting.', status: 'open' as const,
        update: null, version: 1, updated_at: '2026-12-17T01:01:05Z',
    }
    expect(agentGraph(agents, [], 'artist', [request]).due.get('artist')).toBe(1)
    const graph = agentGraph(agents, [link('artist', 'curator', 1)], 'editor', [
        { ...request, id: 'unrelated', requester: 'guide', assignee: 'visitor' },
        { ...request, id: 'missing', assignee: 'absent' },
        { ...request, id: 'another', updated_at: '2026-12-17T01:01:01Z' },
        request,
        { ...request, id: 'reverse', requester: 'artist', assignee: 'curator', updated_at: '2026-12-17T01:01:06Z' },
    ])
    expect(graph.openRequests.map(r => r.id)).toEqual(['reverse', 'q', 'another'])
    expect(graph.due).toEqual(new Map([['artist', 2], ['curator', 1]]))
    expect(graph.messages).toEqual([link('artist', 'curator', 1)])
    const filtered = requestGraph(graph)
    expect(filtered.focus).toBe('editor')
    expect(filtered.members).toEqual(new Set(['artist', 'curator']))
    expect(filtered.connections).toEqual([
        { source: 'artist', target: 'curator', directed: true },
        { source: 'curator', target: 'artist', directed: true },
    ])
    expect(filtered.messages).toEqual([])
    expect(agents.get('curator')?.state).toBe('Idle')
})

it('drops stale responsibility on a failed refresh, keeps links live and stops when closed', async () => {
    vi.useFakeTimers()
    onTestFinished(() => { vi.restoreAllMocks(); vi.useRealTimers() })
    vi.spyOn(overview, 'useOverviewChats').mockReturnValue({
        chats: [chat('curator'), chat('artist')], loaded: true, failed: false, retry: vi.fn(),
    })
    const links = vi.spyOn(api, 'fetchPeerLinks').mockResolvedValue([link('curator', 'artist', 1)])
    const requests = vi.spyOn(api, 'fetchPeerRequests').mockResolvedValueOnce([{
        id: 'frame', requester: 'curator', assignee: 'artist', message: 'Frame the print.', status: 'open',
        update: null, updated_at: '2026-12-17T01:01:01Z', version: 2,
    }]).mockRejectedValueOnce(new Error('offline')).mockResolvedValue([])
    const { result, unmount } = renderHook(() => useAgentGraph('curator'))
    const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    await advance(0)
    expect(result.current.graph.due.get('artist')).toBe(1)
    await advance(15000)
    expect(result.current.requestsFailed).toBe(true)
    expect(result.current.graph.due.size).toBe(0)
    expect(result.current.graph.messages).toHaveLength(1)
    await advance(15000)
    expect(result.current.requestsFailed).toBe(false)
    unmount()
    await advance(15000)
    expect(requests).toHaveBeenCalledTimes(3)
    expect(links).toHaveBeenCalledTimes(3)
})
