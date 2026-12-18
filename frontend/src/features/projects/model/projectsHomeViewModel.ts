import type { UiDefaults } from '@/state/store-types'
import { compareRevisions, type ConversationChatMode } from '@/lib/api/workspaceApi'

import type { PendingConversationTurnState, PendingUserMessage } from './conversationState'
import type { ProjectGitMetadata } from './presentation'
import {
    EMPTY_PROJECT_GIT_METADATA,
    getConversationFlowLaunches,
    getConversationFlowRunRequests,
    getConversationTimelineEntries,
    type NormalizedConversationRecord,
} from './projectsHomeState'
import type { ConversationTimelineEntry } from './types'

export type HistoricalWorkflowNotice = {
    title: string
    detail?: string
}

type BuildProjectsHomeViewModelArgs = {
    activeConversationId: string | null
    activeConversationRecord: NormalizedConversationRecord | null
    activeProjectPath: string | null
    pendingConversationTurn: PendingConversationTurnState | null
    pendingMessages: PendingUserMessage[]
    projectGitMetadata: Record<string, ProjectGitMetadata>
    uiDefaults: UiDefaults
}

export type ProjectsHomeViewModel = {
    activeChatMode: ConversationChatMode
    activeProjectChatProvider: string
    activeProjectChatModel: string
    activeProjectChatReasoningEffort: string
    activeConversationHistory: ConversationTimelineEntry[]
    historicalWorkflowNoticesById: Map<string, HistoricalWorkflowNotice>
    activeProjectGitMetadata: ProjectGitMetadata
    chatSendButtonLabel: string
    hasActiveAssistantTurn: boolean
    hasRenderableConversationHistory: boolean
    /** Settings controls are locked while a turn starts or runs. */
    isChatInputDisabled: boolean
    /** Sending waits only for the server to accept the previous send. */
    isConversationTurnStarting: boolean
}

/**
 * A sent message is recorded as a user turn under its id or, delivered into a
 * running turn, as that turn's `segment-user-message-<id>` segment.
 */
export function isPendingMessageRecorded(record: NormalizedConversationRecord | null, messageId: string) {
    return Boolean(record?.turnsById[messageId] || record?.segmentsById[`segment-user-message-${messageId}`])
}

function buildHistoricalWorkflowNotices(record: NormalizedConversationRecord | null): Map<string, HistoricalWorkflowNotice> {
    const notices = new Map<string, HistoricalWorkflowNotice>()
    if (!record) return notices
    const statusText = (status: string) => status.replace(/_/g, ' ')
    for (const request of getConversationFlowRunRequests(record)) {
        notices.set(request.id, {
            title: `Workflow request · ${request.summary || request.flow_name} (${statusText(request.status)})`,
            detail: [request.flow_name, request.run_id, request.review_message, request.launch_error].filter(Boolean).join(' · ') || undefined,
        })
    }
    for (const launch of getConversationFlowLaunches(record)) {
        notices.set(launch.id, {
            title: `Workflow launch · ${launch.summary || launch.flow_name} (${statusText(launch.status)})`,
            detail: [launch.flow_name, launch.run_id, launch.launch_error].filter(Boolean).join(' · ') || undefined,
        })
    }
    for (const recovery of Object.values(record.runRecoveriesById)) {
        const action = recovery.operation === 'continue'
            ? `Continue ${recovery.source_run_id}${recovery.start_node ? ` from ${recovery.start_node}` : ''}`
            : `Retry ${recovery.source_run_id}`
        notices.set(recovery.id, {
            title: `Run recovery · ${action} (${statusText(recovery.status)})`,
            detail: [recovery.flow_name, recovery.result_run_id, recovery.recovery_error].filter(Boolean).join(' · ') || undefined,
        })
    }
    return notices
}

export function buildProjectsHomeViewModel({
    activeConversationId,
    activeConversationRecord,
    activeProjectPath,
    pendingConversationTurn,
    pendingMessages,
    projectGitMetadata,
    uiDefaults,
}: BuildProjectsHomeViewModelArgs): ProjectsHomeViewModel {
    const unrecordedMessages = pendingMessages.filter((message) => !isPendingMessageRecorded(activeConversationRecord, message.id))
    const committedHistory = getConversationTimelineEntries(activeConversationRecord)
    const activeConversationHistory = unrecordedMessages.length > 0
        ? [...committedHistory, ...unrecordedMessages]
        : committedHistory
    const historicalWorkflowNoticesById = buildHistoricalWorkflowNotices(activeConversationRecord)
    const hasRenderableConversationHistory = activeConversationHistory.some((entry) => (
        entry.kind === 'mode_change'
        || entry.kind === 'context_compaction'
        || entry.kind === 'request_user_input'
        || entry.kind === 'flow_run_request'
        || entry.kind === 'flow_launch'
        || entry.kind === 'run_recovery'
        || entry.kind === 'peer_message'
        || entry.kind === 'tool_call'
        || entry.role === 'user'
        || entry.role === 'assistant'
    ))
    const hasActiveAssistantTurn = (activeConversationRecord?.orderedTurnIds || []).some((turnId) => {
        const turn = activeConversationRecord?.turnsById[turnId]
        return Boolean(
            turn && turn.role === 'assistant' && (turn.status === 'pending' || turn.status === 'streaming'),
        )
    })
    const isConversationTurnStarting = Boolean(
        pendingConversationTurn
            && pendingConversationTurn.conversationId === activeConversationId
            && (!activeConversationRecord || compareRevisions(activeConversationRecord.latestRevision, pendingConversationTurn.afterRevision) <= 0),
    )

    return {
        activeChatMode: activeConversationRecord?.chat_mode ?? 'chat',
        activeProjectChatModel: (
            activeConversationRecord?.model
            ?? uiDefaults.llm_model
            ?? ''
        ),
        activeProjectChatProvider: (
            activeConversationRecord?.provider
            ?? uiDefaults.llm_provider
            ?? ''
        ),
        activeProjectChatReasoningEffort: (
            activeConversationRecord?.reasoning_effort
            ?? uiDefaults.reasoning_effort
            ?? ''
        ),
        activeConversationHistory,
        historicalWorkflowNoticesById,
        activeProjectGitMetadata: activeProjectPath
            ? projectGitMetadata[activeProjectPath] || EMPTY_PROJECT_GIT_METADATA
            : EMPTY_PROJECT_GIT_METADATA,
        // A message sent mid-turn joins the running turn or queues behind it.
        chatSendButtonLabel: isConversationTurnStarting ? 'Sending...' : hasActiveAssistantTurn ? 'Send to the running turn' : 'Send',
        hasActiveAssistantTurn,
        hasRenderableConversationHistory,
        isChatInputDisabled: isConversationTurnStarting || hasActiveAssistantTurn,
        isConversationTurnStarting,
    }
}
