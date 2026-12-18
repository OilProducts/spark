import { asOptionalString, expectObjectRecord, expectString } from './shared'
import { fetchWorkspaceJsonValidated } from './apiClient'
import { getActiveEnvironmentId } from '../activeEnvironment'

/** Dispatched on window after anything that answers or resolves an attention item in the environment shown. */
export const ATTENTION_CHANGED_EVENT = 'spark:attention-changed'
export const notifyAttentionChanged = (environmentId: string | null) => <T,>(value: T): T => {
    if (getActiveEnvironmentId() === environmentId) window.dispatchEvent(new Event(ATTENTION_CHANGED_EVENT))
    return value
}

export type AttentionKind = 'run_gate' | 'chat_question' | 'flow_run_request' | 'mission' | 'user_request'

export type AttentionConversationKind = 'chat' | 'mission' | 'role'

export interface AttentionItem {
    kind: AttentionKind
    id: string
    title: string
    /** What a run's gate, a chat, or a user request asks. */
    question?: string
    /** The flow a run gate's run belongs to. */
    flow_name?: string
    project_path: string
    run_id?: string
    mission_id?: string
    conversation_id?: string
    conversation_handle?: string
    conversation_kind?: AttentionConversationKind
    updated_at: string
}

const ATTENTION_KINDS: ReadonlySet<string> = new Set(['run_gate', 'chat_question', 'flow_run_request', 'mission', 'user_request'])
const ATTENTION_CONVERSATION_KINDS: ReadonlySet<string> = new Set(['chat', 'mission', 'role'])

function asConversationKind(value: unknown): AttentionConversationKind | undefined {
    const kind = asOptionalString(value)
    return kind && ATTENTION_CONVERSATION_KINDS.has(kind) ? (kind as AttentionConversationKind) : undefined
}

function parseAttentionItems(payload: unknown, endpoint: string): AttentionItem[] {
    const record = expectObjectRecord(payload, endpoint)
    if (!Array.isArray(record.items)) throw new Error(`Invalid attention list from ${endpoint}`)
    return record.items.flatMap((entry) => {
        const item = expectObjectRecord(entry, endpoint)
        const kind = expectString(item.kind, endpoint, 'kind')
        if (!ATTENTION_KINDS.has(kind)) {
            return []
        }
        return [{
            kind: kind as AttentionKind,
            id: expectString(item.id, endpoint, 'id'),
            title: asOptionalString(item.title) ?? '',
            question: asOptionalString(item.question),
            flow_name: asOptionalString(item.flow_name),
            project_path: asOptionalString(item.project_path) ?? '',
            run_id: asOptionalString(item.run_id),
            mission_id: asOptionalString(item.mission_id),
            conversation_id: asOptionalString(item.conversation_id),
            conversation_handle: asOptionalString(item.conversation_handle),
            conversation_kind: asConversationKind(item.conversation_kind),
            updated_at: asOptionalString(item.updated_at) ?? '',
        }]
    })
}

export async function fetchPendingAttention(): Promise<AttentionItem[]> {
    return fetchWorkspaceJsonValidated(
        '/attention',
        undefined,
        '/workspace/api/attention',
        parseAttentionItems,
    )
}

export interface UserRequestAnswerResponse {
    id: string
    status: 'resolved'
}

/**
 * Resolves a human-assigned request in this local environment.
 * Only LocalOwner (`environmentId === null`) can answer; linked remote environments are rejected before any request is sent.
 */
export async function answerUserRequest(
    requestId: string,
    message: string,
    environmentId: string | null = getActiveEnvironmentId(),
): Promise<UserRequestAnswerResponse> {
    if (environmentId !== null) {
        throw new Error('Only the local owner can answer this request.')
    }
    const trimmed = message.trim()
    if (!trimmed) {
        throw new Error('Write an answer before sending.')
    }
    return fetchWorkspaceJsonValidated(
        `/conversation-requests/${encodeURIComponent(requestId)}`,
        {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                conversation_handle: 'user',
                status: 'resolved',
                message: trimmed,
            }),
        },
        '/workspace/api/conversation-requests/{id}',
        (payload, endpoint): UserRequestAnswerResponse => {
            const record = expectObjectRecord(payload, endpoint)
            if (record.id !== requestId || record.status !== 'resolved') {
                throw new Error('Spark did not confirm the answer. Check the request before sending again.')
            }
            return { id: requestId, status: 'resolved' }
        },
        environmentId,
    ).then(notifyAttentionChanged(environmentId))
}
