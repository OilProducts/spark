import { buildProjectsHomeViewModel } from '@/features/projects/model/projectsHomeViewModel'
import { applyConversationPage } from '@/features/projects/model/projectsHomeState'
import { parseConversationPageResponse } from '@/lib/api/workspaceApi'
import { conversationPage } from '@/test/conversationWire'

const hydrateConversationRecordFromSnapshot = (fixture: typeof snapshot) => (
  applyConversationPage(undefined, parseConversationPageResponse(conversationPage(fixture)), 'window')!
)

const snapshot = {
  revision: 0,
  conversation_id: 'conversation-1',
  conversation_handle: 'thread-1',
  project_path: '/tmp/project-alpha',
  chat_mode: 'chat',
  title: 'Conversation',
  created_at: '2026-03-24T18:00:00Z',
  updated_at: '2026-03-24T18:01:00Z',
  turns: [
    {
      id: 'turn-user',
      role: 'user',
      content: 'Start planning.',
      timestamp: '2026-03-24T18:00:00Z',
      kind: 'message',
      status: 'complete',
      artifact_id: null,
    },
    {
      id: 'turn-assistant',
      role: 'assistant',
      content: '',
      timestamp: '2026-03-24T18:00:10Z',
      kind: 'message',
      status: 'pending',
      artifact_id: null,
    },
  ],
  segments: [] as Record<string, unknown>[],
  flow_run_requests: [
    {
      id: 'request-1',
      status: 'approved',
      created_at: '2026-03-24T18:00:30Z',
      updated_at: '2026-03-24T18:00:31Z',
      flow_name: 'implement-spec.dot',
      summary: 'Launch the implementation flow.',
      project_path: '/tmp/project-alpha',
      conversation_id: 'conversation-1',
      source_turn_id: 'turn-assistant',
      run_id: 'run-7',
      source_segment_id: null,
      goal: 'Launch it',
      launch_context: null,
      launch_error: null,
      review_message: null,
      model: null,
    },
  ],
  flow_launches: [
    {
      id: 'launch-1',
      status: 'launched',
      created_at: '2026-03-24T18:00:40Z',
      updated_at: '2026-03-24T18:00:41Z',
      flow_name: 'implement-spec.dot',
      summary: 'Launch created a run.',
      project_path: '/tmp/project-alpha',
      conversation_id: 'conversation-1',
      source_turn_id: 'turn-assistant',
      run_id: 'run-7',
      source_segment_id: null,
      goal: null,
      launch_context: null,
      model: null,
      launch_error: null,
    },
  ],
}

describe('buildProjectsHomeViewModel', () => {
  it('derives conversation, artifact, and surface state for the home controller', () => {
    const viewModel = buildProjectsHomeViewModel({
      activeConversationId: 'conversation-1',
      activeConversationRecord: hydrateConversationRecordFromSnapshot(snapshot),
      activeProjectPath: '/tmp/project-alpha',
      pendingConversationTurn: null,
      pendingMessages: [],
      projectGitMetadata: {
        '/tmp/project-alpha': {
          branch: 'main',
          commit: 'abc123',
        },
      },
      uiDefaults: {
        llm_model: 'gpt-5.4',
        llm_provider: 'openai',
        reasoning_effort: '',
      },
    })

    expect(viewModel.activeChatMode).toBe('chat')
    expect(viewModel.activeProjectChatModel).toBe('gpt-5.4')
    expect(viewModel.activeProjectChatReasoningEffort).toBe('')
    expect(viewModel.activeProjectGitMetadata).toEqual({
      branch: 'main',
      commit: 'abc123',
    })
    expect(viewModel.historicalWorkflowNoticesById.get('request-1')).toEqual({
      title: 'Workflow request · Launch the implementation flow. (approved)',
      detail: 'implement-spec.dot · run-7',
    })
    expect(viewModel.historicalWorkflowNoticesById.get('launch-1')).toEqual({
      title: 'Workflow launch · Launch created a run. (launched)',
      detail: 'implement-spec.dot · run-7',
    })
    // Settings stay locked mid-turn; sending does not.
    expect(viewModel.isChatInputDisabled).toBe(true)
    expect(viewModel.isConversationTurnStarting).toBe(false)
    expect(viewModel.chatSendButtonLabel).toBe('Send to the running turn')
    expect(viewModel.hasRenderableConversationHistory).toBe(true)
    expect(viewModel.activeConversationHistory.at(-1)).toMatchObject({
      role: 'assistant',
      status: 'pending',
    })
  })

  it('uses pending send state for composer controls without appending timeline messages', () => {
    const record = hydrateConversationRecordFromSnapshot({
      ...snapshot,
      turns: snapshot.turns.slice(0, 1),
    })
    const viewModel = buildProjectsHomeViewModel({
      activeConversationId: 'conversation-1',
      activeConversationRecord: record,
      activeProjectPath: '/tmp/project-alpha',
      pendingConversationTurn: {
        conversationId: 'conversation-1',
        afterRevision: record.latestRevision,
      },
      pendingMessages: [],
      projectGitMetadata: {},
      uiDefaults: {
        llm_model: '',
        llm_provider: 'codex',
        reasoning_effort: '',
      },
    })

    expect(viewModel.chatSendButtonLabel).toBe('Sending...')
    expect(viewModel.isChatInputDisabled).toBe(true)
    expect(viewModel.activeConversationHistory).toHaveLength(1)
    expect(viewModel.activeConversationHistory[0]).toMatchObject({
      role: 'user',
      content: 'Start planning.',
    })
  })

  it('shows a sent message until the server records it as a turn or a delivered segment', () => {
    const pendingMessage = {
      id: 'turn-sent',
      kind: 'message' as const,
      role: 'user' as const,
      content: 'Next step?',
      timestamp: '2026-03-24T18:02:00Z',
      status: 'pending' as const,
    }
    const build = (changes: Partial<typeof snapshot>) => buildProjectsHomeViewModel({
      activeConversationId: 'conversation-1',
      activeConversationRecord: hydrateConversationRecordFromSnapshot({ ...snapshot, ...changes }),
      activeProjectPath: '/tmp/project-alpha',
      pendingConversationTurn: null,
      pendingMessages: [pendingMessage],
      projectGitMetadata: {},
      uiDefaults: { llm_model: '', llm_provider: 'codex', reasoning_effort: '' },
    }).activeConversationHistory.filter((entry) => entry.role === 'user')

    expect(build({ turns: snapshot.turns.slice(0, 1) }).map((entry) => [entry.id, entry.kind === 'message' && entry.status]))
      .toEqual([['turn-user', 'complete'], ['turn-sent', 'pending']])
    // Recorded as a user turn under the same id.
    expect(build({
      turns: [snapshot.turns[0], { ...pendingMessage, status: 'complete', artifact_id: null }],
    }).map((entry) => [entry.id, entry.kind === 'message' && entry.status]))
      .toEqual([['turn-user', 'complete'], ['turn-sent', 'complete']])
    // Accepted into the running turn: its segment renders under the same id, pending until the
    // delivery resolves, then delivered or failed.
    const sent = (status: string, error: string | null = null) => build({
      segments: [{
        id: 'segment-user-message-turn-sent', turn_id: 'turn-assistant', order: 1, kind: 'user_message', role: 'user',
        status, content: 'Next step?', timestamp: '2026-03-24T18:02:01Z', updated_at: '2026-03-24T18:02:01Z',
        completed_at: null, artifact_id: null, error, source: null, tool_call: null,
      }] as typeof snapshot.segments,
    }).map((entry) => [entry.id, entry.kind === 'message' && entry.status])
    expect(sent('delivery_pending')).toEqual([['turn-user', 'complete'], ['turn-sent', 'delivery_pending']])
    expect(sent('complete')).toEqual([['turn-user', 'complete'], ['turn-sent', 'delivered']])
    expect(sent('failed', 'Spark restarted while delivering this message.')).toEqual([['turn-user', 'complete'], ['turn-sent', 'failed']])
  })
})
