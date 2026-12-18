import { useStore } from '@/store'
import { applyConversationPageToCache, type ProjectConversationCacheState } from '@/features/projects/model/projectsHomeState'
import { parseConversationPageResponse } from '@/lib/api/workspaceApi'
import { conversationPage } from '@/test/conversationWire'
import { beforeEach, describe, expect, it } from 'vitest'

const applyConversationWindow = (
  cache: ProjectConversationCacheState,
  conversationId: string,
  projectPath: string,
) => applyConversationPageToCache(
  cache,
  parseConversationPageResponse(conversationPage(buildConversationSnapshot(conversationId, projectPath))),
  'window',
)

const buildConversationSnapshot = (
  conversationId: string,
  projectPath: string,
) => ({
  revision: 1,
  conversation_id: conversationId,
  conversation_handle: '',
  project_path: projectPath,
  chat_mode: 'chat',
  title: `Thread ${conversationId}`,
  created_at: '2026-03-22T00:00:00Z',
  updated_at: '2026-03-22T00:01:00Z',
  turns: [
    {
      id: `${conversationId}-turn-user`,
      role: 'user',
      content: 'Hello',
      timestamp: '2026-03-22T00:00:00Z',
      status: 'complete',
      kind: 'message',
      artifact_id: null,
    },
  ],
  segments: [],
})

describe('project scope store behavior', () => {
  beforeEach(() => {
    useStore.setState(useStore.getInitialState(), true)
  })

  it('rejects non-absolute project paths', () => {
    const result = useStore.getState().registerProject('relative/path')

    expect(result.ok).toBe(false)
    expect(result.error).toBe('Project directory path must be absolute.')
    expect(useStore.getState().projectRegistrationError).toBe('Project directory path must be absolute.')
  })

  it('normalizes and registers an absolute project path', () => {
    const result = useStore.getState().registerProject(' /tmp/demo//project/./subdir/.. ')

    expect(result.ok).toBe(true)
    expect(result.normalizedPath).toBe('/tmp/demo/project')
    expect(useStore.getState().projectRegistry['/tmp/demo/project']).toBeDefined()
    expect(useStore.getState().activeProjectPath).toBe('/tmp/demo/project')
  })

  it('prevents duplicate project registrations', () => {
    useStore.getState().registerProject('/tmp/demo/project')

    const duplicateResult = useStore.getState().registerProject('/tmp/demo/project')

    expect(duplicateResult.ok).toBe(false)
    expect(duplicateResult.error).toBe('Project already registered: /tmp/demo/project')
  })

  it('shows the chat, not a project page, when a chat project is chosen', () => {
    const store = useStore.getState()
    store.registerProject('/tmp/project-a')
    store.openProjectPage('/tmp/project-a')
    expect(useStore.getState().projectPagePath).toBe('/tmp/project-a')
    store.setActiveProjectPath('/tmp/project-a')
    expect(useStore.getState().projectPagePath).toBeNull()
  })

  it('hydrates backend project metadata', () => {
    const store = useStore.getState()
    store.hydrateProjectRegistry([
      {
        directoryPath: '/tmp/project-a',
        isFavorite: false,
        lastAccessedAt: null,
        activeConversationId: null,
      },
    ])

    const next = useStore.getState()
    expect(next.projectRegistry['/tmp/project-a']).toEqual({
      directoryPath: '/tmp/project-a',
      isFavorite: false,
      lastAccessedAt: null,
    })
  })

  it('hydrates into the default Home project only when no registered project is active', () => {
    const projects = [
      { directoryPath: '/tmp/project-a', isFavorite: false, lastAccessedAt: null },
      { directoryPath: '/home/user', displayName: 'Home', isDefault: true, isFavorite: false, lastAccessedAt: null },
    ]
    useStore.getState().hydrateProjectRegistry(projects)
    expect(useStore.getState().activeProjectPath).toBe('/home/user')
    expect(useStore.getState().projectRegistry['/home/user']?.displayName).toBe('Home')

    useStore.getState().setActiveProjectPath('/tmp/project-a')
    useStore.getState().hydrateProjectRegistry(projects)
    expect(useStore.getState().activeProjectPath).toBe('/tmp/project-a')
  })

  it('falls back to another registered project when removing the active project', () => {
    const store = useStore.getState()
    store.registerProject('/tmp/project-a')
    store.registerProject('/tmp/project-b')
    store.setActiveProjectPath('/tmp/project-a')

    store.removeProject('/tmp/project-a', '/tmp/project-b')

    const next = useStore.getState()
    expect(next.projectRegistry['/tmp/project-a']).toBeUndefined()
    expect(next.activeProjectPath).toBe('/tmp/project-b')
  })

  it('rolls a failed registration back onto the remaining project used most recently', () => {
    const project = (directoryPath: string, lastAccessedAt: string | null) => ({ directoryPath, isFavorite: false, lastAccessedAt })
    useStore.setState({
      projectRegistry: {
        '/tmp/never-opened': project('/tmp/never-opened', null),
        '/tmp/older': project('/tmp/older', '2026-01-01T00:00:00.000Z'),
        '/tmp/newer': project('/tmp/newer', '2026-02-01T00:00:00.000Z'),
      },
    })
    // As useAddProject does: register optimistically, which activates the project, then remove it when the server refuses.
    expect(useStore.getState().registerProject('/tmp/refused').ok).toBe(true)
    expect(useStore.getState().activeProjectPath).toBe('/tmp/refused')
    useStore.getState().removeProject('/tmp/refused')

    expect(useStore.getState().projectRegistry['/tmp/refused']).toBeUndefined()
    expect(useStore.getState().activeProjectPath).toBe('/tmp/newer')
  })

  it('removes conversations recorded with the native Windows path of a removed project', () => {
    const store = useStore.getState()
    store.registerProject('C:\\Users\\alice\\repo')
    store.registerProject('C:\\Users\\alice\\other')
    expect(useStore.getState().projectRegistry['C:/Users/alice/repo']).toBeDefined()
    store.commitHomeConversationCache((cache) => {
      const withRepo = applyConversationWindow(cache, 'conversation-a', 'C:\\Users\\alice\\repo')
      return applyConversationWindow(withRepo, 'conversation-b', 'C:\\Users\\alice\\other')
    })
    store.updateHomeConversationSession('conversation-a', { scrollTop: 120 })
    store.updateHomeConversationSession('conversation-b', { scrollTop: 240 })
    // While registered, each chat is listed under its project's registry key.
    const listed = (projectPath: string) => useStore.getState().homeConversationCache.summariesByProjectPath[projectPath]?.map((summary) => summary.conversation_id)
    expect(listed('C:/Users/alice/repo')).toEqual(['conversation-a'])
    expect(listed('C:/Users/alice/other')).toEqual(['conversation-b'])

    store.removeProject('C:/Users/alice/repo', 'C:/Users/alice/other')

    const next = useStore.getState()
    expect(next.homeConversationCache.conversationsById['conversation-a']).toBeUndefined()
    expect(next.homeConversationCache.conversationsById['conversation-b']).toBeDefined()
    expect(next.homeConversationCache.summariesByProjectPath['C:/Users/alice/repo']).toBeUndefined()
    expect(listed('C:/Users/alice/other')).toEqual(['conversation-b'])
    expect(next.homeConversationSessionsById['conversation-a']).toBeUndefined()
    expect(next.homeConversationSessionsById['conversation-b']?.scrollTop).toBe(240)
  })

  it('removes normalized home conversation cache and scroll sessions with project deletion', () => {
    const store = useStore.getState()
    store.registerProject('/tmp/project-a')
    store.registerProject('/tmp/project-b')
    store.commitHomeConversationCache((cache) => {
      const withProjectA = applyConversationWindow(cache, 'conversation-a', '/tmp/project-a')
      const withProjectB = applyConversationWindow(withProjectA, 'conversation-b', '/tmp/project-b')
      return applyConversationPageToCache(
        withProjectB,
        parseConversationPageResponse(conversationPage({
          conversation_id: 'exec:run-a:implement:1:0',
          project_path: '/tmp/project-a',
          scope: 'run_node',
          revision: 1,
          turns: [],
          segments: [],
        })),
        'window',
        '/tmp/project-a',
        'run_node',
      )
    })
    store.updateHomeConversationSession('conversation-a', { scrollTop: 120 })
    store.updateHomeConversationSession('conversation-b', { scrollTop: 240 })

    store.removeProject('/tmp/project-a', '/tmp/project-b')

    const next = useStore.getState()
    expect(next.homeConversationCache.conversationsById['conversation-a']).toBeUndefined()
    expect(next.homeConversationCache.conversationsById['exec:run-a:implement:1:0']?.scope).toBe('run_node')
    expect(next.homeConversationCache.summariesByProjectPath['/tmp/project-a']).toBeUndefined()
    expect(next.homeConversationSessionsById['conversation-a']).toBeUndefined()
    expect(next.homeConversationCache.conversationsById['conversation-b']?.project_path).toBe('/tmp/project-b')
    expect(next.homeConversationSessionsById['conversation-b']?.scrollTop).toBe(240)
  })

  it('preserves an already-selected local conversationId on re-hydration while seeding null projects from the server', () => {
    const store = useStore.getState()
    store.hydrateProjectRegistry([
      {
        directoryPath: '/tmp/project-a',
        isFavorite: false,
        lastAccessedAt: '2026-03-22T00:00:00Z',
        activeConversationId: 'server-chat-1',
      },
    ])
    expect(useStore.getState().projectSessionsByPath['/tmp/project-a']?.conversationId).toBe('server-chat-1')

    // User switches locally to another conversation; a background refresh carries a stale/other server value.
    store.updateProjectSessionState('/tmp/project-a', { conversationId: 'local-chat-2' })
    store.hydrateProjectRegistry([
      {
        directoryPath: '/tmp/project-a',
        isFavorite: true,
        lastAccessedAt: '2026-03-22T00:05:00Z',
        activeConversationId: 'server-chat-1',
      },
      {
        directoryPath: '/tmp/project-b',
        isFavorite: false,
        lastAccessedAt: null,
        activeConversationId: 'server-chat-b',
      },
    ])

    const next = useStore.getState()
    expect(next.projectRegistry['/tmp/project-a']?.isFavorite).toBe(true)
    expect(next.projectSessionsByPath['/tmp/project-a']?.conversationId).toBe('local-chat-2')
    expect(next.projectSessionsByPath['/tmp/project-b']?.conversationId).toBe('server-chat-b')
  })

  it('cleans up externally removed projects on hydrateProjectRegistry consistently with removeProject', () => {
    const store = useStore.getState()
    store.hydrateProjectRegistry([
      { directoryPath: '/tmp/home', displayName: 'Home', isDefault: true, isFavorite: false, lastAccessedAt: '2026-03-20T00:00:00Z' },
      { directoryPath: '/tmp/work', isFavorite: false, lastAccessedAt: '2026-03-22T00:00:00Z', activeConversationId: 'conv-work' },
      { directoryPath: '/tmp/work/child', isFavorite: false, lastAccessedAt: '2026-03-21T00:00:00Z', activeConversationId: 'conv-child' },
    ])
    store.setActiveProjectPath('/tmp/work')
    store.openProjectPage('/tmp/work')
    store.updateHomeProjectSession('/tmp/work', { chatDraft: 'stale draft' })
    store.updateHomeProjectSession('/tmp/work/child', { chatDraft: 'child draft' })
    store.setHomeThreadSummariesStatus('/tmp/work', 'ready')
    store.setHomeThreadSummariesStatus('/tmp/work/child', 'ready')
    store.setHomeProjectGitMetadata('/tmp/work', { branch: 'main', commit: '111' })
    store.setHomeProjectGitMetadata('/tmp/work/child', { branch: 'dev', commit: '222' })
    store.commitHomeConversationCache((cache) => {
      const withWork = applyConversationWindow(cache, 'conv-work', '/tmp/work')
      return applyConversationWindow(withWork, 'conv-child', '/tmp/work/child')
    })
    store.updateHomeConversationSession('conv-work', { scrollTop: 100 })
    store.updateHomeConversationSession('conv-child', { scrollTop: 200 })



    // Re-hydrate without /tmp/work; /tmp/work/child and /tmp/home remain.
    store.hydrateProjectRegistry([
      { directoryPath: '/tmp/home', displayName: 'Home', isDefault: true, isFavorite: false, lastAccessedAt: '2026-03-20T00:00:00Z' },
      { directoryPath: '/tmp/work/child', isFavorite: false, lastAccessedAt: '2026-03-21T00:00:00Z', activeConversationId: 'conv-child' },
    ])

    const next = useStore.getState()
    expect(next.projectRegistry['/tmp/work']).toBeUndefined()
    expect(next.projectSessionsByPath['/tmp/work']).toBeUndefined()
    expect(next.projectSessionsByPath['/tmp/work/child']?.conversationId).toBe('conv-child')
    expect(next.activeProjectPath).toBe('/tmp/work/child')
    expect(next.projectPagePath).toBeNull()
    expect(next.homeProjectSessionsByPath['/tmp/work']).toBeUndefined()
    expect(next.homeProjectSessionsByPath['/tmp/work/child']?.chatDraft).toBe('child draft')
    expect(next.homeThreadSummariesStatusByProjectPath['/tmp/work']).toBeUndefined()
    expect(next.homeThreadSummariesStatusByProjectPath['/tmp/work/child']).toBe('ready')
    expect(next.homeProjectGitMetadataByPath['/tmp/work']).toBeUndefined()
    expect(next.homeProjectGitMetadataByPath['/tmp/work/child']).toEqual({ branch: 'dev', commit: '222' })
    expect(next.homeConversationCache.conversationsById['conv-work']).toBeUndefined()
    expect(next.homeConversationCache.summariesByProjectPath['/tmp/work']).toBeUndefined()
    expect(next.homeConversationSessionsById['conv-work']).toBeUndefined()
    expect(next.homeConversationCache.conversationsById['conv-child']?.project_path).toBe('/tmp/work/child')
    expect(next.homeConversationSessionsById['conv-child']?.scrollTop).toBe(200)
  })
})
