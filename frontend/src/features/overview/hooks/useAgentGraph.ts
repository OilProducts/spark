import { useEffect, useMemo, useState } from 'react'
import { fetchPeerLinks, type PeerLink } from '@/lib/api/conversationsApi'
import { useStore } from '@/store'
import { agentGraph, agentsById } from '../model/agentGraph'
import { useOverviewChats } from './useOverviewChats'

export function useAgentGraph(initial?: string) {
    const { chats, loaded, failed, retry } = useOverviewChats()
    const missions = useStore(state => state.missionBoard)
    const [links, setLinks] = useState<PeerLink[]>()
    const [error, setError] = useState(false)
    const [selected, setSelected] = useState(initial)
    useEffect(() => {
        // Accepted messages may still be queued and haven't changed the live summary yet.
        const controller = new AbortController()
        let timer: number
        async function refresh() {
            try {
                const next = await fetchPeerLinks(controller.signal)
                if (controller.signal.aborted) return
                setLinks(next)
                setError(false)
            } catch {
                if (!controller.signal.aborted) setError(true)
            }
            if (!controller.signal.aborted) timer = window.setTimeout(refresh, 15000)
        }
        void refresh()
        return () => { controller.abort(); window.clearTimeout(timer) }
    }, [])
    const agents = useMemo(() => agentsById(chats, missions), [chats, missions])
    const graph = useMemo(() => agentGraph(agents, links ?? [], selected), [agents, links, selected])
    // Once the initial data arrives, unrelated activity must not switch the group under inspection.
    useEffect(() => {
        if (!selected && loaded && (links || error) && graph.focus) setSelected(graph.focus)
    }, [selected, loaded, links, error, graph.focus])
    return { graph, agents, links, error, setSelected, selected, loaded, failed, retry }
}
