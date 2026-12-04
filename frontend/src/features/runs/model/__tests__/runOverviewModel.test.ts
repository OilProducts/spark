import { describe, expect, it } from 'vitest'

import {
  buildRunContextOverview,
  classifyRunFailure,
  describeFailure,
  errorVisits,
  runTitle,
  formatRunDate,
  formatCompactCount,
  runDayLabel,
  runMatchesSearch,
  runStatusKind,
} from '../runOverviewModel'
import { canContinueRun, canRetryRun, formatDuration, formatRunStatusLabel, runHasEnded } from '../shared'
import type { RunVisit, VisitOutcome } from '../visitModel'

const visit = (nodeId: string, number: number, outcome: VisitOutcome, updates: Record<string, unknown> | null = null): RunVisit => ({
  key: `${nodeId}-${number}`,
  runId: 'run-1',
  nodeId,
  stageIndex: number,
  attempt: 0,
  label: nodeId,
  kind: 'agent_task',
  number,
  count: 1,
  startedAt: null,
  endedAt: null,
  outcome,
  decision: null,
  failureKind: null,
  reason: null,
  status: updates ? { status: 'completed', decision: 'done', context_updates: updates } : null,
  next: null,
  childRun: null,
  childRuns: [],
  parentKey: null,
})

describe('buildRunContextOverview', () => {
  it('keeps each key history across visits, including a clear, grouped by namespace', () => {
    const review1 = visit('review', 1, 'error', { 'context.review.findings': 'missing test' })
    const evaluate1 = visit('evaluate', 2, 'completed', { 'context.review.findings': null, 'context.review.passed': false })
    const review2 = visit('review', 3, 'completed', { 'context.review.findings': 'still missing test', '_attractor.runtime.x': 1 })
    const overview = buildRunContextOverview({
      visits: [review1, evaluate1, review2],
      launchContext: { 'context.task.artifact_path': 'changes/CR-1/request.md' },
      finalContext: {
        'context.review.findings': 'still missing test',
        'context.review.passed': false,
        'context.task.artifact_path': 'changes/CR-1/request.md',
        'stack.child.status': 'completed',
        outcome: 'success',
      },
    })

    expect(overview.namespaces.map((namespace) => namespace.name)).toEqual(['review', 'task'])
    const findings = overview.namespaces[0].keys.find((key) => key.key === 'context.review.findings')!
    expect(findings.value).toBe('still missing test')
    expect(findings.history.map((entry) => [entry.visit?.key ?? 'launch', entry.value])).toEqual([
      ['review-1', 'missing test'],
      ['evaluate-2', null],
      ['review-3', 'still missing test'],
    ])

    const input = overview.namespaces[1].keys[0]
    expect(input).toMatchObject({ key: 'context.task.artifact_path', value: 'changes/CR-1/request.md' })
    expect(input.history).toEqual([{ value: 'changes/CR-1/request.md', visit: null }])

    // System keys are counted, not listed among the namespaces.
    expect(overview.systemKeys).toEqual(['_attractor.runtime.x', 'outcome', 'stack.child.status'])
    expect(overview.namespaces.flatMap((namespace) => namespace.keys.map((key) => key.key))).not.toContain('outcome')
  })

  it('shows a key the final context no longer has as cleared', () => {
    const overview = buildRunContextOverview({
      visits: [visit('review', 1, 'completed', { 'context.review.findings': 'x' }), visit('evaluate', 2, 'completed', { 'context.review.findings': null })],
      launchContext: null,
      finalContext: {},
    })
    expect(overview.namespaces[0].keys[0]).toMatchObject({ key: 'context.review.findings', value: null })
  })

  it('follows the latest visit write over an older snapshot: set, clear, set', () => {
    const review1 = visit('review', 1, 'error', { 'context.review.findings': 'missing test' })
    const evaluate = visit('evaluate', 2, 'completed', { 'context.review.findings': null })
    const review2 = visit('review', 3, 'error', { 'context.review.findings': 'still missing' })
    // The snapshot was taken after the first review; later writes arrive live.
    const stale = { 'context.review.findings': 'missing test', 'context.lint.status': 'clean' }
    const value = (visits: RunVisit[]) => buildRunContextOverview({ visits, launchContext: null, finalContext: stale })
      .namespaces.find((namespace) => namespace.name === 'review')!.keys[0]
    expect(value([review1, evaluate])).toMatchObject({ value: null })
    expect(value([review1, evaluate]).history.at(-1)?.visit).toBe(evaluate)
    expect(value([review1, evaluate, review2]).value).toBe('still missing')
    // A key no visit wrote keeps its snapshot value; a parallel branch's write defers to it too.
    const branch = { ...visit('lint', 4, 'completed', { 'context.lint.status': 'dirty' }), parentKey: 'fanout' }
    const overview = buildRunContextOverview({ visits: [review1, branch], launchContext: null, finalContext: stale })
    expect(overview.namespaces.find((namespace) => namespace.name === 'lint')!.keys[0].value).toBe('clean')
  })
})

describe('errorVisits', () => {
  it('lists every visit that ended in an error the run continued past, in run order', () => {
    const visits = [
      visit('review', 1, 'error'),
      visit('evaluate', 2, 'completed'),
      visit('review', 3, 'error'),
      visit('commit', 4, 'failed'),
    ]
    expect(errorVisits(visits).map((entry) => entry.key)).toEqual(['review-1', 'review-3'])
  })
})

describe('classifyRunFailure', () => {
  it.each([
    ['codergen backend failed: codex app-server error: codex app-server turn timed out waiting for activity', 'infrastructure'],
    ['Unable to start execution container from image spark-runtime:latest: failed to connect to the docker API', 'infrastructure'],
    ['codergen backend failed: usage limit reached', 'infrastructure'],
    ['The binding task source changes/CR-2026-0001/request.md is missing from both the working directory and HEAD.', 'flow'],
    ['max retries exceeded', 'flow'],
    ['', 'flow'],
  ])('%s is a %s failure', (lastError, kind) => {
    expect(classifyRunFailure({ last_error: lastError })).toBe(kind)
  })
})

describe('describeFailure', () => {
  // The detail is the command's stderr, nothing for a bare exit code, else the runtime's text.
  it.each([
    ['tool exited with unmapped code 1; stderr: lint broke', 'The command failed (exit code 1).', 'lint broke'],
    ['tool exited with unmapped code 3', 'The command failed (exit code 3).', null],
    ['tool exited with code 2 instead of 0 with a JSON verdict decision', 'The command failed (exit code 2).', 'as written'],
    ['tool returned undeclared decision "maybe"', 'The command’s output did not name a decision this step can take.', 'as written'],
    ['codergen backend failed: codex app-server error: codex app-server turn timed out waiting for activity', 'The agent could not run: it stopped responding.', 'as written'],
    ['codergen backend failed: usage limit reached', 'The agent could not run: its usage limit was reached.', 'as written'],
    ['codergen backend failed: codex app-server exited unexpectedly', 'The agent could not run.', 'as written'],
    ['stage_failed', 'The step failed without giving a reason.', 'as written'],
  ])('rewords %s', (reason, summary, detail) => {
    expect(describeFailure(reason)).toEqual({ summary, detail: detail === 'as written' ? reason : detail })
  })

  it("names a fork's failing branch by its step and says its error plainly", () => {
    const labels: Record<string, string> = { checks: 'Checks', typecheck: 'Typecheck', tsc: 'Run tsc' }
    const label = (id: string) => labels[id] ?? id
    expect(describeFailure('branch typecheck (index 0) failed at typecheck: tool exited with unmapped code 2; stderr: TS2322', label))
      .toEqual({ summary: 'The Typecheck branch failed. The command failed (exit code 2).', detail: 'TS2322' })
    expect(describeFailure('branch checks (index 1) failed at tsc: tsc exited 2', label))
      .toEqual({ summary: 'The Checks branch failed at Run tsc. tsc exited 2', detail: null })
  })

  it("keeps a flow's or tool's own words as they are", () => {
    expect(describeFailure(' tsc exited 2 ')).toEqual({ summary: 'tsc exited 2', detail: null })
    expect(describeFailure("Command 'just test' timed out after 60 seconds")).toEqual({ summary: "Command 'just test' timed out after 60 seconds", detail: null })
  })
})

describe('runTitle', () => {
  it('uses the generated title, else the first launch input, else the flow title', () => {
    expect(runTitle({ title: 'Tighten the review loop', flow_name: 'implement-change.yaml' })).toBe('Tighten the review loop')
    expect(runTitle({ title: '  ', flow_name: 'Implement Task' })).toBe('Implement Task')
    // The run records its first input in its flow's order.
    expect(runTitle({ flow_name: 'merge-change.yaml', first_launch_input: 'changes/CR-2/request.md' })).toBe('changes/CR-2/request.md')
    // A flow's own title names it, as its run header does.
    expect(runTitle({ flow_name: 'release-check.yaml', flow_title: 'Release readiness' })).toBe('Release readiness')
  })

  it("finds a run by its flow's own title as well as its file name", () => {
    const run = { run_id: 'run-1', status: 'completed', working_directory: '', flow_name: 'release-check.yaml', flow_title: 'Release readiness', title: 'Ship 1.2' }
    expect(runMatchesSearch(run, 'release readiness')).toBe(true)
    expect(runMatchesSearch(run, 'release check')).toBe(true)
    expect(runMatchesSearch(run, 'nightly')).toBe(false)
  })
})

describe('formatRunDate and formatCompactCount', () => {
  const now = Date.parse('2026-09-29T15:00:00')
  it('dates a run by time today, month and day this year, and adds the year before that', () => {
    expect(formatRunDate('2026-09-29T09:05:00', now)).toMatch(/9:05/)
    expect(formatRunDate('2026-09-27T09:05:00', now)).toBe('Sep 27')
    expect(formatRunDate('2025-12-01T09:05:00', now)).toBe('Dec 1, 2025')
    expect(formatRunDate(null, now)).toBe('')
  })
  it('groups runs under Today, Yesterday, then the date', () => {
    expect(runDayLabel('2026-09-29T09:05:00', now)).toBe('Today')
    expect(runDayLabel('2026-09-28T23:59:00', now)).toBe('Yesterday')
    expect(runDayLabel('2026-09-27T09:05:00', now)).toBe('Sep 27')
    expect(runDayLabel('2025-12-01T09:05:00', now)).toBe('Dec 1, 2025')
    expect(runDayLabel(null, now)).toBe('')
  })
  it('formats with the default locale options across invalid, today, yesterday and year-boundary dates', () => {
    const newYear = Date.parse('2026-01-01T10:00:00')
    const local = (timestamp: string, options: Intl.DateTimeFormatOptions) => new Date(timestamp).toLocaleString(undefined, options)
    const monthDay = { month: 'short', day: 'numeric' } as const
    for (const invalid of ['', 'not a date', undefined]) {
      expect(formatRunDate(invalid, newYear)).toBe('')
      expect(runDayLabel(invalid, newYear)).toBe('')
    }
    expect(formatRunDate('2026-01-01T00:30:00', newYear)).toBe(local('2026-01-01T00:30:00', { hour: 'numeric', minute: '2-digit' }))
    expect(runDayLabel('2025-12-31T23:30:00', newYear)).toBe('Yesterday')
    expect(formatRunDate('2025-12-31T23:30:00', newYear)).toBe(local('2025-12-31T23:30:00', { ...monthDay, year: 'numeric' }))
    expect(runDayLabel('2025-12-30T12:00:00', newYear)).toBe(local('2025-12-30T12:00:00', { ...monthDay, year: 'numeric' }))
    expect(runDayLabel('2026-12-30T12:00:00', newYear)).toBe(local('2026-12-30T12:00:00', monthDay))
  })
  it('shortens counts', () => {
    expect(formatCompactCount(5_517_077)).toBe('5.5M')
    expect(formatCompactCount(193_400)).toBe('193.4k')
    expect(formatCompactCount(812)).toBe('812')
  })
})

describe('an unreadable run', () => {
  it('tells the failure story and offers no way to continue it', () => {
    expect(runStatusKind('unreadable', false)).toBe('failed')
    expect(canContinueRun('unreadable')).toBe(false)
    expect(canRetryRun('unreadable')).toBe(false)
    expect(formatRunStatusLabel({ status: 'unreadable', outcome: null, outcome_reason_code: null })).toBe('Unreadable')
  })
})

describe('runHasEnded', () => {
  it('is the one terminal-status list every surface reads', () => {
    for (const status of ['completed', 'failed', 'canceled', 'cancelled', 'aborted', 'validation_error']) expect(runHasEnded(status)).toBe(true)
    for (const status of ['queued', 'running', 'waiting', 'cancel_requested', 'abort_requested', 'unreadable']) expect(runHasEnded(status)).toBe(false)
  })
})

describe('formatDuration', () => {
  it('leaves out the time a run sat stopped before its retry, finished or still running', () => {
    const start = '2026-03-03T07:00:00Z'
    expect(formatDuration(start, '2026-03-03T07:09:23Z', 'completed')).toBe('9m 23s')
    expect(formatDuration(start, '2026-03-03T07:09:23Z', 'completed', undefined, 9 * 60_000 + 21_000)).toBe('2s')
    expect(formatDuration(start, null, 'running', Date.parse('2026-03-03T07:10:00Z'), 9 * 60_000)).toBe('1m 00s')
  })
})
