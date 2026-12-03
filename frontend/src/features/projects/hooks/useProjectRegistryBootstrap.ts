import { useEffect, useRef } from 'react'

import { getActiveEnvironmentId, useActiveEnvironment } from '@/lib/activeEnvironment'
import { fetchProjectRegistryValidated } from '@/lib/api/workspaceApi'

import { extractApiErrorMessage, toHydratedProjectRecord } from '../model/projectsHomeState'

const PROJECT_REGISTRY_RETRY_MS = 5000

type UseProjectRegistryBootstrapArgs = {
    hydrateProjectRegistry: (projects: ReturnType<typeof toHydratedProjectRecord>[]) => void
    enabled?: boolean
    onError?: (message: string | null) => void
}

export function useProjectRegistryBootstrap({
    hydrateProjectRegistry,
    enabled = true,
    onError,
}: UseProjectRegistryBootstrapArgs) {
    const { activeEnvironmentId } = useActiveEnvironment()
    const hydrateRef = useRef(hydrateProjectRegistry)
    hydrateRef.current = hydrateProjectRegistry
    const onErrorRef = useRef(onError)
    onErrorRef.current = onError

    const loadBootstrapRef = useRef<(() => Promise<void>) | null>(null)
    const cancelBootstrapRef = useRef<(() => void) | null>(null)

    useEffect(() => {
        let canceled = false
        let latestRequest = 0
        let activeBootstrapRequest: number | null = null
        let retryTimer: ReturnType<typeof setTimeout> | undefined
        const environmentId = activeEnvironmentId

        const clearRetry = () => {
            if (retryTimer !== undefined) {
                clearTimeout(retryTimer)
                retryTimer = undefined
            }
        }

        const isCurrent = (requestId: number) =>
            !canceled && requestId === latestRequest && getActiveEnvironmentId() === environmentId

        const loadProjectRegistry = async (source: 'bootstrap' | 'live') => {
            clearRetry()
            const requestId = ++latestRequest
            activeBootstrapRequest = source === 'bootstrap' ? requestId : null
            try {
                const projects = await fetchProjectRegistryValidated()
                if (!isCurrent(requestId)) {
                    return
                }
                if (activeBootstrapRequest === requestId) {
                    activeBootstrapRequest = null
                }
                hydrateRef.current(projects.map(toHydratedProjectRecord))
                onErrorRef.current?.(null)
            } catch (error) {
                if (!isCurrent(requestId)) {
                    return
                }
                const message = extractApiErrorMessage(error, 'Unable to load available projects.')
                // Spark may be restarting: keep trying, so the list fills in once it is back.
                retryTimer = setTimeout(() => { void loadProjectRegistry(source) }, PROJECT_REGISTRY_RETRY_MS)
                if (onErrorRef.current) {
                    onErrorRef.current(message)
                    return
                }
                console.error(error)
            }
        }

        const onLiveEvent = () => {
            void loadProjectRegistry('live')
        }

        loadBootstrapRef.current = () => loadProjectRegistry('bootstrap')
        cancelBootstrapRef.current = () => {
            clearRetry()
            if (activeBootstrapRequest !== null && activeBootstrapRequest === latestRequest) {
                latestRequest += 1
                activeBootstrapRequest = null
            }
        }
        window.addEventListener('spark:projects-live-event', onLiveEvent)

        return () => {
            canceled = true
            clearRetry()
            loadBootstrapRef.current = null
            cancelBootstrapRef.current = null
            window.removeEventListener('spark:projects-live-event', onLiveEvent)
        }
    }, [activeEnvironmentId])

    useEffect(() => {
        if (!enabled) {
            cancelBootstrapRef.current?.()
            onErrorRef.current?.(null)
            return
        }
        void loadBootstrapRef.current?.()
    }, [activeEnvironmentId, enabled])
}
