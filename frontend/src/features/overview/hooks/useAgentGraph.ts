import { useEffect, useMemo, useState } from 'react'
import { fetchPeerLinks, fetchPeerRequests } from '@/lib/api/conversationsApi'
import { useStore } from '@/store'
import { agentGraph, agentsById } from '../model/agentGraph'
import { useOverviewChats } from './useOverviewChats'

function useGraphFeed<T>(fetchFeed: (signal: AbortSignal) => Promise<T>) {
    const [data, setData] = useState<T>()
    const [error, setError] = useState(false)
    useEffect(() => {
        // Accepted messages may still be queued and haven't changed the live summary yet.
        const controller = new AbortController()
        let timer: number
        async function refresh() {
            try {
                const next = await fetchFeed(controller.signal)
                if (controller.signal.aborted) return
                setData(next)
                setError(false)
            } catch {
                if (!controller.signal.aborted) setError(true)
            }
            if (!controller.signal.aborted) timer = window.setTimeout(refresh, 15000)
        }
        void refresh()
        return () => { controller.abort(); window.clearTimeout(timer) }
    }, [fetchFeed])
    return { data, error }
}

export function useAgentGraph(initial?: string) {
    const { chats, loaded, failed, retry } = useOverviewChats()
    const missions = useStore(state => state.missionBoard)
    const { data: links, error } = useGraphFeed(fetchPeerLinks)
    const { data: requests, error: requestsFailed } = useGraphFeed(fetchPeerRequests)
    const [selected, setSelected] = useState(initial)
    const agents = useMemo(() => agentsById(chats, missions), [chats, missions])
    const graph = useMemo(() => agentGraph(agents, links ?? [], selected, requestsFailed ? [] : requests),
        [agents, links, selected, requests, requestsFailed])
    // Once the initial data arrives, unrelated activity must not switch the group under inspection.
    useEffect(() => {
        if (!selected && loaded && (links || error) && graph.focus) setSelected(graph.focus)
    }, [selected, loaded, links, error, graph.focus])
    return { graph, agents, links, error, requestsFailed, requestsLoading: !requests && !requestsFailed, setSelected, selected, loaded, failed, retry }
}
