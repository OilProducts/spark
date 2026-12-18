import { beforeEach, describe, expect, it } from 'vitest'

import type { RunRecord } from '@/features/runs/model/shared'
import type { AttentionItem } from '@/lib/api/attentionApi'
import {
    finishedRows,
    finishedSince,
    hasUnread,
    inProgress,
    lastChat,
    markAttentionSeen,
    markFinishedSeen,
    readAttentionWatermark,
    readFinishedWatermark,
    sourceOf,
    tally,
    type Chat,
} from '../model/overviewModel'

const chat = (id: string, updatedAt: string, launched: string[] = []): Chat => ({
    conversation_id: id, project_path: '/work/app', title: id, created_at: updatedAt, updated_at: updatedAt, revision: 1, launched_run_ids: launched,
})
const run = (id: string, status: string, startedAt: string, endedAt: string | null = null, extra: Partial<RunRecord> = {}): RunRecord => ({
    run_id: id, flow_name: 'team/review.yaml', status, working_directory: '/work/app', project_path: '/work/app', model: 'gpt', started_at: startedAt, ended_at: endedAt, ...extra,
})
const at = (value: string) => Date.parse(value)

describe('you were last in', () => {
    it('counts a chat\'s launched runs as its activity, not only its own messages', () => {
        const chats = [
            chat('talked-last', '2026-10-01T09:00:00Z'),
            chat('launched', '2026-10-01T08:00:00Z', ['run-late', 'run-missing']),
        ]
        const runs = [run('run-late', 'completed', '2026-10-01T08:05:00Z', '2026-10-01T10:00:00Z')]
        const last = lastChat(chats, runs)
        expect(last?.chat.conversation_id).toBe('launched')
        expect(last?.at).toBe(at('2026-10-01T10:00:00Z'))
        // A launch whose run is gone shows nothing for it.
        expect(last?.started.map((item) => item.id)).toEqual(['run-late'])

        // A newer message in the other chat wins again.
        expect(lastChat([chat('talked-last', '2026-10-01T11:00:00Z'), chats[1]], runs)?.chat.conversation_id).toBe('talked-last')
    })

    it('tallies launched runs by state', () => {
        const chats = [chat('quiet', '2026-10-01T09:00:00Z', ['run-a', 'run-b']), chat('other', '2026-10-01T08:00:00Z')]
        const runs = [
            run('run-a', 'failed', '2026-10-01T08:00:00Z', '2026-10-01T08:30:00Z'),
            run('run-b', 'running', '2026-10-01T08:40:00Z'),
        ]
        const last = lastChat(chats, runs)
        expect(last?.chat.conversation_id).toBe('quiet')
        expect(last?.started.map((item) => item.id)).toEqual(['run-b', 'run-a'])
        expect(tally(last!.started)).toEqual({ running: 1, failed: 1 })
    })

    it('has nothing to show without chats', () => {
        expect(lastChat([], [run('run-a', 'completed', '2026-10-01T08:00:00Z')])).toBeNull()
    })
})

describe('finished since', () => {
    const now = at('2026-10-02T12:00:00Z')
    const runs = [
        run('run-old', 'completed', '2026-09-30T08:00:00Z', '2026-09-30T09:00:00Z'),
        run('run-done', 'completed', '2026-10-02T08:00:00Z', '2026-10-02T09:00:00Z'),
        run('run-failed', 'failed', '2026-10-02T09:00:00Z', '2026-10-02T10:00:00Z'),
        run('run-live', 'running', '2026-10-02T09:00:00Z'),
        run('run-child', 'completed', '2026-10-02T09:00:00Z', '2026-10-02T11:00:00Z', { parent_run_id: 'run-done' }),
    ]

    beforeEach(() => window.localStorage.clear())

    it('falls back to the last day on the first visit, lists top-level finishes newest first and marks failures', () => {
        expect(readFinishedWatermark()).toBeNull()
        const finished = finishedSince(runs, readFinishedWatermark(), now)
        expect(finished.map((item) => [item.id, item.mark])).toEqual([
            ['run-failed', 'failed'], ['run-done', 'completed'],
        ])
        expect(hasUnread([], runs, now)).toBe(true)
    })

    it('marks a run that completed at a failure exit as failed, and folds it apart from successes', () => {
        const release = (id: string, endedAt: string, outcome: 'success' | 'failure') => run(id, 'completed', endedAt, endedAt, { title: 'Release', outcome })
        const items = finishedSince([
            release('ok-1', '2026-10-02T11:00:00Z', 'success'),
            release('ok-2', '2026-10-02T10:00:00Z', 'success'),
            release('stop', '2026-10-02T09:00:00Z', 'failure'),
        ], null, now).map((item) => ({ ...item, isNew: false }))
        expect(finishedRows(items).map((row) => [row.latest.id, row.latest.mark, row.count])).toEqual([
            ['stop', 'failed', 1], ['ok-1', 'completed', 2],
        ])
    })

    it('lists only what finished after the newest finish shown', () => {
        markFinishedSeen(runs)
        expect(readFinishedWatermark()).toBe(at('2026-10-02T10:00:00Z'))
        expect(finishedSince(runs, readFinishedWatermark(), now)).toEqual([])
        expect(hasUnread([], runs, now)).toBe(false)

        const later = [...runs.filter((item) => item.run_id !== 'run-live'), run('run-live', 'completed', '2026-10-02T09:00:00Z', '2026-10-02T12:30:00Z')]
        expect(finishedSince(later, readFinishedWatermark(), now).map((item) => item.id)).toEqual(['run-live'])
        expect(hasUnread([], later, now)).toBe(true)
        markFinishedSeen(later)
        expect(hasUnread([], later, now)).toBe(false)
    })

    it('lists a shown failure again when a retry under the same id finishes later', () => {
        markFinishedSeen(runs)
        const retried = runs.map((item) => (item.run_id === 'run-failed' ? run('run-failed', 'completed', '2026-10-02T11:40:00Z', '2026-10-02T11:50:00Z') : item))
        expect(finishedSince(retried, readFinishedWatermark(), now).map((item) => [item.id, item.mark])).toEqual([['run-failed', 'completed']])
        expect(hasUnread([], retried, now)).toBe(true)
    })

    it('never moves the watermark backward, nor records one with nothing finished', () => {
        markFinishedSeen([])
        expect(readFinishedWatermark()).toBeNull()
        markFinishedSeen(runs)
        markFinishedSeen([runs[1]])
        expect(readFinishedWatermark()).toBe(at('2026-10-02T10:00:00Z'))
    })
})

describe('needs you dot', () => {
    beforeEach(() => window.localStorage.clear())
    const now = at('2026-10-02T12:00:00Z')
    const question = (id: string, updatedAt: string): AttentionItem => ({ kind: 'chat_question', id, title: id, project_path: '/work/app', updated_at: updatedAt })
    // A run gate's update time is when it asked.
    const gate = (questionId: string, askedAt: string): AttentionItem => ({ kind: 'run_gate', id: `run-a:${questionId}`, title: 'flow', project_path: '/work/app', run_id: 'run-a', updated_at: askedAt })

    it('shows for any pending attention before the first visit, and clears once shown', () => {
        const item = question('chat-a', '2026-09-01T08:00:00Z')
        expect(hasUnread([item], [], now)).toBe(true)
        markAttentionSeen([item])
        expect(hasUnread([item], [], now)).toBe(false)
    })

    it('shows again for a reopened request, which carries a later update time', () => {
        markAttentionSeen([question('chat-a', '2026-10-02T10:00:00Z')])
        expect(hasUnread([], [], now)).toBe(false)
        expect(hasUnread([question('chat-a', '2026-10-02T11:00:00Z')], [], now)).toBe(true)
    })

    it('shows again for a second gate on the same run', () => {
        markAttentionSeen([gate('gate-1', '2026-10-02T09:00:00Z')])
        expect(hasUnread([gate('gate-1', '2026-10-02T09:00:00Z')], [], now)).toBe(false)
        expect(hasUnread([gate('gate-2', '2026-10-02T09:30:00Z')], [], now)).toBe(true)
    })

    it('never moves the watermark backward, and not before attention loads', () => {
        markAttentionSeen([])
        expect(readAttentionWatermark()).toBeNull()
        markAttentionSeen([question('b', '2026-10-02T11:00:00Z')])
        markAttentionSeen([question('a', '2026-10-02T10:00:00Z')])
        expect(readAttentionWatermark()).toBe(at('2026-10-02T11:00:00Z'))
    })
})

describe('linking work to where it started', () => {
    const chats = [chat('chat-a', '2026-10-01T09:00:00Z', ['run-from-chat'])]

    it('links a run to the chat that launched it', () => {
        expect(sourceOf({ kind: 'run', id: 'run-from-chat' }, chats)).toEqual(chats[0])
        expect(sourceOf({ kind: 'run', id: 'run-by-hand' }, chats)).toBeNull()
    })
})

describe('running now', () => {
    it('lists a chat with a turn in flight, but not one waiting on your answer', () => {
        const replying = { ...chat('replying', '2026-10-01T09:00:00Z'), running: true }
        const asking = { ...chat('asking', '2026-10-01T09:01:00Z'), running: true, needs_attention: true }
        expect(inProgress([], [replying, asking, chat('idle', '2026-10-01T09:02:00Z')]).map((item) => item.id)).toEqual(['replying'])
    })
})
