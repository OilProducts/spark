import { useEffect, useMemo, useState } from 'react'
import { fetchMachineGraph, fetchPeerLinks, fetchPeerRequests, interruptConversationTurnValidated, setInboxPaused } from '@/lib/api/conversationsApi'
import { useActiveEnvironment } from '@/lib/activeEnvironment'
import type { AttentionItem } from '@/lib/api/attentionApi'
import { subscribePeerChanges } from '@/features/workspace/services/peerChanges'
import { agentGraph, linkedAgentNetwork, type Agent, type LinkedGraph } from '../model/agentGraph'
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

function useLinkedGraphs(hasChats: boolean) {
    const { activeEnvironmentId, localDescriptor, links } = useActiveEnvironment()
    const localId = localDescriptor?.environment_id
    const localName = localDescriptor?.display_name
    const activeId = activeEnvironmentId ?? localId ?? ''
    const machines = useMemo(() => {
        // With no active chat there cannot be a connected group to follow.
        if (!hasChats || !activeId) return []
        const targets = links.filter(link => link.environment_id !== activeId && link.environment_id !== localId)
            .map(link => ({ key: JSON.stringify(link), environmentId: link.environment_id, label: link.label.trim() || link.environment_id.slice(0, 8) }))
        if (activeEnvironmentId && localId) targets.push({ key: localId, environmentId: localId, label: localName || 'This machine' })
        return targets
    }, [hasChats, activeId, activeEnvironmentId, localId, localName, links])
    const [results, setResults] = useState(new Map<string, LinkedGraph | null>())
    // Only the mounted workspace has a live subscription. Refresh the other
    // machines independently so one offline link never blocks the rest.
    useEffect(() => {
        const lifetime = new AbortController()
        const timers = new Map<string, number>()
        const keys = new Set(machines.map(machine => machine.key))
        async function refresh(machine: typeof machines[number]) {
            const { environmentId } = machine
            let graph: LinkedGraph | null = null
            try {
                const signal = AbortSignal.any([lifetime.signal, AbortSignal.timeout(10_000)])
                const data = await fetchMachineGraph(environmentId, environmentId === localId ? null : environmentId, signal)
                graph = { ...machine, ...data }
            } catch {
                // Drop stale activity and requests until this machine answers again.
            }
            if (lifetime.signal.aborted) return
            setResults(prev => new Map([...prev].filter(([key]) => keys.has(key))).set(machine.key, graph))
            timers.set(environmentId, window.setTimeout(() => refresh(machine), 15_000))
        }
        for (const machine of machines) void refresh(machine)
        return () => {
            lifetime.abort()
            timers.forEach(timer => window.clearTimeout(timer))
        }
    }, [machines, localId])
    const others = useMemo(() => machines.flatMap(machine => results.get(machine.key) ?? []), [machines, results])
    const unavailable = machines.filter(machine => results.get(machine.key) === null).map(machine => machine.label)
    return { activeId, others, unavailable, loading: machines.some(machine => !results.has(machine.key)) }
}

export function useAgentData(attention?: AttentionItem[] | null) {
    const overview = useOverviewChats()
    const { data: links, error } = useGraphFeed(fetchPeerLinks)
    const { data: requests, error: requestsFailed } = useGraphFeed(fetchPeerRequests)
    const { activeId, others, unavailable, loading: machinesLoading } = useLinkedGraphs(overview.chats.length > 0)
    const network = useMemo(() => linkedAgentNetwork(activeId, {
        chats: overview.chats, links: links ?? [], requests: requestsFailed ? [] : requests ?? [],
    }, others, attention ?? []), [activeId, others, overview.chats, attention, links, requests, requestsFailed])
    return { ...overview, network, links, error, requestsFailed, requestsLoading: !requests && !requestsFailed, unavailable, machinesLoading }
}

export type AgentData = ReturnType<typeof useAgentData>

export function useAgentGraph(data: AgentData, initial?: string) {
    const { network, loaded, links, error, machinesLoading } = data
    const [selected, setSelected] = useState(initial)
    const graph = useMemo(() => agentGraph(network, selected), [network, selected])
    // Once the initial data arrives, unrelated activity must not switch the group under inspection.
    useEffect(() => {
        if (!selected && loaded && !machinesLoading && (links || error) && graph.focus) setSelected(graph.focus)
    }, [selected, loaded, links, error, machinesLoading, graph.focus])
    async function controlChats(chats: Agent[], action: 'pause' | 'resume' | 'interrupt') {
        const results = await Promise.allSettled(chats.map(async chat => {
            if (chat.machine) throw new Error('Chat controls are local only.')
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
