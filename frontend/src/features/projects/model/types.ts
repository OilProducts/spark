import type { FormQuestion, FormReply } from '@/lib/forms'
import type {
    ConversationAttachmentResponse,
    ConversationInboxEventResponse,
    ConversationSegmentResponse,
    ConversationSummaryResponse,
    ConversationTurnResponse,
    FlowLaunchResponse,
    FlowRunRequestResponse,
    RunRecoveryResponse,
} from '@/lib/api/workspaceApi'
import type { TranscriptToolCall } from '@/components/app/transcript/SegmentRows'

/** A file in a chat's unsent draft; `attachment` is set once the upload lands. */
export interface ComposerAttachment {
    localId: string
    projectPath: string
    file: File
    previewUrl: string | null
    status: 'uploading' | 'uploaded' | 'failed'
    error: string | null
    attachment: ConversationAttachmentResponse | null
}

export type ProjectConversationSummary = ConversationSummaryResponse
export type ProjectFlowLaunch = FlowLaunchResponse
export type ProjectFlowRunRequest = FlowRunRequestResponse
export type ProjectRunRecovery = RunRecoveryResponse
export type ConversationTurnStatus = ConversationTurnResponse['status']
export type ConversationSegmentStatus = ConversationSegmentResponse['status']

export type ConversationTimelineToolCall = TranscriptToolCall

export interface ConversationTimelineRequestUserInputQuestion {
    id: string
    header: string
    question: string
    questionType: 'MULTIPLE_CHOICE' | 'FREEFORM'
    options: Array<{
        label: string
        value?: string
        description?: string | null
    }>
    allowOther: boolean
    isSecret: boolean
}

export interface ConversationTimelineRequestUserInput {
    requestId: string
    status: 'pending' | 'answered' | 'expired'
    questions: ConversationTimelineRequestUserInputQuestion[]
    answers: Record<string, string>
    submittedAt?: string | null
    /** A harness's typed form, asked instead of questions. */
    form?: FormQuestion | null
    reply?: FormReply | null
}

export interface ConversationPeerIdentity {
    environmentId?: string | null
    environmentLabel?: string | null
    conversationId: string
    conversationHandle: string
    projectPath: string
    conversationKind: string
    title: string | null
    label: string | null
    provider: string | null
    model: string | null
}

export type ConversationTimelineEntry =
    | {
        id: string
        /** The assistant turn this entry belongs to. */
        turnId?: string
        kind: 'message'
        role: 'user' | 'assistant'
        content: string
        timestamp: string
        /** `delivered`: a user message sent into the running turn; `delivery_pending`: being sent into it. */
        status: ConversationTurnStatus | 'delivered' | 'delivery_pending'
        error?: string | null
        presentation?: 'default' | 'thinking'
        attachments?: ConversationAttachmentResponse[]
        /** Structured inbox events persisted on delivered inbox turns/segments. */
        inboxEvents?: ConversationInboxEventResponse[]
        /** The subagent call this thought or message is from; absent for the turn's own. */
        parentCallId?: string | null
    }
    | {
        id: string
        kind: 'plan'
        role: 'assistant'
        content: string
        timestamp: string
        status: ConversationTurnStatus
        error?: string | null
        parentCallId?: string | null
    }
    | {
        id: string
        kind: 'mode_change'
        role: 'system'
        timestamp: string
        mode: 'chat' | 'plan'
    }
    | {
        id: string
        kind: 'context_compaction'
        role: 'system'
        timestamp: string
        content: string
        status: ConversationSegmentStatus
    }
    | {
        /** An agent warning such as a retry or rate limit. */
        id: string
        kind: 'warning'
        role: 'system'
        timestamp: string
        content: string
    }
    | {
        id: string
        kind: 'request_user_input'
        role: 'system'
        timestamp: string
        content: string
        status: ConversationSegmentStatus
        requestUserInput: ConversationTimelineRequestUserInput
    }
    | {
        id: string
        kind: 'tool_call'
        role: 'system'
        timestamp: string
        toolCall: ConversationTimelineToolCall
    }
    | {
        id: string
        kind: 'final_separator'
        remoteWork?: ConversationTurnResponse['remote_work']
        role: 'system'
        timestamp: string
        label: string
    }
    | {
        id: string
        kind: 'flow_run_request' | 'flow_launch' | 'run_recovery'
        role: 'system'
        artifactId: string
        timestamp: string
    }
    | {
        id: string
        kind: 'peer_message'
        role: 'system'
        timestamp: string
        content: string
        recipient: ConversationPeerIdentity
        request?: ConversationSegmentResponse['request']
    }
