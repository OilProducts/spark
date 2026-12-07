import type { Edge, Node } from '@xyflow/react'
import type { TriggerResponse } from '@/lib/api/workspaceApi'
import type { ChildRunActivityResponse, NodeExecutionResponse, PipelineResultResponse } from '@/lib/api/attractorApi'
import type { PendingConversationTurnState, PendingUserMessage } from '@/features/projects/model/conversationState'
import type { ProjectConversationCacheState } from '@/features/projects/model/projectsHomeState'
import type { ComposerAttachment } from '@/features/projects/model/types'
import type { ProjectGitMetadata } from '@/features/projects/model/presentation'
import type {
    ArtifactErrorState,
    ArtifactListResponse,
    CheckpointErrorState,
    CheckpointResponse,
    ContextErrorState,
    ContextResponse,
    PendingQuestionSnapshot,
    RunRecord,
} from '@/features/runs/model/shared'
import type { TriggerFormState } from '@/features/triggers/model/triggerForm'
import type { RunStatusKind } from '@/features/runs/model/runOverviewModel'

export type ResourceStatus = 'idle' | 'loading' | 'ready' | 'error'

export type HomeConversationCacheState = ProjectConversationCacheState

export interface HomeProjectSessionState {
    chatDraft: string
    panelError: string | null
    pendingConversationTurn: PendingConversationTurnState | null
    pendingDeleteConversationId: string | null
}

export interface HomeConversationSessionState {
    expandedToolCalls: Record<string, boolean>
    expandedThinkingEntries: Record<string, boolean>
    isPinnedToBottom: boolean
    scrollTop: number | null
    /** Unsent attachments, kept per chat so switching chats cannot send them elsewhere. */
    attachments: ComposerAttachment[]
    pendingMessages: PendingUserMessage[]
}

export interface RunsListSessionState {
    selectedRunId: string | null
    /** The project the run list shows, or every project when null. */
    projectFilter: string | null
    /** The one state the run list shows, or every state when null or absent. */
    statusFilter?: RunStatusKind | null
    /** The run list's search, as typed. */
    searchQuery?: string
    /** A run that was opened but isn't there (a stale link, a deleted run), until another opens. */
    missingRunId?: string | null
    /** Every run the server has said isn't there, until a live update tells of it again; a desktop's Runs never opens one by itself, though the list may still have its row. */
    goneRunIds?: string[]
    /** The open run, when a desktop's Runs opened it by itself with none open or in a missing run's place; that adds no history entry. */
    autoOpenedRunId?: string | null
    status: ResourceStatus
    error: string | null
    runs: RunRecord[]
    /** Whether a full list fetch has succeeded; live upserts alone don't count. */
    fetched?: boolean
}

export interface RunDetailSessionState {
    lifetime: number
    resourceRequestIds: Record<string, number>
    nodeStatuses: Record<string, import('./store-types').NodeStatus>
    humanGate: import('./store-types').HumanGateState | null
    graphAttrs: import('./store-types').FlowDefinitionMetadata
    diagnostics: import('./store-types').DiagnosticEntry[]
    nodeDiagnostics: Record<string, import('./store-types').DiagnosticEntry[]>
    edgeDiagnostics: Record<string, import('./store-types').DiagnosticEntry[]>
    graphExpanded: boolean | null
    record: RunRecord | null
    recordUpdates: Partial<{ [K in keyof RunRecord]: { value: RunRecord[K] } }>
    statusSync: import("./store-types").SelectedRunStatusSync
    statusError: string | null
    completedNodesSnapshot: string[]
    statusFetchedAtMs: number | null
    executions: NodeExecutionResponse[]
    childRuns: ChildRunActivityResponse[]
    selectedVisitConversation: { conversationId: string; projectPath: string } | null
    selectedNodeId: string | null
    graphStatus: ResourceStatus
    graphError: string | null
    expandChildFlows: boolean
    graphNodes: Node[]
    graphEdges: Edge[]
    graphLastLayoutMs: number
    graphPaneHeight: number
    checkpointData: CheckpointResponse | null
    checkpointStatus: ResourceStatus
    checkpointError: CheckpointErrorState | null
    resultData: PipelineResultResponse | null
    resultStatus: ResourceStatus
    resultError: string | null
    contextData: ContextResponse | null
    contextStatus: ResourceStatus
    contextError: ContextErrorState | null
    contextSearchQuery: string
    contextCopyStatus: string
    artifactData: ArtifactListResponse | null
    artifactStatus: ResourceStatus
    artifactError: ArtifactErrorState | null
    selectedArtifactPath: string | null
    artifactViewerRequestId: number | null
    artifactViewerStatus: ResourceStatus
    artifactViewerPayload: string
    artifactViewerError: string | null
    questionsStatus: ResourceStatus
    pendingQuestionSnapshots: PendingQuestionSnapshot[]
    pendingGateActionError: string | null
    submittingGateIds: Record<string, boolean>
    answeredGateIds: Record<string, boolean>
    freeformAnswersByGateId: Record<string, string>
    gateNotesByGateId: Record<string, string>
}

export interface TriggerCreateDraftState {
    form: TriggerFormState
}

/** Trigger maps and selection below are keyed by `triggerKey` (project plus id). */
export interface TriggerEditDraftState {
    expectedRevision?: string
    triggerId: string | null
    form: TriggerFormState | null
}

export interface TriggersSessionState {
    status: ResourceStatus
    error: string | null
    triggers: TriggerResponse[]
    selectedTriggerId: string | null
    revealedWebhookSecrets: Record<string, string>
    createFormOpen: boolean
    newTriggerDraft: TriggerCreateDraftState
    editTriggerDraftsByTriggerId: Record<string, TriggerEditDraftState>
}

export interface HomeSessionSlice {
    homeConversationCache: HomeConversationCacheState
    homeThreadSummariesStatusByProjectPath: Record<string, ResourceStatus>
    homeThreadSummariesErrorByProjectPath: Record<string, string | null>
    homeProjectSessionsByPath: Record<string, HomeProjectSessionState>
    homeConversationSessionsById: Record<string, HomeConversationSessionState>
    homeProjectGitMetadataByPath: Record<string, ProjectGitMetadata>
    /** Chats whose send request is still open, by conversation id. */
    sendingChats: Record<string, true>
    setSendingChat: (conversationId: string, sending: boolean) => void
    updateHomeProjectSession: (projectPath: string, patch: Partial<HomeProjectSessionState>) => void
    updateHomeConversationSession: (conversationId: string, patch: Partial<HomeConversationSessionState>) => void
    commitHomeConversationCache: (
        next:
            | HomeConversationCacheState
            | ((current: HomeConversationCacheState) => HomeConversationCacheState),
    ) => void
    setHomeThreadSummariesStatus: (
        projectPath: string,
        status: ResourceStatus,
        error?: string | null,
    ) => void
    setHomeProjectGitMetadata: (
        projectPath: string,
        metadata: ProjectGitMetadata | ((current: ProjectGitMetadata) => ProjectGitMetadata),
    ) => void
    clearHomeConversationSession: (conversationId: string) => void
    removeHomeProjectSession: (projectPath: string) => void
}

export interface RunsSessionSlice {
    runsListSession: RunsListSessionState
    runDetailSessionsByRunId: Record<string, RunDetailSessionState>
    reconcileRunRecord: (runId: string, source: 'status' | 'list' | 'live' | 'journal', record: Partial<RunRecord>, completedNodes?: string[], requestUpdates?: RunDetailSessionState['recordUpdates']) => void
    optimisticallyPatchRun: (runId: string, patch: Partial<RunRecord>) => () => void
    updateRunsListSession: (patch: Partial<RunsListSessionState>, source?: 'list' | 'live') => void
    /** `keepFilters` is for a run the list already shows; otherwise filters that would hide the run are dropped. */
    setRunsSelectedRunId: (runId: string | null, options?: { keepFilters?: boolean }) => void
    updateRunDetailSession: (runId: string, patch: Partial<RunDetailSessionState>) => void
    clearRunDetailSession: (runId: string) => void
}

export interface TriggersSessionSlice {
    triggersSession: TriggersSessionState
    updateTriggersSession: (patch: Partial<TriggersSessionState>) => void
    setTriggersSessionNewDraft: (draft: TriggerCreateDraftState) => void
    setTriggersSessionEditDraft: (triggerId: string, draft: TriggerEditDraftState | null) => void
}

