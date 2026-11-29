import { chooseModel, customModel, chooseEffort, openEffortPicker, openPicker } from '@/components/model-chooser/__tests__/picker'
import { selectSelectedRunId } from '@/state/runsSessionSelectors'
import { HomeSessionController } from '@/app/AppSessionControllers'
import { ProjectsPanel } from '@/features/projects/ProjectsPanel'
import { useStore } from '@/store'
import { resetLlmProfilesCache } from '@/lib/useLlmProfiles'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useEffect } from 'react'
import { dispatchConversationLiveEnvelope, type LiveEnvelope } from '@/features/workspace/services/liveEvents'
import {
  artifactRow,
  conversationAcceptance,
  conversationBatch,
  conversationMutationAck,
  conversationRow,
  conversationPage,
  liveEnvelope,
  segmentRow,
  summarySnapshot,
  turnRow,
  TEST_GENERATION,
} from '@/test/conversationWire'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const DEFAULT_WORKING_DIRECTORY = './test-app'
const DEFAULT_VIEWPORT_WIDTH = 1280

const setViewportWidth = (width: number) => {
  Object.defineProperty(window, 'innerWidth', {
    configurable: true,
    writable: true,
    value: width,
  })
  window.dispatchEvent(new Event('resize'))
}

const resolveRequestUrl = (input: RequestInfo | URL): string => {
  if (typeof input === 'string') return input
  if (input instanceof URL) return input.toString()
  return input.url
}

const availableCodexModelsResponse = () => new Response(JSON.stringify({
  providers: { codex: { status: 'available', error: null, label: 'Codex' }, 'claude-code': { status: 'available', error: null, label: 'Claude Code' } },
  models: [{
    provider: 'codex',
    id: 'gpt-5.4',
    display: 'GPT-5.4',
    is_default: true,
    supported_reasoning_efforts: ['low', 'medium', 'high', 'xhigh'],
    default_reasoning_effort: 'medium',
  }, { provider: 'claude-code', id: 'claude-opus-4-6', display: 'claude-opus-4-6', supported_reasoning_efforts: [] }],
}), {
  status: 200,
  headers: { 'Content-Type': 'application/json' },
})

const testRevisionFromTimestamp = (value: unknown): number => {
  if (typeof value !== 'string') return 0
  const parsed = Date.parse(value)
  return Number.isFinite(parsed) ? Math.floor(parsed / 1000) : 0
}

const projectPathParam = (url: string) => new URL(url, 'http://localhost').searchParams.get('project_path')

const conversationIdOf = (url: string) => decodeURIComponent(url.match(/\/api\/conversations\/([^/?]+)/)?.[1] ?? '')

const clientTurnIdOf = (init?: RequestInit) => String(JSON.parse(String(init?.body ?? '{}')).client_turn_id ?? '')

/** A transcript-shaped conversation fixture; its revision is `revision_override`, else `updated_at` in seconds. */
const conversationFixture = <T extends Record<string, unknown>>(fixture: T) => {
  const {
    revision: _revision,
    revision_override: revisionOverride,
    ...rest
  } = fixture
  return {
    revision: typeof revisionOverride === 'number' ? revisionOverride : testRevisionFromTimestamp(rest.updated_at),
    ...rest,
  }
}

/** The segment row a streamed event commits, at the event's revision. */
const streamedSegmentRow = (payload: {
  conversation_id: string
  project_path: string
  title?: string
  updated_at: string
  revision?: number
  event: {
    id?: string
    turn_id: string
    sequence?: number
    timestamp: string
    kind: string
    channel?: string
    content_delta?: string
    segment_id?: string
    segment?: Record<string, unknown>
    tool_call_id?: string
    tool_call?: Record<string, unknown> | null
  }
}) => {
  const segment = payload.event.segment ?? {
    id: payload.event.segment_id ?? `segment-${payload.event.turn_id}-${payload.event.sequence ?? 0}`,
    turn_id: payload.event.turn_id,
    order: payload.event.sequence ?? 0,
    kind:
      payload.event.kind === 'content_delta' && payload.event.channel === 'reasoning'
        ? 'reasoning'
        : payload.event.kind === 'content_delta' && payload.event.channel === 'plan'
          ? 'plan'
          : payload.event.kind === 'content_completed' && payload.event.channel === 'plan'
            ? 'plan'
            : payload.event.kind.startsWith('tool_call_')
              ? 'tool_call'
              : 'assistant_message',
    role: payload.event.kind.startsWith('tool_call_') ? 'system' : 'assistant',
    status:
      payload.event.kind === 'content_completed' || payload.event.kind === 'tool_call_completed'
        ? 'complete'
        : payload.event.kind === 'error' || payload.event.kind === 'tool_call_failed'
          ? 'failed'
          : payload.event.kind === 'tool_call_started'
            ? 'running'
            : 'streaming',
    timestamp: payload.event.timestamp,
    updated_at: payload.updated_at,
    completed_at:
      payload.event.kind === 'content_completed' || payload.event.kind === 'tool_call_completed'
        ? payload.updated_at
        : null,
    content: payload.event.content_delta ?? '',
    artifact_id: null,
    error: null,
    tool_call: payload.event.tool_call ?? null,
    source: null,
  }
  return segmentRow(payload.conversation_id, segment, String(payload.revision ?? testRevisionFromTimestamp(payload.updated_at)))
}

/** A live `conversation.changes` batch of `rows`, starting just below its oldest row. */
const liveChangesBatch = (rows: Record<string, unknown>[]) => {
  const oldest = rows.reduce((min, row) => {
    const revision = BigInt(String(row.revision))
    return revision < min ? revision : min
  }, BigInt(String(rows[0]!.revision)))
  return conversationBatch(rows, { from_revision: String(oldest - 1n) })
}

/** An SSE frame carrying a live `conversation.changes` batch. */
const liveChangesData = (conversationId: string, projectPath: string, rows: Record<string, unknown>[]) => JSON.stringify(
  liveEnvelope('conversation.changes', liveChangesBatch(rows), { conversationId, projectPath }),
)

/** An SSE frame opening a chat at the fixture's newest page. */
const liveWindowData = (fixture: Record<string, unknown>) => JSON.stringify(liveEnvelope('conversation.window', conversationPage(fixture), {
  conversationId: String(fixture.conversation_id),
  projectPath: String(fixture.project_path),
}))

/** An SSE frame committing one turn at `revision`. */
const liveTurnData = ({ conversation_id, project_path, revision, turn }: {
  conversation_id: string | null | undefined
  project_path: string
  revision: number
  turn: Record<string, unknown>
}) => liveChangesData(String(conversation_id), project_path, [turnRow(String(conversation_id), turn, String(revision))])

/** An SSE frame committing one streamed segment. */
const liveSegmentData = (payload: Parameters<typeof streamedSegmentRow>[0] & { conversation_id: string | null | undefined }) => (
  liveChangesData(String(payload.conversation_id), payload.project_path, [streamedSegmentRow({ ...payload, conversation_id: String(payload.conversation_id) })])
)

/** Delivers a live conversation envelope's payload to the open chat, as the live-events controller does. */
const dispatchConversationLive = (type: string, conversationId: string, projectPath: string, payload: unknown) => {
  window.dispatchEvent(new CustomEvent('spark:conversation-live-event', {
    detail: { type, conversationId, projectPath, payload },
  }))
}

const ignoreSummaryFeed = {
  onSummarySnapshot: () => {},
  onSummaryChanges: () => {},
  onSummaryReset: () => {},
  onConversationReset: () => {},
}

/** Routes the live stream's conversation envelopes to the open chat, like the live-events controller. */
function TestConversationLiveBridge() {
  useEffect(() => {
    if (typeof EventSource === 'undefined') {
      return
    }
    const eventSource = new EventSource('/workspace/api/live/events')
    eventSource.onmessage = (event) => {
      try {
        dispatchConversationLiveEnvelope(JSON.parse(event.data) as LiveEnvelope, ignoreSummaryFeed)
      } catch {
        // Tests intentionally ignore malformed stream payloads.
      }
    }
    return () => {
      eventSource.close()
    }
  }, [])

  return null
}

const buildPendingSendSnapshot = ({
  conversationId,
  title,
  userContent,
  userTurnId = 'turn-user-1',
  assistantTurnId = 'turn-assistant-live',
  createdAt,
  updatedAt,
}: {
  conversationId: string
  title: string
  userContent: string
  userTurnId?: string
  assistantTurnId?: string
  createdAt: string
  updatedAt: string
}) => conversationFixture({
  conversation_id: conversationId,
  project_path: '/tmp/chat-project',
  title,
  created_at: createdAt,
  updated_at: updatedAt,
  revision: testRevisionFromTimestamp(updatedAt),
  turns: [
    {
      id: userTurnId,
      role: 'user',
      content: userContent,
      timestamp: createdAt,
      status: 'complete',
      kind: 'message',
      artifact_id: null,
    },
    {
      id: assistantTurnId,
      role: 'assistant',
      content: '',
      timestamp: updatedAt,
      status: 'pending',
      kind: 'message',
      artifact_id: null,
      parent_turn_id: userTurnId,
    },
  ],
  segments: [],
})

// Opens a chat in the chat project already shown.
const selectActiveConversation = (conversationId: string | null) => {
  const projectPath = useStore.getState().activeProjectPath
  if (projectPath) useStore.getState().updateProjectSessionState(projectPath, { conversationId })
}

const resetProjectScopeState = () => {
  {
useStore.setState({...useStore.getState(),
viewMode: 'projects',
activeProjectPath: null,
activeFlow: null,
workingDir: DEFAULT_WORKING_DIRECTORY,
projectRegistry: {},
projectSessionsByPath: {},
projectRegistrationError: null,
recentProjectPaths: [],
homeConversationCache: {
      conversationsById: {},
      summariesByProjectPath: {},
    },
homeThreadSummariesStatusByProjectPath: {},
homeThreadSummariesErrorByProjectPath: {},
homeProjectSessionsByPath: {},
preferredHomeSidebarPrimarySplitRatio: null,
homeConversationSessionsById: {},
homeProjectGitMetadataByPath: {},
uiDefaults: {
      llm_model: 'gpt-5.4',
      llm_provider: 'codex',
      reasoning_effort: '',
    }});
useStore.getState().setRunsSelectedRunId(null);
}
}

const renderProjectsPanel = () =>
  render(
    <>
      <TestConversationLiveBridge />
      <HomeSessionController />
      <ProjectsPanel />
    </>,
  )

const renderProjectsPanelWithoutHomeController = () => render(<ProjectsPanel />)

describe('ProjectsPanel', () => {
  beforeEach(() => {
    setViewportWidth(DEFAULT_VIEWPORT_WIDTH)
    resetProjectScopeState()
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
      if (url.includes('/workspace/api/projects/browse')) {
        return new Response(JSON.stringify({ current_path: '/tmp', parent_path: '/', entries: [] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url.includes('/workspace/api/projects/metadata')) {
        return new Response(JSON.stringify({ branch: 'main', commit: 'abcdef0' }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url.includes('/workspace/api/projects/conversations')) {
        return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url.includes('/workspace/api/projects/register')) {
        return new Response(
          JSON.stringify({
            project_id: 'project-quick-switch',
            project_path: '/tmp/quick-switch-project',
            display_name: 'quick-switch-project',
            created_at: new Date().toISOString(),
            last_opened_at: new Date().toISOString(),
            last_accessed_at: null,
            is_favorite: false,
            active_conversation_id: null,
          }),
          {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          },
        )
      }
      if (url.includes('/workspace/api/projects')) {
        return new Response(
          JSON.stringify([
            {
              project_id: 'project-quick-switch',
              project_path: '/tmp/quick-switch-project',
              display_name: 'quick-switch-project',
              created_at: new Date().toISOString(),
              last_opened_at: new Date().toISOString(),
              last_accessed_at: null,
              is_favorite: false,
              active_conversation_id: null,
            },
          ]),
          {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          },
        )
      }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )
  })

  afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('renders chats grouped by project in the side panel, with no event log', async () => {
    renderProjectsPanel()

    expect(screen.getByTestId('side-panel-title')).toHaveTextContent('Chats')
    expect(screen.getByTestId('project-thread-list')).toBeVisible()
    expect(screen.queryByTestId('project-event-log-surface')).not.toBeInTheDocument()
    expect(
      within(screen.getByTestId('project-ai-conversation-surface')).getByText('Pick a chat, or start a new one.'),
    ).toBeVisible()

    const group = await screen.findByTestId('chats-project-group')
    expect(group).toHaveAttribute('data-project-path', '/tmp/quick-switch-project')
    expect(within(group).getByTestId('chats-project-name')).toHaveTextContent('quick-switch-project')
  })

  it('surfaces a project registry bootstrap error on refresh', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects') && !url.includes('/workspace/api/projects/conversations') && !url.includes('/workspace/api/projects/metadata') && !url.includes('/workspace/api/projects/register') && !url.includes('/workspace/api/projects/browse')) {
          return new Response(JSON.stringify({ detail: 'workspace registry unavailable' }), {
            status: 503,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/browse')) {
          return new Response(JSON.stringify({ current_path: '/tmp', parent_path: '/', entries: [] }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abcdef0' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByTestId('project-panel-error')).toHaveTextContent('workspace registry unavailable')
    })
    expect(useStore.getState().projectRegistry).toEqual({})
  })

  it('shows empty states when no chat is open', async () => {
    renderProjectsPanelWithoutHomeController()

    await waitFor(() => {
      expect(useStore.getState().projectRegistry['/tmp/quick-switch-project']).toBeDefined()
    })

    // The only project opens, and says a first message starts a chat there.
    const surface = screen.getByTestId('project-ai-conversation-surface')
    expect(await within(surface).findByText('New chat in quick-switch-project')).toBeVisible()
    expect(within(surface).getByTestId('chat-title')).toHaveTextContent('New chat')
  })

  it('shows the chat\'s project in its composer and a new-chat control', async () => {
    act(() => {
      useStore.getState().registerProject('/tmp/quick-switch-project')
      useStore.getState().setActiveProjectPath('/tmp/quick-switch-project')
    })

    renderProjectsPanel()

    expect(screen.getByTestId('project-thread-new-button')).toBeVisible()
    expect(screen.getByTestId('chat-project')).toHaveTextContent('quick-switch-project')
    // Before the first message, the chat's project can still change.
    expect(screen.getByTestId('new-chat-project-button')).toHaveTextContent(/^in\s*quick-switch-project$/)
    expect(screen.getByTestId('new-chat-project-button')).toHaveAccessibleName('New chat in quick-switch-project; change project')
    const group = screen.getAllByTestId('chats-project-group').find((entry) => entry.dataset.projectPath === '/tmp/quick-switch-project')!
    await waitFor(() => {
      expect(group).toHaveTextContent('No chats yet.')
    })
  })

  it('renders the sent message at once and swaps in the server turn with the same id', async () => {
    const user = userEvent.setup()
    let resolveTurnResponse: ((response: Response) => void) | null = null
    let clientTurnId = ''
    let conversationId = ''

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(JSON.stringify({ detail: 'Unknown conversation' }), {
            status: 404,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          clientTurnId = clientTurnIdOf(init)
          conversationId = conversationIdOf(url)
          return await new Promise<Response>((resolve) => {
            resolveTurnResponse = resolve
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Show this message immediately.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))

    // Shown before the server answers; the composer clears at once.
    const pendingHistory = await screen.findByTestId('project-ai-conversation-history-list')
    expect(within(pendingHistory).getAllByText('Show this message immediately.')).toHaveLength(1)
    expect(screen.getByTestId('project-ai-conversation-input')).toHaveValue('')
    expect(clientTurnId).toMatch(/^turn-/)
    expect(screen.getByTestId('project-ai-conversation-send-button')).toHaveAccessibleName('Sending...')
    expect(screen.getByTestId('project-ai-conversation-send-button')).toBeDisabled()

    resolveTurnResponse?.(
      new Response(
        JSON.stringify(conversationAcceptance(conversationFixture({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          turns: [
            {
              id: clientTurnId,
              role: 'user',
              content: 'Show this message immediately.',
              timestamp: '2026-03-06T21:45:00Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
            },
            {
              id: 'turn-assistant-1',
              role: 'assistant',
              content: '',
              timestamp: '2026-03-06T21:45:02Z',
              status: 'pending',
              kind: 'message',
              artifact_id: null,
              parent_turn_id: clientTurnId,
            },
          ],
        }), clientTurnId, { assistant_turn_id: 'turn-assistant-1' })),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      ),
    )

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-send-button')).toHaveAccessibleName('Send to the running turn')
    })
    expect(screen.getByTestId('project-ai-conversation-input')).toHaveValue('')
    const history = screen.getByTestId('project-ai-conversation-history-list')
    expect(within(history).getAllByText('Show this message immediately.')).toHaveLength(1)
    expect(history).not.toHaveTextContent('Visible.')
    expect(screen.getByTestId('project-ai-conversation-history-list')).not.toHaveTextContent('Worked for')
    expect(screen.getByTestId('project-ai-conversation-send-button')).toHaveAccessibleName('Send to the running turn')
  })

  it('keeps a sent message on one row through unrelated updates and a delivery reported after the response', async () => {
    const user = userEvent.setup()
    const posts: { url: string; body: Record<string, unknown>; respond: (response: Response) => void }[] = []
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(JSON.stringify({ detail: 'Unknown conversation' }), {
            status: 404,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          return await new Promise<Response>((respond) => {
            posts.push({ url, body: JSON.parse(String(init.body)), respond })
          })
        }
        return new Response(JSON.stringify({}), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }),
    )
    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')
    renderProjectsPanel()

    const userTurn = (id: string, content: string) => ({
      id, role: 'user', content, timestamp: '2026-03-06T21:45:00Z', status: 'complete', kind: 'message', artifact_id: null,
    })
    const runningTurn = {
      id: 'turn-assistant-1', role: 'assistant', content: '', timestamp: '2026-03-06T21:45:02Z',
      status: 'streaming', kind: 'message', artifact_id: null,
    }
    const state = (conversationId: string, revision: number, turns: unknown[], segments: unknown[] = []) => conversationFixture({
      conversation_id: conversationId,
      project_path: '/tmp/chat-project',
      title: 'Thread',
      created_at: '2026-03-06T21:45:00Z',
      updated_at: '2026-03-06T21:45:00Z',
      revision_override: revision,
      turns,
      segments,
    })
    const rowOf = (text: string) => {
      const history = screen.getByTestId('project-ai-conversation-history-list')
      const matches = within(history).getAllByText(text)
      expect(matches).toHaveLength(1)
      return matches[0]!.closest('li')
    }

    // First message: an unrelated commit arrives while its POST is outstanding.
    await user.type(screen.getByTestId('project-ai-conversation-input'), 'First message.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))
    await waitFor(() => expect(posts).toHaveLength(1))
    const conversationId = conversationIdOf(posts[0]!.url)
    const firstId = String(posts[0]!.body.client_turn_id)
    const firstRow = await waitFor(() => rowOf('First message.'))
    act(() => dispatchConversationLive('conversation.window', conversationId, '/tmp/chat-project', conversationPage(state(conversationId, 1, []))))
    expect(rowOf('First message.')).toBe(firstRow)
    await act(async () => posts[0]!.respond(new Response(
      JSON.stringify(conversationAcceptance(state(conversationId, 3, [userTurn(firstId, 'First message.'), runningTurn]), firstId, { assistant_turn_id: 'turn-assistant-1' })),
      { status: 200, headers: { 'Content-Type': 'application/json' } },
    )))
    await waitFor(() => expect(screen.getByTestId('project-ai-conversation-send-button')).toHaveAccessibleName('Send to the running turn'))
    expect(rowOf('First message.')).toBe(firstRow)

    // Second message: delivered into the running turn, reported only after the POST returns.
    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Second message.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))
    await waitFor(() => expect(posts).toHaveLength(2))
    const secondId = String(posts[1]!.body.client_turn_id)
    const secondRow = await waitFor(() => rowOf('Second message.'))
    act(() => dispatchConversationLive('conversation.changes', conversationId, '/tmp/chat-project', liveChangesBatch([streamedSegmentRow({
      conversation_id: conversationId,
      project_path: '/tmp/chat-project',
      title: 'Thread',
      updated_at: '2026-03-06T21:45:03Z',
      revision: 4,
      event: { turn_id: 'turn-assistant-1', sequence: 1, timestamp: '2026-03-06T21:45:03Z', kind: 'content_delta', content_delta: 'Working' },
    })])))
    expect(rowOf('Second message.')).toBe(secondRow)
    await act(async () => posts[1]!.respond(new Response(
      JSON.stringify(conversationAcceptance(state(conversationId, 4, [userTurn(firstId, 'First message.'), runningTurn]), secondId, { assistant_turn_id: 'turn-assistant-1' })),
      { status: 200, headers: { 'Content-Type': 'application/json' } },
    )))
    expect(rowOf('Second message.')).toBe(secondRow)
    act(() => dispatchConversationLive('conversation.changes', conversationId, '/tmp/chat-project', liveChangesBatch([streamedSegmentRow({
      conversation_id: conversationId,
      project_path: '/tmp/chat-project',
      title: 'Thread',
      updated_at: '2026-03-06T21:45:04Z',
      revision: 5,
      event: {
        turn_id: 'turn-assistant-1',
        timestamp: '2026-03-06T21:45:04Z',
        kind: 'user_message_delivered',
        segment: {
          id: `segment-user-message-${secondId}`, turn_id: 'turn-assistant-1', order: 2, kind: 'user_message', role: 'user',
          status: 'complete', content: 'Second message.', timestamp: '2026-03-06T21:45:04Z', updated_at: '2026-03-06T21:45:04Z',
          completed_at: null, artifact_id: null, error: null, tool_call: null, source: null,
        },
      },
    })])))
    await waitFor(() => expect(useStore.getState().homeConversationSessionsById[conversationId]?.pendingMessages).toEqual([]))
    expect(rowOf('Second message.')).toBe(secondRow)
    expect(rowOf('First message.')).toBe(firstRow)
  })

  it('renders the assistant reply even when the backend canonicalizes project_path', async () => {
    const user = userEvent.setup()
    const requestedProjectPath = '/tmp/project-canonicalization'
    const canonicalProjectPath = '/private/tmp/project-canonicalization'

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(JSON.stringify({ detail: 'Unknown conversation' }), {
            status: 404,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          return new Response(
            JSON.stringify(conversationAcceptance(conversationFixture({
              conversation_id: conversationIdOf(url),
              project_path: canonicalProjectPath,
              title: 'Reply with a one-line acknowledgement only.',
              created_at: '2026-03-07T15:55:00Z',
              updated_at: '2026-03-07T15:55:04Z',
              revision: testRevisionFromTimestamp('2026-03-07T15:55:04Z'),
              turns: [
                {
                  id: clientTurnIdOf(init),
                  role: 'user',
                  content: 'Reply with a one-line acknowledgement only.',
                  timestamp: '2026-03-07T15:55:00Z',
                  kind: 'message',
                  artifact_id: null,
                },
                {
                  id: 'turn-assistant-1',
                  role: 'assistant',
                  content: 'Acknowledged.',
                  timestamp: '2026-03-07T15:55:04Z',
                  kind: 'message',
                  artifact_id: null,
                },
              ],
            }), clientTurnIdOf(init), { assistant_turn_id: 'turn-assistant-1' })),
            {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            },
          )
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject(requestedProjectPath)
    useStore.getState().setActiveProjectPath(requestedProjectPath)

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Reply with a one-line acknowledgement only.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Acknowledged.')
    })
  })

  it.each(['codex', 'claude-code', 'openai', 'openai_compatible'])('keeps Send enabled during an active %s turn, shows the queued message, and wires Stop', async (provider) => {
    const user = userEvent.setup()
    const sendRequests: string[] = []
    const activeSnapshot = (queued: object[]) => ({
            conversation_id: 'conversation-active-turn',
            conversation_handle: 'amber-otter',
            project_path: '/tmp/chat-project',
            title: 'Active thread',
            provider,
            created_at: '2026-03-15T14:05:00Z',
            updated_at: queued.length ? '2026-03-15T14:05:03Z' : '2026-03-15T14:05:02Z',
            turns: [
              {
                id: 'turn-user-1',
                role: 'user',
                content: 'Keep going.',
                timestamp: '2026-03-15T14:05:00Z',
                status: 'complete',
                kind: 'message',
                artifact_id: null,
              },
              {
                id: 'turn-assistant-1',
                role: 'assistant',
                content: '',
                timestamp: '2026-03-15T14:05:01Z',
                status: 'streaming',
                kind: 'message',
                artifact_id: null,
                parent_turn_id: 'turn-user-1',
              },
              ...queued,
            ],
            segments: [
              {
                id: 'segment-reasoning-1',
                turn_id: 'turn-assistant-1',
                order: 1,
                kind: 'reasoning',
                role: 'assistant',
                status: 'streaming',
                timestamp: '2026-03-15T14:05:02Z',
                updated_at: '2026-03-15T14:05:02Z',
                revision: testRevisionFromTimestamp('2026-03-15T14:05:02Z'),
                completed_at: null,
                content: 'Still working on it.',
                artifact_id: null,
                error: null,
                tool_call: null,
                source: null,
              },
            ],
          })

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.endsWith('/settings') && init?.method === 'PUT') {
          sendRequests.push(url)
          return new Response(JSON.stringify(conversationMutationAck(conversationFixture(activeSnapshot([])))), { status: 200 })
        }
        if (url.endsWith('/interrupt') && init?.method === 'POST') {
          sendRequests.push(url)
          expect(JSON.parse(String(init.body))).toEqual({ project_path: '/tmp/chat-project' })
          return new Response(JSON.stringify({ interrupted: true }), { status: 200 })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([
            {
              conversation_id: 'conversation-active-turn',
              conversation_handle: 'amber-otter',
              project_path: '/tmp/chat-project',
              title: 'Active thread',
              created_at: '2026-03-15T14:05:00Z',
              updated_at: '2026-03-15T14:05:02Z',
              revision: testRevisionFromTimestamp('2026-03-15T14:05:02Z'),
              last_message_preview: 'Still working on it.',
            },
          ], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/conversation-active-turn') && !url.includes('/turns')) {
          return new Response(JSON.stringify(conversationPage(conversationFixture(activeSnapshot([])))), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.endsWith('/turns') && init?.method === 'POST') {
          sendRequests.push(url)
          // The running turn could not take it, so the server queued it.
          return new Response(JSON.stringify(conversationAcceptance(conversationFixture(activeSnapshot([{
            id: clientTurnIdOf(init),
            role: 'user',
            content: 'Can I interrupt?',
            timestamp: '2026-03-15T14:05:03Z',
            status: 'queued',
            kind: 'message',
            artifact_id: null,
          }])), clientTurnIdOf(init), { status: 'queued' })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Thinking')
    })
    expect(screen.getByTestId('chat-handle')).toHaveAccessibleName('Copy chat ID amber-otter')
    expect(screen.getByTestId('chat-handle')).toHaveTextContent('amber-otter')
    expect(screen.getByTestId('chats-chat-row-meta')).toHaveTextContent(/^amber-otter · /)
    // A browser that refuses the clipboard is said so, not silently ignored.
    vi.spyOn(navigator.clipboard, 'writeText').mockRejectedValueOnce(new DOMException('Write permission denied.', 'NotAllowedError'))
    await user.click(screen.getByTestId('chat-handle'))
    expect(await screen.findByTestId('chat-handle-copy-failed')).toHaveTextContent('Couldn’t copy')
    expect(screen.getByTestId('chat-handle')).toHaveTextContent('amber-otter')

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Can I interrupt?')

    const sendButton = screen.getByTestId('project-ai-conversation-send-button')
    expect(sendButton).toBeEnabled()
    expect(sendButton).toHaveAccessibleName('Send to the running turn')

    await user.click(sendButton)

    await waitFor(() => expect(sendRequests).toEqual(['/workspace/api/conversations/conversation-active-turn/turns']))
    await waitFor(() => {
      expect(screen.getByTestId('message-delivery')).toHaveTextContent('Queued · starts when the current turn ends')
    })
    // The model stays editable during work; the running turn keeps what it started with.
    await chooseModel(user, 'Codex', 'GPT-5.4')
    await waitFor(() => expect(sendRequests).toContain('/workspace/api/conversations/conversation-active-turn/settings'))
    const stopButton = screen.getByTestId('project-chat-stop')
    expect(stopButton).toHaveAccessibleName('Stop')
    expect(stopButton).toHaveAttribute('title', 'Stop')
    expect(stopButton.parentElement).toBe(sendButton.parentElement)
    await user.click(stopButton)
    await waitFor(() => expect(sendRequests).toContain('/workspace/api/conversations/conversation-active-turn/interrupt'))
  })

  it('renders assistant tool calls before the completed assistant summary for the same turn', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(
            JSON.stringify(conversationPage(conversationFixture({
              conversation_id: 'conversation-ordering-1',
              project_path: '/tmp/chat-project',
              title: 'Ordering thread',
              created_at: '2026-03-07T19:45:43Z',
              updated_at: '2026-03-07T19:46:30Z',
              revision: testRevisionFromTimestamp('2026-03-07T19:46:30Z'),
              turns: [
                {
                  id: 'turn-user-1',
                  role: 'user',
                  content: 'Run ls then ps and summarize them.',
                  timestamp: '2026-03-07T19:46:00Z',
                  status: 'complete',
                  kind: 'message',
                  artifact_id: null,
                },
                {
                  id: 'turn-assistant-1',
                  role: 'assistant',
                  content: 'Summary after tools.',
                  timestamp: '2026-03-07T19:46:30Z',
                  status: 'complete',
                  kind: 'message',
                  artifact_id: null,
                  parent_turn_id: 'turn-user-1',
                },
              ],
              segments: [
                {
                  id: 'segment-tool-ls',
                  turn_id: 'turn-assistant-1',
                  order: 1,
                  kind: 'tool_call',
                  role: 'system',
                  status: 'completed',
                  timestamp: '2026-03-07T19:46:10Z',
                  updated_at: '2026-03-07T19:46:12Z',
                  revision: testRevisionFromTimestamp('2026-03-07T19:46:12Z'),
                  completed_at: '2026-03-07T19:46:12Z',
                  content: '',
                  artifact_id: null,
                  error: null,
                  tool_call: {
                    id: 'tool-ls',
                    kind: 'command_execution',
                    status: 'completed',
                    title: 'Run command',
                    command: "/bin/zsh -lc 'ls -la repo'",
                    output: 'AGENTS.md',
                    file_paths: [],
                  },
                  source: null,
                },
                {
                  id: 'segment-tool-ps',
                  turn_id: 'turn-assistant-1',
                  order: 2,
                  kind: 'tool_call',
                  role: 'system',
                  status: 'completed',
                  timestamp: '2026-03-07T19:46:20Z',
                  updated_at: '2026-03-07T19:46:22Z',
                  revision: testRevisionFromTimestamp('2026-03-07T19:46:22Z'),
                  completed_at: '2026-03-07T19:46:22Z',
                  content: '',
                  artifact_id: null,
                  error: null,
                  tool_call: {
                    id: 'tool-ps',
                    kind: 'command_execution',
                    status: 'completed',
                    title: 'Run command',
                    command: "/bin/zsh -lc 'ps -ef'",
                    output: 'PID TTY TIME CMD',
                    file_paths: [],
                  },
                  source: null,
                },
                {
                  id: 'segment-assistant-summary',
                  turn_id: 'turn-assistant-1',
                  order: 3,
                  kind: 'assistant_message',
                  role: 'assistant',
                  status: 'complete',
                  timestamp: '2026-03-07T19:46:30Z',
                  updated_at: '2026-03-07T19:46:30Z',
                  revision: testRevisionFromTimestamp('2026-03-07T19:46:30Z'),
                  completed_at: '2026-03-07T19:46:30Z',
                  content: 'Summary after tools.',
                  artifact_id: null,
                  error: null,
                  tool_call: null,
                  source: null,
                },
              ],
            }))),
            {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            },
          )
        }
        return new Response(JSON.stringify({ detail: 'not found' }), {
          status: 404,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')
    selectActiveConversation('conversation-ordering-1')

    renderProjectsPanel()

    const history = await screen.findByTestId('project-ai-conversation-history-list')
    // Both commands fold into one group row; the turn header carries the worked time.
    expect(history).toHaveTextContent('Ran 2 commands')
    expect(history).not.toHaveTextContent('Worked for')
    fireEvent.click(screen.getByTestId('project-tool-group-tool-ls'))
    const text = history.textContent ?? ''

    expect(text.indexOf('ls -la repo')).toBeGreaterThan(-1)
    expect(text.indexOf('ps -ef')).toBeGreaterThan(-1)
    expect(text.indexOf('worked 20s')).toBeGreaterThan(-1)
    expect(text.indexOf('Summary after tools.')).toBeGreaterThan(-1)
    expect(text.indexOf('worked 20s')).toBeLessThan(text.indexOf('ls -la repo'))
    expect(text.indexOf('ls -la repo')).toBeLessThan(text.indexOf('ps -ef'))
    expect(text.indexOf('ps -ef')).toBeLessThan(text.indexOf('Summary after tools.'))
  })

  it('renders tool calls collapsed by default and expands them on demand', async () => {
    const user = userEvent.setup()

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(
            JSON.stringify(conversationPage(conversationFixture({
              conversation_id: 'conversation-tool-collapse-1',
              project_path: '/tmp/chat-project',
              title: 'Collapsed tool call thread',
              created_at: '2026-03-07T19:45:43Z',
              updated_at: '2026-03-07T19:46:30Z',
              revision: testRevisionFromTimestamp('2026-03-07T19:46:30Z'),
              turns: [
                {
                  id: 'turn-user-1',
                  role: 'user',
                  content: 'Run ls and summarize it.',
                  timestamp: '2026-03-07T19:46:00Z',
                  status: 'complete',
                  kind: 'message',
                  artifact_id: null,
                },
                {
                  id: 'turn-assistant-1',
                  role: 'assistant',
                  content: 'Summary after tools.',
                  timestamp: '2026-03-07T19:46:30Z',
                  status: 'complete',
                  kind: 'message',
                  artifact_id: null,
                  parent_turn_id: 'turn-user-1',
                },
              ],
              segments: [
                {
                  id: 'segment-tool-ls',
                  turn_id: 'turn-assistant-1',
                  order: 1,
                  kind: 'tool_call',
                  role: 'system',
                  status: 'completed',
                  timestamp: '2026-03-07T19:46:12Z',
                  updated_at: '2026-03-07T19:46:12Z',
                  revision: testRevisionFromTimestamp('2026-03-07T19:46:12Z'),
                  completed_at: '2026-03-07T19:46:12Z',
                  content: '',
                  artifact_id: null,
                  error: null,
                  tool_call: {
                    id: 'tool-ls',
                    kind: 'command_execution',
                    status: 'completed',
                    title: 'Run command',
                    command: "/bin/zsh -lc 'ls -la repo'",
                    output: 'AGENTS.md\nREADME.md',
                    file_paths: [],
                  },
                  source: null,
                },
                {
                  id: 'segment-assistant-summary',
                  turn_id: 'turn-assistant-1',
                  order: 2,
                  kind: 'assistant_message',
                  role: 'assistant',
                  status: 'complete',
                  timestamp: '2026-03-07T19:46:30Z',
                  updated_at: '2026-03-07T19:46:30Z',
                  revision: testRevisionFromTimestamp('2026-03-07T19:46:30Z'),
                  completed_at: '2026-03-07T19:46:30Z',
                  content: 'Summary after tools.',
                  artifact_id: null,
                  error: null,
                  tool_call: null,
                  source: null,
                },
              ],
            }))),
            {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            },
          )
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')
    selectActiveConversation('conversation-tool-collapse-1')

    renderProjectsPanel()

    await waitFor(() => {
      // Commands display without their shell wrapper; the full command stays in the tooltip.
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('ls -la repo')
    })
    expect(screen.queryByText(/AGENTS\.md/)).not.toBeInTheDocument()

    await user.click(screen.getByTestId('project-tool-call-toggle-tool-ls'))

    expect(screen.getByText(/AGENTS\.md/)).toBeInTheDocument()
    expect(screen.getByText(/README\.md/)).toBeInTheDocument()
  })

  it('opens thinking summaries by default and collapses the details on demand', async () => {
    const user = userEvent.setup()

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(
            JSON.stringify(conversationPage(conversationFixture({
              conversation_id: 'conversation-thinking-collapse-1',
              project_path: '/tmp/chat-project',
              title: 'Collapsed thinking thread',
              created_at: '2026-03-07T20:10:00Z',
              updated_at: '2026-03-07T20:10:04Z',
              revision: testRevisionFromTimestamp('2026-03-07T20:10:04Z'),
              turns: [
                {
                  id: 'turn-user-1',
                  role: 'user',
                  content: 'What are you doing?',
                  timestamp: '2026-03-07T20:10:00Z',
                  status: 'complete',
                  kind: 'message',
                  artifact_id: null,
                },
                {
                  id: 'turn-assistant-1',
                  role: 'assistant',
                  content: '',
                  timestamp: '2026-03-07T20:10:01Z',
                  status: 'streaming',
                  kind: 'message',
                  artifact_id: null,
                  parent_turn_id: 'turn-user-1',
                },
              ],
              segments: [
                {
                  id: 'segment-reasoning-1',
                  turn_id: 'turn-assistant-1',
                  order: 1,
                  kind: 'reasoning',
                  role: 'assistant',
                  status: 'streaming',
                  timestamp: '2026-03-07T20:10:02Z',
                  updated_at: '2026-03-07T20:10:02Z',
                  revision: testRevisionFromTimestamp('2026-03-07T20:10:02Z'),
                  completed_at: null,
                  content: '**Considering proposal** Looking for the smallest safe change first.',
                  artifact_id: null,
                  error: null,
                  tool_call: null,
                  source: null,
                },
              ],
            }))),
            {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            },
          )
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')
    selectActiveConversation('conversation-thinking-collapse-1')

    renderProjectsPanel()

    // The toggle sits in the sheet header, outside the scrolling transcript body.
    const showThinking = await screen.findByRole('button', { name: 'Hide thinking' })
    expect(showThinking.closest('header')).not.toBeNull()
    expect(screen.getByTestId('project-ai-conversation-body')).not.toContainElement(showThinking)
    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Considering proposal')
    })
    expect(screen.getByText('Looking for the smallest safe change first.')).toBeInTheDocument()

    await user.click(screen.getByTestId('project-thinking-toggle-segment-reasoning-1'))

    expect(screen.queryByText('Looking for the smallest safe change first.')).not.toBeInTheDocument()
  })

  it('replays stream events that arrive before the initial conversation snapshot', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      url: string
      onmessage: ((event: MessageEvent) => void) | null = null

      constructor(url: string) {
        this.url = url
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    let resolveSnapshot: ((response: Response) => void) | null = null
    let snapshotFetchCount = 0
    const initialSnapshot = conversationFixture({
      conversation_id: 'conversation-pre-snapshot-replay',
      project_path: '/tmp/chat-project',
      title: 'Pre-snapshot replay',
      created_at: '2026-03-07T15:30:00Z',
      updated_at: '2026-03-07T15:30:01Z',
      revision: testRevisionFromTimestamp('2026-03-07T15:30:01Z'),
      turns: [
        {
          id: 'turn-user-1',
          role: 'user',
          content: 'Start from the real snapshot.',
          timestamp: '2026-03-07T15:30:00Z',
          status: 'complete',
          kind: 'message',
          artifact_id: null,
        },
      ],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      proposed_plans: [],
    })
    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([
            {
              conversation_id: 'conversation-pre-snapshot-replay',
              project_path: '/tmp/chat-project',
              title: 'Pre-snapshot replay',
              created_at: '2026-03-07T15:30:00Z',
              updated_at: '2026-03-07T15:30:01Z',
              revision: testRevisionFromTimestamp('2026-03-07T15:30:01Z'),
              last_message_preview: 'Start from the real snapshot.',
            },
          ], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/conversation-pre-snapshot-replay') && !url.includes('/events')) {
          snapshotFetchCount += 1
          return await new Promise<Response>((resolve) => {
            resolveSnapshot = resolve
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')
    selectActiveConversation('conversation-pre-snapshot-replay')

    renderProjectsPanel()

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })
    expect(MockEventSource.instances).toHaveLength(1)
    expect(snapshotFetchCount).toBe(1)

    // The stream opens with its own window and goes live while the page request is still out.
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveWindowData(initialSnapshot),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: 'conversation-pre-snapshot-replay',
          project_path: '/tmp/chat-project',
          revision: testRevisionFromTimestamp('2026-03-07T15:30:02Z'),
          turn: {
            id: 'turn-assistant-live',
            role: 'assistant',
            content: 'Working on the streamed update.',
            timestamp: '2026-03-07T15:30:02Z',
            status: 'streaming',
            kind: 'message',
            artifact_id: null,
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: 'conversation-pre-snapshot-replay',
          project_path: '/tmp/chat-project',
          title: 'Pre-snapshot replay',
          updated_at: '2026-03-07T15:30:02Z',
          revision: testRevisionFromTimestamp('2026-03-07T15:30:02Z'),
          event: {
            id: 'event-assistant-delta-live',
            turn_id: 'turn-assistant-live',
            sequence: 1,
            timestamp: '2026-03-07T15:30:02Z',
            kind: 'content_delta',
              channel: 'assistant',
            content_delta: 'Working on the streamed update.',
          },
        }),
      } as MessageEvent)
    })

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Working on the streamed update.')
    })

    // The page read before those changes lands last; the newer live rows survive it.
    resolveSnapshot?.(
      new Response(
        JSON.stringify(conversationPage(initialSnapshot)),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      ),
    )

    const history = await screen.findByTestId('project-ai-conversation-history-list')
    await waitFor(() => {
      expect(history).toHaveTextContent('Start from the real snapshot.')
      expect(history).toHaveTextContent('Working on the streamed update.')
    })
    expect(snapshotFetchCount).toBe(1)
    expect(within(history).getAllByText('Working on the streamed update.')).toHaveLength(1)
  })

  it('ignores a stale send-response snapshot after the stream has already advanced the turn', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      url: string
      onmessage: ((event: MessageEvent) => void) | null = null

      constructor(url: string) {
        this.url = url
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    const user = userEvent.setup()
    let resolveTurnResponse: ((response: Response) => void) | null = null

    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          const conversationId = decodeURIComponent(url.match(/\/workspace\/api\/conversations\/([^/?]+)/)?.[1] ?? 'conversation-stale-stream')
          return new Response(JSON.stringify(conversationPage(buildPendingSendSnapshot({
            conversationId,
            title: 'Keep the streamed thinking visible.',
            userContent: 'Keep the streamed thinking visible.',
            createdAt: '2026-03-07T15:31:00Z',
            updatedAt: '2026-03-07T15:31:01Z',
          }))), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          return await new Promise<Response>((resolve) => {
            resolveTurnResponse = resolve
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Keep the streamed thinking visible.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))
    const conversationId = useStore.getState().projectSessionsByPath['/tmp/chat-project']?.conversationId
    expect(conversationId).toBeTruthy()

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })

    // The live stream opens the new chat with its window, as the server does.
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveWindowData(buildPendingSendSnapshot({
          conversationId: conversationId!,
          title: 'Keep the streamed thinking visible.',
          userContent: 'Keep the streamed thinking visible.',
          createdAt: '2026-03-07T15:31:00Z',
          updatedAt: '2026-03-07T15:31:01Z',
        })),
      } as MessageEvent)
    })
    // A chat started here is not asked for before the server has it.
    expect(vi.mocked(fetch).mock.calls.some(([input, init]) => !init?.method && resolveRequestUrl(input).includes(`/conversations/${conversationId}?`))).toBe(false)

    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          revision: testRevisionFromTimestamp('2026-03-07T15:31:02Z'),
          turn: {
            id: 'turn-assistant-live',
            role: 'assistant',
            content: '',
            timestamp: '2026-03-07T15:31:02Z',
            status: 'streaming',
            kind: 'message',
            artifact_id: null,
            parent_turn_id: 'turn-user-1',
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Keep the streamed thinking visible.',
          updated_at: '2026-03-07T15:31:02Z',
          revision: testRevisionFromTimestamp('2026-03-07T15:31:02Z'),
          event: {
            id: 'event-reasoning-live',
            turn_id: 'turn-assistant-live',
            sequence: 1,
            timestamp: '2026-03-07T15:31:02Z',
            kind: 'content_delta',
              channel: 'reasoning',
            content_delta: 'Scanning the project layout first.',
            segment_id: 'segment-reasoning-live',
            segment: {
              id: 'segment-reasoning-live',
              turn_id: 'turn-assistant-live',
              order: 1,
              kind: 'reasoning',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-07T15:31:02Z',
              updated_at: '2026-03-07T15:31:02Z',
              revision: testRevisionFromTimestamp('2026-03-07T15:31:02Z'),
              completed_at: null,
              content: 'Scanning the project layout first.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          },
        }),
      } as MessageEvent)
    })

    await screen.findByRole('button', { name: 'Hide thinking' })
    await screen.findByRole('button', { name: 'Thinking', expanded: true })

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Scanning the project layout first.')
    })

    resolveTurnResponse?.(
      new Response(
        JSON.stringify(conversationAcceptance(conversationFixture({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Keep the streamed thinking visible.',
          created_at: '2026-03-07T15:31:00Z',
          updated_at: '2026-03-07T15:31:02Z',
          revision: testRevisionFromTimestamp('2026-03-07T15:31:02Z'),
          turns: [
            {
              id: 'turn-user-1',
              role: 'user',
              content: 'Keep the streamed thinking visible.',
              timestamp: '2026-03-07T15:31:00Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
            },
            {
              id: 'turn-assistant-live',
              role: 'assistant',
              content: '',
              timestamp: '2026-03-07T15:31:01Z',
              status: 'pending',
              kind: 'message',
              artifact_id: null,
              parent_turn_id: 'turn-user-1',
            },
          ],
          segments: [
            {
              id: 'segment-reasoning-live',
              turn_id: 'turn-assistant-live',
              order: 1,
              kind: 'reasoning',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-07T15:31:02Z',
              updated_at: '2026-03-07T15:31:02Z',
              revision: testRevisionFromTimestamp('2026-03-07T15:31:02Z'),
              completed_at: null,
              content: 'Scanning the project layout first.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          ],
        }), 'turn-user-1', { assistant_turn_id: 'turn-assistant-live' })),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      ),
    )

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Scanning the project layout first.')
    })
  })

  it('renders flow run request cards, approves them, and opens the launched run', async () => {
    const user = userEvent.setup()
    const reviewCalls: Array<{ url: string; body: Record<string, unknown> }> = []

    const pendingSnapshot = conversationFixture({
      conversation_id: 'conversation-flow-run',
      conversation_handle: 'amber-otter',
      project_path: '/tmp/chat-project',
      title: 'Run implementation',
      created_at: '2026-03-09T21:00:00Z',
      updated_at: '2026-03-09T21:00:03Z',
      revision: testRevisionFromTimestamp('2026-03-09T21:00:03Z'),
      turns: [
        {
          id: 'turn-user-flow-run',
          role: 'user',
          content: 'Kick off implementation.',
          timestamp: '2026-03-09T21:00:00Z',
          status: 'complete',
          kind: 'message',
          artifact_id: null,
        },
        {
          id: 'turn-assistant-flow-run',
          role: 'assistant',
          content: 'I can request that launch.',
          timestamp: '2026-03-09T21:00:01Z',
          status: 'complete',
          kind: 'message',
          artifact_id: null,
        },
      ],
      segments: [
        {
          id: 'segment-artifact-flow-run-request-inline',
          turn_id: 'turn-assistant-flow-run',
          order: 1,
          kind: 'flow_run_request',
          role: 'system',
          status: 'complete',
          timestamp: '2026-03-09T21:00:02Z',
          updated_at: '2026-03-09T21:00:02Z',
          revision: testRevisionFromTimestamp('2026-03-09T21:00:02Z'),
          completed_at: '2026-03-09T21:00:02Z',
          content: '',
          artifact_id: 'flow-run-request-inline',
          error: null,
          tool_call: null,
          source: null,
        },
      ],

      flow_run_requests: [
        {
          id: 'flow-run-request-inline',
          created_at: '2026-03-09T21:00:02Z',
          updated_at: '2026-03-09T21:00:02Z',
          revision: testRevisionFromTimestamp('2026-03-09T21:00:02Z'),
          flow_name: 'test-dispatch.dot',
          summary: 'Run implementation for the approved scope.',
          project_path: '/tmp/chat-project',
          conversation_id: 'conversation-flow-run',
          source_turn_id: 'turn-assistant-flow-run',
          source_segment_id: 'segment-artifact-flow-run-request-inline',
          status: 'pending',
          goal: 'Implement the approved scope.',
          model: 'gpt-5.4',
          run_id: null,
          launch_error: null,
          review_message: null,
        },
      ],
    })

    const launchedSnapshot = conversationFixture({
      ...pendingSnapshot,
      updated_at: '2026-03-09T21:00:05Z',
      revision: testRevisionFromTimestamp('2026-03-09T21:00:05Z'),
      flow_run_requests: [
        {
          ...pendingSnapshot.flow_run_requests[0],
          updated_at: '2026-03-09T21:00:05Z',
          revision: testRevisionFromTimestamp('2026-03-09T21:00:05Z'),
          status: 'launched',
          run_id: 'run-flow-123',
          review_message: 'Approved for launch.',
        },
      ],
    })

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([
            {
              conversation_id: 'conversation-flow-run',
              conversation_handle: 'amber-otter',
              project_path: '/tmp/chat-project',
              title: 'Run implementation',
              created_at: '2026-03-09T21:00:00Z',
              updated_at: '2026-03-09T21:00:03Z',
              revision: testRevisionFromTimestamp('2026-03-09T21:00:03Z'),
              last_message_preview: 'I can request that launch.',
            },
          ], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/conversation-flow-run/flow-run-requests/flow-run-request-inline/review')) {
          reviewCalls.push({
            url,
            body: JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>,
          })
          return new Response(JSON.stringify(conversationMutationAck(launchedSnapshot)), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/conversation-flow-run') && !init?.method) {
          return new Response(JSON.stringify(conversationPage(pendingSnapshot)), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response('Not found', { status: 404 })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')
    useStore.getState().updateProjectSessionState('/tmp/chat-project', {
      conversationId: 'conversation-flow-run',
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByTestId('project-flow-run-request-approve-button')).toBeVisible()
    })

    await user.click(screen.getByTestId('project-flow-run-request-approve-button'))

    await waitFor(() => {
      expect(reviewCalls).toHaveLength(1)
      expect(screen.getByTestId('project-flow-run-request-open-run-button')).toBeVisible()
    })

    expect(reviewCalls[0]?.body).toMatchObject({
      project_path: '/tmp/chat-project',
      disposition: 'approved',
      message: 'Approved for launch.',
    })

    await user.click(screen.getByTestId('project-flow-run-request-open-run-button'))

    await waitFor(() => {
      expect(selectSelectedRunId(useStore.getState())).toBe('run-flow-123')
      expect(useStore.getState().viewMode).toBe('runs')
    })
  })

  it('renders proposed plan cards, approves them, and opens the launched implementation run', async () => {
    const user = userEvent.setup()
    const reviewCalls: Array<{ url: string; body: Record<string, unknown> }> = []

    const pendingSnapshot = conversationFixture({
      conversation_id: 'conversation-proposed-plan',
      conversation_handle: 'amber-otter',
      project_path: '/tmp/chat-project',
      chat_mode: 'plan',
      title: 'Plan review',
      created_at: '2026-03-09T21:00:00Z',
      updated_at: '2026-03-09T21:00:03Z',
      revision: testRevisionFromTimestamp('2026-03-09T21:00:03Z'),
      turns: [
        {
          id: 'turn-user-plan',
          role: 'user',
          content: 'Draft the implementation plan.',
          timestamp: '2026-03-09T21:00:00Z',
          status: 'complete',
          kind: 'message',
          artifact_id: null,
        },
        {
          id: 'turn-assistant-plan',
          role: 'assistant',
          content: '## Proposed steps\n\n1. Add the backend artifact.\n2. Wire the review UI.',
          timestamp: '2026-03-09T21:00:01Z',
          status: 'complete',
          kind: 'message',
          artifact_id: null,
        },
      ],
      segments: [
        {
          id: 'segment-plan-inline',
          turn_id: 'turn-assistant-plan',
          order: 1,
          kind: 'plan',
          role: 'assistant',
          status: 'complete',
          timestamp: '2026-03-09T21:00:02Z',
          updated_at: '2026-03-09T21:00:02Z',
          revision: testRevisionFromTimestamp('2026-03-09T21:00:02Z'),
          completed_at: '2026-03-09T21:00:02Z',
          content: '## Proposed steps\n\n1. Add the backend artifact.\n2. Wire the review UI.',
          artifact_id: 'proposed-plan-inline',
          error: null,
          tool_call: null,
          source: null,
        },
      ],
      flow_run_requests: [],
      flow_launches: [],
      proposed_plans: [
        {
          id: 'proposed-plan-inline',
          created_at: '2026-03-09T21:00:02Z',
          updated_at: '2026-03-09T21:00:02Z',
          revision: testRevisionFromTimestamp('2026-03-09T21:00:02Z'),
          title: 'Proposed steps',
          content: '## Proposed steps\n\n1. Add the backend artifact.\n2. Wire the review UI.',
          project_path: '/tmp/chat-project',
          conversation_id: 'conversation-proposed-plan',
          source_turn_id: 'turn-assistant-plan',
          source_segment_id: 'segment-plan-inline',
          status: 'pending_review',
          review_note: null,
          written_change_request_path: null,
          flow_launch_id: null,
          run_id: null,
          launch_error: null,
        },
      ],
    })

    const approvedSnapshot = conversationFixture({
      ...pendingSnapshot,
      updated_at: '2026-03-09T21:00:05Z',
      revision: testRevisionFromTimestamp('2026-03-09T21:00:05Z'),
      segments: [
        ...pendingSnapshot.segments,
        {
          id: 'segment-artifact-flow-launch-1',
          turn_id: 'turn-assistant-plan',
          order: 2,
          kind: 'flow_launch',
          role: 'system',
          status: 'complete',
          timestamp: '2026-03-09T21:00:05Z',
          updated_at: '2026-03-09T21:00:05Z',
          revision: testRevisionFromTimestamp('2026-03-09T21:00:05Z'),
          completed_at: '2026-03-09T21:00:05Z',
          content: '',
          artifact_id: 'flow-launch-1',
          error: null,
          tool_call: null,
          source: null,
        },
      ],
      flow_launches: [
        {
          id: 'flow-launch-1',
          created_at: '2026-03-09T21:00:05Z',
          updated_at: '2026-03-09T21:00:05Z',
          revision: testRevisionFromTimestamp('2026-03-09T21:00:05Z'),
          flow_name: 'software-development/implement-change-request.dot',
          summary: 'Implement approved change request: Proposed steps',
          project_path: '/tmp/chat-project',
          conversation_id: 'conversation-proposed-plan',
          source_turn_id: 'turn-assistant-plan',
          source_segment_id: 'segment-artifact-flow-launch-1',
          status: 'launched',
          goal: null,
          launch_context: null,
          model: null,
          run_id: 'run-plan-123',
          launch_error: null,
        },
      ],
      proposed_plans: [
        {
          ...pendingSnapshot.proposed_plans[0],
          updated_at: '2026-03-09T21:00:05Z',
          revision: testRevisionFromTimestamp('2026-03-09T21:00:05Z'),
          status: 'approved',
          review_note: 'Ready to implement.',
          written_change_request_path: '/tmp/chat-project/changes/CR-2026-0007-proposed-steps/request.md',
          flow_launch_id: 'flow-launch-1',
          run_id: 'run-plan-123',
        },
      ],
    })

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([
            {
              conversation_id: 'conversation-proposed-plan',
              conversation_handle: 'amber-otter',
              project_path: '/tmp/chat-project',
              title: 'Plan review',
              created_at: '2026-03-09T21:00:00Z',
              updated_at: '2026-03-09T21:00:03Z',
              revision: testRevisionFromTimestamp('2026-03-09T21:00:03Z'),
              last_message_preview: 'Draft the implementation plan.',
            },
          ], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/conversation-proposed-plan/proposed-plans/proposed-plan-inline/review')) {
          reviewCalls.push({
            url,
            body: JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>,
          })
          return new Response(JSON.stringify(conversationMutationAck(approvedSnapshot)), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/conversation-proposed-plan') && !init?.method) {
          return new Response(JSON.stringify(conversationPage(pendingSnapshot)), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response('Not found', { status: 404 })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')
    useStore.getState().updateProjectSessionState('/tmp/chat-project', {
      conversationId: 'conversation-proposed-plan',
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByTestId('project-proposed-plan-approve-button-proposed-plan-inline')).toBeVisible()
    })

    await user.type(screen.getByTestId('project-proposed-plan-review-note-proposed-plan-inline'), 'Ready to implement.')
    await user.click(screen.getByTestId('project-proposed-plan-approve-button-proposed-plan-inline'))

    await waitFor(() => {
      expect(reviewCalls).toHaveLength(1)
      expect(screen.getByTestId('project-proposed-plan-open-run-button-proposed-plan-inline')).toBeVisible()
    })

    expect(reviewCalls[0]?.body).toMatchObject({
      project_path: '/tmp/chat-project',
      disposition: 'approved',
      review_note: 'Ready to implement.',
    })

    await user.click(screen.getByTestId('project-proposed-plan-open-run-button-proposed-plan-inline'))

    await waitFor(() => {
      expect(selectSelectedRunId(useStore.getState())).toBe('run-plan-123')
      expect(useStore.getState().viewMode).toBe('runs')
    })
  })

  it('shows proposed-plan review controls from a streamed plan segment artifact sidecar', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      onmessage: ((event: MessageEvent<string>) => void) | null = null

      constructor(_url: string) {
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)

    const snapshotWithoutArtifact = conversationFixture({
      conversation_id: 'conversation-streamed-plan',
      conversation_handle: 'amber-otter',
      project_path: '/tmp/chat-project',
      chat_mode: 'plan',
      title: 'Plan review',
      created_at: '2026-03-09T21:00:00Z',
      updated_at: '2026-03-09T21:00:01Z',
      revision: testRevisionFromTimestamp('2026-03-09T21:00:01Z'),
      turns: [
        {
          id: 'turn-user-plan',
          role: 'user',
          content: 'Draft the implementation plan.',
          timestamp: '2026-03-09T21:00:00Z',
          status: 'complete',
          kind: 'message',
          artifact_id: null,
        },
        {
          id: 'turn-assistant-plan',
          role: 'assistant',
          content: '## Proposed steps',
          timestamp: '2026-03-09T21:00:01Z',
          status: 'streaming',
          kind: 'message',
          artifact_id: null,
        },
      ],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      proposed_plans: [],
    })

    const proposedPlan = {
      id: 'proposed-plan-inline',
      created_at: '2026-03-09T21:00:02Z',
      updated_at: '2026-03-09T21:00:02Z',
      revision: testRevisionFromTimestamp('2026-03-09T21:00:02Z'),
      title: 'Proposed steps',
      content: '## Proposed steps\n\n1. Add the backend artifact.\n2. Wire the review UI.',
      project_path: '/tmp/chat-project',
      conversation_id: 'conversation-streamed-plan',
      source_turn_id: 'turn-assistant-plan',
      source_segment_id: 'segment-plan-inline',
      status: 'pending_review',
      review_note: null,
      written_change_request_path: null,
      flow_launch_id: null,
      run_id: null,
      launch_error: null,
    }

    let snapshotFetchCount = 0
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([
            {
              conversation_id: 'conversation-streamed-plan',
              conversation_handle: 'amber-otter',
              project_path: '/tmp/chat-project',
              title: 'Plan review',
              created_at: '2026-03-09T21:00:00Z',
              updated_at: '2026-03-09T21:00:03Z',
              revision: testRevisionFromTimestamp('2026-03-09T21:00:03Z'),
              last_message_preview: 'Draft the implementation plan.',
            },
          ], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/conversation-streamed-plan') && !url.includes('/events')) {
          snapshotFetchCount += 1
          return new Response(JSON.stringify(conversationPage(snapshotWithoutArtifact)), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response('Not found', { status: 404 })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')
    useStore.getState().updateProjectSessionState('/tmp/chat-project', {
      conversationId: 'conversation-streamed-plan',
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })

    expect(screen.queryByTestId('project-proposed-plan-approve-button-proposed-plan-inline')).not.toBeInTheDocument()

    // The plan segment and its proposed-plan artifact commit in one live batch.
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveChangesData('conversation-streamed-plan', '/tmp/chat-project', [
          streamedSegmentRow({
            conversation_id: 'conversation-streamed-plan',
            project_path: '/tmp/chat-project',
            title: 'Plan review',
            updated_at: '2026-03-09T21:00:02Z',
            revision: testRevisionFromTimestamp('2026-03-09T21:00:02Z'),
            event: {
              turn_id: 'turn-assistant-plan',
              sequence: 1,
              timestamp: '2026-03-09T21:00:02Z',
              kind: 'content_completed',
              channel: 'assistant',
              segment: {
                id: 'segment-plan-inline',
                turn_id: 'turn-assistant-plan',
                order: 1,
                kind: 'plan',
                role: 'assistant',
                status: 'complete',
                timestamp: '2026-03-09T21:00:02Z',
                updated_at: '2026-03-09T21:00:02Z',
                revision: testRevisionFromTimestamp('2026-03-09T21:00:02Z'),
                completed_at: '2026-03-09T21:00:02Z',
                content: '## Proposed steps\n\n1. Add the backend artifact.\n2. Wire the review UI.',
                artifact_id: 'proposed-plan-inline',
                error: null,
                tool_call: null,
                source: null,
              },
            },
          }),
          artifactRow('conversation-streamed-plan', 'proposed_plans', proposedPlan, String(testRevisionFromTimestamp('2026-03-09T21:00:02Z')), 1),
        ]),
      } as MessageEvent<string>)
    })

    await waitFor(() => {
      expect(screen.getByTestId('project-proposed-plan-approve-button-proposed-plan-inline')).toBeVisible()
    })
    expect(screen.getByTestId('project-proposed-plan-reject-button-proposed-plan-inline')).toBeVisible()
    expect(snapshotFetchCount).toBe(1)
  })

  it('returns the send button to Send once the assistant turn completes even if the original POST is still pending', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      url: string
      onmessage: ((event: MessageEvent) => void) | null = null

      constructor(url: string) {
        this.url = url
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    const user = userEvent.setup()
    let resolveTurnResponse: ((response: Response) => void) | null = null

    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          const conversationId = decodeURIComponent(url.match(/\/workspace\/api\/conversations\/([^/?]+)/)?.[1] ?? 'conversation-completes-before-post')
          return new Response(JSON.stringify(conversationPage(buildPendingSendSnapshot({
            conversationId,
            title: 'Stream this reply.',
            userContent: 'Stream this reply.',
            createdAt: '2026-03-07T15:30:00Z',
            updatedAt: '2026-03-07T15:30:01Z',
          }))), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          return await new Promise<Response>((resolve) => {
            resolveTurnResponse = resolve
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Stream this reply.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))
    const conversationId = useStore.getState().projectSessionsByPath['/tmp/chat-project']?.conversationId
    expect(conversationId).toBeTruthy()

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })

    // The live stream opens the new chat with its window, as the server does.
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveWindowData(buildPendingSendSnapshot({
          conversationId: conversationId!,
          title: 'Stream this reply.',
          userContent: 'Stream this reply.',
          createdAt: '2026-03-07T15:30:00Z',
          updatedAt: '2026-03-07T15:30:01Z',
        })),
      } as MessageEvent)
    })

    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          revision: testRevisionFromTimestamp('2026-03-07T15:30:02Z'),
          turn: {
            id: 'turn-assistant-live',
            role: 'assistant',
            content: '',
            timestamp: '2026-03-07T15:30:02Z',
            status: 'streaming',
            kind: 'message',
            artifact_id: null,
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Stream this reply.',
          updated_at: '2026-03-07T15:30:02Z',
          revision: testRevisionFromTimestamp('2026-03-07T15:30:02Z'),
          event: {
            id: 'event-assistant-delta-live',
            turn_id: 'turn-assistant-live',
            sequence: 1,
            timestamp: '2026-03-07T15:30:02Z',
            kind: 'content_delta',
              channel: 'assistant',
            content_delta: 'Working on',
          },
        }),
      } as MessageEvent)
    })

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-send-button')).toHaveAccessibleName('Send to the running turn')
    })

    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Stream this reply.',
          updated_at: '2026-03-07T15:30:04Z',
          revision: testRevisionFromTimestamp('2026-03-07T15:30:04Z'),
          event: {
            id: 'event-assistant-complete-live',
            turn_id: 'turn-assistant-live',
            sequence: 2,
            timestamp: '2026-03-07T15:30:04Z',
            kind: 'content_completed',
              channel: 'assistant',
            content_delta: 'Working on it.',
            segment: {
              id: 'segment-assistant-live',
              turn_id: 'turn-assistant-live',
              order: 2,
              kind: 'assistant_message',
              role: 'assistant',
              status: 'complete',
              timestamp: '2026-03-07T15:30:04Z',
              updated_at: '2026-03-07T15:30:04Z',
              revision: testRevisionFromTimestamp('2026-03-07T15:30:04Z'),
              completed_at: '2026-03-07T15:30:04Z',
              content: 'Working on it.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
              phase: 'final_answer',
            },
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          revision: testRevisionFromTimestamp('2026-03-07T15:30:04Z'),
          turn: {
            id: 'turn-assistant-live',
            role: 'assistant',
            content: 'Working on it.',
            timestamp: '2026-03-07T15:30:02Z',
            status: 'complete',
            kind: 'message',
            artifact_id: null,
          },
        }),
      } as MessageEvent)
    })

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Working on it.')
      expect(screen.getByTestId('project-ai-conversation-send-button')).toHaveAccessibleName('Send')
    })

    resolveTurnResponse?.(
      new Response(
        JSON.stringify(conversationAcceptance(conversationFixture({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Stream this reply.',
          created_at: '2026-03-07T15:30:00Z',
          updated_at: '2026-03-07T15:30:04Z',
          revision: testRevisionFromTimestamp('2026-03-07T15:30:04Z'),
          turns: [
            {
              id: 'turn-user-1',
              role: 'user',
              content: 'Stream this reply.',
              timestamp: '2026-03-07T15:30:00Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
            },
            {
              id: 'turn-assistant-live',
              role: 'assistant',
              content: 'Working on it.',
              timestamp: '2026-03-07T15:30:02Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
            },
          ],
          segments: [
            {
              id: 'segment-assistant-live',
              turn_id: 'turn-assistant-live',
              order: 1,
              kind: 'assistant_message',
              role: 'assistant',
              status: 'complete',
              timestamp: '2026-03-07T15:30:04Z',
              updated_at: '2026-03-07T15:30:04Z',
              revision: testRevisionFromTimestamp('2026-03-07T15:30:04Z'),
              completed_at: '2026-03-07T15:30:04Z',
              content: 'Working on it.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
              phase: 'final_answer',
            },
          ],
        }), 'turn-user-1', { assistant_turn_id: 'turn-assistant-live' })),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      ),
    )

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-send-button')).toHaveAccessibleName('Send')
    })
  })

  it('preserves reasoning, tool calls, and post-tool assistant text ordering when the final snapshot compacts transient events', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      url: string
      onmessage: ((event: MessageEvent) => void) | null = null

      constructor(url: string) {
        this.url = url
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    const user = userEvent.setup()
    let resolveTurnResponse: ((response: Response) => void) | null = null

    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          const conversationId = decodeURIComponent(url.match(/\/workspace\/api\/conversations\/([^/?]+)/)?.[1] ?? 'conversation-compacted-transient')
          return new Response(JSON.stringify(conversationPage(buildPendingSendSnapshot({
            conversationId,
            title: 'Draft a spec.',
            userContent: 'Draft a spec.',
            assistantTurnId: 'turn-assistant-1',
            createdAt: '2026-03-08T19:10:00Z',
            updatedAt: '2026-03-08T19:10:01Z',
          }))), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          return await new Promise<Response>((resolve) => {
            resolveTurnResponse = resolve
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Draft a spec.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))
    const conversationId = useStore.getState().projectSessionsByPath['/tmp/chat-project']?.conversationId
    expect(conversationId).toBeTruthy()

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })

    // The live stream opens the new chat with its window, as the server does.
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveWindowData(buildPendingSendSnapshot({
          conversationId: conversationId!,
          title: 'Draft a spec.',
          userContent: 'Draft a spec.',
          assistantTurnId: 'turn-assistant-1',
          createdAt: '2026-03-08T19:10:00Z',
          updatedAt: '2026-03-08T19:10:01Z',
        })),
      } as MessageEvent)
    })

    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          revision: testRevisionFromTimestamp('2026-03-08T19:10:02Z'),
          turn: {
            id: 'turn-assistant-1',
            role: 'assistant',
            content: 'I’m going to scan the repository structure first.',
            timestamp: '2026-03-08T19:10:01Z',
            status: 'streaming',
            kind: 'message',
            artifact_id: null,
            parent_turn_id: 'turn-user-1',
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Draft a spec.',
          updated_at: '2026-03-08T19:10:00Z',
          revision: testRevisionFromTimestamp('2026-03-08T19:10:01Z'),
          event: {
            id: 'event-reasoning-1',
            turn_id: 'turn-assistant-1',
            sequence: 0,
            timestamp: '2026-03-08T19:10:00Z',
            kind: 'content_delta',
              channel: 'reasoning',
            content_delta: 'Scanning the repository structure first.',
            segment_id: 'segment-reasoning-1',
            segment: {
              id: 'segment-reasoning-1',
              turn_id: 'turn-assistant-1',
              order: 1,
              kind: 'reasoning',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-08T19:10:00Z',
              updated_at: '2026-03-08T19:10:00Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:10:00Z'),
              completed_at: null,
              content: 'Scanning the repository structure first.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Draft a spec.',
          updated_at: '2026-03-08T19:10:01Z',
          revision: testRevisionFromTimestamp('2026-03-08T19:10:01Z'),
          event: {
            id: 'event-assistant-delta-1',
            turn_id: 'turn-assistant-1',
            sequence: 1,
            timestamp: '2026-03-08T19:10:01Z',
            kind: 'content_delta',
              channel: 'assistant',
            content_delta: 'I’m going to scan the repository structure first.',
            segment_id: 'segment-assistant-1',
            segment: {
              id: 'segment-assistant-1',
              turn_id: 'turn-assistant-1',
              order: 2,
              kind: 'assistant_message',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-08T19:10:01Z',
              updated_at: '2026-03-08T19:10:01Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:10:01Z'),
              completed_at: null,
              content: 'I’m going to scan the repository structure first.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Draft a spec.',
          updated_at: '2026-03-08T19:10:02Z',
          revision: testRevisionFromTimestamp('2026-03-08T19:10:02Z'),
          event: {
            id: 'event-tool-started-1',
            turn_id: 'turn-assistant-1',
            sequence: 2,
            timestamp: '2026-03-08T19:10:02Z',
            kind: 'tool_call_started',
            tool_call_id: 'tool-ls',
            tool_call: {
              id: 'tool-ls',
              kind: 'command_execution',
              status: 'running',
              title: 'Run command',
              command: "/bin/zsh -lc 'ls -la repo'",
              output: null,
              file_paths: [],
            },
            segment_id: 'segment-tool-ls',
            segment: {
              id: 'segment-tool-ls',
              turn_id: 'turn-assistant-1',
              order: 3,
              kind: 'tool_call',
              role: 'system',
              status: 'running',
              timestamp: '2026-03-08T19:10:02Z',
              updated_at: '2026-03-08T19:10:02Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:10:02Z'),
              completed_at: null,
              content: '',
              artifact_id: null,
              error: null,
              tool_call: {
                id: 'tool-ls',
                kind: 'command_execution',
                status: 'running',
                title: 'Run command',
                command: "/bin/zsh -lc 'ls -la repo'",
                output: null,
                file_paths: [],
              },
              source: null,
            },
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Draft a spec.',
          updated_at: '2026-03-08T19:10:03Z',
          revision: testRevisionFromTimestamp('2026-03-08T19:10:03Z'),
          event: {
            id: 'event-assistant-delta-2',
            turn_id: 'turn-assistant-1',
            sequence: 3,
            timestamp: '2026-03-08T19:10:03Z',
            kind: 'content_delta',
              channel: 'assistant',
            content_delta: 'I found the main entry points and can summarize them.',
            segment_id: 'segment-assistant-2',
            segment: {
              id: 'segment-assistant-2',
              turn_id: 'turn-assistant-1',
              order: 4,
              kind: 'assistant_message',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-08T19:10:03Z',
              updated_at: '2026-03-08T19:10:03Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:10:03Z'),
              completed_at: null,
              content: 'I found the main entry points and can summarize them.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          },
        }),
      } as MessageEvent)
    })

    await screen.findByRole('button', { name: 'Hide thinking' })
    await screen.findByRole('button', { name: 'Thinking', expanded: true })
    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Scanning the repository structure first.')
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('I found the main entry points and can summarize them.')
    })

    resolveTurnResponse?.(
      new Response(
        JSON.stringify(conversationAcceptance(conversationFixture({
          conversation_id: conversationId,
          revision_override: 9_999_999_999,
          project_path: '/tmp/chat-project',
          title: 'Draft a spec.',
          created_at: '2026-03-08T19:10:00Z',
          updated_at: '2026-03-08T19:10:04Z',
          revision: testRevisionFromTimestamp('2026-03-08T19:10:04Z'),
          turns: [
            {
              id: 'turn-user-1',
              role: 'user',
              content: 'Draft a spec.',
              timestamp: '2026-03-08T19:10:00Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
            },
            {
              id: 'turn-assistant-1',
              role: 'assistant',
              content: 'I’m going to scan the repository structure first. I found the main entry points and can summarize them.',
              timestamp: '2026-03-08T19:10:01Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
              parent_turn_id: 'turn-user-1',
            },
          ],
          segments: [
            {
              id: 'segment-reasoning-1',
              turn_id: 'turn-assistant-1',
              order: 1,
              kind: 'reasoning',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-08T19:10:00Z',
              updated_at: '2026-03-08T19:10:00Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:10:00Z'),
              completed_at: null,
              content: 'Scanning the repository structure first.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
            {
              id: 'segment-tool-ls',
              turn_id: 'turn-assistant-1',
              order: 2,
              kind: 'tool_call',
              role: 'system',
              status: 'completed',
              timestamp: '2026-03-08T19:10:02Z',
              updated_at: '2026-03-08T19:10:02Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:10:02Z'),
              completed_at: '2026-03-08T19:10:02Z',
              content: '',
              artifact_id: null,
              error: null,
              tool_call: {
                id: 'tool-ls',
                kind: 'command_execution',
                status: 'completed',
                title: 'Run command',
                command: "/bin/zsh -lc 'ls -la repo'",
                output: 'README.md',
                file_paths: [],
              },
              source: null,
            },
            {
              id: 'segment-assistant-2',
              turn_id: 'turn-assistant-1',
              order: 3,
              kind: 'assistant_message',
              role: 'assistant',
              status: 'complete',
              timestamp: '2026-03-08T19:10:03Z',
              updated_at: '2026-03-08T19:10:04Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:10:04Z'),
              completed_at: '2026-03-08T19:10:04Z',
              content: 'I found the main entry points and can summarize them.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          ],
        }), 'turn-user-1', { assistant_turn_id: 'turn-assistant-1' })),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      ),
    )

    const history = await screen.findByTestId('project-ai-conversation-history-list')
    await waitFor(() => {
          const text = history.textContent ?? ''
      expect(text.indexOf('Scanning the repository structure first.')).toBeGreaterThan(-1)
      expect(text.indexOf('ls -la repo')).toBeGreaterThan(-1)
      expect(text.indexOf('I found the main entry points and can summarize them.')).toBeGreaterThan(-1)
      expect(text.indexOf('Scanning the repository structure first.')).toBeLessThan(text.indexOf('ls -la repo'))
      expect(text.indexOf('ls -la repo')).toBeLessThan(text.indexOf('I found the main entry points and can summarize them.'))
    })
  })

  it('orders preserved transient assistant events ahead of compacted completion events when sequences collide', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      url: string
      onmessage: ((event: MessageEvent) => void) | null = null

      constructor(url: string) {
        this.url = url
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    const user = userEvent.setup()
    let resolveTurnResponse: ((response: Response) => void) | null = null

    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(JSON.stringify({ detail: 'Unknown conversation' }), {
            status: 404,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          return await new Promise<Response>((resolve) => {
            resolveTurnResponse = resolve
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Can you use the flow run request too?')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))
    const conversationId = useStore.getState().projectSessionsByPath['/tmp/chat-project']?.conversationId
    expect(conversationId).toBeTruthy()

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })

    // The stream opens the not-yet-committed chat empty; the first commit then streams into it.
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: JSON.stringify(liveEnvelope('conversation.window', {
          generation: TEST_GENERATION, watermark: '0', conversation_id: conversationId, rows: [],
          turn_ids: [], pinned_turn_ids: [], pinned_artifact_ids: [], older_cursor: null,
        }, { conversationId: String(conversationId), projectPath: '/tmp/chat-project' })),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          revision: testRevisionFromTimestamp('2026-03-08T19:28:40Z'),
          turn: {
            id: 'turn-assistant-1',
            role: 'assistant',
            content: 'Once you give me a flow and goal, I can create a pending flow run request.',
            timestamp: '2026-03-08T19:28:40Z',
            status: 'streaming',
            kind: 'message',
            artifact_id: null,
            parent_turn_id: 'turn-user-1',
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Can you use the flow run request too?',
          updated_at: '2026-03-08T19:28:38Z',
          revision: testRevisionFromTimestamp('2026-03-08T19:28:38Z'),
          event: {
            id: 'event-reasoning-1',
            turn_id: 'turn-assistant-1',
            sequence: 1,
            timestamp: '2026-03-08T19:28:38Z',
            kind: 'content_delta',
              channel: 'reasoning',
            content_delta: 'Considering the flow run request.',
            segment_id: 'segment-reasoning-1',
            segment: {
              id: 'segment-reasoning-1',
              turn_id: 'turn-assistant-1',
              order: 1,
              kind: 'reasoning',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-08T19:28:38Z',
              updated_at: '2026-03-08T19:28:38Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:28:38Z'),
              completed_at: null,
              content: 'Considering the flow run request.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Can you use the flow run request too?',
          updated_at: '2026-03-08T19:28:40Z',
          revision: testRevisionFromTimestamp('2026-03-08T19:28:40Z'),
          event: {
            id: 'event-assistant-delta-1',
            turn_id: 'turn-assistant-1',
            sequence: 1,
            timestamp: '2026-03-08T19:28:40Z',
            kind: 'content_delta',
              channel: 'assistant',
            content_delta: 'Once you give me a flow and goal, I can create a pending flow run request.',
            segment_id: 'segment-assistant-1',
            segment: {
              id: 'segment-assistant-1',
              turn_id: 'turn-assistant-1',
              order: 2,
              kind: 'assistant_message',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-08T19:28:40Z',
              updated_at: '2026-03-08T19:28:40Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:28:40Z'),
              completed_at: null,
              content: 'Once you give me a flow and goal, I can create a pending flow run request.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          },
        }),
      } as MessageEvent)
    })

    resolveTurnResponse?.(
      new Response(
        JSON.stringify(conversationAcceptance(conversationFixture({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Can you use the flow run request too?',
          created_at: '2026-03-08T19:28:30Z',
          updated_at: '2026-03-08T19:28:43Z',
          revision: testRevisionFromTimestamp('2026-03-08T19:28:43Z'),
          turns: [
            {
              id: 'turn-user-1',
              role: 'user',
              content: 'Can you use the flow run request too?',
              timestamp: '2026-03-08T19:28:30Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
            },
            {
              id: 'turn-assistant-1',
              role: 'assistant',
              content: 'Once you give me a flow and goal, I can create a pending flow run request.',
              timestamp: '2026-03-08T19:28:30Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
              parent_turn_id: 'turn-user-1',
            },
          ],
          segments: [
            {
              id: 'segment-reasoning-1',
              turn_id: 'turn-assistant-1',
              order: 1,
              kind: 'reasoning',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-08T19:28:38Z',
              updated_at: '2026-03-08T19:28:38Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:28:38Z'),
              completed_at: null,
              content: 'Considering the flow run request.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
            {
              id: 'segment-assistant-1',
              turn_id: 'turn-assistant-1',
              order: 2,
              kind: 'assistant_message',
              role: 'assistant',
              status: 'complete',
              timestamp: '2026-03-08T19:28:40Z',
              updated_at: '2026-03-08T19:28:43Z',
              revision: testRevisionFromTimestamp('2026-03-08T19:28:43Z'),
              completed_at: '2026-03-08T19:28:43Z',
              content: 'Once you give me a flow and goal, I can create a pending flow run request.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          ],
        }), 'turn-user-1', { assistant_turn_id: 'turn-assistant-1' })),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      ),
    )

    await screen.findByRole('button', { name: 'Hide thinking' })
    await screen.findAllByRole('button', { name: 'Thinking', expanded: true })
    const history = await screen.findByTestId('project-ai-conversation-history-list')
    await waitFor(() => {
      const text = history.textContent ?? ''
      expect(history).toHaveTextContent(/Considering the flow run request\./)
      expect(history).toHaveTextContent(/pending flow run request\./)
      const reasoningIndex = text.indexOf('Considering the flow run request.')
      const responseIndex = text.indexOf('pending flow run request.')
      expect(reasoningIndex).toBeGreaterThan(-1)
      expect(responseIndex).toBeGreaterThan(-1)
      expect(reasoningIndex).toBeLessThan(responseIndex)
      expect(text.lastIndexOf('pending flow run request.')).toBe(responseIndex)
    })
  })

  it('does not duplicate reasoning summaries when the final snapshot persists them', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      url: string
      onmessage: ((event: MessageEvent) => void) | null = null

      constructor(url: string) {
        this.url = url
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    const user = userEvent.setup()
    let resolveTurnResponse: ((response: Response) => void) | null = null

    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(JSON.stringify({ detail: 'Unknown conversation' }), {
            status: 404,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          return await new Promise<Response>((resolve) => {
            resolveTurnResponse = resolve
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Can you use the flow run request too?')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))
    const conversationId = useStore.getState().projectSessionsByPath['/tmp/chat-project']?.conversationId
    expect(conversationId).toBeTruthy()

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })

    // The stream opens the not-yet-committed chat empty; the first commit then streams into it.
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: JSON.stringify(liveEnvelope('conversation.window', {
          generation: TEST_GENERATION, watermark: '0', conversation_id: conversationId, rows: [],
          turn_ids: [], pinned_turn_ids: [], pinned_artifact_ids: [], older_cursor: null,
        }, { conversationId: String(conversationId), projectPath: '/tmp/chat-project' })),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          revision: testRevisionFromTimestamp('2026-03-08T21:18:16Z'),
          turn: {
            id: 'turn-assistant-1',
            role: 'assistant',
            content: '',
            timestamp: '2026-03-08T21:18:16Z',
            status: 'streaming',
            kind: 'message',
            artifact_id: null,
            parent_turn_id: 'turn-user-1',
          },
        }),
      } as MessageEvent)
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Can you use the flow run request too?',
          updated_at: '2026-03-08T21:18:16Z',
          revision: testRevisionFromTimestamp('2026-03-08T21:18:16Z'),
          event: {
            id: 'event-reasoning-1',
            turn_id: 'turn-assistant-1',
            sequence: 1,
            timestamp: '2026-03-08T21:18:16Z',
            kind: 'content_delta',
              channel: 'reasoning',
            content_delta: 'Checking the repo before drafting.',
            segment_id: 'segment-reasoning-1',
            segment: {
              id: 'segment-reasoning-1',
              turn_id: 'turn-assistant-1',
              order: 1,
              kind: 'reasoning',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-08T21:18:16Z',
              updated_at: '2026-03-08T21:18:16Z',
              revision: testRevisionFromTimestamp('2026-03-08T21:18:16Z'),
              completed_at: null,
              content: 'Checking the repo before drafting.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          },
        }),
      } as MessageEvent)
    })

    resolveTurnResponse?.(
      new Response(
        JSON.stringify(conversationAcceptance(conversationFixture({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          title: 'Can you use the flow run request too?',
          created_at: '2026-03-08T21:18:13Z',
          updated_at: '2026-03-08T21:18:33Z',
          revision: testRevisionFromTimestamp('2026-03-08T21:18:33Z'),
          turns: [
            {
              id: 'turn-user-1',
              role: 'user',
              content: 'Can you use the flow run request too?',
              timestamp: '2026-03-08T21:18:16Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
            },
            {
              id: 'turn-assistant-1',
              role: 'assistant',
              content: 'I can create a pending flow run request, but there is not yet a concrete project change to draft.',
              timestamp: '2026-03-08T21:18:16Z',
              status: 'complete',
              kind: 'message',
              artifact_id: null,
              parent_turn_id: 'turn-user-1',
            },
          ],
          segments: [
            {
              id: 'segment-reasoning-1',
              turn_id: 'turn-assistant-1',
              order: 1,
              kind: 'reasoning',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-08T21:18:16Z',
              updated_at: '2026-03-08T21:18:16Z',
              revision: testRevisionFromTimestamp('2026-03-08T21:18:16Z'),
              completed_at: null,
              content: 'Checking the repo before drafting.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
            {
              id: 'segment-assistant-1',
              turn_id: 'turn-assistant-1',
              order: 2,
              kind: 'assistant_message',
              role: 'assistant',
              status: 'complete',
              timestamp: '2026-03-08T21:18:33Z',
              updated_at: '2026-03-08T21:18:33Z',
              revision: testRevisionFromTimestamp('2026-03-08T21:18:33Z'),
              completed_at: '2026-03-08T21:18:33Z',
              content: 'I can create a pending flow run request, but there is not yet a concrete project change to draft.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: null,
            },
          ],
        }), 'turn-user-1', { assistant_turn_id: 'turn-assistant-1' })),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      ),
    )

    await screen.findByRole('button', { name: 'Hide thinking' })
    await screen.findAllByRole('button', { name: 'Thinking', expanded: true })
    const history = await screen.findByTestId('project-ai-conversation-history-list')
    await waitFor(() => {
      const text = history.textContent ?? ''
      expect(text).toContain('Checking the repo before drafting.')
      expect(text).toContain('I can create a pending flow run request, but there is not yet a concrete project change to draft.')
      expect(text.match(/Checking the repo before drafting\./g)?.length ?? 0).toBe(1)
    })
  })

  it('coalesces interleaved reasoning and assistant deltas until a tool boundary', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      url: string
      onmessage: ((event: MessageEvent) => void) | null = null

      constructor(url: string) {
        this.url = url
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    const user = userEvent.setup()
    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          const conversationId = decodeURIComponent(url.match(/\/workspace\/api\/conversations\/([^/?]+)/)?.[1] ?? 'conversation-interleaved-streaming')
          return new Response(JSON.stringify(conversationPage(buildPendingSendSnapshot({
            conversationId,
            title: 'Test interleaved streaming.',
            userContent: 'Test interleaved streaming.',
            userTurnId: 'turn-user-interleaved',
            assistantTurnId: 'turn-assistant-interleaved',
            createdAt: '2026-03-08T20:09:59Z',
            updatedAt: '2026-03-08T20:10:00Z',
          }))), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          return new Promise<Response>(() => {})
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Test interleaved streaming.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))
    const conversationId = useStore.getState().projectSessionsByPath['/tmp/chat-project']?.conversationId
    expect(conversationId).toBeTruthy()

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })

    // The live stream opens the new chat with its window, as the server does.
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveWindowData(buildPendingSendSnapshot({
          conversationId: conversationId!,
          title: 'Test interleaved streaming.',
          userContent: 'Test interleaved streaming.',
          userTurnId: 'turn-user-interleaved',
          assistantTurnId: 'turn-assistant-interleaved',
          createdAt: '2026-03-08T20:09:59Z',
          updatedAt: '2026-03-08T20:10:00Z',
        })),
      } as MessageEvent)
    })

    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: conversationId,
          project_path: '/tmp/chat-project',
          revision: testRevisionFromTimestamp('2026-03-08T20:10:01Z'),
          turn: {
            id: 'turn-assistant-interleaved',
            role: 'assistant',
            content: '',
            timestamp: '2026-03-08T20:10:00Z',
            status: 'streaming',
            kind: 'message',
            artifact_id: null,
            parent_turn_id: 'turn-user-interleaved',
          },
        }),
      } as MessageEvent)
      const events = [
        {
          id: 'reason-1',
          segment_id: 'segment-reasoning-1',
          sequence: 1,
          kind: 'content_delta',
              channel: 'reasoning',
          timestamp: '2026-03-08T20:10:00Z',
          content_delta: 'Planning from the project context. ',
          segment: {
            id: 'segment-reasoning-1',
            turn_id: 'turn-assistant-interleaved',
            order: 1,
            kind: 'reasoning',
            role: 'assistant',
            status: 'streaming',
            timestamp: '2026-03-08T20:10:00Z',
            updated_at: '2026-03-08T20:10:00Z',
            revision: testRevisionFromTimestamp('2026-03-08T20:10:00Z'),
            completed_at: null,
            content: 'Planning from the project context. ',
            artifact_id: null,
            error: null,
            tool_call: null,
            source: null,
          },
        },
        {
          id: 'assistant-1',
          segment_id: 'segment-assistant-1',
          sequence: 2,
          kind: 'content_delta',
              channel: 'assistant',
          timestamp: '2026-03-08T20:10:01Z',
          content_delta: 'I can use the flow run request tool ',
          segment: {
            id: 'segment-assistant-1',
            turn_id: 'turn-assistant-interleaved',
            order: 2,
            kind: 'assistant_message',
            role: 'assistant',
            status: 'streaming',
            timestamp: '2026-03-08T20:10:01Z',
            updated_at: '2026-03-08T20:10:01Z',
            revision: testRevisionFromTimestamp('2026-03-08T20:10:01Z'),
            completed_at: null,
            content: 'I can use the flow run request tool ',
            artifact_id: null,
            error: null,
            tool_call: null,
            source: null,
          },
        },
        {
          id: 'reason-2',
          segment_id: 'segment-reasoning-1',
          sequence: 3,
          kind: 'content_delta',
              channel: 'reasoning',
          timestamp: '2026-03-08T20:10:01Z',
          content_delta: 'and I am checking the repository first.',
          segment: {
            id: 'segment-reasoning-1',
            turn_id: 'turn-assistant-interleaved',
            order: 1,
            kind: 'reasoning',
            role: 'assistant',
            status: 'streaming',
            timestamp: '2026-03-08T20:10:00Z',
            updated_at: '2026-03-08T20:10:01Z',
            revision: testRevisionFromTimestamp('2026-03-08T20:10:01Z'),
            completed_at: null,
            content: 'Planning from the project context. and I am checking the repository first.',
            artifact_id: null,
            error: null,
            tool_call: null,
            source: null,
          },
        },
        {
          id: 'assistant-2',
          segment_id: 'segment-assistant-1',
          sequence: 4,
          kind: 'content_delta',
              channel: 'assistant',
          timestamp: '2026-03-08T20:10:02Z',
          content_delta: 'once we have a concrete change.',
          segment: {
            id: 'segment-assistant-1',
            turn_id: 'turn-assistant-interleaved',
            order: 2,
            kind: 'assistant_message',
            role: 'assistant',
            status: 'streaming',
            timestamp: '2026-03-08T20:10:01Z',
            updated_at: '2026-03-08T20:10:02Z',
            revision: testRevisionFromTimestamp('2026-03-08T20:10:02Z'),
            completed_at: null,
            content: 'I can use the flow run request tool once we have a concrete change.',
            artifact_id: null,
            error: null,
            tool_call: null,
            source: null,
          },
        },
      ]
      for (const event of events) {
        MockEventSource.instances[0]?.onmessage?.({
          data: liveSegmentData({
            conversation_id: conversationId,
            project_path: '/tmp/chat-project',
            title: 'Test interleaved streaming.',
            updated_at: event.timestamp,
            event: {
              id: event.id,
              turn_id: 'turn-assistant-interleaved',
              sequence: event.sequence,
              timestamp: event.timestamp,
              kind: event.kind,
              content_delta: event.content_delta,
              segment_id: event.segment_id,
              segment: event.segment,
            },
          }),
        } as MessageEvent)
      }
    })

    await screen.findByRole('button', { name: 'Hide thinking' })
    await screen.findAllByRole('button', { name: 'Thinking', expanded: true })
    const history = await screen.findByTestId('project-ai-conversation-history-list')
    await waitFor(() => {
      expect(history).toHaveTextContent('Planning from the project context. and I am checking the repository first.')
      expect(history).toHaveTextContent('I can use the flow run request tool once we have a concrete change.')
    })
    expect(within(history).getAllByText('Planning from the project context. and I am checking the repository first.')).toHaveLength(1)
  })

  it('reconstructs multiple persisted reasoning segments from snapshot state', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([
            {
              conversation_id: 'conversation-segments',
              project_path: '/tmp/chat-project',
              title: 'Segment thread',
              created_at: '2026-03-13T10:00:00Z',
              updated_at: '2026-03-13T10:00:05Z',
              revision: testRevisionFromTimestamp('2026-03-13T10:00:05Z'),
              last_message_preview: 'Here is the grounded plan.',
            },
          ], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/conversation-segments') && !url.includes('/turns')) {
          return new Response(JSON.stringify(conversationPage(conversationFixture({
            conversation_id: 'conversation-segments',
            project_path: '/tmp/chat-project',
            title: 'Segment thread',
            created_at: '2026-03-13T10:00:00Z',
            updated_at: '2026-03-13T10:00:05Z',
            revision: testRevisionFromTimestamp('2026-03-13T10:00:05Z'),
            turns: [
              {
                id: 'turn-user-segments',
                role: 'user',
                content: 'Explain your plan.',
                timestamp: '2026-03-13T10:00:00Z',
                status: 'complete',
                kind: 'message',
                artifact_id: null,
              },
              {
                id: 'turn-assistant-segments',
                role: 'assistant',
                content: 'Here is the grounded plan.',
                timestamp: '2026-03-13T10:00:01Z',
                status: 'complete',
                kind: 'message',
                artifact_id: null,
              },
            ],
            segments: [
              {
                id: 'segment-reasoning-1',
                turn_id: 'turn-assistant-segments',
                order: 1,
                kind: 'reasoning',
                role: 'assistant',
                status: 'complete',
                timestamp: '2026-03-13T10:00:01Z',
                updated_at: '2026-03-13T10:00:02Z',
                revision: testRevisionFromTimestamp('2026-03-13T10:00:02Z'),
                completed_at: '2026-03-13T10:00:02Z',
                content: '**Reviewing repo** Looking through the project layout.',
                artifact_id: null,
                error: null,
                tool_call: null,
                source: {
                  app_turn_id: 'app-turn-1',
                  item_id: 'item-rs-1',
                  summary_index: 0,
                  call_id: null,
                },
              },
              {
                id: 'segment-reasoning-2',
                turn_id: 'turn-assistant-segments',
                order: 2,
                kind: 'reasoning',
                role: 'assistant',
                status: 'complete',
                timestamp: '2026-03-13T10:00:03Z',
                updated_at: '2026-03-13T10:00:03Z',
                revision: testRevisionFromTimestamp('2026-03-13T10:00:03Z'),
                completed_at: '2026-03-13T10:00:03Z',
                content: '**Considering proposal** Mapping the change to a minimal spec edit.',
                artifact_id: null,
                error: null,
                tool_call: null,
                source: {
                  app_turn_id: 'app-turn-1',
                  item_id: 'item-rs-1',
                  summary_index: 1,
                  call_id: null,
                },
              },
              {
                id: 'segment-assistant-1',
                turn_id: 'turn-assistant-segments',
                order: 3,
                kind: 'assistant_message',
                role: 'assistant',
                status: 'complete',
                timestamp: '2026-03-13T10:00:05Z',
                updated_at: '2026-03-13T10:00:05Z',
                revision: testRevisionFromTimestamp('2026-03-13T10:00:05Z'),
                completed_at: '2026-03-13T10:00:05Z',
                content: 'Here is the grounded plan.',
                artifact_id: null,
                error: null,
                tool_call: null,
                source: {
                  app_turn_id: 'app-turn-1',
                  item_id: 'item-msg-1',
                  summary_index: null,
                  call_id: null,
                },
              },
            ],
          }))), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response('Not found', { status: 404 })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    const history = await screen.findByTestId('project-ai-conversation-history-list')
    await screen.findByRole('button', { name: 'Hide thinking' })
    await waitFor(() => {
      expect(history).toHaveTextContent('Reviewing repo')
      expect(history).toHaveTextContent('Considering proposal')
      expect(history).toHaveTextContent('Here is the grounded plan.')
    })
    expect(screen.getAllByTestId(/project-thinking-toggle-/)).toHaveLength(2)
  })

  it('upserts streamed segment payloads onto the matching reasoning card', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      onmessage: ((event: MessageEvent) => void) | null = null

      constructor(public url: string) {
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([
            {
              conversation_id: 'conversation-segment-upsert',
              project_path: '/tmp/chat-project',
              title: 'Segment upsert thread',
              created_at: '2026-03-13T11:00:00Z',
              updated_at: '2026-03-13T11:00:01Z',
              revision: testRevisionFromTimestamp('2026-03-13T11:00:01Z'),
              last_message_preview: 'Planning',
            },
          ], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/conversation-segment-upsert') && !url.includes('/turns')) {
          return new Response(JSON.stringify(conversationPage(conversationFixture({
            conversation_id: 'conversation-segment-upsert',
            project_path: '/tmp/chat-project',
            title: 'Segment upsert thread',
            created_at: '2026-03-13T11:00:00Z',
            updated_at: '2026-03-13T11:00:01Z',
            revision: testRevisionFromTimestamp('2026-03-13T11:00:01Z'),
            turns: [
              {
                id: 'turn-user-upsert',
                role: 'user',
                content: 'Draft the change.',
                timestamp: '2026-03-13T11:00:00Z',
                status: 'complete',
                kind: 'message',
                artifact_id: null,
              },
              {
                id: 'turn-assistant-upsert',
                role: 'assistant',
                content: '',
                timestamp: '2026-03-13T11:00:01Z',
                status: 'streaming',
                kind: 'message',
                artifact_id: null,
              },
            ],
            segments: [
              {
                id: 'segment-reasoning-live',
                turn_id: 'turn-assistant-upsert',
                order: 1,
                kind: 'reasoning',
                role: 'assistant',
                status: 'streaming',
                timestamp: '2026-03-13T11:00:01Z',
                updated_at: '2026-03-13T11:00:01Z',
                revision: testRevisionFromTimestamp('2026-03-13T11:00:01Z'),
                completed_at: null,
                content: '**Considering proposal** Drafting the minimal edit.',
                artifact_id: null,
                error: null,
                tool_call: null,
                source: {
                  app_turn_id: 'app-turn-2',
                  item_id: 'item-rs-2',
                  summary_index: 0,
                  call_id: null,
                },
              },
            ],
          }))), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/chat-project')
      useStore.getState().setActiveProjectPath('/tmp/chat-project')
      selectActiveConversation('conversation-segment-upsert')
    })

    renderProjectsPanel()

    const history = await screen.findByTestId('project-ai-conversation-history-list')
    await screen.findByRole('button', { name: 'Hide thinking' })
    await waitFor(() => {
      expect(history).toHaveTextContent('Considering proposal')
    })
    expect(screen.getAllByTestId(/project-thinking-toggle-/)).toHaveLength(1)

    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveSegmentData({
          conversation_id: 'conversation-segment-upsert',
          project_path: '/tmp/chat-project',
          title: 'Segment upsert thread',
          updated_at: '2026-03-13T11:00:02Z',
          revision: testRevisionFromTimestamp('2026-03-13T11:00:02Z'),
          event: {
            id: 'event-reasoning-live-2',
            turn_id: 'turn-assistant-upsert',
            sequence: 2,
            timestamp: '2026-03-13T11:00:02Z',
            kind: 'content_delta',
              channel: 'reasoning',
            content_delta: ' Mapping the change to a minimal spec edit.',
            segment_id: 'segment-reasoning-live',
            segment: {
              id: 'segment-reasoning-live',
              turn_id: 'turn-assistant-upsert',
              order: 1,
              kind: 'reasoning',
              role: 'assistant',
              status: 'streaming',
              timestamp: '2026-03-13T11:00:01Z',
              updated_at: '2026-03-13T11:00:02Z',
              revision: testRevisionFromTimestamp('2026-03-13T11:00:02Z'),
              completed_at: null,
              content: '**Considering proposal** Drafting the minimal edit. Mapping the change to a minimal spec edit.',
              artifact_id: null,
              error: null,
              tool_call: null,
              source: {
                app_turn_id: 'app-turn-2',
                item_id: 'item-rs-2',
                summary_index: 0,
                call_id: null,
              },
            },
          },
        }),
      } as MessageEvent)
    })

    await waitFor(() => {
      expect(history).toHaveTextContent('Considering proposal')
    })
    expect(screen.getAllByTestId(/project-thinking-toggle-/)).toHaveLength(1)
  })

  it('keeps the composer text when sending a turn fails', async () => {
    const user = userEvent.setup()
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && init?.method === 'POST') {
          return new Response(JSON.stringify({ detail: 'backend unavailable' }), {
            status: 503,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(JSON.stringify({ detail: 'Unknown conversation' }), {
            status: 404,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    useStore.getState().registerProject('/tmp/chat-project')
    useStore.getState().setActiveProjectPath('/tmp/chat-project')

    renderProjectsPanel()

    const composer = screen.getByTestId('project-ai-conversation-input') as HTMLTextAreaElement
    await user.type(composer, 'Keep this for a retry.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))

    await waitFor(() => {
      expect(screen.getByText('backend unavailable')).toBeVisible()
    })
    expect(composer).toHaveValue('Keep this for a retry.')
  })

  it('auto-follows at the live edge and shows a jump control when scrolled away', async () => {
    class MockEventSource {
      static instances: MockEventSource[] = []

      onmessage: ((event: MessageEvent) => void) | null = null

      constructor(public url: string) {
        MockEventSource.instances.push(this)
      }

      close() {}
    }

    const user = userEvent.setup()
    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/conversations/') && !init?.method) {
          return new Response(JSON.stringify(conversationPage(conversationFixture({
            conversation_id: 'conversation-scroll-1',
            project_path: '/tmp/chat-scroll-project',
            title: 'Scroll thread',
            created_at: '2026-03-06T18:00:00Z',
            updated_at: '2026-03-06T18:00:05Z',
            revision: testRevisionFromTimestamp('2026-03-06T18:00:05Z'),
            turns: [
              {
                id: 'turn-user-1',
                role: 'user',
                content: 'First',
                timestamp: '2026-03-06T18:00:00Z',
                status: 'complete',
                kind: 'message',
                artifact_id: null,
              },
              {
                id: 'turn-assistant-1',
                role: 'assistant',
                content: 'Second',
                timestamp: '2026-03-06T18:00:05Z',
                status: 'complete',
                kind: 'message',
                artifact_id: null,
              },
            ],
          }))), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/chat-scroll-project')
      useStore.getState().setActiveProjectPath('/tmp/chat-scroll-project')
      useStore.getState().updateProjectSessionState('/tmp/chat-scroll-project', {
        conversationId: 'conversation-scroll-1',
      })
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Second')
    })

    const conversationBody = screen.getByTestId('project-ai-conversation-body') as HTMLDivElement
    let scrollTop = 200
    let scrollHeight = 400
    Object.defineProperty(conversationBody, 'clientHeight', {
      configurable: true,
      get: () => 200,
    })
    Object.defineProperty(conversationBody, 'scrollHeight', {
      configurable: true,
      get: () => scrollHeight,
    })
    Object.defineProperty(conversationBody, 'scrollTop', {
      configurable: true,
      get: () => scrollTop,
      set: (value: number) => {
        scrollTop = value
      },
    })
    conversationBody.scrollTo = vi.fn(({ top }: ScrollToOptions) => {
      if (typeof top === 'number') {
        scrollTop = top
      }
    })

    fireEvent.scroll(conversationBody)

    scrollHeight = 520
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: 'conversation-scroll-1',
          project_path: '/tmp/chat-scroll-project',
          revision: testRevisionFromTimestamp('2026-03-06T18:00:10Z'),
          turn: {
            id: 'turn-assistant-2',
            role: 'assistant',
            content: 'Third',
            timestamp: '2026-03-06T18:00:10Z',
            status: 'complete',
            kind: 'message',
            artifact_id: null,
          },
        }),
      } as MessageEvent)
    })

    await waitFor(() => {
      expect(scrollTop).toBe(520)
    })
    expect(screen.queryByTestId('project-ai-conversation-jump-to-bottom')).not.toBeInTheDocument()

    scrollTop = 315
    fireEvent.scroll(conversationBody)

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-jump-to-bottom')).toBeVisible()
    })

    scrollHeight = 640
    act(() => {
      MockEventSource.instances[0]?.onmessage?.({
        data: liveTurnData({
          conversation_id: 'conversation-scroll-1',
          project_path: '/tmp/chat-scroll-project',
          revision: testRevisionFromTimestamp('2026-03-06T18:00:15Z'),
          turn: {
            id: 'turn-assistant-3',
            role: 'assistant',
            content: 'Fourth',
            timestamp: '2026-03-06T18:00:15Z',
            status: 'complete',
            kind: 'message',
            artifact_id: null,
          },
        }),
      } as MessageEvent)
    })

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-jump-to-bottom')).toBeVisible()
    })
    expect(scrollTop).toBe(315)

    await user.click(screen.getByTestId('project-ai-conversation-jump-to-bottom'))

    expect(conversationBody.scrollTo).toHaveBeenCalled()
    expect(scrollTop).toBe(640)
  })

  it('switches between project threads without mixing their histories', async () => {
    const user = userEvent.setup()
    const conversationSummaries = [
      {
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/thread-project',
        title: 'Planning thread',
        created_at: '2026-03-07T15:00:00Z',
        updated_at: '2026-03-07T15:10:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T15:10:00Z'),
        last_message_preview: 'This is the planning thread history.',
      },
      {
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/thread-project',
        title: 'Design thread',
        created_at: '2026-03-07T14:00:00Z',
        updated_at: '2026-03-07T14:05:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T14:05:00Z'),
        last_message_preview: 'Discuss the design changes.',
      },
    ]
    const conversationSnapshots = {
      'conversation-thread-a': conversationFixture({
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/thread-project',
        title: 'Design thread',
        created_at: '2026-03-07T14:00:00Z',
        updated_at: '2026-03-07T14:05:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T14:05:00Z'),
        turns: [
          {
            id: 'turn-a-1',
            role: 'user',
            content: 'Discuss the design changes.',
            timestamp: '2026-03-07T14:05:00Z',
            kind: 'message',
            artifact_id: null,
          },
        ],
      }),
      'conversation-thread-b': conversationFixture({
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/thread-project',
        title: 'Planning thread',
        created_at: '2026-03-07T15:00:00Z',
        updated_at: '2026-03-07T15:10:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T15:10:00Z'),
        turns: [
          {
            id: 'turn-b-1',
            role: 'assistant',
            content: 'This is the planning thread history.',
            timestamp: '2026-03-07T15:10:00Z',
            kind: 'message',
            artifact_id: null,
          },
        ],
      }),
    }

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(
            JSON.stringify(summarySnapshot(conversationSummaries, { project_path: projectPathParam(url) })),
            {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            },
          )
        }
        const conversationIdMatch = url.match(/\/api\/conversations\/([^/?]+)/)
        const conversationId = conversationIdMatch ? decodeURIComponent(conversationIdMatch[1]!) : null
        if (conversationId && !url.includes('/turns')) {
          return new Response(JSON.stringify(conversationPage(conversationSnapshots[conversationId as keyof typeof conversationSnapshots])), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/thread-project')
      useStore.getState().setActiveProjectPath('/tmp/thread-project')
      selectActiveConversation('conversation-thread-a')
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByTestId('project-thread-list')).toHaveTextContent('Design thread')
    })
    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Discuss the design changes.')
    })

    const conversationBody = screen.getByTestId('project-ai-conversation-body') as HTMLDivElement
    let scrollTop = 120
    let scrollHeight = 600
    Object.defineProperty(conversationBody, 'clientHeight', {
      configurable: true,
      get: () => 200,
    })
    Object.defineProperty(conversationBody, 'scrollHeight', {
      configurable: true,
      get: () => scrollHeight,
    })
    Object.defineProperty(conversationBody, 'scrollTop', {
      configurable: true,
      get: () => scrollTop,
      set: (value: number) => {
        scrollTop = value
      },
    })

    fireEvent.scroll(conversationBody)

    await waitFor(() => {
      expect(useStore.getState().homeConversationSessionsById['conversation-thread-a']?.scrollTop).toBe(120)
    })

    await user.click(await screen.findByRole('button', { name: 'Planning thread' }))

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('This is the planning thread history.')
    })
    expect(screen.getByTestId('project-ai-conversation-history-list')).not.toHaveTextContent('Discuss the design changes.')

    scrollHeight = 720
    scrollTop = 260
    fireEvent.scroll(conversationBody)

    await waitFor(() => {
      expect(useStore.getState().homeConversationSessionsById['conversation-thread-b']?.scrollTop).toBe(260)
    })

    await user.click(await screen.findByRole('button', { name: 'Design thread' }))

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Discuss the design changes.')
    })
    expect(scrollTop).toBe(120)

    scrollTop = 180
    fireEvent.scroll(conversationBody)

    await waitFor(() => {
      expect(useStore.getState().homeConversationSessionsById['conversation-thread-a']?.scrollTop).toBe(180)
    })

    scrollTop = 190
    act(() => {
      useStore.getState().updateHomeConversationSession('conversation-thread-a', {
        expandedToolCalls: {
          'tool-active': true,
        },
      })
    })

    expect(scrollTop).toBe(190)
  })

  it('does not switch back to a thread when an in-flight send resolves after the user selects another thread', async () => {
    const user = userEvent.setup()
    let resolveTurnResponse: ((response: Response) => void) | null = null
    const conversationSummaries = [
      {
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/thread-project',
        title: 'Planning thread',
        created_at: '2026-03-07T15:00:00Z',
        updated_at: '2026-03-07T15:10:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T15:10:00Z'),
        last_message_preview: 'This is the planning thread history.',
      },
      {
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/thread-project',
        title: 'Design thread',
        created_at: '2026-03-07T14:00:00Z',
        updated_at: '2026-03-07T14:05:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T14:05:00Z'),
        last_message_preview: 'Discuss the design changes.',
      },
    ]

    const conversationSnapshots = {
      'conversation-thread-a': conversationFixture({
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/thread-project',
        title: 'Design thread',
        created_at: '2026-03-07T14:00:00Z',
        updated_at: '2026-03-07T14:05:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T14:05:00Z'),
        turns: [
          {
            id: 'turn-a-1',
            role: 'user',
            content: 'Discuss the design changes.',
            timestamp: '2026-03-07T14:05:00Z',
            kind: 'message',
            artifact_id: null,
          },
        ],
      }),
      'conversation-thread-b': conversationFixture({
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/thread-project',
        title: 'Planning thread',
        created_at: '2026-03-07T15:00:00Z',
        updated_at: '2026-03-07T15:10:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T15:10:00Z'),
        turns: [
          {
            id: 'turn-b-1',
            role: 'assistant',
            content: 'This is the planning thread history.',
            timestamp: '2026-03-07T15:10:00Z',
            kind: 'message',
            artifact_id: null,
          },
        ],
      }),
    }

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(
            JSON.stringify(summarySnapshot(conversationSummaries, { project_path: projectPathParam(url) })),
            {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            },
          )
        }
        const conversationIdMatch = url.match(/\/api\/conversations\/([^/?]+)/)
        const conversationId = conversationIdMatch ? decodeURIComponent(conversationIdMatch[1]!) : null
        if (conversationId && !url.includes('/turns')) {
          return new Response(JSON.stringify(conversationPage(conversationSnapshots[conversationId as keyof typeof conversationSnapshots])), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (conversationId === 'conversation-thread-a' && init?.method === 'POST') {
          return new Promise((resolve) => {
            resolveTurnResponse = resolve
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/thread-project')
      useStore.getState().setActiveProjectPath('/tmp/thread-project')
      selectActiveConversation('conversation-thread-a')
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Discuss the design changes.')
    })

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Follow up on thread A.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))

    await user.click(await screen.findByRole('button', { name: 'Planning thread' }))

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('This is the planning thread history.')
    })

    resolveTurnResponse?.(
      new Response(
        JSON.stringify(conversationAcceptance(conversationFixture({
          conversation_id: 'conversation-thread-a',
          project_path: '/tmp/thread-project',
          title: 'Design thread',
          created_at: '2026-03-07T14:00:00Z',
          updated_at: '2026-03-07T15:20:00Z',
          revision: testRevisionFromTimestamp('2026-03-07T15:20:00Z'),
          turns: [
            {
              id: 'turn-a-1',
              role: 'user',
              content: 'Discuss the design changes.',
              timestamp: '2026-03-07T14:05:00Z',
              kind: 'message',
              artifact_id: null,
              status: 'complete',
            },
            {
              id: 'turn-a-2',
              role: 'user',
              content: 'Follow up on thread A.',
              timestamp: '2026-03-07T15:19:58Z',
              kind: 'message',
              artifact_id: null,
              status: 'complete',
            },
            {
              id: 'turn-a-3',
              role: 'assistant',
              content: 'Response for thread A.',
              timestamp: '2026-03-07T15:20:00Z',
              kind: 'message',
              artifact_id: null,
              status: 'complete',
            },
          ],
          turn_events: [
            {
              id: 'event-a-complete',
              turn_id: 'turn-a-3',
              sequence: 1,
              timestamp: '2026-03-07T15:20:00Z',
              kind: 'content_completed',
              channel: 'assistant',
              message: 'Assistant turn completed.',
            },
          ],
        }), 'turn-a-2', { assistant_turn_id: 'turn-a-3' })),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      ),
    )

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Planning thread' })).toHaveAttribute('aria-current', 'true')
    })
    expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('This is the planning thread history.')
    expect(screen.getByTestId('project-ai-conversation-history-list')).not.toHaveTextContent('Response for thread A.')
  })

  it('deletes the active thread and falls back to the next remaining thread', async () => {
    const user = userEvent.setup()
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true)
    let conversationSummaries = [
      {
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/thread-project',
        title: 'Planning thread',
        created_at: '2026-03-07T12:10:00Z',
        updated_at: '2026-03-07T12:40:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T12:40:00Z'),
        last_message_preview: 'This is the planning thread history.',
      },
      {
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/thread-project',
        title: 'Design thread',
        created_at: '2026-03-07T12:00:00Z',
        updated_at: '2026-03-07T12:30:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T12:30:00Z'),
        last_message_preview: 'Discuss the design changes.',
      },
    ]

    const conversationSnapshots = {
      'conversation-thread-a': conversationFixture({
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/thread-project',
        title: 'Design thread',
        created_at: '2026-03-07T12:00:00Z',
        updated_at: '2026-03-07T12:30:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T12:30:00Z'),
        turns: [
          {
            id: 'turn-a-1',
            role: 'user',
            kind: 'message',
            status: 'complete',
            content: 'Discuss the design changes.',
            timestamp: '2026-03-07T12:30:00Z',
          },
        ],
      }),
      'conversation-thread-b': conversationFixture({
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/thread-project',
        title: 'Planning thread',
        created_at: '2026-03-07T12:10:00Z',
        updated_at: '2026-03-07T12:40:00Z',
        revision: testRevisionFromTimestamp('2026-03-07T12:40:00Z'),
        turns: [
          {
            id: 'turn-b-1',
            role: 'assistant',
            kind: 'message',
            status: 'complete',
            content: 'This is the planning thread history.',
            timestamp: '2026-03-07T12:40:00Z',
          },
        ],
      }),
    }

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot(conversationSummaries, { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        const conversationIdMatch = url.match(/\/api\/conversations\/([^/?]+)/)
        const conversationId = conversationIdMatch ? decodeURIComponent(conversationIdMatch[1]!) : null
        if (conversationId && !url.includes('/turns') && init?.method === 'DELETE') {
          conversationSummaries = conversationSummaries.filter((entry) => entry.conversation_id !== conversationId)
          return new Response(JSON.stringify({
            status: 'deleted',
            conversation_id: conversationId,
            project_path: '/tmp/thread-project',
          }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (conversationId && !url.includes('/turns')) {
          return new Response(JSON.stringify(conversationPage(conversationSnapshots[conversationId as keyof typeof conversationSnapshots])), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/thread-project')
      useStore.getState().setActiveProjectPath('/tmp/thread-project')
      selectActiveConversation('conversation-thread-a')
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Discuss the design changes.')
    })

    await user.click(screen.getByTestId('project-thread-delete-conversation-thread-a'))

    expect(confirmSpy).toHaveBeenCalledWith('Delete thread "Design thread"?')

    await waitFor(() => {
      expect(screen.getByTestId('project-thread-list')).not.toHaveTextContent('Design thread')
    })
    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('This is the planning thread history.')
    })
  })

  describe('New chat', () => {
    const projectPath = '/tmp/empty-thread-project'
    const snapshotFor = (conversationId: string, title: string) => conversationFixture({
      conversation_id: conversationId,
      project_path: projectPath,
      title,
      created_at: '2026-09-29T10:00:00Z',
      updated_at: '2026-09-29T10:00:00Z',
      turns: [],
      segments: [],
    })

    it('opens an empty chat without saving one, leaving the open chat listed', async () => {
      const user = userEvent.setup()
      const settingsRequests: string[] = []
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        const json = (body: unknown) => new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } })
        if (url.includes('/workspace/api/projects/conversations')) {
          return json(summarySnapshot([snapshotFor('conversation-existing', 'Existing thread')], { project_path: projectPath }))
        }
        if (init?.method === 'PUT' && url.includes('/settings')) settingsRequests.push(url)
        if (url.includes('/api/conversations/conversation-existing')) return json(conversationPage(snapshotFor('conversation-existing', 'Existing thread')))
        return json({})
      }))
      act(() => {
        useStore.getState().registerProject(projectPath)
        useStore.getState().setActiveProjectPath(projectPath)
        selectActiveConversation('conversation-existing')
      })
      renderProjectsPanel()
      const projectGroup = () => screen.getAllByTestId('chats-project-group').find((group) => group.dataset.projectPath === projectPath)!
      await within(projectGroup()).findByRole('button', { name: 'Existing thread' })

      await user.click(within(projectGroup()).getByTestId('chats-project-new-chat'))

      expect(useStore.getState().projectSessionsByPath[projectPath]?.conversationId).toBeNull()
      expect(screen.getByTestId('chat-title')).toHaveTextContent('New chat')
      expect(screen.getByText('New chat in empty-thread-project')).toBeVisible()
      expect(within(projectGroup()).getAllByTestId('chats-chat-row')).toHaveLength(1)
      expect(settingsRequests).toEqual([])
    })
  })

  it('switches the active thread into plan mode without creating an optimistic user row', async () => {
    const user = userEvent.setup()
    const conversationSnapshots: Record<string, Record<string, unknown>> = {}
    const settingsRequests: Array<{ conversationId: string; body: Record<string, unknown> }> = []

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        const conversationIdMatch = url.match(/\/api\/conversations\/([^/?]+)/)
        const conversationId = conversationIdMatch ? decodeURIComponent(conversationIdMatch[1]!) : null
        if (conversationId && init?.method === 'PUT' && url.includes('/settings')) {
          const body = JSON.parse(String(init.body || '{}')) as Record<string, unknown>
          settingsRequests.push({ conversationId, body })
          const snapshot = conversationFixture({
            conversation_id: conversationId,
            conversation_handle: '',
            project_path: '/tmp/mode-project',
            chat_mode: body.chat_mode === 'plan' ? 'plan' : 'chat',
            title: 'New thread',
            created_at: '2026-04-16T18:00:00Z',
            updated_at: '2026-04-16T18:00:01Z',
            revision: testRevisionFromTimestamp('2026-04-16T18:00:01Z'),
            turns: [
              {
                id: 'turn-mode-1',
                role: 'system',
                content: body.chat_mode === 'plan' ? 'plan' : 'chat',
                timestamp: '2026-04-16T18:00:01Z',
                status: 'complete',
                kind: 'mode_change',
                artifact_id: null,
              },
              {
                id: 'turn-request-user-input-1',
                role: 'assistant',
                content: '',
                timestamp: '2026-04-16T18:00:02Z',
                status: 'pending',
                kind: 'message',
                artifact_id: null,
              },
            ],
            segments: [
              {
                id: 'segment-request-user-input-1',
                turn_id: 'turn-request-user-input-1',
                order: 1,
                kind: 'request_user_input',
                role: 'system',
                status: 'pending',
                timestamp: '2026-04-16T18:00:02Z',
                updated_at: '2026-04-16T18:00:02Z',
                revision: testRevisionFromTimestamp('2026-04-16T18:00:02Z'),
                completed_at: null,
                content: 'Which planning path should I take for this change?',
                artifact_id: null,
                error: null,
                request_user_input: {
                  request_id: 'request-1',
                  status: 'pending',
                  questions: [
                    {
                      id: 'planning_path',
                      header: 'Path',
                      question: 'Which planning path should I take for this change?',
                      question_type: 'MULTIPLE_CHOICE',
                      options: [
                        {
                          label: 'Inline card',
                          description: 'Keep the request in the conversation timeline.',
                        },
                      ],
                      allow_other: false,
                      is_secret: false,
                    },
                    {
                      id: 'constraints',
                      header: 'Constraints',
                      question: 'What context or constraints should the final plan preserve?',
                      question_type: 'FREEFORM',
                      options: [],
                      allow_other: false,
                      is_secret: false,
                    },
                  ],
                  answers: {},
                  submitted_at: null,
                },
                source: {
                  app_turn_id: 'app-turn-1',
                  item_id: 'request-1',
                },
              },
            ],
            flow_run_requests: [],
            flow_launches: [],
          })
          conversationSnapshots[conversationId] = snapshot
          return new Response(JSON.stringify(conversationMutationAck(snapshot)), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (conversationId && !url.includes('/turns')) {
          const snapshot = conversationSnapshots[conversationId]
          if (!snapshot) {
            return new Response(JSON.stringify({ detail: 'Unknown conversation' }), { status: 404 })
          }
          return new Response(JSON.stringify(conversationPage(snapshot)), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/mode-project')
      useStore.getState().setActiveProjectPath('/tmp/mode-project')
    })

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), '/plan')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))

    await waitFor(() => {
      expect(screen.getByTestId('project-active-chat-mode-badge')).toHaveAttribute('data-mode', 'plan')
    })
    expect(settingsRequests).toHaveLength(1)
    expect(settingsRequests[0]?.body).toMatchObject({
      project_path: '/tmp/mode-project',
      chat_mode: 'plan',
      expected_revision: '0',
    })
    const history = screen.getByTestId('project-ai-conversation-history-list')
    expect(history).toHaveTextContent('Switched to Plan mode')
    expect(history).not.toHaveTextContent('/plan')
    const requestCard = await screen.findByTestId('project-request-user-input-card-segment-request-user-input-1')
    expect(requestCard).toHaveTextContent('Needs input')
    expect(requestCard).toHaveTextContent('Which planning path should I take for this change?')
    expect(requestCard).toHaveTextContent('What context or constraints should the final plan preserve?')
    expect(screen.queryByTestId('run-pending-human-gates-panel')).not.toBeInTheDocument()
  })

  it('restores the active-thread mode badge when switching back to a cached plan thread', async () => {
    const user = userEvent.setup()
    let threadAFetchCount = 0
    let resolveThreadARestore: ((response: Response) => void) | null = null
    const conversationSummaries = [
      {
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/mode-project',
        title: 'Planning thread',
        created_at: '2026-04-16T18:00:00Z',
        updated_at: '2026-04-16T18:10:00Z',
        revision: testRevisionFromTimestamp('2026-04-16T18:10:00Z'),
        last_message_preview: 'Draft the implementation plan.',
      },
      {
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/mode-project',
        title: 'Chat thread',
        created_at: '2026-04-16T18:11:00Z',
        updated_at: '2026-04-16T18:20:00Z',
        revision: testRevisionFromTimestamp('2026-04-16T18:20:00Z'),
        last_message_preview: 'Answer directly.',
      },
    ]
    const conversationSnapshots = {
      'conversation-thread-a': conversationFixture({
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/mode-project',
        chat_mode: 'plan',
        title: 'Planning thread',
        created_at: '2026-04-16T18:00:00Z',
        updated_at: '2026-04-16T18:10:00Z',
        revision: testRevisionFromTimestamp('2026-04-16T18:10:00Z'),
        turns: [
          {
            id: 'turn-a-mode',
            role: 'system',
            kind: 'mode_change',
            status: 'complete',
            content: 'plan',
            timestamp: '2026-04-16T18:00:01Z',
          },
          {
            id: 'turn-a-1',
            role: 'assistant',
            kind: 'message',
            status: 'complete',
            content: 'Draft the implementation plan.',
            timestamp: '2026-04-16T18:10:00Z',
          },
        ],
      }),
      'conversation-thread-b': conversationFixture({
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/mode-project',
        chat_mode: 'chat',
        title: 'Chat thread',
        created_at: '2026-04-16T18:11:00Z',
        updated_at: '2026-04-16T18:20:00Z',
        revision: testRevisionFromTimestamp('2026-04-16T18:20:00Z'),
        turns: [
          {
            id: 'turn-b-1',
            role: 'assistant',
            kind: 'message',
            status: 'complete',
            content: 'Answer directly.',
            timestamp: '2026-04-16T18:20:00Z',
          },
        ],
      }),
    }

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot(conversationSummaries, { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        const conversationIdMatch = url.match(/\/api\/conversations\/([^/?]+)/)
        const conversationId = conversationIdMatch ? decodeURIComponent(conversationIdMatch[1]!) : null
        if (conversationId && !url.includes('/turns')) {
          if (conversationId === 'conversation-thread-a') {
            threadAFetchCount += 1
            if (threadAFetchCount === 2) {
              return new Promise<Response>((resolve) => {
                resolveThreadARestore = resolve
              })
            }
          }
          return new Response(JSON.stringify(conversationPage(conversationSnapshots[conversationId as keyof typeof conversationSnapshots])), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/mode-project')
      useStore.getState().setActiveProjectPath('/tmp/mode-project')
      selectActiveConversation('conversation-thread-a')
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByTestId('project-active-chat-mode-badge')).toHaveAttribute('data-mode', 'plan')
    })
    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Switched to Plan mode')
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Draft the implementation plan.')
    })

    await user.click(await screen.findByRole('button', { name: 'Chat thread' }))

    await waitFor(() => {
      expect(screen.getByTestId('project-active-chat-mode-badge')).toHaveAttribute('data-mode', 'chat')
    })
    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Answer directly.')
    })

    await user.click(screen.getByRole('button', { name: 'Planning thread' }))

    await waitFor(() => {
      expect(threadAFetchCount).toBe(2)
      expect(resolveThreadARestore).not.toBeNull()
      expect(screen.getByTestId('project-active-chat-mode-badge')).toHaveAttribute('data-mode', 'plan')
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Switched to Plan mode')
      expect(screen.getByTestId('project-ai-conversation-history-list')).toHaveTextContent('Draft the implementation plan.')
    })

    resolveThreadARestore?.(
      new Response(JSON.stringify(conversationPage(conversationSnapshots['conversation-thread-a'])), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    )

    await waitFor(() => {
      expect(screen.getByTestId('project-active-chat-mode-badge')).toHaveAttribute('data-mode', 'plan')
    })
  })

  it('sends stripped plan-mode composer commands in a single turn request', async () => {
    const user = userEvent.setup()
    const turnRequests: Array<{ conversationId: string; body: Record<string, unknown> }> = []
    const settingsRequests: Array<Record<string, unknown>> = []

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        const conversationIdMatch = url.match(/\/api\/conversations\/([^/?]+)/)
        const conversationId = conversationIdMatch ? decodeURIComponent(conversationIdMatch[1]!) : null
        if (conversationId && init?.method === 'PUT' && url.includes('/settings')) {
          settingsRequests.push(JSON.parse(String(init.body || '{}')) as Record<string, unknown>)
          return new Response(JSON.stringify({ detail: 'unexpected settings request' }), { status: 500 })
        }
        if (conversationId && init?.method === 'POST' && url.includes('/turns')) {
          const body = JSON.parse(String(init.body || '{}')) as Record<string, unknown>
          turnRequests.push({ conversationId, body })
          return new Response(JSON.stringify(conversationAcceptance(conversationFixture({
            conversation_id: conversationId,
            conversation_handle: '',
            project_path: '/tmp/mode-project',
            chat_mode: 'plan',
            title: 'New thread',
            created_at: '2026-04-16T18:10:00Z',
            updated_at: '2026-04-16T18:10:01Z',
            revision: testRevisionFromTimestamp('2026-04-16T18:10:01Z'),
            turns: [
              {
                id: 'turn-mode-1',
                role: 'system',
                content: 'plan',
                timestamp: '2026-04-16T18:09:59Z',
                status: 'complete',
                kind: 'mode_change',
                artifact_id: null,
              },
              {
                id: clientTurnIdOf(init),
                role: 'user',
                content: 'Draft the settings endpoint.',
                timestamp: '2026-04-16T18:10:00Z',
                status: 'complete',
                kind: 'message',
                artifact_id: null,
              },
              {
                id: 'turn-assistant-1',
                role: 'assistant',
                content: '',
                timestamp: '2026-04-16T18:10:01Z',
                status: 'pending',
                kind: 'message',
                artifact_id: null,
              },
            ],
            segments: [],
            flow_run_requests: [],
            flow_launches: [],
          }), clientTurnIdOf(init), { assistant_turn_id: 'turn-assistant-1' })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'openai', llm_profile: null, model: 'gpt-5.4-mini', reasoning_effort: 'high' },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (conversationId && !url.includes('/turns')) {
          return new Response(JSON.stringify({ detail: 'Unknown conversation' }), { status: 404 })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/mode-project')
      useStore.getState().setActiveProjectPath('/tmp/mode-project')
    })

    renderProjectsPanel()

    await user.type(screen.getByTestId('project-ai-conversation-input'), '/plan Draft the settings endpoint.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))

    await waitFor(() => {
      expect(screen.getByTestId('project-active-chat-mode-badge')).toHaveAttribute('data-mode', 'plan')
    })
    expect(settingsRequests).toEqual([])
    expect(turnRequests).toHaveLength(1)
    expect(turnRequests[0]?.body).toMatchObject({
      project_path: '/tmp/mode-project',
      message: 'Draft the settings endpoint.',
      chat_mode: 'plan',
    })
    const history = screen.getByTestId('project-ai-conversation-history-list')
    expect(history).toHaveTextContent('Switched to Plan mode')
    expect(history).toHaveTextContent('Draft the settings endpoint.')
    expect(history).not.toHaveTextContent('/plan Draft the settings endpoint.')
    expect((history.textContent || '').indexOf('Switched to Plan mode')).toBeLessThan(
      (history.textContent || '').indexOf('Draft the settings endpoint.'),
    )
  })

  it('seeds project chat controls from defaults without writing inherited selectors back', async () => {
    const user = userEvent.setup()
    const turnRequests: Array<Record<string, unknown>> = []

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) {
          return new Response(JSON.stringify({
            providers: { codex: { status: 'available', error: null } },
            models: [
              {
                id: 'gpt-5.4-mini',
                display: 'GPT-5.4 Mini',
                is_default: false,
                supported_reasoning_efforts: ['low', 'high'],
                default_reasoning_effort: 'low',
              },
            ],
          }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        const conversationIdMatch = url.match(/\/api\/conversations\/([^/?]+)/)
        const conversationId = conversationIdMatch ? decodeURIComponent(conversationIdMatch[1]!) : null
        if (conversationId && init?.method === 'POST' && url.includes('/turns')) {
          const body = JSON.parse(String(init.body || '{}')) as Record<string, unknown>
          turnRequests.push(body)
          return new Response(JSON.stringify(conversationAcceptance(conversationFixture({
            conversation_id: conversationId,
            conversation_handle: '',
            project_path: '/tmp/model-project',
            chat_mode: 'chat',
            model: body.model,
            reasoning_effort: body.reasoning_effort,
            title: 'New thread',
            created_at: '2026-04-16T18:10:00Z',
            updated_at: '2026-04-16T18:10:01Z',
            revision: testRevisionFromTimestamp('2026-04-16T18:10:01Z'),
            turns: [
              {
                id: clientTurnIdOf(init),
                role: 'user',
                content: body.message,
                timestamp: '2026-04-16T18:10:00Z',
                status: 'complete',
                kind: 'message',
              },
              {
                id: 'turn-assistant-1',
                role: 'assistant',
                content: '',
                timestamp: '2026-04-16T18:10:01Z',
                status: 'pending',
                kind: 'message',
              },
            ],
            segments: [],
            flow_run_requests: [],
            flow_launches: [],
          }), clientTurnIdOf(init), { assistant_turn_id: 'turn-assistant-1' })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: { provider: 'openai', llm_profile: null, model: 'gpt-5.4-mini', reasoning_effort: 'high' },
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (conversationId && !url.includes('/turns')) {
          return new Response(JSON.stringify({ detail: 'Unknown conversation' }), { status: 404 })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.setState((state) => ({
        ...state,
        uiDefaults: {
          llm_model: 'gpt-5.4-mini',
          llm_provider: 'openai',
          reasoning_effort: 'high',
        },
      }))
      useStore.getState().registerProject('/tmp/model-project')
      useStore.getState().setActiveProjectPath('/tmp/model-project')
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/gpt-5.4.mini/i)
      expect(screen.getByRole('button', { name: /^Reasoning effort:/ })).toHaveTextContent('High')
    })

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Use the default chat controls.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))

    await waitFor(() => {
      expect(turnRequests).toHaveLength(1)
    })
    expect(turnRequests[0]).toMatchObject({
      project_path: '/tmp/model-project',
      message: 'Use the default chat controls.',
    })
    expect(turnRequests[0]).not.toHaveProperty('model')
    expect(turnRequests[0]).not.toHaveProperty('provider')
    expect(turnRequests[0]).not.toHaveProperty('reasoning_effort')
  })

  it('does not invent a Codex default when no model default is configured', async () => {
    const user = userEvent.setup()
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) {
          return new Response(JSON.stringify({
            models: {
              scope: 'project',
              source: 'workspace',
              revision: '1',
              stored: null,
              effective: null,
              validation_errors: [],
            },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        return new Response(JSON.stringify(url.includes('/workspace/api/projects/conversations') ? summarySnapshot([], { project_path: projectPathParam(url) }) : {}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.setState((state) => ({
        ...state,
        uiDefaults: { llm_model: '', llm_provider: '', reasoning_effort: '' },
      }))
      useStore.getState().registerProject('/tmp/model-project')
      useStore.getState().setActiveProjectPath('/tmp/model-project')
    })

    renderProjectsPanel()

    await waitFor(() => {
      const modelButton = screen.getByRole('button', { name: /^Model:/ })
      expect(modelButton).not.toHaveTextContent(/GPT-5\.4/i)
      // Nothing is configured, so no provider default runs either.
      expect(modelButton).toHaveTextContent('No default model')
      expect(modelButton).not.toHaveTextContent('Provider default')
      expect(screen.getByRole('button', { name: /^Reasoning effort:/ })).toBeDisabled()
    })
    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Hello')
    expect(screen.queryByText('The saved Codex model is no longer available. Select another model.')).toBeNull()
    expect(screen.getByTestId('project-chat-model-availability')).toHaveTextContent('No model is selected. Choose a model in Settings.')
    expect(screen.getByTestId('project-ai-conversation-send-button')).toBeDisabled()
  })

  it('commits explicit composer settings and sends later messages without copying selectors', async () => {
    const user = userEvent.setup()
    const settingsRequests: Array<Record<string, unknown>> = []
    const turnRequests: Array<Record<string, unknown>> = []
    const conversationSnapshots: Record<string, Record<string, unknown>> = {}

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) {
          return new Response(JSON.stringify({
            providers: { codex: { status: 'available', error: null } },
            models: [
              {
                id: 'gpt-5.4',
                display: 'GPT-5.4',
                is_default: true,
                supported_reasoning_efforts: ['low', 'high'],
                default_reasoning_effort: 'low',
              },
              {
                id: 'gpt-5.4-mini',
                display: 'GPT-5.4 Mini',
                is_default: false,
                supported_reasoning_efforts: ['low', 'medium'],
                default_reasoning_effort: 'medium',
              },
            ],
          }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        const conversationIdMatch = url.match(/\/api\/conversations\/([^/?]+)/)
        const conversationId = conversationIdMatch ? decodeURIComponent(conversationIdMatch[1]!) : null
        if (conversationId && init?.method === 'PUT' && url.includes('/settings')) {
          const body = JSON.parse(String(init.body || '{}')) as Record<string, unknown>
          settingsRequests.push(body)
          const updateIndex = settingsRequests.length
          const snapshot = conversationFixture({
            conversation_id: conversationId,
            conversation_handle: '',
            project_path: '/tmp/model-project',
            chat_mode: 'chat',
            model: (body.model_settings as Record<string, unknown>).model,
            reasoning_effort: (body.model_settings as Record<string, unknown>).reasoning_effort,
            settings: { models: { scope: 'conversation', revision: String(updateIndex), stored: body.model_settings, effective: body.model_settings, source: 'conversation' } },
            title: 'New thread',
            created_at: '2026-04-16T18:10:00Z',
            updated_at: `2026-04-16T18:10:0${updateIndex}Z`,
            turns: [],
            segments: [],
            flow_run_requests: [],
            flow_launches: [],
          })
          conversationSnapshots[conversationId] = snapshot
          return new Response(JSON.stringify(conversationMutationAck(snapshot)), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (conversationId && init?.method === 'POST' && url.includes('/turns')) {
          const body = JSON.parse(String(init.body || '{}')) as Record<string, unknown>
          turnRequests.push(body)
          return new Response(JSON.stringify(conversationAcceptance(conversationFixture({
            conversation_id: conversationId,
            conversation_handle: '',
            project_path: '/tmp/model-project',
            chat_mode: 'chat',
            model: body.model,
            reasoning_effort: body.reasoning_effort,
            title: 'New thread',
            created_at: '2026-04-16T18:10:00Z',
            updated_at: '2026-04-16T18:10:01Z',
            revision: testRevisionFromTimestamp('2026-04-16T18:10:01Z'),
            turns: [],
            segments: [],
            flow_run_requests: [],
            flow_launches: [],
          }), clientTurnIdOf(init))), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (conversationId && !url.includes('/turns')) {
          const snapshot = conversationSnapshots[conversationId]
          if (!snapshot) {
            return new Response(JSON.stringify({ detail: 'Unknown conversation' }), { status: 404 })
          }
          return new Response(JSON.stringify(conversationPage(snapshot)), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/model-project')
      useStore.getState().setActiveProjectPath('/tmp/model-project')
    })

    renderProjectsPanel()

    await openPicker(user)
    await user.click(await screen.findByRole('option', { name: 'GPT-5.4 Mini' }))
    await waitFor(() => expect(settingsRequests).toHaveLength(1))
    expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent('GPT-5.4 Mini')
    await openEffortPicker(user)
    const effortMenu = screen.getByRole('menu', { name: 'Reasoning effort' })
    expect(within(effortMenu).getByRole('menuitemradio', { name: 'Medium', exact: true })).toBeInTheDocument()
    expect(within(effortMenu).queryByRole('menuitemradio', { name: 'High', exact: true })).not.toBeInTheDocument()
    await user.click(within(effortMenu).getByRole('menuitemradio', { name: 'Medium', exact: true }))
    await waitFor(() => expect(settingsRequests).toHaveLength(2))
    expect(screen.getByRole('button', { name: /^Reasoning effort:/ })).toHaveTextContent('Medium')

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Continue with selected settings.')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))

    await waitFor(() => {
      expect(turnRequests).toHaveLength(1)
    })
    expect(settingsRequests[0]).toMatchObject({
      project_path: '/tmp/model-project',
      model_settings: { model: 'gpt-5.4-mini' },
    })
    expect(settingsRequests[1]).toMatchObject({
      project_path: '/tmp/model-project',
      model_settings: { model: 'gpt-5.4-mini', reasoning_effort: 'medium' },
    })
    expect(turnRequests[0]).toMatchObject({
      project_path: '/tmp/model-project',
      message: 'Continue with selected settings.',
    })
    expect(turnRequests[0]).not.toHaveProperty('model')
    expect(turnRequests[0]).not.toHaveProperty('provider')
    expect(turnRequests[0]).not.toHaveProperty('reasoning_effort')
  })

  it.each([false, true])('serializes custom edits with revision checks and delayed saves (conflict: %s)', async (conflict) => {
    const user = userEvent.setup()
    const initial = { provider: 'codex', llm_profile: null, model: 'gpt-5.4' as string | null, reasoning_effort: 'low', thinking: null, thinking_budget_tokens: null, reasoning_mode: null, reasoning_summary: null }
    let effective = { ...initial }
    let revision = 1
    const requests: { expected_revision: string; model_settings: typeof initial }[] = []
    const saves: (() => void)[] = []
    const snapshot = () => conversationFixture({
      conversation_id: 'codex-thread', project_path: '/tmp/model-project', chat_mode: 'chat',
      provider: effective.provider, model: effective.model, reasoning_effort: effective.reasoning_effort,
      title: 'Codex thread', created_at: '2026-04-16T18:00:00Z', updated_at: '2026-04-16T18:01:00Z', revision_override: revision,
      turns: [], segments: [], flow_run_requests: [], flow_launches: [],
      settings: { models: { scope: 'conversation', revision: String(revision), stored: effective, effective, source: 'conversation' } },
    })
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      let response: unknown = {}
      if (url.includes('/projects/chat-models')) return availableCodexModelsResponse()
      if (url.includes('/projects/metadata')) response = { branch: 'main', commit: 'abc123' }
      else if (url.includes('/projects/conversations')) response = summarySnapshot([snapshot()], { project_path: projectPathParam(url) })
      else if (url.includes('/conversations/codex-thread')) {
        if (init?.method === 'PUT') {
          const body = JSON.parse(String(init.body))
          requests.push(body)
          await new Promise<void>((resolve) => saves.push(resolve))
          if (body.expected_revision !== String(revision)) {
            return new Response(JSON.stringify({ error: 'Settings changed since this document was read. Reload before saving.' }), { status: 409 })
          }
          effective = body.model_settings
          revision += 1
          response = conversationMutationAck(snapshot())
        } else response = conversationPage(snapshot())
      }
      return new Response(JSON.stringify(response), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }))
    act(() => {
      useStore.getState().registerProject('/tmp/model-project')
      useStore.getState().setActiveProjectPath('/tmp/model-project')
      selectActiveConversation('codex-thread')
    })
    renderProjectsPanel()
    await waitFor(() => expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/GPT-5\.4/i))
    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Hello')
    expect(screen.getByTestId('project-ai-conversation-send-button')).toBeEnabled()
    await chooseEffort(user, 'High')
    expect(requests[0].model_settings).toEqual({ ...initial, reasoning_effort: 'high' })
    await act(async () => { saves[0]() })
    await openPicker(user)
    await user.type(screen.getByRole('combobox', { name: 'Search models' }), 'my-model')
    expect(requests).toHaveLength(1)
    await user.click(screen.getByRole('option', { name: 'Use "my-model" as a custom model' }))
    expect(requests).toHaveLength(2)
    expect(requests[1]).toMatchObject({ expected_revision: '2', model_settings: { model: 'my-model' } })
    await act(async () => { saves[1]() })
    expect(effective.model).toBe('my-model')
    expect(screen.getByTestId('project-chat-model-availability')).toHaveTextContent('The saved Codex model is no longer available. Select another model.')
    expect(screen.getByTestId('project-ai-conversation-send-button')).toBeDisabled()

    await chooseModel(user, 'Claude Code', 'claude-opus-4-6')
    await customModel(user, 'final-model')
    // Unknown Claude Code models have no advertised effort; the stored High remains unchanged.
    await openEffortPicker(user)
    expect(within(screen.getByRole('menu', { name: 'Reasoning effort' })).getAllByRole('menuitemradio')).toHaveLength(1)
    await user.keyboard('{Escape}')
    expect(requests).toHaveLength(3)
    if (conflict) revision += 1 // Another client wins while our request is in flight.
    await act(async () => { saves[2]() })
    if (conflict) {
      expect(await screen.findByText('Settings changed since this document was read. Reload before saving.')).toBeInTheDocument()
      expect(requests).toHaveLength(3)
      expect(effective.model).toBe('my-model')
      // After rejection, the composer reverts to the acknowledged settings instead of showing the rejected optimistic selection.
      expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent('my-model')
      expect(screen.getByRole('button', { name: /^Reasoning effort:/ })).toHaveTextContent('High')
      expect(screen.getByTestId('project-ai-conversation-send-button')).toBeDisabled()
    } else {
      expect(requests[3]).toMatchObject({ expected_revision: '4', model_settings: {
        provider: 'claude-code', model: 'final-model', reasoning_effort: 'high',
      } })
      await act(async () => { saves[3]() })
      expect(effective).toEqual({ provider: 'claude-code', llm_profile: null, model: 'final-model', reasoning_effort: 'high', thinking: null, thinking_budget_tokens: null, reasoning_mode: null, reasoning_summary: null })
      expect(requests.map((request) => request.expected_revision)).toEqual(['1', '2', '3', '4'])
      expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent('final-model')
      expect(screen.getByRole('button', { name: /^Reasoning effort:/ })).toHaveTextContent('High')
      expect(screen.getByTestId('project-ai-conversation-send-button')).toBeEnabled()
    }
  })

  it('keeps a saved Codex summary through a model chosen while Codex checks, once its check is in', async () => {
    const user = userEvent.setup()
    const saved = { provider: 'codex', llm_profile: null, model: 'gpt-5.4' as string | null, reasoning_effort: null, thinking: null, thinking_budget_tokens: null, reasoning_mode: null, reasoning_summary: 'detailed' }
    let effective = { ...saved }
    let revision = 1
    let checked = false
    const requests: { model_settings: typeof saved }[] = []
    const snapshot = () => conversationFixture({
      conversation_id: 'summary-thread', project_path: '/tmp/model-project', chat_mode: 'chat',
      provider: effective.provider, model: effective.model, reasoning_effort: effective.reasoning_effort,
      title: 'Summary thread', created_at: '2026-04-16T18:00:00Z', updated_at: '2026-04-16T18:01:00Z', revision_override: revision,
      turns: [], segments: [], flow_run_requests: [], flow_launches: [],
      settings: { models: { scope: 'conversation', revision: String(revision), stored: effective, effective, source: 'conversation' } },
    })
    const codex = (id: string) => ({ provider: 'codex', id, display: id, is_default: id === 'gpt-5.4', supported_reasoning_efforts: ['low'], supported_reasoning_summaries: ['auto', 'concise', 'detailed'] })
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      let response: unknown = {}
      if (url.includes('/projects/chat-models')) {
        response = checked
          ? { providers: { codex: { status: 'available', error: null, label: 'Codex', setup_status: 'ready' } }, models: [codex('gpt-5.4'), codex('gpt-5.4-mini')] }
          : { providers: { codex: { status: 'checking', error: null, label: 'Codex' } }, models: [] }
      } else if (url.includes('/projects/metadata')) response = { branch: 'main', commit: 'abc123' }
      else if (url.includes('/projects/conversations')) response = summarySnapshot([snapshot()], { project_path: projectPathParam(url) })
      else if (url.includes('/conversations/summary-thread')) {
        if (init?.method === 'PUT') {
          const body = JSON.parse(String(init.body))
          requests.push(body)
          effective = body.model_settings
          revision += 1
          response = conversationMutationAck(snapshot())
        } else response = conversationPage(snapshot())
      }
      return new Response(JSON.stringify(response), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }))
    act(() => {
      useStore.getState().registerProject('/tmp/model-project')
      useStore.getState().setActiveProjectPath('/tmp/model-project')
      selectActiveConversation('summary-thread')
    })
    renderProjectsPanel()
    await waitFor(() => expect(screen.getByRole('button', { name: /^Model:/ })).toBeEnabled())
    await openPicker(user)
    expect(within(screen.getByRole('group', { name: 'Codex' })).getByRole('status')).toHaveTextContent('Checking…')
    await customModel(user, 'gpt-5.4-mini')
    expect(requests).toEqual([expect.objectContaining({ model_settings: { ...saved, model: 'gpt-5.4-mini' } })])

    // Codex's check ends: the chosen model offers the summary, which is still saved and discoverable under More options.
    checked = true
    act(() => window.dispatchEvent(new Event('spark:harness-checked')))
    await openPicker(user)
    const moreOptions = await screen.findByRole('button', { name: /More options/ })
    expect(moreOptions).toHaveTextContent('Summary: Detailed')
    await user.click(moreOptions)
    expect(await within(await screen.findByRole('group', { name: 'Summary' })).findByRole('button', { name: 'Detailed' })).toHaveAttribute('aria-pressed', 'true')
    expect(requests).toHaveLength(1)
    expect(effective).toEqual({ ...saved, model: 'gpt-5.4-mini' })
  })

  it('preserves an inherited profile through effort and model edits, explicit selection and reset', async () => {
    const user = userEvent.setup()
    const group = { provider: null as string | null, llm_profile: 'team' as string | null, model: null as string | null, reasoning_effort: 'low' as string | null }
    let effective = { ...group }
    let stored: typeof group | null = null
    let revision = 1
    const requests: Record<string, unknown>[] = []
    const snapshot = () => conversationFixture({
      conversation_id: 'profile-thread', project_path: '/tmp/model-project', chat_mode: 'chat',
      provider: effective.provider || 'openai_compatible', model: effective.model, reasoning_effort: effective.reasoning_effort,
      title: 'Profile thread', created_at: '2026-04-16T18:00:00Z', updated_at: `2026-04-16T18:00:0${revision}Z`, revision_override: revision,
      turns: [], segments: [], flow_run_requests: [], flow_launches: [],
      settings: { models: { scope: 'conversation', revision: String(revision), stored, effective, source: stored ? 'conversation' : 'workspace' } },
    })
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      let response: unknown = {}
      if (url.includes('/llm-profiles')) response = { profiles: [{id:'team', provider:'openai_compatible', models:['model-one','model-two'], reasoning_efforts:['high'], default_model:'model-one', configured:false}, {id:'manual',provider:'openai_compatible',models:['manual-model'],configured:false}] }
      else if (url.includes('/projects/chat-models')) response = { providers:{codex:{status:'unavailable',error:null,label:'Codex'}, 'claude-code':{status:'available',error:null,label:'Claude Code'}}, models:[{provider:'claude-code',id:'claude-opus-4-6',supported_reasoning_efforts:[]}] }
      else if (url.includes('/projects/metadata')) response = {branch:'main',commit:'abc123'}
      else if (url.includes('/projects/conversations')) response = summarySnapshot([snapshot()], { project_path: projectPathParam(url) })
      else if (url.includes('/conversations/profile-thread')) {
        if (init?.method === 'PUT') {
          const body = JSON.parse(String(init.body)) as Record<string, unknown>
          requests.push(body)
          stored = body.model_settings as typeof group | null
          effective = stored || { ...group }
          revision += 1
          response = conversationMutationAck(snapshot())
        } else response = conversationPage(snapshot())
      }
      return new Response(JSON.stringify(response), {status:200, headers:{'Content-Type':'application/json'}})
    }))
    act(() => {
      useStore.getState().registerProject('/tmp/model-project')
      useStore.getState().setActiveProjectPath('/tmp/model-project')
      selectActiveConversation('profile-thread')
    })
    renderProjectsPanel()
    await screen.findByRole('button', { name: /Model: model-one.*Workspace default/ })
    // Inheriting a resolved profile unlocks effort and atomically pins the effective model on selection.
    await chooseEffort(user, 'High')
    await waitFor(() => expect(requests).toHaveLength(1))
    expect(requests[0]).toMatchObject({model_settings:{provider:null,llm_profile:'team',model:'model-one',reasoning_effort:'high'}})
    await chooseModel(user, 'openai_compatible / team', 'model-two')
    await waitFor(() => expect(requests).toHaveLength(2))
    expect(requests[1]).toMatchObject({model_settings:{...group,model:'model-two',reasoning_effort:'high'}})
    await chooseModel(user, 'Claude Code', 'claude-opus-4-6')
    await waitFor(() => expect(requests).toHaveLength(3))
    expect(requests[2]).toMatchObject({model_settings:{provider:'claude-code',llm_profile:null,model:'claude-opus-4-6',reasoning_effort:'high'}})
    await openPicker(user)
    await user.click(screen.getByRole('button', {name:/^Use default ·/}))
    await waitFor(() => expect(requests).toHaveLength(4))
    expect(requests[3]).toHaveProperty('model_settings', null)
    await screen.findByRole('button', { name: /Model: model-one.*Workspace default/ })
    await chooseModel(user, 'openai_compatible / manual', 'manual-model')
    await waitFor(() => expect(requests).toHaveLength(5))
    expect(requests[4]).toMatchObject({model_settings:{provider:null,llm_profile:'manual',model:'manual-model',reasoning_effort:null}})
  })

  it('shows each thread’s own project chat model and effort when switching threads', async () => {
    const user = userEvent.setup()
    const conversationSummaries = [
      {
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/model-project',
        title: 'Full model thread',
        created_at: '2026-04-16T18:00:00Z',
        updated_at: '2026-04-16T18:10:00Z',
        revision: testRevisionFromTimestamp('2026-04-16T18:10:00Z'),
      },
      {
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/model-project',
        title: 'Mini model thread',
        created_at: '2026-04-16T18:11:00Z',
        updated_at: '2026-04-16T18:20:00Z',
        revision: testRevisionFromTimestamp('2026-04-16T18:20:00Z'),
      },
    ]
    const conversationSnapshots = {
      'conversation-thread-a': conversationFixture({
        conversation_id: 'conversation-thread-a',
        project_path: '/tmp/model-project',
        chat_mode: 'chat',
        provider: 'codex',
        model: 'gpt-5.4',
        reasoning_effort: 'high',
        title: 'Full model thread',
        created_at: '2026-04-16T18:00:00Z',
        updated_at: '2026-04-16T18:10:00Z',
        revision: testRevisionFromTimestamp('2026-04-16T18:10:00Z'),
        turns: [],
        segments: [],
        flow_run_requests: [],
        flow_launches: [],
      }),
      'conversation-thread-b': conversationFixture({
        conversation_id: 'conversation-thread-b',
        project_path: '/tmp/model-project',
        chat_mode: 'chat',
        provider: 'codex',
        model: 'gpt-5.4-mini',
        reasoning_effort: 'low',
        title: 'Mini model thread',
        created_at: '2026-04-16T18:11:00Z',
        updated_at: '2026-04-16T18:20:00Z',
        revision: testRevisionFromTimestamp('2026-04-16T18:20:00Z'),
        turns: [],
        segments: [],
        flow_run_requests: [],
        flow_launches: [],
      }),
    }

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) {
          return new Response(JSON.stringify({
            providers: { codex: { status: 'available', error: null } },
            models: [
              {
                id: 'gpt-5.4',
                display: 'GPT-5.4',
                is_default: true,
                supported_reasoning_efforts: ['high'],
                default_reasoning_effort: 'high',
              },
              {
                id: 'gpt-5.4-mini',
                display: 'GPT-5.4 Mini',
                is_default: false,
                supported_reasoning_efforts: ['low'],
                default_reasoning_effort: 'low',
              },
            ],
          }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot(conversationSummaries, { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        const conversationIdMatch = url.match(/\/api\/conversations\/([^/?]+)/)
        const conversationId = conversationIdMatch ? decodeURIComponent(conversationIdMatch[1]!) : null
        if (conversationId && !url.includes('/turns')) {
          return new Response(JSON.stringify(conversationPage(conversationSnapshots[conversationId as keyof typeof conversationSnapshots])), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        return new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/model-project')
      useStore.getState().setActiveProjectPath('/tmp/model-project')
      selectActiveConversation('conversation-thread-a')
    })

    renderProjectsPanel()

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/gpt-5.4/i)
      expect(screen.getByRole('button', { name: /^Reasoning effort:/ })).toHaveTextContent('High')
    })

    await user.click(await screen.findByRole('button', { name: 'Mini model thread' }))

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/gpt-5.4.mini/i)
      expect(screen.getByRole('button', { name: /^Reasoning effort:/ })).toHaveTextContent('Low')
    })
  })

  it('disables Codex model selection and sending when model discovery fails', async () => {
    const user = userEvent.setup()

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/chat-models')) {
          return new Response(JSON.stringify({
            providers: {
              codex: {
                status: 'unavailable',
                error: 'Codex model discovery failed: app-server exited',
                label: 'Codex',
              },
            },
            models: [],
          }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main', commit: 'abc123def456' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/settings')) {
          const codex = { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null }
          return new Response(JSON.stringify({
            models: { scope: 'project', source: 'workspace', revision: '1', stored: null, effective: codex, validation_errors: [] },
          }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        return new Response(JSON.stringify({ detail: 'Unknown conversation' }), { status: 404 })
      }),
    )

    act(() => {
      useStore.getState().registerProject('/tmp/unavailable-model-project')
      useStore.getState().setActiveProjectPath('/tmp/unavailable-model-project')
    })

    renderProjectsPanel()

    const availability = await screen.findByTestId('project-chat-model-availability')
    expect(availability).toHaveTextContent('Codex model discovery failed: app-server exited')
    expect(screen.getByRole('button', { name: /^Model:/ })).toBeEnabled()
    await openPicker(user)
    await user.click(screen.getByRole('button', { name: '1 unavailable provider' }))
    const codex = within(screen.getByRole('group', { name: 'Codex', exact: true }))
    expect(codex.getByRole('status')).toHaveTextContent('Codex model discovery failed: app-server exited')
    expect(codex.queryByRole('option')).not.toBeInTheDocument()
    expect(codex.queryByRole('option', { name: 'gpt-5.2-codex' })).not.toBeInTheDocument()
    await user.keyboard('{Escape}')

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Keep this draft.')
    expect(screen.getByTestId('project-ai-conversation-send-button')).toBeDisabled()
  })

  it('opens the Model picker via Ctrl+/ shortcut and handles /model and /effort slash commands in the composer', async () => {
    const user = userEvent.setup()
    const settingsRequests: Array<Record<string, unknown>> = []
    const turnRequests: Array<Record<string, unknown>> = []
    let stored: Record<string, unknown> | null = null
    let revision = 1
    const snapshot = (conversationId: string) => conversationFixture({
      conversation_id: conversationId,
      project_path: '/tmp/shortcut-project',
      chat_mode: 'chat',
      provider: (stored?.provider as string | null) ?? 'codex',
      model: (stored?.model as string | null) ?? null,
      reasoning_effort: (stored?.reasoning_effort as string | null) ?? null,
      title: 'Shortcut thread',
      created_at: '2026-04-16T18:00:00Z',
      updated_at: '2026-04-16T18:01:00Z',
      revision_override: revision,
      turns: [],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      settings: {
        models: {
          scope: 'conversation',
          revision: String(revision),
          stored,
          effective: stored ?? { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
          source: stored ? 'conversation' : 'workspace',
        },
      },
    })

    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/workspace/api/projects/chat-models')) {
        return new Response(JSON.stringify({
          providers: {
            codex: { status: 'available', error: null, label: 'Codex' },
            'claude-code': { status: 'available', error: null, label: 'Claude Code' },
          },
          models: [
            { provider: 'codex', id: 'gpt-5.4', display: 'GPT-5.4', is_default: true, supported_reasoning_efforts: ['low', 'high'], default_reasoning_effort: 'low' },
            { provider: 'codex', id: 'gpt-5.4-mini', display: 'GPT-5.4 Mini', is_default: false, supported_reasoning_efforts: ['medium'] },
            { provider: 'claude-code', id: 'claude-opus-4-6', display: 'Claude Opus 4.6', is_default: true, supported_reasoning_efforts: [] },
          ],
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/metadata')) {
        return new Response(JSON.stringify({ branch: 'main', commit: 'abc123' }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/settings')) {
        return new Response(JSON.stringify({
          models: {
            scope: 'project',
            source: 'workspace',
            revision: '1',
            stored: null,
            effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: null },
          },
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/conversations')) {
        return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      const match = url.match(/\/api\/conversations\/([^/?]+)\/(settings|turns)/)
      if (match) {
        const [, conversationId, action] = match
        const body = JSON.parse(String(init?.body || '{}')) as Record<string, unknown>
        if (action === 'settings') {
          settingsRequests.push(body)
          stored = (body.model_settings as Record<string, unknown> | null) ?? null
          revision += 1
          return new Response(JSON.stringify(conversationMutationAck(snapshot(conversationId))), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        turnRequests.push(body)
      }
      return new Response(JSON.stringify({}), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }))

    act(() => {
      useStore.getState().registerProject('/tmp/shortcut-project')
      useStore.getState().setActiveProjectPath('/tmp/shortcut-project')
    })

    renderProjectsPanel()
    await waitFor(() => expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent('GPT-5.4'))

    // Ctrl+/ from the composer opens the Model picker and focuses search.
    const input = screen.getByTestId('project-ai-conversation-input')
    await user.click(input)
    await user.keyboard('{Control>}/{/Control}')
    expect(await screen.findByRole('combobox', { name: 'Search models' })).toHaveFocus()
    await user.keyboard('{Escape}')

    // Bare /model opens the Model picker without sending a turn.
    await user.click(input)
    await user.type(input, '/model{Enter}')
    expect(await screen.findByRole('combobox', { name: 'Search models' })).toHaveFocus()
    expect(input).toHaveValue('')
    await user.keyboard('{Escape}')

    // /effort high on inherited model auto-pins effective model + effort atomically.
    await user.click(input)
    await user.type(input, '/effort high{Enter}')
    await waitFor(() => expect(settingsRequests).toHaveLength(1))
    expect(settingsRequests[0]).toMatchObject({
      model_settings: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: 'high' },
    })
    expect(screen.getByRole('button', { name: /^Reasoning effort:/ })).toHaveTextContent('High')

    // /model <query> switches model directly without sending a turn.
    await user.click(input)
    await user.type(input, '/model GPT-5.4 Mini{Enter}')
    await waitFor(() => expect(settingsRequests).toHaveLength(2))
    expect(settingsRequests[1]).toMatchObject({
      model_settings: { provider: 'codex', model: 'gpt-5.4-mini' },
    })

    // Invalid /effort surfaces inline error and does not send a message.
    await user.click(input)
    await user.type(input, '/effort xhigh{Enter}')
    expect(await screen.findByTestId('project-panel-error')).toHaveTextContent(/not supported/i)
    expect(turnRequests).toHaveLength(0)
  })

  it('resolves fresh project defaults before enabling effort, pins the project default with secondary settings, and serializes an immediate turn after /effort', async () => {
    const user = userEvent.setup()
    let resolveProjectSettings!: () => void
    const projectSettingsGate = new Promise<void>((resolve) => { resolveProjectSettings = resolve })
    let releaseSettingsSave!: () => void
    const settingsSaveGate = new Promise<void>((resolve) => { releaseSettingsSave = resolve })
    const callOrder: string[] = []
    const settingsRequests: Array<Record<string, unknown>> = []
    const turnRequests: Array<Record<string, unknown>> = []
    const projectDefault = {
      provider: 'anthropic',
      llm_profile: null,
      model: 'claude-opus-4-6',
      reasoning_effort: 'low',
      thinking: 'budget',
      thinking_budget_tokens: 2048,
      reasoning_mode: null,
      reasoning_summary: null,
    }
    let stored: Record<string, unknown> | null = null
    let revision = 1

    const snapshot = (conversationId: string) => conversationFixture({
      conversation_id: conversationId,
      project_path: '/tmp/project-default-chat',
      chat_mode: 'chat',
      provider: (stored?.provider as string) ?? projectDefault.provider,
      model: (stored?.model as string) ?? projectDefault.model,
      reasoning_effort: (stored?.reasoning_effort as string) ?? projectDefault.reasoning_effort,
      title: 'Project default thread',
      created_at: '2026-04-16T18:00:00Z',
      updated_at: '2026-04-16T18:01:00Z',
      revision_override: revision,
      turns: [],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      settings: {
        models: {
          scope: 'conversation',
          revision: String(revision),
          stored,
          effective: stored ?? projectDefault,
          source: stored ? 'conversation' : 'project',
        },
      },
    })

    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/workspace/api/settings')) {
        await projectSettingsGate
        return new Response(JSON.stringify({
          models: {
            scope: 'project',
            source: 'project',
            revision: '1',
            stored: projectDefault,
            effective: projectDefault,
          },
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/chat-models')) {
        return new Response(JSON.stringify({
          providers: {
            codex: { status: 'available', error: null, label: 'Codex' },
            anthropic: { status: 'available', error: null, label: 'Anthropic' },
          },
          models: [
            { provider: 'codex', id: 'gpt-5.4', display: 'GPT-5.4', is_default: true, supported_reasoning_efforts: ['low', 'high'], default_reasoning_effort: 'low' },
            {
              provider: 'anthropic',
              id: 'claude-opus-4-6',
              display: 'Claude Opus 4.6',
              is_default: true,
              supported_reasoning_efforts: ['low', 'high'],
              supported_thinking: ['adaptive', 'budget'],
            },
          ],
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/metadata')) {
        return new Response(JSON.stringify({ branch: 'main', commit: 'abc123' }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/conversations')) {
        return new Response(JSON.stringify(summarySnapshot([], { project_path: projectPathParam(url) })), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      const match = url.match(/\/api\/conversations\/([^/?]+)\/(settings|turns)/)
      if (match) {
        const [, conversationId, action] = match
        const body = JSON.parse(String(init?.body || '{}')) as Record<string, unknown>
        if (action === 'settings') {
          callOrder.push('settings:start')
          settingsRequests.push(body)
          await settingsSaveGate
          stored = (body.model_settings as Record<string, unknown> | null) ?? null
          revision += 1
          callOrder.push('settings:done')
          return new Response(JSON.stringify(conversationMutationAck(snapshot(conversationId))), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        callOrder.push('turn:start')
        turnRequests.push(body)
        return new Response(JSON.stringify(conversationAcceptance(snapshot(conversationId), clientTurnIdOf(init))), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      return new Response(JSON.stringify({}), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }))

    act(() => {
      useStore.setState((state) => ({
        ...state,
        uiDefaults: { llm_provider: 'codex', llm_model: 'gpt-5.4', reasoning_effort: 'low' },
      }))
      useStore.getState().registerProject('/tmp/project-default-chat')
      useStore.getState().setActiveProjectPath('/tmp/project-default-chat')
    })

    renderProjectsPanel()

    // Before /workspace/api/settings resolves, Mode and Effort stay disabled and /effort refuses to pin Codex.
    const effortBeforeLoad = await screen.findByRole('button', { name: 'Reasoning effort: unavailable' })
    expect(effortBeforeLoad).toBeDisabled()
    expect(screen.getByTestId('project-active-chat-mode-badge')).toBeDisabled()
    const input = screen.getByTestId('project-ai-conversation-input')
    await user.type(input, '/effort high{Enter}')
    expect(await screen.findByTestId('project-panel-error')).toHaveTextContent(/No active model is resolved/i)
    expect(settingsRequests).toHaveLength(0)

    // Once project defaults resolve, the trigger names Project default and active secondary options, and Mode/Effort unlock.
    await act(async () => { resolveProjectSettings() })
    const modelBtn = await screen.findByRole('button', { name: 'Model: Claude Opus 4.6, Anthropic, Project default, Budget (2048)' })
    expect(modelBtn).toHaveAttribute('title', expect.stringContaining('Project default: Claude Opus 4.6 (Anthropic)'))
    expect(screen.getByTestId('project-active-chat-mode-badge')).toBeEnabled()
    expect(screen.getByRole('button', { name: 'Reasoning effort: Low (default)' })).toBeEnabled()

    // /effort high pins the project default (preserving thinking + budget) and an immediate turn waits for settings ack.
    await user.clear(input)
    await user.type(input, '/effort high{Enter}')
    await waitFor(() => expect(settingsRequests).toHaveLength(1))
    expect(settingsRequests[0]).toMatchObject({
      model_settings: {
        provider: 'anthropic',
        llm_profile: null,
        model: 'claude-opus-4-6',
        reasoning_effort: 'high',
        thinking: 'budget',
        thinking_budget_tokens: 2048,
      },
    })

    // Immediately send a message while PUT /settings is still held in flight.
    await user.type(input, 'Run with pinned project default{Enter}')
    await Promise.resolve()
    expect(turnRequests).toHaveLength(0)

    await act(async () => { releaseSettingsSave() })
    await waitFor(() => expect(turnRequests).toHaveLength(1))
    expect(callOrder).toEqual(['settings:start', 'settings:done', 'turn:start'])
    expect(turnRequests[0]).toMatchObject({ message: 'Run with pinned project default' })
  })

  it('tracks live project/workspace default changes in an open inherited chat while respecting role precedence', async () => {
    const user = userEvent.setup()
    let liveParent = {
      source: 'workspace' as 'workspace' | 'project',
      effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: 'low' },
    }
    const settingsWrites: Array<Record<string, unknown>> = []
    const inheritedSnapshot = () => conversationFixture({
      conversation_id: 'open-inherited',
      project_path: '/tmp/live-parent-project',
      chat_mode: 'chat',
      provider: 'codex',
      model: 'gpt-5.4',
      reasoning_effort: 'low',
      title: 'Inherited thread',
      created_at: '2026-04-16T18:00:00Z',
      updated_at: '2026-04-16T18:01:00Z',
      revision_override: 1,
      turns: [],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      settings: {
        models: {
          scope: 'conversation',
          revision: '1',
          stored: null,
          effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: 'low' },
          source: 'workspace',
        },
      },
    })
    const roleSnapshot = () => conversationFixture({
      conversation_id: 'role-thread',
      project_path: '/tmp/live-parent-project',
      chat_mode: 'chat',
      provider: 'codex',
      model: 'gpt-5.4',
      reasoning_effort: 'low',
      title: 'Role thread',
      created_at: '2026-04-16T18:02:00Z',
      updated_at: '2026-04-16T18:03:00Z',
      revision_override: 1,
      turns: [],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      settings: {
        models: {
          scope: 'conversation',
          revision: '1',
          stored: null,
          effective: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: 'low' },
          source: 'role',
        },
      },
    })

    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/workspace/api/settings')) {
        return new Response(JSON.stringify({
          models: {
            scope: 'project',
            source: liveParent.source,
            revision: '2',
            stored: liveParent.source === 'project' ? liveParent.effective : null,
            effective: liveParent.effective,
          },
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/chat-models')) {
        return new Response(JSON.stringify({
          providers: {
            codex: { status: 'available', error: null, label: 'Codex' },
            anthropic: { status: 'available', error: null, label: 'Anthropic' },
          },
          models: [
            { provider: 'codex', id: 'gpt-5.4', display: 'GPT-5.4', is_default: true, supported_reasoning_efforts: ['low', 'high'] },
            { provider: 'anthropic', id: 'claude-opus-4-6', display: 'Claude Opus 4.6', is_default: true, supported_reasoning_efforts: ['low', 'high'] },
          ],
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/metadata')) {
        return new Response(JSON.stringify({ branch: 'main', commit: 'abc123' }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/conversations')) {
        return new Response(JSON.stringify(summarySnapshot([inheritedSnapshot(), roleSnapshot()], { project_path: projectPathParam(url) })), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/conversations/open-inherited') || url.includes('/conversations/role-thread')) {
        const isRole = url.includes('role-thread')
        if (init?.method === 'PUT') {
          const body = JSON.parse(String(init.body)) as Record<string, unknown>
          settingsWrites.push(body)
          const saved = body.model_settings as Record<string, unknown>
          const base = isRole ? roleSnapshot() : inheritedSnapshot()
          return new Response(JSON.stringify(conversationMutationAck({
            ...base,
            revision: 2,
            settings: { models: { scope: 'conversation', revision: '2', stored: saved, effective: saved, source: 'conversation' } },
          })), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        return new Response(JSON.stringify(conversationPage(isRole ? roleSnapshot() : inheritedSnapshot())), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      return new Response(JSON.stringify({}), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }))

    act(() => {
      useStore.getState().registerProject('/tmp/live-parent-project')
      useStore.getState().setActiveProjectPath('/tmp/live-parent-project')
      selectActiveConversation('open-inherited')
    })

    renderProjectsPanel()
    await screen.findByRole('button', { name: 'Model: GPT-5.4, Codex, Workspace default' })

    // Project default changes while the inherited chat stays open.
    liveParent = {
      source: 'project',
      effective: { provider: 'anthropic', llm_profile: null, model: 'claude-opus-4-6', reasoning_effort: 'low' },
    }
    act(() => {
      window.dispatchEvent(new CustomEvent('spark:settings-live-event', { detail: { payload: { section: 'project_models' } } }))
    })
    await screen.findByRole('button', { name: 'Model: Claude Opus 4.6, Anthropic, Project default' })

    // /effort high pins the live project default (Anthropic), not the stale snapshot (Codex).
    const input = screen.getByTestId('project-ai-conversation-input')
    await user.type(input, '/effort high{Enter}')
    await waitFor(() => expect(settingsWrites).toHaveLength(1))
    expect(settingsWrites[0]).toMatchObject({
      model_settings: { provider: 'anthropic', llm_profile: null, model: 'claude-opus-4-6', reasoning_effort: 'high' },
    })

    // Switching to a role-inherited chat keeps role precedence even though the project default is Anthropic.
    await user.click(screen.getByRole('button', { name: 'Role thread' }))
    await screen.findByRole('button', { name: 'Model: GPT-5.4, Codex, Role default' })
    await chooseEffort(user, 'High')
    await waitFor(() => expect(settingsWrites).toHaveLength(2))
    expect(settingsWrites[1]).toMatchObject({
      model_settings: { provider: 'codex', llm_profile: null, model: 'gpt-5.4', reasoning_effort: 'high' },
    })
  })

  it('shares one profile load across picker and /model, allows submit button for /model when Codex is unavailable, and clears retired Codex warnings on live default swap', async () => {
    const user = userEvent.setup()
    let profileRequestCount = 0
    let resolveProfiles!: () => void
    const profilesReady = new Promise<void>((resolve) => { resolveProfiles = resolve })
    const settingsWrites: Record<string, unknown>[] = []
    let codexStatus: 'unavailable' | 'available' = 'unavailable'
    let liveParent = {
      source: 'workspace' as 'workspace' | 'project',
      effective: { provider: 'codex', llm_profile: null as string | null, model: 'retired-codex', reasoning_effort: 'low' },
    }

    const retiredSnapshot = () => conversationFixture({
      conversation_id: 'retired-inherited',
      project_path: '/tmp/live-codex-recovery',
      chat_mode: 'chat',
      provider: 'codex',
      model: 'retired-codex',
      reasoning_effort: 'low',
      title: 'Retired thread',
      created_at: '2026-04-16T18:00:00Z',
      updated_at: '2026-04-16T18:01:00Z',
      revision_override: 1,
      turns: [],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      settings: {
        models: {
          scope: 'conversation',
          revision: '1',
          stored: null,
          effective: { provider: 'codex', llm_profile: null, model: 'retired-codex', reasoning_effort: 'low' },
          source: 'workspace',
        },
      },
    })

    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/llm-profiles')) {
        profileRequestCount += 1
        await profilesReady
        return new Response(JSON.stringify({
          profiles: [
            { id: 'review-local', label: 'Reviewer Local', provider: 'openai_compatible', configured: true, models: ['review-profile-model'], default_model: 'review-profile-model' },
          ],
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/settings')) {
        return new Response(JSON.stringify({
          models: {
            scope: 'project',
            source: liveParent.source,
            revision: '2',
            stored: liveParent.source === 'project' ? liveParent.effective : null,
            effective: liveParent.effective,
          },
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/chat-models')) {
        return new Response(JSON.stringify({
          providers: {
            codex: codexStatus === 'unavailable'
              ? { status: 'unavailable', error: 'Codex offline', label: 'Codex' }
              : { status: 'available', error: null, label: 'Codex' },
          },
          models: codexStatus === 'unavailable'
            ? []
            : [{ provider: 'codex', id: 'current-codex', display: 'Current Codex', is_default: true, supported_reasoning_efforts: ['low', 'high'] }],
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/metadata')) {
        return new Response(JSON.stringify({ branch: 'main', commit: 'abc123' }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/workspace/api/projects/conversations')) {
        return new Response(JSON.stringify(summarySnapshot([retiredSnapshot()], { project_path: projectPathParam(url) })), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/conversations/retired-inherited')) {
        if (init?.method === 'PUT') {
          const body = JSON.parse(String(init.body)) as Record<string, unknown>
          settingsWrites.push(body)
          const saved = body.model_settings as Record<string, unknown>
          const base = retiredSnapshot()
          return new Response(JSON.stringify(conversationMutationAck({
            ...base,
            revision: 2,
            settings: { models: { scope: 'conversation', revision: '2', stored: saved, effective: saved, source: 'conversation' } },
          })), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        return new Response(JSON.stringify(conversationPage(retiredSnapshot())), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      return new Response(JSON.stringify({}), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }))

    act(() => {
      useStore.getState().registerProject('/tmp/live-codex-recovery')
      useStore.getState().setActiveProjectPath('/tmp/live-codex-recovery')
      selectActiveConversation('retired-inherited')
    })

    renderProjectsPanel()
    await screen.findByTestId('project-chat-model-availability')

    // Picker and controller share a single in-flight LLM profile fetch.
    expect(profileRequestCount).toBe(1)

    const input = screen.getByTestId('project-ai-conversation-input')
    const sendButton = screen.getByTestId('project-ai-conversation-send-button')

    // Ordinary messages remain blocked when Codex discovery is unavailable.
    await user.type(input, 'Hello world')
    expect(sendButton).toBeDisabled()

    // `/model` enables the visible submit button and opens the picker when clicked.
    await user.clear(input)
    await user.type(input, '/model')
    expect(sendButton).toBeEnabled()
    await user.click(sendButton)
    expect(await screen.findByRole('listbox', { name: 'Models' })).toBeInTheDocument()
    await user.keyboard('{Escape}')

    // Resolve the single shared profile request: both picker and `/model` see the profile immediately.
    await act(async () => { resolveProfiles() })
    await openPicker(user)
    expect(await screen.findByRole('option', { name: 'review-profile-model' })).toBeInTheDocument()
    await user.keyboard('{Escape}')

    // Codex becomes available with only `current-codex`, leaving `retired-codex` unavailable until the live default changes.
    codexStatus = 'available'
    act(() => {
      window.dispatchEvent(new CustomEvent('spark:settings-live-event', { detail: { payload: { section: 'codex' } } }))
    })
    await waitFor(() => {
      expect(screen.getByTestId('project-chat-model-availability')).toHaveTextContent('The saved Codex model is no longer available.')
    })
    await user.type(input, 'Check send guard')
    expect(sendButton).toBeDisabled()

    // Live project default update replaces `retired-codex` with `current-codex`: warning clears and Send enables without reload.
    liveParent = {
      source: 'project',
      effective: { provider: 'codex', llm_profile: null, model: 'current-codex', reasoning_effort: 'low' },
    }
    act(() => {
      window.dispatchEvent(new CustomEvent('spark:settings-live-event', { detail: { payload: { section: 'project_models' } } }))
    })
    await screen.findByRole('button', { name: 'Model: Current Codex, Codex, Project default' })
    await waitFor(() => {
      expect(screen.queryByTestId('project-chat-model-availability')).not.toBeInTheDocument()
    })
    expect(sendButton).toBeEnabled()

    // `/model review-local/review-profile-model` agrees with the picker and submits cleanly through the visible submit button.
    await user.clear(input)
    await user.type(input, '/model review-local/review-profile-model')
    expect(sendButton).toBeEnabled()
    await user.click(sendButton)
    await waitFor(() => expect(settingsWrites).toHaveLength(1))
    expect(settingsWrites[0]).toMatchObject({
      model_settings: { provider: null, llm_profile: 'review-local', model: 'review-profile-model' },
    })
  })

  it.each([
    ['codex', 'Provider codex requires an explicit model.'],
    ['claude-code', 'Provider claude-code requires an explicit model.'],
  ])('disables Send and shows the backend validation error when %s is stored without a model', async (provider, backendError) => {
    const user = userEvent.setup()
    const stored = { provider, llm_profile: null, model: null, reasoning_effort: null }
    const snapshot = conversationFixture({
      conversation_id: `no-model-${provider}`,
      project_path: '/tmp/model-project',
      chat_mode: 'chat',
      provider: null,
      model: null,
      reasoning_effort: null,
      title: 'Missing model thread',
      created_at: '2026-04-16T18:00:00Z',
      updated_at: '2026-04-16T18:00:01Z',
      revision_override: 1,
      turns: [],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      settings: {
        models: {
          scope: 'conversation',
          revision: '1',
          stored,
          effective: null,
          source: 'conversation',
          validation_errors: [backendError],
        },
      },
    })
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/projects/chat-models')) return availableCodexModelsResponse()
      if (url.includes('/projects/metadata')) return new Response(JSON.stringify({ branch: 'main', commit: 'abc123' }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      if (url.includes('/projects/conversations')) return new Response(JSON.stringify(summarySnapshot([snapshot], { project_path: projectPathParam(url) })), { status: 200, headers: { 'Content-Type': 'application/json' } })
      if (url.includes(`/conversations/no-model-${provider}`)) return new Response(JSON.stringify(conversationPage(snapshot)), { status: 200, headers: { 'Content-Type': 'application/json' } })
      return new Response(JSON.stringify({}), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }))

    act(() => {
      useStore.getState().registerProject('/tmp/model-project')
      useStore.getState().setActiveProjectPath('/tmp/model-project')
      selectActiveConversation(`no-model-${provider}`)
    })

    renderProjectsPanel()

    const notice = await screen.findByTestId('project-chat-model-availability')
    expect(notice).toHaveTextContent(backendError)
    expect(notice).not.toHaveTextContent(/no longer available/i)
    expect(screen.queryByTestId('project-panel-error')).not.toBeInTheDocument()
    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Hello')
    expect(screen.getByTestId('project-ai-conversation-send-button')).toBeDisabled()
  })

  it('disables Send with the no-model wording when nothing is chosen and relies on backend validation rather than client rules', async () => {
    const user = userEvent.setup()
    const unsetSnapshot = conversationFixture({
      conversation_id: 'unset-thread',
      project_path: '/tmp/model-project',
      chat_mode: 'chat',
      provider: null,
      model: null,
      reasoning_effort: null,
      title: 'Unset thread',
      created_at: '2026-04-16T18:00:00Z',
      updated_at: '2026-04-16T18:00:01Z',
      revision_override: 1,
      turns: [],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      settings: {
        models: {
          scope: 'conversation',
          revision: '1',
          stored: null,
          effective: null,
          source: 'workspace',
          validation_errors: [],
        },
      },
    })
    // A backend-validated selection with model: null (e.g. a harness without model selection) stays sendable: no client-side rule overrides the backend.
    const backendValidWithoutModelSnapshot = conversationFixture({
      conversation_id: 'backend-valid-no-model',
      project_path: '/tmp/model-project',
      chat_mode: 'chat',
      provider: 'claude-code',
      model: null,
      reasoning_effort: null,
      title: 'Backend-approved thread',
      created_at: '2026-04-16T18:00:00Z',
      updated_at: '2026-04-16T18:00:02Z',
      revision_override: 1,
      turns: [],
      segments: [],
      flow_run_requests: [],
      flow_launches: [],
      settings: {
        models: {
          scope: 'conversation',
          revision: '1',
          stored: { provider: 'claude-code', llm_profile: null, model: null, reasoning_effort: null },
          effective: { provider: 'claude-code', llm_profile: null, model: null, reasoning_effort: null },
          source: 'conversation',
          validation_errors: [],
        },
      },
    })
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/projects/chat-models')) return availableCodexModelsResponse()
      if (url.includes('/workspace/api/settings')) {
        return new Response(JSON.stringify({
          models: { scope: 'project', source: 'workspace', revision: '1', stored: null, effective: null, validation_errors: [] },
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/projects/metadata')) return new Response(JSON.stringify({ branch: 'main', commit: 'abc123' }), { status: 200, headers: { 'Content-Type': 'application/json' } })
      if (url.includes('/projects/conversations')) {
        return new Response(JSON.stringify(summarySnapshot([unsetSnapshot, backendValidWithoutModelSnapshot], { project_path: projectPathParam(url) })), { status: 200, headers: { 'Content-Type': 'application/json' } })
      }
      if (url.includes('/conversations/unset-thread')) return new Response(JSON.stringify(conversationPage(unsetSnapshot)), { status: 200, headers: { 'Content-Type': 'application/json' } })
      if (url.includes('/conversations/backend-valid-no-model')) return new Response(JSON.stringify(conversationPage(backendValidWithoutModelSnapshot)), { status: 200, headers: { 'Content-Type': 'application/json' } })
      return new Response(JSON.stringify({}), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }))

    act(() => {
      useStore.getState().registerProject('/tmp/model-project')
      useStore.getState().setActiveProjectPath('/tmp/model-project')
      selectActiveConversation('unset-thread')
    })

    renderProjectsPanel()

    const notice = await screen.findByTestId('project-chat-model-availability')
    expect(notice).toHaveTextContent('No model is selected. Choose a model in Settings.')
    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Hello')
    expect(screen.getByTestId('project-ai-conversation-send-button')).toBeDisabled()

    await user.click(screen.getByRole('button', { name: 'Backend-approved thread' }))
    await waitFor(() => {
      expect(screen.queryByTestId('project-chat-model-availability')).not.toBeInTheDocument()
    })
    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Hello')
    expect(screen.getByTestId('project-ai-conversation-send-button')).toBeEnabled()
  })

  describe('Send gating while model settings resolve', () => {
    const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
    const settingsGroup = (provider: string | null, model: string | null) => ({
      provider, llm_profile: null, model, reasoning_effort: null, thinking: null, thinking_budget_tokens: null, reasoning_mode: null, reasoning_summary: null,
    })
    const codexDefault = settingsGroup('codex', 'gpt-5.4')
    const projectDefaultView = { scope: 'project', source: 'project', revision: '1', stored: codexDefault, effective: codexDefault, validation_errors: [] }
    const sendButton = () => screen.getByTestId('project-ai-conversation-send-button')
    type Group = ReturnType<typeof settingsGroup>
    const conversationView = (revision: number, stored: Group | null, effective: Group | null, source = 'conversation') => (
      { scope: 'conversation', revision: String(revision), stored, effective, source, validation_errors: [] }
    )

    // A chat whose settings PUTs wait for the test; `answer` gives the view the backend saves.
    const mountChat = (options: {
      id: string
      fresh?: boolean
      view?: Record<string, unknown>
      standingRole?: boolean
      inherited?: () => Response
      profiles?: unknown[]
      answer: (stored: Group | null, revision: number) => Record<string, unknown>
    }) => {
      resetLlmProfilesCache()
      const state = { view: options.view, revision: 1, exists: !options.fresh }
      const saves: Array<() => void> = []
      const snapshot = () => conversationFixture({
        conversation_id: options.id, project_path: '/tmp/model-project', chat_mode: 'chat',
        title: 'Settings thread', created_at: '2026-04-16T18:00:00Z', updated_at: '2026-04-16T18:01:00Z', revision_override: state.revision,
        turns: [], segments: [], flow_run_requests: [], flow_launches: [],
        settings: { models: state.view },
        ...(options.standingRole ? { standing_role: { name: 'reviewer', title: 'Reviewer', state: 'idle' } } : {}),
      })
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/llm-profiles')) return json({ profiles: options.profiles ?? [] })
        if (url.includes('/workspace/api/settings')) return options.inherited?.() ?? json({ models: projectDefaultView })
        if (url.includes('/projects/conversations')) return json(summarySnapshot(state.exists ? [snapshot()] : [], { project_path: projectPathParam(url) }))
        const conversationId = conversationIdOf(url)
        if (conversationId && init?.method === 'PUT') {
          const stored = JSON.parse(String(init.body)).model_settings as Group | null
          await new Promise<void>((resolve) => saves.push(resolve))
          state.revision += 1
          state.view = options.answer(stored?.provider || stored?.llm_profile ? stored : null, state.revision)
          state.exists = true
          return json(conversationMutationAck({ ...snapshot(), conversation_id: conversationId }))
        }
        if (conversationId && state.exists) return json(conversationPage({ ...snapshot(), conversation_id: conversationId }))
        if (conversationId) return json({ detail: 'Unknown conversation' }, 404)
        return json({})
      }))
      act(() => {
        useStore.getState().registerProject('/tmp/model-project')
        useStore.getState().setActiveProjectPath('/tmp/model-project')
        if (!options.fresh) selectActiveConversation(options.id)
      })
      renderProjectsPanel()
      return { saves, state, snapshot }
    }
    const release = async (saves: Array<() => void>, index: number) => {
      await waitFor(() => expect(saves.length).toBeGreaterThan(index))
      await act(async () => { saves[index]!() })
    }

    it('keeps Send disabled on a fresh chat until inherited settings load, and says so when loading fails', async () => {
      const user = userEvent.setup()
      const settingsReplies: Array<(response: Response) => void> = []
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) return new Promise<Response>((resolve) => settingsReplies.push(resolve))
        if (url.includes('/projects/conversations')) return json(summarySnapshot([], { project_path: projectPathParam(url) }))
        return json({})
      }))
      act(() => {
        useStore.getState().registerProject('/tmp/fresh-project')
        useStore.getState().setActiveProjectPath('/tmp/fresh-project')
      })
      renderProjectsPanel()

      await user.type(await screen.findByTestId('project-ai-conversation-input'), 'Hello')
      await waitFor(() => expect(settingsReplies.length).toBeGreaterThan(0))
      expect(sendButton()).toBeDisabled()
      expect(screen.queryByTestId('project-chat-model-availability')).toBeNull()

      await act(async () => { settingsReplies.splice(0).forEach((reply) => reply(json({ detail: 'settings unavailable' }, 500))) })
      expect(await screen.findByTestId('project-chat-model-availability')).toHaveTextContent('Unable to load the default model settings.')
      expect(sendButton()).toBeDisabled()

      act(() => { window.dispatchEvent(new Event('focus')) })
      await waitFor(() => expect(settingsReplies.length).toBeGreaterThan(0))
      await act(async () => { settingsReplies.splice(0).forEach((reply) => reply(json({ models: projectDefaultView }))) })
      await waitFor(() => expect(sendButton()).toBeEnabled())
      expect(screen.queryByTestId('project-chat-model-availability')).toBeNull()
    })

    it('keeps Send disabled through an explicit harness switch and a reset to default, without stale notices', async () => {
      const user = userEvent.setup()
      const staleError = 'Model gone-model is not available for codex.'
      let view: Record<string, unknown> = {
        scope: 'conversation', revision: '1', stored: settingsGroup('codex', 'gone-model'), effective: null, source: 'conversation', validation_errors: [staleError],
      }
      let revision = 1
      const saves: Array<() => void> = []
      const snapshot = () => conversationFixture({
        conversation_id: 'switch-thread', project_path: '/tmp/model-project', chat_mode: 'chat',
        title: 'Switch thread', created_at: '2026-04-16T18:00:00Z', updated_at: '2026-04-16T18:01:00Z', revision_override: revision,
        turns: [], segments: [], flow_run_requests: [], flow_launches: [],
        settings: { models: view },
      })
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) return json({ models: projectDefaultView })
        if (url.includes('/projects/conversations')) return json(summarySnapshot([snapshot()], { project_path: projectPathParam(url) }))
        if (url.includes('/conversations/switch-thread')) {
          if (init?.method === 'PUT') {
            const stored = JSON.parse(String(init.body)).model_settings as ReturnType<typeof settingsGroup> | null
            await new Promise<void>((resolve) => saves.push(resolve))
            const inherits = !stored?.provider && !stored?.llm_profile
            revision += 1
            view = inherits
              ? { scope: 'conversation', revision: String(revision), stored: null, effective: codexDefault, source: 'project', validation_errors: [] }
              : { scope: 'conversation', revision: String(revision), stored, effective: stored, source: 'conversation', validation_errors: [] }
            return json(conversationMutationAck(snapshot()))
          }
          return json(conversationPage(snapshot()))
        }
        return json({})
      }))
      act(() => {
        useStore.getState().registerProject('/tmp/model-project')
        useStore.getState().setActiveProjectPath('/tmp/model-project')
        selectActiveConversation('switch-thread')
      })
      renderProjectsPanel()

      expect(await screen.findByTestId('project-chat-model-availability')).toHaveTextContent(staleError)
      await user.type(screen.getByTestId('project-ai-conversation-input'), 'Hello')
      expect(sendButton()).toBeDisabled()

      // Switching harness: the old harness's error no longer applies, but nothing may send until the switch lands.
      await chooseModel(user, 'Claude Code', 'claude-opus-4-6')
      await waitFor(() => expect(saves).toHaveLength(1))
      expect(screen.queryByTestId('project-chat-model-availability')).toBeNull()
      expect(sendButton()).toBeDisabled()
      await act(async () => { saves[0]!() })
      await waitFor(() => expect(sendButton()).toBeEnabled())

      // "Use default" resolves to the inherited Codex default, another harness switch.
      await openPicker(user)
      await user.click(screen.getByRole('button', { name: /^Use default/ }))
      await waitFor(() => expect(saves).toHaveLength(2))
      expect(screen.queryByTestId('project-chat-model-availability')).toBeNull()
      expect(sendButton()).toBeDisabled()
      await act(async () => { saves[1]!() })
      await waitFor(() => expect(sendButton()).toBeEnabled())
      expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/GPT-5\.4/)
    })

    it('leaves an unset Codex model to backend validation instead of calling it no longer available', async () => {
      const user = userEvent.setup()
      const codexWithoutModel = settingsGroup('codex', null)
      const thread = conversationFixture({
        conversation_id: 'codex-unset', project_path: '/tmp/model-project', chat_mode: 'chat',
        title: 'Codex unset', created_at: '2026-04-16T18:00:00Z', updated_at: '2026-04-16T18:01:00Z', revision_override: 1,
        turns: [], segments: [], flow_run_requests: [], flow_launches: [],
        settings: { models: { scope: 'conversation', revision: '1', stored: codexWithoutModel, effective: codexWithoutModel, source: 'conversation', validation_errors: [] } },
      })
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/projects/chat-models')) return availableCodexModelsResponse()
        if (url.includes('/workspace/api/settings')) return json({ models: projectDefaultView })
        if (url.includes('/projects/conversations')) return json(summarySnapshot([thread], { project_path: projectPathParam(url) }))
        if (url.includes('/conversations/codex-unset')) return json(conversationPage(thread))
        return json({})
      }))
      act(() => {
        useStore.getState().registerProject('/tmp/model-project')
        useStore.getState().setActiveProjectPath('/tmp/model-project')
        selectActiveConversation('codex-unset')
      })
      renderProjectsPanel()

      await user.type(await screen.findByTestId('project-ai-conversation-input'), 'Hello')
      await waitFor(() => expect(sendButton()).toBeEnabled())
      expect(screen.queryByText(/no longer available/i)).toBeNull()
    })

    it('keeps Send disabled until a switch settles when Use default queues the original harness back', async () => {
      const user = userEvent.setup()
      const claude = settingsGroup('claude-code', 'claude-opus-4-6')
      const { saves } = mountChat({
        id: 'queued-back', view: conversationView(1, claude, claude),
        answer: (stored, revision) => stored ? conversationView(revision, stored, stored) : conversationView(revision, null, codexDefault, 'project'),
      })
      await user.type(await screen.findByTestId('project-ai-conversation-input'), 'Hello')
      await waitFor(() => expect(sendButton()).toBeEnabled())

      await chooseModel(user, 'Codex', 'GPT-5.4')
      await waitFor(() => expect(saves).toHaveLength(1))
      // Back to the inherited Codex default while the switch is still saving: the draft now matches Codex,
      // but the switch to it has not landed.
      await openPicker(user)
      await user.click(screen.getByRole('button', { name: /^Use default/ }))
      expect(sendButton()).toBeDisabled()
      await release(saves, 0)
      expect(sendButton()).toBeDisabled()
      await release(saves, 1)
      await waitFor(() => expect(sendButton()).toBeEnabled())
    })

    it('keeps Send disabled through a harness switch whose live update lands before its save answers', async () => {
      const user = userEvent.setup()
      const claude = settingsGroup('claude-code', 'claude-opus-4-6')
      const { saves, state, snapshot } = mountChat({
        id: 'live-first', view: conversationView(1, codexDefault, codexDefault),
        answer: (stored, revision) => conversationView(revision, stored, stored),
      })
      await user.type(await screen.findByTestId('project-ai-conversation-input'), 'Hello')
      await waitFor(() => expect(sendButton()).toBeEnabled())

      await chooseModel(user, 'Claude Code', 'claude-opus-4-6')
      await waitFor(() => expect(saves).toHaveLength(1))
      state.revision = 2
      state.view = conversationView(2, claude, claude)
      act(() => dispatchConversationLive('conversation.changes', 'live-first', '/tmp/model-project', liveChangesBatch([conversationRow(snapshot())])))
      await waitFor(() => expect(useStore.getState().homeConversationCache.conversationsById['live-first']?.model_settings_view?.stored?.provider).toBe('claude-code'))
      expect(sendButton()).toBeDisabled()
      await release(saves, 0)
      await waitFor(() => expect(sendButton()).toBeEnabled())
    })

    it('keeps Send disabled on a fresh chat whose defaults failed to load until its first model save is acknowledged', async () => {
      const user = userEvent.setup()
      const { saves } = mountChat({
        id: 'unused', fresh: true,
        inherited: () => json({ detail: 'settings unavailable' }, 500),
        answer: (stored, revision) => conversationView(revision, stored, stored),
      })
      await user.type(await screen.findByTestId('project-ai-conversation-input'), 'Hello')
      expect(await screen.findByTestId('project-chat-model-availability')).toHaveTextContent('Unable to load the default model settings.')
      expect(sendButton()).toBeDisabled()

      // The same Codex model the cached UI defaults name; the backend has not confirmed it yet.
      await chooseModel(user, 'Codex', 'GPT-5.4')
      await waitFor(() => expect(saves).toHaveLength(1))
      expect(sendButton()).toBeDisabled()
      await release(saves, 0)
      await waitFor(() => expect(sendButton()).toBeEnabled())
    })

    it('treats a standing role chat\'s reset destination as unknown while its override hides the role default', async () => {
      const user = userEvent.setup()
      const anthropic = settingsGroup('claude-code', 'claude-opus-4-6')
      const { saves } = mountChat({
        id: 'role-thread', standingRole: true, view: conversationView(1, anthropic, anthropic),
        inherited: () => json({ models: { ...projectDefaultView, stored: anthropic, effective: anthropic } }),
        // The role's own default, which this chat's override hid, is Codex.
        answer: (stored, revision) => stored ? conversationView(revision, stored, stored) : conversationView(revision, null, codexDefault, 'role'),
      })
      await user.type(await screen.findByTestId('project-ai-conversation-input'), 'Hello')
      await waitFor(() => expect(sendButton()).toBeEnabled())

      await openPicker(user)
      const useDefault = screen.getByRole('button', { name: /^Use default/ })
      expect(useDefault).toHaveTextContent('Use default · Role default')
      await user.click(useDefault)
      await waitFor(() => expect(saves).toHaveLength(1))
      expect(sendButton()).toBeDisabled()
      expect(screen.getByRole('button', { name: /^Model:/ })).not.toHaveTextContent(/claude-opus-4-6/i)
      await release(saves, 0)
      await waitFor(() => expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/GPT-5\.4/))
      expect(sendButton()).toBeEnabled()
    })

    it('names an empty reset destination in the Use default row of a chat with its own model', async () => {
      const user = userEvent.setup()
      const claude = settingsGroup('claude-code', 'claude-opus-4-6')
      mountChat({
        id: 'no-defaults', view: conversationView(1, claude, claude),
        inherited: () => json({ models: { scope: 'project', source: 'workspace', revision: '1', stored: null, effective: null, validation_errors: [] } }),
        answer: (stored, revision) => conversationView(revision, stored, stored),
      })
      await waitFor(() => expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/claude-opus-4-6/i))
      await openPicker(user)
      expect(screen.getByRole('button', { name: /^Use default/ })).toHaveTextContent('Use default · No default model')
    })

    it('treats a profile sharing a native provider\'s id as another harness', async () => {
      const user = userEvent.setup()
      const claude = settingsGroup('claude-code', 'claude-opus-4-6')
      const { saves } = mountChat({
        id: 'same-id', view: conversationView(1, claude, claude),
        profiles: [{ id: 'claude-code', label: 'Team Claude', provider: 'openai_compatible', models: ['team-model'], default_model: 'team-model', configured: true }],
        answer: (stored, revision) => conversationView(revision, stored, stored),
      })
      const input = await screen.findByTestId('project-ai-conversation-input')
      await waitFor(() => expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/claude-opus-4-6/i))
      await user.type(input, '/model team-model{Enter}')
      await waitFor(() => expect(saves).toHaveLength(1))
      await user.type(input, 'Hello')
      expect(sendButton()).toBeDisabled()
      await release(saves, 0)
      await waitFor(() => expect(sendButton()).toBeEnabled())
    })

    it('treats an inherited LLM profile named codex as a profile, not native Codex, when resetting to it', async () => {
      const user = userEvent.setup()
      const anthropic = settingsGroup('claude-code', 'claude-opus-4-6')
      const profileDefault = { ...settingsGroup(null, 'profile-only'), llm_profile: 'codex' }
      const { saves } = mountChat({
        id: 'profile-reset', view: conversationView(1, anthropic, anthropic),
        profiles: [{ id: 'codex', label: 'Team Codex', provider: 'openai_compatible', models: ['profile-only'], default_model: 'profile-only', configured: true }],
        inherited: () => json({ models: { ...projectDefaultView, stored: profileDefault, effective: profileDefault } }),
        answer: (stored, revision) => stored ? conversationView(revision, stored, stored) : conversationView(revision, null, profileDefault, 'project'),
      })
      await user.type(await screen.findByTestId('project-ai-conversation-input'), 'Hello')
      await waitFor(() => expect(sendButton()).toBeEnabled())

      await openPicker(user)
      await user.click(screen.getByRole('button', { name: /^Use default/ }))
      await waitFor(() => expect(saves).toHaveLength(1))
      expect(sendButton()).toBeDisabled()
      expect(screen.queryByTestId('project-chat-model-availability')).toBeNull()
      await release(saves, 0)
      await waitFor(() => expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/profile-only/))
      await waitFor(() => expect(sendButton()).toBeEnabled())
      expect(screen.queryByTestId('project-chat-model-availability')).toBeNull()
    })

    it('keeps Send disabled once a live default change turns a pending reset into a harness switch', async () => {
      const user = userEvent.setup()
      let projectDefault: Group = codexDefault
      const liveDefaultChange = async (next: Group) => {
        projectDefault = next
        await act(async () => {
          window.dispatchEvent(new CustomEvent('spark:settings-live-event', { detail: { payload: { section: 'project_models' } } }))
        })
      }
      const { saves } = mountChat({
        id: 'live-reset', view: conversationView(1, codexDefault, codexDefault),
        inherited: () => json({ models: { ...projectDefaultView, stored: projectDefault, effective: projectDefault } }),
        answer: (stored, revision) => stored ? conversationView(revision, stored, stored) : conversationView(revision, null, projectDefault, 'project'),
      })
      await user.type(await screen.findByTestId('project-ai-conversation-input'), 'Hello')
      await waitFor(() => expect(sendButton()).toBeEnabled())

      // Resetting to the Codex project default keeps the harness, so Send stays usable and queues behind the save.
      await openPicker(user)
      await user.click(screen.getByRole('button', { name: /^Use default/ }))
      await waitFor(() => expect(saves).toHaveLength(1))
      expect(sendButton()).toBeEnabled()

      await liveDefaultChange(settingsGroup('claude-code', 'claude-opus-4-6'))
      await waitFor(() => expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/claude-opus-4-6/i))
      expect(sendButton()).toBeDisabled()
      // Changing back before the save answers does not end the switch already seen.
      await liveDefaultChange(codexDefault)
      await waitFor(() => expect(screen.getByRole('button', { name: /^Model:/ })).toHaveTextContent(/GPT-5\.4/))
      expect(sendButton()).toBeDisabled()
      await release(saves, 0)
      await waitFor(() => expect(sendButton()).toBeEnabled())
    })
  })
})
