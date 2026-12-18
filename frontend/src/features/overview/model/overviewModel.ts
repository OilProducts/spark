import type { ConversationSummaryResponse } from '@/lib/api/conversationsApi'
import type { AttentionItem } from '@/lib/api/attentionApi'
import { getActiveEnvironmentId } from '@/lib/activeEnvironment'
import { runKind, runTitle } from '@/features/runs/model/runOverviewModel'
import type { RunRecord } from '@/features/runs/model/shared'

// What the Overview shows: the chat you were last in with what it started,
// what finished since you last looked, and whether there is anything new.

export type Chat = ConversationSummaryResponse
export type Mark = 'waiting' | 'running' | 'completed' | 'failed' | 'ended'
/** A run with its state mark and its latest time. */
export type Started = { kind: 'run'; id: string; run: RunRecord; mark: Mark; at: number }

const DAY_MS = 24 * 60 * 60 * 1000

/** Milliseconds for run and chat ISO times; 0 when missing. */
export const timeOf = (value: string | null | undefined) => Date.parse(value ?? '') || 0

/** A run's mark; one that completed at a failure exit is failed. */
export function runMark(run: RunRecord): Mark {
    return runKind(run)
}

const runAt = (run: RunRecord) => timeOf(run.ended_at) || timeOf(run.started_at)

/** The runs a chat launched, newest first. */
export function startedBy(chat: Chat, runs: RunRecord[]): Started[] {
    const launched = new Set(chat.launched_run_ids)
    return runs.filter((run) => launched.has(run.run_id))
        .map((run): Started => ({ kind: 'run', id: run.run_id, run, mark: runMark(run), at: runAt(run) }))
        .sort((left, right) => right.at - left.at)
}

/** The chat with the most recent activity: its own messages, and the runs it started. */
export function lastChat(chats: Chat[], runs: RunRecord[]) {
    let best: { chat: Chat; at: number; started: Started[] } | null = null
    for (const chat of chats) {
        const started = startedBy(chat, runs)
        const at = Math.max(timeOf(chat.updated_at), ...started.map((item) => item.at))
        if (!best || at > best.at) best = { chat, at, started }
    }
    return best
}

/** How many of what a chat started are in each state. */
export function tally(started: Started[]): Partial<Record<Mark, number>> {
    const counts: Partial<Record<Mark, number>> = {}
    for (const item of started) counts[item.mark] = (counts[item.mark] ?? 0) + 1
    return counts
}

export function sourceOf(item: { kind: 'run'; id: string }, chats: Chat[]): Chat | null {
    return chats.find((entry) => entry.launched_run_ids?.includes(item.id)) ?? null
}

/** Top-level runs that finished after the watermark, newest first; with no watermark yet, those of the last day. */
export function finishedSince(runs: RunRecord[], watermark: number | null, now: number): Started[] {
    const after = watermark ?? now - DAY_MS
    return finished(runs)
        .filter((item) => item.at > after)
        .sort((left, right) => right.at - left.at)
}

/**
 * What the Overview lists as finished: the last day, reaching back to the last look when that was
 * earlier, so a result stays listed after a glance and nothing is skipped after a weekend away.
 * `isNew` marks what finished after the last look; before a first look there is nothing to compare
 * with, so nothing is marked.
 */
export function recentlyFinished(runs: RunRecord[], watermark: number | null, now: number) {
    const after = Math.min(watermark ?? now, now - DAY_MS)
    return {
        sinceLastLook: watermark !== null && watermark < now - DAY_MS,
        items: finishedSince(runs, after, now).map((item) => ({ ...item, isNew: watermark !== null && item.at > watermark })),
    }
}

export type FinishedItem = Started & { isNew: boolean }
/** One row of the Finished list: a run, or repeats of one run folded together. */
export type FinishedRow = { key: string; latest: FinishedItem; count: number; isNew: boolean }

/**
 * Finished items as rows, failures first and otherwise newest first. Runs with the same title in
 * the same project and the same outcome (a trigger's routine runs) fold into one row under the
 * latest, so a busy schedule can't push everything else off the Overview.
 */
export function finishedRows(items: FinishedItem[]): FinishedRow[] {
    const rows = new Map<string, FinishedRow>()
    for (const item of items) {
        const key = `run:${item.run.project_path ?? ''}:${runTitle(item.run)}:${item.mark}:${item.run.outcome_reason_code ?? ''}`
        const row = rows.get(key)
        if (row) {
            row.count += 1
            row.isNew ||= item.isNew
        } else {
            rows.set(key, { key, latest: item, count: 1, isNew: item.isNew })
        }
    }
    const ordered = [...rows.values()]
    return [...ordered.filter((row) => row.latest.mark === 'failed'), ...ordered.filter((row) => row.latest.mark !== 'failed')]
}

/**
 * Top-level runs still working, and chats with a turn in flight, newest start first.
 * A chat waiting on you, such as for an answer, is listed under what needs you instead.
 */
export function inProgress(runs: RunRecord[], chats: Chat[]) {
    return [
        ...runs.filter((run) => !run.parent_run_id && runMark(run) === 'running')
            .map((run) => ({ kind: 'run' as const, id: run.run_id, run, mark: 'running' as Mark, at: timeOf(run.started_at) })),
        ...chats.filter((chat) => chat.running && !chat.needs_attention)
            .map((chat) => ({ kind: 'chat' as const, id: chat.conversation_id, chat, mark: 'running' as Mark, at: timeOf(chat.updated_at) })),
    ].sort((left, right) => right.at - left.at)
}

const finished = (runs: RunRecord[]) => runs.filter((run) => !run.parent_run_id)
    .map((run): Started => ({ kind: 'run', id: run.run_id, run, mark: runMark(run), at: timeOf(run.ended_at) }))
    .filter((item) => item.mark !== 'running' && item.mark !== 'waiting')

/** Whether something needs you or has finished after what the Overview has shown. */
export function hasUnread(attention: AttentionItem[], runs: RunRecord[], now: number, attentionWatermark = readAttentionWatermark(), finishedWatermark = readFinishedWatermark()): boolean {
    return attention.some((item) => attentionWatermark === null || timeOf(item.updated_at) > attentionWatermark)
        || finishedSince(runs, finishedWatermark, now).length > 0
}

// The newest server time the Overview has shown in each section of each environment; null before the first visit.
// ponytail: an item that finished (or was updated) earlier than one already shown but reached its list later is not new.
const ATTENTION_WATERMARK_KEY = 'spark.overview_attention_watermark'
const FINISHED_WATERMARK_KEY = 'spark.overview_finished_watermark'
const listeners = new Set<() => void>()
const environmentKey = (storageKey: string) => `${storageKey}:${getActiveEnvironmentId() ?? 'local'}`

function readWatermark(storageKey: string): number | null {
    try {
        const value = window.localStorage.getItem(environmentKey(storageKey))
        return value === null ? null : Number(value) || 0
    } catch {
        return null
    }
}

/** Moves a watermark forward to the newest of the given times; never back, and not at all without times. */
function advance(storageKey: string, times: number[]) {
    const current = readWatermark(storageKey)
    const newest = Math.max(...times)
    if (times.length === 0 || (current !== null && newest <= current)) return
    try {
        window.localStorage.setItem(environmentKey(storageKey), String(newest))
    } catch {
        // Ignore storage failures (private mode, quota, etc.)
    }
    listeners.forEach((listener) => listener())
}

export const readAttentionWatermark = () => readWatermark(ATTENTION_WATERMARK_KEY)
export const readFinishedWatermark = () => readWatermark(FINISHED_WATERMARK_KEY)

/** Records the newest pending attention the Overview is showing. */
export function markAttentionSeen(attention: AttentionItem[]) {
    advance(ATTENTION_WATERMARK_KEY, attention.map((item) => timeOf(item.updated_at)))
}

/** Records the newest finish the Overview is showing; on a first visit that also covers those older than its day. */
export function markFinishedSeen(runs: RunRecord[]) {
    advance(FINISHED_WATERMARK_KEY, finished(runs).map((item) => item.at))
}

export function subscribeWatermarks(listener: () => void) {
    listeners.add(listener)
    return () => { listeners.delete(listener) }
}
