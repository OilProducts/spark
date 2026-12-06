import { applyConversationPage, getConversationTimelineEntries } from '@/features/projects/model/projectsHomeState'
import { parseConversationPageResponse } from '@/lib/api/workspaceApi'
import { conversationPage } from '@/test/conversationWire'

const baseSnapshot = {
  revision: 0,
  conversation_id: 'conversation-1',
  conversation_handle: 'thread-1',
  project_path: '/tmp/project-a',
  chat_mode: 'chat',
  title: 'Test conversation',
  created_at: '2026-03-10T10:00:00Z',
  updated_at: '2026-03-10T10:01:00Z',
  turns: [
    {
      id: 'turn-user',
      role: 'user',
      content: 'Do the thing.',
      timestamp: '2026-03-10T10:00:00Z',
      kind: 'message',
      status: 'complete',
      artifact_id: null,
    },
    {
      id: 'turn-assistant',
      role: 'assistant',
      content: '',
      timestamp: '2026-03-10T10:00:05Z',
      kind: 'message',
      status: 'complete',
      artifact_id: null,
    },
  ],
  segments: [
    {
      id: 'tool-segment',
      turn_id: 'turn-assistant',
      order: 1,
      kind: 'tool_call',
      role: 'assistant',
      status: 'complete',
      timestamp: '2026-03-10T10:00:10Z',
      updated_at: '2026-03-10T10:00:10Z',
      completed_at: '2026-03-10T10:00:12Z',
      content: '',
      artifact_id: null,
      error: null,
      source: null,
      tool_call: {
        id: 'tool-1',
        kind: 'command_execution',
        status: 'completed',
        title: 'Run tests',
        command: 'cargo test -p spark-cli',
        output: 'ok',
        file_paths: [],
      },
    },
    {
      id: 'assistant-segment',
      turn_id: 'turn-assistant',
      order: 2,
      kind: 'assistant_message',
      role: 'assistant',
      status: 'complete',
      timestamp: '2026-03-10T10:00:15Z',
      updated_at: '2026-03-10T10:00:15Z',
      completed_at: '2026-03-10T10:00:15Z',
      content: 'Done.',
      artifact_id: null,
      error: null,
      source: null,
      tool_call: null,
    },
  ],
  flow_run_requests: [],
  flow_launches: [],
}

type Snapshot = typeof baseSnapshot

// Turns keep their array order as positions; segment orders become integers, as on the wire.
function buildTimeline(snapshot: Snapshot) {
  const page = parseConversationPageResponse(conversationPage({
    ...snapshot,
    turns: snapshot.turns.map((turn, index) => ({ ...turn, position: index + 1 })),
    segments: snapshot.segments.map((segment) => ({ ...segment, order: Math.round(segment.order * 10) })),
  }))
  return getConversationTimelineEntries(applyConversationPage(undefined, page, 'window') ?? null)
}

describe('conversation timeline normalization', () => {
  it('preserves tool row, worked separator, and assistant message ordering from a hydrated page', () => {
    const timeline = buildTimeline(baseSnapshot)

    expect(timeline.map((entry) => entry.kind)).toEqual(['message', 'tool_call', 'final_separator', 'message'])
    expect(timeline[2]).toMatchObject({
      kind: 'final_separator',
      label: 'Worked for 10s',
    })
  })

  it('shows a run recovery anchored after the final answer without losing that answer', () => {
    const timeline = buildTimeline({
      ...baseSnapshot,
      segments: [...baseSnapshot.segments, {
        ...baseSnapshot.segments[1],
        id: 'segment-artifact-run-recovery-1',
        order: 3,
        kind: 'run_recovery',
        role: 'system',
        timestamp: '2026-03-10T10:05:00Z',
        content: '',
        artifact_id: 'run-recovery-1',
      }],
    })

    expect(timeline.map((entry) => entry.kind)).toEqual(['message', 'tool_call', 'final_separator', 'message', 'run_recovery'])
    expect(timeline[2]).toMatchObject({ label: 'Worked for 10s' })
    expect(timeline[4]).toMatchObject({ id: 'segment-artifact-run-recovery-1', artifactId: 'run-recovery-1' })
  })

  it('shows messages sent during a turn as queued, delivered or not sent', () => {
    const userSegment = (id: string, order: number, status: 'complete' | 'failed', error: string | null) => ({
      ...baseSnapshot.segments[1],
      id,
      order,
      kind: 'user_message' as const,
      role: 'user' as const,
      status,
      content: id,
      error,
    })
    const timeline = buildTimeline({
      ...baseSnapshot,
      turns: [
        ...baseSnapshot.turns,
        { ...baseSnapshot.turns[0], id: 'queued', content: 'queued', status: 'queued' },
      ],
      segments: [
        userSegment('delivered', 1.5, 'complete', null),
        userSegment('not-sent', 3, 'failed', 'Not sent: the turn ended before the agent read it.'),
        ...baseSnapshot.segments,
      ],
    })

    expect(timeline.filter((entry) => entry.role === 'user').map((entry) => entry.kind === 'message' && [entry.id, entry.status, entry.error ?? null]))
      .toEqual([
        ['turn-user', 'complete', null],
        ['delivered', 'delivered', null],
        ['not-sent', 'failed', 'Not sent: the turn ended before the agent read it.'],
        ['queued', 'queued', null],
      ])
    // The delivered message sits where it was sent: after the tool call, before the reply.
    expect(timeline.map((entry) => entry.id).indexOf('delivered'))
      .toBeLessThan(timeline.map((entry) => entry.id).indexOf('assistant-segment'))
  })

  it('keeps a subagent\'s thinking, messages and calls its own, never the turn\'s answer', () => {
    const subagent = {
      ...baseSnapshot.segments[0],
      id: 'agent-segment',
      tool_call: {
        id: 'agent', kind: 'subagent', status: 'completed', title: 'Find the loader', file_paths: [],
        subagent_type: 'Explore', prompt: 'Find it.', output: 'Found it.', model: 'haiku', duration_ms: 1500,
        total_tokens: 1200, last_tool_name: 'Grep', run_in_background: true,
      },
    } as unknown as Snapshot['segments'][number]
    const child = (id: string, order: number, kind: 'reasoning' | 'assistant_message', content: string) => ({
      ...baseSnapshot.segments[1], id, order, kind, content, parent_call_id: 'agent',
    })
    const childTool = {
      ...baseSnapshot.segments[0], id: 'child-tool-segment', order: 1.3, parent_call_id: 'agent',
      tool_call: { ...baseSnapshot.segments[0].tool_call!, id: 'grep' },
    }
    const segments = [
      { ...subagent, order: 1 }, child('child-thought', 1.1, 'reasoning', '**Looking**'), child('child-note', 1.2, 'assistant_message', 'Checking src.'),
      childTool, { ...baseSnapshot.segments[1], order: 2, content: 'Done.' },
    ]

    const timeline = buildTimeline({ ...baseSnapshot, segments })
    expect(timeline.map((entry) => entry.id)).toEqual([
      'turn-user', 'agent-segment', 'child-thought', 'child-note', 'child-tool-segment', expect.stringContaining('final-separator'), 'assistant-segment',
    ])
    expect(timeline[2]).toMatchObject({ presentation: 'thinking', parentCallId: 'agent' })
    expect(timeline[3]).toMatchObject({ content: 'Checking src.', parentCallId: 'agent', turnId: undefined })
    expect(timeline[4]).toMatchObject({ toolCall: { id: 'grep', parentCallId: 'agent' } })
    expect(timeline[1]).toMatchObject({ toolCall: {
      kind: 'subagent', model: 'haiku', durationMs: 1500, totalTokens: 1200, lastToolName: 'Grep', runInBackground: true, parentCallId: null,
    } })
    expect(timeline[6]).toMatchObject({ content: 'Done.', turnId: 'turn-assistant' })
    expect(timeline[6]).not.toHaveProperty('parentCallId')

    // A subagent still talking after the turn's last own row is not the turn's answer.
    const running = buildTimeline({ ...baseSnapshot, segments: segments.slice(0, 3) })
    expect(running.some((entry) => entry.kind === 'final_separator')).toBe(false)
  })

  it('counts only the turn\'s own work toward its Worked separator and timing', () => {
    const childNote = { ...baseSnapshot.segments[1], id: 'child-note', order: 1, content: 'Looking.', parent_call_id: 'agent' }
    const childTool = {
      ...baseSnapshot.segments[0], id: 'child-tool', order: 1.5, timestamp: '2026-03-10T10:00:01Z',
      tool_call: { ...baseSnapshot.segments[0].tool_call!, id: 'grep', parent_call_id: 'agent' },
    }
    const answer = baseSnapshot.segments[1]
    // A subagent's narration and call, its call not yet loaded, then the turn's own reply: no work of the turn's own.
    const childOnly = buildTimeline({ ...baseSnapshot, segments: [childNote, childTool, answer] })
    expect(childOnly.some((entry) => entry.kind === 'final_separator')).toBe(false)
    expect(childOnly.find((entry) => entry.id === 'assistant-segment')).toMatchObject({ turnId: 'turn-assistant' })
    // With its own call too, the timing still runs from the turn, not from the subagent's earlier row.
    const both = buildTimeline({ ...baseSnapshot, segments: [childTool, { ...baseSnapshot.segments[0], order: 1.7 }, answer] })
    expect(both.find((entry) => entry.kind === 'final_separator')).toMatchObject({ label: 'Worked for 10s' })
  })

  it('still finds the turn\'s answer past a subagent call named its own only on the tool call', () => {
    const trailing = {
      ...baseSnapshot.segments[0], id: 'trailing-child', order: 3,
      tool_call: { ...baseSnapshot.segments[0].tool_call!, id: 'late-grep', parent_call_id: 'agent' },
    }
    const timeline = buildTimeline({ ...baseSnapshot, segments: [baseSnapshot.segments[0], { ...baseSnapshot.segments[1], order: 2, content: 'Done.' }, trailing] })
    expect(timeline.map((entry) => entry.id))
      .toEqual(['turn-user', 'tool-segment', expect.stringContaining('final-separator'), 'assistant-segment', 'trailing-child'])
    expect(timeline[4]).toMatchObject({ toolCall: { parentCallId: 'agent' } })
  })

  it('places the worked separator immediately before the last assistant segment', () => {
    const narration = {
      ...baseSnapshot.segments[1],
      id: 'narration-segment',
      order: 1,
      content: 'Inspecting.',
    }
    const firstTool = { ...baseSnapshot.segments[0], order: 2 }
    const secondNarration = {
      ...baseSnapshot.segments[1],
      id: 'second-narration-segment',
      order: 3,
      content: 'Running tests.',
    }
    const secondTool = {
      ...baseSnapshot.segments[0],
      id: 'second-tool-segment',
      order: 4,
      tool_call: { ...baseSnapshot.segments[0].tool_call!, id: 'tool-2' },
    }
    const answer = { ...baseSnapshot.segments[1], order: 5, content: 'Done.' }

    const timeline = buildTimeline({
      ...baseSnapshot,
      segments: [narration, firstTool, secondNarration, secondTool, answer],
    })

    expect(timeline.map((entry) => entry.kind)).toEqual([
      'message',
      'message',
      'tool_call',
      'message',
      'tool_call',
      'final_separator',
      'message',
    ])
    expect(timeline[5]).toMatchObject({ kind: 'final_separator' })
  })

  it('renders yielded tool rows as neutral terminal work before the final answer', () => {
    const yieldedTool = {
      ...baseSnapshot.segments[0],
      id: 'yielded-tool-segment',
      order: 1,
      tool_call: {
        ...baseSnapshot.segments[0].tool_call!,
        id: 'exec-a',
        status: 'yielded' as const,
        completion_reason: 'turn_boundary_yield',
        output: 'partial output',
      },
    }
    const answer = { ...baseSnapshot.segments[1], order: 2 }
    const timeline = buildTimeline({
      ...baseSnapshot,
      segments: [yieldedTool, answer],
    })

    expect(timeline.map((entry) => entry.kind)).toEqual(['message', 'tool_call', 'final_separator', 'message'])
    const toolEntry = timeline[1]
    expect(toolEntry).toMatchObject({ kind: 'tool_call' })
    if (toolEntry.kind === 'tool_call') {
      expect(toolEntry.toolCall.status).toBe('yielded')
      expect(toolEntry.toolCall.completionReason).toBe('turn_boundary_yield')
      expect(toolEntry.toolCall.output).toBe('partial output')
    }
    // The final answer stays the last visible entry.
    expect(timeline[timeline.length - 1]).toMatchObject({ kind: 'message', content: 'Done.' })
  })

  it('keeps mode-change entries in chronological order when hydrated from a page', () => {
    const timeline = buildTimeline({
      ...baseSnapshot,
      chat_mode: 'plan',
      turns: [
        {
          id: 'turn-mode',
          role: 'system',
          content: 'plan',
          timestamp: '2026-03-10T09:59:59Z',
          kind: 'mode_change',
          status: 'complete',
          artifact_id: null,
        },
        ...baseSnapshot.turns,
      ],
    })

    expect(timeline.slice(0, 2)).toEqual([
      expect.objectContaining({
        kind: 'mode_change',
        mode: 'plan',
      }),
      expect.objectContaining({
        kind: 'message',
        role: 'user',
        content: 'Do the thing.',
      }),
    ])
  })

  it('renders plan segments as dedicated timeline entries after hydration', () => {
    const timeline = buildTimeline({
      ...baseSnapshot,
      chat_mode: 'plan',
      segments: [
        {
          id: 'plan-segment',
          turn_id: 'turn-assistant',
          order: 1,
          kind: 'plan',
          role: 'assistant',
          status: 'complete',
          timestamp: '2026-03-10T10:00:12Z',
          updated_at: '2026-03-10T10:00:12Z',
          completed_at: '2026-03-10T10:00:12Z',
          content: '1. Capture the real session path.',
          artifact_id: null,
          error: null,
          source: null,
          tool_call: null,
        },
      ],
    })

    expect(timeline).toContainEqual(expect.objectContaining({
      kind: 'plan',
      content: '1. Capture the real session path.',
    }))
  })

  it('renders context compaction segments as inline system timeline entries after hydration', () => {
    const timeline = buildTimeline({
      ...baseSnapshot,
      segments: [
        {
          id: 'context-compaction-segment',
          turn_id: 'turn-assistant',
          order: 1,
          kind: 'context_compaction',
          role: 'system',
          status: 'complete',
          timestamp: '2026-03-10T10:00:11Z',
          updated_at: '2026-03-10T10:00:11Z',
          completed_at: '2026-03-10T10:00:11Z',
          content: 'Context compacted to continue the turn.',
          artifact_id: null,
          error: null,
          source: {
            app_turn_id: 'app-turn-1',
          },
          tool_call: null,
        },
        ...baseSnapshot.segments,
      ],
    })

    expect(timeline).toContainEqual(expect.objectContaining({
      kind: 'context_compaction',
      content: 'Context compacted to continue the turn.',
    }))
  })

  it('renders agent warnings but not other agent events after hydration', () => {
    const agentEvent = (id: string, category: string, content: string) => ({
      id,
      turn_id: 'turn-assistant',
      order: 1,
      kind: 'agent_event',
      category,
      role: 'system',
      status: 'complete',
      timestamp: '2026-03-10T10:00:11Z',
      updated_at: '2026-03-10T10:00:11Z',
      content,
    })
    const timeline = buildTimeline({
      ...baseSnapshot,
      segments: [
        agentEvent('warning-segment', 'warning', 'Rate limit warning: 5-hour window at 82%, resets 15:00 UTC'),
        agentEvent('session-segment', 'lifecycle', 'session started'),
        ...baseSnapshot.segments,
      ],
    } as typeof baseSnapshot)

    expect(timeline).toContainEqual(expect.objectContaining({
      id: 'warning-segment',
      kind: 'warning',
      content: 'Rate limit warning: 5-hour window at 82%, resets 15:00 UTC',
    }))
    expect(timeline).not.toContainEqual(expect.objectContaining({ id: 'session-segment' }))
  })

  it('renders pending request_user_input segments as inline conversation request entries after hydration', () => {
    const timeline = buildTimeline({
      ...baseSnapshot,
      segments: [
        {
          id: 'request-user-input-segment',
          turn_id: 'turn-assistant',
          order: 1,
          kind: 'request_user_input',
          role: 'system',
          status: 'pending',
          timestamp: '2026-03-10T10:00:11Z',
          updated_at: '2026-03-10T10:00:11Z',
          completed_at: null,
          content: 'Which path should I take?',
          artifact_id: null,
          error: null,
          source: {
            app_turn_id: 'app-turn-1',
            item_id: 'request-1',
          },
          tool_call: null,
          request_user_input: {
            request_id: 'request-1',
            status: 'pending',
            questions: [
              {
                id: 'path_choice',
                header: 'Path',
                question: 'Which path should I take?',
                question_type: 'MULTIPLE_CHOICE',
                options: [
                  {
                    label: 'Inline card',
                    description: 'Keep the request inline.',
                  },
                ],
                allow_other: true,
                is_secret: false,
              },
            ],
            answers: {},
            submitted_at: null,
          },
        },
        ...baseSnapshot.segments,
      ],
    })

    expect(timeline).toContainEqual(expect.objectContaining({
      kind: 'request_user_input',
      content: 'Which path should I take?',
      requestUserInput: expect.objectContaining({
        requestId: 'request-1',
        status: 'pending',
      }),
    }))
  })

  it('preserves expired request_user_input status in hydrated timeline entries', () => {
    const timeline = buildTimeline({
      ...baseSnapshot,
      segments: [
        {
          id: 'request-user-input-expired',
          turn_id: 'turn-assistant',
          order: 1,
          kind: 'request_user_input',
          role: 'system',
          status: 'failed',
          timestamp: '2026-03-10T10:00:11Z',
          updated_at: '2026-03-10T10:00:11Z',
          completed_at: '2026-03-10T10:00:12Z',
          content: 'Which path should I take?\nAnswer: Inline card',
          artifact_id: null,
          error: 'The requested input expired before the answer could be used.',
          source: {
            app_turn_id: 'app-turn-1',
            item_id: 'request-1',
          },
          tool_call: null,
          request_user_input: {
            request_id: 'request-1',
            status: 'expired',
            questions: [],
            answers: {
              path_choice: 'Inline card',
            },
            submitted_at: '2026-03-10T10:00:12Z',
          },
        },
        ...baseSnapshot.segments,
      ],
    })

    expect(timeline).toContainEqual(expect.objectContaining({
      kind: 'request_user_input',
      status: 'failed',
      requestUserInput: expect.objectContaining({
        requestId: 'request-1',
        status: 'expired',
      }),
    }))
  })

  describe('failed turn recovery row', () => {
    const failedTurn = { ...baseSnapshot.turns[1], status: 'failed' as const, error: 'Failed to authenticate: 401' }
    const segment = (kind: 'reasoning' | 'plan' | 'assistant_message', status: 'complete' | 'failed') => ({
      ...baseSnapshot.segments[1],
      id: `${kind}-segment`,
      kind,
      status,
      content: `${kind} text`,
      error: status === 'failed' ? 'Failed to authenticate: 401' : null,
    })
    const recoveryRows = (timeline: ReturnType<typeof buildTimeline>) => timeline.filter((entry) => (
      entry.kind === 'message' && entry.turnId === 'turn-assistant' && entry.status === 'failed'
    ))

    it.each([
      ['reasoning only', [segment('reasoning', 'complete')], 'reasoning'],
      ['plan only', [segment('plan', 'failed')], 'plan'],
    ] as const)('adds one retryable row to a failed turn with %s, keeping its segments', (_, segments, kept) => {
      const timeline = buildTimeline({ ...baseSnapshot, turns: [baseSnapshot.turns[0], failedTurn], segments: [...segments] })

      expect(timeline.some((entry) => entry.id === `${kept}-segment`)).toBe(true)
      expect(recoveryRows(timeline)).toEqual([expect.objectContaining({
        role: 'assistant', content: '', error: 'Failed to authenticate: 401',
      })])
    })

    it('reuses a failed assistant message as the recovery row', () => {
      const timeline = buildTimeline({
        ...baseSnapshot,
        turns: [baseSnapshot.turns[0], failedTurn],
        segments: [segment('reasoning', 'complete'), segment('assistant_message', 'failed')],
      })

      expect(recoveryRows(timeline).map((entry) => entry.id)).toEqual(['assistant_message-segment'])
    })

    it('offers recovery from only the last failed assistant message of a turn', () => {
      const first = { ...segment('assistant_message', 'failed'), id: 'first-message', order: 0 }
      const last = { ...segment('assistant_message', 'failed'), order: 5 }
      const timeline = buildTimeline({
        ...baseSnapshot,
        turns: [baseSnapshot.turns[0], failedTurn],
        segments: [first, last],
      })

      expect(recoveryRows(timeline).map((entry) => entry.id)).toEqual(['assistant_message-segment'])
    })
  })

  it('maps outgoing peer_message segments and preserves the Worked separator when anchored after the final answer', () => {
    const timeline = buildTimeline({
      ...baseSnapshot,
      segments: [
        {
          id: 'tool-segment',
          turn_id: 'turn-assistant',
          order: 1,
          kind: 'tool_call',
          role: 'system',
          status: 'complete',
          timestamp: '2026-03-10T10:00:05Z',
          updated_at: '2026-03-10T10:00:06Z',
          completed_at: '2026-03-10T10:00:06Z',
          content: '',
          artifact_id: null,
          error: null,
          source: null,
          tool_call: {
            id: 'call-1',
            kind: 'command_execution',
            status: 'completed',
            title: 'Send message',
            command: 'spark send --to reviewer --message -',
            output: '{"ok":true}',
            file_paths: [],
          },
        },
        ...baseSnapshot.segments.map((segment) => ({ ...segment, order: 2 })),
        {
          id: 'segment-peer-message-1',
          turn_id: 'turn-assistant',
          order: 3,
          kind: 'peer_message',
          role: 'system',
          status: 'complete',
          timestamp: '2026-03-10T10:00:15Z',
          updated_at: '2026-03-10T10:00:15Z',
          completed_at: '2026-03-10T10:00:15Z',
          content: 'Please review the **diff**.',
          artifact_id: null,
          error: null,
          source: null,
          tool_call: null,
          recipient: {
            conversation_id: 'conv-reviewer',
            project_path: '/tmp/project',
            conversation_handle: 'reviewer',
            conversation_kind: 'role',
            title: 'Code Reviewer',
            label: 'standing role reviewer',
            provider: 'anthropic',
            model: 'claude-sonnet-4-6',
          },
        },
      ],
    })

    expect(timeline).toContainEqual(expect.objectContaining({
      kind: 'final_separator',
      label: expect.stringMatching(/^Worked/),
    }))
    expect(timeline).toContainEqual({
      id: 'segment-peer-message-1',
      kind: 'peer_message',
      role: 'system',
      timestamp: '2026-03-10T10:00:15Z',
      content: 'Please review the **diff**.',
      recipient: {
        conversationId: 'conv-reviewer',
        projectPath: '/tmp/project',
        conversationHandle: 'reviewer',
        conversationKind: 'role',
        title: 'Code Reviewer',
        label: 'standing role reviewer',
        provider: 'anthropic',
        model: 'claude-sonnet-4-6',
      },
    })
  })
})
