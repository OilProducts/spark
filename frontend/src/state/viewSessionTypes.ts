import type { TriggerResponse } from '@/lib/api/workspaceApi'
import type { PendingConversationTurnState, PendingUserMessage } from '@/features/projects/model/conversationState'
import type { ProjectConversationCacheState } from '@/features/projects/model/projectsHomeState'
import type { ComposerAttachment } from '@/features/projects/model/types'
import type { ProjectGitMetadata } from '@/features/projects/model/presentation'
import type { TriggerFormState } from '@/features/triggers/model/triggerForm'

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

export interface TriggersSessionSlice {
    triggersSession: TriggersSessionState
    updateTriggersSession: (patch: Partial<TriggersSessionState>) => void
    setTriggersSessionNewDraft: (draft: TriggerCreateDraftState) => void
    setTriggersSessionEditDraft: (triggerId: string, draft: TriggerEditDraftState | null) => void
}

