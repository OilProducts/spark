import { RunVisitsCard } from '../components/RunVisitsCard'
import { RunGraphCard } from '../components/RunGraphCard'
import { runDayLabel } from '../model/runOverviewModel'
import { selectSelectedRunId, selectSelectedRunSession } from '@/state/runsSessionSelectors'
import { HistoryRoutingController, RunsSessionController, WorkspaceLiveEventsController } from '@/app/AppSessionControllers'
import { RunsPanel } from '@/features/runs/RunsPanel'
import { openRun } from '@/features/missions/MissionTranscript'
import { RunStream } from '@/features/runs/RunStream'
import {
  flattenRunJournalSegments,
  useRunJournalStore,
} from '@/features/runs/state/runJournalStore'
import { useStore } from '@/store'
import { saveFlowContent } from '@/lib/flowPersistence'
import { conversationPage } from '@/test/conversationWire'
import { DialogProvider } from '@/components/app/dialog-controller'
import { act, render, screen, waitFor, within, fireEvent } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('../components/RunVisitsCard', { spy: true })
vi.mock('../components/RunGraphCard', { spy: true })
vi.mock('../model/runOverviewModel', { spy: true })

const jsonResponse = (payload: unknown) =>
  new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  })

const resolveRequestUrl = (input: RequestInfo | URL): string => {
  if (typeof input === 'string') return input
  if (input instanceof URL) return input.toString()
  return input.url
}

const resetRunsState = () => {
  useRunJournalStore.setState({ byRunId: {} })
  {
useStore.setState({viewMode: 'runs',
clientRunPresentation: {},
activeProjectPath: null,
executionFlow: null,
executionContinuation: null,
workingDir: '',
model: '',
projectRegistry: {},
projectSessionsByPath: {},
homeConversationCache: { conversationsById: {}, summariesByProjectPath: {} },
runsListSession: {
      selectedRunId: null,
      projectFilter: null,
      status: 'idle',
      error: null,
      runs: [],
    },
runDetailSessionsByRunId: {}});
useStore.getState().setRunsSelectedRunId(null);
}
}

const renderRunsWorkspace = () =>
  render(
    <DialogProvider>
      <WorkspaceLiveEventsController />
      <RunsSessionController />
      <RunStream />
      <RunsPanel />
    </DialogProvider>,
  )

const makeRun = (overrides: Partial<Record<string, unknown>> = {}) => ({
  run_id: String(overrides.run_id ?? 'run-1'),
  flow_name: String(overrides.flow_name ?? 'review.dot'),
  status: String(overrides.status ?? 'completed'),
  outcome: (overrides.outcome as 'success' | 'failure' | null | undefined) ?? 'success',
  outcome_reason_code: (overrides.outcome_reason_code as string | null | undefined) ?? null,
  outcome_reason_message: (overrides.outcome_reason_message as string | null | undefined) ?? null,
  working_directory: String(overrides.working_directory ?? '/tmp/workdir'),
  project_path: String(overrides.project_path ?? '/tmp/project-one'),
  git_branch: overrides.git_branch === undefined ? 'main' : (overrides.git_branch as string | null),
  git_commit: overrides.git_commit === undefined ? 'abcdef0' : (overrides.git_commit as string | null),
  spec_id: (overrides.spec_id as string | null | undefined) ?? null,
  plan_id: (overrides.plan_id as string | null | undefined) ?? null,
  model: String(overrides.model ?? 'gpt-5.3-codex-spark'),
  started_at: String(overrides.started_at ?? '2026-03-22T00:00:00Z'),
  ended_at: (overrides.ended_at as string | null | undefined) ?? '2026-03-22T00:05:00Z',
  last_error: (overrides.last_error as string | null | undefined) ?? null,
  token_usage: (overrides.token_usage as number | null | undefined) ?? 1234,
  token_usage_breakdown: (overrides.token_usage_breakdown as Record<string, unknown> | null | undefined) ?? null,
  estimated_model_cost: (overrides.estimated_model_cost as Record<string, unknown> | null | undefined) ?? null,
  current_node: (overrides.current_node as string | null | undefined) ?? null,
  continued_from_run_id: (overrides.continued_from_run_id as string | null | undefined) ?? null,
  continued_from_node: (overrides.continued_from_node as string | null | undefined) ?? null,
  continued_from_flow_mode: (overrides.continued_from_flow_mode as string | null | undefined) ?? null,
  continued_from_flow_name: (overrides.continued_from_flow_name as string | null | undefined) ?? null,
  parent_run_id: (overrides.parent_run_id as string | null | undefined) ?? null,
  parent_node_id: (overrides.parent_node_id as string | null | undefined) ?? null,
  root_run_id: (overrides.root_run_id as string | null | undefined) ?? null,
  child_invocation_index: (overrides.child_invocation_index as number | null | undefined) ?? null,
  execution_lock: (overrides.execution_lock as Record<string, unknown> | null | undefined) ?? null,
  launch_context: (overrides.launch_context as Record<string, unknown> | null | undefined) ?? null,
  first_launch_input: (overrides.first_launch_input as string | null | undefined) ?? null,
})

const makeJournalEntry = (
  sequence: number,
  payload: Record<string, unknown> & { type: string },
  overrides: Partial<Record<string, unknown>> = {},
) => {
  const rawType = String(payload.type)
  const defaultKind = rawType === 'log'
    ? 'log'
    : rawType === 'runtime'
      ? 'runtime'
      : rawType.startsWith('Interview')
        ? 'interview'
        : rawType.startsWith('Stage')
          ? 'stage'
          : 'other'
  return {
    id: `journal-${sequence}`,
    sequence,
    emitted_at: String(overrides.emitted_at ?? payload.emitted_at ?? '2026-03-22T00:00:00Z'),
    kind: String(overrides.kind ?? defaultKind),
    raw_type: rawType,
    severity: String(overrides.severity ?? 'info'),
    summary: String(overrides.summary ?? rawType),
    node_id: (overrides.node_id as string | null | undefined)
      ?? (payload.node_id as string | null | undefined)
      ?? (payload.stage as string | null | undefined)
      ?? null,
    stage_index: (overrides.stage_index as number | null | undefined)
      ?? (payload.index as number | null | undefined)
      ?? null,
    source_scope: (overrides.source_scope as string | null | undefined)
      ?? (payload.source_scope as string | null | undefined)
      ?? null,
    source_parent_node_id: (overrides.source_parent_node_id as string | null | undefined)
      ?? (payload.source_parent_node_id as string | null | undefined)
      ?? null,
    source_flow_name: (overrides.source_flow_name as string | null | undefined)
      ?? (payload.source_flow_name as string | null | undefined)
      ?? null,
    question_id: (overrides.question_id as string | null | undefined)
      ?? (payload.question_id as string | null | undefined)
      ?? null,
    payload,
  }
}

const makeExecutionTranscriptPage = ({
  runId,
  nodeId,
  stageIndex,
  attempt = 0,
  projectPath = '/tmp/project-one',
  prompt,
  segments = [],
  revision = 1,
}: {
  runId: string
  nodeId: string
  stageIndex: number
  attempt?: number
  projectPath?: string
  prompt?: string
  segments?: Array<{ id: string; content: string; order?: number }>
  revision?: number
}) => {
  const conversationId = `exec:${runId}:${nodeId}:${stageIndex}:${attempt}`
  return {
    ...conversationPage({
      conversation_id: conversationId,
      project_path: projectPath,
      scope: 'run_node',
      revision,
      turns: [
        ...(prompt !== undefined
          ? [{ id: 'prompt', role: 'user', content: prompt, timestamp: '2026-07-08T09:59:59Z', status: 'complete', kind: 'message', position: 0 }]
          : []),
        { id: 'response', role: 'assistant', content: '', timestamp: '2026-07-08T10:00:00Z', status: 'complete', kind: 'message', position: 1 },
      ],
      segments: segments.map((segment, index) => ({
        id: segment.id,
        turn_id: 'response',
        order: segment.order ?? index + 1,
        kind: 'assistant_message',
        role: 'assistant',
        status: 'complete',
        timestamp: '2026-07-08T10:00:00Z',
        updated_at: '2026-07-08T10:00:00Z',
        content: segment.content,
      })),
    }),
    run_id: runId,
    node_id: nodeId,
    stage_index: stageIndex,
    attempt,
    project_path: projectPath,
  }
}

const makeJournalPage = (
  pipelineId: string,
  entries: ReturnType<typeof makeJournalEntry>[],
  hasOlder = false,
) => ({
  pipeline_id: pipelineId,
  entries,
  oldest_sequence: entries.at(-1)?.sequence ?? null,
  newest_sequence: entries[0]?.sequence ?? null,
  has_older: hasOlder,
})

const installControllableEventSource = () => {
  const eventSources: ControllableEventSource[] = []

  class ControllableEventSource {
    static readonly CONNECTING = 0
    static readonly OPEN = 1
    static readonly CLOSED = 2
    readonly url: string
    readyState = ControllableEventSource.OPEN
    onopen: ((event: Event) => void) | null = null
    onmessage: ((event: MessageEvent<string>) => void) | null = null
    onerror: ((event: Event) => void) | null = null

    constructor(url: string | URL) {
      this.url = String(url)
      eventSources.push(this)
    }

    emit(payload: unknown) {
      if (this.readyState === ControllableEventSource.CLOSED) {
        return
      }
      this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(payload) }))
    }

    open() {
      if (this.readyState === ControllableEventSource.CLOSED) {
        return
      }
      this.onopen?.(new Event('open'))
    }

    fail() {
      if (this.readyState === ControllableEventSource.CLOSED) {
        return
      }
      this.onerror?.(new Event('error'))
    }

    close() {
      this.readyState = ControllableEventSource.CLOSED
      this.onopen = null
      this.onmessage = null
      this.onerror = null
    }
  }

  vi.stubGlobal('EventSource', ControllableEventSource as unknown as typeof EventSource)

  return {
    eventSources,
    latestSourceMatching: (pattern: string) => (
      eventSources.filter((source) => source.url.includes(pattern)).at(-1) ?? null
    ),
    sourcesMatching: (pattern: string) => (
      eventSources.filter((source) => source.url.includes(pattern))
    ),
    CLOSED: ControllableEventSource.CLOSED,
  }
}

// The run list; the open run's header repeats its title and project.
const runList = () => within(screen.getByTestId('run-list-panel'))

// Run facts live collapsed at the end of the status item.
const openRunFacts = async () => {
  fireEvent.click(await screen.findByTestId('run-visit-item-status'))
  const facts = screen.getByTestId('run-status-facts')
  fireEvent.click(within(facts).getByText('Run facts'))
  return facts
}

describe('RunsPanel', () => {
  it('updates unrelated listed rows without rendering the selected inspector or graph', () => {
    vi.mocked(global.fetch).mockImplementation(() => new Promise<Response>(() => {}))
    const state = useStore.getState()
    const a = makeRun({ run_id: 'a', flow_name: 'a.dot' })
    const b = makeRun({ run_id: 'b', flow_name: 'b.dot' })
    state.updateRunsListSession({ status: 'ready', runs: [a, b] })
    state.setRunsSelectedRunId('b')
    state.setRunsSelectedRunId('a')
    render(<DialogProvider><RunsPanel /></DialogProvider>)
    fireEvent.keyDown(window, { key: 'g' })
    const row = (name: string) => screen.getAllByText(name)
      .map((element) => element.closest('[data-testid="run-history-row"]'))
      .find((element) => element !== null)!
    // Under the Running group the label states the word, so the row's status is its dot.
    const dotTone = (name: string) => row(name).querySelector('[data-slot="status-dot"]')?.getAttribute('data-tone')
    vi.mocked(RunVisitsCard).mockClear()
    vi.mocked(RunGraphCard).mockClear()

    act(() => state.reconcileRunRecord('b', 'live', { ...b, status: 'running' }))
    expect(row('B').closest('[data-testid="run-list-group-running"]')).not.toBeNull()
    expect(dotTone('B')).toBe('info')
    expect(RunVisitsCard).not.toHaveBeenCalled()
    expect(RunGraphCard).not.toHaveBeenCalled()

    // Updating the list snapshot for the same live upsert also stays in the sidebar.
    act(() => state.updateRunsListSession({ runs: [a, { ...b, status: 'running' }] }, 'live'))
    expect(dotTone('B')).toBe('info')
    expect(RunVisitsCard).not.toHaveBeenCalled()
    expect(RunGraphCard).not.toHaveBeenCalled()

    act(() => state.reconcileRunRecord('a', 'live', { ...a, status: 'running' }))
    expect(dotTone('A')).toBe('info')
    expect(RunVisitsCard).toHaveBeenCalled()
    expect(RunGraphCard).toHaveBeenLastCalledWith(expect.objectContaining({
      run: expect.objectContaining({ run_id: 'a', status: 'running' }),
    }), undefined)

    vi.mocked(RunVisitsCard).mockClear()
    fireEvent.click(row('B'))
    expect(row('B')).toHaveAttribute('aria-current', 'true')
    expect(RunVisitsCard).toHaveBeenCalled()
    expect(RunGraphCard).toHaveBeenLastCalledWith(expect.objectContaining({
      run: expect.objectContaining({ run_id: 'b', status: 'running' }),
    }), undefined)
    fireEvent.click(row('A'))
    expect(screen.getByTestId('run-visit-item-status')).toHaveAttribute('aria-selected', 'true')
    expect(RunGraphCard).toHaveBeenLastCalledWith(expect.objectContaining({
      run: expect.objectContaining({ run_id: 'a', status: 'running' }),
    }), undefined)
  })

  it('renders cached context and result on revisit, pending refresh, and refresh failure', async () => {
    const requests: { url: string; resolve: (response: Response) => void }[] = []
    vi.mocked(global.fetch).mockImplementation((input) => new Promise<Response>((resolve) => {
      requests.push({ url: resolveRequestUrl(input), resolve })
    }))
    const state = useStore.getState()
    state.setRunsSelectedRunId('cached')
    state.reconcileRunRecord('cached', 'list', makeRun({ run_id: 'cached', last_error: '' }))
    state.updateRunDetailSession('cached', {
      contextStatus: 'ready', contextData: { pipeline_id: 'cached', context: { 'context.cached_key': 'cached value' } },
      resultStatus: 'ready', resultData: {
        run_id: 'cached', status: 'completed', state: 'ready', source_node_id: 'answer',
        source_artifact_path: 'cached.txt', display_mode: 'raw', body_markdown: 'cached result',
        summary_enabled: false, summary_prompt: null, summary_error: null, error: null,
      },
    })
    state.setRunsSelectedRunId('other')
    render(<DialogProvider><RunsPanel /></DialogProvider>)
    act(() => state.setRunsSelectedRunId('cached'))
    expect(screen.getByTestId('run-result-body')).toHaveTextContent('cached result')

    fireEvent.click(screen.getByTestId('run-visit-item-context'))
    expect(screen.getByTestId('run-context-panel')).toHaveTextContent('cached value')
    fireEvent.click(screen.getByTestId('run-context-refresh-button'))
    expect(screen.getByTestId('run-context-panel')).toHaveTextContent('cached value')
    expect(screen.getByTestId('run-context-refresh-button')).toHaveTextContent('Refreshing')
    const request = requests.filter(({ url }) => url.endsWith('/context')).at(-1)!
    expect(request).toBeDefined()
    await act(async () => request.resolve(new Response('{}', { status: 503 })))
    expect(screen.getByTestId('run-context-error')).toBeVisible()
    expect(screen.getByTestId('run-context-panel')).toHaveTextContent('cached value')
  })

  it('takes the header and output commit from the run record, never from flow context', () => {
    vi.mocked(global.fetch).mockImplementation(() => new Promise<Response>(() => {}))
    const state = useStore.getState()
    state.setRunsSelectedRunId('git')
    state.reconcileRunRecord('git', 'list', makeRun({ run_id: 'git', last_error: '', git_commit: 'abcdef0', git_branch: 'main' }))
    state.updateRunDetailSession('git', {
      contextStatus: 'ready', contextData: { pipeline_id: 'git', context: {
        'context.workspace.commit': '1111111aaaa', 'context.workspace.branch': 'flow-branch',
        'context.integration.merge_commit': '2222222bbbb', 'context.anything.commit': '3333333cccc',
      } },
    })
    state.setRunsSelectedRunId('other')
    render(<DialogProvider><RunsPanel /></DialogProvider>)
    act(() => state.setRunsSelectedRunId('git'))
    expect(screen.getByTestId('run-header-facts')).toHaveTextContent('abcdef0')
    expect(screen.getByTestId('run-output-commit')).toHaveTextContent('abcdef0 on main')
    for (const testId of ['run-header-facts', 'run-output-commit']) {
      expect(screen.getByTestId(testId)).not.toHaveTextContent(/1111111|2222222|3333333|flow-branch/)
    }
  })

  beforeEach(() => {
    resetRunsState()
    vi.stubGlobal('fetch', vi.fn())
    class MockEventSource {
      static readonly CONNECTING = 0
      static readonly OPEN = 1
      static readonly CLOSED = 2
      readonly url: string
      readyState = MockEventSource.OPEN
      onopen: ((event: Event) => void) | null = null
      onmessage: ((event: MessageEvent<string>) => void) | null = null
      onerror: ((event: Event) => void) | null = null

      constructor(url: string | URL) {
        this.url = String(url)
      }

      close() {
        this.readyState = MockEventSource.CLOSED
      }
    }
    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
  })

  afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('keeps run records live but renders no run list outside the Runs view', async () => {
    const history = Array.from({ length: 30 }, (_, index) => makeRun({
      run_id: `run-${index}`, flow_name: `history-${index}.dot`, project_path: index % 2 ? '/tmp/project-two' : '/tmp/project-one',
      started_at: new Date(Date.parse('2026-03-22T00:00:00Z') - index * 3_600_000).toISOString(),
    }))
    vi.mocked(global.fetch).mockImplementation((input) => (
      resolveRequestUrl(input).endsWith('/attractor/runs')
        ? Promise.resolve(jsonResponse({ runs: history }))
        : new Promise<Response>(() => {})
    ))
    const { latestSourceMatching } = installControllableEventSource()
    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().registerProject('/tmp/project-two')
    })
    useStore.setState({ viewMode: 'runs' })
    renderRunsWorkspace()
    const row = async (name: string) => (await screen.findAllByText(name))
      .map((element) => element.closest('[data-testid="run-history-row"]'))
      .find((element) => element !== null)!
    fireEvent.click(await row('History 3'))
    fireEvent.change(screen.getByTestId('runs-project-filter'), { target: { value: '/tmp/project-two' } })
    fireEvent.keyDown(window, { key: 'g' })
    vi.mocked(RunGraphCard).mockClear()
    const source = latestSourceMatching('/workspace/api/live/events')!
    const status = (runId: string) => useStore.getState().runsListSession.runs.find((run) => run.run_id === runId)?.status
    const upsert = (runId: string, runStatus: string) => act(() => source.emit({
      type: 'run.upsert', resource: { kind: 'runs_overview', id: null },
      payload: { run: { ...history[Number(runId.slice(4))], status: runStatus, outcome: null, ended_at: null } },
    }))

    for (const round of [1, 2]) {
      act(() => useStore.getState().setViewMode('home'))
      vi.mocked(runDayLabel).mockClear()
      upsert('run-5', round === 1 ? 'running' : 'waiting')
      upsert('run-7', round === 1 ? 'running' : 'failed')
      expect(status('run-5')).toBe(round === 1 ? 'running' : 'waiting')
      expect(status('run-7')).toBe(round === 1 ? 'running' : 'failed')
      expect(screen.queryAllByTestId('run-history-row')).toHaveLength(0)
      expect(runDayLabel).not.toHaveBeenCalled()

      act(() => useStore.getState().setViewMode('runs'))
      const updated = await row('History 7')
      expect(updated.closest(round === 1 ? '[data-testid="run-list-group-running"]' : '[data-testid="run-history-row"]')).not.toBeNull()
      if (round === 2) expect(within(updated).getByTestId('run-history-row-status')).toHaveTextContent('Failed')
      expect(await row('History 3')).toHaveAttribute('aria-current', 'true')
      expect(screen.getByTestId('runs-project-filter')).toHaveValue('/tmp/project-two')
      expect(screen.queryByText('History 4')).not.toBeInTheDocument()
      expect(RunGraphCard).toHaveBeenLastCalledWith(expect.objectContaining({
        run: expect.objectContaining({ run_id: 'run-3' }),
      }), undefined)
    }
  })

  it('lists every project\'s runs with the project on each row and filters by project', async () => {
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method === 'GET' && url.endsWith('/attractor/runs')) {
        return jsonResponse({
          runs: [
            makeRun({ run_id: 'run-project-one', flow_name: 'project-one.dot', project_path: '/tmp/project-one' }),
            makeRun({ run_id: 'run-project-two', flow_name: 'project-two.dot', project_path: '/tmp/project-two' }),
          ],
        })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().registerProject('/tmp/project-two')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Project One')).toBeVisible()
      expect(runList().getByText('Project Two')).toBeVisible()
    })
    expect(screen.getAllByTestId('run-history-row-project').map((label) => label.textContent?.replace(' · ', ''))).toEqual(['project-one', 'project-two'])
    expect(screen.queryByTestId('runs-scope-all-projects')).not.toBeInTheDocument()
    expect(screen.queryByTestId('runs-scope-active-project')).not.toBeInTheDocument()

    await user.selectOptions(screen.getByTestId('runs-project-filter'), '/tmp/project-two')
    expect(runList().queryByText('Project One')).not.toBeInTheDocument()
    expect(runList().getByText('Project Two')).toBeVisible()
    await user.selectOptions(screen.getByTestId('runs-project-filter'), '')
    expect(runList().getByText('Project One')).toBeVisible()
  })

  it('renders execution lock holders and groups queued attempts by lock identity', async () => {
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({
          runs: [
            makeRun({
              run_id: 'run-holder',
              flow_name: 'holder.dot',
              status: 'running',
              execution_lock: {
                scope: 'project',
                key: 'main-worktree-integration',
                conflict_policy: 'queue',
                identity: 'project:one:main-worktree-integration',
                state: 'holding',
              },
            }),
            makeRun({
              run_id: 'run-queued-a',
              flow_name: 'queued-a.dot',
              status: 'queued',
              execution_lock: {
                scope: 'project',
                key: 'main-worktree-integration',
                conflict_policy: 'queue',
                identity: 'project:one:main-worktree-integration',
                state: 'queued',
                queue_position: 1,
              },
            }),
            makeRun({
              run_id: 'run-queued-b',
              flow_name: 'queued-b.dot',
              status: 'queued',
              execution_lock: {
                scope: 'project',
                key: 'main-worktree-integration',
                conflict_policy: 'queue',
                identity: 'project:one:main-worktree-integration',
                state: 'queued',
                queue_position: 2,
              },
            }),
          ],
        })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    renderRunsWorkspace()

    expect(await screen.findByText('Holding lock')).toBeVisible()
    expect(screen.getByText('Queued execution lock · project lock · main-worktree-integration')).toBeVisible()
    expect(screen.getByText('Queued A')).toBeVisible()
    expect(screen.getByText('Queued B')).toBeVisible()
    expect(screen.getByText('Lock queue #1')).toBeVisible()
  })

  it('follows every project\'s runs on one live stream', async () => {
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method === 'GET' && url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [makeRun({ run_id: 'run-project-one', flow_name: 'project-one.dot', project_path: '/tmp/project-one' })] })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    const { latestSourceMatching } = installControllableEventSource()

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Project One')).toBeVisible()
      expect(latestSourceMatching('/workspace/api/live/events')).toBeTruthy()
    })

    const source = latestSourceMatching('/workspace/api/live/events')
    expect(source?.url).toContain('include_runs_overview=true')
    expect(source?.url).not.toContain('runs_project_path=')

    act(() => {
      source?.emit({
        type: 'run.upsert',
        resource: { kind: 'runs_overview', id: null },
        payload: {
          run: {
            run_id: 'run-incomplete-live-upsert',
            flow_name: 'incomplete-live-upsert.dot',
            project_path: '/tmp/project-one',
          },
        },
      })
      source?.emit({
        type: 'run.upsert',
        resource: { kind: 'runs_overview', id: null },
        payload: {
          run: makeRun({
            run_id: 'run-streamed-elsewhere',
            flow_name: 'streamed-elsewhere.dot',
            project_path: '/tmp/project-three',
            status: 'running',
            outcome: null,
            ended_at: null,
            started_at: '2026-03-22T00:06:00Z',
          }),
        },
      })
    })

    await waitFor(() => {
      expect(screen.getByText('Streamed Elsewhere')).toBeVisible()
    })
    expect(screen.queryByText('Incomplete Live Upsert')).not.toBeInTheDocument()
  })

  it('keeps the run selector ahead of the detail stack, folds monitoring into the summary, and collapses advanced evidence by default', async () => {
    window.innerWidth = 1400
    window.dispatchEvent(new Event('resize'))

    const selectedRun = makeRun({
      run_id: 'run-selected',
      flow_name: 'selected.dot',
      status: 'running',
      ended_at: null,
      current_node: 'validate',
      project_path: '/tmp/project-one',
      spec_id: 'spec-123',
      plan_id: 'plan-123',
    })
    const secondaryRun = makeRun({
      run_id: 'run-secondary',
      flow_name: 'secondary.dot',
      project_path: '/tmp/project-one',
    })

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({
          runs: [selectedRun, secondaryRun],
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/checkpoint')) {
        return jsonResponse({
          pipeline_id: 'run-selected',
          checkpoint: {
            current_node: 'validate',
            completed_nodes: ['prepare'],
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/context')) {
        return jsonResponse({
          pipeline_id: 'run-selected',
          context: {
            active_item: 'REQ-001',
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/artifacts')) {
        return jsonResponse({
          pipeline_id: 'run-selected',
          artifacts: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/graph-preview')) {
        return jsonResponse({
          status: 'ok',
          graph: {
            graph_attrs: {
              label: 'Selected graph',
            },
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'validate', label: 'Validate', shape: 'box' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'validate', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              { from: 'validate', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
          flow: {
            nodes: {
              start: { kind: 'start', label: 'Start', routes: { next: { to: 'validate', description: 'Continue.' } } },
              validate: { kind: 'agent_task', label: 'Validate', routes: { next: { to: 'done', description: 'Continue.' } } },
              draft: { kind: 'agent_task', label: 'Draft' },
              done: { kind: 'exit', label: 'Done', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } } },
            },
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/questions')) {
        return jsonResponse({
          pipeline_id: 'run-selected',
          questions: [{
            question_id: 'approve-1',
            node_id: 'validate',
            prompt: 'Approve the validation result?',
            type: 'CONFIRMATION',
          }],
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/journal')) {
        return jsonResponse(makeJournalPage('run-selected', [
          makeJournalEntry(1, { type: 'StageStarted', node_id: 'validate' }, { summary: 'Stage validate started' }),
        ]))
      }
      if (url.endsWith('/attractor/pipelines/run-selected')) {
        return jsonResponse({
          ...selectedRun,
          pipeline_id: 'run-selected',
          completed_nodes: ['prepare'],
          progress: { current_node: 'validate', completed_count: 1 },
          executions: [
            { run_id: 'run-selected', node_id: 'validate', stage_index: 1, attempt: 0, status: {} },
            { run_id: 'run-selected', node_id: 'draft', stage_index: 2, attempt: 0, status: {} },
          ],
          child_runs: [],
        })
      }
      const executionMatch = url.match(/\/attractor\/pipelines\/run-selected\/executions\/(validate|draft)\/(1|2)-0\/transcript$/)
      if (executionMatch) {
        const nodeId = executionMatch[1]
        const stageIndex = Number(executionMatch[2])
        const isValidate = nodeId === 'validate'
        return jsonResponse(makeExecutionTranscriptPage({
          runId: 'run-selected',
          nodeId,
          stageIndex,
          segments: [{ id: `segment-assistant-${nodeId}`, content: isValidate ? 'Validation **passed**.' : 'Draft archive output.' }],
          revision: isValidate ? 2 : 3,
        }))
      }
      if (url.includes('/workspace/api/conversations/')) {
        const isValidate = decodeURIComponent(url).includes(':validate:')
        return jsonResponse(makeExecutionTranscriptPage({
          runId: 'run-selected',
          nodeId: isValidate ? 'validate' : 'draft',
          stageIndex: isValidate ? 1 : 2,
          segments: [{ id: `segment-assistant-${isValidate ? 'validate' : 'draft'}`, content: isValidate ? 'Validation **passed**.' : 'Draft archive output.' }],
          revision: isValidate ? 2 : 3,
        }))
      }
      if (url.includes('/attractor/pipelines/run-selected/result')) {
        return jsonResponse({ pipeline_id: 'run-selected', state: 'pending', markdown: null, source_path: null, updated_at: null })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(screen.getByTestId('run-list-panel')).toBeVisible()
      expect(screen.getAllByTestId('run-history-row')).toHaveLength(2)
    })

    expect(screen.getByTestId('runs-panel')).toHaveAttribute('data-responsive-layout', 'split')
    expect(screen.getByTestId('runs-panel')).toHaveClass('h-full')

    // The run list sits in the Runs view's side panel, beside the run.
    const runListPanel = screen.getByTestId('run-list-panel')
    expect(screen.getByTestId('side-panel')).toContainElement(screen.getByTestId('run-list-panel'))
    expect(screen.getByTestId('view-main')).toContainElement(screen.getByTestId('runs-panel'))

    const scrollRegion = screen.getByTestId('run-list-scroll-region')
    expect(scrollRegion).toHaveClass('flex-1')
    expect(scrollRegion).toHaveClass('overflow-y-auto')

    expect(within(runListPanel).queryByRole('button', { name: 'Open' })).not.toBeInTheDocument()
    expect(within(runListPanel).queryAllByRole('button', { name: 'Cancel' })).toHaveLength(0)
    expect(screen.queryByText('history table')).not.toBeInTheDocument()

    const selectedRunCard = runList().getByText('Selected').closest('[data-testid="run-history-row"]')
    expect(selectedRunCard).not.toBeNull()
    await user.click(selectedRunCard!)

    await waitFor(() => {
      expect(screen.getByTestId('run-summary-panel')).toBeVisible()
    })

    const detailScrollRegion = screen.getByTestId('run-details-scroll-region')
    expect(detailScrollRegion).toHaveClass('min-h-0')
    expect(detailScrollRegion).toHaveClass('flex-1')

    const runSummaryPanel = screen.getByTestId('run-summary-panel')
    // The masthead is a title and one line of facts; no tab row remains.
    expect(screen.getByTestId('run-header-title')).toHaveTextContent('Selected')
    expect(screen.queryByText(/Node:/)).not.toBeInTheDocument()
    expect(screen.queryByRole('tablist')).not.toBeInTheDocument()
    expect(screen.queryByTestId('run-pending-human-gates-panel')?.closest('[data-testid="run-status-item"]')).not.toBeNull()
    expect(screen.getByTestId('run-summary-cancel-button')).toBeEnabled()
    expect(screen.queryByTestId('run-summary-retry-button')).not.toBeInTheDocument()
    const visitsPanel = screen.getByTestId('run-visits-panel')
    expect(visitsPanel).toBeVisible()
    expect(visitsPanel).toHaveAttribute('data-responsive-layout', 'split')
    expect(screen.getAllByTestId('run-visit-row')).toHaveLength(2)
    // A waiting run opens on its status item: the question, asked by its visit.
    const statusItem = screen.getByTestId('run-status-item')
    expect(statusItem).toHaveAttribute('data-status-kind', 'waiting')
    expect(screen.getByTestId('run-visit-item-status')).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByTestId('run-visit-item-status')).toHaveTextContent('Needs input')
    expect(within(statusItem).getByText('Approve the validation result?')).toBeVisible()
    await waitFor(() => {
      expect(within(statusItem).getByTestId('run-visit-link')).toHaveTextContent('Validate')
    })
    await user.click(within(statusItem).getByTestId('run-visit-link'))
    expect(screen.getByTestId('run-visit-view-title')).toHaveTextContent('Validate')
    const visitView = () => within(screen.getByTestId('run-visit-view'))
    await waitFor(() => {
      expect(visitView().getByText('passed', { selector: 'strong' })).toBeVisible()
    })
    expect(visitView().queryByText('Draft archive output.')).not.toBeInTheDocument()
    expect(screen.getByTestId('run-visit-view-outcome')).toHaveTextContent('Waiting on a question')
    // Selecting a graph node shows that node's visit.
    act(() => {
      useStore.getState().updateRunDetailSession('run-selected', { selectedNodeId: 'draft' })
    })
    expect(screen.getByTestId('run-visit-view-title')).toHaveTextContent('Draft')
    await waitFor(() => {
      expect(visitView().getByText('Draft archive output.')).toBeVisible()
    })
    expect(visitView().queryByText('passed', { selector: 'strong' })).not.toBeInTheDocument()
    await user.click(screen.getAllByTestId('run-visit-row')[0])
    expect(screen.getByTestId('run-visit-view-title')).toHaveTextContent('Validate')
    // The run graph stays hidden until toggled.
    expect(screen.queryByTestId('run-graph-panel')).not.toBeInTheDocument()
    await user.click(screen.getByTestId('run-graph-toggle'))
    const runGraphPanel = screen.getByTestId('run-graph-panel')
    expect(runGraphPanel).toBeVisible()
    // The masthead leads, then the work pane, then the graph beside it.
    expect(
      runSummaryPanel.compareDocumentPosition(visitsPanel) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy()
    expect(
      visitsPanel.compareDocumentPosition(runGraphPanel) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy()

    // Run facts live collapsed in the status item; context is its own item.
    await user.click(screen.getByTestId('run-visit-item-status'))
    expect(within(screen.getByTestId('run-status-facts')).getByText('run-selected')).toBeInTheDocument()
    expect(screen.getByTestId('run-status-facts')).not.toHaveAttribute('open')
    await user.click(screen.getByTestId('run-visit-item-context'))
    expect(screen.getByTestId('run-context-panel')).toBeVisible()

    // The persistent graph pane fills its column: canvas, no expand toggle,
    // no manual resize handle.
    await waitFor(() => {
      expect(screen.getByTestId('run-graph-canvas')).toBeVisible()
    })
    expect(screen.queryByTestId('run-graph-toggle-button')).not.toBeInTheDocument()
    expect(screen.queryByTestId('run-graph-resize-handle')).not.toBeInTheDocument()

    expect(
      runListPanel.compareDocumentPosition(runSummaryPanel) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy()

    // Escape clears the selection the actions act on, and the view follows it.
    const selectedNodeId = () => useStore.getState().runDetailSessionsByRunId['run-selected']?.selectedNodeId ?? null
    await user.click(screen.getAllByTestId('run-visit-row')[0])
    expect(selectedNodeId()).toBe('validate')
    // Not Escape from outside the view (the activity bar, a portaled menu), mid-composition, or with Runs hidden behind another tab.
    const outside = document.body.appendChild(document.createElement('button'))
    fireEvent.keyDown(outside, { key: 'Escape' })
    outside.remove()
    fireEvent.keyDown(screen.getAllByTestId('run-visit-row')[0], { key: 'Escape', isComposing: true })
    act(() => useStore.setState({ viewMode: 'editor' }))
    fireEvent.keyDown(document.body, { key: 'Escape' })
    act(() => useStore.setState({ viewMode: 'runs' }))
    expect(selectedNodeId()).toBe('validate')
    await user.keyboard('{Escape}')
    expect(selectedNodeId()).toBeNull()
    expect(screen.getByTestId('run-visit-item-status')).toHaveAttribute('aria-selected', 'true')
    expect(screen.queryByTestId('run-visit-view')).not.toBeInTheDocument()

    // Reopening a run through another path (Open child run) starts on its status item.
    await user.click(screen.getAllByTestId('run-visit-row')[0])
    act(() => openRun('run-secondary'))
    act(() => openRun('run-selected'))
    expect(selectedNodeId()).toBeNull()
    await waitFor(() => {
      expect(screen.getByTestId('run-visit-item-status')).toHaveAttribute('aria-selected', 'true')
    })
    expect(screen.queryByTestId('run-visit-view')).not.toBeInTheDocument()
  })

  it('shows a parallel branch invocation once, nested under its fan-out, with what it recorded', async () => {
    window.innerWidth = 1400
    window.dispatchEvent(new Event('resize'))

    const runId = 'run-fan-out'
    const run = makeRun({ run_id: runId, flow_name: 'audit.dot', project_path: '/tmp/project-one' })
    const branch = { node_id: 'audit', branch: 'lens', index: 0 }
    const invocation = { ...branch, branch_node_id: 'lens', stage_index: 1, attempt: 0 }
    const journal = [
      { type: 'StageStarted', node_id: 'audit', index: 1 },
      { type: 'ParallelBranchStarted', ...branch },
      { type: 'ParallelBranchNodeStarted', ...invocation },
      { type: 'ParallelBranchNodeCompleted', ...invocation, outcome: 'completed' },
      { type: 'ParallelBranchCompleted', ...branch, success: true },
      { type: 'StageCompleted', node_id: 'audit', index: 1, outcome: 'completed', decision: 'next' },
      { type: 'StageStarted', node_id: 'report', index: 2 },
      { type: 'StageCompleted', node_id: 'report', index: 2, outcome: 'completed', decision: 'done' },
    ].map((payload, position) => makeJournalEntry(position + 1, payload, {
      emitted_at: `2026-03-22T00:00:${String(position * 10).padStart(2, '0')}Z`,
    }))
    const lensFile = 'logs/lens/executions/1-0/status.json'
    const lensPage = makeExecutionTranscriptPage({
      runId,
      nodeId: 'lens',
      stageIndex: 1,
      prompt: 'Audit through this lens.',
      segments: [{ id: 'segment-lens', content: 'Lens findings recorded.' }],
      revision: 3,
    })

    vi.mocked(global.fetch).mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [run] })
      }
      if (url.endsWith(`/attractor/pipelines/${runId}`)) {
        return jsonResponse({
          ...run,
          pipeline_id: runId,
          completed_nodes: ['audit', 'report'],
          progress: { current_node: 'report', completed_count: 2 },
          executions: [
            { run_id: runId, node_id: 'audit', stage_index: 1, attempt: 0, status: { status: 'completed', decision: 'next' } },
            {
              run_id: runId,
              node_id: 'lens',
              stage_index: 1,
              attempt: 0,
              status: { status: 'completed', decision: 'clean', notes: 'Lens is clean.', context_updates: { 'context.lens.result': 'clean' } },
            },
            { run_id: runId, node_id: 'report', stage_index: 2, attempt: 0, status: { status: 'completed', decision: 'done' } },
          ],
          child_runs: [],
        })
      }
      const resource = url.match(new RegExp(`/attractor/pipelines/${runId}/([^/?#]+)`))?.[1]
      if (resource === 'checkpoint') {
        return jsonResponse({ pipeline_id: runId, checkpoint: { current_node: 'report', completed_nodes: ['audit', 'report'] } })
      }
      if (resource === 'context') {
        return jsonResponse({ pipeline_id: runId, context: {} })
      }
      if (resource === 'artifacts') {
        return jsonResponse({
          pipeline_id: runId,
          artifacts: [{ path: lensFile, size_bytes: 2, media_type: 'application/json', viewable: true }],
        })
      }
      if (resource === 'graph-preview') {
        return jsonResponse({
          status: 'ok',
          graph: { graph_attrs: {}, nodes: [], edges: [] },
          diagnostics: [],
          errors: [],
          flow: {
            nodes: {
              audit: { kind: 'parallel', label: 'Audit' },
              lens: { kind: 'agent_task', label: 'Lens' },
              report: { kind: 'agent_task', label: 'Report' },
            },
          },
        })
      }
      if (resource === 'questions') {
        return jsonResponse({ pipeline_id: runId, questions: [] })
      }
      if (resource === 'journal') {
        return jsonResponse(makeJournalPage(runId, [...journal].reverse()))
      }
      if (resource === 'executions') {
        if (url.includes('/executions/lens/1-0/transcript')) {
          return jsonResponse(lensPage)
        }
        const match = url.match(/\/executions\/([^/]+)\/(\d+)-(\d+)\/transcript$/)
        return jsonResponse(makeExecutionTranscriptPage({
          runId,
          nodeId: match?.[1] ?? 'audit',
          stageIndex: Number(match?.[2] ?? 1),
          attempt: Number(match?.[3] ?? 0),
        }))
      }
      if (url.includes('/workspace/api/conversations/')) {
        return jsonResponse(lensPage)
      }
      if (resource === 'result') {
        return jsonResponse({ pipeline_id: runId, state: 'pending', markdown: null, source_path: null, updated_at: null })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(screen.getAllByTestId('run-history-row')).toHaveLength(1)
    })
    await user.click(screen.getAllByTestId('run-history-row')[0])

    // One row per real visit: the branch's execution makes no second, top-level one.
    await waitFor(() => {
      expect(screen.getAllByTestId('run-visit-row').map((row) => row.getAttribute('data-node-id'))).toEqual(['audit', 'lens', 'report'])
    })
    expect(screen.getByTestId('run-visit-list')).toHaveTextContent('3 visits')
    const lensRow = screen.getAllByTestId('run-visit-row')[1]
    expect(lensRow).toHaveClass('pl-6')
    expect(screen.getAllByTestId('run-visit-row')[0]).not.toHaveClass('pl-6')

    await user.click(lensRow)
    const view = within(screen.getByTestId('run-visit-view'))
    expect(view.getByTestId('run-visit-view-title')).toHaveTextContent('Lens')
    expect(view.getByTestId('run-visit-ended')).toHaveTextContent('Completed · 20s')
    expect(view.getByTestId('run-visit-decision')).toHaveTextContent('clean')
    expect(view.getByTestId('run-visit-reason')).toHaveTextContent('Lens is clean.')
    expect(view.getByTestId('run-visit-write')).toHaveAttribute('data-key', 'context.lens.result')
    expect(view.queryByTestId('run-visit-next')).not.toBeInTheDocument()
    await waitFor(() => {
      expect(view.getByText('Lens findings recorded.')).toBeVisible()
    })
    expect(view.getByTestId('run-visit-instructions')).toHaveTextContent('Audit through this lens.')
    await waitFor(() => {
      expect(view.getByTestId('run-visit-file')).toHaveAttribute('data-path', lensFile)
    })
  })

  it('selects a run in place when clicking the card without leaving the runs tab', async () => {
    const primaryRun = makeRun({
      run_id: 'run-primary',
      flow_name: 'primary.dot',
      project_path: '/tmp/project-one',
    })
    const selectedRun = makeRun({
      run_id: 'run-selected',
      flow_name: 'selected.dot',
      status: 'running',
      ended_at: null,
      project_path: '/tmp/project-one',
    })

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({
          runs: [primaryRun, selectedRun],
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/checkpoint')) {
        return jsonResponse({
          pipeline_id: 'run-selected',
          checkpoint: {
            current_node: 'validate',
            completed_nodes: ['prepare'],
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/context')) {
        return jsonResponse({
          pipeline_id: 'run-selected',
          context: {
            active_item: 'REQ-001',
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/artifacts')) {
        return jsonResponse({
          pipeline_id: 'run-selected',
          artifacts: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/graph-preview')) {
        return jsonResponse({
          status: 'ok',
          graph: {
            graph_attrs: {},
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-selected/questions')) {
        return jsonResponse({
          pipeline_id: 'run-selected',
          questions: [],
        })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    // The active run sorts into the Running group ahead of Recent history, so
    // find its card by content rather than index.
    expect(screen.getByTestId('run-list-group-running')).toBeVisible()
    expect(screen.getByTestId('run-list-group-recent')).toBeVisible()
    const selectedCard = runList()
      .getByText('Selected')
      .closest('[data-testid="run-history-row"]')
    expect(selectedCard).not.toBeNull()
    await user.click(selectedCard!)

    await waitFor(() => {
      expect(screen.getByTestId('run-summary-panel')).toBeVisible()
      expect(screen.getByTestId('run-header-title')).toHaveTextContent('Selected')
    })

    expect(useStore.getState().viewMode).toBe('runs')
    expect(selectSelectedRunId(useStore.getState())).toBe('run-selected')
  })

  it('continues the selected run in place with graph-based restart node selection', async () => {
    const selectedRun = makeRun({
      run_id: 'run-to-continue',
      flow_name: 'selected.dot',
      status: 'failed',
      project_path: '/tmp/project-one',
      working_directory: '/tmp/project-one/worktree',
      model: 'harness default',
    })

    const graphPreviewPayload = {
      status: 'ok',
      // The flow's defaults resolve below the launch request, so they are never echoed as overrides.
      flow: { defaults: { llm_provider: 'codex', llm_profile: 'team', reasoning_effort: 'high' } },
      graph: {
        graph_attrs: {},
        metadata: {},
        nodes: [
          { id: 'start', label: 'Start', shape: 'Mdiamond' },
          { id: 'failed_node', label: 'Failed Node', shape: 'box' },
          { id: 'done', label: 'Done', shape: 'Msquare' },
        ],
        edges: [
          { from: 'start', to: 'failed_node', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
          { from: 'failed_node', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
        ],
      },
      diagnostics: [],
      errors: [],
    }

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (url.includes('/attractor/pipelines/run-to-continue/continue') && method === 'POST') {
        return jsonResponse({ status: 'started', pipeline_id: 'run-derived' })
      }
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.includes('/workspace/api/projects/metadata')) {
        return jsonResponse({ branch: 'main' })
      }
      if (url.split('?')[0].endsWith('/attractor/api/flows')) {
        return jsonResponse(['selected.dot'])
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [selectedRun] })
      }
      if (url.includes('/attractor/pipelines/run-to-continue/checkpoint')) {
        return jsonResponse({
          pipeline_id: 'run-to-continue',
          checkpoint: {
            current_node: 'failed_node',
            completed_nodes: ['prepare'],
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-to-continue/context')) {
        return jsonResponse({
          pipeline_id: 'run-to-continue',
          context: {
            active_item: 'REQ-001',
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-to-continue/artifacts')) {
        return jsonResponse({
          pipeline_id: 'run-to-continue',
          artifacts: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-to-continue/graph-preview')) {
        return jsonResponse(graphPreviewPayload)
      }
      if (url.includes('/attractor/pipelines/run-to-continue/questions')) {
        return jsonResponse({
          pipeline_id: 'run-to-continue',
          questions: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-derived/')) {
        if (url.includes('/graph-preview')) {
          return jsonResponse(graphPreviewPayload)
        }
        if (url.includes('/checkpoint')) {
          return jsonResponse({
            pipeline_id: 'run-derived',
            checkpoint: { current_node: 'failed_node', completed_nodes: [] },
          })
        }
        if (url.includes('/context')) {
          return jsonResponse({ pipeline_id: 'run-derived', context: {} })
        }
        if (url.includes('/artifacts')) {
          return jsonResponse({ pipeline_id: 'run-derived', artifacts: [] })
        }
        if (url.includes('/questions')) {
          return jsonResponse({ pipeline_id: 'run-derived', questions: [] })
        }
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    await user.click(screen.getByTestId('run-history-row'))

    await waitFor(() => {
      expect(screen.getByTestId('run-summary-continue-button')).toBeVisible()
    })

    await openRunFacts()
    expect(screen.getByTestId('run-fact-directory')).toHaveTextContent('/tmp/project-one/worktree')

    await user.click(screen.getByTestId('run-summary-continue-button'))

    // Continuation happens in place: no execution-tab handoff.
    expect(useStore.getState().viewMode).toBe('runs')
    expect(useStore.getState().activeProjectPath).toBe('/tmp/project-one')
    const continuationPanel = await screen.findByTestId('run-continuation-panel')
    expect(continuationPanel).toBeVisible()
    // The source run's id is on hover, not in the reading path.
    expect(screen.getByTestId('run-continuation-source-run')).toHaveAttribute('title', 'From run run-to-continue')
    expect(screen.getByTestId('run-continuation-source-run')).not.toHaveTextContent('run-to-continue')
    expect(screen.getByTestId('run-continuation-working-directory-input')).toHaveValue('/tmp/project-one/worktree')
    expect(screen.getByTestId('run-continuation-model-input')).toHaveValue('')

    const continueButton = screen.getByTestId('run-continuation-continue-button')
    expect(continueButton).toBeDisabled()
    expect(continueButton).toHaveAttribute('title', 'Pick the step to start from on the graph.')

    fireEvent.click(await screen.findByText('Failed Node', { ignore: 'script, style, option' }))
    await waitFor(() => {
      expect(screen.getByTestId('run-continuation-selected-node-copy')).toHaveTextContent('failed_node')
    })

    await waitFor(() => expect(continueButton).toBeEnabled())
    await user.click(continueButton)

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        '/attractor/pipelines/run-to-continue/continue',
        expect.objectContaining({ method: 'POST' }),
      )
    })
    const continueCall = fetchMock.mock.calls.find(([input, init]) => {
      const url = resolveRequestUrl(input)
      return url.endsWith('/attractor/pipelines/run-to-continue/continue') && init?.method === 'POST'
    })
    expect(JSON.parse(String(continueCall?.[1]?.body))).toEqual({
      start_node: 'failed_node',
      flow_source_mode: 'snapshot',
      project_path: '/tmp/project-one',
      working_directory: '/tmp/project-one/worktree',
      model: null,
    })

    await waitFor(() => {
      expect(screen.queryByTestId('run-continuation-panel')).not.toBeInTheDocument()
    })
    expect(useStore.getState().viewMode).toBe('runs')
    expect(selectSelectedRunId(useStore.getState())).toBe('run-derived')
  })

  const installRerunFetchMock = (selectedRun: ReturnType<typeof makeRun>) => {
    const runId = selectedRun.run_id
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (url.endsWith('/attractor/pipelines') && method === 'POST') {
        return jsonResponse({ status: 'started', pipeline_id: 'run-rerun-new' })
      }
      if (url.endsWith('/attractor/api/flows') && method === 'POST') {
        return jsonResponse({ status: 'saved' })
      }
      if (url.endsWith('/attractor/preview') && method === 'POST') {
        // The installed flow dropped context.legacy, added a required input and changed a default.
        return jsonResponse({
          status: 'ok',
          flow: {
            inputs: [
              { key: 'context.topic', label: 'Topic', type: 'string', required: true },
              { key: 'context.audience', label: 'Audience', type: 'string', required: true },
            ],
          },
          graph: {
            metadata: { reasoning_effort: 'high' },
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
        })
      }
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.includes('/workspace/api/projects/metadata')) {
        return jsonResponse({ branch: 'main' })
      }
      if (url.endsWith('/workspace/api/settings')) {
        return jsonResponse({
          execution_placement: {
            execution_modes: ['native'],
            config: {
              filename: 'execution-profiles.toml',
              path: '/tmp/config/execution-profiles.toml',
              exists: false,
              loaded: true,
              synthesized_native_default: true,
            },
            default_execution_profile_id: null,
            profiles: [
              { id: 'native', label: 'Native', mode: 'native', enabled: true, image: null, capabilities: {}, metadata: {} },
            ],
            validation_errors: [],
          },
        })
      }
      if (url.split('?')[0].endsWith('/attractor/api/flows')) {
        // Project two also has a flow project one lacks.
        return jsonResponse(url.includes('project-two') ? ['selected.dot', 'two-only.dot'] : ['selected.dot'])
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [selectedRun] })
      }
      if (url.includes('/workspace/api/flows/')) {
        return jsonResponse({
          name: selectedRun.flow_name,
          title: selectedRun.flow_name,
          description: '',
          execution_lock: null,
        })
      }
      if (url.includes('/attractor/api/flows/')) {
        return jsonResponse({ name: selectedRun.flow_name, files: [], flow: { id: 'rerun_flow' } })
      }
      if (url.includes(`/attractor/pipelines/${runId}/checkpoint`)) {
        return jsonResponse({
          pipeline_id: runId,
          checkpoint: { current_node: 'task', completed_nodes: ['start'] },
        })
      }
      if (url.includes(`/attractor/pipelines/${runId}/context`)) {
        return jsonResponse({ pipeline_id: runId, context: {} })
      }
      if (url.includes(`/attractor/pipelines/${runId}/artifacts`)) {
        return jsonResponse({ pipeline_id: runId, artifacts: [] })
      }
      if (url.includes(`/attractor/pipelines/${runId}/graph-preview`)) {
        return jsonResponse({
          status: 'ok',
          // The historical snapshot: different inputs and execution defaults from the installed flow.
          flow: {
            inputs: [
              { key: 'context.topic', label: 'Topic', type: 'string', required: true },
              { key: 'context.legacy', label: 'Legacy', type: 'string', required: true },
            ],
          },
          graph: {
            graph_attrs: {},
            metadata: { reasoning_effort: 'low' },
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'task', label: 'Task', shape: 'box' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'task', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              { from: 'task', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
        })
      }
      if (url.includes(`/attractor/pipelines/${runId}/questions`)) {
        return jsonResponse({ pipeline_id: runId, questions: [] })
      }
      if (url.includes('/attractor/pipelines/run-rerun-new/')) {
        return jsonResponse({})
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })
    return fetchMock
  }

  it('re-runs the installed flow with the recorded launch inputs prefilled', async () => {
    const selectedRun = makeRun({
      run_id: 'run-to-rerun',
      flow_name: 'selected.dot',
      status: 'completed',
      model: 'gpt-5.5',
      project_path: '/tmp/project-one',
      working_directory: '/tmp/project-one/worktree',
      launch_context: { 'context.topic': 'original topic', 'context.legacy': 'old value' },
      first_launch_input: 'original topic',
    })
    const fetchMock = installRerunFetchMock(selectedRun)

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('original topic')).toBeVisible()
    })
    await user.click(screen.getByTestId('run-history-row'))

    await waitFor(() => {
      expect(screen.getByTestId('run-summary-rerun-button')).toBeVisible()
    })
    await user.click(screen.getByTestId('run-summary-rerun-button'))

    const dialog = await screen.findByTestId('run-rerun-dialog')
    expect(dialog).toBeVisible()
    expect(screen.queryByTestId('launch-panel-info-notice')).not.toBeInTheDocument()

    // The installed flow's inputs drive the form; recorded values seed the inputs it still declares.
    const topicInput = await screen.findByTestId('execution-launch-input-context.topic')
    await waitFor(() => expect(topicInput).toHaveValue('original topic'))
    const audienceInput = screen.getByTestId('execution-launch-input-context.audience')
    expect(audienceInput).toHaveValue('')
    expect(screen.queryByTestId('execution-launch-input-context.legacy')).not.toBeInTheDocument()
    expect(screen.getByTestId('launch-panel-working-directory-input')).toHaveValue('/tmp/project-one/worktree')
    await user.type(audienceInput, 'operators')

    const startButton = screen.getByTestId('launch-panel-start-button')
    await waitFor(() => expect(startButton).toBeEnabled())
    await user.click(startButton)

    await waitFor(() => {
      expect(screen.queryByTestId('run-rerun-dialog')).not.toBeInTheDocument()
    })
    const startCall = fetchMock.mock.calls.find(([input, init]) => {
      const url = resolveRequestUrl(input)
      return url.endsWith('/attractor/pipelines') && init?.method === 'POST'
    })
    expect(startCall).toBeDefined()
    // The launch runs the installed flow by name; runs start only from live files. The flow's own
    // defaults resolve below the launch request, so they are not echoed as overrides.
    const startBody = JSON.parse(String(startCall?.[1]?.body))
    expect(startBody).toMatchObject({
      flow_name: 'selected.dot',
      working_directory: '/tmp/project-one/worktree',
      model: null,
    })
    expect(startBody).not.toHaveProperty('reasoning_effort')
    expect(startBody.launch_context).toEqual({ 'context.topic': 'original topic', 'context.audience': 'operators' })
    expect(selectSelectedRunId(useStore.getState())).toBe('run-rerun-new')
    expect(useStore.getState().viewMode).toBe('runs')

    // Focus waits for the new run to show, then lands on its heading rather than on the page.
    act(() => {
      window.dispatchEvent(new CustomEvent('spark:run-upsert', {
        detail: { run: { ...selectedRun, run_id: 'run-rerun-new', status: 'running', outcome: null, ended_at: null } },
      }))
    })
    await waitFor(() => expect(screen.getByTestId('run-header-title')).toHaveFocus())
  })

  it('re-runs a native Windows path record with its registered project\'s execution default, not the workspace\'s', async () => {
    const selectedRun = makeRun({
      run_id: 'run-to-rerun',
      flow_name: 'selected.dot',
      status: 'completed',
      project_path: 'C:\\Users\\chris\\repo',
      working_directory: 'C:\\Users\\chris\\repo',
      first_launch_input: 'windows topic',
    })
    const rerunFetch = installRerunFetchMock(selectedRun).getMockImplementation()!
    const box = (id: string, label: string) => ({ id, label, mode: 'local_container', enabled: true, image: 'spark:dev', capabilities: {}, metadata: {} })
    vi.mocked(global.fetch).mockImplementation(async (input, init) => resolveRequestUrl(input).endsWith('/workspace/api/settings')
      ? jsonResponse({
        execution_placement: {
          execution_modes: ['native', 'local_container'],
          config: { filename: 'execution-profiles.toml', path: 'C:/config/execution-profiles.toml', exists: true, loaded: true, synthesized_native_default: false },
          default_execution_profile_id: 'workspace-box',
          profiles: [box('workspace-box', 'Workspace box'), box('project-box', 'Project box')],
          validation_errors: [],
        },
      })
      : rerunFetch(input, init))

    act(() => {
      useStore.getState().registerProject('C:\\Users\\chris\\repo')
      useStore.getState().upsertProjectRegistryEntry({
        directoryPath: 'C:/Users/chris/repo',
        lastAccessedAt: null,
        isFavorite: false,
        activeConversationId: null,
        executionProfileId: 'project-box',
      })
      useStore.getState().setActiveProjectPath('C:/Users/chris/repo')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()
    await user.click(await runList().findByText('windows topic'))
    await user.click(await screen.findByTestId('run-summary-rerun-button'))

    await waitFor(() => expect(screen.getByTestId('launch-panel-options-summary')).toHaveTextContent('in a container: Project box'))
    expect(screen.getByTestId('execution-profile-override-select')).toHaveDisplayValue('Project box — in a container (project default)')
  })

  it('opens the run flow in the editor with the relevant node queued for selection', async () => {
    const selectedRun = makeRun({
      run_id: 'run-to-rerun',
      flow_name: 'selected.dot',
      status: 'failed',
      project_path: '/tmp/project-one',
      working_directory: '/tmp/project-one/worktree',
      current_node: 'task',
    })
    installRerunFetchMock(selectedRun)

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })
    await user.click(screen.getByTestId('run-history-row'))
    await user.click(await screen.findByTestId('run-graph-toggle'))

    const openButton = await screen.findByTestId('run-graph-open-in-editor-button')
    await waitFor(() => expect(openButton).toBeEnabled())
    await user.click(openButton)

    expect(useStore.getState().viewMode).toBe('editor')
    expect(useStore.getState().activeFlow).toBe('selected.dot')
    expect(useStore.getState().pendingEditorNodeSelection).toEqual({
      flowName: 'selected.dot',
      nodeId: 'task',
    })
  })

  it.each(['selected.dot', 'two-only.dot'])('opens %s from the run project, not the active one', async (flowName) => {
    const selectedRun = makeRun({
      run_id: 'run-to-rerun',
      flow_name: flowName,
      status: 'failed',
      project_path: '/tmp/project-two',
      working_directory: '/tmp/project-two',
      current_node: 'task',
    })
    const fetchMock = installRerunFetchMock(selectedRun)

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().registerProject('/tmp/project-two')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await user.click(await screen.findByTestId('run-history-row'))
    await user.click(await screen.findByTestId('run-graph-toggle'))
    const openButton = await screen.findByTestId('run-graph-open-in-editor-button')
    await waitFor(() => expect(openButton).toBeEnabled())
    await user.click(openButton)

    // The editor loads and saves the active project's copy, so opening switches to the run's project.
    expect(useStore.getState().activeProjectPath).toBe('/tmp/project-two')
    expect(useStore.getState().activeFlow).toBe(flowName)
    expect(useStore.getState().viewMode).toBe('editor')
    expect(await saveFlowContent(flowName, { flow: { schema_version: '2', id: 'edited' } })).toBe(true)
    const saveCall = fetchMock.mock.calls.find(([input, init]) => (
      resolveRequestUrl(input).endsWith('/attractor/api/flows') && init?.method === 'POST'
    ))
    expect(JSON.parse(String(saveCall?.[1]?.body))).toMatchObject({ name: flowName, project_path: '/tmp/project-two' })
  })

  it('disables the editor cross-link when the run flow is not in the catalog', async () => {
    const selectedRun = makeRun({
      run_id: 'run-to-rerun',
      flow_name: 'Ad-hoc Content Flow',
      status: 'completed',
      project_path: '/tmp/project-one',
      working_directory: '/tmp/project-one/worktree',
    })
    const fetchMock = installRerunFetchMock(selectedRun)

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Ad-hoc Content Flow')).toBeVisible()
    })
    await user.click(screen.getByTestId('run-history-row'))
    await user.click(await screen.findByTestId('run-graph-toggle'))

    const openButton = await screen.findByTestId('run-graph-open-in-editor-button')
    await waitFor(() => expect(openButton).toBeDisabled())
    expect(openButton).toHaveAttribute('title', "This run's flow is not in its project's flows.")

    // The flow is created in the editor meanwhile; back on Runs, the run's flow opens.
    const base = fetchMock.getMockImplementation()!
    fetchMock.mockImplementation(async (input, init) => (
      resolveRequestUrl(input).split('?')[0].endsWith('/attractor/api/flows') && (init?.method ?? 'GET') === 'GET'
        ? jsonResponse(['selected.dot', 'Ad-hoc Content Flow'])
        : base(input, init)
    ))
    act(() => useStore.getState().setViewMode('editor'))
    act(() => useStore.getState().setViewMode('runs'))
    await waitFor(() => expect(screen.getByTestId('run-graph-open-in-editor-button')).toBeEnabled())
  })

  it('notes when a run predates launch-input recording', async () => {
    const selectedRun = makeRun({
      run_id: 'run-to-rerun',
      flow_name: 'selected.dot',
      status: 'completed',
      project_path: '/tmp/project-one',
      working_directory: '/tmp/project-one/worktree',
      launch_context: null,
    })
    installRerunFetchMock(selectedRun)

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })
    await user.click(screen.getByTestId('run-history-row'))

    await waitFor(() => {
      expect(screen.getByTestId('run-summary-rerun-button')).toBeVisible()
    })
    await user.click(screen.getByTestId('run-summary-rerun-button'))

    await screen.findByTestId('run-rerun-dialog')
    expect(await screen.findByTestId('launch-panel-info-notice')).toHaveTextContent(
      'Original launch inputs were not recorded for this run',
    )
    const topicInput = await screen.findByTestId('execution-launch-input-context.topic')
    expect(topicInput).toHaveValue('')
  })

  it('only shows continuation for inactive runs', async () => {
    const runningRun = makeRun({
      run_id: 'run-running',
      flow_name: 'selected.dot',
      status: 'running',
      ended_at: null,
    })

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [runningRun] })
      }
      if (url.includes('/attractor/pipelines/run-running/checkpoint')) {
        return jsonResponse({
          pipeline_id: 'run-running',
          checkpoint: {
            current_node: 'work',
            completed_nodes: ['prepare'],
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-running/context')) {
        return jsonResponse({
          pipeline_id: 'run-running',
          context: {},
        })
      }
      if (url.includes('/attractor/pipelines/run-running/artifacts')) {
        return jsonResponse({
          pipeline_id: 'run-running',
          artifacts: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-running/graph-preview')) {
        return jsonResponse({
          status: 'ok',
          graph: {
            graph_attrs: {},
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'work', label: 'Work', shape: 'box' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'work', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              { from: 'work', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-running/questions')) {
        return jsonResponse({
          pipeline_id: 'run-running',
          questions: [],
        })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    await user.click(screen.getByTestId('run-history-row'))

    await waitFor(() => {
      expect(screen.getByTestId('run-summary-panel')).toBeVisible()
    })

    expect(screen.queryByTestId('run-summary-continue-button')).not.toBeInTheDocument()
    expect(screen.getByTestId('run-summary-cancel-button')).toBeVisible()
  })

  it('keeps outcome, working directory, and lineage rows compact and conditional', async () => {
    const failedRun = makeRun({
      run_id: 'run-business-failure',
      flow_name: 'failure.dot',
      status: 'completed',
      outcome: 'failure',
      outcome_reason_code: 'rejected',
      outcome_reason_message: 'Release gate rejected',
      last_error: '',
      working_directory: '/tmp/project-one',
      project_path: '/tmp/project-one',
      git_branch: null,
      git_commit: null,
    })
    const lineageRun = makeRun({
      run_id: 'run-lineage',
      flow_name: 'lineage.dot',
      status: 'completed',
      outcome: 'success',
      working_directory: '/srv/spark/worktrees/run-lineage',
      project_path: '/tmp/project-one',
      continued_from_run_id: 'run-source',
      continued_from_node: 'review',
      parent_run_id: 'run-parent',
      parent_node_id: 'child_flow',
      root_run_id: 'run-root',
      child_invocation_index: 2,
    })
    const runsById = {
      [failedRun.run_id]: failedRun,
      [lineageRun.run_id]: lineageRun,
    }

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [failedRun, lineageRun] })
      }
      const pipelineMatch = url.match(/\/attractor\/pipelines\/([^/]+)\/([^/?#]+)/)
      const runId = pipelineMatch?.[1] ? decodeURIComponent(pipelineMatch[1]) : null
      const resource = pipelineMatch?.[2] ?? null
      if (runId && runId in runsById) {
        if (resource === 'checkpoint') {
          return jsonResponse({
            pipeline_id: runId,
            checkpoint: {
              current_node: 'done',
              completed_nodes: ['prepare', 'execute'],
            },
          })
        }
        if (resource === 'context') {
          return jsonResponse({ pipeline_id: runId, context: {} })
        }
        if (resource === 'artifacts') {
          return jsonResponse({ pipeline_id: runId, artifacts: [] })
        }
        if (resource === 'questions') {
          return jsonResponse({ pipeline_id: runId, questions: [] })
        }
        if (resource === 'journal') {
          return jsonResponse(makeJournalPage(runId, []))
        }
        if (resource === 'graph-preview') {
          return jsonResponse({
            status: 'ok',
            graph: {
              graph_attrs: {},
              nodes: [
                { id: 'start', label: 'Start', shape: 'Mdiamond' },
                { id: 'done', label: 'Done', shape: 'Msquare' },
              ],
              edges: [
                { from: 'start', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              ],
            },
            diagnostics: [],
            errors: [],
          })
        }
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Failure')).toBeVisible()
      expect(runList().getByText('Lineage')).toBeVisible()
    })

    await user.click(screen.getAllByTestId('run-history-row')[0]!)
    await openRunFacts()

    await waitFor(() => {
      expect(screen.getByTestId('run-status-outcome-reason')).toHaveTextContent('Release gate rejected')
    })
    // A completed run that reached a failure exit reads as its result, not as a success.
    expect(screen.getByTestId('run-header-status')).toHaveTextContent('Rejected')
    expect(screen.getByTestId('run-header-status')).toHaveAttribute('data-tone', 'destructive')
    expect(screen.getByTestId('run-header-facts')).not.toHaveTextContent(/[0-9a-f]{7}$/)
    expect(screen.queryByTestId('run-output-commit')).not.toBeInTheDocument()
    expect(screen.queryByTestId('run-fact-lineage')).not.toBeInTheDocument()

    await user.click(screen.getAllByTestId('run-history-row')[1]!)
    await openRunFacts()

    await waitFor(() => {
      expect(screen.getByTestId('run-header-title')).toHaveTextContent('Lineage')
    })
    expect(screen.getByTestId('run-fact-directory')).toHaveTextContent('/srv/spark/worktrees/run-lineage')
    expect(screen.getByTestId('run-fact-lineage')).toHaveTextContent('Continued from run-source @ review')
    expect(screen.getByTestId('run-fact-lineage')).toHaveTextContent('Parent run-parent @ child_flow')
    expect(screen.getByTestId('run-fact-lineage')).toHaveTextContent('Root run-root')
    expect(screen.getByTestId('run-fact-lineage')).toHaveTextContent('Child invocation #2')
    expect(screen.queryByTestId('run-status-outcome-reason')).not.toBeInTheDocument()
  })

  it('converges the selected run summary, activity surface, and list row on authoritative run detail state', async () => {
    const staleRun = makeRun({
      run_id: 'run-stale-status',
      flow_name: 'selected.dot',
      status: 'running',
      outcome: null,
      ended_at: null,
      last_error: '',
      project_path: '/tmp/project-one',
    })

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [staleRun] })
      }
      if (url.includes('/attractor/pipelines/run-stale-status/checkpoint')) {
        return jsonResponse({
          pipeline_id: 'run-stale-status',
          checkpoint: {
            current_node: 'done',
            completed_nodes: ['prepare'],
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-stale-status/context')) {
        return jsonResponse({
          pipeline_id: 'run-stale-status',
          context: { active_item: 'REQ-001' },
        })
      }
      if (url.includes('/attractor/pipelines/run-stale-status/artifacts')) {
        return jsonResponse({
          pipeline_id: 'run-stale-status',
          artifacts: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-stale-status/graph-preview')) {
        return jsonResponse({
          status: 'ok',
          graph: {
            graph_attrs: {},
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-stale-status/questions')) {
        return jsonResponse({
          pipeline_id: 'run-stale-status',
          questions: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-stale-status/journal')) {
        return jsonResponse(makeJournalPage('run-stale-status', []))
      }
        if (url.endsWith('/attractor/pipelines/run-stale-status')) {
          return jsonResponse({
            pipeline_id: 'run-stale-status',
            run_id: 'run-stale-status',
            status: 'completed',
          outcome: 'success',
          outcome_reason_code: null,
          outcome_reason_message: null,
          flow_name: 'selected.dot',
          working_directory: '/tmp/project-one/workdir',
          project_path: '/tmp/project-one',
          git_branch: 'main',
          git_commit: 'abcdef0',
          spec_id: null,
          plan_id: null,
          model: 'gpt-5.3-codex-spark',
          started_at: '2026-03-22T00:00:00Z',
            ended_at: '2026-03-22T00:05:00Z',
            last_error: '',
            token_usage: 1234,
            completed_nodes: ['start', 'done'],
            progress: {
              current_node: 'done',
              completed_count: 2,
            },
            continued_from_run_id: null,
            continued_from_node: null,
            continued_from_flow_mode: null,
          continued_from_flow_name: null,
        })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    class ConvergingEventSource {
      static readonly CONNECTING = 0
      static readonly OPEN = 1
      static readonly CLOSED = 2
      readonly url: string
      readyState = ConvergingEventSource.OPEN
      onopen: ((event: Event) => void) | null = null
      onmessage: ((event: MessageEvent<string>) => void) | null = null
      onerror: ((event: Event) => void) | null = null

      constructor(url: string | URL) {
        this.url = String(url)
        eventSources.push(this)
      }

      emit(payload: unknown) {
        this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(payload) }))
      }

      close() {
        this.readyState = ConvergingEventSource.CLOSED
      }
    }
    const eventSources: ConvergingEventSource[] = []
    const runsListSource = () => (
      eventSources.find((source) => source.url.includes('/workspace/api/live/events')) ?? null
    )
    vi.stubGlobal('EventSource', ConvergingEventSource as unknown as typeof EventSource)

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    await user.click(screen.getByTestId('run-history-row'))

    await waitFor(() => {
      expect(screen.getByTestId('run-header-status')).toHaveTextContent('Completed')
    })


    act(() => {
      runsListSource()?.emit({
        type: 'run.upsert',
        resource: { kind: 'runs_overview', id: null },
        payload: {
          run: {
            ...staleRun,
            status: 'completed',
            outcome: 'success',
            ended_at: '2026-03-22T00:05:00Z',
          },
        },
      })
    })

    await waitFor(() => {
      expect(screen.queryByTestId('run-history-row-status')).not.toBeInTheDocument()
    })
  })

  it('applies live status and outcome upserts to the selected run summary', async () => {
    const selectedRun = makeRun({
      run_id: 'run-live-status',
      flow_name: 'selected.dot',
      status: 'running',
      outcome: null,
      ended_at: null,
      project_path: '/tmp/project-one',
    })

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [selectedRun] })
      }
      if (url.includes('/attractor/pipelines/run-live-status/checkpoint')) {
        return jsonResponse({
          pipeline_id: 'run-live-status',
          checkpoint: {
            current_node: 'review',
            completed_nodes: ['prepare'],
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-live-status/context')) {
        return jsonResponse({
          pipeline_id: 'run-live-status',
          context: { active_item: 'REQ-001' },
        })
      }
      if (url.includes('/attractor/pipelines/run-live-status/artifacts')) {
        return jsonResponse({
          pipeline_id: 'run-live-status',
          artifacts: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-live-status/graph-preview')) {
        return jsonResponse({
          status: 'ok',
          graph: {
            graph_attrs: {},
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'review', label: 'Review', shape: 'box' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'review', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              { from: 'review', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-live-status/questions')) {
        return jsonResponse({
          pipeline_id: 'run-live-status',
          questions: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-live-status/journal')) {
        return jsonResponse(makeJournalPage('run-live-status', []))
      }
      if (url.endsWith('/attractor/pipelines/run-live-status')) {
        return jsonResponse({
          pipeline_id: 'run-live-status',
          ...selectedRun,
          completed_nodes: ['prepare'],
          progress: {
            current_node: 'review',
            completed_count: 1,
          },
        })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    const { latestSourceMatching } = installControllableEventSource()

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    await user.click(screen.getByTestId('run-history-row'))

    await waitFor(() => {
      expect(screen.getByTestId('run-header-status')).toHaveTextContent('Running')
    })

    Object.assign(selectedRun, { status: 'completed', outcome: 'failure', outcome_reason_code: 'live_failure', outcome_reason_message: 'Live gate failed', ended_at: '2026-03-22T00:06:00Z', last_error: 'Live gate failed' })
    act(() => {
      latestSourceMatching('/workspace/api/live/events')?.emit({
        type: 'run.upsert',
        resource: { kind: 'runs_overview', id: null },
        payload: {
          run: {
            ...selectedRun,
            status: 'completed',
            outcome: 'failure',
            outcome_reason_code: 'live_failure',
            outcome_reason_message: 'Live gate failed',
            ended_at: '2026-03-22T00:06:00Z',
            last_error: 'Live gate failed',
          },
        },
      })
    })

    await waitFor(() => {
      expect(screen.getByTestId('run-header-status')).toHaveTextContent('Live failure')
    })
    await openRunFacts()
    expect(screen.getByTestId('run-status-outcome-reason')).toHaveTextContent('Live gate failed')
    // A failure exit is not a success: the selector names it.
    expect(screen.getByTestId('run-history-row-status')).toHaveTextContent('Live failure')
  })

  it('opens one runs-list stream and one selected-run stream while a run is selected', async () => {
    const selectedRun = makeRun({
      run_id: 'run-stream-count',
      flow_name: 'selected.dot',
      status: 'running',
      ended_at: null,
      project_path: '/tmp/project-one',
    })

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [selectedRun] })
      }
      if (url.includes('/attractor/pipelines/run-stream-count/checkpoint')) {
        return jsonResponse({
          pipeline_id: 'run-stream-count',
          checkpoint: {
            current_node: 'validate',
            completed_nodes: ['prepare'],
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-stream-count/context')) {
        return jsonResponse({
          pipeline_id: 'run-stream-count',
          context: { active_item: 'REQ-001' },
        })
      }
      if (url.includes('/attractor/pipelines/run-stream-count/artifacts')) {
        return jsonResponse({
          pipeline_id: 'run-stream-count',
          artifacts: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-stream-count/graph-preview')) {
        return jsonResponse({
          status: 'ok',
          graph: {
            graph_attrs: {},
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'validate', label: 'Validate', shape: 'box' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'validate', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              { from: 'validate', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-stream-count/questions')) {
        return jsonResponse({
          pipeline_id: 'run-stream-count',
          questions: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-stream-count/journal')) {
        return jsonResponse(makeJournalPage('run-stream-count', []))
      }
      if (url.endsWith('/attractor/pipelines/run-stream-count')) {
        return jsonResponse({
          pipeline_id: 'run-stream-count',
          run_id: 'run-stream-count',
          status: 'running',
          outcome: null,
          outcome_reason_code: null,
          outcome_reason_message: null,
          flow_name: 'selected.dot',
          working_directory: '/tmp/project-one/workdir',
          project_path: '/tmp/project-one',
          git_branch: 'main',
          git_commit: 'abcdef0',
          spec_id: null,
          plan_id: null,
          model: 'gpt-5.4',
          started_at: '2026-03-22T00:00:00Z',
          ended_at: null,
          last_error: '',
          token_usage: 1234,
          completed_nodes: ['prepare'],
          progress: {
            current_node: 'validate',
            completed_count: 1,
          },
          continued_from_run_id: null,
          continued_from_node: null,
          continued_from_flow_mode: null,
          continued_from_flow_name: null,
        })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    const openedUrls: string[] = []
    class CountingEventSource {
      static readonly CONNECTING = 0
      static readonly OPEN = 1
      static readonly CLOSED = 2
      readonly url: string
      readyState = CountingEventSource.OPEN
      onopen: ((event: Event) => void) | null = null
      onmessage: ((event: MessageEvent<string>) => void) | null = null
      onerror: ((event: Event) => void) | null = null

      constructor(url: string | URL) {
        this.url = String(url)
        openedUrls.push(this.url)
      }

      close() {
        this.readyState = CountingEventSource.CLOSED
      }
    }
    vi.stubGlobal('EventSource', CountingEventSource as unknown as typeof EventSource)

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    await user.click(screen.getByTestId('run-history-row'))

    await waitFor(() => {
      expect(screen.getByTestId('run-summary-panel')).toBeVisible()
    })

    expect(openedUrls.filter((url) => url.includes('/workspace/api/live/events')).length).toBeGreaterThanOrEqual(2)
    expect(openedUrls.at(-1)).toContain('run_id=run-stream-count')
    expect(openedUrls.at(-1)).toContain('run_sequence=0')
  })

  it('applies live token telemetry from runs-list upserts to the selected run summary', async () => {
    const selectedRun = makeRun({
      run_id: 'run-live-usage',
      flow_name: 'selected.dot',
      status: 'running',
      outcome: null,
      ended_at: null,
      token_usage: null,
      token_usage_breakdown: null,
      estimated_model_cost: null,
      project_path: '/tmp/project-one',
      current_node: 'review',
    })

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [selectedRun] })
      }
      if (url.includes('/attractor/pipelines/run-live-usage/checkpoint')) {
        return jsonResponse({
          pipeline_id: 'run-live-usage',
          checkpoint: {
            current_node: 'review',
            completed_nodes: ['start'],
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-live-usage/context')) {
        return jsonResponse({
          pipeline_id: 'run-live-usage',
          context: {},
        })
      }
      if (url.includes('/attractor/pipelines/run-live-usage/artifacts')) {
        return jsonResponse({
          pipeline_id: 'run-live-usage',
          artifacts: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-live-usage/graph-preview')) {
        return jsonResponse({
          status: 'ok',
          graph: {
            graph_attrs: {},
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'review', label: 'Review', shape: 'box' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'review', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              { from: 'review', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-live-usage/questions')) {
        return jsonResponse({
          pipeline_id: 'run-live-usage',
          questions: [],
        })
      }
      if (url.endsWith('/attractor/pipelines/run-live-usage')) {
        return jsonResponse({
          pipeline_id: 'run-live-usage',
          ...selectedRun,
          completed_nodes: ['start'],
          progress: {
            current_node: 'review',
            completed_count: 1,
          },
        })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    const { latestSourceMatching } = installControllableEventSource()

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    await user.click(screen.getByTestId('run-history-row'))
    await openRunFacts()

    await waitFor(() => {
      expect(screen.getByTestId('run-fact-cost')).toHaveTextContent('—')
    })

    act(() => {
      latestSourceMatching('/workspace/api/live/events')?.emit({
        type: 'run.upsert',
        resource: { kind: 'runs_overview', id: null },
        payload: {
          run: {
            ...selectedRun,
            token_usage: 36,
            token_usage_breakdown: {
              input_tokens: 23,
              cached_input_tokens: 3,
            output_tokens: 13,
            total_tokens: 36,
            by_model: {
              'gpt-5.4': {
                input_tokens: 15,
                cached_input_tokens: 3,
                output_tokens: 9,
                total_tokens: 24,
              },
              'gpt-5.3-codex-spark': {
                input_tokens: 8,
                cached_input_tokens: 0,
                output_tokens: 4,
                total_tokens: 12,
              },
            },
          },
          estimated_model_cost: {
            currency: 'USD',
            amount: 0.000166,
            status: 'partial_unpriced',
            unpriced_models: ['gpt-5.3-codex-spark'],
            by_model: {
              'gpt-5.4': {
                currency: 'USD',
                amount: 0.000166,
                status: 'estimated',
              },
              'gpt-5.3-codex-spark': {
                currency: 'USD',
                amount: null,
                status: 'unpriced',
              },
            },
          },
          },
        },
      })
    })

    await waitFor(() => {
      expect(screen.getByTestId('run-fact-cost')).toHaveTextContent('$0.000166')
    })
    expect(screen.getByTestId('run-fact-cost')).toHaveTextContent(
      'Unpriced models excluded from the subtotal: gpt-5.3-codex-spark',
    )
    expect(screen.getByTestId('run-fact-tokens')).toHaveTextContent('36 (23 in, 3 cached, 13 out)')
    expect(screen.getByTestId('run-header-facts')).toHaveTextContent('36 tokens')
    const modelRows = screen.getAllByTestId('run-fact-model-usage')
    expect(modelRows).toHaveLength(2)
    expect(modelRows[0]).toHaveTextContent('gpt-5.4')
    expect(modelRows[0]).toHaveTextContent('24 (15 in, 3 cached, 9 out)')
    expect(modelRows[1]).toHaveTextContent('gpt-5.3-codex-spark')
    expect(modelRows[1]).toHaveTextContent('12 (8 in, 0 cached, 4 out) · unpriced')

    // Requests that reported no usage keep every total from reading as complete.
    act(() => {
      latestSourceMatching('/workspace/api/live/events')?.emit({
        type: 'run.upsert',
        resource: { kind: 'runs_overview', id: null },
        payload: {
          run: {
            ...selectedRun,
            token_usage: 36,
            token_usage_breakdown: {
              input_tokens: 23, cached_input_tokens: 3, output_tokens: 13, total_tokens: 36, by_model: {},
              coverage: 'partial', requests_without_usage: 2,
            },
          },
        },
      })
    })
    await waitFor(() => {
      expect(screen.getByTestId('run-header-facts')).toHaveTextContent('36 tokens (partial)')
    })
    expect(screen.getByTestId('run-fact-tokens')).toHaveTextContent('36 (23 in, 3 cached, 13 out) · partial: 2 requests reported no usage')
  })

  it('keeps selected-run detail fetches scoped to run id changes instead of same-run stream updates', async () => {
    const selectedRun = makeRun({
      run_id: 'run-refetch-selected',
      flow_name: 'selected.dot',
      status: 'running',
      outcome: null,
      ended_at: null,
      project_path: '/tmp/project-one',
    })
    const otherRun = makeRun({
      run_id: 'run-refetch-other',
      flow_name: 'other.dot',
      status: 'running',
      outcome: null,
      ended_at: null,
      project_path: '/tmp/project-one',
    })
    const runsById = {
      [selectedRun.run_id]: selectedRun,
      [otherRun.run_id]: otherRun,
    }
    const currentNodeByRunId = {
      [selectedRun.run_id]: 'validate',
      [otherRun.run_id]: 'review',
    }
    const detailResources = ['checkpoint', 'context', 'artifacts', 'questions'] as const

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [selectedRun, otherRun] })
      }
      const pipelineStatusMatch = url.match(/\/attractor\/pipelines\/([^/?#]+)$/)
      const pipelineStatusRunId = pipelineStatusMatch?.[1] ? decodeURIComponent(pipelineStatusMatch[1]) : null
      if (pipelineStatusRunId && pipelineStatusRunId in runsById) {
        const run = runsById[pipelineStatusRunId as keyof typeof runsById]
        const currentNode = currentNodeByRunId[pipelineStatusRunId as keyof typeof currentNodeByRunId]
        return jsonResponse({
          pipeline_id: run.run_id,
          run_id: run.run_id,
          flow_name: run.flow_name,
          status: run.status,
          outcome: run.outcome,
          outcome_reason_code: null,
          outcome_reason_message: null,
          working_directory: run.working_directory,
          project_path: run.project_path,
          git_branch: run.git_branch,
          git_commit: run.git_commit,
          spec_id: null,
          plan_id: null,
          model: run.model,
          started_at: run.started_at,
          ended_at: run.ended_at,
          last_error: run.last_error ?? '',
          token_usage: run.token_usage,
          completed_nodes: ['prepare'],
          progress: {
            current_node: currentNode,
            completed_count: 1,
          },
          continued_from_run_id: null,
          continued_from_node: null,
          continued_from_flow_mode: null,
          continued_from_flow_name: null,
        })
      }
      const pipelineMatch = url.match(/\/attractor\/pipelines\/([^/]+)\/([^/?#]+)/)
      const runId = pipelineMatch?.[1] ? decodeURIComponent(pipelineMatch[1]) : null
      const resource = pipelineMatch?.[2] ?? null
      if (runId && runId in runsById) {
        if (resource === 'checkpoint') {
          return jsonResponse({
            pipeline_id: runId,
            checkpoint: {
              current_node: currentNodeByRunId[runId as keyof typeof currentNodeByRunId],
              completed_nodes: ['prepare'],
            },
          })
        }
        if (resource === 'context') {
          return jsonResponse({
            pipeline_id: runId,
            context: { active_item: `REQ-${runId}` },
          })
        }
        if (resource === 'artifacts') {
          return jsonResponse({
            pipeline_id: runId,
            artifacts: [],
          })
        }
        if (resource === 'graph-preview') {
          return jsonResponse({
            status: 'ok',
            graph: {
              graph_attrs: {},
              nodes: [
                { id: 'start', label: 'Start', shape: 'Mdiamond' },
                { id: 'work', label: 'Work', shape: 'box' },
                { id: 'done', label: 'Done', shape: 'Msquare' },
              ],
              edges: [
                { from: 'start', to: 'work', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
                { from: 'work', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              ],
            },
            diagnostics: [],
            errors: [],
          })
        }
        if (resource === 'questions') {
          return jsonResponse({
            pipeline_id: runId,
            questions: [],
          })
        }
        if (resource === 'journal') {
          return jsonResponse(makeJournalPage(runId, []))
        }
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    const { latestSourceMatching } = installControllableEventSource()
    const countDetailFetches = (runId: string, resource: typeof detailResources[number]) => (
      fetchMock.mock.calls.filter(([request, init]) => {
        const method = init?.method ?? 'GET'
        return method === 'GET'
          && resolveRequestUrl(request as RequestInfo | URL).includes(`/attractor/pipelines/${encodeURIComponent(runId)}/${resource}`)
      }).length
    )

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    const selectedRunCard = runList().getByText('Selected').closest('[data-testid="run-history-row"]')
    expect(selectedRunCard).toBeTruthy()
    await user.click(selectedRunCard!)

    await waitFor(() => {
      expect(screen.getByTestId('run-summary-panel')).toBeVisible()
      expect(latestSourceMatching('/workspace/api/live/events')?.url).toContain(`run_id=${selectedRun.run_id}`)
      expect(latestSourceMatching('/workspace/api/live/events')?.url).toContain('run_sequence=0')
    })

    detailResources.forEach((resource) => {
      expect(countDetailFetches(selectedRun.run_id, resource)).toBe(1)
    })

    const selectedRunSource = latestSourceMatching('/workspace/api/live/events')
    expect(selectedRunSource).toBeTruthy()

    act(() => {
      selectedRunSource?.open()
      selectedRunSource?.emit({
        type: 'run.journal_entry',
        resource: { kind: 'run', id: selectedRun.run_id },
        cursor: { kind: 'run_sequence', value: 1 },
        payload: {
          type: 'StageStarted',
          sequence: 1,
          emitted_at: '2026-03-22T00:02:00Z',
          node_id: 'work',
          index: 2,
        },
      })
      selectedRunSource?.emit({
        type: 'run.journal_entry',
        resource: { kind: 'run', id: selectedRun.run_id },
        payload: {
          type: 'state',
          node: 'done',
          status: 'running',
        },
      })
    })

    await waitFor(() => {
      expect(selectSelectedRunSession(useStore.getState())?.record?.current_node).toBe('done')
    })

    expect(latestSourceMatching('/workspace/api/live/events')).toBe(selectedRunSource)

    detailResources.forEach((resource) => {
      expect(countDetailFetches(selectedRun.run_id, resource)).toBe(1)
    })

    const otherRunCard = runList().getByText('Other').closest('[data-testid="run-history-row"]')
    expect(otherRunCard).toBeTruthy()
    await user.click(otherRunCard!)

    await waitFor(() => {
      expect(latestSourceMatching('/workspace/api/live/events')?.url).toContain(`run_id=${otherRun.run_id}`)
      expect(selectSelectedRunId(useStore.getState())).toBe(otherRun.run_id)
    })

    detailResources.forEach((resource) => {
      expect(countDetailFetches(otherRun.run_id, resource)).toBe(1)
    })
  })

  it('reconnects the runs list and selected run transports from the global reconnect control, and says when Spark can\'t be reached', async () => {
    const selectedRun = makeRun({
      run_id: 'run-reconnect',
      flow_name: 'selected.dot',
      status: 'running',
      outcome: null,
      ended_at: null,
      project_path: '/tmp/project-one',
    })
    const pipelineStatusUrl = '/attractor/pipelines/run-reconnect'
    const scopedRunsUrl = '/attractor/runs'
    const liveEventsUrl = '/workspace/api/live/events'

    let reachable = true
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (!reachable) throw new TypeError('Failed to fetch')
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.includes(scopedRunsUrl)) {
        return jsonResponse({ runs: [selectedRun] })
      }
      if (url.includes('/attractor/pipelines/run-reconnect/checkpoint')) {
        return jsonResponse({
          pipeline_id: 'run-reconnect',
          checkpoint: {
            current_node: 'validate',
            completed_nodes: ['prepare'],
          },
        })
      }
      if (url.includes('/attractor/pipelines/run-reconnect/context')) {
        return jsonResponse({
          pipeline_id: 'run-reconnect',
          context: { active_item: 'REQ-001' },
        })
      }
      if (url.includes('/attractor/pipelines/run-reconnect/artifacts')) {
        return jsonResponse({
          pipeline_id: 'run-reconnect',
          artifacts: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-reconnect/graph-preview')) {
        return jsonResponse({
          status: 'ok',
          graph: {
            graph_attrs: {},
            nodes: [
              { id: 'start', label: 'Start', shape: 'Mdiamond' },
              { id: 'validate', label: 'Validate', shape: 'box' },
              { id: 'done', label: 'Done', shape: 'Msquare' },
            ],
            edges: [
              { from: 'start', to: 'validate', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              { from: 'validate', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
            ],
          },
          diagnostics: [],
          errors: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-reconnect/questions')) {
        return jsonResponse({
          pipeline_id: 'run-reconnect',
          questions: [],
        })
      }
      if (url.includes('/attractor/pipelines/run-reconnect/journal')) {
        return jsonResponse(makeJournalPage('run-reconnect', []))
      }
      if (url.endsWith(pipelineStatusUrl)) {
        return jsonResponse({
          pipeline_id: 'run-reconnect',
          run_id: 'run-reconnect',
          status: 'running',
          outcome: null,
          outcome_reason_code: null,
          outcome_reason_message: null,
          flow_name: 'selected.dot',
          working_directory: '/tmp/project-one/workdir',
          project_path: '/tmp/project-one',
          git_branch: 'main',
          git_commit: 'abcdef0',
          spec_id: null,
          plan_id: null,
          model: 'gpt-5.4',
          started_at: '2026-03-22T00:00:00Z',
          ended_at: null,
          last_error: '',
          token_usage: 1234,
          completed_nodes: ['prepare'],
          progress: {
            current_node: 'validate',
            completed_count: 1,
          },
          continued_from_run_id: null,
          continued_from_node: null,
          continued_from_flow_mode: null,
          continued_from_flow_name: null,
        })
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    const { latestSourceMatching, sourcesMatching } = installControllableEventSource()

    const countGetRequests = (predicate: (url: string) => boolean) => (
      fetchMock.mock.calls.filter(([request, init]) => {
        const method = init?.method ?? 'GET'
        return method === 'GET' && predicate(resolveRequestUrl(request as RequestInfo | URL))
      }).length
    )

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    await user.click(screen.getByTestId('run-history-row'))

    await waitFor(() => {
      expect(screen.getByTestId('run-summary-panel')).toBeVisible()
      expect(latestSourceMatching(liveEventsUrl)?.url).toContain('run_id=run-reconnect')
      expect(latestSourceMatching(liveEventsUrl)?.url).toContain('run_sequence=0')
    })

    const initialRunsFetchCount = countGetRequests((url) => url.includes(scopedRunsUrl))
    const initialPipelineFetchCount = countGetRequests((url) => url.endsWith(pipelineStatusUrl))
    const initialLiveSourceCount = sourcesMatching(liveEventsUrl).length
    const initialPipelineSource = latestSourceMatching(liveEventsUrl)

    act(() => {
      useStore.getState().updateRunDetailSession('run-reconnect', {
        statusSync: 'degraded',
        statusError: 'Live updates for this run stopped; what you see may be out of date.',
      })
    })

    await waitFor(() => {
      expect(screen.getByTestId('runs-transport-reconnect-banner')).toBeVisible()
    })

    await user.click(screen.getByTestId('runs-transport-reconnect-button'))

    await waitFor(() => {
      expect(countGetRequests((url) => url.includes(scopedRunsUrl))).toBe(initialRunsFetchCount + 1)
      expect(countGetRequests((url) => url.endsWith(pipelineStatusUrl))).toBe(initialPipelineFetchCount + 1)
      expect(sourcesMatching(liveEventsUrl).length).toBeGreaterThan(initialLiveSourceCount)
      expect(latestSourceMatching(liveEventsUrl)).not.toBe(initialPipelineSource)
      expect(latestSourceMatching(liveEventsUrl)?.url).toContain('run_id=run-reconnect')
      expect(latestSourceMatching(liveEventsUrl)?.url).toContain('run_sequence=0')
    })

    const reconnectedPipelineSource = latestSourceMatching(liveEventsUrl)
    expect(reconnectedPipelineSource).not.toBe(initialPipelineSource)

    act(() => {
      reconnectedPipelineSource?.open()
    })

    await waitFor(() => {
      expect(screen.queryByTestId('runs-transport-reconnect-banner')).not.toBeInTheDocument()
    })

    // Spark goes away: once the stream fails to come back, the list says it shows the last runs it
    // knew and the run says its live updates stopped, until the stream is back.
    reachable = false
    const lostSource = latestSourceMatching(liveEventsUrl)
    act(() => lostSource?.fail())
    await waitFor(() => expect(latestSourceMatching(liveEventsUrl)).not.toBe(lostSource))
    act(() => latestSourceMatching(liveEventsUrl)?.fail())
    await waitFor(() => {
      expect(screen.getByTestId('run-list-error')).toHaveTextContent('Couldn’t reach Spark; showing the last known runs.')
      expect(screen.getByTestId('runs-transport-reconnect-banner')).toBeVisible()
    })
    expect(screen.getByTestId('run-history-row')).toBeVisible()

    reachable = true
    const failedSource = latestSourceMatching(liveEventsUrl)
    await waitFor(() => expect(latestSourceMatching(liveEventsUrl)).not.toBe(failedSource))
    const backSource = latestSourceMatching(liveEventsUrl)
    act(() => backSource?.open())
    await waitFor(() => expect(latestSourceMatching(liveEventsUrl)).not.toBe(backSource))
    act(() => latestSourceMatching(liveEventsUrl)?.open())
    await waitFor(() => {
      expect(screen.queryByTestId('run-list-error')).not.toBeInTheDocument()
      expect(screen.queryByTestId('runs-transport-reconnect-banner')).not.toBeInTheDocument()
    })
  })

  it('hydrates durable journal history, shows child events in the raw journal, and deduplicates reconnects and reselects', async () => {
    const selectedRun = makeRun({
      run_id: 'run-history-replay',
      flow_name: 'selected.dot',
      status: 'completed',
      outcome: 'success',
      project_path: '/tmp/project-one',
      ended_at: '2026-03-22T00:05:00Z',
    })
    const otherRun = makeRun({
      run_id: 'run-history-secondary',
      flow_name: 'other.dot',
      status: 'completed',
      outcome: 'success',
      project_path: '/tmp/project-one',
      ended_at: '2026-03-22T00:06:00Z',
    })
    const runsById = {
      [selectedRun.run_id]: selectedRun,
      [otherRun.run_id]: otherRun,
    }
    const selectedRunJournalEntries = [
      makeJournalEntry(
        3,
        {
          type: 'StageCompleted',
          outcome: 'completed',
          decision: 'done',
          sequence: 3,
          emitted_at: '2026-03-22T00:04:00Z',
          node_id: 'plan_current',
          index: 2,
          source_scope: 'child',
          source_parent_node_id: 'run_milestone',
          source_flow_name: 'implement-milestone.dot',
        },
        {
          kind: 'stage',
          summary: 'Child flow implement-milestone.dot via run_milestone: Stage plan_current completed',
        },
      ),
      makeJournalEntry(
        2,
        {
          type: 'StageStarted',
          sequence: 2,
          emitted_at: '2026-03-22T00:03:00Z',
          node_id: 'plan_current',
          index: 2,
          source_scope: 'child',
          source_parent_node_id: 'run_milestone',
          source_flow_name: 'implement-milestone.dot',
        },
        {
          kind: 'stage',
          summary: 'Child flow implement-milestone.dot via run_milestone: Stage plan_current started',
        },
      ),
      makeJournalEntry(
        1,
        {
          type: 'StageCompleted',
          outcome: 'completed',
          decision: 'done',
          sequence: 1,
          emitted_at: '2026-03-22T00:02:00Z',
          node_id: 'prepare',
          index: 1,
          source_scope: 'root',
        },
        {
          kind: 'stage',
          summary: 'Stage prepare completed',
        },
      ),
    ]
    let resolveSelectedRunJournal: ((response: Response) => void) | null = null
    const selectedRunJournalResponse = new Promise<Response>((resolve) => {
      resolveSelectedRunJournal = resolve
    })

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [selectedRun, otherRun] })
      }
      const pipelineStatusMatch = url.match(/\/attractor\/pipelines\/([^/?#]+)$/)
      const pipelineStatusRunId = pipelineStatusMatch?.[1] ? decodeURIComponent(pipelineStatusMatch[1]) : null
      if (pipelineStatusRunId && pipelineStatusRunId in runsById) {
        const run = runsById[pipelineStatusRunId as keyof typeof runsById]
        return jsonResponse({
          pipeline_id: run.run_id,
          run_id: run.run_id,
          flow_name: run.flow_name,
          status: run.status,
          outcome: run.outcome,
          outcome_reason_code: null,
          outcome_reason_message: null,
          working_directory: run.working_directory,
          project_path: run.project_path,
          git_branch: run.git_branch,
          git_commit: run.git_commit,
          spec_id: null,
          plan_id: null,
          model: run.model,
          started_at: run.started_at,
          ended_at: run.ended_at,
          last_error: run.last_error ?? '',
          token_usage: run.token_usage,
          completed_nodes: ['prepare', 'done'],
          progress: {
            current_node: 'done',
            completed_count: 2,
          },
          continued_from_run_id: null,
          continued_from_node: null,
          continued_from_flow_mode: null,
          continued_from_flow_name: null,
        })
      }
      const pipelineMatch = url.match(/\/attractor\/pipelines\/([^/]+)\/([^/?#]+)/)
      const runId = pipelineMatch?.[1] ? decodeURIComponent(pipelineMatch[1]) : null
      const resource = pipelineMatch?.[2] ?? null
      if (runId && runId in runsById) {
        if (resource === 'checkpoint') {
          return jsonResponse({
            pipeline_id: runId,
            checkpoint: {
              current_node: 'done',
              completed_nodes: ['prepare'],
            },
          })
        }
        if (resource === 'context') {
          return jsonResponse({
            pipeline_id: runId,
            context: {},
          })
        }
        if (resource === 'artifacts') {
          return jsonResponse({
            pipeline_id: runId,
            artifacts: [],
          })
        }
        if (resource === 'graph-preview') {
          return jsonResponse({
            status: 'ok',
            graph: {
              graph_attrs: {},
              nodes: [
                { id: 'start', label: 'Start', shape: 'Mdiamond' },
                { id: 'done', label: 'Done', shape: 'Msquare' },
              ],
              edges: [
                { from: 'start', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              ],
            },
            diagnostics: [],
            errors: [],
          })
        }
        if (resource === 'questions') {
          return jsonResponse({
            pipeline_id: runId,
            questions: [],
          })
        }
        if (resource === 'journal') {
          if (runId === selectedRun.run_id) {
            return selectedRunJournalResponse
          }
          return jsonResponse(makeJournalPage(
            runId,
            [],
          ))
        }
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    class ReplayEventSource {
      static readonly CONNECTING = 0
      static readonly OPEN = 1
      static readonly CLOSED = 2
      readonly url: string
      readyState = ReplayEventSource.OPEN
      onopen: ((event: Event) => void) | null = null
      onmessage: ((event: MessageEvent<string>) => void) | null = null
      onerror: ((event: Event) => void) | null = null

      constructor(url: string | URL) {
        this.url = String(url)
        eventSources.push(this)
      }

      emit(payload: unknown) {
        this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(payload) }))
      }

      open() {
        this.onopen?.(new Event('open'))
      }

      close() {
        this.readyState = ReplayEventSource.CLOSED
      }
    }
    const eventSources: ReplayEventSource[] = []
    const runEventSources = () => (
      eventSources.filter((source) => source.url.includes('/workspace/api/live/events') && source.url.includes('run_id='))
    )
    const latestEventSourceForRun = (runId: string) => (
      runEventSources()
        .filter((source) => source.url.includes(`run_id=${encodeURIComponent(runId)}`))
        .at(-1) ?? null
    )
    vi.stubGlobal('EventSource', ReplayEventSource as unknown as typeof EventSource)

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    const selectedRunCard = runList().getByText('Selected').closest('[data-testid="run-history-row"]')
    expect(selectedRunCard).toBeTruthy()
    await user.click(selectedRunCard!)

    await waitFor(() => {
      expect(screen.getByTestId('run-visits-panel')).toBeVisible()
    })
    await user.click(screen.getByTestId('run-journal-toggle'))

    expect(latestEventSourceForRun(selectedRun.run_id)).toBeNull()
    act(() => {
      resolveSelectedRunJournal?.(jsonResponse(makeJournalPage(selectedRun.run_id, selectedRunJournalEntries)))
    })

    await waitFor(() => {
      expect(latestEventSourceForRun(selectedRun.run_id)?.url).toContain(`run_id=${selectedRun.run_id}`)
    })

    const initialReplaySource = latestEventSourceForRun(selectedRun.run_id)
    expect(initialReplaySource).toBeTruthy()
    expect(initialReplaySource?.url).toContain('run_sequence=3')

    await waitFor(() => {
      expect(screen.getAllByTestId('run-journal-row')).toHaveLength(3)
    })
    expect(screen.getAllByTestId('run-journal-row')[1]).toHaveTextContent(
      'Child flow implement-milestone.dot via Run Milestone: Plan Current started',
    )

    const otherRunCard = runList().getByText('Other').closest('[data-testid="run-history-row"]')
    expect(otherRunCard).toBeTruthy()
    await user.click(otherRunCard!)

    await waitFor(() => {
      expect(latestEventSourceForRun(otherRun.run_id)).toBeTruthy()
      expect(initialReplaySource?.readyState).toBe(ReplayEventSource.CLOSED)
    })

    const reselectedRunCard = runList().getByText('Selected').closest('[data-testid="run-history-row"]')
    expect(reselectedRunCard).toBeTruthy()
    await user.click(reselectedRunCard!)

    await waitFor(() => {
      expect(latestEventSourceForRun(selectedRun.run_id)).not.toBe(initialReplaySource)
      expect(screen.getByTestId('run-visits-panel')).toBeVisible()
    })
    await user.click(screen.getByTestId('run-journal-toggle'))

    const replayAfterReselect = latestEventSourceForRun(selectedRun.run_id)
    expect(replayAfterReselect).toBeTruthy()
    expect(replayAfterReselect).not.toBe(initialReplaySource)
    expect(replayAfterReselect?.url).toContain('run_sequence=3')

    act(() => {
      replayAfterReselect!.open()
      replayAfterReselect!.emit({
        type: 'run.journal_entry',
        resource: { kind: 'run', id: selectedRun.run_id },
        payload: {
          type: 'StageCompleted',
          outcome: 'completed',
          decision: 'done',
          sequence: 3,
          emitted_at: '2026-03-22T00:04:00Z',
          node_id: 'plan_current',
          index: 2,
          source_scope: 'child',
          source_parent_node_id: 'run_milestone',
          source_flow_name: 'implement-milestone.dot',
        },
      })
      replayAfterReselect!.emit({
        type: 'run.journal_entry',
        resource: { kind: 'run', id: selectedRun.run_id },
        payload: {
          type: 'StageCompleted',
          outcome: 'completed',
          decision: 'done',
          sequence: 4,
          emitted_at: '2026-03-22T00:05:00Z',
          node_id: 'done',
          index: 3,
        },
      })
    })

    await waitFor(() => {
      expect(screen.getAllByTestId('run-journal-row')).toHaveLength(4)
    })

    expect(
      flattenRunJournalSegments(useRunJournalStore.getState().byRunId[selectedRun.run_id]?.segments ?? [])
        .map(({ sequence }) => sequence),
    ).toEqual([4, 3, 2, 1])

    const timelineSummaries = screen.getAllByTestId('run-journal-row').map((node) => node.lastElementChild?.textContent ?? '')
    expect(timelineSummaries.filter((summary) => summary.includes('Plan Current started'))).toHaveLength(1)
    expect(timelineSummaries.filter((summary) => summary.includes('Plan Current completed'))).toHaveLength(1)
    expect(timelineSummaries).toEqual([
      'Prepare completed',
      'Child flow implement-milestone.dot via Run Milestone: Plan Current started',
      'Child flow implement-milestone.dot via Run Milestone: Plan Current completed',
      'Done completed',
    ])
  })

  it('resyncs node statuses from durable state when the live stream gaps', async () => {
    const selectedRun = makeRun({
      run_id: 'run-live-gap',
      flow_name: 'selected.dot',
      status: 'running',
      outcome: null,
      ended_at: null,
      project_path: '/tmp/project-one',
    })
    let statusFetchCount = 0
    let journalFetchCount = 0

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [selectedRun] })
      }
      if (/\/attractor\/pipelines\/run-live-gap$/.test(url)) {
        statusFetchCount += 1
        return jsonResponse({
          ...selectedRun,
          pipeline_id: selectedRun.run_id,
          completed_nodes: statusFetchCount > 1 ? ['start', 'implement'] : ['start'],
        })
      }
      if (url.includes('/attractor/pipelines/run-live-gap/journal')) {
        journalFetchCount += 1
        return jsonResponse({
          pipeline_id: selectedRun.run_id,
          entries: [],
          oldest_sequence: null,
          newest_sequence: null,
          has_older: false,
        })
      }
      if (url.includes('/attractor/pipelines/run-live-gap/segments')) {
        return jsonResponse({
          pipeline_id: selectedRun.run_id,
          run_id: selectedRun.run_id,
          segments: [],
          newest_sequence: 0,
        })
      }
      return jsonResponse({})
    })

    act(() => {
      useStore.getState().setViewMode('runs')
      useStore.getState().setRunsSelectedRunId('run-live-gap')
    })
    renderRunsWorkspace()

    await waitFor(() => {
      expect(statusFetchCount).toBeGreaterThan(0)
    })
    const statusFetchesBeforeGap = statusFetchCount
    const journalFetchesBeforeGap = journalFetchCount

    const emitEntry = (sequence: number, nodeId: string, type: string) => {
      window.dispatchEvent(new CustomEvent('spark:run-journal-entry', {
        detail: {
          runId: 'run-live-gap',
          entry: {
            type,
            sequence,
            emitted_at: `2026-03-22T00:00:0${sequence}Z`,
            node_id: nodeId,
            index: 2,
            source_scope: 'root',
          },
        },
      }))
    }

    // Contiguous delivery paints the live overlay without any refetch.
    act(() => {
      emitEntry(5, 'evaluate', 'StageStarted')
    })
    expect(selectSelectedRunSession(useStore.getState())?.nodeStatuses.evaluate).toBe('running')
    expect(statusFetchCount).toBe(statusFetchesBeforeGap)

    // A sequence jump means frames were dropped: the stale live overlay is
    // discarded and durable state is refetched.
    act(() => {
      emitEntry(9, 'record', 'StageStarted')
    })
    await waitFor(() => {
      expect(statusFetchCount).toBeGreaterThan(statusFetchesBeforeGap)
      expect(journalFetchCount).toBeGreaterThan(journalFetchesBeforeGap)
    })
    expect(selectSelectedRunSession(useStore.getState())?.nodeStatuses.evaluate).toBeUndefined()

    // A terminal run.upsert is the endgame backstop: even if every journal
    // frame around completion was dropped, the finalize record write forces
    // one last durable refetch.
    const statusFetchesBeforeTerminal = statusFetchCount
    act(() => {
      window.dispatchEvent(new CustomEvent('spark:run-upsert', {
        detail: { run: { ...selectedRun, status: 'completed', outcome: 'success' } },
      }))
    })
    await waitFor(() => {
      expect(statusFetchCount).toBeGreaterThan(statusFetchesBeforeTerminal)
    })
  })

  it('loads older journal pages for the visit list once and keeps exhausted history complete after reselect', async () => {
    const selectedRun = makeRun({
      run_id: 'run-history-exhausted',
      flow_name: 'selected.dot',
      status: 'completed',
      outcome: 'success',
      project_path: '/tmp/project-one',
      ended_at: '2026-03-22T00:05:00Z',
    })
    const otherRun = makeRun({
      run_id: 'run-history-secondary',
      flow_name: 'other.dot',
      status: 'completed',
      outcome: 'success',
      project_path: '/tmp/project-one',
      ended_at: '2026-03-22T00:06:00Z',
    })
    const runsById = {
      [selectedRun.run_id]: selectedRun,
      [otherRun.run_id]: otherRun,
    }
    const latestEntries = [
      makeJournalEntry(
        4,
        {
          type: 'StageCompleted',
          outcome: 'completed',
          decision: 'done',
          sequence: 4,
          emitted_at: '2026-03-22T00:05:00Z',
          node_id: 'done',
          index: 3,
          source_scope: 'root',
        },
        {
          kind: 'stage',
          summary: 'Stage done completed',
        },
      ),
      makeJournalEntry(
        3,
        {
          type: 'StageCompleted',
          outcome: 'completed',
          decision: 'done',
          sequence: 3,
          emitted_at: '2026-03-22T00:04:00Z',
          node_id: 'plan_current',
          index: 2,
          source_scope: 'root',
        },
        {
          kind: 'stage',
          summary: 'Stage plan_current completed',
        },
      ),
    ]
    const olderEntries = [
      makeJournalEntry(
        2,
        {
          type: 'StageStarted',
          sequence: 2,
          emitted_at: '2026-03-22T00:03:00Z',
          node_id: 'plan_current',
          index: 2,
          source_scope: 'root',
        },
        {
          kind: 'stage',
          summary: 'Stage plan_current started',
        },
      ),
      makeJournalEntry(
        1,
        {
          type: 'StageCompleted',
          outcome: 'completed',
          decision: 'done',
          sequence: 1,
          emitted_at: '2026-03-22T00:02:00Z',
          node_id: 'prepare',
          index: 1,
          source_scope: 'root',
        },
        {
          kind: 'stage',
          summary: 'Stage prepare completed',
        },
      ),
    ]
    const journalRequestUrls: string[] = []

    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (method !== 'GET') {
        throw new Error(`Unhandled request: ${method} ${url}`)
      }
      if (url.endsWith('/attractor/runs')) {
        return jsonResponse({ runs: [selectedRun, otherRun] })
      }
      const pipelineStatusMatch = url.match(/\/attractor\/pipelines\/([^/?#]+)$/)
      const pipelineStatusRunId = pipelineStatusMatch?.[1] ? decodeURIComponent(pipelineStatusMatch[1]) : null
      if (pipelineStatusRunId && pipelineStatusRunId in runsById) {
        const run = runsById[pipelineStatusRunId as keyof typeof runsById]
        return jsonResponse({
          pipeline_id: run.run_id,
          run_id: run.run_id,
          flow_name: run.flow_name,
          status: run.status,
          outcome: run.outcome,
          outcome_reason_code: null,
          outcome_reason_message: null,
          working_directory: run.working_directory,
          project_path: run.project_path,
          git_branch: run.git_branch,
          git_commit: run.git_commit,
          spec_id: null,
          plan_id: null,
          model: run.model,
          started_at: run.started_at,
          ended_at: run.ended_at,
          last_error: run.last_error ?? '',
          token_usage: run.token_usage,
          completed_nodes: ['prepare', 'done'],
          progress: {
            current_node: 'done',
            completed_count: 2,
          },
          continued_from_run_id: null,
          continued_from_node: null,
          continued_from_flow_mode: null,
          continued_from_flow_name: null,
        })
      }
      const pipelineMatch = url.match(/\/attractor\/pipelines\/([^/]+)\/([^/?#]+)/)
      const runId = pipelineMatch?.[1] ? decodeURIComponent(pipelineMatch[1]) : null
      const resource = pipelineMatch?.[2] ?? null
      if (runId && runId in runsById) {
        if (resource === 'checkpoint') {
          return jsonResponse({
            pipeline_id: runId,
            checkpoint: {
              current_node: 'done',
              completed_nodes: ['prepare'],
            },
          })
        }
        if (resource === 'context') {
          return jsonResponse({
            pipeline_id: runId,
            context: {},
          })
        }
        if (resource === 'artifacts') {
          return jsonResponse({
            pipeline_id: runId,
            artifacts: [],
          })
        }
        if (resource === 'graph-preview') {
          return jsonResponse({
            status: 'ok',
            graph: {
              graph_attrs: {},
              nodes: [
                { id: 'start', label: 'Start', shape: 'Mdiamond' },
                { id: 'done', label: 'Done', shape: 'Msquare' },
              ],
              edges: [
                { from: 'start', to: 'done', kind: 'route', decision: 'next', description: 'Continue.', label: '' },
              ],
            },
            diagnostics: [],
            errors: [],
          })
        }
        if (resource === 'questions') {
          return jsonResponse({
            pipeline_id: runId,
            questions: [],
          })
        }
        if (resource === 'journal') {
          const requestUrl = new URL(url, 'http://localhost')
          journalRequestUrls.push(requestUrl.toString())
          if (runId === selectedRun.run_id && requestUrl.searchParams.get('before_sequence') === '3') {
            return jsonResponse(makeJournalPage(runId, olderEntries, false))
          }
          return jsonResponse(makeJournalPage(
            runId,
            runId === selectedRun.run_id ? latestEntries : [],
            runId === selectedRun.run_id,
          ))
        }
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
    })

    const user = userEvent.setup()
    renderRunsWorkspace()

    await waitFor(() => {
      expect(runList().getByText('Selected')).toBeVisible()
    })

    const selectedRunCard = runList().getByText('Selected').closest('[data-testid="run-history-row"]')
    expect(selectedRunCard).toBeTruthy()
    await user.click(selectedRunCard!)

    await waitFor(() => {
      expect(screen.getAllByTestId('run-visit-row').map((row) => row.textContent)).toEqual([
        expect.stringContaining('Prepare'),
        expect.stringContaining('Plan Current'),
        expect.stringContaining('Done'),
      ])
    })

    expect(useRunJournalStore.getState().byRunId[selectedRun.run_id]).toMatchObject({
      hasOlder: false,
      oldestSequence: 1,
      newestSequence: 4,
    })

    const otherRunCard = runList().getByText('Other').closest('[data-testid="run-history-row"]')
    expect(otherRunCard).toBeTruthy()
    await user.click(otherRunCard!)

    const reselectedRunCard = runList().getByText('Selected').closest('[data-testid="run-history-row"]')
    expect(reselectedRunCard).toBeTruthy()
    await user.click(reselectedRunCard!)

    await waitFor(() => {
      expect(
        journalRequestUrls.filter((requestUrl) => requestUrl.includes(`/attractor/pipelines/${selectedRun.run_id}/journal?limit=100`)).length,
      ).toBeGreaterThanOrEqual(2)
    })

    await waitFor(() => {
      expect(screen.getAllByTestId('run-visit-row')).toHaveLength(3)
    })

    expect(
      journalRequestUrls.filter((requestUrl) => requestUrl.includes(`/attractor/pipelines/${selectedRun.run_id}/journal?limit=100&before_sequence=3`)),
    ).toHaveLength(1)
    expect(
      flattenRunJournalSegments(useRunJournalStore.getState().byRunId[selectedRun.run_id]?.segments ?? [])
        .map(({ sequence }) => sequence),
    ).toEqual([4, 3, 2, 1])
    expect(useRunJournalStore.getState().byRunId[selectedRun.run_id]).toMatchObject({
      hasOlder: false,
      oldestSequence: 1,
      newestSequence: 4,
    })
  })
  it('says once, with a way to retry, when the run history can\'t load', async () => {
    let available = false
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input)
      if (url.includes('/attractor/runs')) {
        return available ? jsonResponse({ runs: [] }) : new Response('', { status: 503 })
      }
      return jsonResponse({})
    }))
    const user = userEvent.setup()
    renderRunsWorkspace()

    expect(await screen.findByTestId('runs-load-error')).toHaveTextContent('Couldn’t load your runs')
    expect(screen.queryByText('No runs yet')).toBeNull()
    expect(screen.queryByTestId('runs-transport-reconnect-banner')).toBeNull()

    available = true
    await user.click(within(screen.getByTestId('runs-load-error')).getByRole('button', { name: 'Try again' }))
    expect(await screen.findByText('No runs yet')).toBeVisible()
    expect(screen.queryByTestId('runs-load-error')).toBeNull()
  })

  describe('with no run picked', () => {
    const finishedLate = makeRun({ run_id: 'finished-late', flow_name: 'finished-late.dot', started_at: '2026-03-22T00:20:00Z', ended_at: '2026-03-22T00:40:00Z' })
    const finishedEarly = makeRun({ run_id: 'finished-early', flow_name: 'finished-early.dot', status: 'failed', outcome: 'failure', started_at: '2026-03-22T00:30:00Z', ended_at: '2026-03-22T00:35:00Z' })
    const activeOld = makeRun({ run_id: 'active-old', status: 'running', outcome: null, started_at: '2026-03-22T00:00:00Z', ended_at: null })
    const activeNew = makeRun({ run_id: 'active-new', status: 'running', outcome: null, started_at: '2026-03-22T00:10:00Z', ended_at: null })
    const waiting = makeRun({ run_id: 'waiting', status: 'waiting', outcome: null, project_path: '/tmp/project-two', started_at: '2026-03-21T00:00:00Z', ended_at: null })
    const selected = () => selectSelectedRunId(useStore.getState())
    beforeEach(() => {
      vi.mocked(global.fetch).mockImplementation(() => new Promise<Response>(() => {}))
    })

    it('opens a run waiting on you, else the newest active run, else the latest to finish, of those the list shows', () => {
      const state = useStore.getState()
      state.updateRunsListSession({ status: 'ready', fetched: true, projectFilter: '/tmp/project-one', runs: [finishedEarly, finishedLate, activeNew, activeOld, waiting] })
      render(<DialogProvider><RunsPanel /></DialogProvider>)
      // The run waiting in another project is filtered out.
      expect(selected()).toBe('active-new')

      act(() => state.updateRunsListSession({ projectFilter: null }))
      expect(selected()).toBe('active-new')
      act(() => state.setRunsSelectedRunId(null))
      expect(selected()).toBe('waiting')

      act(() => {
        state.updateRunsListSession({ runs: [finishedEarly, finishedLate] })
        state.setRunsSelectedRunId(null)
      })
      expect(selected()).toBe('finished-late')

      // A state filter narrows the choice too, and stays.
      act(() => {
        state.updateRunsListSession({ runs: [finishedEarly, finishedLate, waiting], statusFilter: 'failed' })
        state.setRunsSelectedRunId(null)
      })
      expect(selected()).toBe('finished-early')
      expect(useStore.getState().runsListSession.statusFilter).toBe('failed')
    })

    it('matches runs recorded with a native Windows path to the normalized project filter', () => {
      const state = useStore.getState()
      const windowsRun = makeRun({ run_id: 'windows-run', flow_name: 'windows.dot', project_path: 'C:\\Users\\chris\\repo' })
      state.updateRunsListSession({ status: 'ready', fetched: true, projectFilter: 'C:/Users/chris/repo', runs: [finishedLate, windowsRun] })
      render(<DialogProvider><RunsPanel /></DialogProvider>)
      expect(selected()).toBe('windows-run')
      expect(screen.getAllByTestId('run-history-row')).toHaveLength(1)

      // Picking the run keeps the filter that lists it.
      act(() => state.setRunsSelectedRunId(null))
      act(() => useStore.getState().setRunsSelectedRunId('windows-run'))
      expect(useStore.getState().runsListSession.projectFilter).toBe('C:/Users/chris/repo')
    })

    it('keeps a POSIX run from /tmp/team\\repo out of the /tmp/team/repo filter', () => {
      const state = useStore.getState()
      const slashRun = makeRun({ run_id: 'slash-run', flow_name: 'slash.dot', project_path: '/tmp/team/repo' })
      const backslashRun = makeRun({ run_id: 'backslash-run', flow_name: 'backslash.dot', project_path: '/tmp/team\\repo' })
      state.updateRunsListSession({ status: 'ready', fetched: true, projectFilter: '/tmp/team/repo', runs: [slashRun, backslashRun] })
      render(<DialogProvider><RunsPanel /></DialogProvider>)
      expect(screen.getAllByTestId('run-history-row')).toHaveLength(1)
      expect(selected()).toBe('slash-run')
    })

    it('never replaces a run restored from last time, even while it loads, or one you picked', () => {
      const state = useStore.getState()
      state.updateRunsListSession({ status: 'loading' })
      state.setRunsSelectedRunId('restored')
      render(<DialogProvider><RunsPanel /></DialogProvider>)
      expect(screen.getByTestId('run-selection-restoring-state')).toBeVisible()
      act(() => state.updateRunsListSession({ status: 'ready', fetched: true, runs: [finishedLate, waiting] }))
      expect(selected()).toBe('restored')

      fireEvent.click(runList().getByText('Finished Late'))
      expect(selected()).toBe('finished-late')
      act(() => state.updateRunsListSession({ runs: [activeNew, finishedLate, waiting] }, 'live'))
      expect(selected()).toBe('finished-late')
    })

    it('keeps the state filter when it opens a run listed under it by a record newer than its row', () => {
      const state = useStore.getState()
      state.updateRunsListSession({ status: 'ready', fetched: true, runs: [finishedLate, waiting] })
      // The row still says waiting; the run's own record, updated since, says it runs again.
      state.setRunsSelectedRunId('waiting')
      state.reconcileRunRecord('waiting', 'live', { status: 'running' })
      state.setRunsSelectedRunId(null)
      state.updateRunsListSession({ statusFilter: 'running' })
      render(<DialogProvider><RunsPanel /></DialogProvider>)
      expect(selected()).toBe('waiting')
      expect(useStore.getState().runsListSession.statusFilter).toBe('running')
    })

    it('on a phone, opens on the list; widened, opens the waiting parent a search keeps for its child', () => {
      const parent = makeRun({ run_id: 'parent', flow_name: 'review.dot', status: 'waiting', outcome: null, started_at: '2026-03-22T00:00:00Z', ended_at: null })
      const child = makeRun({ run_id: 'child', flow_name: 'deploy-check.dot', parent_run_id: 'parent', started_at: '2026-03-22T00:01:00Z', ended_at: '2026-03-22T00:02:00Z' })
      const otherWaiting = makeRun({ run_id: 'other-waiting', flow_name: 'triage.dot', status: 'waiting', outcome: null, started_at: '2026-03-22T01:00:00Z', ended_at: null })
      window.innerWidth = 390
      window.dispatchEvent(new Event('resize'))
      try {
        useStore.getState().updateRunsListSession({ status: 'ready', fetched: true, runs: [otherWaiting, child, parent], searchQuery: 'deploy' })
        render(<DialogProvider><RunsPanel /></DialogProvider>)
        expect(selected()).toBeNull()
        expect(screen.getByTestId('run-selection-empty-state')).toHaveTextContent('No run selectedPick a run from the list to see its progress and results.')
        expect(screen.queryByTestId('runs-empty-run-flow-button')).toBeNull()
        // The search finds the finished child, so the list shows its waiting parent under Needs input.
        expect(within(screen.getByTestId('run-list-group-needs-input')).getAllByTestId('run-history-row').map((row) => row.dataset.runId)).toEqual(['parent', 'child'])

        act(() => {
          window.innerWidth = 1400
          window.dispatchEvent(new Event('resize'))
        })
        expect(selected()).toBe('parent')
        expect(useStore.getState().runsListSession.searchQuery).toBe('deploy')

        // A state filter keeps the parent for its child too, and opening the parent keeps the filter.
        act(() => {
          useStore.getState().updateRunsListSession({ searchQuery: '', statusFilter: 'completed' })
          useStore.getState().setRunsSelectedRunId(null)
        })
        expect(selected()).toBe('parent')
        expect(useStore.getState().runsListSession.statusFilter).toBe('completed')
      } finally {
        window.innerWidth = 1024
        window.dispatchEvent(new Event('resize'))
      }
    })

    it('on a phone, a tap on a waiting parent listed under Completed for its child opens it and returns the filter to All', () => {
      const parent = makeRun({ run_id: 'parent', flow_name: 'review.dot', status: 'waiting', outcome: null, ended_at: null })
      const child = makeRun({ run_id: 'child', flow_name: 'deploy-check.dot', parent_run_id: 'parent' })
      window.innerWidth = 390
      window.dispatchEvent(new Event('resize'))
      try {
        useStore.getState().updateRunsListSession({ status: 'ready', fetched: true, runs: [child, parent], statusFilter: 'completed' })
        render(<DialogProvider><RunsPanel /></DialogProvider>)
        const parentRow = runList().getAllByTestId('run-history-row').find((row) => row.dataset.runId === 'parent')
        expect(parentRow).toBeDefined()

        fireEvent.click(parentRow!)
        expect(selected()).toBe('parent')
        expect(useStore.getState().runsListSession.statusFilter).toBeNull()
      } finally {
        window.innerWidth = 1024
        window.dispatchEvent(new Event('resize'))
      }
    })

    it.each([
      ['a failed refresh kept', 'error', () => Promise.resolve(new Response('', { status: 503 }))],
      ['shown while a refresh is out', 'loading', () => new Promise<Response>(() => {})],
    ] as const)('opens a run from the runs %s', async (_, refreshStatus, refresh) => {
      let refreshing = false
      vi.mocked(global.fetch).mockImplementation(async (input) => {
        if (!resolveRequestUrl(input).endsWith('/attractor/runs')) return new Promise<Response>(() => {})
        return refreshing ? refresh() : jsonResponse({ runs: [finishedLate, activeNew] })
      })
      useStore.setState({ viewMode: 'overview' })
      renderRunsWorkspace()
      await waitFor(() => expect(useStore.getState().runsListSession.status).toBe('ready'))
      refreshing = true
      act(() => { window.dispatchEvent(new Event('spark:runs-overview-resync-required')) })
      await waitFor(() => expect(useStore.getState().runsListSession.status).toBe(refreshStatus))

      act(() => useStore.getState().setViewMode('runs'))
      expect(selected()).toBe('active-new')
      expect(runList().getByText('Finished Late')).toBeVisible()
    })

    it('waits for the first list load before opening a run, so a run waiting on you that Spark tells of last still wins', async () => {
      let respond = (_response: Response) => {}
      vi.mocked(global.fetch).mockImplementation((input) => resolveRequestUrl(input).endsWith('/attractor/runs')
        ? new Promise<Response>((resolve) => { respond = resolve })
        : new Promise<Response>(() => {}))
      renderRunsWorkspace()
      // Spark's live snapshot comes one run at a time, newest first.
      for (const run of [finishedLate, activeNew, waiting]) {
        act(() => { window.dispatchEvent(new CustomEvent('spark:run-upsert', { detail: { run } })) })
        expect(selected()).toBeNull()
      }
      await act(async () => respond(jsonResponse({ runs: [finishedLate, activeNew, waiting] })))
      await waitFor(() => expect(selected()).toBe('waiting'))
    })

    it('opens a listed run in place of a linked one that is gone, under its notice, and never asks for it again', async () => {
      // The gone run's stale row, waiting, would otherwise come first.
      const goneRow = makeRun({ run_id: 'gone', flow_name: 'gone.dot', status: 'waiting', outcome: null, ended_at: null })
      const goneRequests = () => vi.mocked(global.fetch).mock.calls.filter(([input]) => resolveRequestUrl(input).includes('/attractor/pipelines/gone')).length
      vi.mocked(global.fetch).mockImplementation(async (input) => {
        const url = resolveRequestUrl(input)
        if (url.endsWith('/attractor/runs')) return jsonResponse({ runs: [goneRow, finishedLate, activeNew] })
        if (url.endsWith('/attractor/pipelines/gone')) return new Response(JSON.stringify({ detail: 'Unknown pipeline' }), { status: 404 })
        return new Promise<Response>(() => {})
      })
      window.history.pushState(null, '', '#/overview')
      window.history.pushState(null, '', '#/runs/gone')
      const start = window.history.length
      render(<DialogProvider><HistoryRoutingController /><WorkspaceLiveEventsController /><RunsSessionController /><RunStream /><RunsPanel /></DialogProvider>)

      await waitFor(() => expect(selected()).toBe('active-new'))
      expect(screen.getByTestId('run-missing')).toHaveTextContent('gone')
      expect(window.location.hash).toBe('#/runs/active-new')
      expect(window.history.length).toBe(start)
      const asked = goneRequests()
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
      expect(goneRequests()).toBe(asked)

      // The link's entry now holds the run opened in its place, so Back leaves Runs.
      act(() => window.history.back())
      await waitFor(() => expect(useStore.getState().viewMode).toBe('overview'))
      expect(goneRequests()).toBe(asked)
    })

    it.each([
      ['opens the most relevant run still there', [finishedLate], 'finished-late'],
      ['settles on the notice when none is left', [], null],
    ] as const)('when listed runs turn out to be gone one after another, %s, opening each only once', async (_, alive, opened) => {
      const goneWaiting = makeRun({ run_id: 'gone-waiting', flow_name: 'gone-waiting.dot', status: 'waiting', outcome: null, ended_at: null })
      const goneActive = makeRun({ run_id: 'gone-active', flow_name: 'gone-active.dot', status: 'running', outcome: null, ended_at: null })
      const asked = (runId: string) => vi.mocked(global.fetch).mock.calls.filter(([input]) => resolveRequestUrl(input).includes(`/attractor/pipelines/${runId}`)).length
      vi.mocked(global.fetch).mockImplementation(async (input) => {
        const url = resolveRequestUrl(input)
        // The server still lists runs it no longer has, as after its history was reset.
        if (url.endsWith('/attractor/runs')) return jsonResponse({ runs: [goneWaiting, goneActive, ...alive] })
        if (/\/attractor\/pipelines\/gone-[a-z]+$/.test(url)) return new Response(JSON.stringify({ detail: 'Unknown pipeline' }), { status: 404 })
        return new Promise<Response>(() => {})
      })
      window.history.pushState(null, '', '#/runs')
      const start = window.history.length
      render(<DialogProvider><HistoryRoutingController /><WorkspaceLiveEventsController /><RunsSessionController /><RunStream /><RunsPanel /></DialogProvider>)

      // The waiting run goes first, then the active one; their rows stay as the list has them.
      await waitFor(() => {
        expect(screen.getByTestId('run-missing')).toHaveTextContent('gone-active')
        expect(selected()).toBe(opened)
      })
      expect(runList().getAllByTestId('run-history-row').map((row) => row.dataset.runId).sort()).toEqual(['gone-active', 'gone-waiting', ...alive.map((run) => run.run_id)].sort())
      const counts = [asked('gone-waiting'), asked('gone-active')]
      expect(counts.every((count) => count > 0)).toBe(true)
      // A refresh lists them again; neither opens again.
      act(() => { window.dispatchEvent(new Event('spark:runs-overview-resync-required')) })
      await waitFor(() => expect(useStore.getState().runsListSession.status).toBe('ready'))
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
      expect([asked('gone-waiting'), asked('gone-active')]).toEqual(counts)
      expect(selected()).toBe(opened)
      expect(window.location.hash).toBe(opened ? `#/runs/${opened}` : '#/runs')
      expect(window.history.length).toBe(start)
    })

    it('opens a run whose ID once returned 404 when Spark tells of it as a new run, and drops its notice', async () => {
      let created = false
      vi.mocked(global.fetch).mockImplementation(async (input) => {
        const url = resolveRequestUrl(input)
        if (url.endsWith('/attractor/runs')) return jsonResponse({ runs: [] })
        if (url.endsWith('/attractor/pipelines/reborn') && !created) return new Response(JSON.stringify({ detail: 'Unknown pipeline' }), { status: 404 })
        return new Promise<Response>(() => {})
      })
      // Restored from last time, before Spark had a run with that ID.
      useStore.getState().setRunsSelectedRunId('reborn')
      renderRunsWorkspace()
      await waitFor(() => expect(screen.getByTestId('run-missing')).toHaveTextContent('reborn'))
      expect(selected()).toBeNull()

      created = true
      act(() => {
        window.dispatchEvent(new CustomEvent('spark:run-upsert', {
          detail: { run: makeRun({ run_id: 'reborn', flow_name: 'reborn.dot', status: 'running', outcome: null, ended_at: null }) },
        }))
      })
      expect(selected()).toBe('reborn')
      expect(screen.queryByTestId('run-missing')).toBeNull()
    })

    it('widened, opens a matching child, not its parent queued behind a lock that the search leaves out', () => {
      const queuedParent = makeRun({
        run_id: 'queued-parent', flow_name: 'review.dot', status: 'queued', outcome: null, started_at: '2026-03-22T01:00:00Z', ended_at: null,
        execution_lock: { scope: 'project', key: 'main', conflict_policy: 'queue', identity: 'project:main', state: 'queued', queue_position: 1 },
      })
      const child = makeRun({ run_id: 'deploy-child', flow_name: 'deploy-check.dot', parent_run_id: 'queued-parent', started_at: '2026-03-22T00:01:00Z', ended_at: '2026-03-22T00:02:00Z' })
      window.innerWidth = 390
      window.dispatchEvent(new Event('resize'))
      try {
        useStore.getState().updateRunsListSession({ status: 'ready', fetched: true, runs: [queuedParent, child], searchQuery: 'deploy' })
        render(<DialogProvider><RunsPanel /></DialogProvider>)
        // A run queued behind a lock is listed in its lock's group, only when it matches; its child is listed on its own.
        expect(runList().getAllByTestId('run-history-row').map((row) => row.dataset.runId)).toEqual(['deploy-child'])

        act(() => {
          window.innerWidth = 1400
          window.dispatchEvent(new Event('resize'))
        })
        expect(selected()).toBe('deploy-child')
        expect(useStore.getState().runsListSession.searchQuery).toBe('deploy')
      } finally {
        window.innerWidth = 1024
        window.dispatchEvent(new Event('resize'))
      }
    })

    it('on a phone, keeps a gone run\'s notice when you leave Runs and come back', async () => {
      vi.mocked(global.fetch).mockImplementation(async (input) => {
        const url = resolveRequestUrl(input)
        if (url.endsWith('/attractor/runs')) return jsonResponse({ runs: [finishedLate, activeNew] })
        if (url.endsWith('/attractor/pipelines/gone')) return new Response(JSON.stringify({ detail: 'Unknown pipeline' }), { status: 404 })
        return new Promise<Response>(() => {})
      })
      window.innerWidth = 390
      window.dispatchEvent(new Event('resize'))
      try {
        useStore.getState().setRunsSelectedRunId('gone')
        renderRunsWorkspace()
        expect(await screen.findByTestId('run-missing')).toHaveTextContent('gone')
        expect(await runList().findByText('Finished Late')).toBeVisible()

        act(() => useStore.getState().setViewMode('overview'))
        act(() => useStore.getState().setViewMode('runs'))
        expect(screen.getByTestId('run-missing')).toHaveTextContent('gone')
        expect(selected()).toBeNull()
      } finally {
        window.innerWidth = 1024
        window.dispatchEvent(new Event('resize'))
      }
    })

    it('adds no history entry for the run it opens, so Back leaves Runs', async () => {
      window.history.pushState(null, '', '#/overview')
      useStore.setState({ viewMode: 'overview' })
      useStore.getState().updateRunsListSession({ status: 'ready', fetched: true, runs: [finishedLate, waiting] })
      render(<DialogProvider><HistoryRoutingController /><RunsPanel /></DialogProvider>)
      const start = window.history.length

      await act(async () => useStore.getState().setViewMode('runs'))
      expect(selected()).toBe('waiting')
      expect(window.location.hash).toBe('#/runs/waiting')
      expect(window.history.length).toBe(start + 1)

      act(() => window.history.back())
      await waitFor(() => expect(useStore.getState().viewMode).toBe('overview'))
    })

    it.each([
      ['the run it opened', 1024, 'waiting'],
      ['the list, on a phone', 390, null],
    ] as const)('adds a history entry for a run you open, so Back returns to %s', async (_, width, opened) => {
      window.innerWidth = width
      window.dispatchEvent(new Event('resize'))
      try {
        window.history.pushState(null, '', '#/runs')
        useStore.getState().updateRunsListSession({ status: 'ready', fetched: true, runs: [finishedLate, waiting] })
        render(<DialogProvider><HistoryRoutingController /><RunsPanel /></DialogProvider>)
        const runsHash = opened ? `#/runs/${opened}` : '#/runs'
        await waitFor(() => expect(window.location.hash).toBe(runsHash))
        const start = window.history.length

        await act(async () => fireEvent.click(runList().getByText('Finished Late')))
        expect(window.location.hash).toBe('#/runs/finished-late')
        expect(window.history.length).toBe(start + 1)

        act(() => window.history.back())
        await waitFor(() => expect(window.location.hash).toBe(runsHash))
        expect(useStore.getState().viewMode).toBe('runs')
        expect(selected()).toBe(opened)
      } finally {
        window.innerWidth = 1024
        window.dispatchEvent(new Event('resize'))
      }
    })

    it('offers to start a run when there are none, and says when the project filter leaves none', () => {
      const state = useStore.getState()
      state.updateRunsListSession({ status: 'ready', fetched: true, runs: [] })
      render(<DialogProvider><RunsPanel /></DialogProvider>)
      expect(screen.getByText('No runs yet')).toBeVisible()
      expect(screen.getByTestId('runs-empty-run-flow-button')).toBeVisible()

      act(() => state.updateRunsListSession({ runs: [waiting], projectFilter: '/tmp/project-one' }))
      expect(selected()).toBeNull()
      expect(screen.getByTestId('run-selection-empty-state')).toHaveTextContent('No runs match the project filter.')
      expect(screen.queryByTestId('runs-empty-run-flow-button')).toBeNull()
    })
  })
})
