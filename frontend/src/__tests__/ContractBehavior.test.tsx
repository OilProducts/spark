import { DialogProvider } from '@/components/app/dialog-controller'
import { ProjectsPanel } from '@/features/projects/ProjectsPanel'
import { ApiHttpError, ApiSchemaError } from '@/lib/api/shared'
import { fetchConversationPageValidated, parseConversationPageResponse } from '@/lib/api/conversationsApi'
import { fetchProjectBrowseValidated, parseProjectBrowseResponse } from '@/lib/api/projectsApi'
import { conversationPage } from '@/test/conversationWire'
import { useStore } from '@/store'
import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'

const jsonResponse = (payload: unknown, init?: ResponseInit) =>
  new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
    ...init,
  })

const conversationSnapshot = <T extends Record<string, unknown>>(payload: T) => conversationPage({
  revision: 1,
  ...payload,
})

const requestUrl = (input: RequestInfo | URL): string => {
  if (typeof input === 'string') {
    return input
  }
  if (input instanceof URL) {
    return input.toString()
  }
  return input.url
}

describe('Frontend contract behavior', () => {
  afterEach(() => {
    useStore.setState(useStore.getInitialState(), true)
    cleanup()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('[CID:12.1.02] provides typed endpoint adapters with runtime schema validation for required JSON responses', () => {
    expect(parseConversationPageResponse(conversationSnapshot({
      conversation_id: 'conversation-1',
      project_path: '/tmp/project',
      turns: [
        {
          id: 'turn-1',
          role: 'assistant',
          content: 'hello',
          timestamp: '2026-03-06T15:00:00Z',
          kind: 'message',
        },
      ],
    })).conversation_id).toBe('conversation-1')
    expect(() => parseConversationPageResponse({ conversation_id: 'conversation-1' })).toThrow(ApiSchemaError)
    expect(parseProjectBrowseResponse({
      current_path: '/tmp/project',
      parent_path: '/tmp',
      roots: ['/tmp/project'],
      entries: [{ name: 'child', path: '/tmp/project/child', is_dir: true }],
    })).toEqual({
      current_path: '/tmp/project',
      parent_path: '/tmp',
      roots: ['/tmp/project'],
      entries: [{ name: 'child', path: '/tmp/project/child', is_dir: true }],
    })
    expect(() => parseProjectBrowseResponse({ current_path: '/tmp/project', parent_path: '/tmp' })).toThrow(ApiSchemaError)
  })

  it('[CID:12.1.03] exercises surviving endpoint adapters with happy paths and common error cases', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = requestUrl(input)
        const method = init?.method ?? 'GET'
        if (url === '/workspace/api/projects/browse' && method === 'GET') {
          return jsonResponse({
            current_path: '/tmp/project one',
            parent_path: '/tmp',
            entries: [{ name: 'child', path: '/tmp/project one/child', is_dir: true }],
          })
        }
        if (url === '/workspace/api/conversations/conversation%201?project_path=%2Ftmp%2Fproject%20one&limit=50') {
          return jsonResponse(conversationSnapshot({
            conversation_id: 'conversation 1',
            project_path: '/tmp/project one',
            turns: [],
            segments: [],
            flow_run_requests: [],
            flow_launches: [],
          }))
        }
        return jsonResponse({})
      }),
    )

    await expect(fetchProjectBrowseValidated()).resolves.toEqual({
      current_path: '/tmp/project one',
      parent_path: '/tmp',
      roots: [],
      entries: [{ name: 'child', path: '/tmp/project one/child', is_dir: true }],
    })
    await expect(fetchConversationPageValidated('conversation 1', '/tmp/project one')).resolves.toMatchObject({
      conversation_id: 'conversation 1',
      turn_ids: [],
      older_cursor: null,
      rows: [expect.objectContaining({ kind: 'conversation', id: 'conversation 1' })],
    })

    vi.stubGlobal(
      'fetch',
      vi.fn(async () => jsonResponse({ detail: 'Invalid directory.' }, { status: 422 })),
    )
    await expect(fetchProjectBrowseValidated()).rejects.toMatchObject<ApiHttpError>({
      endpoint: '/workspace/api/projects/browse',
      status: 422,
      detail: 'Invalid directory.',
    })


    vi.stubGlobal(
      'fetch',
      vi.fn(async () => jsonResponse({ invalid: [] })),
    )
    await expect(fetchProjectBrowseValidated()).rejects.toBeInstanceOf(ApiSchemaError)
  })

  it('[CID:12.3.03] retrieves project conversation state by project identity', async () => {
    vi.resetModules()
    const { useStore: restoredStore } = await import('@/store')
    restoredStore.setState((state) => ({
      projectSessionsByPath: {
        ...state.projectSessionsByPath,
        '/tmp/project-a': {
          ...state.projectSessionsByPath['/tmp/project-a'],
          conversationId: 'conversation-a',






        },
        '/tmp/project-b': {
          ...state.projectSessionsByPath['/tmp/project-b'],
          conversationId: 'conversation-b',






        },
      },
    }))
    const projectAState = restoredStore.getState().projectSessionsByPath['/tmp/project-a']
    expect(projectAState).toMatchObject({
      conversationId: 'conversation-a',
    })

    const projectBState = restoredStore.getState().projectSessionsByPath['/tmp/project-b']
    expect(projectBState).toMatchObject({
      conversationId: 'conversation-b',
    })

    expect(restoredStore.getState().projectSessionsByPath['/tmp/project-missing']).toBeUndefined()
  })

  it('[CID:14.0.02] enforces unique project directories while allowing missing Git metadata', async () => {
    const browsedDirectories = [
      '/tmp/project-contract-behavior',
      '/tmp/non-git-project',
      '/tmp/detached-git-project',
      '/tmp/git-project',
    ]
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = requestUrl(input)
      if (url.endsWith('/workspace/api/projects')) {
        return jsonResponse([
          {
            project_id: 'project-contract-behavior-1234',
            project_path: '/tmp/project-contract-behavior',
            display_name: 'project-contract-behavior',
            is_favorite: false,
            active_conversation_id: null,
          },
        ])
      }
      if (url.endsWith('/workspace/api/projects/browse')) {
        const nextDirectory = browsedDirectories.shift() ?? '/tmp/fallback-project'
        return jsonResponse({
          current_path: nextDirectory,
          parent_path: '/tmp',
          entries: [],
        })
      }
      if (url.includes('/workspace/api/projects/register')) {
        const payload = init?.body ? JSON.parse(String(init.body)) as { project_path?: string } : {}
        const projectPath = payload.project_path ?? '/tmp/registered-project'
        return jsonResponse({
          project_id: `project-${Math.random().toString(36).slice(2, 8)}`,
          project_path: projectPath,
          display_name: projectPath.split('/').filter(Boolean).at(-1) ?? 'registered-project',
          is_favorite: false,
          active_conversation_id: null,
        })
      }
      if (url.includes('/workspace/api/projects/metadata')) {
        const directory = new URL(url, 'http://localhost').searchParams.get('directory') ?? ''
        if (directory.includes('non-git')) {
          return jsonResponse({ name: 'non-git-project', directory, branch: null, commit: null })
        }
        if (directory.includes('detached')) {
          return jsonResponse({ name: 'detached-git-project', directory, branch: null, commit: 'abc123def456' })
        }
        return jsonResponse({
          name: directory.split('/').filter(Boolean).at(-1) ?? 'project',
          directory,
          branch: 'main',
          commit: 'abc123def456',
        })
      }
      return jsonResponse({})
    })
    vi.stubGlobal('fetch', fetchMock)
    const user = userEvent.setup()

    act(() => {
      useStore.setState((state) => ({
        ...state,
        viewMode: 'home',
      }))
    })

    render(<DialogProvider><ProjectsPanel /></DialogProvider>)
    const newButton = screen.getByTestId('add-project-button')
    await user.click(newButton)
    await user.click(await screen.findByTestId('project-browser-select-button'))

    expect(screen.getByTestId('project-browser-error')).toHaveTextContent(
      'Project already registered: /tmp/project-contract-behavior',
    )
    await user.click(within(screen.getByTestId('project-browser-dialog')).getByRole('button', { name: 'Close' }))

    await user.click(newButton)
    await user.click(await screen.findByTestId('project-browser-select-button'))

    await waitFor(() => {
      expect(useStore.getState().projectRegistry['/tmp/non-git-project']).toBeDefined()
    })
    expect(screen.queryByTestId('project-browser-dialog')).not.toBeInTheDocument()

    await user.click(newButton)
    await user.click(await screen.findByTestId('project-browser-select-button'))

    await waitFor(() => {
      expect(useStore.getState().projectRegistry['/tmp/detached-git-project']).toBeDefined()
    })
    expect(screen.queryByTestId('project-browser-dialog')).not.toBeInTheDocument()

    await user.click(newButton)
    await user.click(await screen.findByTestId('project-browser-select-button'))

    await waitFor(() => {
      expect(useStore.getState().projectRegistry['/tmp/git-project']).toBeDefined()
    })

    act(() => {
      useStore.setState((state) => ({
        ...state,
        projectRegistry: {
          ...state.projectRegistry,
          '/tmp/non-git-existing': {
            directoryPath: '/tmp/non-git-existing',
            isFavorite: false,
            lastAccessedAt: null,
          },
        },
      }))
    })

    await user.click(await screen.findByRole('button', { name: 'Project settings for non-git-existing' }))
    expect(useStore.getState().projectPagePath).toBe('/tmp/non-git-existing')
    expect(screen.queryByTestId('project-browser-error')).not.toBeInTheDocument()
  })

  it('[CID:11.5.01] ignores browser-persisted project state that now belongs to Spark storage', async () => {
    vi.resetModules()
    const storage = new Map<string, string>()
    const localStorageMock = {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => {
        storage.set(key, value)
      },
      removeItem: (key: string) => {
        storage.delete(key)
      },
      clear: () => {
        storage.clear()
      },
    }
    vi.stubGlobal('localStorage', localStorageMock)
    Object.defineProperty(window, 'localStorage', {
      configurable: true,
      value: localStorageMock,
    })

    localStorageMock.setItem('spark.project_registry_state', JSON.stringify({
      '/tmp/persisted-project': {
        directoryPath: '/tmp/persisted-project',
        isFavorite: true,
        lastAccessedAt: '2026-03-04T00:00:00.000Z',
      },
    }))
    localStorageMock.setItem('spark.project_conversation_state', JSON.stringify({
      '/tmp/persisted-project': {
        conversationId: 'conversation-persisted-project',
      },
    }))
    localStorageMock.setItem('spark.ui_route_state', JSON.stringify({
      viewMode: 'home',
      activeProjectPath: '/tmp/persisted-project',
    }))

    const { useStore: restoredStore } = await import('@/store')
    const restoredState = restoredStore.getState()

    expect(restoredState.projectRegistry).toEqual({})
    expect(restoredState.projectSessionsByPath['/tmp/persisted-project']?.conversationId).toBeNull()
    expect(restoredState.activeProjectPath).toBe('/tmp/persisted-project')
  })

  it('[CID:11.5.02] hydrates backend-owned project registry and active conversation linkage into in-memory UI state', async () => {
    vi.resetModules()
    const { useStore: restoredStore } = await import('@/store')

    restoredStore.getState().hydrateProjectRegistry([
      {
        directoryPath: '/tmp/persisted-project',
        isFavorite: true,
        lastAccessedAt: '2026-03-04T00:00:00.000Z',
        activeConversationId: 'conversation-persisted-project',
      },
    ])

    expect(restoredStore.getState().projectRegistry['/tmp/persisted-project']).toEqual({
      directoryPath: '/tmp/persisted-project',
      isFavorite: true,
      lastAccessedAt: '2026-03-04T00:00:00.000Z',
    })
    expect(restoredStore.getState().projectSessionsByPath['/tmp/persisted-project']?.conversationId).toBe(
      'conversation-persisted-project',
    )
  })

})
