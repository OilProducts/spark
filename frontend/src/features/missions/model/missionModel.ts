import { parsePeerRequestStamp, type PeerRequestStamp, type RemoteWork } from '@/lib/api/conversationsApi'
import type { StatusTone } from '@/components/app/status'
import type { ConversationInboxEventResponse } from '@/lib/api/workspaceApi'
import type { ConversationPeerIdentity } from '@/features/projects/model/types'
import { flowTitle, formatRunDate, runFlowTitle, runStatusKind, type RunStatusKind } from '@/features/runs/model/runOverviewModel'
import { formatDuration, runHasEnded, STATUS_LABELS, type RunRecord } from '@/features/runs/model/shared'
import type { Mission, RosterEntry } from './missionApi'

// What the Missions tab says about a mission: its one short line, the events
// its conversation's user turns carry, and its runs joined with their facts.

const closedWords = { done: 'Done', failed: 'Failed', canceled: 'Canceled' } as const

/** Mission timestamps are UTC `YYYY-MM-DD H:MM:SS.fraction +00:00:00` (hour unpadded); other values pass through. Keeps milliseconds. */
export function missionTime(value: string | null | undefined): string {
    const match = /^(\d{4}-\d{2}-\d{2}) (\d{1,2})(:\d{2}:\d{2})(\.\d{1,3})?/.exec(value ?? '')
    return match ? `${match[1]}T${match[2].padStart(2, '0')}${match[3]}${match[4] ?? ''}Z` : value ?? ''
}

export const formatMissionDate = (value: string | null | undefined, now = Date.now()) => formatRunDate(missionTime(value), now)

/** The question a mission that needs you is waiting on, as the run asked it. */
export type MissionQuestion = { environmentId?: string; environmentLabel?: string; prompt: string; options: string[]; runId: string | null; flowName: string }

/** Options arrive as `{label, value}` objects or plain strings. */
export function readQuestion(payload: unknown): MissionQuestion | null {
    if (!payload || typeof payload !== 'object') return null
    const value = payload as Record<string, unknown>
    const text = (key: string) => typeof value[key] === 'string' ? value[key] as string : ''
    const options = Array.isArray(value.options) ? value.options.map(option => typeof option === 'string' ? option : String((option as Record<string, unknown>)?.label ?? (option as Record<string, unknown>)?.value ?? '')).filter(Boolean) : []
    const environment = text('environment_id') ? { environmentId: text('environment_id'), environmentLabel: text('environment_label') } : {}
    return { ...environment, prompt: text('prompt'), options, runId: text('root_run_id') || text('run_id') || null, flowName: text('flow_name') }
}

/** One short line saying where the mission is; a closed mission's reason never shows here. */
export function shortLine(mission: Mission, now = Date.now()): string {
    switch (mission.status ?? 'draft') {
        // The Drafts group already says the state; the header adds its own word.
        case 'draft': return `created ${formatMissionDate(mission.created_at ?? mission.updated_at, now)}`
        case 'needs_you': {
            const child = mission.remote_missions?.find(item => !item.finished && ['draft', 'needs_you'].includes(item.status))
            return readQuestion(mission.question)?.prompt || (child ? (child.title || child.id) + (child.status === 'draft' ? ' · Draft' : ' · Needs you') : 'Waiting for your reply')
        }
        case 'closed': return `${closedWords[mission.closed?.status ?? 'done']} · ${formatMissionDate(mission.closed?.at, now)}`
        case 'running': {
            if (mission.waiting) return `Waiting: ${mission.wait_reason}`
            const run = mission.runs?.find(entry => !runHasEnded(entry.status))
            const child = mission.remote_missions?.find(item => !item.finished)
            if (!run && child) return (child.title || child.id) + ' · ' + (child.environment_label || child.environment_id)
            return run ? `${run.summary || flowTitle(run.flow_name)} · ${formatDuration(missionTime(run.launched_at), null, 'running', now)}` : 'Agent is working'
        }
    }
}

/** The colour a mission's state carries: waiting on you and failures stand out; drafts and canceled missions stay neutral. */
export function missionTone(mission: Mission): StatusTone {
    switch (mission.status ?? 'draft') {
        case 'draft': return 'neutral'
        case 'running': return 'info'
        case 'needs_you': return 'warning'
        case 'closed': return mission.closed?.status === 'failed' ? 'destructive' : mission.closed?.status === 'canceled' ? 'neutral' : 'success'
    }
}

export type PeerMessageSender = ConversationPeerIdentity

export type TurnEvent =
    | { kind: 'start' }
    | { kind: 'remote_work'; work: RemoteWork; status: string; detail: string }
    | { kind: 'result'; runId: string; flowName: string; summary: string; status: string; error: string }
    | ({ kind: 'question' } & MissionQuestion)
    | { kind: 'peer_message'; id: string; at: string; sender: PeerMessageSender; message: string; request?: PeerRequestStamp }
    | { kind: 'reply'; text: string }
    /** Something the runtime told the agent happened: a trigger fired, the mission was edited. */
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
            conversationKind: readString(sender, 'conversation_kind').trim(),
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
 * Reads the events a mission's or chat's user turn carries: its start, run results, run questions, peer messages, runtime events, and your replies.
 * When structured `inboxEvents` are present, locates each event's exact marker in `content` in order so multi-line peer bodies cannot split events,
 * using structured payloads for peer messages and remote work and parsing the remaining text with `parseTextChunk`.
 * The conversation's first turn opens with the start, whatever its wording; older missions repeated the objective there.
 */
export function parseTurn(
    content: string,
    first = false,
    inboxEvents?: readonly ConversationInboxEventResponse[],
): TurnEvent[] {
    if (inboxEvents && inboxEvents.length > 0) {
        const events: TurnEvent[] = []
        const firstChunk = content.split(EVENT_START, 1)[0]?.trim() ?? ''
        if (first && firstChunk.length > 0 && !HEADER.test(firstChunk) && !MARK.test(`${firstChunk}\n`) && !EVENT.test(firstChunk)) {
            events.push({ kind: 'start' })
        }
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
                    kind: 'remote_work', work: { ...work, kind },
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
    return content.split(EVENT_START).filter(chunk => !HEADER.test(chunk)).map((marked, index): TurnEvent => {
        const chunk = marked.replace(MARK, '')
        if (first && index === 0 && !EVENT.test(chunk)) return { kind: 'start' }
        return parseTextChunk(chunk)
    })
}

export const runKey = (id: string, environment?: string) => environment ? JSON.stringify([environment, id]) : id

export type MissionRun = {
    environmentId?: string; environmentLabel?: string
    runId: string; title: string; flowTitle: string; status: string; kind: RunStatusKind
    duration: string; tokens: number | null
    /** Some of its requests reported no usage, so `tokens` leaves them out. */
    partialTokens: boolean
}

/** Each roster entry with the facts the run record holds: its title, live status, duration and tokens. */
export function joinRuns(roster: RosterEntry[], runs: RunRecord[], now = Date.now()): MissionRun[] {
    const byId = new Map(runs.map(run => [run.run_id, run]))
    return roster.map(entry => {
        const run = entry.environment_id ? undefined : byId.get(entry.run_id)
        // The roster knows about human gates; the run record's own status is fresher otherwise.
        const status = entry.status === 'waiting' ? 'waiting' : run?.status ?? entry.status
        const duration = run ? formatDuration(run.started_at, run.ended_at, run.status, now, run.idle_ms) : formatDuration(missionTime(entry.launched_at), null, status, now)
        return {
            runId: entry.run_id,
            ...(entry.environment_id ? { environmentId: entry.environment_id, environmentLabel: entry.environment_label } : {}),
            title: run?.title?.trim() || entry.summary || (run ? runFlowTitle(run) : flowTitle(entry.flow_name)),
            // The flow's declared title, as the Runs page names it.
            flowTitle: run ? runFlowTitle(run) : flowTitle(entry.flow_name),
            status,
            kind: runStatusKind(status, false),
            duration: duration === '—' ? '' : duration,
            tokens: run?.token_usage ?? null,
            partialTokens: Boolean(entry.environment_id) || run?.token_usage_breakdown?.coverage === 'partial',
        }
    })
}

/** Tokens spent across the mission's runs, when any run reports them. */
export function totalTokens(runs: MissionRun[]): number | null {
    const known = runs.filter(run => run.tokens !== null)
    return known.length ? known.reduce((sum, run) => sum + (run.tokens ?? 0), 0) : null
}

export const runKinds: Record<RunStatusKind, { tone: StatusTone; label: string }> = {
    completed: { tone: 'success', label: 'Completed' },
    failed: { tone: 'destructive', label: 'Failed' },
    waiting: { tone: 'warning', label: 'Waiting' },
    running: { tone: 'info', label: 'Running' },
    ended: { tone: 'neutral', label: 'Ended' },
}

/** The run's status as the Runs page names it ("Completed", "Needs input", "Canceled"), else its kind's word. */
export const runStatusLabel = (run: Pick<MissionRun, 'status' | 'kind'>) => STATUS_LABELS[run.status] || runKinds[run.kind].label
