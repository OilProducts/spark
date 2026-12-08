import { shallow } from 'zustand/shallow'
import { useCallback, useEffect, useMemo, useRef } from 'react'

import { fetchRunsListValidated, parseRunRecordPayload } from '@/lib/api/attractorApi'
import { UNREACHABLE_MESSAGE } from '@/lib/fetchSpark'
import { useStore } from '@/store'

import type { RunRecord } from '../model/shared'
import { RUNS_TRANSPORT_LOST_EVENT, useRunsTransportReconnectSignal } from '../services/runsTransportReconnect'

const logUnexpectedRunError = (error: unknown) => {
    if (error instanceof Error && error.name === 'ApiHttpError') {
        return
    }
    console.error(error)
}

const runSortKey = (run: RunRecord) => run.started_at || run.ended_at || ''

const compareRunOrder = (left: RunRecord, right: RunRecord) => {
    const leftKey = runSortKey(left)
    const rightKey = runSortKey(right)
    if (leftKey === rightKey) return 0
    return rightKey > leftKey ? 1 : -1
}

const findInsertIndex = (runs: RunRecord[], target: RunRecord) => {
    let low = 0
    let high = runs.length
    while (low < high) {
        const mid = (low + high) >>> 1
        if (compareRunOrder(runs[mid], target) <= 0) {
            low = mid + 1
        } else {
            high = mid
        }
    }
    return low
}

export const mergeRunUpsert = (currentRuns: RunRecord[], nextRun: RunRecord) => {
    const existingIndex = currentRuns.findIndex((run) => run.run_id === nextRun.run_id)
    if (existingIndex === -1) {
        const insertIndex = findInsertIndex(currentRuns, nextRun)
        const nextRuns = currentRuns.slice()
        nextRuns.splice(insertIndex, 0, nextRun)
        return nextRuns
    }
    if (runSortKey(currentRuns[existingIndex]) === runSortKey(nextRun)) {
        const nextRuns = currentRuns.slice()
        nextRuns[existingIndex] = nextRun
        return nextRuns
    }
    const withoutExisting = currentRuns.slice()
    withoutExisting.splice(existingIndex, 1)
    const insertIndex = findInsertIndex(withoutExisting, nextRun)
    withoutExisting.splice(insertIndex, 0, nextRun)
    return withoutExisting
}

/** Every project's runs; each run names its own project. */
export function useRunsList({
    selectedRunId,
    manageSync = true,
}: {
    selectedRunId: string | null
    manageSync?: boolean
}) {
    const sort = useStore((state) => state.clientRunPresentation.sort)
    const runsListSession = useStore((state) => state.runsListSession)
    const updateRunsListSession = useStore((state) => state.updateRunsListSession)
    const reconnectSignal = useRunsTransportReconnectSignal(manageSync)
    const requestRefresh = useRef<() => Promise<void>>(async () => {})
    const fetchRuns = useCallback(() => requestRefresh.current(), [])

    useEffect(() => {
        // The run list always loads: the activity bar shows what is running.
        if (!manageSync) {
            return
        }

        let activeRequest: AbortController | null = null
        let pendingRefresh = false
        // Live upserts that arrive while a fetch is out may be newer than its snapshot.
        let liveDuringRequest = new Map<string, RunRecord>()
        let closed = false

        const handleLiveRunUpsert = (event: Event) => {
            const detail = event instanceof CustomEvent ? event.detail : null
            const nextRun = parseRunRecordPayload(detail?.run)
            if (!nextRun) {
                return
            }
            if (activeRequest) liveDuringRequest.set(nextRun.run_id, nextRun)
            useStore.getState().reconcileRunRecord(nextRun.run_id, 'live', nextRun)
            const { runs, goneRunIds } = useStore.getState().runsListSession
            // One run's update says nothing about the rest of the list: its load state stays.
            updateRunsListSession({
                runs: mergeRunUpsert(runs, nextRun),
                // Spark tells of this run, so it is there now, even if it once said it wasn't.
                ...goneRunIds?.includes(nextRun.run_id) ? { goneRunIds: goneRunIds.filter((id) => id !== nextRun.run_id) } : {},
            }, 'live')
        }

        const refresh = async (): Promise<void> => {
            if (closed) return
            if (activeRequest) {
                pendingRefresh = true
                return
            }
            const request = new AbortController()
            activeRequest = request
            liveDuringRequest = new Map()
            updateRunsListSession({ status: 'loading', error: null })
            let succeeded = false
            try {
                const data = await fetchRunsListValidated(null, request.signal)
                if (activeRequest !== request || request.signal.aborted) return
                updateRunsListSession({
                    runs: [...liveDuringRequest.values()].reduce(mergeRunUpsert, data.runs),
                    fetched: true,
                    status: 'ready',
                    error: null,
                })
                succeeded = true
            } catch (err) {
                if (activeRequest !== request || request.signal.aborted) return
                // An unreachable Spark says so; the list then shows the last runs it knew.
                const unreachable = err instanceof Error && err.message === UNREACHABLE_MESSAGE
                if (!unreachable) logUnexpectedRunError(err)
                updateRunsListSession({ error: unreachable ? UNREACHABLE_MESSAGE : 'Couldn’t load your runs.', status: 'error' })
            } finally {
                if (activeRequest === request) {
                    activeRequest = null
                    const trailingRefresh = succeeded && pendingRefresh
                    pendingRefresh = false
                    if (trailingRefresh) void refresh()
                }
            }
        }
        requestRefresh.current = refresh
        const handleRecovery = () => {
            void refresh()
        }

        window.addEventListener('spark:run-upsert', handleLiveRunUpsert)
        window.addEventListener('spark:runs-overview-resync-required', handleRecovery)
        // The live stream lost Spark: a refresh finds out whether the list can still be trusted.
        window.addEventListener(RUNS_TRANSPORT_LOST_EVENT, handleRecovery)

        return () => {
            closed = true
            requestRefresh.current = async () => {}
            activeRequest?.abort()
            activeRequest = null
            pendingRefresh = false
            window.removeEventListener('spark:run-upsert', handleLiveRunUpsert)
            window.removeEventListener('spark:runs-overview-resync-required', handleRecovery)
            window.removeEventListener(RUNS_TRANSPORT_LOST_EVENT, handleRecovery)
        }
    }, [
        manageSync,
        updateRunsListSession,
    ])

    useEffect(() => {
        void fetchRuns()
    }, [fetchRuns, reconnectSignal, manageSync])

    const runs = useStore((state) => state.runsListSession.runs)
    const detailSessions = useStore((state) => state.runDetailSessionsByRunId)
    // A run's detail record is fresher than its list row; keep the array while the records are the same.
    const lastDisplayedRuns = useRef<RunRecord[]>([])
    const displayedRuns = useMemo(() => {
        const next = runs.map((run) => detailSessions[run.run_id]?.record ?? run)
        if (!shallow(next, lastDisplayedRuns.current)) lastDisplayedRuns.current = next
        return lastDisplayedRuns.current
    }, [runs, detailSessions])
    const summary = useMemo(() => {
        const total = displayedRuns.length
        const running = displayedRuns.filter(
            (run) => run.status === 'running' || run.status === 'cancel_requested' || run.status === 'abort_requested',
        ).length
        const queued = displayedRuns.filter((run) => run.status === 'queued').length
        return { total, running, queued }
    }, [displayedRuns])

    const selectedRunSummary = useMemo(() => {
        if (!selectedRunId) {
            return null
        }
        return runs.find((run) => run.run_id === selectedRunId) || null
    }, [runs, selectedRunId])

    return {
        error: runsListSession.error,
        fetchRuns,
        isLoading: runsListSession.status === 'loading',
        scopedRuns: sort === 'oldest' ? [...displayedRuns].reverse() : displayedRuns,
        selectedRunSummary,
        status: runsListSession.status,
        summary,
    }
}
