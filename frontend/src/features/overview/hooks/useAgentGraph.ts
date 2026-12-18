import { useEffect, useMemo, useState } from 'react'
import { fetchPeerLinks, fetchPeerRequests, interruptConversationTurnValidated, setInboxPaused } from '@/lib/api/conversationsApi'
import type { AttentionItem } from '@/lib/api/attentionApi'
import { subscribePeerChanges } from '@/features/workspace/services/peerChanges'
import { useStore } from '@/store'
import { agentGraph, agentNetwork, agentsById, type Agent } from '../model/agentGraph'
import { useOverviewChats } from './useOverviewChats'

function useGraphFeed<T>(fetchFeed: (signal: AbortSignal) => Promise<T>) {
    const [data, setData] = useState<T>()
    const [error, setError] = useState(false)
    useEffect(() => {
        const controller = new AbortController()
        let timer: number
        let busy = false
        let pending = false
        async function refresh() {
            if (busy) {
                pending = true
                return
            }
            window.clearTimeout(timer)
            busy = true
            try {
                const next = await fetchFeed(controller.signal)
                if (controller.signal.aborted) return
                setData(next)
                setError(false)
            } catch {
                if (controller.signal.aborted) return
                setError(true)
                timer = window.setTimeout(refresh, 15000)
            }
            busy = false
            if (pending) {
                pending = false
                void refresh()
            }
        }
        const unsubscribe = subscribePeerChanges(refresh)
        void refresh()
        return () => { unsubscribe(); controller.abort(); window.clearTimeout(timer) }
    }, [fetchFeed])
    return { data, error }
}

export function useAgentData(attention?: AttentionItem[] | null) {
    const overview = useOverviewChats()
    const missions = useStore(state => state.missionBoard)
    const { data: links, error } = useGraphFeed(fetchPeerLinks)
    const { data: requests, error: requestsFailed } = useGraphFeed(fetchPeerRequests)
    const network = useMemo(() => agentNetwork(agentsById(overview.chats, missions, attention ?? []), links ?? [], requestsFailed ? [] : requests),
        [overview.chats, missions, attention, links, requests, requestsFailed])
    return { ...overview, network, links, error, requestsFailed, requestsLoading: !requests && !requestsFailed }
}

export type AgentData = ReturnType<typeof useAgentData>

export function useAgentGraph(data: AgentData, initial?: string) {
    const { network, loaded, links, error } = data
    const [selected, setSelected] = useState(initial)
    const graph = useMemo(() => agentGraph(network, selected), [network, selected])
    // Once the initial data arrives, unrelated activity must not switch the group under inspection.
    useEffect(() => {
        if (!selected && loaded && (links || error) && graph.focus) setSelected(graph.focus)
    }, [selected, loaded, links, error, graph.focus])
    async function controlChats(chats: Agent[], action: 'pause' | 'resume' | 'interrupt') {
        const results = await Promise.allSettled(chats.map(async chat => {
            if (action !== 'interrupt') return setInboxPaused(chat.id, action === 'pause')
            if (!await interruptConversationTurnValidated(chat.id, chat.project, null)) {
                throw new Error('The turn ended or does not support Stop.')
            }
        }))
        data.retry()
        return results.flatMap((result, i) => {
            if (result.status === 'fulfilled') return []
            const chat = chats[i]
            const message = result.reason instanceof Error ? result.reason.message : 'Couldn’t update this chat.'
            return [`${chat.title} (${chat.handle || chat.id}) — ${message}`]
        })
    }
    return { ...data, graph, agents: network.agents, setSelected, selected, controlChats }
}
