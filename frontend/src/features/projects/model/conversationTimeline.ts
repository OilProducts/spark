import type {
    ConversationChatMode,
    ConversationSegmentResponse,
    ConversationTurnResponse,
} from '@/lib/api/workspaceApi'
import { toTranscriptToolCall } from '@/components/app/transcript/groupTranscript'
import type { ConversationTimelineEntry } from './types'

function formatWorkedDuration(elapsedSeconds: number): string {
    if (elapsedSeconds < 60) {
        return `${elapsedSeconds}s`
    }
    if (elapsedSeconds < 3600) {
        const minutes = Math.floor(elapsedSeconds / 60)
        const seconds = elapsedSeconds % 60
        return seconds === 0 ? `${minutes}m` : `${minutes}m ${seconds}s`
    }
    const hours = Math.floor(elapsedSeconds / 3600)
    const minutes = Math.floor((elapsedSeconds % 3600) / 60)
    return minutes === 0 ? `${hours}h` : `${hours}h ${minutes}m`
}

function resolveWorkedElapsedSeconds(
    turn: ConversationTurnResponse,
    turnSegments: ConversationSegmentResponse[],
    completedTimestamp: string,
): number | null {
    const completedMs = Date.parse(completedTimestamp)
    if (Number.isNaN(completedMs)) {
        return null
    }
    const candidateTimestamps = [turn.timestamp, ...turnSegments.map((segment) => segment.timestamp)]
        .map((value) => Date.parse(value))
        .filter((value) => !Number.isNaN(value) && value <= completedMs)
    if (candidateTimestamps.length === 0) {
        return null
    }
    const startedMs = Math.min(...candidateTimestamps)
    return Math.max(0, Math.round((completedMs - startedMs) / 1000))
}

/** A segment status as an entry status: a running segment streams; only user messages are delivered. */
function entryStatus(status: ConversationSegmentResponse['status']) {
    return status === 'running' ? 'streaming' : status === 'delivery_pending' ? 'pending' : status
}

/** The subagent call a segment belongs to, named on the segment or on its tool call. */
const segmentParentCallId = (segment: ConversationSegmentResponse) => segment.parent_call_id || segment.tool_call?.parent_call_id || null

/**
 * One segment as its timeline entry, or null for kinds the transcript does not show. Shared by
 * conversations and run nodes; `turnId` marks an assistant message as its turn's, for retry.
 */
export function segmentTimelineEntry(segment: ConversationSegmentResponse, turnId?: string): ConversationTimelineEntry | null {
    // A subagent's thoughts and messages are its own: they carry its call and never the turn's retry.
    const parentCallId = segmentParentCallId(segment)
    const parent = parentCallId ? { parentCallId } : null
    if (parent) turnId = undefined
    if (segment.kind === 'plan') {
        return {
            id: segment.id,
            kind: 'plan',
            role: 'assistant',
            content: segment.content,
            timestamp: segment.timestamp,
            status: entryStatus(segment.status),
            error: segment.error ?? null,
            ...parent,
        }
    }
    if (segment.kind === 'assistant_message') {
        return {
            id: segment.id,
            turnId,
            kind: 'message',
            role: 'assistant',
            content: segment.content,
            timestamp: segment.timestamp,
            status: entryStatus(segment.status),
            error: segment.error ?? null,
            ...parent,
        }
    }
    if (segment.kind === 'user_message') {
        return {
            // The message's own id, which its pending entry used before delivery.
            id: segment.id.replace(/^segment-user-message-/, ''),
            kind: 'message',
            role: 'user',
            content: segment.content,
            timestamp: segment.timestamp,
            status: segment.status === 'failed' || segment.status === 'delivery_pending' ? segment.status : 'delivered',
            error: segment.error ?? null,
            ...(segment.inbox_events?.length ? { inboxEvents: segment.inbox_events } : {}),
        }
    }
    if (segment.kind === 'reasoning') {
        return {
            id: segment.id,
            kind: 'message',
            role: 'assistant',
            content: segment.content,
            timestamp: segment.timestamp,
            status: entryStatus(segment.status),
            error: segment.error ?? null,
            presentation: 'thinking',
            ...parent,
        }
    }
    if (segment.kind === 'context_compaction') {
        return {
            id: segment.id,
            kind: 'context_compaction',
            role: 'system',
            content: segment.content || 'Context compacted.',
            timestamp: segment.timestamp,
            status: segment.status,
        }
    }
    if (segment.kind === 'agent_event' && segment.category === 'warning') {
        return {
            id: segment.id,
            kind: 'warning',
            role: 'system',
            content: segment.content,
            timestamp: segment.timestamp,
        }
    }
    if (segment.kind === 'request_user_input' && segment.request_user_input) {
        return {
            id: segment.id,
            kind: 'request_user_input',
            role: 'system',
            content: segment.content,
            timestamp: segment.timestamp,
            status: segment.status,
            requestUserInput: {
                requestId: segment.request_user_input.request_id,
                status: segment.request_user_input.status,
                questions: segment.request_user_input.questions.map((question) => ({
                    id: question.id,
                    header: question.header,
                    question: question.question,
                    questionType: question.question_type,
                    options: question.options.map((option) => ({
                        label: option.label,
                        description: option.description ?? null,
                    })),
                    allowOther: question.allow_other,
                    isSecret: question.is_secret,
                })),
                answers: segment.request_user_input.answers,
                submittedAt: segment.request_user_input.submitted_at ?? null,
                form: segment.request_user_input.form ?? null,
                reply: segment.request_user_input.reply ?? null,
            },
        }
    }
    if (segment.kind === 'tool_call' && segment.tool_call) {
        return {
            id: segment.id,
            kind: 'tool_call',
            role: 'system',
            timestamp: segment.timestamp,
            // Its subagent, whether the call or its segment names it.
            toolCall: { ...toTranscriptToolCall(segment.tool_call), parentCallId: segmentParentCallId(segment) },
        }
    }
    if (segment.kind === 'flow_run_request' && segment.artifact_id) {
        return {
            id: segment.id,
            kind: 'flow_run_request',
            role: 'system',
            artifactId: segment.artifact_id,
            timestamp: segment.timestamp,
        }
    }
    if ((segment.kind === 'flow_launch' || segment.kind === 'run_recovery') && segment.artifact_id) {
        return {
            id: segment.id,
            kind: segment.kind,
            role: 'system',
            artifactId: segment.artifact_id,
            timestamp: segment.timestamp,
        }
    }
    if (segment.kind === 'peer_message' && segment.recipient) {
        return {
            id: segment.id,
            kind: 'peer_message',
            role: 'system',
            timestamp: segment.timestamp,
            content: segment.content,
            request: segment.request,
            recipient: {
                conversationId: segment.recipient.conversation_id.trim(),
                conversationHandle: segment.recipient.conversation_handle.trim(),
                projectPath: segment.recipient.project_path.trim(),
                conversationKind: segment.recipient.conversation_kind.trim(),
                environmentId: segment.recipient.environment_id?.trim() || undefined,
                environmentLabel: segment.recipient.environment_label?.trim() || undefined,
                title: segment.recipient.title?.trim() || null,
                label: segment.recipient.label?.trim() || null,
                provider: segment.recipient.provider?.trim() || null,
                model: segment.recipient.model?.trim() || null,
            },
        }
    }
    return null
}

function buildAssistantTimelineEntries(
    turn: ConversationTurnResponse,
    turnSegments: ConversationSegmentResponse[],
): ConversationTimelineEntry[] {
    const entries: ConversationTimelineEntry[] = []
    let hadWorkActivity = false
    let insertedFinalSeparator = false
    const sortedSegments = [...turnSegments].sort((left, right) => left.order - right.order)
    // The canonical projection guarantees a finished turn's final answer is its
    // last user-visible segment; only non-rendered lifecycle markers
    // (agent_event), run recoveries, and outgoing peer messages anchored to
    // the latest finished turn may follow it. Trust that order instead of
    // scanning backwards past visible work rows. A subagent's segments are its
    // own conversation, never the turn's answer.
    let finalAssistantIndex = -1
    for (let index = sortedSegments.length - 1; index >= 0; index -= 1) {
        const kind: string = sortedSegments[index].kind
        if (kind === 'agent_event' || kind === 'run_recovery' || kind === 'peer_message' || segmentParentCallId(sortedSegments[index])) {
            continue
        }
        if (kind === 'assistant_message' || kind === 'plan') {
            finalAssistantIndex = index
        }
        break
    }

    // Only the turn's own work counts toward its "Worked" separator and how long it took.
    const ownSegments = turnSegments.filter((segment) => !segmentParentCallId(segment))
    sortedSegments.forEach((segment, index) => {
        if (!insertedFinalSeparator && hadWorkActivity && index === finalAssistantIndex) {
            const elapsedSeconds = resolveWorkedElapsedSeconds(turn, ownSegments, segment.timestamp)
            const label = elapsedSeconds === null
                ? 'Worked'
                : `Worked for ${formatWorkedDuration(elapsedSeconds)}`
            entries.push({
                id: `${turn.id}:final-separator:${segment.id}`,
                kind: 'final_separator',
                role: 'system',
                timestamp: segment.timestamp,
                label,
            })
            insertedFinalSeparator = true
        }
        const entry = segmentTimelineEntry(segment, turn.id)
        if (!entry) return
        entries.push(entry)
        if (entry.kind === 'tool_call' && !segmentParentCallId(segment)) hadWorkActivity = true
    })

    if (entries.length === 0) {
        const presentation = turn.status === 'complete' || turn.status === 'failed' ? 'default' : 'thinking'
        entries.push({
            id: `${turn.id}:${presentation}:placeholder`,
            turnId: turn.id,
            kind: 'message',
            role: 'assistant',
            content: turn.content,
            timestamp: turn.timestamp,
            status: turn.status,
            error: turn.error ?? null,
            presentation,
        })
    } else if (turn.status === 'failed' && !entries.some((entry) => (
        entry.kind === 'message' && entry.turnId === turn.id && entry.status === 'failed'
    ))) {
        // A failed turn whose visible rows are only reasoning, plans or tools still needs a row offering recovery.
        entries.push({
            id: `${turn.id}:failed`,
            turnId: turn.id,
            kind: 'message',
            role: 'assistant',
            content: '',
            timestamp: turn.timestamp,
            status: 'failed',
            error: turn.error ?? null,
        })
    }

    // Only the turn's last failed message offers recovery, so a failure is retried from one row.
    let lastFailed: { turnId?: string } | null = null
    for (const entry of entries) {
        if (entry.kind !== 'message' || entry.turnId !== turn.id || entry.status !== 'failed') continue
        if (lastFailed) delete lastFailed.turnId
        lastFailed = entry
    }

    return entries
}

function buildModeChangeTimelineEntry(turn: ConversationTurnResponse): ConversationTimelineEntry {
    const mode: ConversationChatMode = turn.content === 'plan' ? 'plan' : 'chat'
    return {
        id: turn.id,
        kind: 'mode_change',
        role: 'system',
        timestamp: turn.timestamp,
        mode,
    }
}

/** An assistant thinking summary; hidden until the transcript's "Show thinking" toggle. */
export const isThinkingEntry = (entry: ConversationTimelineEntry): entry is Extract<ConversationTimelineEntry, { kind: 'message' }> => (
    entry.kind === 'message' && entry.role === 'assistant' && entry.presentation === 'thinking'
)

export function buildConversationTimelineEntriesForTurn(
    turn: ConversationTurnResponse,
    turnSegments: ConversationSegmentResponse[],
): ConversationTimelineEntry[] {
    if (turn.kind === 'mode_change') {
        return [buildModeChangeTimelineEntry(turn)]
    }
    if (turn.kind === 'mission_notice' || turn.kind === 'remote_launch') {
        return [{
            id: turn.id,
            kind: 'final_separator',
            role: 'system',
            timestamp: turn.timestamp,
            label: turn.content,
            ...(turn.remote_work ? { remoteWork: turn.remote_work } : {}),
        }]
    }
    if (turn.role === 'assistant') {
        return buildAssistantTimelineEntries(turn, turnSegments)
    }
    if (turn.role === 'user') {
        return [{
            id: turn.id,
            kind: 'message',
            role: turn.role,
            content: turn.content,
            timestamp: turn.timestamp,
            status: turn.status,
            error: turn.error ?? null,
            ...(turn.attachments?.length ? { attachments: turn.attachments } : {}),
            ...(turn.inbox_events?.length ? { inboxEvents: turn.inbox_events } : {}),
        }]
    }
    return []
}

/** The subagent call an entry belongs to, or null for the turn's own. */
export const entryParentCallId = (entry: ConversationTimelineEntry): string | null => (
    entry.kind === 'tool_call' ? entry.toolCall.parentCallId ?? null
        : entry.kind === 'message' || entry.kind === 'plan' ? entry.parentCallId ?? null
            : null
)

/** What a subagent said last, which its reply may only repeat. */
export function lastSubagentMessage(entries: readonly ConversationTimelineEntry[], toolCallId: string): string | null {
    for (let index = entries.length - 1; index >= 0; index -= 1) {
        const entry = entries[index]
        if (entry.kind === 'message' && entry.role === 'assistant' && entry.presentation !== 'thinking' && entry.parentCallId === toolCallId) {
            return entry.content
        }
    }
    return null
}
