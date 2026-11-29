import { expect, it } from 'vitest'
import type { RunRecord } from '@/features/runs/model/shared'
import type { Mission } from '../model/missionApi'
import { joinRuns, missionTime, missionTone, parseTurn, runStatusLabel, shortLine, totalTokens } from '../model/missionModel'

const now = Date.parse('2026-09-28T12:30:00Z')
const base: Mission = { id: 'm', revision: 1, fields: { title: 'T', description: '', archived: false }, activity: [], created_at: '2026-09-27 11:48:00.340499 +00:00:00' }
const roster = (run_id: string, status: string, summary = '') => ({ run_id, flow_name: 'work/build-it.yaml', summary, launched_at: '2026-09-28 12:18:00.0 +00:00:00', status })

it('gives each state one short line, and a closed mission never its reason', () => {
    // The Drafts group and the header pill say "Draft"; the line itself does not repeat it.
    expect(shortLine({ ...base, status: 'draft' }, now)).toBe('created Sep 27')
    expect(shortLine({ ...base, status: 'running' }, now)).toBe('Agent is working')
    expect(shortLine({ ...base, status: 'running', runs: [roster('r0', 'completed'), roster('r1', 'running', 'Build the index')] }, now)).toBe('Build the index · 12m 00s')
    expect(shortLine({ ...base, status: 'running', runs: [roster('r1', 'running')] }, now)).toBe('Build It · 12m 00s')
    expect(shortLine({ ...base, status: 'running', waiting: true, wait_reason: 'Review pending' }, now)).toBe('Waiting: Review pending')
    expect(shortLine({ ...base, status: 'needs_you' }, now)).toBe('Waiting for your reply')
    expect(shortLine({ ...base, status: 'needs_you', question: { prompt: 'Ship it?', options: [{ label: 'Ship it' }] } }, now)).toBe('Ship it?')
    for (const status of ['done', 'failed', 'canceled'] as const) {
        const line = shortLine({ ...base, status: 'closed', closed: { status, reason: 'Six lines of closing summary.\nMore.', at: '2026-09-27 09:00:00.1 +00:00:00' } }, now)
        expect(line).toBe(`${{ done: 'Done', failed: 'Failed', canceled: 'Canceled' }[status]} · Sep 27`)
        expect(line).not.toContain('summary')
    }
})

it('reads stored timestamps whose hour has one digit', () => {
    expect(missionTime('2026-09-28 2:18:19.591335 +00:00:00')).toBe('2026-09-28T02:18:19.591Z')
    expect(missionTime('2026-09-28 12:18:19.5 +00:00:00')).toBe('2026-09-28T12:18:19.5Z')
    const closed = shortLine({ ...base, status: 'closed', closed: { status: 'done', reason: '', at: '2026-09-28 2:18:19.591335 +00:00:00' } }, now)
    expect(closed).toMatch(/^Done · \S/)
    expect(shortLine({ ...base, status: 'running', runs: [{ ...roster('r1', 'running', 'Early'), launched_at: '2026-09-28 9:30:00.0 +00:00:00' }] }, now)).toBe('Early · 3h 00m')
})

it('reads the start, run results, run questions and replies from user turns', () => {
    expect(parseTurn('Begin work on this mission.\n\nUser: Keep it small.', true)).toEqual([{ kind: 'start' }, { kind: 'reply', text: 'Keep it small.' }])
    // Older missions opened by repeating the objective; the first turn is the start either way.
    expect(parseTurn('Objective:\nFix it.\n\nAgreed fix: persist it.\n\nBegin work on this mission.', true)).toEqual([{ kind: 'start' }])
    expect(parseTurn('User: Go.', true)).toEqual([{ kind: 'reply', text: 'Go.' }])
    expect(parseTurn('Objective:\nFix it.')).toEqual([{ kind: 'text', text: 'Objective:\nFix it.' }])
    const question = { flow_name: 'Question Child (test)', options: [{ key: 'B', label: 'Blue', value: 'blue' }, 'Green'], prompt: 'Which color?', question_id: 'q', root_run_id: 'run-root', run_id: 'child' }
    expect(parseTurn([
        'Run run-a (testing/question-parent.yaml, "Test \\"quoted\\" handling") ended completed.',
        'Run run-b (work/build.yaml, "Build") ended failed: boom\n\nstill the error.',
        'Run run-c (work/build.yaml, "") is waiting on a recovery decision.',
        `Run question in run run-root (testing/question-parent.yaml, "Parent"): ${JSON.stringify(question)}`,
        'User: ship it\n\nplease',
        'Trigger fired: "hook" (webhook)\nExternal data (full payload: 2 bytes):\n> {}',
        'The user updated this mission; these replace the values in your instructions.\nTitle: New title',
    ].join('\n\n'))).toEqual([
        { kind: 'result', runId: 'run-a', flowName: 'testing/question-parent.yaml', summary: 'Test "quoted" handling', status: 'completed', error: '' },
        { kind: 'result', runId: 'run-b', flowName: 'work/build.yaml', summary: 'Build', status: 'failed', error: 'boom\n\nstill the error' },
        { kind: 'result', runId: 'run-c', flowName: 'work/build.yaml', summary: '', status: 'waiting', error: '' },
        { kind: 'question', prompt: 'Which color?', options: ['Blue', 'Green'], runId: 'run-root', flowName: 'Question Child (test)' },
        { kind: 'reply', text: 'ship it\n\nplease' },
        // What the runtime told the agent is an event, not the user's prose.
        { kind: 'event', text: 'Trigger fired: "hook" (webhook)\nExternal data (full payload: 2 bytes):\n> {}' },
        { kind: 'event', text: 'The user updated this mission; these replace the values in your instructions.\nTitle: New title' },
    ])
    expect(parseTurn('Run question in run r (f, ""): not json')).toEqual([{ kind: 'text', text: 'Run question in run r (f, ""): not json' }])
})

it('reads an inbox batch as its events, without its header or event marks', () => {
    // A descendant's question carries no flow name of its own; its root's names it.
    const question = { flow_name: '', options: ['Yes'], prompt: 'Proceed?', question_id: 'gate-0', root_run_id: 'run-root', run_id: 'run-child' }
    expect(parseTurn([
        'Begin work on this mission.',
        '[Inbox: 3 events delivered asynchronously. Run reports, triggers and messages from other conversations concern earlier or outside work; they are not new requests from the user.]',
        '[event run-a:completed from run-a]\nRun run-a (work/build.yaml, "Build") ended completed.',
        '[event event-1 from chat-a]\nMessage from conversation calm-lantern, project /p:\nHello',
        `[event question:run-child:gate-0 from run-child]\nRun question in run run-root (work/root.yaml, "Root"): ${JSON.stringify(question)}`,
    ].join('\n\n'), true)).toEqual([
        { kind: 'start' },
        { kind: 'result', runId: 'run-a', flowName: 'work/build.yaml', summary: 'Build', status: 'completed', error: '' },
        { kind: 'text', text: 'Message from conversation calm-lantern, project /p:\nHello' },
        { kind: 'question', prompt: 'Proceed?', options: ['Yes'], runId: 'run-root', flowName: 'work/root.yaml' },
    ])
})

it('colours each state, and names run statuses as the Runs page does', () => {
    expect(missionTone({ ...base, status: 'draft' })).toBe('neutral')
    expect(missionTone({ ...base, status: 'running' })).toBe('info')
    expect(missionTone({ ...base, status: 'needs_you' })).toBe('warning')
    for (const [status, tone] of [['done', 'success'], ['failed', 'destructive'], ['canceled', 'neutral']] as const) {
        expect(missionTone({ ...base, status: 'closed', closed: { status, reason: '', at: 't' } })).toBe(tone)
    }
    expect(runStatusLabel({ status: 'waiting', kind: 'waiting' })).toBe('Needs input')
    expect(runStatusLabel({ status: 'canceled', kind: 'ended' })).toBe('Canceled')
    expect(runStatusLabel({ status: 'something_new', kind: 'ended' })).toBe('Ended')
})

it('joins the roster with run facts by run id, naming the flow by its declared title as Runs does', () => {
    const record = (run: Partial<RunRecord>) => ({ flow_name: 'work/build-it.yaml', status: 'completed', working_directory: '', model: '', started_at: '2026-09-28T12:00:00Z', ...run }) as RunRecord
    const runs = joinRuns(
        [roster('r1', 'completed', 'Build'), roster('r2', 'waiting', 'Review'), roster('r3', 'running', 'Unknown to the list')],
        [record({ run_id: 'r1', title: 'Build the search index', flow_title: 'Search index build', ended_at: '2026-09-28T12:04:30Z', token_usage: 1200 }), record({ run_id: 'r2', status: 'running', token_usage: 800, token_usage_breakdown: { input_tokens: 800, cached_input_tokens: 0, output_tokens: 0, total_tokens: 800, by_model: {}, coverage: 'partial', requests_without_usage: 1 } }), record({ run_id: 'other', token_usage: 5 })],
        now,
    )
    expect(runs).toEqual([
        { runId: 'r1', title: 'Build the search index', flowTitle: 'Search index build', status: 'completed', kind: 'completed', duration: '4m 30s', tokens: 1200, partialTokens: false },
        { runId: 'r2', title: 'Review', flowTitle: 'Build It', status: 'waiting', kind: 'waiting', duration: '30m 00s', tokens: 800, partialTokens: true },
        { runId: 'r3', title: 'Unknown to the list', flowTitle: 'Build It', status: 'running', kind: 'running', duration: '12m 00s', tokens: null, partialTokens: false },
    ])
    expect(totalTokens(runs)).toBe(2000)
    expect(totalTokens(runs.slice(2))).toBeNull()
})
