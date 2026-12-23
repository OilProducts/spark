import { useEffect, useRef } from 'react'
import {
    ConversationResetError,
    fetchConversationChangesValidated,
    fetchConversationPageValidated,
    parseConversationBatchResponse,
    parseConversationPageResponse,
    parseConversationResetResponse,
    parseConversationStreamDeltaEventResponse,
    type ConversationBatch,
    type ConversationPage,
    type ConversationStreamDeltaEventResponse,
} from '@/lib/api/workspaceApi'
import { ApiHttpError } from '@/lib/api/shared'
import { conversationThinkingKey, useLiveThinkingStore } from '@/components/app/transcript/liveThinking'
import { takeNewConversation, type NormalizedConversationRecord } from '../model/projectsHomeState'

const LIVE_ENDPOINT = '/workspace/api/live/events'

type UseConversationStreamArgs = {
    activeConversationId: string | null
    activeProjectPath: string | null
    getConversationRecord: (conversationId: string) => NormalizedConversationRecord | undefined
    applyConversationPage: (projectPath: string, page: ConversationPage, mode: 'window' | 'older', source?: string) => void
    applyConversationBatch: (
        projectPath: string,
        conversationId: string,
        batch: ConversationBatch,
        kind: 'live' | 'mutation',
        source?: string,
    ) => void
    applyTransientConversationEvent: (
        projectPath: string,
        event: ConversationStreamDeltaEventResponse | readonly ConversationStreamDeltaEventResponse[],
        source?: string,
    ) => unknown
    resetConversation: (conversationId: string) => void
    markConversationUnavailable: (conversationId: string) => void
    formatErrorMessage: (error: unknown, fallback: string) => string
    setPanelError: (message: string | null) => void
    onLoadStateChange?: (loading: boolean) => void
}

/**
 * Opens at the newest page or resumes the cached window by revision. A `conversation.window`
 * replaces the loaded window, `conversation.changes` merge and advance the live cursor, and a
 * `conversation.reset` stops applying until the window is reloaded.
 */
export function useConversationStream(args: UseConversationStreamArgs) {
    const { activeConversationId, activeProjectPath } = args
    const argsRef = useRef(args)

    useEffect(() => {
        argsRef.current = args
    })

    useEffect(() => {
        if (!activeProjectPath || !activeConversationId) {
            argsRef.current.onLoadStateChange?.(false)
            return
        }

        let isCancelled = false
        let issued = 0
        const thinkingKey = conversationThinkingKey(activeConversationId)
        // A conversation missing on a reopen after a reset is gone; on a first open it is a new thread.
        let afterReset = false
        let pendingDeltas: ConversationStreamDeltaEventResponse[] = []
        let deltaFrameId: number | null = null

        const cancelDeltaFrame = () => {
            if (deltaFrameId !== null && typeof cancelAnimationFrame === 'function') {
                cancelAnimationFrame(deltaFrameId)
            }
            deltaFrameId = null
        }

        const flushPendingDeltas = () => {
            cancelDeltaFrame()
            if (pendingDeltas.length === 0) {
                return
            }
            const batch = pendingDeltas
            pendingDeltas = []
            argsRef.current.applyTransientConversationEvent(activeProjectPath, batch, 'event-stream')
        }

        const scheduleDeltaFrame = () => {
            if (deltaFrameId !== null || typeof requestAnimationFrame !== 'function') {
                return
            }
            deltaFrameId = requestAnimationFrame(() => {
                deltaFrameId = null
                if (isCancelled || pendingDeltas.length === 0) {
                    return
                }
                const batch = pendingDeltas
                pendingDeltas = []
                argsRef.current.applyTransientConversationEvent(activeProjectPath, batch, 'event-stream')
                scheduleDeltaFrame()
            })
        }

        const enqueueStreamDelta = (delta: ConversationStreamDeltaEventResponse) => {
            if (typeof requestAnimationFrame !== 'function') {
                argsRef.current.applyTransientConversationEvent(activeProjectPath, delta, 'event-stream')
                return
            }
            if (deltaFrameId === null) {
                argsRef.current.applyTransientConversationEvent(activeProjectPath, delta, 'event-stream')
                scheduleDeltaFrame()
                return
            }
            pendingDeltas.push(delta)
        }

        const load = async (cached?: NormalizedConversationRecord) => {
            const sequence = ++issued
            argsRef.current.onLoadStateChange?.(true)
            try {
                // Refresh the same window the reader left, including any older pages they loaded.
                const result = cached && cached.windowStart !== null && cached.watermark !== null
                    ? await fetchConversationChangesValidated(activeConversationId, activeProjectPath, cached.generation, cached.watermark)
                    : await fetchConversationPageValidated(activeConversationId, activeProjectPath)
                if (!isCancelled && sequence === issued) {
                    afterReset = false
                    flushPendingDeltas()
                    if ('turn_ids' in result) {
                        argsRef.current.applyConversationPage(activeProjectPath, result, 'window', 'page-fetch')
                    } else {
                        argsRef.current.applyConversationBatch(activeProjectPath, activeConversationId, result, 'live', 'catch-up')
                    }
                    argsRef.current.onLoadStateChange?.(false)
                }
            } catch (error) {
                if (isCancelled || sequence !== issued) {
                    return
                }
                if (cached && error instanceof ConversationResetError) {
                    reset()
                    return
                }
                argsRef.current.onLoadStateChange?.(false)
                if (error instanceof ApiHttpError && error.status === 404) {
                    if (afterReset) {
                        argsRef.current.markConversationUnavailable(activeConversationId)
                    }
                    return
                }
                argsRef.current.setPanelError(argsRef.current.formatErrorMessage(error, 'Unable to load project conversation.'))
            }
        }

        const reset = () => {
            cancelDeltaFrame()
            pendingDeltas = []
            afterReset = true
            argsRef.current.resetConversation(activeConversationId)
            void load()
        }

        // A chat started here has no page to fetch yet: the live stream opens it with its window.
        if (!takeNewConversation(activeConversationId)) {
            void load(argsRef.current.getConversationRecord(activeConversationId))
        }

        const handleLiveEvent = (event: Event) => {
            const detail = event instanceof CustomEvent ? event.detail : null
            // The envelope's project_path may be the server's spelling of the project; the id is the scope.
            if (isCancelled || !detail || detail.conversationId !== activeConversationId) {
                return
            }
            try {
                if (detail.type === 'conversation.window') {
                    const page = parseConversationPageResponse(detail.payload, LIVE_ENDPOINT)
                    // The server sends an empty window for a missing conversation too, so only a
                    // window holding the conversation row proves it still exists after a reset.
                    if (page.rows.some((row) => row.kind === 'conversation' && !row.deleted)) {
                        afterReset = false
                    }
                    // The stream's window is newer than any page request still in flight, which
                    // could even be another store generation's: it supersedes them. After a reset,
                    // an empty window still waits for the reload to say whether the chat is gone.
                    if (!afterReset) {
                        issued += 1
                        argsRef.current.onLoadStateChange?.(false)
                    }
                    flushPendingDeltas()
                    argsRef.current.applyConversationPage(activeProjectPath, page, 'window', 'event-stream-window')
                } else if (detail.type === 'conversation.changes') {
                    const batch = parseConversationBatchResponse(detail.payload, LIVE_ENDPOINT)
                    const record = argsRef.current.getConversationRecord(activeConversationId)
                    if (record && record.generation !== batch.generation) {
                        reset()
                        return
                    }
                    flushPendingDeltas()
                    argsRef.current.applyConversationBatch(activeProjectPath, activeConversationId, batch, 'live', 'event-stream')
                } else if (detail.type === 'conversation.reset') {
                    parseConversationResetResponse(detail.payload, LIVE_ENDPOINT)
                    reset()
                } else if (detail.type === 'conversation.stream_delta') {
                    // Transient deltas render live and are never committed; if the server
                    // drops or evicts a segment_delta under backpressure, it replays a full
                    // segment_text snapshot so the client's delta chain heals.
                    const delta = parseConversationStreamDeltaEventResponse(detail.payload)
                    if (delta) {
                        enqueueStreamDelta(delta)
                    }
                }
            } catch {
                // A malformed frame is dropped whole; the next window or batch restores state.
            }
            // A turn that settled without reporting the end of its thinking stops showing it.
            const thinking = useLiveThinkingStore.getState().byKey[thinkingKey]
            const turnStatus = thinking?.turnId ? argsRef.current.getConversationRecord(activeConversationId)?.turnsById[thinking.turnId]?.status : null
            if (turnStatus === 'complete' || turnStatus === 'failed') {
                useLiveThinkingStore.getState().report(thinkingKey, false)
            }
        }

        window.addEventListener('spark:conversation-live-event', handleLiveEvent)

        return () => {
            isCancelled = true
            cancelDeltaFrame()
            pendingDeltas = []
            argsRef.current.onLoadStateChange?.(false)
            window.removeEventListener('spark:conversation-live-event', handleLiveEvent)
        }
    }, [activeConversationId, activeProjectPath])
}
