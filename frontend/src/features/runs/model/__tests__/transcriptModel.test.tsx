import { render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { parseConversationPageResponse, type ConversationSegmentResponse } from '@/lib/api/conversationsApi'
import { applyConversationPage } from '@/features/projects/model/projectsHomeState'
import { conversationToolOutput } from '@/features/projects/services/conversationArtifacts'
import { Transcript } from '@/components/app/transcript/Transcript'
import type { ConversationTimelineEntry } from '@/features/projects/model/types'
import { conversationPage } from '@/test/conversationWire'
import { formatTimestamp } from '../shared'
import { visitTranscriptEntries } from '../visitModel'

const fetchToolOutput = vi.hoisted(() => vi.fn(async (_conversationId: string, _segmentId: string, _projectPath: string) => ({
  output: 'whole output',
  output_size: 12,
})))
vi.mock('@/lib/api/workspaceApi', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/lib/api/workspaceApi')>(),
  fetchConversationSegmentToolOutputValidated: fetchToolOutput,
}))

const segment = (overrides: Partial<ConversationSegmentResponse>): ConversationSegmentResponse => ({
  id: 'segment-1',
  turn_id: 'response',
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
  ...overrides,
})

const entriesOf = (segments: ConversationSegmentResponse[]) => visitTranscriptEntries(applyConversationPage(
  undefined,
  parseConversationPageResponse(conversationPage({
    conversation_id: 'run-1:implement:0:0',
    project_path: '/tmp/repo',
    scope: 'run_node',
    revision: 1,
    turns: [
      { id: 'prompt', role: 'user', content: 'Implement it.', timestamp: '2026-07-08T09:59:59Z', status: 'complete', kind: 'message', position: 0 },
      { id: 'response', role: 'assistant', content: '', timestamp: '2026-07-08T10:00:00Z', status: 'complete', kind: 'message', position: 1 },
    ],
    segments: segments.map((entry, order) => ({ ...entry, order })),
  })),
  'window',
  '/tmp/repo',
  'run_node',
))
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
  const toolSegment = (id: string, toolCall: Partial<NonNullable<ConversationSegmentResponse['tool_call']>>, extra: Partial<ConversationSegmentResponse> = {}) => segment({
    id: `s-${id}`,
    kind: 'tool_call',
    role: 'system',
    tool_call: { id, kind: 'command_execution', status: 'completed', title: id, command: `run ${id}`, file_paths: [], ...toolCall },
    ...extra,
  })
  const child = (id: string, kind: 'reasoning' | 'assistant_message', content: string) => segment({ id, kind, content, parent_call_id: 'agent' })
  const agent = (overrides: Partial<NonNullable<ConversationSegmentResponse['tool_call']>> = {}) => toolSegment('agent', {
    kind: 'subagent', title: 'Find the config loader', command: null, subagent_type: 'Explore',
    prompt: 'Find where config loads.', output: 'It loads in **config.rs**.', model: 'haiku', duration_ms: 65_000, total_tokens: 12_300, ...overrides,
  })

  it('anchors a subagent where it was delegated, its own conversation kept out of the main thread', () => {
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
    render(<RunTranscript entries={entriesOf(rows)} showThinking />)

    // Never folded into "Used N tools": the calls around it group on their own.
    expect(screen.queryByTestId('run-tool-group-before')).toBeNull()
    expect(screen.getByTestId('run-tool-call-toggle-before')).toBeInTheDocument()
    expect(screen.getByTestId('run-tool-group-top')).toHaveTextContent('Ran 2 commands')
    const block = screen.getByTestId('run-subagent-agent')
    expect(block).not.toHaveClass('rounded-lg')
    expect(block).toHaveClass('border-l-2')

    // Its type, task and stats; never its brief, narration, thinking, calls or reply (here without a summary, no line at all).
    expect(block).toHaveTextContent('Explore')
    expect(block).toHaveTextContent('Find the config loader')
    expect(block).toHaveTextContent('2 tool calls · 1m 05s · 12.3k tokens · haiku')
    expect(screen.queryByTestId('run-subagent-note-agent')).toBeNull()
    expect(block).not.toHaveTextContent('config.rs')
    expect(screen.queryByText('Find where config loads.')).toBeNull()
    expect(screen.queryByText('src', { selector: 'em' })).toBeNull()
    expect(screen.queryByText('Scanning the tree')).toBeNull()
    expect(screen.queryByTestId('run-tool-group-grep')).toBeNull()
  })

  it('shows a running subagent\'s live step and reported tool count, and how one that did not complete ended', () => {
    const { rerender } = render(<RunTranscript entries={entriesOf([
      agent({ status: 'running', output: null, tool_uses: 3, last_tool_name: 'Grep' }),
      toolSegment('grep', { kind: 'dynamic_tool', title: 'Grep', command: null, parent_call_id: 'agent' }),
    ])} />)
    expect(screen.getByTestId('run-subagent-agent')).toHaveClass('border-info/30', 'before:animate-pulse')
    expect(screen.getByTestId('run-subagent-agent')).toHaveTextContent('3 tool calls')
    expect(screen.getByTestId('run-subagent-note-agent')).toHaveTextContent('Using Grep')

    rerender(<RunTranscript entries={entriesOf([agent({ status: 'failed', output: null, summary: 'Gave up:\n\nno config found.' })])} />)
    expect(screen.getByTestId('run-subagent-agent')).not.toHaveClass('before:animate-pulse')
    expect(screen.getByTestId('run-subagent-agent')).toHaveTextContent('Failed')
    expect(screen.getByTestId('run-subagent-note-agent')).toHaveTextContent(/^Gave up: no config found\.$/)
  })

  it('drops a decision envelope from the main thread only, keeping a subagent\'s structured reply', () => {
    const envelope = '{"decision": "ready_for_review"}'
    const entries = entriesOf([agent(), child('s-structured', 'assistant_message', envelope), segment({ id: 's-envelope', content: envelope })])
    expect(entries.map((entry) => entry.id)).toEqual(['s-agent', 's-structured'])
  })

  it('reads a truncated output in full from the conversation tool-output endpoint', async () => {
    const [entry] = entriesOf([toolSegment('big', { output: 'pre', output_truncated: true })])
    if (entry.kind !== 'tool_call') throw new Error('expected a tool call')
    const source = conversationToolOutput('run-1:implement:2:1', '/tmp/repo')
    expect(source.scope).toBe('run-1:implement:2:1')
    await expect(source.load(entry)).resolves.toBe('whole output')
    expect(fetchToolOutput).toHaveBeenCalledWith('run-1:implement:2:1', 's-big', '/tmp/repo')
  })
})
