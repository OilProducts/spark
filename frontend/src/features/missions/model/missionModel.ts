import type { StatusTone } from '@/components/app/status'
import type { ConversationInboxEventResponse } from '@/lib/api/workspaceApi'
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
export type MissionQuestion = { prompt: string; options: string[]; runId: string | null; flowName: string }

/** Options arrive as `{label, value}` objects or plain strings. */
export function readQuestion(payload: unknown): MissionQuestion | null {
    if (!payload || typeof payload !== 'object') return null
    const value = payload as Record<string, unknown>
    const text = (key: string) => typeof value[key] === 'string' ? value[key] as string : ''
    const options = Array.isArray(value.options) ? value.options.map(option => typeof option === 'string' ? option : String((option as Record<string, unknown>)?.label ?? (option as Record<string, unknown>)?.value ?? '')).filter(Boolean) : []
    return { prompt: text('prompt'), options, runId: text('root_run_id') || text('run_id') || null, flowName: text('flow_name') }
}

/** One short line saying where the mission is; a closed mission's reason never shows here. */
export function shortLine(mission: Mission, now = Date.now()): string {
    switch (mission.status ?? 'draft') {
        // The Drafts group already says the state; the header adds its own word.
        case 'draft': return `created ${formatMissionDate(mission.created_at ?? mission.updated_at, now)}`
        case 'needs_you': return readQuestion(mission.question)?.prompt || 'Waiting for your reply'
        case 'closed': return `${closedWords[mission.closed?.status ?? 'done']} · ${formatMissionDate(mission.closed?.at, now)}`
        case 'running': {
            if (mission.waiting) return `Waiting: ${mission.wait_reason}`
            const run = mission.runs?.find(entry => !runHasEnded(entry.status))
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

export interface PeerMessageSender {
    conversationId: string
    conversationHandle: string
    projectPath: string
    conversationKind: string
    title: string | null
    label: string | null
    provider: string | null
    model: string | null
}

export type TurnEvent =
    | { kind: 'start' }
    | { kind: 'result'; runId: string; flowName: string; summary: string; status: string; error: string }
    | ({ kind: 'question' } & MissionQuestion)
    | { kind: 'peer_message'; id: string; at: string; sender: PeerMessageSender; message: string }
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

/** Reads the roster flow and launch summary from an event's rendered header line when the payload omits them. */
function extractRunHeaderForEvent(
    content: string,
    event: ConversationInboxEventResponse,
    runId: string,
): { flowName: string; summary: string } | null {
    if (!content || !runId) return null
    const safeId = event.id.replace(/[\r\n]/g, ' ')
    const safeSource = event.source.replace(/[\r\n]/g, ' ')
    const marker = `[event ${safeId} from ${safeSource}]\n`
    const start = content.indexOf(marker)
    const slice = start >= 0 ? content.slice(start + marker.length) : content
    const escaped = runId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    const match = new RegExp(`^Run (?:question in run )?${escaped} \\(([^,]*), ("(?:[^"\\\\]|\\\\.)*")\\)`).exec(slice)
    if (!match) return null
    let summary = ''
    try { summary = JSON.parse(match[2]) } catch { summary = match[2].slice(1, -1) }
    return { flowName: match[1], summary }
}

function parseInboxEvent(event: ConversationInboxEventResponse, content: string): TurnEvent {
    const payload = asRecord(event.payload)
    switch (event.kind) {
        case 'thread.message': {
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
                    title: readOptionalString(sender, 'title'),
                    label: readOptionalString(sender, 'label'),
                    provider: readOptionalString(sender, 'provider'),
                    model: readOptionalString(sender, 'model'),
                },
                message: readString(payload, 'message'),
            }
        }
        case 'human.message':
            return { kind: 'reply', text: readString(payload, 'message') }
        case 'run.question': {
            const question = readQuestion(event.payload)
            if (question) {
                const header = extractRunHeaderForEvent(content, event, question.runId || event.source)
                return { kind: 'question', ...question, flowName: question.flowName || header?.flowName || '' }
            }
            return { kind: 'event', text: `Run question in run ${event.source}` }
        }
        case 'run.completed':
        case 'run.failed':
        case 'run.canceled':
        case 'run.waiting': {
            const runId = event.source
            const header = extractRunHeaderForEvent(content, event, runId)
            const flowName = readString(payload, 'flow_name') || header?.flowName || ''
            const summary = readString(payload, 'summary') || header?.summary || ''
            const status = event.kind === 'run.waiting' ? 'waiting' : (readString(payload, 'status') || event.kind.slice(4))
            const error = readString(payload, 'error')
            return { kind: 'result', runId, flowName, summary, status, error }
        }
        case 'trigger.fired': {
            const triggerName = readString(payload, 'trigger_name')
            const sourceType = readString(payload, 'source_type')
            const title = `Trigger fired: ${triggerName ? JSON.stringify(triggerName) : event.source}${sourceType ? ` (${sourceType})` : ''}`
            const sourcePayload = payload?.source_payload
            const detail = sourcePayload !== undefined ? JSON.stringify(sourcePayload) : ''
            return { kind: 'event', text: detail ? `${title}\n${detail}` : title }
        }
        case 'mission.updated': {
            const lines = ['The user updated this mission; these replace the values in your instructions.']
            const title = readString(payload, 'title')
            if (title) lines.push(`Title: ${title}`)
            const objective = readString(payload, 'objective')
            if (objective) lines.push(`Objective:\n${objective}`)
            const budget = asRecord(payload?.budget)
            if (budget) lines.push(`Budget: ${budget.concurrent_runs} concurrent runs, ${budget.total_runs} runs in total.`)
            return { kind: 'event', text: lines.join('\n') }
        }
        case 'mission.closed': {
            const title = payload?.title !== undefined ? JSON.stringify(payload.title) : ''
            const missionId = readString(payload, 'mission_id')
            const status = readString(payload, 'status')
            const reason = readString(payload, 'reason')
            return {
                kind: 'event',
                text: `Mission ${title || missionId}${missionId ? ` (${missionId})` : ''} closed as ${status || 'closed'}${reason ? `: ${reason}` : ''}`,
            }
        }
        default: {
            const message = readString(payload, 'message')
            return { kind: 'event', text: message || `${event.kind} (${event.source})` }
        }
    }
}

/**
 * Reads the events a mission's or chat's user turn carries: its start, run results, run questions, peer messages, runtime events, and your replies.
 * Uses persisted structured `inboxEvents` directly when present so multi-line peer bodies cannot collide with flattened text markers.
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
        for (const event of inboxEvents) {
            events.push(parseInboxEvent(event, content))
        }
        return events
    }
    return content.split(EVENT_START).filter(chunk => !HEADER.test(chunk)).map((marked, index): TurnEvent => {
        const chunk = marked.replace(MARK, '')
        if (first && index === 0 && !EVENT.test(chunk)) return { kind: 'start' }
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
    })
}

export type MissionRun = {
    runId: string; title: string; flowTitle: string; status: string; kind: RunStatusKind
    duration: string; tokens: number | null
    /** Some of its requests reported no usage, so `tokens` leaves them out. */
    partialTokens: boolean
}

/** Each roster entry with the facts the run record holds: its title, live status, duration and tokens. */
export function joinRuns(roster: RosterEntry[], runs: RunRecord[], now = Date.now()): MissionRun[] {
    const byId = new Map(runs.map(run => [run.run_id, run]))
    return roster.map(entry => {
        const run = byId.get(entry.run_id)
        // The roster knows about human gates; the run record's own status is fresher otherwise.
        const status = entry.status === 'waiting' ? 'waiting' : run?.status ?? entry.status
        const duration = run ? formatDuration(run.started_at, run.ended_at, run.status, now, run.idle_ms) : formatDuration(missionTime(entry.launched_at), null, status, now)
        return {
            runId: entry.run_id,
            title: run?.title?.trim() || entry.summary || (run ? runFlowTitle(run) : flowTitle(entry.flow_name)),
            // The flow's declared title, as the Runs page names it.
            flowTitle: run ? runFlowTitle(run) : flowTitle(entry.flow_name),
            status,
            kind: runStatusKind(status, false),
            duration: duration === '—' ? '' : duration,
            tokens: run?.token_usage ?? null,
            partialTokens: run?.token_usage_breakdown?.coverage === 'partial',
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
