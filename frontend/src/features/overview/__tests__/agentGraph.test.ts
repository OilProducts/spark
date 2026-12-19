import { act, renderHook } from '@testing-library/react'
import { expect, it, onTestFinished, vi } from 'vitest'
import * as api from '@/lib/api/conversationsApi'
import { notifyEnvironmentLinksChanged, resetActiveEnvironmentForTests } from '@/lib/activeEnvironment'
import { switchEnvironment } from '@/test/environments'
import * as overview from '../hooks/useOverviewChats'
import { useAgentData, useAgentGraph } from '../hooks/useAgentGraph'
import { computeElkLayout } from '../model/agentLayout'
import { buildRoundedPolylinePath } from '@/lib/edgeRouting'
import { agentGraph, agentNetwork, agentsById, linkedAgentNetwork, requestGraph } from '../model/agentGraph'

const listeners = new Set<() => void>()
vi.mock('@/features/workspace/services/peerChanges', () => ({
    subscribePeerChanges: (refresh: () => void) => {
        listeners.add(refresh)
        return () => listeners.delete(refresh)
    },
}))

const chat = (id: string, parent?: string) => ({
    conversation_id: id, title: id, created_by_conversation_id: parent, revision: '1',
    created_at: '', updated_at: '', project_path: '/notes',
})
const link = (source: string, target: string, second: number) => ({
    source, target, count: 1, last_at: '2026-12-17T01:01:0' + second + 'Z',
})

it('keeps creator direction distinct from message traffic, even with cycles and missing peers', () => {
    const agents = agentsById([chat('a'), chat('b', 'a'), chat('c'), chat('d', 'absent')], [])
    const graph = agentGraph(agentNetwork(agents, [
        link('b', 'a', 3), link('a', 'b', 1), link('b', 'c', 4), link('c', 'a', 2),
        link('absent', 'c', 6), link('d', 'absent', 5),
    ]), 'c')
    expect(graph.members).toEqual(new Set(['a', 'b', 'c']))
    expect(graph.connections).toEqual([
        { source: 'a', target: 'b', directed: true },
        { source: 'b', target: 'c', directed: false },
        { source: 'c', target: 'a', directed: false },
    ])
    expect(graph.messages.map(m => [m.source, m.target])).toEqual([['b', 'c'], ['b', 'a'], ['c', 'a'], ['a', 'b']])
    expect(agentGraph(agentNetwork(agents, []), 'absent').members.size).toBe(0)
})

it('follows remote creation, replies and further delegation, even with identical IDs and handles', () => {
    const same = { ...chat('a'), conversation_handle: 'artist' }
    const network = linkedAgentNetwork('desk', {
        chats: [same, chat('@laptop/a')], requests: [],
        links: [{ ...link('a', 'a', 2), source_environment_id: 'laptop' }],
    }, [{
        environmentId: 'laptop', label: 'Travel',
        chats: [{ ...same, remote_creator: { environmentId: 'desk', conversationId: 'a' } }, chat('b'), chat('other'), chat('separate', 'other')],
        links: [{ ...link('a', 'a', 1), source_environment_id: 'desk' }],
        requests: [{ id: 'r', requester: 'a', assignee: 'b', message: 'Check', status: 'open', version: 1, updated_at: '', update: null }],
    }, {
        environmentId: 'studio', label: 'Studio',
        chats: [{ ...same, remote_creator: { environmentId: 'laptop', conversationId: 'b' } }], links: [], requests: [],
    }], [])
    expect(network.groups).toHaveLength(1)
    const graph = agentGraph(network, 'a')
    expect(graph.choices).toHaveLength(5)
    expect(graph.members.size).toBe(4)
    expect(graph.members.has('@laptop/a')).toBe(false)
    const remote = graph.choices.find(a => a.machine?.environmentId === 'laptop' && a.handle === 'artist')!
    expect(remote.machine).toEqual({ environmentId: 'laptop', label: 'Travel', conversationId: 'a' })
    expect(graph.connections).toContainEqual({ source: 'a', target: remote.id, directed: true })
    expect(graph.messages.map(m => [m.source, m.target])).toEqual([[remote.id, 'a'], ['a', remote.id]])
    const [request] = graph.openRequests
    expect(request.requester).toBe(remote.id)
    expect(network.agents.get(request.assignee)?.machine?.conversationId).toBe('b')
    expect(graph.choices.find(agent => agent.machine?.environmentId === 'studio')?.parent).toBe(request.assignee)
})

it('keeps an unavailable sender’s latest contact across multiple recipients', () => {
    const sender = { source_environment_id: 'studio', source_handle: 'blue-bird' }
    const { groups } = linkedAgentNetwork('desk', {
        chats: [chat('a'), chat('b')], requests: [],
        links: [{ ...link('x', 'a', 4), ...sender }, { ...link('x', 'b', 2), ...sender }],
    }, [], [])
    expect(groups).toHaveLength(1)
    expect(groups[0].peers).toHaveLength(3)
    expect(groups[0].peers.find(peer => peer.machine)?.updated).toBe('2026-12-17T01:01:04Z')
})

it('includes the host from a linked workspace and isolates failed, removed and recovered links', async () => {
    onTestFinished(() => { vi.restoreAllMocks(); vi.useRealTimers(); resetActiveEnvironmentForTests() })
    await switchEnvironment('desk')
    vi.useFakeTimers()
    notifyEnvironmentLinksChanged(() => ['desk', 'laptop'].map(environment_id => ({ environment_id, label: environment_id, origin: '', created_at: '' })))
    vi.spyOn(overview, 'useOverviewChats').mockReturnValue({ chats: [chat('a')], loaded: true, failed: false, retry: vi.fn() })
    vi.spyOn(api, 'fetchPeerLinks').mockResolvedValue([{ ...link('a', 'a', 1), source_environment_id: 'local' }])
    vi.spyOn(api, 'fetchPeerRequests').mockResolvedValue([])
    let offline = true
    const read = vi.spyOn(api, 'fetchMachineGraph').mockImplementation(async machine => {
        if (machine === 'laptop' && offline) throw new Error('offline')
        return { chats: [{ ...chat('a'), remote_creator: { environmentId: 'desk', conversationId: 'a' } }], links: [], requests: [] }
    })
    const { result, unmount } = renderHook(() => useAgentData())
    const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    await advance(0)
    expect(read.mock.calls.map(([id, target]) => [id, target])).toEqual([['laptop', 'laptop'], ['local', null]])
    expect(result.current.unavailable).toEqual(['laptop'])
    expect(result.current.network.groups[0].members.size).toBe(2)
    offline = false
    await advance(15_000)
    expect(result.current.unavailable).toEqual([])
    expect(result.current.network.groups[0].members.size).toBe(3)
    await act(async () => { notifyEnvironmentLinksChanged(links => links.filter(link => link.environment_id !== 'laptop')) })
    expect(result.current.network.groups[0].members.size).toBe(2)
    unmount()
    const count = read.mock.calls.length
    await advance(15_000)
    expect(read).toHaveBeenCalledTimes(count)
})

it('uses a migrated chat ID across projects and opens a waiting chat ahead of busy peers', () => {
    const agents = agentsById([
        { ...chat('lead'), running: true },
        { ...chat('expert', 'mission-chat'), needs_attention: true, running: true },
        { ...chat('mission-chat', 'lead'), project_path: '/archive' },
    ])
    const graph = agentGraph(agentNetwork(agents, []))
    expect(graph.focus).toBe('expert')
    expect(graph.members).toEqual(new Set(['lead', 'expert', 'mission-chat']))
    expect(agents.get('mission-chat')).toMatchObject({ state: 'Idle', project: '/archive' })
})

it('filters after grouping and keeps one arrow per direction, even for peers other than the focus', () => {
    const agents = agentsById([chat('editor'), chat('curator', 'editor'), chat('artist'), chat('guide'), chat('visitor')], [])
    const request = {
        id: 'q', requester: 'curator', assignee: 'artist', message: 'Select a painting.', status: 'open' as const,
        update: null, version: 1, updated_at: '2026-12-17T01:01:05Z',
    }
    expect(agentGraph(agentNetwork(agents, [], [request]), 'artist').due.get('artist')).toBe(1)
    const graph = agentGraph(agentNetwork(agents, [link('artist', 'curator', 1)], [
        { ...request, id: 'unrelated', requester: 'guide', assignee: 'visitor' },
        { ...request, id: 'missing', assignee: 'absent' },
        { ...request, id: 'another', updated_at: '2026-12-17T01:01:01Z' },
        request,
        { ...request, id: 'reverse', requester: 'artist', assignee: 'curator', updated_at: '2026-12-17T01:01:06Z' },
    ]), 'editor')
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

it('groups across projects, prioritizes attention, and omits isolated and missing conversations', () => {
    const agents = agentsById([
        chat('editor'), chat('photos', 'editor'), { ...chat('rights'), project_path: '/museum' },
        chat('author'), chat('artist'), chat('quiet'), chat('reader', 'quiet'), chat('alone', 'missing'),
    ], [{ kind: 'user_request', id: 'q', conversation_id: 'rights', question: 'Allow prints?', title: '', project_path: '/museum', updated_at: '' }])
    const { groups } = agentNetwork(agents, [link('photos', 'rights', 1), link('alone', 'missing', 2), link('alone', 'alone', 3)], [{
        id: 'cover', requester: 'author', assignee: 'artist', message: 'Choose a cover.', status: 'open',
        update: null, version: 1, updated_at: '2026-12-17T01:01:05Z',
    }])
    expect(groups.map(g => g.members)).toEqual([
        new Set(['editor', 'photos', 'rights']), new Set(['author', 'artist']), new Set(['quiet', 'reader']),
    ])
    expect(groups[0].peers[0].userRequest?.question).toBe('Allow prints?')
    expect(groups[0].attention).toBe(1)
    expect(groups[0].lead.id).toBe('editor')
    expect(groups[1].openRequests[0].message).toBe('Choose a cover.')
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
    const { result, unmount } = renderHook(() => useAgentGraph(useAgentData(), 'curator'))
    const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    await advance(0)
    expect(result.current.graph.due.get('artist')).toBe(1)
    await advance(15000)
    expect(requests).toHaveBeenCalledTimes(1)
    await act(async () => { listeners.forEach(refresh => refresh()) })
    expect(result.current.requestsFailed).toBe(true)
    expect(result.current.graph.due.size).toBe(0)
    expect(result.current.graph.messages).toHaveLength(1)
    await advance(15000)
    expect(result.current.requestsFailed).toBe(false)
    unmount()
    await advance(15000)
    expect(requests).toHaveBeenCalledTimes(3)
    expect(links).toHaveBeenCalledTimes(2)
    expect(listeners.size).toBe(0)
})

it('coalesces changes during an in-flight load and fetches once more before going idle', async () => {
    onTestFinished(() => vi.restoreAllMocks())
    vi.spyOn(overview, 'useOverviewChats').mockReturnValue({ chats: [], loaded: true, failed: false, retry: vi.fn() })
    vi.spyOn(api, 'fetchPeerRequests').mockResolvedValue([])
    let finish!: () => void
    const links = vi.spyOn(api, 'fetchPeerLinks').mockImplementationOnce(() => new Promise(resolve => {
        finish = () => resolve([])
    })).mockResolvedValue([link('a', 'b', 1)])
    const { result, unmount } = renderHook(() => useAgentData())
    await act(async () => {
        listeners.forEach(refresh => refresh())
        listeners.forEach(refresh => refresh())
        expect(links).toHaveBeenCalledTimes(1)
        finish()
    })
    expect(result.current.links).toEqual([link('a', 'b', 1)])
    expect(links).toHaveBeenCalledTimes(2)
    unmount()
})

it('positions linked chats and routes their connection', async () => {
    const nodes = ['curator', 'artist'].map(id => ({ id, width: 270, height: 166, position: { x: 0, y: 0 }, data: {} }))
    const { layoutMap, routes } = await computeElkLayout(nodes, [{ id: 'message', source: 'curator', target: 'artist' }])
    expect(layoutMap.get('artist')!.y).toBeGreaterThan(layoutMap.get('curator')!.y!)
    const section = routes[0].sections![0]
    expect(buildRoundedPolylinePath([section.startPoint, ...section.bendPoints ?? [], section.endPoint])).toMatch(/^M .+ L /)
})
