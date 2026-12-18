import { parsePeerRequestStamp, type PeerRequestStamp, type RemoteWork } from '@/lib/api/conversationsApi'
import type { ConversationInboxEventResponse } from '@/lib/api/workspaceApi'
import type { ConversationPeerIdentity } from '@/features/projects/model/types'

type RunQuestion = { environmentId?: string; environmentLabel?: string; prompt: string; options: string[]; runId: string | null; flowName: string }

/** Options arrive as `{label, value}` objects or plain strings. */
function readQuestion(payload: unknown): RunQuestion | null {
    if (!payload || typeof payload !== 'object') return null
    const value = payload as Record<string, unknown>
    const text = (key: string) => typeof value[key] === 'string' ? value[key] as string : ''
    const options = Array.isArray(value.options) ? value.options.map(option => typeof option === 'string' ? option : String((option as Record<string, unknown>)?.label ?? (option as Record<string, unknown>)?.value ?? '')).filter(Boolean) : []
    const environment = text('environment_id') ? { environmentId: text('environment_id'), environmentLabel: text('environment_label') } : {}
    return { ...environment, prompt: text('prompt'), options, runId: text('root_run_id') || text('run_id') || null, flowName: text('flow_name') }
}

type TurnEvent =
    | { kind: 'remote_work'; work: RemoteWork; status: string; detail: string }
    | { kind: 'result'; runId: string; flowName: string; summary: string; status: string; error: string }
    | ({ kind: 'question' } & RunQuestion)
    | { kind: 'peer_message'; id: string; at: string; sender: ConversationPeerIdentity; message: string; request?: PeerRequestStamp }
    | { kind: 'reply'; text: string }
    /** Something the runtime told the agent happened: for example, a trigger fired. */
    | { kind: 'event'; text: string }
    | { kind: 'text'; text: string }

// The runtime joins a turn's events with blank lines; split only where the next event starts.
// An inbox batch opens with a header and marks each event with its id and source for the agent.
const EVENT = /^(?:Run \S+ \(|Run question in run |User: |Trigger fired: |The user updated this mission)/
const EVENT_START = new RegExp(`\n\n(?=\\[Inbox: |\\[event |${EVENT.source.slice(1)})`)
const HEADER = /^\[Inbox: [^\n]*\]$/

/** A turn Spark wrote to deliver its inbox to the agent, rather than one a person typed. */
export const isInboxBatch = (
    content: string,
    inboxEvents?: readonly ConversationInboxEventResponse[],
): boolean => Boolean(inboxEvents?.length) || content.split(EVENT_START).some((chunk) => HEADER.test(chunk))
const MARK = /^\[event \S+ from \S+\]\n/
const RUNTIME_EVENT = /^(?:Trigger fired: |The user updated this mission)/
const RESULT = /^Run (\S+) \(([^,]*), ("(?:[^"\\]|\\.)*")\) (?:ended (\w*)|is waiting on a recovery decision)(?:: ([\s\S]*))?\.$/
// A question names its root run's flow and launch summary; its own flow name may be empty.
const QUESTION = /^Run question in run \S+ \(([^,]*), "(?:[^"\\]|\\.)*"\): /

const asRecord = (value: unknown): Record<string, unknown> | null => (
    value !== null && typeof value === 'object' && !Array.isArray(value)
        ? value as Record<string, unknown>
        : null
)
const readString = (record: Record<string, unknown> | null, key: string): string => (
    typeof record?.[key] === 'string' ? record[key] : ''
)
const readOptionalString = (record: Record<string, unknown> | null, key: string): string | null => {
    const value = readString(record, key).trim()
    return value.length > 0 ? value : null
}

const eventMarker = (event: ConversationInboxEventResponse): string => (
    `[event ${event.id.replace(/[\r\n]/g, ' ')} from ${event.source.replace(/[\r\n]/g, ' ')}]\n`
)

function findEventMarker(content: string, marker: string, fromIndex: number): number {
    if (!content) return -1
    if (fromIndex === 0 && content.startsWith(marker)) return 0
    const prefixed = content.indexOf(`\n\n${marker}`, fromIndex)
    if (prefixed >= 0) return prefixed + 2
    return content.indexOf(marker, fromIndex)
}

function parsePeerMessage(event: ConversationInboxEventResponse): Extract<TurnEvent, { kind: 'peer_message' }> {
    const payload = asRecord(event.payload)
    const sender = asRecord(payload?.sender)
    return {
        kind: 'peer_message',
        id: event.id,
        at: event.at,
        sender: {
            conversationId: readString(sender, 'conversation_id').trim() || event.source,
            conversationHandle: readString(sender, 'conversation_handle').trim(),
            projectPath: readString(sender, 'project_path').trim(),
            environmentId: readOptionalString(sender, 'environment_id') ?? undefined,
            environmentLabel: readOptionalString(sender, 'environment_label') ?? undefined,
            title: readOptionalString(sender, 'title'),
            label: readOptionalString(sender, 'label'),
            provider: readOptionalString(sender, 'provider'),
            model: readOptionalString(sender, 'model'),
        },
        message: readString(payload, 'message'),
        request: parsePeerRequestStamp(payload?.request, payload?.request_id),
    }
}

function parseTextChunk(chunk: string): TurnEvent {
    if (chunk.startsWith('User: ')) return { kind: 'reply', text: chunk.slice(6) }
    const asked = QUESTION.exec(chunk)
    if (asked) {
        try {
            const question = readQuestion(JSON.parse(chunk.slice(asked[0].length)))
            if (question) return { kind: 'question', ...question, flowName: question.flowName || asked[1] }
        } catch { /* not JSON: show it as written */ }
    }
    const result = RESULT.exec(chunk)
    if (result) {
        let summary = ''
        try { summary = JSON.parse(result[3]) } catch { summary = result[3].slice(1, -1) }
        return { kind: 'result', runId: result[1], flowName: result[2], summary, status: result[4] ?? 'waiting', error: result[5] ?? '' }
    }
    if (RUNTIME_EVENT.test(chunk)) return { kind: 'event', text: chunk }
    return { kind: 'text', text: chunk }
}

/**
 * Reads the events a chat turn carries, including run results, run questions, peer messages, runtime events, and your replies.
 * When structured `inboxEvents` are present, locates each event's exact marker in `content` in order so multi-line peer bodies cannot split events,
 * using structured payloads for peer messages and remote work and parsing the remaining text with `parseTextChunk`.
 */
export function parseTurn(
    content: string,
    inboxEvents?: readonly ConversationInboxEventResponse[],
): TurnEvent[] {
    if (inboxEvents && inboxEvents.length > 0) {
        const events: TurnEvent[] = []
        let cursor = 0
        const located = inboxEvents.map((event) => {
            const marker = eventMarker(event)
            const markerStart = findEventMarker(content, marker, cursor)
            if (markerStart < 0) return null
            const bodyStart = markerStart + marker.length
            cursor = bodyStart
            if (event.kind === 'thread.message') {
                const message = readString(asRecord(event.payload), 'message')
                if (message) {
                    const bodyPos = content.indexOf(message, bodyStart)
                    if (bodyPos >= 0) cursor = bodyPos + message.length
                }
            }
            return { markerStart, bodyStart }
        })
        inboxEvents.forEach((event, index) => {
            if (event.kind === 'thread.message') {
                events.push(parsePeerMessage(event))
                return
            }
            const payload = asRecord(event.payload)
            const environment = readString(payload, 'environment_id')
            const [kind, action] = event.kind.split('.')
            const report = asRecord(payload?.report)
            if (environment && report && (kind === 'run' || (kind === 'mission' && readString(payload, 'project_path')))) {
                const work = { environment_id: environment, target_id: event.source, project_path: readString(payload, 'project_path'), summary: readString(report, 'title') }
                events.push({
                    kind: 'remote_work', work: { ...work, kind: kind === 'run' ? 'run' : 'chat' },
                    status: action === 'question' ? 'Question' : readString(report, 'status') || action,
                    detail: readString(report, 'prompt') || readString(report, 'reason') || readString(report, 'error'),
                })
                return
            }
            const range = located[index]
            if (!range) {
                events.push({ kind: 'event', text: `${event.kind} (${event.source})` })
                return
            }
            let nextMarkerStart = content.length
            let hasNext = false
            for (let next = index + 1; next < located.length; next += 1) {
                const candidate = located[next]
                if (candidate) {
                    nextMarkerStart = candidate.markerStart
                    hasNext = true
                    break
                }
            }
            const raw = content.slice(range.bodyStart, nextMarkerStart)
            const chunk = hasNext ? raw.replace(/\n\n$/, '') : raw
            events.push(parseTextChunk(chunk))
        })
        return events
    }
    return content.split(EVENT_START).filter(chunk => !HEADER.test(chunk)).map((marked): TurnEvent => {
        const chunk = marked.replace(MARK, '')
        return parseTextChunk(chunk)
    })
}
