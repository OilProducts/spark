import App from '@/App'
import { useStore } from '@/store'
import { createEmptyTriggerForm } from '@/features/triggers/model/triggerForm'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { conversationPage, summarySnapshot } from '@/test/conversationWire'

class MockEventSource {
  static readonly CONNECTING = 0
  static readonly OPEN = 1
  static readonly CLOSED = 2
  static readonly instances: MockEventSource[] = []
  readonly url: string
  readyState = MockEventSource.OPEN
  onopen: ((event: Event) => void) | null = null
  onmessage: ((event: MessageEvent<string>) => void) | null = null
  onerror: ((event: Event) => void) | null = null

  constructor(url: string | URL) {
    this.url = String(url)
    MockEventSource.instances.push(this)
  }

  close() {
    this.readyState = MockEventSource.CLOSED
  }

  emitMessage(payload: unknown) {
    this.onmessage?.(new MessageEvent('message', {
      data: typeof payload === 'string' ? payload : JSON.stringify(payload),
    }))
  }
}

const findLatestEventSource = (pattern: string) =>
  MockEventSource.instances.filter((eventSource) => eventSource.url.includes(pattern)).at(-1) ?? null

const resetMockEventSources = () => {
  MockEventSource.instances.length = 0
}

const setViewportWidth = (width: number) => {
  Object.defineProperty(window, 'innerWidth', {
    configurable: true,
    writable: true,
    value: width,
  })
  window.dispatchEvent(new Event('resize'))
}

const resetAppShellState = () => {
  // The app records each view in the URL; start every test from a clean location.
  window.history.replaceState(null, '', window.location.pathname + window.location.search)
  {
useStore.setState({...useStore.getState(),
viewMode: 'home',
activeProjectPath: null,
projectRegistry: {},
projectSessionsByPath: {},
projectRegistrationError: null,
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
triggersSession: {
      status: 'idle',
      error: null,
      triggers: [],
      selectedTriggerId: null,
      revealedWebhookSecrets: {},
      createFormOpen: false,
      newTriggerDraft: {
        form: createEmptyTriggerForm(null),
      },
      editTriggerDraftsByTriggerId: {},
    }});
}
}

const resolveRequestUrl = (input: RequestInfo | URL): string => {
  if (typeof input === 'string') return input
  if (input instanceof URL) return input.toString()
  return input.url
}

const jsonResponse = (payload: unknown, init?: ResponseInit) =>
  new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
    ...init,
  })

const createDeferred = <T,>() => {
  let resolve!: (value: T | PromiseLike<T>) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((innerResolve, innerReject) => {
    resolve = innerResolve
    reject = innerReject
  })
  return { promise, resolve, reject }
}

const buildProjectRecord = (projectPath: string) => ({
  project_id: projectPath.split('/').filter(Boolean).join('-'),
  project_path: projectPath,
  display_name: projectPath.split('/').filter(Boolean).at(-1) ?? projectPath,
  created_at: '2026-03-25T12:00:00Z',
  last_opened_at: '2026-03-25T12:00:00Z',
  last_accessed_at: null,
  is_favorite: false,
  active_conversation_id: null,
})

const buildConversationSummary = ({
  conversationId,
  projectPath,
  title,
  revision = 1,
}: {
  conversationId: string
  projectPath: string
  title: string
  revision?: number
}) => ({
  conversation_id: conversationId,
  conversation_handle: null,
  project_path: projectPath,
  title,
  created_at: '2026-03-25T12:00:00Z',
  updated_at: '2026-03-25T12:05:00Z',
  revision,
  last_message_preview: null,
})

// A thread-list response for the project the request names.
const threadListResponse = (url: string, summaries: Array<Record<string, unknown>>) => jsonResponse(summarySnapshot(summaries, {
  project_path: new URL(url, 'http://localhost').searchParams.get('project_path'),
}))

const buildConversationSnapshot = ({
  conversationId,
  projectPath,
  title,
  turns = [],
  segments = [],
  revision,
}: {
  conversationId: string
  projectPath: string
  title: string
  turns?: Array<{
    id: string
    role: 'user' | 'assistant'
    status: 'pending' | 'streaming' | 'complete' | 'failed'
    content: string
    timestamp: string
  }>
  segments?: Array<Record<string, unknown>>
  revision?: number
}) => {
  const latestTimestamp = turns.reduce((latest, turn) => {
    const parsed = Date.parse(turn.timestamp)
    return Number.isFinite(parsed) ? Math.max(latest, parsed) : latest
  }, Date.parse('2026-03-25T12:00:00Z'))
  const updatedAt = new Date(latestTimestamp).toISOString().replace('.000Z', 'Z')
  return {
    revision: revision ?? Math.floor(latestTimestamp / 1000),
    conversation_id: conversationId,
    conversation_handle: `${conversationId}-handle`,
    project_path: projectPath,
    title,
    created_at: '2026-03-25T12:00:00Z',
    updated_at: updatedAt,
    turns,
    segments,
  }
}

const buildTriggerRecord = ({
  id,
  name,
  projectPath = '/tmp/project',
  protectedTrigger = false,
}: {
  id: string
  name: string
  projectPath?: string
  protectedTrigger?: boolean
}) => ({
  id,
  project_path: projectPath,
  name,
  enabled: true,
  protected: protectedTrigger,
  revision: 'revision-1',
  source_type: 'schedule',
  created_at: '2026-03-22T00:00:00Z',
  updated_at: '2026-03-22T00:00:00Z',
  action: {
    mode: 'conversation', conversation_id: 'chat-1', message: 'Check the forecast',
  },
  source: { kind: 'interval', interval_seconds: 300 },
  state: {
    last_fired_at: null,
    last_result: null,
    last_error: null,
    next_run_at: '2026-03-22T00:05:00Z',
    recent_history: [],
  },
  webhook_secret: null,
})

const openChat = async (user: ReturnType<typeof userEvent.setup>, projectPath: string, title: string) => {
  const group = screen.getAllByTestId('chats-project-group').find((entry) => entry.dataset.projectPath === projectPath)!
  if (within(group).getByTestId('chats-project-toggle').getAttribute('aria-expanded') !== 'true') {
    await user.click(within(group).getByTestId('chats-project-toggle'))
  }
  await user.click(await within(group).findByRole('button', { name: title }))
}

const openProjectPage = async (user: ReturnType<typeof userEvent.setup>, projectPath: string) => {
  const group = await waitFor(() => {
    const found = screen.getAllByTestId('chats-project-group').find((entry) => entry.dataset.projectPath === projectPath)
    expect(found).toBeDefined()
    return found!
  })
  await user.click(within(group).getByTestId('chats-project-settings'))
}

describe('App shell behavior', () => {
  beforeEach(() => {
    resetAppShellState()
    resetMockEventSources()
    vi.stubGlobal('EventSource', MockEventSource as unknown as typeof EventSource)
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/attention')) return Response.json({ items: [] })
        if (url.includes('/workspace/api/projects')) {
          return new Response(JSON.stringify([]), {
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
  })

  afterEach(() => {
    resetMockEventSources()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('identifies the Preview window in the activity bar', () => {
    vi.stubGlobal('__SPARK_PREVIEW__', true)
    render(<App />)
    expect(within(screen.getByTestId('activity-bar')).getByText('Preview')).toBeVisible()
  })

  it('renders shell regions and switches among projects/triggers/settings modes', async () => {
    const user = userEvent.setup()
    render(<App />)

    expect(screen.getByTestId('app-shell')).toBeVisible()
    expect(screen.getByTestId('app-main')).toBeVisible()
    expect(screen.getByTestId('activity-bar')).toBeVisible()
    expect(within(screen.getByTestId('activity-bar')).getAllByRole('button').map(button => button.textContent)).toEqual([
      'Overview', 'Chats', 'Board', 'Triggers', 'Usage', 'Inbox', 'Settings', 'More',
    ])
    expect(screen.getByTestId('projects-panel')).toBeVisible()
    expect(screen.getByTestId('add-project-button')).toBeVisible()
    // No top tabs, project selector or project settings button remain.
    expect(screen.queryByTestId('top-nav')).not.toBeInTheDocument()
    expect(screen.queryByTestId('view-mode-tabs')).not.toBeInTheDocument()
    expect(screen.queryByTestId('top-nav-project-switcher')).not.toBeInTheDocument()
    expect(screen.queryByTestId('top-nav-project-settings-button')).not.toBeInTheDocument()
    expect(screen.getByTestId('activity-chats')).toHaveAttribute('aria-current', 'page')

    await user.click(screen.getByTestId('activity-triggers'))
    expect(useStore.getState().viewMode).toBe('triggers')
    expect(screen.getByTestId('triggers-panel')).toBeVisible()

    await user.click(screen.getByTestId('activity-settings'))
    expect(useStore.getState().viewMode).toBe('settings')
    expect(await screen.findByTestId('settings-panel')).toBeVisible()

    await user.click(screen.getByTestId('activity-chats'))
    expect(useStore.getState().viewMode).toBe('home')
    expect(screen.getByTestId('projects-panel')).toBeVisible()
  })

  it('opens Triggers from the activity bar; arrow keys move focus and Enter opens the view', async () => {
    const user = userEvent.setup()
    render(<App />)

    await user.click(screen.getByTestId('activity-triggers'))
    expect(useStore.getState().viewMode).toBe('triggers')
    expect(screen.getByTestId('triggers-panel')).toBeVisible()

    // The Inbox is on the way, as it is in the bar.
    screen.getByTestId('activity-triggers').focus()
    await user.keyboard('{ArrowDown}')
    expect(screen.getByTestId('usage-meter')).toHaveFocus()
    await user.keyboard('{ArrowDown}')
    expect(screen.getByTestId('attention-bell')).toHaveFocus()
    await user.keyboard('{ArrowDown}')
    expect(screen.getByTestId('activity-settings')).toHaveFocus()
    await user.keyboard('{ArrowUp}{ArrowUp}{ArrowUp}{ArrowUp}{ArrowUp}{ArrowUp}')
    expect(screen.getByTestId('activity-overview')).toHaveFocus()
    expect(useStore.getState().viewMode).toBe('triggers')
    await user.keyboard('{Enter}')
    expect(useStore.getState().viewMode).toBe('overview')
  })

  it('opens the project page from the Chats panel', async () => {
    const user = userEvent.setup()
    act(() => {
      useStore.getState().registerProject('/tmp/project-shell')
      useStore.getState().setActiveProjectPath('/tmp/project-shell')
    })
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/workspace/api/projects/conversations')) {
        return threadListResponse(url, [])
      }
      if (url.includes('/workspace/api/projects')) {
        return jsonResponse([])
      }
      return jsonResponse({})
    })
    vi.stubGlobal('fetch', fetchMock)

    render(<App />)

    await openProjectPage(user, '/tmp/project-shell')
    expect(screen.getByTestId('project-page-title')).toHaveTextContent('project-shell')
    expect(screen.getByTestId('project-page-path')).toHaveTextContent('/tmp/project-shell')
    expect(screen.getByTestId('project-page-remove')).toBeEnabled()
  })

  it('adds a project from the Chats panel and opens a chat in it', async () => {
    const user = userEvent.setup()
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/browse')) {
          return new Response(JSON.stringify({
            current_path: '/tmp/project-shell',
            parent_path: '/tmp',
            entries: [],
          }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/register')) {
          return new Response(JSON.stringify({
            project_id: 'project-shell-1',
            project_path: '/tmp/project-shell',
            display_name: 'project-shell',
            is_favorite: false,
            active_conversation_id: null,
          }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return new Response(JSON.stringify({ branch: 'main' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return threadListResponse(url, [])
        }
        if (url.includes('/workspace/api/projects')) {
          return new Response(JSON.stringify([]), {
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

    render(<App />)
    expect(screen.queryByTestId('project-directory-picker-input')).not.toBeInTheDocument()

    await user.click(screen.getByTestId('add-project-button'))
    expect(await screen.findByTestId('project-browser-dialog')).toBeVisible()
    expect(screen.getByTestId('project-browser-current-path')).toHaveValue('/tmp/project-shell')
    await user.click(screen.getByTestId('project-browser-select-button'))

    // The new project joins the Chats panel, ready for a chat in it.
    await waitFor(() => {
      expect(useStore.getState().activeProjectPath).toBe('/tmp/project-shell')
    })
    expect(screen.getByTestId('chat-project')).toHaveTextContent('project-shell')
    expect(screen.getAllByTestId('chats-project-group').map((group) => group.dataset.projectPath)).toContain('/tmp/project-shell')
  })

  it('navigates the remote browser modal and surfaces browse failures', async () => {
    const user = userEvent.setup()
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = new URL(resolveRequestUrl(input), 'http://localhost')
        if (url.pathname === '/workspace/api/projects/browse') {
          const requestedPath = url.searchParams.get('path')
          if (requestedPath === null || requestedPath === '/home/spark') {
            return jsonResponse({
              current_path: '/home/spark',
              parent_path: '/home',
              roots: ['/projects', '/home/spark'],
              entries: [
                { name: 'broken', path: '/home/spark/broken', is_dir: true },
                { name: 'repo', path: '/home/spark/repo', is_dir: true },
              ],
            })
          }
          if (requestedPath === '/home/spark/broken') {
            return jsonResponse({ detail: 'Browse backend unavailable.' }, { status: 503 })
          }
          if (requestedPath === '/home/spark/repo') {
            return jsonResponse({
              current_path: '/home/spark/repo',
              parent_path: '/home/spark',
              roots: ['/projects', '/home/spark'],
              entries: [],
            })
          }
          if (requestedPath === '/projects') {
            return jsonResponse({
              current_path: '/projects',
              parent_path: '/',
              roots: ['/projects', '/home/spark'],
              entries: [{ name: 'mounted-app', path: '/projects/mounted-app', is_dir: true }],
            })
          }
          if (requestedPath === '/home') {
            return jsonResponse({
              current_path: '/home',
              parent_path: '/',
              roots: ['/projects', '/home/spark'],
              entries: [{ name: 'spark', path: '/home/spark', is_dir: true }],
            })
          }
          if (requestedPath === '/') {
            return jsonResponse({
              current_path: '/',
              parent_path: null,
              roots: ['/projects', '/home/spark'],
              entries: [{ name: 'home', path: '/home', is_dir: true }],
            })
          }
        }
        if (url.pathname === '/workspace/api/projects') {
          return jsonResponse([])
        }
        return jsonResponse({})
      }),
    )

    render(<App />)

    await user.click(screen.getByTestId('add-project-button'))
    expect(await screen.findByTestId('project-browser-dialog')).toBeVisible()
    expect(screen.getByTestId('project-browser-current-path')).toHaveValue('/home/spark')
    await user.click(screen.getByTestId('project-browser-root--projects'))
    await waitFor(() => {
      expect(screen.getByTestId('project-browser-current-path')).toHaveValue('/projects')
    })
    expect(screen.getByTestId('project-browser-entry-mounted-app')).toBeVisible()
    await user.click(screen.getByTestId('project-browser-root--home-spark'))
    await waitFor(() => {
      expect(screen.getByTestId('project-browser-current-path')).toHaveValue('/home/spark')
    })

    await user.click(screen.getByTestId('project-browser-entry-broken'))
    expect(await screen.findByTestId('project-browser-error')).toHaveTextContent('Browse backend unavailable.')

    await user.click(screen.getByTestId('project-browser-entry-repo'))
    await waitFor(() => {
      expect(screen.getByTestId('project-browser-current-path')).toHaveValue('/home/spark/repo')
    })

    await user.click(screen.getByTestId('project-browser-parent-button'))
    await waitFor(() => {
      expect(screen.getByTestId('project-browser-current-path')).toHaveValue('/home/spark')
    })

    await user.click(screen.getByRole('button', { name: 'Root' }))
    await waitFor(() => {
      expect(screen.getByTestId('project-browser-current-path')).toHaveValue('/')
    })

    await user.click(screen.getByTestId('project-browser-entry-home'))
    await waitFor(() => {
      expect(screen.getByTestId('project-browser-current-path')).toHaveValue('/home')
    })

    // A pasted path goes straight there; until it does, the dialog won't select the folder still shown.
    await user.clear(screen.getByTestId('project-browser-current-path'))
    await user.type(screen.getByTestId('project-browser-current-path'), '/home/spark/repo')
    expect(screen.getByTestId('project-browser-select-button')).toBeDisabled()
    await user.keyboard('{Enter}')
    await waitFor(() => {
      expect(screen.getByTestId('project-browser-current-path')).toHaveValue('/home/spark/repo')
      expect(screen.getByTestId('project-browser-select-button')).toBeEnabled()
    })
  })

  it('lists every project\'s chats and triggers whichever chat is open', async () => {
    const user = userEvent.setup()
    act(() => {
      useStore.getState().registerProject('/tmp/project-one')
      useStore.getState().registerProject('/tmp/project-two')
      useStore.getState().setActiveProjectPath('/tmp/project-one')
      useStore.getState().setViewMode('home')
    })
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'

      if (url.includes('/workspace/api/projects/metadata')) {
        return jsonResponse({ branch: 'main', commit: 'abcdef0' })
      }
      if (url.includes('/workspace/api/projects/state')) {
        const payload = init?.body ? JSON.parse(String(init.body)) as { project_path?: string } : {}
        return jsonResponse(buildProjectRecord(payload.project_path ?? '/tmp/project-one'))
      }
      if (url.includes('/workspace/api/projects/conversations')) {
        const projectPath = new URL(url, 'http://localhost').searchParams.get('project_path')
        if (projectPath === '/tmp/project-one') {
          return threadListResponse(url, [
            buildConversationSummary({
              conversationId: 'conversation-project-one',
              projectPath: '/tmp/project-one',
              title: 'Thread one',
            }),
          ])
        }
        if (projectPath === '/tmp/project-two') {
          return threadListResponse(url, [
            buildConversationSummary({
              conversationId: 'conversation-project-two',
              projectPath: '/tmp/project-two',
              title: 'Thread two',
            }),
          ])
        }
        return threadListResponse(url, [])
      }
      if (url.includes('/workspace/api/conversations/') && method === 'GET') {
        return jsonResponse({ detail: 'Unknown conversation' }, { status: 404 })
      }
      if (url.endsWith('/workspace/api/triggers') && method === 'GET') {
        return jsonResponse([
          buildTriggerRecord({ id: 'trigger-one', name: 'Trigger one', projectPath: '/tmp/project-one' }),
          buildTriggerRecord({ id: 'trigger-gone', name: 'Trigger gone', projectPath: '/tmp/unregistered' }),
        ])
      }
      if (url.includes('/workspace/api/projects')) {
        return jsonResponse([])
      }
      return jsonResponse({})
    })
    vi.stubGlobal('fetch', fetchMock)

    render(<App />)

    await waitFor(() => {
      expect(screen.getByText('Thread one')).toBeVisible()
    })
    // Other projects' chats sit in their own collapsed groups.
    const projectTwo = screen.getAllByTestId('chats-project-group').find((group) => group.dataset.projectPath === '/tmp/project-two')!
    await user.click(within(projectTwo).getByTestId('chats-project-toggle'))
    await user.click(await within(projectTwo).findByRole('button', { name: 'Thread two' }))

    await waitFor(() => {
      expect(useStore.getState().activeProjectPath).toBe('/tmp/project-two')
    })
    expect(screen.getByTestId('chat-project')).toHaveTextContent('project-two')
    expect(screen.getByText('Thread one')).toBeVisible()

    await user.click(screen.getByTestId('activity-triggers'))
    expect(await screen.findByTestId('trigger-row-trigger-one')).toHaveTextContent('project-one')
    expect(screen.getByTestId('trigger-row-trigger-gone')).toHaveAttribute('data-unregistered-target', 'true')

  })

  it('preserves the Home thread session across tab switches', async () => {
    const user = userEvent.setup()
    act(() => {
      useStore.getState().registerProject('/tmp/project-home')
      useStore.getState().setActiveProjectPath('/tmp/project-home')
      useStore.getState().setViewMode('home')
    })
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return jsonResponse({ branch: 'main', commit: 'abcdef0' })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return threadListResponse(url, [
            buildConversationSummary({
              conversationId: 'conversation-home-one',
              projectPath: '/tmp/project-home',
              title: 'Thread home',
            }),
          ])
        }
        if (url.includes('/workspace/api/conversations/conversation-home-one') && !url.includes('/events')) {
          return jsonResponse(conversationPage(buildConversationSnapshot({
            conversationId: 'conversation-home-one',
            projectPath: '/tmp/project-home',
            title: 'Thread home',
            turns: [
              {
                id: 'turn-user-1',
                role: 'user',
                status: 'complete',
                content: 'Initial request',
                timestamp: '2026-03-25T12:00:00Z',
              },
              {
                id: 'turn-assistant-1',
                role: 'assistant',
                status: 'complete',
                content: 'Existing assistant reply',
                timestamp: '2026-03-25T12:01:00Z',
              },
            ],
          })))
        }
        if (url.includes('/workspace/api/projects')) {
          return jsonResponse([
            {
              ...buildProjectRecord('/tmp/project-home'),
              active_conversation_id: 'conversation-home-one',
            },
          ])
        }
        return jsonResponse({})
      }),
    )

    render(<App />)

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Thread home' })).toBeVisible()
      expect(screen.getByText('Existing assistant reply')).toBeVisible()
    })

    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Need follow-up')

    await user.click(screen.getByTestId('activity-settings'))
    await user.click(screen.getByTestId('activity-chats'))

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Thread home' })).toBeVisible()
    })
    expect(screen.getByTestId('project-ai-conversation-input')).toHaveValue('Need follow-up')
    expect(screen.queryByTestId('project-thread-list-loading')).not.toBeInTheDocument()
  })

  it('preserves Home layout, expansion, and scroll session state across tab switches', async () => {
    const user = userEvent.setup()
    setViewportWidth(1366)

    act(() => {
      useStore.getState().registerProject('/tmp/project-home-restore')
      useStore.getState().setActiveProjectPath('/tmp/project-home-restore')
      useStore.getState().setViewMode('home')
    })

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return jsonResponse({ branch: 'main', commit: 'abcdef0' })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return threadListResponse(url, [
            buildConversationSummary({
              conversationId: 'conversation-home-restore',
              projectPath: '/tmp/project-home-restore',
              title: 'Thread restore',
            }),
          ])
        }
        if (url.includes('/workspace/api/conversations/conversation-home-restore') && !url.includes('/events')) {
          return jsonResponse(conversationPage(buildConversationSnapshot({
            conversationId: 'conversation-home-restore',
            projectPath: '/tmp/project-home-restore',
            title: 'Thread restore',
            turns: [
              {
                id: 'turn-user-1',
                role: 'user',
                status: 'complete',
                content: 'Run ls and summarize it.',
                timestamp: '2026-03-25T12:00:00Z',
              },
              {
                id: 'turn-assistant-1',
                role: 'assistant',
                status: 'complete',
                content: 'Summary after tools.',
                timestamp: '2026-03-25T12:01:00Z',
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
                timestamp: '2026-03-25T12:00:30Z',
                updated_at: '2026-03-25T12:00:30Z',
                completed_at: '2026-03-25T12:00:30Z',
                content: '',
                artifact_id: null,
                error: null,
                tool_call: {
                  id: 'tool-ls',
                  kind: 'command_execution',
                  status: 'completed',
                  title: 'Run command',
                  command: '/bin/zsh -lc ls',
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
                timestamp: '2026-03-25T12:01:00Z',
                updated_at: '2026-03-25T12:01:00Z',
                completed_at: '2026-03-25T12:01:00Z',
                content: 'Summary after tools.',
                artifact_id: null,
                error: null,
                tool_call: null,
                source: null,
              },
            ],
          })))
        }
        if (url.includes('/workspace/api/projects')) {
          return jsonResponse([
            {
              ...buildProjectRecord('/tmp/project-home-restore'),
              active_conversation_id: 'conversation-home-restore',
            },
          ])
        }
        return jsonResponse({})
      }),
    )

    render(<App />)

    await waitFor(() => {
      expect(screen.getByTestId('project-tool-call-toggle-tool-ls')).toBeVisible()
    })

    await user.click(screen.getByTestId('project-tool-call-toggle-tool-ls'))
    expect(within(screen.getByTestId('project-ai-conversation-history')).getByText(/AGENTS\.md/)).toBeVisible()

    const conversationBody = screen.getByTestId('project-ai-conversation-body') as HTMLDivElement
    let scrollTop = 120
    Object.defineProperty(conversationBody, 'clientHeight', {
      configurable: true,
      get: () => 200,
    })
    Object.defineProperty(conversationBody, 'scrollHeight', {
      configurable: true,
      get: () => 640,
    })
    Object.defineProperty(conversationBody, 'scrollTop', {
      configurable: true,
      get: () => scrollTop,
      set: (value: number) => {
        scrollTop = value
      },
    })

    act(() => {
      fireEvent.scroll(conversationBody)
    })

    await waitFor(() => {
      expect(screen.getByTestId('project-ai-conversation-jump-to-bottom')).toBeVisible()
    })

    expect(useStore.getState().homeConversationSessionsById['conversation-home-restore']?.expandedToolCalls).toMatchObject({
      'tool-ls': true,
    })
    expect(useStore.getState().homeConversationSessionsById['conversation-home-restore']?.scrollTop).toBe(120)

    await user.click(screen.getByTestId('activity-settings'))
    await user.click(screen.getByTestId('activity-chats'))

    await waitFor(() => {
      expect(within(screen.getByTestId('project-ai-conversation-history')).getByText(/AGENTS\.md/)).toBeVisible()
    })
    expect(screen.getByTestId('project-ai-conversation-jump-to-bottom')).toBeVisible()
    expect(scrollTop).toBe(120)
  })

  it('pauses the hidden chat while another view is shown and resyncs it when visible again', async () => {
    const user = userEvent.setup()
    act(() => {
      useStore.getState().registerProject('/tmp/project-home-live')
      useStore.getState().setActiveProjectPath('/tmp/project-home-live')
      useStore.getState().setViewMode('home')
    })
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return jsonResponse({ branch: 'main', commit: 'abcdef0' })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return threadListResponse(url, [
            buildConversationSummary({
              conversationId: 'conversation-home-live',
              projectPath: '/tmp/project-home-live',
              title: 'Thread live',
            }),
          ])
        }
        if (url.includes('/workspace/api/conversations/conversation-home-live') && !url.includes('/events')) {
          return jsonResponse(conversationPage(buildConversationSnapshot({
            conversationId: 'conversation-home-live',
            projectPath: '/tmp/project-home-live',
            title: 'Thread live',
            turns: [
              {
                id: 'turn-user-1',
                role: 'user',
                status: 'complete',
                content: 'Initial request',
                timestamp: '2026-03-25T12:00:00Z',
              },
              {
                id: 'turn-assistant-1',
                role: 'assistant',
                status: 'streaming',
                content: 'Thinking...',
                timestamp: '2026-03-25T12:01:00Z',
              },
            ],
          })))
        }
        if (url.includes('/workspace/api/projects')) {
          return jsonResponse([
            {
              ...buildProjectRecord('/tmp/project-home-live'),
              active_conversation_id: 'conversation-home-live',
            },
          ])
        }
        return jsonResponse({})
      }),
    )

    render(<App />)

    await waitFor(() => {
      expect(
        within(screen.getByTestId('project-ai-conversation-history')).getByText('Thinking'),
      ).toBeVisible()
    })

    const conversationEventSource = findLatestEventSource('/workspace/api/live/events')
    expect(conversationEventSource).not.toBeNull()
    expect(conversationEventSource?.url).toContain('conversation_id=conversation-home-live')
    expect(conversationEventSource?.url).toContain('conversation_project_path=%2Ftmp%2Fproject-home-live')

    // One live stream covers every view, so leaving Chats keeps it open; the
    // hidden chat ignores updates and resyncs when shown again.
    await user.click(screen.getByTestId('activity-settings'))
    expect(conversationEventSource?.readyState).toBe(MockEventSource.OPEN)

    act(() => {
      conversationEventSource?.emitMessage({
        type: 'conversation.window',
        project_path: '/tmp/project-home-live',
        resource: { kind: 'conversation', id: 'conversation-home-live' },
        payload: conversationPage(buildConversationSnapshot({
            conversationId: 'conversation-home-live',
            projectPath: '/tmp/project-home-live',
            title: 'Thread live',
            turns: [
              {
                id: 'turn-user-1',
                role: 'user',
                status: 'complete',
                content: 'Initial request',
                timestamp: '2026-03-25T12:00:00Z',
              },
              {
                id: 'turn-assistant-1',
                role: 'assistant',
                status: 'complete',
                content: 'Finished while hidden',
                timestamp: '2026-03-25T12:01:30Z',
              },
            ],
          })),
      })
    })

    await user.click(screen.getByTestId('activity-chats'))

    await waitFor(() => {
      expect(
        within(screen.getByTestId('project-ai-conversation-history')).getByText('Thinking'),
      ).toBeVisible()
    })
    expect(screen.queryByText('Finished while hidden')).not.toBeInTheDocument()
    const liveConversationSources = MockEventSource.instances.filter((eventSource) => (
      eventSource.url.includes('/workspace/api/live/events')
        && eventSource.url.includes('conversation_id=conversation-home-live')
    ))
    expect(liveConversationSources.at(-1)?.readyState).toBe(MockEventSource.OPEN)
    expect(screen.queryByTestId('project-thread-list-loading')).not.toBeInTheDocument()
  })

  it('keeps only the open chat\'s conversation stream connected as chats in different projects are opened', async () => {
    const user = userEvent.setup()
    act(() => {
      useStore.getState().registerProject('/tmp/project-home-one')
      useStore.getState().registerProject('/tmp/project-home-two')
      useStore.getState().setActiveProjectPath('/tmp/project-home-one')
      useStore.getState().setViewMode('home')
    })
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return jsonResponse({ branch: 'main', commit: 'abcdef0' })
        }
        if (url.includes('/workspace/api/projects/conversations?project_path=%2Ftmp%2Fproject-home-one')) {
          return threadListResponse(url, [
            buildConversationSummary({
              conversationId: 'conversation-home-one',
              projectPath: '/tmp/project-home-one',
              title: 'Thread one',
            }),
          ])
        }
        if (url.includes('/workspace/api/projects/conversations?project_path=%2Ftmp%2Fproject-home-two')) {
          return threadListResponse(url, [
            buildConversationSummary({
              conversationId: 'conversation-home-two',
              projectPath: '/tmp/project-home-two',
              title: 'Thread two',
            }),
          ])
        }
        if (url.includes('/workspace/api/conversations/conversation-home-one') && !url.includes('/events')) {
          return jsonResponse(conversationPage(buildConversationSnapshot({
            conversationId: 'conversation-home-one',
            projectPath: '/tmp/project-home-one',
            title: 'Thread one',
            turns: [
              {
                id: 'turn-user-one',
                role: 'user',
                status: 'complete',
                content: 'Project one request',
                timestamp: '2026-03-25T12:00:00Z',
              },
              {
                id: 'turn-assistant-one',
                role: 'assistant',
                status: 'streaming',
                content: 'Thinking...',
                timestamp: '2026-03-25T12:01:00Z',
              },
            ],
          })))
        }
        if (url.includes('/workspace/api/conversations/conversation-home-two') && !url.includes('/events')) {
          return jsonResponse(conversationPage(buildConversationSnapshot({
            conversationId: 'conversation-home-two',
            projectPath: '/tmp/project-home-two',
            title: 'Thread two',
            turns: [
              {
                id: 'turn-user-two',
                role: 'user',
                status: 'complete',
                content: 'Project two request',
                timestamp: '2026-03-25T12:02:00Z',
              },
              {
                id: 'turn-assistant-two',
                role: 'assistant',
                status: 'complete',
                content: 'Project two ready',
                timestamp: '2026-03-25T12:03:00Z',
              },
            ],
          })))
        }
        if (url.includes('/workspace/api/projects')) {
          return jsonResponse([
            {
              ...buildProjectRecord('/tmp/project-home-one'),
              active_conversation_id: 'conversation-home-one',
            },
            {
              ...buildProjectRecord('/tmp/project-home-two'),
              active_conversation_id: 'conversation-home-two',
            },
          ])
        }
        return jsonResponse({})
      }),
    )

    render(<App />)

    await waitFor(() => {
      expect(
        within(screen.getByTestId('project-ai-conversation-history')).getByText('Thinking'),
      ).toBeVisible()
    })

    const projectOneEventSource = findLatestEventSource('/workspace/api/live/events')
    expect(projectOneEventSource).not.toBeNull()
    expect(projectOneEventSource?.url).toContain('conversation_id=conversation-home-one')

    await openChat(user, '/tmp/project-home-two', 'Thread two')

    await waitFor(() => {
      expect(useStore.getState().activeProjectPath).toBe('/tmp/project-home-two')
    })
    await waitFor(() => {
      expect(
        within(screen.getByTestId('project-ai-conversation-history')).getByText('Project two ready'),
      ).toBeVisible()
    })
    // Opening another project's chat moves the one live stream to that chat.
    expect(projectOneEventSource?.readyState).toBe(MockEventSource.CLOSED)
    const projectTwoEventSource = findLatestEventSource('/workspace/api/live/events')
    expect(projectTwoEventSource).not.toBeNull()
    expect(projectTwoEventSource?.url).toContain('conversation_id=conversation-home-two')
    expect(projectTwoEventSource?.readyState).toBe(MockEventSource.OPEN)

    act(() => {
      projectOneEventSource?.emitMessage({
        type: 'conversation.window',
        project_path: '/tmp/project-home-one',
        resource: { kind: 'conversation', id: 'conversation-home-one' },
        payload: conversationPage(buildConversationSnapshot({
            conversationId: 'conversation-home-one',
            projectPath: '/tmp/project-home-one',
            title: 'Thread one',
            turns: [
              {
                id: 'turn-user-one',
                role: 'user',
                status: 'complete',
                content: 'Project one request',
                timestamp: '2026-03-25T12:00:00Z',
              },
              {
                id: 'turn-assistant-one',
                role: 'assistant',
                status: 'complete',
                content: 'Finished while hidden on other project',
                timestamp: '2026-03-25T12:04:00Z',
              },
            ],
          })),
      })
    })

    await openChat(user, '/tmp/project-home-one', 'Thread one')

    await waitFor(() => {
      expect(useStore.getState().activeProjectPath).toBe('/tmp/project-home-one')
    })
    await waitFor(() => {
      expect(
        within(screen.getByTestId('project-ai-conversation-history')).getByText('Thinking'),
      ).toBeVisible()
    })
    expect(screen.queryByText('Finished while hidden on other project')).not.toBeInTheDocument()
    expect(screen.queryByTestId('project-thread-list-loading')).not.toBeInTheDocument()
  })

  it('removes a project from its project page after confirmation', async () => {
    const user = userEvent.setup()
    act(() => {
      useStore.getState().registerProject('/tmp/project-remove')
      useStore.getState().setActiveProjectPath('/tmp/project-remove')
    })
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects?project_path=') && init?.method === 'DELETE') {
          return new Response(JSON.stringify({
            status: 'deleted',
            project_id: 'project-remove',
            project_path: '/tmp/project-remove',
            display_name: 'project-remove',
          }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return threadListResponse(url, [])
        }
        if (url.includes('/workspace/api/projects')) {
          return new Response(JSON.stringify([]), {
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

    render(<App />)

    await openProjectPage(user, '/tmp/project-remove')
    await user.click(await screen.findByTestId('project-page-remove'))
    expect(screen.getByRole('alertdialog')).toHaveTextContent('board topics and replies')
    await user.click(screen.getByTestId('shared-dialog-confirm'))

    await waitFor(() => {
      expect(useStore.getState().projectRegistry['/tmp/project-remove']).toBeUndefined()
    })
    expect(useStore.getState().activeProjectPath).toBeNull()
    expect(useStore.getState().projectPagePath).toBeNull()
  })

  it('never offers to remove Home from its project page', async () => {
    const user = userEvent.setup()
    act(() => {
      useStore.getState().hydrateProjectRegistry([
        { directoryPath: '/home/me', displayName: 'Home', isDefault: true, isFavorite: false, lastAccessedAt: null },
      ])
    })

    render(<App />)

    await openProjectPage(user, '/home/me')
    expect(await screen.findByTestId('project-page-title')).toHaveTextContent('Home')
    expect(screen.getByTestId('project-page-remove')).toBeDisabled()
    expect(screen.getByTestId('project-page-remove-refused')).toHaveTextContent("Home is Spark's default project and can't be removed.")
  })

  it('preserves trigger selection and unsaved drafts across tab switches', async () => {
    const user = userEvent.setup()
    act(() => {
      useStore.getState().registerProject('/tmp/project-trigger')
      useStore.getState().setActiveProjectPath('/tmp/project-trigger')
    })
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.endsWith('/workspace/api/triggers')) {
          return jsonResponse([
            buildTriggerRecord({
              id: 'trigger-protected',
              name: 'Protected route',
              projectPath: '/tmp/project-trigger',
              protectedTrigger: true,
            }),
            buildTriggerRecord({
              id: 'trigger-custom',
              name: 'Custom route',
              projectPath: '/tmp/project-trigger',
            }),
          ])
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return threadListResponse(url, [])
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return jsonResponse({ branch: 'main', commit: 'abcdef0' })
        }
        if (url.includes('/workspace/api/projects')) {
          return jsonResponse([buildProjectRecord('/tmp/project-trigger')])
        }
        return jsonResponse({})
      }),
    )

    render(<App />)

    await user.click(screen.getByTestId('activity-triggers'))
    await waitFor(() => {
      expect(screen.getByTestId('trigger-row-trigger-custom')).toBeVisible()
    })

    await user.click(screen.getByTestId('trigger-row-trigger-custom'))
    await user.clear(screen.getByLabelText('Name'))
    await user.type(screen.getByLabelText('Name'), 'Custom route edited')
    await user.click(screen.getByTestId('trigger-new-button'))
    await user.type(screen.getByLabelText('Name'), ' Draft create')

    await user.click(screen.getByTestId('activity-chats'))
    await user.click(screen.getByTestId('activity-triggers'))

    expect(screen.getByLabelText('Name')).toHaveValue(' Draft create')
    await user.click(screen.getByRole('button', { name: 'Close new trigger' }))
    expect(screen.getByLabelText('Name')).toHaveValue('Custom route edited')
  })

  it('preserves trigger selection and drafts when the chat project changes', async () => {
    const user = userEvent.setup()
    act(() => {
      useStore.getState().registerProject('/tmp/project-trigger-one')
      useStore.getState().registerProject('/tmp/project-trigger-two')
      useStore.getState().setActiveProjectPath('/tmp/project-trigger-one')
      useStore.getState().setViewMode('triggers')
    })
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.endsWith('/workspace/api/triggers')) {
          return jsonResponse([
            buildTriggerRecord({
              id: 'trigger-shared',
              name: 'Shared route',
              projectPath: '/tmp/project-trigger-one',
            }),
          ])
        }
        if (url.includes('/workspace/api/projects/metadata')) {
          return jsonResponse({ branch: 'main', commit: 'abcdef0' })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return threadListResponse(url, [])
        }
        if (url.includes('/workspace/api/projects')) {
          return jsonResponse([
            buildProjectRecord('/tmp/project-trigger-one'),
            buildProjectRecord('/tmp/project-trigger-two'),
          ])
        }
        return jsonResponse({})
      }),
    )

    render(<App />)

    await user.click(await screen.findByTestId('trigger-row-trigger-shared'))
    await user.clear(screen.getByLabelText('Name'))
    await user.type(screen.getByLabelText('Name'), 'Shared route edited')
    await user.click(screen.getByTestId('trigger-new-button'))
    await user.type(screen.getByLabelText('Name'), ' Draft create')

    act(() => {
      useStore.getState().setActiveProjectPath('/tmp/project-trigger-two')
    })

    // Opening a chat in another project does not touch trigger drafts.
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    expect(screen.getByLabelText('Name')).toHaveValue(' Draft create')
    await user.click(screen.getByRole('button', { name: 'Close new trigger' }))
    expect(screen.getByLabelText('Name')).toHaveValue('Shared route edited')
  })

  it('renders loading states before authoritative empty states for Home and Triggers', async () => {
    const user = userEvent.setup()
    const homeThreadsDeferred = createDeferred<Response>()
    const triggersDeferred = createDeferred<Response>()

    act(() => {
      useStore.getState().registerProject('/tmp/project-loading')
      useStore.getState().setActiveProjectPath('/tmp/project-loading')
      useStore.getState().setViewMode('home')
    })

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = resolveRequestUrl(input)
        if (url.includes('/workspace/api/projects/metadata')) {
          return jsonResponse({ branch: 'main', commit: 'abcdef0' })
        }
        if (url.includes('/workspace/api/projects/conversations')) {
          return homeThreadsDeferred.promise
        }
        if (url.includes('/workspace/api/projects')) {
          return jsonResponse([
            {
              ...buildProjectRecord('/tmp/project-loading'),
              active_conversation_id: null,
            },
          ])
        }
        if (url.endsWith('/workspace/api/triggers')) {
          return triggersDeferred.promise
        }
        return jsonResponse({})
      }),
    )

    render(<App />)

    expect(await screen.findByTestId('project-thread-list-loading')).toBeVisible()
    homeThreadsDeferred.resolve(threadListResponse('/workspace/api/projects/conversations?project_path=%2Ftmp%2Fproject-loading', []))
    await waitFor(() => {
      expect(screen.getByText('No chats yet.')).toBeVisible()
    })

    await user.click(screen.getByTestId('activity-triggers'))
    expect(await screen.findByTestId('triggers-custom-list-loading')).toBeVisible()
    triggersDeferred.resolve(jsonResponse([]))
    // A desktop says there are none once, beside the list.
    await waitFor(() => {
      expect(screen.getByText('No triggers yet')).toBeVisible()
    })
    expect(screen.queryByTestId('triggers-custom-list-loading')).not.toBeInTheDocument()
    // With no protected triggers there is no System section, and so no Custom heading either.
    expect(screen.queryByRole('heading', { name: 'System' })).not.toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Custom' })).not.toBeInTheDocument()
  })
})
