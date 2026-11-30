import { expect, test, type Page } from '@playwright/test'
import { ensureScreenshotDir, gotoWithRegisteredProject, screenshotPath, stubProjectMetadata } from '../fixtures/smoke-helpers'

type SmokeRunRecord = {
  run_id: string
  flow_name: string
  status: string
  outcome: 'success' | 'failure' | null
  working_directory: string
  project_path: string
  git_branch: string | null
  git_commit: string | null
  model: string
  started_at: string
  ended_at: string | null
  last_error: string
  token_usage: number
  token_usage_breakdown?: {
    input_tokens: number
    cached_input_tokens: number
    output_tokens: number
    total_tokens: number
    by_model: Record<string, {
      input_tokens: number
      cached_input_tokens: number
      output_tokens: number
      total_tokens: number
    }>
  } | null
  estimated_model_cost?: {
    currency: string
    amount: number
    status: 'estimated' | 'partial_unpriced' | 'unpriced'
    unpriced_models: string[]
    by_model?: Record<string, {
      currency: string
      amount: number | null
      status: 'estimated' | 'unpriced'
    }>
  } | null
  current_node?: string | null
  title?: string | null
  parent_run_id?: string | null
  root_run_id?: string | null
}

type SmokeJournalEntry = {
  id: string
  sequence: number
  emitted_at: string
  kind: string
  raw_type: string
  severity: 'info' | 'warning' | 'error'
  summary: string
  node_id?: string | null
  stage_index?: number | null
  source_scope?: 'root' | 'child' | null
  source_parent_node_id?: string | null
  source_flow_name?: string | null
  question_id?: string | null
  payload: Record<string, unknown>
}

test.beforeAll(() => {
  ensureScreenshotDir()
})

test.beforeEach(async ({ page }) => {
  await stubProjectMetadata(page)
})

function buildSmokeRun(projectPath: string, overrides: Partial<SmokeRunRecord> = {}): SmokeRunRecord {
  return {
    run_id: overrides.run_id ?? `run-${Date.now()}`,
    flow_name: overrides.flow_name ?? 'SmokeFlow',
    status: overrides.status ?? 'completed',
    outcome: overrides.outcome ?? 'success',
    working_directory: overrides.working_directory ?? `${projectPath}/workspace`,
    project_path: overrides.project_path ?? projectPath,
    git_branch: overrides.git_branch ?? 'main',
    git_commit: overrides.git_commit ?? 'abc1234',
    model: overrides.model ?? 'gpt-5',
    started_at: overrides.started_at ?? '2026-03-03T12:00:00Z',
    ended_at: overrides.ended_at ?? '2026-03-03T12:02:00Z',
    last_error: overrides.last_error ?? '',
    token_usage: overrides.token_usage ?? 42,
    token_usage_breakdown: overrides.token_usage_breakdown ?? {
      input_tokens: 28,
      cached_input_tokens: 6,
      output_tokens: 14,
      total_tokens: overrides.token_usage ?? 42,
      by_model: {
        'gpt-5.4': {
          input_tokens: 28,
          cached_input_tokens: 6,
          output_tokens: 14,
          total_tokens: overrides.token_usage ?? 42,
        },
      },
    },
    estimated_model_cost: overrides.estimated_model_cost ?? {
      currency: 'USD',
      amount: 0.000257,
      status: 'estimated',
      unpriced_models: [],
      by_model: {
        'gpt-5.4': {
          currency: 'USD',
          amount: 0.000257,
          status: 'estimated',
        },
      },
    },
    current_node: overrides.current_node ?? null,
    title: overrides.title ?? null,
    parent_run_id: overrides.parent_run_id ?? null,
    root_run_id: overrides.root_run_id ?? null,
  }
}

function buildSmokeJournalEntry(sequence: number, overrides: Partial<SmokeJournalEntry>): SmokeJournalEntry {
  return {
    id: overrides.id ?? `journal-${sequence}`,
    sequence,
    emitted_at: overrides.emitted_at ?? `2026-03-03T12:00:${String(sequence).padStart(2, '0')}Z`,
    kind: overrides.kind ?? 'log',
    raw_type: overrides.raw_type ?? 'log',
    severity: overrides.severity ?? 'info',
    summary: overrides.summary ?? `Journal entry ${sequence}`,
    node_id: overrides.node_id ?? null,
    stage_index: overrides.stage_index ?? null,
    source_scope: overrides.source_scope ?? 'root',
    source_parent_node_id: overrides.source_parent_node_id ?? null,
    source_flow_name: overrides.source_flow_name ?? null,
    question_id: overrides.question_id ?? null,
    payload: overrides.payload ?? {},
  }
}

async function stubRunSummary(page: Page, run: SmokeRunRecord, listedRuns: SmokeRunRecord[] = [run]) {
  await page.route('**/attractor/runs**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        runs: listedRuns,
      }),
    })
  })

  await page.route(`**/attractor/pipelines/${run.run_id}`, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        pipeline_id: run.run_id,
        ...run,
        completed_nodes: run.current_node ? [run.current_node] : [],
        progress: {
          current_node: run.current_node ?? null,
          completed_count: run.current_node ? 1 : 0,
        },
      }),
    })
  })
}

async function installMockEventSource(page: Page) {
  await page.addInitScript(() => {
    class MockEventSource {
      static readonly CONNECTING = 0
      static readonly OPEN = 1
      static readonly CLOSED = 2
      static readonly instances: MockEventSource[] = []

      readonly url: string
      readyState = MockEventSource.CONNECTING
      onopen: ((event: Event) => void) | null = null
      onmessage: ((event: MessageEvent<string>) => void) | null = null
      onerror: ((event: Event) => void) | null = null

      constructor(url: string | URL) {
        this.url = String(url)
        MockEventSource.instances.push(this)
        window.setTimeout(() => {
          if (this.readyState === MockEventSource.CLOSED) {
            return
          }
          this.readyState = MockEventSource.OPEN
          this.onopen?.(new Event('open'))
        }, 0)
      }

      emit(payload: unknown) {
        if (this.readyState === MockEventSource.CLOSED) {
          return
        }
        this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(payload) }))
      }

      close() {
        this.readyState = MockEventSource.CLOSED
      }
    }

    ;(globalThis as typeof globalThis & {
      __runEventSourceController?: {
        latestUrl(pattern: string): string | null
        emitLatest(pattern: string, payload: unknown): void
      }
    }).__runEventSourceController = {
      latestUrl(pattern: string) {
        const match = [...MockEventSource.instances]
          .reverse()
          .find((eventSource) => eventSource.url.includes(pattern))
        return match?.url ?? null
      },
      emitLatest(pattern: string, payload: unknown) {
        const match = [...MockEventSource.instances]
          .reverse()
          .find((eventSource) => eventSource.url.includes(pattern))
        if (!match) {
          throw new Error(`No mock EventSource found for pattern: ${pattern}`)
        }
        match.emit(payload)
      },
    }

    Object.defineProperty(globalThis, 'EventSource', {
      configurable: true,
      writable: true,
      value: MockEventSource,
    })
  })
}

async function stubJson(page: Page, pattern: string, body: unknown) {
  await page.route(pattern, async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) })
  })
}

// Each stage completes with a decision, ends in 'error', or is still 'running'.
function stageJournal(stages: Array<[string, number, string]>): SmokeJournalEntry[] {
  return stages.flatMap(([node, index, outcome]) => [
    buildSmokeJournalEntry(index * 2 + 1, {
      kind: 'stage', raw_type: 'StageStarted', summary: `Stage ${node} started`, node_id: node, stage_index: index,
      emitted_at: `2026-03-03T12:0${index}:00Z`, payload: { node_id: node, index },
    }),
    ...(outcome === 'running' ? [] : [buildSmokeJournalEntry(index * 2 + 2, {
      kind: 'stage',
      raw_type: outcome === 'error' ? 'StageFailed' : 'StageCompleted',
      summary: `Stage ${node} ${outcome === 'error' ? 'failed' : 'completed'}`,
      node_id: node,
      stage_index: index,
      emitted_at: `2026-03-03T12:0${index}:42Z`,
      payload: outcome === 'error' ? { node_id: node, index, error: 'stage_failed' } : { node_id: node, index, outcome: 'completed', decision: outcome },
    })]),
  ]).reverse()
}

async function openRunsForSmokeTest(page: Page, projectPath: string) {
  await gotoWithRegisteredProject(page, projectPath)
  await page.getByTestId('activity-runs').click()
  // The list spans every project; show only this test's project.
  await page.getByTestId('runs-project-filter').selectOption(projectPath)
  await expect(page.getByTestId('run-history-row').first()).toBeVisible()
  await page.getByTestId('run-history-row').first().click()
  await expect(page.getByTestId('run-summary-panel')).toBeVisible()
}

test('a completed run opens on its status item with its result, source, what did not pass, and outputs', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-summary-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-summary-${Date.now()}`,
    flow_name: 'software-development/smoke-flow.yaml',
    title: 'Tighten the smoke loop',
    git_branch: 'feature/traceability',
    git_commit: 'fedcba9876543210',
  })

  await stubRunSummary(page, run)
  await page.route(`**/attractor/pipelines/${run.run_id}`, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        pipeline_id: run.run_id,
        ...run,
        executions: [
          { run_id: run.run_id, node_id: 'review', stage_index: 0, attempt: 0, status: { status: 'error', decision: null, failure_kind: 'runtime', tolerable: true, failure_reason: 'Missing a regression test.' } },
          { run_id: run.run_id, node_id: 'commit', stage_index: 1, attempt: 0, status: { status: 'completed', decision: 'done' } },
        ],
        child_runs: [],
      }),
    })
  })
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/journal**`, {
    pipeline_id: run.run_id,
    entries: stageJournal([['review', 0, 'error'], ['commit', 1, 'done']]),
    oldest_sequence: 1,
    newest_sequence: 4,
    has_older: false,
  })
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/graph-preview**`, {
    status: 'ok',
    flow: { title: 'Smoke Flow', nodes: { review: { kind: 'agent_task', label: 'Review' }, commit: { kind: 'tool', label: 'Commit Findings' } } },
    graph: { nodes: [], edges: [] },
    diagnostics: [],
    errors: [],
  })
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/executions/*/*/transcript`, { records: [] })
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/result`, {
    run_id: run.run_id,
    status: 'completed',
    state: 'ready',
    source_node_id: 'commit',
    source_artifact_path: 'logs/commit/response.md',
    display_mode: 'raw',
    body_markdown: 'Committed **the fix**.',
    summary_enabled: false,
  })
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/artifacts`, {
    pipeline_id: run.run_id,
    artifacts: [
      { path: 'result/result.md', size_bytes: 20, media_type: 'text/markdown', viewable: true },
      { path: 'artifacts/flow/flow-definition.json', size_bytes: 20, media_type: 'application/json', viewable: true },
    ],
  })
  await openRunsForSmokeTest(page, projectPath)

  // The header is a breadcrumb, the title with its status pill, and one line of facts.
  await expect(page.getByTestId('run-header-flow')).toHaveText('Smoke Flow')
  await expect(page.getByTestId('run-header-title')).toHaveText('Tighten the smoke loop')
  await expect(page.getByTestId('run-header-status')).toHaveText('Completed')
  await expect(page.getByTestId('run-header-facts')).toContainText('42 tokens · fedcba9')
  await expect(page.getByTestId('run-summary-retry-button')).toHaveCount(0)
  await expect(page.getByTestId('run-summary-cancel-button')).toHaveCount(0)
  await expect(page.getByRole('tablist')).toHaveCount(0)

  const status = page.getByTestId('run-status-item')
  await expect(page.getByTestId('run-visit-item-status')).toHaveAttribute('aria-selected', 'true')
  await expect(page.getByTestId('run-result-body')).toContainText('Committed the fix.')
  await expect(page.getByTestId('run-status-result-source')).toHaveText(' · from Commit Findings')
  await expect(page.getByTestId('run-status-did-not-pass')).toContainText('Review: Missing a regression test.')
  await expect(page.getByTestId('run-output-commit')).toHaveText('fedcba9 on feature/traceability')
  await expect(page.getByTestId('run-output-file')).toHaveText(['result.md', 'flow snapshot'])

  // Run facts stay collapsed until asked for.
  await expect(page.getByTestId('run-fact-cost')).toBeHidden()
  await status.getByText('Run facts').click()
  await expect(page.getByTestId('run-fact-cost')).toContainText('$0.000257')
  await expect(page.getByTestId('run-fact-model-usage')).toContainText('gpt-5.4')
  await page.screenshot({ path: screenshotPath('08b-runs-panel-populated-summary.png'), fullPage: true })

  await status.getByTestId('run-visit-link').click()
  await expect(page.getByTestId('run-visit-view-title')).toHaveText('Review')
})

test('run journal inspector hydrates durable history, pages older entries, and applies live tail updates with pinned questions', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-journal-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-journal-${Date.now()}`,
    flow_name: 'JournalFlow',
    status: 'running',
    outcome: null,
    ended_at: null,
    current_node: 'approve_release',
  })
  const journalRequestUrls: string[] = []
  const latestEntries = [
    buildSmokeJournalEntry(5, {
      kind: 'interview',
      raw_type: 'human_gate',
      summary: 'Human gate pending: Approve production deploy?',
      node_id: 'approve_release',
      stage_index: 3,
      question_id: 'gate-approve',
      payload: {
        node_id: 'approve_release',
        prompt: 'Approve production deploy?',
        question_id: 'gate-approve',
        question_type: 'MULTIPLE_CHOICE',
        options: [
          {
            label: 'Approve',
            value: 'approve',
            key: 'A',
            description: 'Ship the release',
          },
          {
            label: 'Hold',
            value: 'hold',
            key: 'H',
            description: 'Keep the gate closed',
          },
        ],
      },
    }),
    buildSmokeJournalEntry(4, {
      kind: 'log',
      raw_type: 'log',
      summary: 'Deploy package uploaded to staging.',
      payload: {
        msg: 'Deploy package uploaded to staging.',
      },
    }),
  ]
  const olderEntries = [
    buildSmokeJournalEntry(3, {
      kind: 'stage',
      raw_type: 'StageCompleted',
      summary: 'Stage build completed',
      node_id: 'build',
      stage_index: 2,
      payload: {
        node_id: 'build',
        outcome: 'completed',
        decision: 'done',
      },
    }),
    buildSmokeJournalEntry(2, {
      kind: 'stage',
      raw_type: 'StageStarted',
      summary: 'Stage build started',
      node_id: 'build',
      stage_index: 2,
      payload: {
        node_id: 'build',
      },
    }),
  ]

  await installMockEventSource(page)
  await stubRunSummary(page, run)
  await page.route(`**/attractor/pipelines/${run.run_id}/journal**`, async (route) => {
    const requestUrl = new URL(route.request().url())
    journalRequestUrls.push(requestUrl.toString())
    const beforeSequence = requestUrl.searchParams.get('before_sequence')
    const isOlderPage = beforeSequence === '4'
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        pipeline_id: run.run_id,
        entries: isOlderPage ? olderEntries : latestEntries,
        oldest_sequence: isOlderPage ? 2 : 4,
        newest_sequence: isOlderPage ? 3 : 5,
        has_older: !isOlderPage,
      }),
    })
  })

  const answers: unknown[] = []
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/questions`, {
    pipeline_id: run.run_id,
    questions: [{
      question_id: 'gate-approve',
      node_id: 'approve_release',
      prompt: 'Approve production deploy?',
      question_type: 'MULTIPLE_CHOICE',
      options: [{ label: 'Approve', value: 'approve', key: 'A' }, { label: 'Hold', value: 'hold', key: 'H' }],
    }],
  })
  await page.route(`**/attractor/pipelines/${run.run_id}/questions/gate-approve/answer`, async (route) => {
    answers.push(route.request().postDataJSON())
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ status: 'accepted', pipeline_id: run.run_id, question_id: 'gate-approve' }),
    })
  })
  await openRunsForSmokeTest(page, projectPath)

  // The waiting run opens on its status item, which holds the question.
  const pendingQuestionsPanel = page.getByTestId('run-status-item').getByTestId('run-pending-human-gates-panel')
  const journalPanel = page.getByTestId('run-journal-panel')

  await expect(pendingQuestionsPanel).toBeVisible()
  await expect(pendingQuestionsPanel).toContainText('Approve production deploy?')
  await page.getByTestId('run-journal-toggle').click()
  await expect(journalPanel).toBeVisible()
  await expect(journalPanel).toContainText('Deploy package uploaded to staging.')

  await expect
    .poll(async () => {
      return page.evaluate(() => {
        return (globalThis as typeof globalThis & {
          __runEventSourceController?: {
            latestUrl(pattern: string): string | null
          }
        }).__runEventSourceController?.latestUrl('/workspace/api/live/events') ?? ''
      })
    })
    .toContain(`run_id=${run.run_id}`)

  // Older pages load on their own: visits need the whole journal.
  await expect(journalPanel).toContainText('Build completed')
  await expect(journalPanel).toContainText('Build started')
  expect(journalRequestUrls.some((url) => url.includes('before_sequence=4'))).toBe(true)

  await page.evaluate(({ runId }) => {
    ;(globalThis as typeof globalThis & {
      __runEventSourceController?: {
        emitLatest(pattern: string, payload: unknown): void
      }
    }).__runEventSourceController?.emitLatest('/workspace/api/live/events', {
      type: 'run.journal_entry',
      resource: { kind: 'run', id: runId },
      payload: {
        type: 'StageCompleted',
        sequence: 6,
        emitted_at: '2026-03-03T12:00:06Z',
        node_id: 'deploy',
        index: 4,
        outcome: 'completed',
        decision: 'done',
      },
    })
    ;(globalThis as typeof globalThis & {
      __runEventSourceController?: {
        emitLatest(pattern: string, payload: unknown): void
      }
    }).__runEventSourceController?.emitLatest('/workspace/api/live/events', {
      type: 'run.journal_entry',
      resource: { kind: 'run', id: runId },
      payload: {
        type: 'StageTransition',
        sequence: 7,
        emitted_at: '2026-03-03T12:00:07Z',
        node_id: 'deploy',
        index: 4,
        decision: 'done',
        target: 'approve_release',
        visit: 2,
      },
    })
  }, { runId: run.run_id })

  // The route it took says the step completed, so that line stands for both.
  await expect(journalPanel).toContainText('Deploy → Approve Release on done (visit 2)')
  await expect(journalPanel).not.toContainText('Deploy completed')
  await page.screenshot({ path: screenshotPath('08c-runs-panel-journal-live-tail.png'), fullPage: true })

  // The question is answered in place on the status item: the choice reads as its label
  // and answers with its decision id.
  await page.getByTestId('run-visit-item-status').click()
  await pendingQuestionsPanel.getByRole('button', { name: 'Approve', exact: true }).click()
  await expect.poll(() => answers).toEqual([expect.objectContaining({ question_id: 'gate-approve', selected_value: 'approve' })])
})

test('on a phone a waiting run leads with its question, and its graph opens just below the Graph toggle', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-phone-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-phone-${Date.now()}`,
    status: 'running',
    outcome: null,
    ended_at: null,
    current_node: 'approve_release',
  })
  await installMockEventSource(page)
  await stubRunSummary(page, run)
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/questions`, {
    pipeline_id: run.run_id,
    questions: [{
      question_id: 'gate-approve',
      node_id: 'approve_release',
      prompt: 'Approve production deploy?',
      question_type: 'MULTIPLE_CHOICE',
      options: [{ label: 'Approve', value: 'approve', key: 'A' }, { label: 'Hold', value: 'hold', key: 'H' }],
    }],
  })
  await page.setViewportSize({ width: 390, height: 844 })
  await openRunsForSmokeTest(page, projectPath)

  const answer = page.getByTestId('run-pending-human-gate-answer-approve')
  const toggle = page.getByTestId('run-graph-toggle')
  await expect(answer).toBeVisible()
  await toggle.click()
  const graph = page.getByTestId('run-graph-panel')
  await expect(graph).toBeVisible()
  const [answerBox, toggleBox, graphBox] = await Promise.all([answer.boundingBox(), toggle.boundingBox(), graph.boundingBox()])
  // The question comes before the graph, and the toggle that hides the graph sits less than half a screen above it.
  expect(answerBox!.y).toBeLessThan(graphBox!.y)
  expect(toggleBox!.y).toBeLessThan(graphBox!.y)
  expect(graphBox!.y - toggleBox!.y).toBeLessThan(844 / 2)
})

test('run checkpoint refreshes on revisit for item 9.2-01', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-checkpoint-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-checkpoint-${Date.now()}`,
    flow_name: 'CheckpointFlow',
    current_node: 'implement',
  })
  const other = buildSmokeRun(projectPath, { run_id: `run-checkpoint-other-${Date.now()}`, flow_name: 'OtherFlow' })
  let checkpointFetchCount = 0

  await stubRunSummary(page, run, [run, other])
  await page.route(`**/attractor/pipelines/${run.run_id}/checkpoint`, async (route) => {
    checkpointFetchCount += 1
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        pipeline_id: run.run_id,
        checkpoint: {
          current_node: 'implement',
          completed_nodes: ['start', 'plan'],
          retry_counts: { implement: 1 },
          timestamp: '2026-03-03T12:01:30Z',
        },
      }),
    })
  })

  await openRunsForSmokeTest(page, projectPath)

  const row = (runId: string) => page.locator(`[data-testid="run-history-row"][data-run-id="${runId}"]`)
  await row(run.run_id).click()
  await expect.poll(() => checkpointFetchCount).toBeGreaterThanOrEqual(1)
  const fetchedBefore = checkpointFetchCount

  // Leaving the run and coming back refreshes its checkpoint.
  await row(other.run_id).click()
  await row(run.run_id).click()
  await expect.poll(() => checkpointFetchCount).toBeGreaterThan(fetchedBefore)
  await page.screenshot({ path: screenshotPath('08d-runs-panel-checkpoint-viewer.png'), fullPage: true })
})

test('run context viewer supports search, copy, and export actions for items 9.3-01 and 9.3-03', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-context-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-context-${Date.now()}`,
    flow_name: 'ContextFlow',
  })

  await stubRunSummary(page, run)
  await page.route(`**/attractor/pipelines/${run.run_id}/context`, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        pipeline_id: run.run_id,
        context: {
          'graph.goal': 'Ship copy export',
          'context.owner': 'reviewer',
          'context.retries': 1,
        },
      }),
    })
  })

  await openRunsForSmokeTest(page, projectPath)
  await page.getByTestId('run-visit-item-context').click()
  await page.evaluate(() => {
    Object.defineProperty(window.navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (value: string) => {
          ;(globalThis as typeof globalThis & { __copied_context_payload__?: string }).__copied_context_payload__ = value
        },
      },
    })
  })

  await expect(page.getByTestId('run-context-panel')).toBeVisible()
  await expect(page.getByTestId('run-context-row')).toHaveCount(2)
  // Keys outside context. are runtime bookkeeping, collapsed behind a count.
  await expect(page.getByTestId('run-context-runtime-group')).toContainText('1 system key')
  await page.getByTestId('run-context-search-input').fill('owner')
  await expect(page.getByTestId('run-context-row')).toHaveCount(1)
  await expect(page.getByTestId('run-context-row-value')).toContainText('reviewer')

  await page.getByTestId('run-context-copy-button').click()
  await expect(page.getByTestId('run-context-copy-status')).toContainText('Filtered context copied.')
  await expect
    .poll(() => page.evaluate(() => (globalThis as typeof globalThis & { __copied_context_payload__?: string }).__copied_context_payload__ || ''))
    .toContain(`"pipeline_id": "${run.run_id}"`)
  await expect(page.getByTestId('run-context-export-button')).toHaveAttribute('href', /data:application\/json/)
  await page.screenshot({ path: screenshotPath('08f-runs-panel-context-viewer.png'), fullPage: true })
})

test('run graph panel renders /pipelines/{id}/graph-preview output for item 9.5-02', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-graph-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-graph-${Date.now()}`,
    flow_name: 'GraphFlow',
  })

  await stubRunSummary(page, run)
  await page.route(`**/attractor/pipelines/${run.run_id}/graph-preview`, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        status: 'ok',
        graph: {
          nodes: [
            { id: 'start', label: 'Start', shape: 'Mdiamond' },
            { id: 'review', label: 'Review', shape: 'box' },
            { id: 'done', label: 'Done', shape: 'Msquare' },
          ],
          edges: [
            { from: 'start', to: 'review', kind: 'route', decision: 'next', description: 'Enter the first workflow step.', label: '' },
            { from: 'review', to: 'done', kind: 'route', decision: 'done', description: 'The review is complete.', label: '' },
          ],
        },
        diagnostics: [],
        errors: [],
      }),
    })
  })

  await openRunsForSmokeTest(page, projectPath)

  const graphPanel = page.getByTestId('run-graph-panel')
  await expect(graphPanel).toHaveCount(0)
  await page.getByTestId('run-graph-toggle').click()
  await expect(graphPanel).toBeVisible()
  await expect(page.getByTestId('run-graph-canvas')).toBeVisible()
  await expect(page.locator('[data-testid="run-graph-canvas"] .react-flow__node')).toHaveCount(3)
  await graphPanel.scrollIntoViewIfNeeded()
  await graphPanel.screenshot({ path: screenshotPath('08n-runs-panel-run-graph.png') })
})

test('a run graph too big to show whole opens with a minimap of its steps, gone once its toggle no longer fits', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  const projectPath = `/tmp/ui-smoke-project-runs-minimap-${Date.now()}`
  const run = buildSmokeRun(projectPath, { run_id: `run-minimap-${Date.now()}`, flow_name: 'LongFlow' })
  const ids = Array.from({ length: 20 }, (_, index) => `step_${index}`)

  await stubRunSummary(page, run)
  await page.route(`**/attractor/pipelines/${run.run_id}/graph-preview`, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        status: 'ok',
        graph: {
          nodes: ids.map((id) => ({ id, label: id, shape: 'box' })),
          edges: ids.slice(1).map((id, index) => ({ from: ids[index], to: id, kind: 'route', decision: 'next', description: '', label: '' })),
        },
        diagnostics: [],
        errors: [],
      }),
    })
  })

  await openRunsForSmokeTest(page, projectPath)
  await page.getByTestId('run-graph-toggle').click()
  const canvas = page.getByTestId('run-graph-canvas')
  await expect(canvas.locator('.react-flow__minimap')).toBeVisible()
  await expect(canvas.locator('.react-flow__minimap-node')).toHaveCount(ids.length)
  await page.getByTestId('run-graph-panel').screenshot({ path: screenshotPath('08o-runs-panel-run-graph-minimap.png') })

  await page.setViewportSize({ width: 390, height: 844 })
  await expect(canvas.locator('.react-flow__node').first()).toBeVisible()
  await expect(canvas.locator('.react-flow__minimap')).toHaveCount(0)
})

test('a failed run shows its failure, the visit it stopped in, and that visit\'s files', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-failed-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-failed-${Date.now()}`,
    flow_name: 'FailedFlow',
    status: 'failed',
    outcome: 'failure',
    last_error: 'codergen backend failed: codex app-server exited unexpectedly',
  })

  await stubRunSummary(page, run)
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/journal**`, {
    pipeline_id: run.run_id,
    entries: stageJournal([['start', 0, 'next'], ['implement', 1, 'running']]),
    oldest_sequence: 1,
    newest_sequence: 3,
    has_older: false,
  })
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/artifacts`, {
    pipeline_id: run.run_id,
    artifacts: [
      { path: 'logs/implement/executions/1-0/prompt.md', size_bytes: 80, media_type: 'text/markdown', viewable: true },
    ],
  })
  await page.route(`**/attractor/pipelines/${run.run_id}/artifacts/**`, async (route) => {
    await route.fulfill({
      status: 404,
      contentType: 'application/json',
      body: JSON.stringify({ detail: 'Artifact not found' }),
    })
  })

  await openRunsForSmokeTest(page, projectPath)
  await expect(page.getByTestId('run-summary-retry-button')).toBeVisible()
  await expect(page.getByTestId('run-summary-cancel-button')).toHaveCount(0)

  await expect(page.getByTestId('run-status-failure')).toHaveText('The agent could not run.')
  await expect(page.getByTestId('run-status-failure-detail')).toHaveText('codergen backend failed: codex app-server exited unexpectedly')
  await expect(page.getByTestId('run-status-failure-kind')).toHaveAttribute('data-kind', 'infrastructure')
  await expect(page.getByTestId('run-status-no-outputs')).toContainText('None: the run ended before it produced a result.')
  const stoppedIn = page.getByTestId('run-status-stopped-in').getByTestId('run-visit-link')
  await expect(stoppedIn).toHaveText('Implement')
  await stoppedIn.click()
  await expect(page.getByTestId('run-visit-view-title')).toHaveText('Implement')

  // The visit's files open in the artifact viewer, which reports a missing file.
  await page.getByTestId('run-visit-file').click()
  await expect(page.getByTestId('run-artifact-viewer-error')).toContainText(
    'This file is no longer there.',
  )
  await page.getByTestId('run-artifact-viewer').screenshot({ path: screenshotPath('08o-runs-panel-artifact-missing-partial.png') })
})

test('the run selector lists runs by title, folds child runs, and filters on search', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-selector-${Date.now()}`
  const parent = buildSmokeRun(projectPath, { run_id: `run-parent-${Date.now()}`, flow_name: 'implement-change.yaml', title: 'Fix the flaky webhook test' })
  const child = buildSmokeRun(projectPath, {
    run_id: `run-child-${Date.now()}`,
    flow_name: 'Implement Task',
    parent_run_id: parent.run_id,
    root_run_id: parent.run_id,
  })
  const other = buildSmokeRun(projectPath, { run_id: `run-other-${Date.now()}`, flow_name: 'merge-change.yaml', status: 'failed', title: 'Merge the Runs redesign' })

  await stubRunSummary(page, parent, [parent, child, other])
  await gotoWithRegisteredProject(page, projectPath)
  await page.getByTestId('activity-runs').click()
  await page.getByTestId('runs-project-filter').selectOption(projectPath)

  const titles = page.getByTestId('run-history-row-title')
  await expect(titles).toHaveText(['Fix the flaky webhook test', 'Merge the Runs redesign'])
  await expect(page.getByTestId('run-history-row-meta').nth(1)).toContainText('Merge Change')
  await expect(page.getByTestId('run-history-row-status')).toHaveText([' · Failed'])
  await page.getByTestId('run-history-children-toggle').click()
  await expect(titles).toHaveText(['Fix the flaky webhook test', 'Implement Task', 'Merge the Runs redesign'])
  await page.getByTestId('run-list-search-input').fill('merge')
  await expect(titles).toHaveText(['Merge the Runs redesign'])
})

test('run visits list a review loop and show one visit at a time', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-visits-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-visits-${Date.now()}`,
    flow_name: 'LoopFlow',
  })
  // Each stage completes with a decision; Evaluate's first decision sends the work back.
  const stages: Array<[string, number, string]> = [
    ['start', 0, 'next'],
    ['implement', 1, 'done'],
    ['evaluate', 2, 'revise'],
    ['implement', 3, 'done'],
    ['evaluate', 4, 'approve'],
    ['done', 5, 'done'],
  ]
  const journal = stages.flatMap(([node, index, outcome]) => [
    buildSmokeJournalEntry(index * 2 + 1, {
      kind: 'stage', raw_type: 'StageStarted', summary: `Stage ${node} started`, node_id: node, stage_index: index,
      emitted_at: `2026-03-03T12:0${index}:00Z`, payload: { node_id: node, index },
    }),
    buildSmokeJournalEntry(index * 2 + 2, {
      kind: 'stage',
      raw_type: 'StageCompleted',
      summary: `Stage ${node} completed`,
      node_id: node,
      stage_index: index,
      emitted_at: `2026-03-03T12:0${index}:42Z`,
      payload: { node_id: node, index, outcome: 'completed', decision: outcome },
    }),
  ]).reverse()
  const rejection = {
    status: 'completed',
    decision: 'revise',
    failure_reason: '',
    notes: 'Missing regression tests.',
    context_updates: {
      'context.review.required_changes': 'Add a regression test for the loop.',
      'context.review.approved': null,
      last_stage: 'evaluate',
    },
  }
  const draft = { status: 'completed', decision: 'done', notes: '', context_updates: { 'context.review.approved': 'draft looks fine' } }
  const envelope = JSON.stringify({ decision: 'revise', context_updates: rejection.context_updates })
  const segment = (id: string, order: number, content: string) => ({
    id, turn_id: 'response', order, kind: 'assistant_message', role: 'assistant', status: 'complete',
    timestamp: '2026-03-03T12:02:30Z', updated_at: '2026-03-03T12:02:30Z', content,
  })

  await stubRunSummary(page, run)
  // The context as the run left it: the rejection's required change, its cleared key gone.
  await page.route(`**/attractor/pipelines/${run.run_id}/context`, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        pipeline_id: run.run_id,
        context: { 'context.review.required_changes': 'Add a regression test for the loop.', last_stage: 'evaluate' },
      }),
    })
  })
  await page.route(`**/attractor/pipelines/${run.run_id}`, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        pipeline_id: run.run_id,
        ...run,
        completed_nodes: ['done'],
        progress: { current_node: 'done', completed_count: 6 },
        executions: stages.map(([node, index, outcome]) => ({
          run_id: run.run_id,
          node_id: node,
          stage_index: index,
          attempt: 0,
          status: index === 2 ? rejection : index === 1 ? draft : { status: 'completed', decision: outcome, notes: '', context_updates: {} },
        })),
        child_runs: [],
      }),
    })
  })
  await page.route(`**/attractor/pipelines/${run.run_id}/executions/*/*/transcript`, async (route) => {
    const path = new URL(route.request().url()).pathname
    const isRejection = path.endsWith('/evaluate/2-0/transcript')
    // A long visit: twelve steps fold to the first five and last three.
    const longSteps = path.endsWith('/implement/1-0/transcript')
      ? Array.from({ length: 12 }, (_, step) => ({ type: 'segment_upsert', source_event_sequence: step + 1, segment: segment(`step-${step}`, step + 1, `Step ${step + 1} of the draft.`) }))
      : []
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        records: longSteps.length > 0 ? longSteps : isRejection
          ? [
            { type: 'turn_upsert', turn: { id: 'prompt', role: 'user', kind: 'message', content: 'Judge the implementation against the contract.' } },
            { type: 'segment_upsert', source_event_sequence: 1, segment: segment('reply', 1, 'Checked the diff; the loop has no regression test.') },
            { type: 'segment_upsert', source_event_sequence: 2, segment: segment('final', 2, envelope) },
          ]
          : [],
      }),
    })
  })
  await page.route(`**/attractor/pipelines/${run.run_id}/journal**`, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ pipeline_id: run.run_id, entries: journal, oldest_sequence: 1, newest_sequence: 12, has_older: false }),
    })
  })
  await page.route(`**/attractor/pipelines/${run.run_id}/graph-preview**`, async (route) => {
    const nodes = [
      { id: 'start', label: 'Start', kind: 'start', routes: { next: { to: 'implement', description: 'Enter the first workflow step.' } } },
      { id: 'implement', label: 'Implement', kind: 'agent_task', routes: { done: { to: 'evaluate', description: 'The implementation pass is complete.' } } },
      {
        id: 'evaluate',
        label: 'Evaluate',
        kind: 'agent_task',
        routes: {
          fix: { to: 'implement', description: 'Required fixes remain.' },
          ready: { to: 'done', description: 'The work is ready.' },
        },
      },
      { id: 'done', label: 'Done', kind: 'exit', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } } },
    ]
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        status: 'ok',
        flow: {
          nodes: Object.fromEntries(nodes.map((node) => [node.id, {
            ...node,
            ...(node.id === 'evaluate' ? { contracts: { reads_context: ['context.task.objective'] } } : {}),
          }])),
        },
        graph: {
          nodes: nodes.map((node) => ({ id: node.id, label: node.label, shape: 'box' })),
          edges: nodes.flatMap((node) => Object.entries(node.routes ?? {}).map(([decision, route]) => ({
            from: node.id, to: route.to, kind: 'route', decision, description: route.description, label: '',
          }))),
        },
        diagnostics: [],
        errors: [],
      }),
    })
  })

  await openRunsForSmokeTest(page, projectPath)
  await expect(page.getByTestId('run-graph-panel')).toHaveCount(0)

  // One row per visit, a small visit number for repeated nodes, marks only where notable.
  const rows = page.getByTestId('run-visit-row')
  // The exit node that simply completed is left out; each row has at most one mark.
  await expect(rows).toHaveCount(5)
  await expect(rows.getByTestId('run-visit-row-count')).toHaveText(['', '1', '1', '2', '2'])
  await expect(rows.nth(2).locator('[data-mark]')).toHaveCount(1)
  await expect(rows.nth(2).locator('[data-mark="loop_back"]')).toBeVisible()
  // The visit that looped back says where it went.
  await expect(rows.nth(2).getByTestId('run-visit-row-next-note')).toHaveText('Looped back to Implement')
  await expect(rows.nth(4).locator('[data-mark]')).toHaveCount(0)
  await expect(rows.nth(4).getByTestId('run-visit-row-next-note')).toHaveCount(0)
  await expect(page.getByTestId('run-visit-item-context')).toContainText(/\d+ keys?/)

  // A long visit shows every step.
  await rows.nth(1).click()
  const work = page.getByTestId('run-visit-work')
  await expect(work).toContainText('Step 6 of the draft.')
  await expect(page.getByTestId('run-visit-transcript-unfold')).toHaveCount(0)

  // The Evaluate visit that sent the work back: status and decision, instructions, transcript, notes, writes.
  await rows.nth(2).click()
  const view = page.getByTestId('run-visit-view')
  await expect(view).toContainText('Visit 1 of 2')
  await expect(page.getByTestId('run-visit-view-outcome')).toHaveText('Completed')
  await expect(page.getByTestId('run-visit-decision')).toHaveText('Decision revise')
  const instructions = page.getByTestId('run-visit-instructions')
  await expect(instructions).not.toHaveAttribute('open', '')
  // Collapsed, the instructions still show how they begin.
  await expect(page.getByTestId('run-visit-instructions-preview')).toHaveText('Judge the implementation against the contract.')
  await instructions.locator('summary').click()
  await expect(page.getByTestId('run-visit-instructions-preview')).toBeHidden()
  await expect(instructions).toContainText('Judge the implementation against the contract.')
  await expect(page.getByTestId('run-visit-reads')).toContainText('task.objective')
  await expect(page.getByTestId('run-visit-work')).toContainText('the loop has no regression test')
  await expect(page.getByTestId('run-visit-work')).not.toContainText('"decision"')
  await expect(page.getByTestId('run-visit-reason')).toHaveText('Missing regression tests.')
  await expect(page.getByTestId('run-visit-returned')).toContainText('Looped back to')
  await expect(page.getByTestId('run-visit-next')).toHaveText('Implement 2')
  await expect(page.locator('[data-testid="run-visit-write"][data-key="context.review.required_changes"]')).toContainText('Add a regression test for the loop.')
  await expect(page.locator('[data-testid="run-visit-write"][data-key="context.review.approved"]')).toContainText('cleared')
  await page.screenshot({ path: screenshotPath('08d-runs-panel-visit-view.png'), fullPage: true })

  // The picker jumps between this node's visits.
  await page.getByTestId('run-visit-picker').getByRole('button', { name: 'Visit 2 of 2' }).click()
  await expect(view).toContainText('Visit 2 of 2')
  await expect(page.getByTestId('run-visit-view-outcome')).toHaveText('Completed')
  await expect(page.getByTestId('run-visit-decision')).toHaveText('Decision approve')

  // Keyboard: left/right step within the node, up/down and j/k move through the list.
  await rows.nth(4).focus()
  await page.keyboard.press('ArrowLeft')
  await expect(rows.nth(2)).toHaveAttribute('aria-selected', 'true')
  await page.keyboard.press('ArrowUp')
  await expect(rows.nth(1)).toHaveAttribute('aria-selected', 'true')
  await expect(page.getByTestId('run-visit-view-title')).toHaveText('Implement')
  await page.keyboard.press('j')
  await expect(rows.nth(2)).toHaveAttribute('aria-selected', 'true')
  await page.keyboard.press('ArrowRight')
  await expect(rows.nth(4)).toHaveAttribute('aria-selected', 'true')

  // The graph stays hidden until toggled, by button or by g.
  await expect(page.getByTestId('run-graph-panel')).toHaveCount(0)
  await page.keyboard.press('g')
  await expect(page.getByTestId('run-graph-panel')).toBeVisible()
  await page.getByTestId('run-graph-toggle').click()
  await expect(page.getByTestId('run-graph-panel')).toHaveCount(0)

  // A written key opens the Context item at that key, with its history across visits,
  // even when an earlier search would hide it.
  await page.getByTestId('run-visit-item-context').click()
  await page.getByTestId('run-context-search-input').fill('unrelated search')
  await expect(page.getByTestId('run-context-row')).toHaveCount(0)
  await rows.nth(2).click()
  await page.locator('[data-testid="run-visit-write"][data-key="context.review.approved"]').getByTestId('run-visit-context-key').click()
  await expect(page.getByTestId('run-visit-item-context')).toHaveAttribute('aria-selected', 'true')
  const approved = page.locator('[data-testid="run-context-row"][data-context-key="context.review.approved"]')
  await expect(approved).toContainText('cleared by Evaluate 1')
  // Opened from a visit, the key shows its history straight away.
  await expect(approved.getByTestId('run-context-history-toggle')).toHaveAttribute('aria-expanded', 'true')
  await expect(approved.getByTestId('run-context-history-entry')).toHaveText(['Implement 1:draft looks fine', 'Evaluate 1:cleared'])
  await expect(page.getByTestId('run-context-search-input')).toHaveValue('')
})

test('wrapped visit labels stay inside their own rows in split and stacked layouts', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-wrapped-visits-${Date.now()}`
  const run = buildSmokeRun(projectPath, { run_id: `run-wrapped-visits-${Date.now()}`, flow_name: 'WrapFlow' })
  const empty = buildSmokeRun(projectPath, {
    run_id: `run-no-visits-${Date.now()}`,
    flow_name: 'EmptyFlow',
    started_at: '2026-03-03T11:00:00Z',
    ended_at: '2026-03-03T11:01:00Z',
  })
  const labels: Record<string, string> = {
    start: 'Start',
    prepare: 'Prepare',
    draft: 'Draft the synthetic deliverable so that every section named by the long checklist is covered in full',
    review: 'Review the synthetic deliverable against each acceptance criterion before it moves on',
    fan_out: 'Fan out',
    check_wide: 'Check the synthetic deliverable in an independent branch with a long label of its own',
    check_a: 'Check A',
    check_b: 'Check B',
    summarize: 'Summarize',
    publish: 'Publish',
    notify: 'Notify',
    done: 'Done',
  }
  // Five drafts and reviews, each review but the last sending the draft back; a fan-out
  // whose three branches nest under it; a completed exit the list leaves out: 19 visits.
  const stages = ['start', 'prepare', ...Array.from({ length: 5 }, () => ['draft', 'review']).flat(), 'fan_out', 'summarize', 'publish', 'notify', 'done']
  const branches = ['check_wide', 'check_a', 'check_b']
  let sequence = 0
  const entry = (rawType: string, node: string, stageIndex: number, payload: Record<string, unknown>) => {
    sequence += 1
    return buildSmokeJournalEntry(sequence, {
      kind: rawType.startsWith('Stage') ? 'stage' : 'parallel',
      raw_type: rawType,
      summary: `${rawType} ${node}`,
      node_id: node,
      stage_index: stageIndex,
      emitted_at: new Date(Date.UTC(2026, 2, 3, 12) + sequence * 7_000).toISOString(),
      payload: { node_id: node, ...payload },
    })
  }
  const journal = stages.flatMap((node, index) => [
    entry('StageStarted', node, index, { index }),
    ...(node === 'fan_out'
      ? branches.flatMap((branch, branchIndex) => [
        entry('ParallelBranchStarted', node, index, { branch, index: branchIndex }),
        entry('ParallelBranchCompleted', node, index, { branch, index: branchIndex, success: true }),
      ])
      : []),
    entry('StageCompleted', node, index, { index, outcome: 'completed', decision: 'done' }),
  ]).reverse()

  await stubRunSummary(page, run, [run, empty])
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/journal**`, {
    pipeline_id: run.run_id, entries: journal, oldest_sequence: 1, newest_sequence: sequence, has_older: false,
  })
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/graph-preview**`, {
    status: 'ok',
    flow: {
      nodes: Object.fromEntries(Object.entries(labels).map(([id, label]) => [
        id, { label, kind: id === 'start' ? 'start' : id === 'done' ? 'exit' : 'agent_task' },
      ])),
    },
    graph: { nodes: [], edges: [] },
    diagnostics: [],
    errors: [],
  })
  await stubJson(page, `**/attractor/pipelines/${empty.run_id}`, {
    pipeline_id: empty.run_id, ...empty, completed_nodes: [], progress: { current_node: null, completed_count: 0 },
  })
  await stubJson(page, `**/attractor/pipelines/${empty.run_id}/journal**`, {
    pipeline_id: empty.run_id, entries: [], oldest_sequence: null, newest_sequence: null, has_older: false,
  })

  await page.setViewportSize({ width: 1440, height: 700 })
  await openRunsForSmokeTest(page, projectPath)
  const list = page.getByTestId('run-visit-list')
  const rows = page.getByTestId('run-visit-row')
  const lastRow = rows.last()
  // Whether a row lies within the list's visible scrollport.
  const inScrollport = (row: typeof lastRow) => row.evaluate((element) => {
    const port = element.closest('[data-testid="run-visit-list"]')!.getBoundingClientRect()
    const box = element.getBoundingClientRect()
    return box.top >= port.top - 1 && box.bottom <= port.bottom + 1
  })

  const checkRail = async (layout: 'split' | 'stacked') => {
    await expect(page.getByTestId('run-visits-panel')).toHaveAttribute('data-responsive-layout', layout)
    await expect(rows).toHaveCount(19)
    const rail = await list.evaluate((element) => {
      const box = (node: Element) => {
        const { top, bottom, left, right, height } = node.getBoundingClientRect()
        return { top, bottom, left, right, height }
      }
      return {
        height: element.getBoundingClientRect().height,
        scrollHeight: element.scrollHeight,
        clientHeight: element.clientHeight,
        items: [...element.querySelectorAll('[data-testid^="run-visit-item-"]')].map(box),
        heading: { text: element.children[2].textContent, ...box(element.children[2]) },
        rows: [...element.querySelectorAll('[data-testid="run-visit-row"]')].map((row) => ({
          name: row.children[1].querySelector('span')!.textContent,
          indent: parseFloat(getComputedStyle(row).paddingLeft),
          loopedBack: row.querySelector('[data-testid="run-visit-row-next-note"]') !== null,
          row: box(row),
          // The label column holds the label and any looped-back note.
          label: box(row.children[1]),
          duration: box(row.children[2]),
        })),
      }
    })
    const tolerance = 1
    expect(rail.scrollHeight).toBeGreaterThan(rail.clientHeight)
    if (layout === 'stacked') {
      expect(rail.height).toBe(288)
    }
    const lineHeight = Math.min(...rail.rows.map(({ label }) => label.height))
    expect(Math.max(...rail.rows.map(({ label }) => label.height))).toBeGreaterThanOrEqual(3 * lineHeight)
    expect(rail.rows.filter(({ indent }) => indent === 24).map(({ name }) => name)).toEqual([labels.check_wide, 'Check A', 'Check B'])
    expect(rail.rows.filter(({ loopedBack }) => loopedBack)).toHaveLength(4)

    // Every label column and duration lies inside its own button, and buttons do not overlap.
    type Box = (typeof rail.rows)[number]['row']
    const outside = (inner: Box, outer: Box) => inner.top < outer.top - tolerance || inner.bottom > outer.bottom + tolerance
      || inner.left < outer.left - tolerance || inner.right > outer.right + tolerance
    const spills = rail.rows.flatMap(({ name, row, label, duration }, index) => [
      ...(outside(label, row) ? [`label of row ${index} (${name})`] : []),
      ...(outside(duration, row) ? [`duration of row ${index} (${name})`] : []),
      ...(index > 0 && row.top < rail.rows[index - 1].row.bottom - tolerance ? [`row ${index} overlaps row ${index - 1}`] : []),
    ])
    expect(spills).toEqual([])

    // Natural sizes: Result/Context rows, single-line visits, the heading between them.
    expect(rail.items.map(({ height }) => Math.round(height))).toEqual([34, 34])
    const singleLine = rail.rows.filter(({ loopedBack, label }) => !loopedBack && label.height <= lineHeight + tolerance)
    expect(singleLine.map(({ name }) => name)).toEqual(['Start', 'Prepare', 'Fan out', 'Check A', 'Check B', 'Summarize', 'Publish', 'Notify'])
    expect(singleLine.map(({ row }) => Math.round(row.height))).toEqual(singleLine.map(() => 32))
    expect(rail.heading.text).toBe('Steps19 visits')
    expect(rail.heading.top).toBeGreaterThanOrEqual(rail.items[1].bottom - tolerance)
    expect(rail.rows[0].row.top).toBeGreaterThanOrEqual(rail.heading.bottom - tolerance)

    // Durations stay centred in ordinary rows and level with the label in looped-back rows.
    for (const { name, row, label, duration, loopedBack } of rail.rows) {
      const offset = loopedBack
        ? duration.top - label.top
        : (duration.top + duration.bottom) / 2 - (row.top + row.bottom) / 2
      expect(Math.abs(offset), `duration alignment of ${name}`).toBeLessThanOrEqual(tolerance)
    }

    // The final visit can be scrolled into view, and keyboard navigation reaches it.
    await list.evaluate((element) => { element.scrollTop = 0 })
    expect(await inScrollport(lastRow)).toBe(false)
    await lastRow.scrollIntoViewIfNeeded()
    expect(await inScrollport(lastRow)).toBe(true)
    await list.evaluate((element) => { element.scrollTop = 0 })
    await page.getByTestId('run-visit-item-status').click()
    await expect(page.getByTestId('run-visit-item-status')).toHaveAttribute('aria-selected', 'true')
    for (let step = 0; step < 20; step += 1) {
      await page.keyboard.press('ArrowDown')
    }
    await expect(lastRow).toHaveAttribute('aria-selected', 'true')
    await expect(lastRow).toBeFocused()
    expect(await inScrollport(lastRow)).toBe(true)
    await expect(lastRow).toBeInViewport()
  }

  await checkRail('split')
  await page.setViewportSize({ width: 390, height: 700 })
  await checkRail('stacked')

  // With no visits, the heading and the empty note stay readable.
  await page.setViewportSize({ width: 1440, height: 700 })
  await page.getByTestId('run-history-row').nth(1).click()
  await expect(page.getByTestId('run-visits-empty')).toBeInViewport({ ratio: 1 })
  await expect(list.getByText('0 visits')).toBeInViewport({ ratio: 1 })
})

test('a step opened from the status shows in Steps, and a running step keeps its newest output in view', async ({ page }) => {
  const projectPath = `/tmp/ui-smoke-project-runs-follow-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-follow-${Date.now()}`,
    flow_name: 'FollowFlow',
    status: 'running',
    outcome: null,
    ended_at: null,
    current_node: 'work',
  })
  // Twelve drafts and reviews, then the step still working: more rows than the list shows.
  const stages = ['start', ...Array.from({ length: 12 }, () => ['draft', 'review']).flat(), 'work']
  const workIndex = stages.length - 1
  let sequence = 0
  const entry = (rawType: string, node: string, index: number, payload: Record<string, unknown> = {}) => {
    sequence += 1
    return buildSmokeJournalEntry(sequence, {
      kind: 'stage', raw_type: rawType, summary: `${rawType} ${node}`, node_id: node, stage_index: index,
      emitted_at: new Date(Date.UTC(2026, 2, 3, 12) + sequence * 7_000).toISOString(),
      payload: { node_id: node, index, ...payload },
    })
  }
  const journal = stages.flatMap((node, index) => [
    entry('StageStarted', node, index),
    ...(index === workIndex ? [] : [entry('StageCompleted', node, index, { outcome: 'completed', decision: 'done' })]),
  ]).reverse()
  await installMockEventSource(page)
  await stubRunSummary(page, run)
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/journal**`, {
    pipeline_id: run.run_id, entries: journal, oldest_sequence: 1, newest_sequence: sequence, has_older: false,
  })
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/graph-preview**`, {
    status: 'ok',
    flow: { nodes: Object.fromEntries(['start', 'draft', 'review', 'work'].map((id) => [id, { label: id[0].toUpperCase() + id.slice(1), kind: id === 'start' ? 'start' : 'agent_task' }])) },
    graph: { nodes: [], edges: [] },
    diagnostics: [],
    errors: [],
  })
  await page.setViewportSize({ width: 1440, height: 700 })
  await openRunsForSmokeTest(page, projectPath)

  // The status's link to the running step selects its row, which the list scrolls into view.
  const list = page.getByTestId('run-visit-list')
  const workRow = page.locator('[data-testid="run-visit-row"][data-node-id="work"]')
  await expect(page.getByTestId('run-visit-row')).toHaveCount(stages.length)
  await page.getByTestId('run-status-running').getByRole('button', { name: 'Work' }).click()
  await expect(workRow).toHaveAttribute('aria-selected', 'true')
  const inList = () => workRow.evaluate((row) => {
    const port = row.closest('[data-testid="run-visit-list"]')!.getBoundingClientRect()
    const box = row.getBoundingClientRect()
    return box.top >= port.top - 1 && box.bottom <= port.bottom + 1
  })
  await expect.poll(inList).toBe(true)
  expect(await list.evaluate((element) => element.scrollTop)).toBeGreaterThan(0)

  // Its work arrives as it runs.
  const say = (from: number, count: number) => page.evaluate(({ runId, node, index, from, count }) => {
    for (let order = from; order < from + count; order += 1) {
      window.dispatchEvent(new CustomEvent('spark:run-segment-upsert', {
        detail: {
          runId,
          segment: {
            id: `work-${order}`, turn_id: 'response', order, kind: 'assistant_message', role: 'assistant', status: 'complete',
            timestamp: '2026-03-03T12:10:00Z', updated_at: '2026-03-03T12:10:00Z', content: `Progress note ${order}.`,
            source_run_id: runId, node_id: node, stage_index: index, attempt: 0,
          },
        },
      }))
    }
  }, { runId: run.run_id, node: 'work', index: workIndex, from, count })
  const details = page.getByTestId('run-visit-details')
  const below = () => details.evaluate((element) => element.scrollHeight - element.scrollTop - element.clientHeight)
  // Scrolls as a reader does: the page hears of it before more work arrives.
  const scrollTo = (top: number | 'end') => details.evaluate((element, to) => new Promise((resolve) => {
    element.addEventListener('scroll', resolve, { once: true })
    element.scrollTop = to === 'end' ? element.scrollHeight : to
  }), top)
  // Opened before it said anything, the step shows all there is, so its output is followed as it comes.
  await say(1, 30)
  await expect(page.getByText('Progress note 30.')).toBeInViewport()
  await expect.poll(below).toBeLessThanOrEqual(1)

  // Scrolled back up to read, it stays where it was put.
  await scrollTo(200)
  await say(31, 10)
  await expect(page.getByText('Progress note 40.')).toBeAttached()
  expect(await details.evaluate((element) => element.scrollTop)).toBe(200)
  await expect(page.getByText('Progress note 40.')).not.toBeInViewport()

  // Read to the end again, it follows again.
  await scrollTo('end')
  await say(41, 10)
  await expect(page.getByText('Progress note 50.')).toBeInViewport()
  await expect.poll(below).toBeLessThanOrEqual(1)

  // Another step opens at its top, not where the last one was read.
  await page.locator('[data-testid="run-visit-row"][data-node-id="review"]').last().click()
  await expect(page.getByTestId('run-visit-view-title')).toHaveText('Review')
  expect(await details.evaluate((element) => element.scrollTop)).toBe(0)
})

/** A running Work step on a run, open, with these transcript segments streamed into it. */
async function openSubagentRun(page: Page, name: string, width: number | null, segments: Record<string, unknown>[]) {
  const projectPath = `/tmp/ui-smoke-project-runs-${name}-${Date.now()}`
  const run = buildSmokeRun(projectPath, {
    run_id: `run-${name}-${Date.now()}`,
    flow_name: 'MobileSubagentFlow',
    status: 'running',
    outcome: null,
    ended_at: null,
    current_node: 'work',
  })
  await installMockEventSource(page)
  await stubRunSummary(page, run)
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/journal**`, {
    pipeline_id: run.run_id,
    entries: [
      buildSmokeJournalEntry(1, {
        kind: 'stage',
        raw_type: 'StageStarted',
        summary: 'StageStarted work',
        node_id: 'work',
        stage_index: 1,
        emitted_at: '2026-03-03T12:00:00Z',
        payload: { node_id: 'work', index: 1 },
      }),
    ],
    oldest_sequence: 1,
    newest_sequence: 1,
    has_older: false,
  })
  await stubJson(page, `**/attractor/pipelines/${run.run_id}/graph-preview**`, {
    status: 'ok',
    flow: {
      nodes: {
        start: { label: 'Start', kind: 'start' },
        work: { label: 'Work', kind: 'agent_task' },
      },
    },
    graph: {
      nodes: [
        { id: 'start', label: 'Start', kind: 'start' },
        { id: 'work', label: 'Work', kind: 'agent_task' },
      ],
      edges: [{ from: 'start', to: 'work', source: 'start', target: 'work' }],
    },
    diagnostics: [],
    errors: [],
  })
  if (width) await page.setViewportSize({ width, height: 750 })
  await openRunsForSmokeTest(page, projectPath)
  await page.locator('[data-testid="run-visit-row"][data-node-id="work"]').click()
  await page.evaluate(({ runId, segments }) => {
    for (const segment of segments) {
      window.dispatchEvent(new CustomEvent('spark:run-segment-upsert', {
        detail: { runId, segment: { turn_id: 'response', timestamp: '2026-03-03T12:00:05Z', updated_at: '2026-03-03T12:00:05Z', content: '', source_run_id: runId, node_id: 'work', stage_index: 1, attempt: 0, ...segment } },
      }))
    }
  }, { runId: run.run_id, segments })
  return run.run_id
}

const subagentRunCall = (id: string, order: number, status: string, title: string) => ({
  id: `seg-${id}`, order, kind: 'tool_call', role: 'system', status,
  tool_call: { id, kind: 'subagent', status, title, subagent_type: 'Explore', prompt: `Brief for ${title}.`, file_paths: [], output: status === 'running' ? null : 'Done.' },
})
const runNote = (order: number, parent?: string) => ({
  id: `seg-note-${order}`, order, kind: 'assistant_message', role: 'assistant', status: 'complete',
  content: `Long work note ${order} `.repeat(8), ...(parent ? { parent_call_id: parent } : {}),
})
const range = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, index) => from + index)

test('mobile run visit keeps the subagent thread bar pinned when Graph is open and scrolled to the bottom', async ({ page }) => {
  // A subagent call plus enough transcript content to require scrolling.
  await openSubagentRun(page, 'mobile-subagent', 390, [
    subagentRunCall('sub-alpha', 1, 'running', 'Audit config loader'),
    ...range(2, 20).map((order) => runNote(order)),
  ])

  const bar = page.getByTestId('run-subagent-bar')
  await expect(bar).toBeVisible()
  // Turn on Graph and scroll the view, which is what scrolls on a phone, all the way to the bottom.
  await page.getByTestId('run-graph-toggle').click()
  const scrolled = await page.getByTestId('runs-view').evaluate((scroller) => {
    scroller.scrollTop = scroller.scrollHeight
    return scroller.scrollTop
  })
  expect(scrolled).toBeGreaterThan(0)
  // Main and the subagent tab must still sit inside the viewport and be clickable.
  await expect(bar).toBeInViewport()
  await expect(bar.getByTestId('run-subagent-tab-main')).toBeInViewport()
  await expect(bar.getByTestId('run-subagent-tab-sub-alpha')).toBeInViewport()
  await bar.getByTestId('run-subagent-tab-sub-alpha').click()
  await expect(page.getByTestId('run-subagent-view')).toBeVisible()
})

test('mobile run visit puts the page back where Main was read after a look at subagents, each opening at its top', async ({ page }) => {
  await openSubagentRun(page, 'mobile-subagent-scroll', 390, [
    ...range(1, 15).map((order) => runNote(order)),
    subagentRunCall('sub-alpha', 16, 'completed', 'Audit config loader'),
    subagentRunCall('sub-beta', 17, 'running', 'Trace the cache'),
    ...range(18, 40).map((order) => runNote(order, 'sub-beta')),
    ...range(41, 50).map((order) => runNote(order)),
  ])
  // The page scrolls here, not the view: whichever element around the threads does.
  const pageScroll = (to?: number) => page.evaluate((to) => {
    let scroller: Element | null = document.querySelector('[data-testid="run-subagent-bar"]')
    while (scroller && !(/auto|scroll/.test(getComputedStyle(scroller).overflowY) && scroller.scrollHeight > scroller.clientHeight)) scroller = scroller.parentElement
    const outer = scroller ?? document.scrollingElement!
    if (to !== undefined) outer.scrollTop = to
    return outer.scrollTop
  }, to)

  const anchor = page.getByTestId('run-subagent-open-sub-alpha')
  await anchor.scrollIntoViewIfNeeded()
  const read = await pageScroll()
  expect(read).toBeGreaterThan(200)
  await anchor.click()
  await expect(page.getByTestId('run-subagent-view-prompt')).toBeInViewport()

  // Read far down one subagent; the next opens at its own top. A phone's bar names only the open one.
  await page.getByRole('button', { name: 'Next subagent' }).click()
  await expect(page.getByTestId('run-subagent-view')).toContainText('Long work note 40')
  await pageScroll(1e6)
  await expect(page.getByTestId('run-subagent-view-prompt')).not.toBeInViewport()
  await page.getByRole('button', { name: 'Previous subagent' }).click()
  await expect(page.getByTestId('run-subagent-view-prompt')).toContainText('Brief for Audit config loader.')
  await expect(page.getByTestId('run-subagent-view-prompt')).toBeInViewport()

  // Main returns where it was read.
  await page.getByTestId('run-subagent-bar').getByTestId('run-subagent-tab-main').click()
  await expect(page.getByTestId('run-subagent-view')).toHaveCount(0)
  await expect.poll(() => pageScroll().then((top) => Math.abs(top - read))).toBeLessThanOrEqual(2)
  await expect(anchor).toBeInViewport()

  // Main untouched at its top stays there, however far down a subagent was read.
  await pageScroll(0)
  await page.getByTestId('run-subagent-bar').getByTestId('run-subagent-tab-sub-beta').click()
  await expect(page.getByTestId('run-subagent-view')).toContainText('Long work note 40')
  expect(await pageScroll(650)).toBeGreaterThan(600)
  await page.getByTestId('run-subagent-bar').getByTestId('run-subagent-tab-main').click()
  await expect(page.getByTestId('run-subagent-view')).toHaveCount(0)
  await expect.poll(() => pageScroll()).toBe(0)
})

test('on a phone layout a subagent Split that narrows past Main and closes there puts the page back where Main was read', async ({ page }) => {
  await openSubagentRun(page, 'subagent-split-stacked', 900, [
    ...range(1, 15).map((order) => runNote(order)),
    subagentRunCall('sub-alpha', 16, 'completed', 'Audit config loader'),
    ...range(17, 60).map((order) => runNote(order)),
  ])
  await expect(page.getByTestId('run-visits-panel')).toHaveAttribute('data-responsive-layout', 'stacked')
  const main = page.getByTestId('run-main-thread')
  const view = page.getByTestId('runs-view')
  await page.getByRole('button', { name: 'Split view: Audit config loader, subagent 1', exact: true }).click()
  await expect(page.getByTestId('run-subagent-view')).toHaveAttribute('data-split', 'true')
  await expect(main).toBeVisible()
  // Read on down the page, past the anchor, beside the subagent.
  const read = await view.evaluate((scroller) => { scroller.scrollTop += 600; return scroller.scrollTop })
  // The note being read: the first in Main's view below the bar.
  const reading = await main.evaluate((root) => [...root.querySelectorAll('li')]
    .find((li) => li.textContent?.includes('Long work note') && li.getBoundingClientRect().top > 120)?.textContent?.match(/Long work note \d+/)?.[0])
  expect(reading).toBeTruthy()
  const note = main.locator('li').filter({ hasText: new RegExp(`${reading} `) }).first()
  await expect(note).toBeInViewport()

  await page.setViewportSize({ width: 720, height: 750 })
  await expect(main).toBeHidden()
  await page.getByTestId('run-subagent-close').click()
  await expect(main).toBeVisible()
  await expect.poll(() => view.evaluate((scroller) => scroller.scrollTop)).toBe(read)
  await expect(note).toBeInViewport()
})

test('a desktop subagent Split that collapses into the phone layout and closes there brings back what Main was read at', async ({ page }) => {
  await openSubagentRun(page, 'subagent-split-phone', 1800, [
    ...range(1, 15).map((order) => runNote(order)),
    subagentRunCall('sub-alpha', 16, 'completed', 'Audit config loader'),
    ...range(17, 60).map((order) => runNote(order)),
  ])
  const main = page.getByTestId('run-main-thread')
  await page.getByRole('button', { name: 'Split view: Audit config loader, subagent 1', exact: true }).click()
  await expect(page.getByTestId('run-subagent-view')).toHaveAttribute('data-split', 'true')
  // Read on, past the anchor, in the details beside the steps.
  await page.getByTestId('run-visit-details').evaluate((details) => new Promise((resolve) => {
    details.addEventListener('scroll', resolve, { once: true })
    details.scrollTop += 900
  }))
  const reading = await main.evaluate((root) => [...root.querySelectorAll('li')]
    .find((li) => li.textContent?.includes('Long work note') && li.getBoundingClientRect().top > 120)?.textContent?.match(/Long work note \d+/)?.[0])
  expect(reading).toBeTruthy()
  const note = main.locator('li').filter({ hasText: new RegExp(`${reading} `) }).first()
  await expect(note).toBeInViewport()

  // On a phone the page scrolls, not the details; Main hides behind the subagent, then closes back.
  await page.setViewportSize({ width: 720, height: 750 })
  await expect(page.getByTestId('run-visits-panel')).toHaveAttribute('data-responsive-layout', 'stacked')
  await expect(main).toBeHidden()
  await page.getByTestId('run-subagent-close').click()
  await expect(main).toBeVisible()
  await expect(note).toBeInViewport()

  // Crossing the breakpoint more than once must not let an older mobile scroll overwrite the latest desktop reading position.
  await page.setViewportSize({ width: 900, height: 750 })
  await expect(page.getByTestId('run-visits-panel')).toHaveAttribute('data-responsive-layout', 'stacked')
  await page.getByTestId('runs-view').evaluate((view) => new Promise((resolve) => {
    const from = view.scrollTop
    view.addEventListener('scroll', resolve, { once: true })
    view.scrollTop = from === 1500 ? 1200 : 1500
    if (view.scrollTop === from) resolve(null)
  }))
  await page.setViewportSize({ width: 1800, height: 750 })
  await expect(page.getByTestId('run-visits-panel')).toHaveAttribute('data-responsive-layout', 'split')
  await page.getByRole('button', { name: 'Split view: Audit config loader, subagent 1', exact: true }).click()
  await expect(page.getByTestId('run-subagent-view')).toHaveAttribute('data-split', 'true')
  await page.getByTestId('run-visit-details').evaluate((details) => new Promise((resolve) => {
    const from = details.scrollTop
    details.addEventListener('scroll', resolve, { once: true })
    details.scrollTop = 3600
    if (details.scrollTop === from) resolve(null)
  }))
  const laterReading = await main.evaluate((root) => {
    const barBottom = document.querySelector('[data-testid="run-subagent-bar"]')?.getBoundingClientRect().bottom ?? 0
    const detailsTop = root.closest('[data-testid="run-visit-details"]')?.getBoundingClientRect().top ?? 0
    const below = Math.max(barBottom, detailsTop, 120) + 10
    return [...root.querySelectorAll('li')]
      .find((li) => li.textContent?.includes('Long work note') && li.getBoundingClientRect().top > below)?.textContent?.match(/Long work note \d+/)?.[0]
  })
  expect(laterReading).toBeTruthy()
  const laterNote = main.locator('li').filter({ hasText: new RegExp(`${laterReading} `) }).first()
  await expect(laterNote).toBeInViewport()
  await page.setViewportSize({ width: 720, height: 750 })
  await expect(main).toBeHidden()
  await page.getByTestId('run-subagent-close').click()
  await expect(main).toBeVisible()
  await expect(laterNote).toBeInViewport()
})

test('a running step with a subagent follows its newest output across the phone breakpoint, and stays put once scrolled up', async ({ page }) => {
  const runId = await openSubagentRun(page, 'subagent-follow-phone', 1800, [
    subagentRunCall('sub-alpha', 1, 'completed', 'Audit config loader'),
    ...range(2, 40).map((order) => runNote(order)),
  ])
  const say = (order: number) => page.evaluate(({ runId, segment }) => {
    window.dispatchEvent(new CustomEvent('spark:run-segment-upsert', {
      detail: { runId, segment: { turn_id: 'response', timestamp: '2026-03-03T12:00:05Z', updated_at: '2026-03-03T12:00:05Z', source_run_id: runId, node_id: 'work', stage_index: 1, attempt: 0, ...segment } },
    }))
  }, { runId, segment: runNote(order) })
  await expect(page.getByTestId('run-visit-view')).toContainText('Long work note 40')
  await page.setViewportSize({ width: 720, height: 750 })
  await expect(page.getByTestId('run-visits-panel')).toHaveAttribute('data-responsive-layout', 'stacked')
  const view = page.getByTestId('runs-view')
  // How far the end of the step's work is below the bottom of the page, which scrolls on a phone.
  const below = () => page.getByTestId('run-visit-view').evaluate((article) => (
    article.getBoundingClientRect().bottom - article.closest('[data-testid="runs-view"]')!.getBoundingClientRect().bottom
  ))
  // Scrolls as a reader does: the page hears of it before more work arrives.
  const scrollBy = (delta: number) => view.evaluate((scroller, delta) => new Promise((resolve) => {
    const from = scroller.scrollTop
    scroller.addEventListener('scroll', resolve, { once: true })
    scroller.scrollTop += delta
    if (scroller.scrollTop === from) resolve(null)
  }), delta)

  // Read to the end of the work in the page, it follows what arrives.
  await scrollBy(await below())
  expect(Math.abs(await below())).toBeLessThanOrEqual(1)
  await say(41)
  await expect(page.getByText('Long work note 41', { exact: false })).toBeInViewport()
  await expect.poll(async () => Math.abs(await below())).toBeLessThanOrEqual(1)

  // Scrolled back up to read, it stays where it was put.
  await scrollBy(-400)
  const top = await view.evaluate((scroller) => scroller.scrollTop)
  await say(42)
  await expect(page.getByText('Long work note 42', { exact: false })).toBeAttached()
  expect(await view.evaluate((scroller) => scroller.scrollTop)).toBe(top)
})

test('Escape from the runs sidebar, run header, or steps rail closes an open subagent before it leaves the step', async ({ page }) => {
  await openSubagentRun(page, 'subagent-escape', null, [
    subagentRunCall('sub-alpha', 1, 'running', 'Audit config loader'),
    runNote(2),
  ])
  const row = page.locator('[data-testid="run-visit-row"][data-node-id="work"]')
  const sidebarRow = page.getByTestId('run-history-row').first()
  const view = page.getByTestId('run-subagent-view')
  for (const control of [sidebarRow, page.getByTestId('run-summary-cancel-button'), row]) {
    await row.click()
    await expect(row).toHaveAttribute('data-node-selected', 'true')
    await page.getByTestId('run-subagent-bar').getByTestId('run-subagent-tab-sub-alpha').click()
    await expect(view).toBeVisible()
    await control.focus()
    await page.keyboard.press('Escape')
    await expect(view).toHaveCount(0)
    await expect(row).toHaveAttribute('data-node-selected', 'true')
    await page.keyboard.press('Escape')
    await expect(row).not.toHaveAttribute('data-node-selected', 'true')
  }
  // Escape from outside the view, such as the activity bar, leaves the step open.
  await row.click()
  await expect(row).toHaveAttribute('data-node-selected', 'true')
  await page.getByTestId('activity-runs').focus()
  await page.keyboard.press('Escape')
  await expect(row).toHaveAttribute('data-node-selected', 'true')
})

test('stepping through subagents keeps focus on Next, and Main keeps its place when a Split narrows past it', async ({ page }) => {
  await openSubagentRun(page, 'subagent-split-narrow', 1800, [
    ...range(1, 15).map((order) => runNote(order)),
    subagentRunCall('sub-alpha', 16, 'completed', 'Audit config loader'),
    subagentRunCall('sub-beta', 17, 'completed', 'Trace the cache'),
    subagentRunCall('sub-gamma', 18, 'completed', 'Check the index'),
    ...range(19, 60).map((order) => runNote(order)),
  ])
  const main = page.getByTestId('run-main-thread')
  // Whichever element inside Main scrolls it.
  const mainScroll = (to?: number) => main.evaluate((root, to) => {
    const scroller = [root, ...root.querySelectorAll('*')].find((element) => (
      /auto|scroll/.test(getComputedStyle(element).overflowY) && element.scrollHeight > element.clientHeight
    ))
    if (!scroller) throw new Error('nothing scrolls in Main')
    if (to !== undefined) scroller.scrollTop = to
    return scroller.scrollTop
  }, to)

  await page.getByRole('button', { name: 'Split view: Audit config loader, subagent 1', exact: true }).click()
  await expect(page.getByTestId('run-subagent-view')).toHaveAttribute('data-split', 'true')
  await expect(main).toBeVisible()
  expect(await mainScroll(300)).toBe(300)

  const next = page.getByRole('button', { name: 'Next subagent' })
  await next.click()
  await expect(page.getByTestId('run-subagent-position')).toHaveText('2 of 3')
  await expect(next).toBeFocused()

  // Too narrow to split, the subagent shows alone; widened again, Main is where it was read.
  await page.setViewportSize({ width: 1100, height: 750 })
  await expect(main).toBeHidden()
  await page.setViewportSize({ width: 1800, height: 750 })
  await expect(main).toBeVisible()
  await expect.poll(() => mainScroll()).toBe(300)

  // Closed while too narrow, too.
  await page.setViewportSize({ width: 1100, height: 750 })
  await expect(main).toBeHidden()
  await page.getByTestId('run-subagent-close').click()
  await expect(main).toBeVisible()
  await expect.poll(() => mainScroll()).toBe(300)

  // Across the phone layout's breakpoint the Split stays open, and Main comes back where it was read.
  await page.setViewportSize({ width: 1800, height: 750 })
  await page.getByRole('button', { name: 'Split view: Trace the cache, subagent 2', exact: true }).click()
  await expect(page.getByTestId('run-subagent-view')).toHaveAttribute('data-split', 'true')
  // Clicking the anchor brought it into view, so Main is read further down now.
  const read = await mainScroll()
  expect(read).toBeGreaterThan(300)
  await page.setViewportSize({ width: 900, height: 750 })
  await expect(page.getByTestId('run-visits-panel')).toHaveAttribute('data-responsive-layout', 'stacked')
  await expect(page.getByTestId('run-subagent-view')).toContainText('Brief for Trace the cache.')
  await page.setViewportSize({ width: 1800, height: 750 })
  await expect(page.getByTestId('run-visits-panel')).toHaveAttribute('data-responsive-layout', 'split')
  await expect(page.getByTestId('run-subagent-view')).toHaveAttribute('data-split', 'true')
  await expect(main).toBeVisible()
  await expect.poll(() => mainScroll()).toBe(read)
})
