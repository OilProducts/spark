import { fireEvent, render, screen, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { useRunTranscriptStore } from '../../state/runTranscriptStore'

import type { RunTranscriptSegment } from '@/lib/api/attractorApi'
import { Transcript } from '@/components/app/transcript/Transcript'
import type { ConversationTimelineEntry } from '@/features/projects/model/types'
import { formatTimestamp } from '../shared'
import { visitToolOutput, visitTranscriptEntries, type RunVisit } from '../visitModel'

const fetchArtifact = vi.hoisted(() => vi.fn(async (_runId: string, _path: string) => 'whole output'))
vi.mock('@/lib/api/attractorApi', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/lib/api/attractorApi')>(),
  fetchPipelineArtifactPreviewValidated: fetchArtifact,
}))

const segment = (overrides: Partial<RunTranscriptSegment>): RunTranscriptSegment => ({
  id: 'segment-1',
  turn_id: 'root:implement:attempt-0',
  order: 1,
  kind: 'assistant_message',
  role: 'assistant',
  status: 'complete',
  timestamp: '2026-07-08T10:00:00Z',
  updated_at: '2026-07-08T10:00:00Z',
  content: 'Done.',
  completed_at: null,
  error: null,
  artifact_id: null,
  phase: null,
  tool_call: null,
  request_user_input: null,
  source: null,
  node_id: 'implement',
  stage_index: 0,
  attempt: 0,
  latest_sequence: 1,
  source_scope: 'root',
  source_flow_name: null,
  source_parent_node_id: null,
  source_run_id: null,
  ...overrides,
})

// The visit only scopes segments to its execution (node, visit, attempt, run).
const visit = { nodeId: 'implement', stageIndex: 0, attempt: 0, runId: 'run-1', parentKey: null } as RunVisit
const entriesOf = (segments: RunTranscriptSegment[]) => visitTranscriptEntries(visit, segments.map((entry, order) => ({ ...entry, order, source_run_id: 'run-1' })))
const RunTranscript = ({ entries, showThinking = false }: { entries: ConversationTimelineEntry[]; showThinking?: boolean }) => (
  <Transcript testIdPrefix="run" turns={false} entries={entries} showThinking={showThinking} formatTimestamp={formatTimestamp} />
)

describe('visitTranscriptEntries', () => {
  it('maps messages, reasoning, tool calls, compaction and warnings onto timeline entries and skips other kinds', () => {
    const entries = entriesOf([
      segment({ id: 's-answer' }),
      segment({ id: 's-thinking', kind: 'reasoning', content: '**Weighing options** details here' }),
      segment({
        id: 's-tool',
        kind: 'tool_call',
        role: 'system',
        tool_call: {
          id: 'call-1',
          kind: 'command_execution',
          status: 'completed',
          title: 'ls -la',
          command: 'ls -la',
          output: 'files',
          output_size: null,
          output_truncated: false,
          file_paths: [],
        },
      }),
      segment({ id: 's-compaction', kind: 'context_compaction', role: 'system', content: '' }),
      segment({ id: 's-warning', kind: 'agent_event', category: 'warning', role: 'system', content: 'API error 529; retrying' }),
      segment({ id: 's-session', kind: 'agent_event', category: 'lifecycle', role: 'system', content: 'session started' }),
      segment({
        id: 's-question',
        kind: 'request_user_input',
        role: 'system',
        request_user_input: { request_id: 'q', status: 'pending', questions: [], answers: {}, submitted_at: null },
      }),
      segment({ id: 's-launch', kind: 'flow_launch', role: 'system', content: '', artifact_id: 'launch-1' }),
      segment({ id: 's-recovery', kind: 'run_recovery', role: 'system', content: '', artifact_id: 'run-recovery-1' }),
    ])
    expect(entries.map((entry) => entry.id)).toEqual(['s-answer', 's-thinking', 's-tool', 's-compaction', 's-warning'])
    expect(entries).toEqual([
      expect.objectContaining({ kind: 'message', role: 'assistant', content: 'Done.' }),
      expect.objectContaining({ kind: 'message', presentation: 'thinking' }),
      expect.objectContaining({ kind: 'tool_call', toolCall: expect.objectContaining({ id: 'call-1', command: 'ls -la' }) }),
      expect.objectContaining({ kind: 'context_compaction', content: 'Context compacted.' }),
      expect.objectContaining({ kind: 'warning', content: 'API error 529; retrying' }),
    ])
    // No turn id, so a run node offers no retry.
    expect(entries[0]).toMatchObject({ turnId: undefined })
  })

  it('renders compaction and warning rows as event lines', () => {
    render(<RunTranscript entries={entriesOf([
      segment({ id: 's-compaction', kind: 'context_compaction', role: 'system', content: 'Context compacted (21.6k \u2192 1.9k tokens).' }),
      segment({ id: 's-warning', kind: 'agent_event', category: 'warning', role: 'system', content: 'Rate limited until 15:00 UTC' }),
    ])} />)
    expect(screen.getByTestId('run-context-compaction-row-s-compaction')).toHaveTextContent('Context compacted (21.6k \u2192 1.9k tokens).')
    expect(screen.getByTestId('run-warning-row-s-warning')).toHaveTextContent('Rate limited until 15:00 UTC')
  })

  it('shows a steer as the user\'s message, and one the agent never read as not sent', () => {
    render(<RunTranscript entries={entriesOf([
      segment({ id: 'segment-user-message-1', kind: 'user_message', role: 'user', content: 'Use the docs.' }),
      segment({
        id: 'segment-user-message-2',
        kind: 'user_message',
        role: 'user',
        status: 'failed',
        content: 'Too late.',
        error: 'Not sent: the turn ended before the agent read it.',
      }),
    ])} />)
    const sent = screen.getByText('Use the docs.').closest('li')!
    expect(sent).toHaveTextContent('Sent into the running turn')
    const unread = screen.getByText('Too late.').closest('li')!
    expect(unread).toHaveTextContent('Not sent: the turn ended before the agent read it.')
  })
})

describe('RunTranscript subagents', () => {
  const toolSegment = (id: string, toolCall: Partial<NonNullable<RunTranscriptSegment['tool_call']>>, extra: Partial<RunTranscriptSegment> = {}) => segment({
    id: `s-${id}`,
    kind: 'tool_call',
    role: 'system',
    tool_call: { id, kind: 'command_execution', status: 'completed', title: id, command: `run ${id}`, file_paths: [], ...toolCall },
    ...extra,
  })
  const child = (id: string, kind: 'reasoning' | 'assistant_message', content: string) => segment({ id, kind, content, parent_call_id: 'agent' })
  const agent = (overrides: Partial<NonNullable<RunTranscriptSegment['tool_call']>> = {}) => toolSegment('agent', {
    kind: 'subagent', title: 'Find the config loader', command: null, subagent_type: 'Explore',
    prompt: 'Find where config loads.', output: 'It loads in **config.rs**.', model: 'haiku', duration_ms: 65_000, total_tokens: 12_300, ...overrides,
  })

  it('renders a subagent as its own open conversation with its thinking, narration, tool calls and Markdown reply', () => {
    const rows = [
      toolSegment('before', {}),
      agent(),
      child('s-thought', 'reasoning', '**Scanning the tree**\n\nsrc first'),
      child('s-note', 'assistant_message', 'Checking *src* now.'),
      // The parent may be named on the segment instead of the payload.
      toolSegment('grep', { kind: 'dynamic_tool', title: 'Grep', command: null, file_paths: ['/src'] }, { parent_call_id: 'agent' }),
      toolSegment('read', { kind: 'dynamic_tool', title: 'Read', command: null, file_paths: ['/src/config.rs'], parent_call_id: 'agent' }),
      toolSegment('top', {}),
      toolSegment('top2', {}),
    ]
    const { rerender } = render(<RunTranscript entries={entriesOf(rows)} />)

    // Never folded into "Used N tools": the calls around it group on their own.
    expect(screen.queryByTestId('run-tool-group-before')).toBeNull()
    expect(screen.getByTestId('run-tool-call-toggle-before')).toBeInTheDocument()
    expect(screen.getByTestId('run-tool-group-top')).toHaveTextContent('Ran 2 commands')
    const block = screen.getByTestId('run-subagent-agent')
    expect(block).not.toHaveClass('rounded-lg')
    expect(block).toHaveClass('border-l-2')

    // Open by default: header, brief, narration, its own grouped calls and the reply, nothing behind a click.
    const toggle = screen.getByTestId('run-subagent-toggle-agent')
    expect(toggle).toHaveAttribute('aria-expanded', 'true')
    expect(toggle).toHaveTextContent('Explore')
    expect(toggle).toHaveTextContent('Find the config loader')
    expect(toggle).toHaveTextContent('2 tool calls · 1m 05s · 12.3k tokens · haiku')
    expect(screen.getByTestId('run-subagent-prompt-agent')).toHaveTextContent('Find where config loads.')
    expect(within(block).getByText('src', { selector: 'em' })).toBeVisible()
    expect(within(block).getByTestId('run-tool-group-grep')).toHaveTextContent('Used 2 tools')
    expect(within(screen.getByTestId('run-subagent-reply-agent')).getByText('config.rs', { selector: 'strong' })).toBeVisible()
    expect(screen.queryByText('Scanning the tree')).toBeNull()

    rerender(<RunTranscript entries={entriesOf(rows)} showThinking />)
    expect(within(block).getByText('Scanning the tree')).toBeVisible()

    fireEvent.click(toggle)
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByTestId('run-subagent-reply-agent')).toBeNull()
  })

  it('shows a running subagent\'s live step and reported tool count, and a reply only once', () => {
    const { rerender } = render(<RunTranscript entries={entriesOf([
      agent({ status: 'running', output: null, tool_uses: 3, last_tool_name: 'Grep' }),
      toolSegment('grep', { kind: 'dynamic_tool', title: 'Grep', command: null, parent_call_id: 'agent' }),
    ])} />)
    expect(screen.getByTestId('run-subagent-agent')).toHaveClass('border-info/50')
    expect(screen.getByTestId('run-subagent-toggle-agent')).toHaveTextContent('3 tool calls')
    expect(screen.getByTestId('run-subagent-live-agent')).toHaveTextContent('Using Grep')
    expect(screen.queryByTestId('run-subagent-reply-agent')).toBeNull()

    rerender(<RunTranscript entries={entriesOf([agent({ output: 'Same words.' }), child('s-last', 'assistant_message', 'Same words.')])} />)
    expect(screen.getAllByText('Same words.')).toHaveLength(1)
    expect(screen.queryByTestId('run-subagent-reply-agent')).toBeNull()
  })

  it('drops a decision envelope from the main thread only, keeping a subagent\'s structured reply', () => {
    const envelope = '{"decision": "ready_for_review"}'
    const entries = entriesOf([agent(), child('s-structured', 'assistant_message', envelope), segment({ id: 's-envelope', content: envelope })])
    expect(entries.map((entry) => entry.id)).toEqual(['s-agent', 's-structured'])
  })

  it('reads a truncated output in full from the file the visit\'s execution stored it in', async () => {
    const stored = { ...visit, key: 'implement:0:0', executionIdentity: { stageIndex: 2, attempt: 1 }, stageIndex: 2, attempt: 1 } as RunVisit
    const [entry] = entriesOf([toolSegment('big', { output: 'pre', output_truncated: true, output_artifact: 'tool-output/big.txt' })])
    if (entry.kind !== 'tool_call') throw new Error('expected a tool call')
    const source = visitToolOutput(stored)!
    expect(source.scope).toBe('implement:0:0')
    await expect(source.load(entry)).resolves.toBe('whole output')
    expect(fetchArtifact).toHaveBeenCalledWith('run-1', 'logs/implement/executions/2-1/tool-output/big.txt')
    await expect(source.load({ ...entry, toolCall: { ...entry.toolCall, outputArtifact: null } })).rejects.toThrow('No full output was stored.')
    // A visit sharing its execution with others cannot name the file.
    expect(visitToolOutput({ ...stored, executionIdentity: null })).toBeUndefined()
  })
})

describe('runTranscriptStore.applySegmentUpsert', () => {
  const contents = (runId: string) => (
    useRunTranscriptStore.getState().byRunId[runId].segments.map((entry) => entry.content)
  )

  it('upserts a later visit without overwriting the earlier one', () => {
    const shared = { turn_id: 'response', id: 'final-response', node_id: 'evaluate', source_run_id: 'run-1' }
    const store = useRunTranscriptStore.getState()
    store.setSegments('run-1', [segment({ ...shared, stage_index: 3, content: 'First.' })], 0)
    store.applySegmentUpsert('run-1', segment({ ...shared, stage_index: 7, content: 'Second, streaming.' }))
    store.applySegmentUpsert('run-1', segment({ ...shared, stage_index: 7, content: 'Second, done.' }))
    expect(contents('run-1')).toEqual(['First.', 'Second, done.'])
  })

  it('upserts a child run segment without overwriting the root one', () => {
    const shared = { turn_id: 'response', id: 'final-response', node_id: 'implement' }
    const store = useRunTranscriptStore.getState()
    store.setSegments('run-2', [segment({ ...shared, source_run_id: 'run-2', content: 'Root.' })], 0)
    store.applySegmentUpsert('run-2', segment({ ...shared, source_run_id: 'run-child', source_scope: 'child', content: 'Child.' }))
    expect(contents('run-2')).toEqual(['Root.', 'Child.'])
  })
})
