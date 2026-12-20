import { ActivityBar } from '@/app/ActivityBar'
import { HomeSessionController } from '@/app/AppSessionControllers'
import { DialogProvider } from '@/components/app/dialog-controller'
import { ProjectsPanel } from '@/features/projects/ProjectsPanel'
import { useStore } from '@/store'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { conversationMutationAck, conversationPage, conversationBatch, summarySnapshot, tombstoneRow, turnRow } from '@/test/conversationWire'

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
const summary = (projectPath: string, id: string, updatedAt: string) => ({
    conversation_id: id, project_path: projectPath, title: `Chat ${id}`,
    created_at: updatedAt, updated_at: updatedAt, revision: 1, last_message_preview: null,
})
const snapshot = (projectPath: string, id: string) => ({
    schema_version: 5, revision: 1, conversation_id: id, project_path: projectPath, title: 'New thread',
    created_at: '2026-09-30T00:00:00Z', updated_at: '2026-09-30T00:00:00Z', turns: [], segments: [],
})

const HOME = '/home/me'
const chatsByProject: Record<string, ReturnType<typeof summary>[]> = {
    [HOME]: [summary(HOME, 'home-1', '2026-09-01T00:00:00Z')],
    '/work/busy': Array.from({ length: 7 }, (_, index) => summary('/work/busy', `busy-${index}`, `2026-09-1${index}T00:00:00Z`)).reverse()
        // The latest message is a Markdown reply, or one the user typed, its whitespace collapsed.
        .map((chat, index) => index === 0 ? { ...chat, last_message_role: 'assistant', last_message_preview: '## Fix Run **this**: ```sh npm test ``` then $$x^2$$ and see [the docs](https://example.com) for __init__.py and src/**/*.ts.' }
            : index === 1 ? { ...chat, last_message_role: 'user', last_message_preview: '# of retries is wrong: arr[0](x) returns **kwargs, see ## notes ```js const x = 1 ```' } : chat),
    '/work/gone': [],
}
let settingsWrites: { url: string; body: Record<string, unknown> }[]
let deletedIds: Set<string>

beforeEach(() => {
    window.innerWidth = 1280
    settingsWrites = []
    deletedIds = new Set()
    useStore.setState({
        viewMode: 'home', activeProjectPath: null, projectPagePath: null, chatProjectOrder: [],
        homeConversationCache: { conversationsById: {}, summariesByProjectPath: {} },
        homeThreadSummariesStatusByProjectPath: {}, projectSessionsByPath: {}, homeProjectSessionsByPath: {},
        projectRegistry: {
            '/work/gone': { directoryPath: '/work/gone', createdAt: '2026-09-01', isFavorite: false, lastAccessedAt: '2026-09-30T00:00:00Z', folderExists: false },
            [HOME]: { directoryPath: HOME, displayName: 'Home', isDefault: true, isFavorite: false, lastAccessedAt: null },
            '/work/busy': { directoryPath: '/work/busy', isFavorite: false, lastAccessedAt: '2026-09-20T00:00:00Z' },
        },
    })
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input)
        if (url.endsWith('/projects/state') && init?.method === 'PATCH') {
            const patch = JSON.parse(String(init.body))
            if (typeof patch.is_favorite === 'boolean') {
                return json({ project_id: 'busy', display_name: 'busy', ...patch })
            }
        }
        if (url.includes('/workspace/api/settings')) {
            const codex = { provider: 'codex', model: 'gpt-5.4', reasoning_effort: null }
            return json({ models: { scope: 'workspace', source: 'workspace', revision: '1', stored: codex, effective: codex, validation_errors: [] } })
        }
        if (url.includes('/projects/chat-models')) {
            return json({ providers: { codex: { status: 'available', error: null } }, models: [{ provider: 'codex', id: 'gpt-5.4', display: 'GPT-5.4', is_default: true, supported_reasoning_efforts: ['low'], default_reasoning_effort: 'low' }] })
        }
        if (url.includes('/projects/conversations')) {
            const projectPath = new URL(url, 'http://localhost').searchParams.get('project_path') ?? ''
            return json(summarySnapshot((chatsByProject[projectPath] ?? []).filter((chat) => !deletedIds.has(chat.conversation_id)), { project_path: projectPath }))
        }
        const conversationId = decodeURIComponent(url.match(/\/api\/conversations\/([^/?]+)/)?.[1] ?? '')
        if (conversationId && init?.method === 'DELETE') {
            deletedIds.add(conversationId)
            return json({ status: 'deleted', conversation_id: conversationId, project_path: '/work/busy' })
        }
        if (conversationId && init?.method === 'PUT') {
            const body = JSON.parse(String(init.body))
            settingsWrites.push({ url, body })
            return json(conversationMutationAck({ ...snapshot(String(body.project_path), conversationId), revision: 2, chat_mode: body.chat_mode ?? 'chat' }))
        }
        if (conversationId) return json(conversationPage(snapshot(conversationId.startsWith('home') ? HOME : '/work/busy', conversationId)))
        return json({})
    }))
})
afterEach(() => vi.unstubAllGlobals())

const renderChats = () => render(<DialogProvider><HomeSessionController /><ProjectsPanel /></DialogProvider>)
const group = (projectPath: string) => screen.getAllByTestId('chats-project-group').find((entry) => entry.dataset.projectPath === projectPath)!

it('groups chats by project with Home first and open, others newest-added first and collapsed', async () => {
    renderChats()
    expect(screen.getAllByTestId('chats-project-group').map((entry) => entry.dataset.projectPath)).toEqual([HOME, '/work/gone', '/work/busy'])
    expect(await within(group(HOME)).findByRole('button', { name: 'Chat home-1' })).toBeVisible()
    // The row's age is its description, so its name stays the visible title.
    expect(within(group(HOME)).getByRole('button', { name: 'Chat home-1' })).toHaveAccessibleDescription(/\S/)
    expect(within(group('/work/busy')).getByTestId('chats-project-toggle')).toHaveAttribute('aria-expanded', 'false')
    expect(within(group('/work/busy')).queryByTestId('chats-chat-row')).not.toBeInTheDocument()
})

it('drags and keyboard-reorders projects within a group and keeps pinned projects under Home', async () => {
    const user = userEvent.setup()
    renderChats()
    const paths = () => screen.getAllByTestId('chats-project-group').map((entry) => entry.dataset.projectPath)
    const busy = within(group('/work/busy')).getByTestId('chats-project-toggle')
    const gone = within(group('/work/gone')).getByTestId('chats-project-toggle')
    fireEvent.dragStart(busy, { dataTransfer: { setData: vi.fn() } })
    fireEvent.dragOver(gone)
    expect(within(group('/work/gone')).getByTestId('chats-project-drop-indicator')).toHaveClass('-top-1')
    fireEvent.drop(gone)
    expect(screen.queryByTestId('chats-project-drop-indicator')).not.toBeInTheDocument()
    expect(paths()).toEqual([HOME, '/work/busy', '/work/gone'])
    fireEvent.keyDown(busy, { key: 'ArrowDown', altKey: true })
    expect(paths()).toEqual([HOME, '/work/gone', '/work/busy'])
    await user.click(screen.getByRole('button', { name: 'Pin busy' }))
    expect(paths()).toEqual([HOME, '/work/busy', '/work/gone'])
    fireEvent.keyDown(busy, { key: 'ArrowDown', altKey: true })
    expect(paths()).toEqual([HOME, '/work/busy', '/work/gone'])
    await user.click(screen.getByRole('button', { name: 'Unpin busy' }))
    expect(paths()).toEqual([HOME, '/work/gone', '/work/busy'])
})

it('shows or hides a project\'s chats from its name, and opens its settings only from the gear', async () => {
    const user = userEvent.setup()
    renderChats()
    await user.click(within(group('/work/busy')).getByTestId('chats-project-name'))
    await waitFor(() => expect(within(group('/work/busy')).getAllByTestId('chats-chat-row')).toHaveLength(5))
    expect(useStore.getState().projectPagePath).toBeNull()
    await user.click(within(group('/work/busy')).getByTestId('chats-project-name'))
    expect(within(group('/work/busy')).queryByTestId('chats-chat-row')).not.toBeInTheDocument()
    await user.click(within(group('/work/busy')).getByRole('button', { name: 'Project settings for busy' }))
    expect(useStore.getState().projectPagePath).toBe('/work/busy')
    // The page opens at its settings, below the project's chats.
    await waitFor(() => expect(within(screen.getByTestId('project-page')).getByRole('heading', { name: 'Settings' })).toHaveFocus())
})

it('names the project a first message starts a chat in, and opens the group of a chat opened elsewhere', async () => {
    const user = userEvent.setup()
    useStore.setState({ activeProjectPath: '/work/busy' })
    renderChats()
    expect(screen.getByTestId('chat-title')).toHaveTextContent('New chat')
    expect(screen.getByText('New chat in busy')).toBeVisible()
    expect(screen.getByTestId('project-ai-conversation-input')).toHaveAttribute('placeholder', expect.stringContaining('busy'))
    // Its newest chat opens once the list loads; collapsing its group then hides it.
    await waitFor(() => expect(useStore.getState().projectSessionsByPath['/work/busy']?.conversationId).toBe('busy-6'))
    await user.click(within(group('/work/busy')).getByTestId('chats-project-toggle'))
    expect(within(group('/work/busy')).getByTestId('chats-project-toggle')).toHaveAttribute('aria-expanded', 'false')
    // Another chat opened from outside the list, as the Overview or the Inbox do.
    act(() => useStore.getState().updateProjectSessionState('/work/busy', { conversationId: 'busy-3' }))
    await waitFor(() => expect(within(group('/work/busy')).getByTestId('chats-project-toggle')).toHaveAttribute('aria-expanded', 'true'))
    // An older chat than the recent five, as search opens one, gets its row below them, marked open.
    act(() => useStore.getState().updateProjectSessionState('/work/busy', { conversationId: 'busy-0' }))
    await waitFor(() => expect(within(group('/work/busy')).getAllByTestId('chats-chat-row')).toHaveLength(6))
    expect(within(group('/work/busy')).getAllByTestId('chats-chat-row').at(-1)).toHaveAttribute('data-conversation-id', 'busy-0')
    expect(within(group('/work/busy')).getAllByTestId('chats-chat-row').at(-1)).toHaveAttribute('aria-current', 'true')
    expect(within(group('/work/busy')).getByTestId('chats-project-more')).toHaveTextContent('1 more')
})

it('reveals older chats in place and keeps them open while switching chats', async () => {
    const user = userEvent.setup()
    renderChats()
    await user.click(await within(group(HOME)).findByRole('button', { name: 'Chat home-1' }))
    const busy = within(group('/work/busy'))
    await user.click(busy.getByTestId('chats-project-toggle'))
    expect(busy.getAllByTestId('chats-chat-row')).toHaveLength(5)
    expect(busy.getAllByTestId('chats-chat-row')[0]).toHaveTextContent('Chat busy-6')
    await user.click(busy.getByRole('button', { name: '2 more' }))
    expect(busy.getAllByTestId('chats-chat-row')).toHaveLength(7)
    expect(busy.queryByRole('searchbox')).not.toBeInTheDocument()
    expect(useStore.getState().projectPagePath).toBeNull()
    expect(useStore.getState().activeProjectPath).toBe(HOME)
    await user.click(busy.getByRole('button', { name: 'Chat busy-0' }))
    await waitFor(() => expect(useStore.getState().projectSessionsByPath['/work/busy']?.conversationId).toBe('busy-0'))
    expect(busy.getAllByTestId('chats-chat-row')).toHaveLength(7)
    await user.click(busy.getByRole('button', { name: 'Show less' }))
    expect(busy.getAllByTestId('chats-chat-row')).toHaveLength(6)
    expect(busy.getByRole('button', { name: '1 more' })).toBeVisible()
})

it('opens the searchable project page from the chat header', async () => {
    const user = userEvent.setup()
    renderChats()
    const busy = within(group('/work/busy'))
    await user.click(busy.getByTestId('chats-project-toggle'))
    await user.click(await busy.findByRole('button', { name: 'Chat busy-3' }))
    await user.click(await screen.findByTestId('chat-project-link'))
    expect(useStore.getState().projectPagePath).toBe('/work/busy')
    const page = screen.getByTestId('project-page')
    expect(within(page).getByTestId('project-page-path')).toHaveTextContent('/work/busy')
    expect(within(page).getAllByTestId('project-page-chat')).toHaveLength(7)
    const [reply, typed] = within(page).getAllByTestId('project-page-chat-preview')
    expect(reply).toHaveTextContent(/^· Fix Run this: npm test then x\^2 and see the docs for __init__\.py and src\/\*\*\/\*\.ts\.$/)
    expect(typed).toHaveTextContent('· # of retries is wrong: arr[0](x) returns **kwargs, see ## notes const x = 1', { normalizeWhitespace: false })
    expect(within(page).queryByRole('heading', { name: 'Project model defaults' })).not.toBeInTheDocument()
    expect(within(page).getByTestId('project-page-remove')).toBeEnabled()
    expect(within(page).getByRole('heading', { name: 'Settings' })).not.toHaveFocus()

    // Its chats are searched by title or latest message.
    await user.type(within(page).getByRole('searchbox', { name: 'Search chats by title or latest message' }), 'busy-3')
    expect(within(page).getAllByTestId('project-page-chat').map((chat) => chat.textContent)).toEqual([expect.stringContaining('Chat busy-3')])
    await user.type(within(page).getByRole('searchbox', { name: 'Search chats by title or latest message' }), 'x')
    expect(within(page).queryByTestId('project-page-chat')).not.toBeInTheDocument()
    expect(within(page).getByTestId('project-page-chat-search-empty')).toHaveTextContent('No chats match “busy-3x”.')
    await user.clear(within(page).getByRole('searchbox', { name: 'Search chats by title or latest message' }))
    await user.type(within(page).getByRole('searchbox', { name: 'Search chats by title or latest message' }), '__init__')
    expect(within(page).getAllByTestId('project-page-chat').map((chat) => chat.textContent)).toEqual([expect.stringContaining('Chat busy-6')])
})

it('marks a project whose folder is missing and offers no new chat there', () => {
    renderChats()
    expect(group('/work/gone')).toHaveAttribute('data-folder-missing', 'true')
    expect(within(group('/work/gone')).getByTestId('chats-project-missing')).toHaveTextContent('folder missing')
    expect(within(group('/work/gone')).queryByTestId('chats-project-new-chat')).not.toBeInTheDocument()
    expect(within(group(HOME)).queryByTestId('chats-project-missing')).not.toBeInTheDocument()
})

it('opens a new chat in the project whose "+" was used, saving nothing until its first message', async () => {
    const user = userEvent.setup()
    useStore.setState({ activeProjectPath: HOME, projectSessionsByPath: { [HOME]: { conversationId: 'home-1' } as never } })
    renderChats()
    await user.click(within(group('/work/busy')).getByRole('button', { name: 'New chat in busy' }))
    expect(useStore.getState().activeProjectPath).toBe('/work/busy')
    expect(useStore.getState().projectSessionsByPath['/work/busy']?.conversationId ?? null).toBeNull()
    expect(screen.getByText('New chat in busy')).toBeVisible()
    expect(screen.getByTestId('chat-project')).toHaveTextContent('busy')
    // Its list loading later doesn't open its newest chat over the new one.
    await waitFor(() => expect(within(group('/work/busy')).getAllByTestId('chats-chat-row')).toHaveLength(5))
    expect(useStore.getState().projectSessionsByPath['/work/busy']?.conversationId ?? null).toBeNull()
    expect(settingsWrites).toEqual([])
})

it('asks which project "+ New" starts a chat in, Home first then recent projects', async () => {
    const user = userEvent.setup()
    renderChats()
    await user.click(screen.getByTestId('project-thread-new-button'))
    const items = await screen.findAllByTestId('project-picker-item')
    expect(items.map((item) => item.dataset.projectPath)).toEqual([HOME, '/work/gone', '/work/busy'])
    expect(items[1]).toHaveAttribute('data-disabled')
    await user.click(items[2])
    expect(useStore.getState().activeProjectPath).toBe('/work/busy')
    expect(screen.getByText('New chat in busy')).toBeVisible()
    // Typing goes straight into the new chat.
    await waitFor(() => expect(screen.getByTestId('project-ai-conversation-input')).toHaveFocus())
})

it('names the open thread in the header and switches its mode from the compact control', async () => {
    const user = userEvent.setup()
    renderChats()
    await user.click(await within(group(HOME)).findByRole('button', { name: 'Chat home-1' }))
    // The snapshot's title replaces the list's once it loads.
    await waitFor(() => expect(screen.getByTestId('chat-title')).toHaveTextContent('New thread'))
    const mode = await screen.findByTestId('project-active-chat-mode-badge')
    await waitFor(() => expect(mode).toBeEnabled())
    expect(mode).toHaveAttribute('data-mode', 'chat')
    expect(mode).toHaveAccessibleName('Mode: Chat')
    await user.click(mode)
    const modeMenu = await screen.findByRole('menu', { name: 'Mode' })
    expect(within(modeMenu).getByRole('menuitemradio', { name: 'Chat' })).toHaveAttribute('aria-checked', 'true')
    expect(within(modeMenu).getByRole('menuitemradio', { name: 'Chat' })).toHaveAttribute('aria-description', 'Discuss and make changes directly')
    const planItem = within(modeMenu).getByRole('menuitemradio', { name: 'Plan' })
    expect(planItem).toHaveAttribute('aria-description', 'Read-only planning before editing')
    await user.click(planItem)
    await waitFor(() => expect(settingsWrites.at(-1)?.body).toMatchObject({ project_path: HOME, chat_mode: 'plan' }))
    await waitFor(() => expect(screen.getByTestId('project-active-chat-mode-badge')).toHaveAttribute('data-mode', 'plan'))
})

it('shows Mode on a new chat, ignores re-selecting active Chat, and renders ContextMeter outside the form only when usage exists', async () => {
    const user = userEvent.setup()
    useStore.setState({ activeProjectPath: HOME, projectSessionsByPath: { [HOME]: { conversationId: 'home-1' } as never } })
    renderChats()
    await user.click(within(group('/work/busy')).getByRole('button', { name: 'New chat in busy' }))
    expect(screen.getByTestId('chat-title')).toHaveTextContent('New chat')
    expect(screen.queryByTestId('chat-context-meter')).not.toBeInTheDocument()

    const mode = await screen.findByTestId('project-active-chat-mode-badge')
    await waitFor(() => expect(mode).toBeEnabled())
    expect(mode).toHaveAttribute('data-mode', 'chat')
    await user.click(mode)
    const modeMenu = await screen.findByRole('menu', { name: 'Mode' })
    await user.click(within(modeMenu).getByRole('menuitemradio', { name: 'Chat' }))
    expect(settingsWrites).toEqual([])
    expect(screen.getByTestId('chat-title')).toHaveTextContent('New chat')
    expect(useStore.getState().projectSessionsByPath['/work/busy']?.conversationId ?? null).toBeNull()

    // Open a chat with context usage and verify ContextMeter renders outside the composer <form>.
    const original = vi.mocked(fetch).getMockImplementation()!
    vi.mocked(fetch).mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
        const requestUrl = String(input)
        if (requestUrl.includes('/api/conversations/home-1') && !init?.method) {
            return json(conversationPage({
                ...snapshot(HOME, 'home-1'),
                turns: [{
                    id: 'turn-1', role: 'assistant', kind: 'message', status: 'complete', content: 'Done.',
                    timestamp: '2026-09-30T00:00:01Z',
                    token_usage: { context: { used_tokens: 24000, window_tokens: 1000000 } },
                }],
            }))
        }
        return original(input, init)
    })
    await user.click(await within(group(HOME)).findByTestId('chats-chat-row'))
    const meter = await screen.findByTestId('chat-context-meter')
    expect(meter).toHaveTextContent('Context 24k / 1M · 2%')
    const composerForm = screen.getByTestId('project-ai-conversation-composer')
    expect(composerForm.contains(meter)).toBe(false)
})

it('hides Plan mode for an ACP harness without plan_mode support, blocks /plan, and still allows leaving Plan mode', async () => {
    const user = userEvent.setup()
    let chatMode: 'chat' | 'plan' = 'chat'
    const acpModelSettings = {
        scope: 'conversation', source: 'conversation', revision: '1',
        stored: { provider: 'acp:opencode', model: 'big', reasoning_effort: null },
        effective: { provider: 'acp:opencode', model: 'big', reasoning_effort: null },
    }
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input)
        if (url.includes('/projects/chat-models')) {
            return json({
                providers: {
                    codex: { status: 'available', error: null },
                    'acp:opencode': {
                        status: 'available', error: null, label: 'OpenCode', setup_status: 'ready',
                        capabilities: { plan_mode: { state: 'unsupported', reason: 'No read-only plan mode is verified.' } },
                    },
                },
                models: [{ provider: 'acp:opencode', id: 'big', display: 'Big', is_default: true, supported_reasoning_efforts: [], default_reasoning_effort: null }],
            })
        }
        if (url.includes('/projects/conversations')) {
            const projectPath = new URL(url, 'http://localhost').searchParams.get('project_path') ?? ''
            return json(summarySnapshot(chatsByProject[projectPath] ?? [], { project_path: projectPath }))
        }
        const conversationId = decodeURIComponent(url.match(/\/api\/conversations\/([^/?]+)/)?.[1] ?? '')
        if (conversationId && init?.method === 'PUT') {
            const body = JSON.parse(String(init.body))
            settingsWrites.push({ url, body })
            chatMode = body.chat_mode ?? chatMode
            return json(conversationMutationAck({ ...snapshot(HOME, conversationId), revision: 2, chat_mode: chatMode, settings: { models: acpModelSettings } }))
        }
        if (conversationId) {
            return json(conversationPage({ ...snapshot(HOME, conversationId), chat_mode: chatMode, settings: { models: acpModelSettings } }))
        }
        return json({})
    }))

    const { unmount } = renderChats()
    await user.click(await within(group(HOME)).findByRole('button', { name: 'Chat home-1' }))
    await waitFor(() => expect(screen.getByTestId('chat-title')).toHaveTextContent('New thread'))
    await waitFor(() => expect(screen.queryByTestId('project-active-chat-mode-badge')).not.toBeInTheDocument())
    // Wait for model discovery to settle so the capability's exact reason is active.
    await waitFor(() => expect(screen.getByRole('button', { name: /Model:.*Big/ })).toBeInTheDocument())

    await user.type(screen.getByTestId('project-ai-conversation-input'), '/plan')
    await user.click(screen.getByTestId('project-ai-conversation-send-button'))
    expect(await screen.findByTestId('project-panel-error')).toHaveTextContent('No read-only plan mode is verified.')
    expect(settingsWrites).toEqual([])
    unmount()

    // A chat that was already in Plan mode keeps the selector so the user can return to Chat.
    chatMode = 'plan'
    useStore.setState({ homeConversationCache: { conversationsById: {}, summariesByProjectPath: {} }, homeThreadSummariesStatusByProjectPath: {}, projectSessionsByPath: {} })
    renderChats()
    await user.click(await within(group(HOME)).findByRole('button', { name: 'Chat home-1' }))
    const mode = await screen.findByTestId('project-active-chat-mode-badge')
    expect(mode).toHaveAttribute('data-mode', 'plan')
    await user.click(mode)
    const modeMenu = await screen.findByRole('menu', { name: 'Mode' })
    expect(within(modeMenu).getByRole('menuitemradio', { name: 'Plan (unsupported)' })).toHaveAttribute('aria-disabled', 'true')
    await user.click(within(modeMenu).getByRole('menuitemradio', { name: 'Chat' }))
    await waitFor(() => expect(settingsWrites.at(-1)?.body).toMatchObject({ project_path: HOME, chat_mode: 'chat' }))
    await waitFor(() => expect(screen.queryByTestId('project-active-chat-mode-badge')).not.toBeInTheDocument())
})

it('opens Home\'s project page without a way to remove it', async () => {
    const user = userEvent.setup()
    renderChats()
    await user.click(within(group(HOME)).getByRole('button', { name: 'Project settings for Home' }))
    expect(screen.getByTestId('project-page-title')).toHaveTextContent('Home')
    expect(screen.getByTestId('project-page-remove')).toBeDisabled()
    expect(screen.getByTestId('project-page-remove-refused')).toBeVisible()
})

it('keeps text typed into the restored chat before the project registry loads, and prunes removed projects once it has', async () => {
    const user = userEvent.setup()
    const registry = useStore.getState().projectRegistry
    useStore.setState({ projectRegistry: {}, activeProjectPath: '/work/busy', homeProjectSessionsByPath: { '/work/removed': { chatDraft: 'stale', panelError: null, pendingConversationTurn: null, pendingDeleteConversationId: null } } })
    renderChats()
    await user.type(screen.getByTestId('project-ai-conversation-input'), 'Typed early.')
    expect(screen.getByTestId('project-ai-conversation-input')).toHaveValue('Typed early.')
    expect(useStore.getState().homeProjectSessionsByPath['/work/removed']).toBeDefined()

    act(() => useStore.setState({ projectRegistry: registry }))
    expect(screen.getByTestId('project-ai-conversation-input')).toHaveValue('Typed early.')
    await waitFor(() => expect(useStore.getState().homeProjectSessionsByPath['/work/removed']).toBeUndefined())
})

it.each([
    ['empties another chat of the first project after visiting a second project', 'busy-5', ''],
    ['keeps a chat\'s draft when returning to it from another project', 'busy-6', 'Draft for busy-6'],
])('%s', async (_name, returnTo, expectedDraft) => {
    const user = userEvent.setup()
    renderChats()
    await user.click(within(group('/work/busy')).getByTestId('chats-project-toggle'))
    await user.click(await within(group('/work/busy')).findByRole('button', { name: 'Chat busy-6' }))
    const input = () => screen.getByTestId('project-ai-conversation-input')
    await waitFor(() => expect(input()).toBeEnabled())
    await user.type(input(), 'Draft for busy-6')
    await user.click(await within(group(HOME)).findByRole('button', { name: 'Chat home-1' }))
    await waitFor(() => expect(useStore.getState().activeProjectPath).toBe(HOME))
    expect(input()).toHaveValue('')
    await user.click(within(group('/work/busy')).getAllByTestId('chats-chat-row').find((row) => row.dataset.conversationId === returnTo)!)
    await waitFor(() => expect(useStore.getState().activeProjectPath).toBe('/work/busy'))
    expect(input()).toHaveValue(expectedDraft)
})

it('empties the fallback chat after deleting a project\'s drafted chat while another project is shown', async () => {
    const user = userEvent.setup()
    renderChats()
    await user.click(within(group('/work/busy')).getByTestId('chats-project-toggle'))
    await user.click(await within(group('/work/busy')).findByRole('button', { name: 'Chat busy-6' }))
    const input = () => screen.getByTestId('project-ai-conversation-input')
    await waitFor(() => expect(input()).toBeEnabled())
    await user.type(input(), 'Draft for busy-6')
    await user.click(await within(group(HOME)).findByRole('button', { name: 'Chat home-1' }))
    await waitFor(() => expect(useStore.getState().activeProjectPath).toBe(HOME))
    await user.click(within(group('/work/busy')).getByTestId('project-thread-delete-busy-6'))
    await user.click(await screen.findByRole('button', { name: 'Delete thread' }))
    await waitFor(() => expect(useStore.getState().projectSessionsByPath['/work/busy']?.conversationId).not.toBe('busy-6'))
    const fallback = useStore.getState().projectSessionsByPath['/work/busy']!.conversationId!
    await user.click(within(group('/work/busy')).getAllByTestId('chats-chat-row').find((row) => row.dataset.conversationId === fallback)!)
    await waitFor(() => expect(useStore.getState().activeProjectPath).toBe('/work/busy'))
    expect(input()).toHaveValue('')
})

it.each([
    ['empties another chat of a project opened from a notification after visiting a second project', 'busy-5', ''],
    ['keeps a chat\'s draft when a notification reopens that same chat', 'busy-6', 'Draft for busy-6'],
])('%s', async (_name, notifiedChat, expectedDraft) => {
    const user = userEvent.setup()
    vi.mocked(fetch).mockImplementation(((original) => async (input: RequestInfo | URL, init?: RequestInit) => {
        if (String(input).includes('/attention')) {
            return json({ items: [{ kind: 'chat_question', id: 'question-1', title: 'Question', project_path: '/work/busy', conversation_id: notifiedChat }] })
        }
        return original(input, init)
    })(vi.mocked(fetch).getMockImplementation()!))
    render(<DialogProvider><HomeSessionController /><ActivityBar /><ProjectsPanel /></DialogProvider>)
    await user.click(within(group('/work/busy')).getByTestId('chats-project-toggle'))
    await user.click(await within(group('/work/busy')).findByRole('button', { name: 'Chat busy-6' }))
    const input = () => screen.getByTestId('project-ai-conversation-input')
    await waitFor(() => expect(input()).toBeEnabled())
    await user.type(input(), 'Draft for busy-6')
    await user.click(await within(group(HOME)).findByRole('button', { name: 'Chat home-1' }))
    await waitFor(() => expect(useStore.getState().activeProjectPath).toBe(HOME))
    await user.click(screen.getByTestId('attention-bell'))
    await user.click(await screen.findByTestId('attention-bell-item'))
    await waitFor(() => expect(useStore.getState().activeProjectPath).toBe('/work/busy'))
    expect(useStore.getState().projectSessionsByPath['/work/busy']?.conversationId).toBe(notifiedChat)
    expect(input()).toHaveValue(expectedDraft)
})

describe('a long chat', () => {
    const message = (index: number) => ({
        id: `turn-${index}`, role: 'user', kind: 'message', status: 'complete', content: `Message ${index}`,
        timestamp: new Date(Date.parse('2026-09-01T00:00:00Z') + index * 1000).toISOString(),
    })
    const pageOf = (indexes: number[], olderCursor: string | null, revision = 10, generation?: string) => conversationPage({
        ...snapshot(HOME, 'home-1'), revision, turns: indexes.map(message),
    }, { older_cursor: olderCursor, generation })
    const held = () => {
        let release!: (response: Response) => void
        const response = new Promise<Response>((resolve) => { release = resolve })
        return { response, release }
    }
    const emitLive = (type: string, payload: unknown) => act(() => {
        window.dispatchEvent(new CustomEvent('spark:conversation-live-event', { detail: { type, conversationId: 'home-1', projectPath: HOME, payload } }))
    })
    const resetPayload = { code: 'resync_required', reason: 'generation_changed', generation: 'generation-2', watermark: '0' }
    const record = () => useStore.getState().homeConversationCache.conversationsById['home-1']
    let pageRequests: string[]
    let respondToPage: (url: URL) => Promise<Response> | Response

    beforeEach(() => {
        pageRequests = []
        const original = vi.mocked(fetch).getMockImplementation()!
        vi.mocked(fetch).mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
            const url = new URL(String(input), 'http://localhost')
            if (url.pathname === '/workspace/api/conversations/home-1' && !init?.method) {
                pageRequests.push(url.searchParams.get('before') ?? 'newest')
                return respondToPage(url)
            }
            return original(input, init)
        })
    })

    const openHomeChat = async () => {
        const user = userEvent.setup()
        renderChats()
        await user.click(await within(group(HOME)).findByRole('button', { name: 'Chat home-1' }))
        await screen.findByText('Message 3')
        return user
    }

    it('opens at its newest page and loads older pages on request until none remain', async () => {
        let releaseOlder!: () => void
        respondToPage = async (url) => {
            if (url.searchParams.get('before') === 'cursor-1') {
                await new Promise<void>((resolve) => { releaseOlder = resolve })
                return json(pageOf([0, 1], null, 9))
            }
            return json(pageOf([2, 3], 'cursor-1'))
        }
        const user = await openHomeChat()
        expect(screen.queryByText('Message 1')).not.toBeInTheDocument()

        await user.click(screen.getByRole('button', { name: 'Load older messages' }))
        const loading = await screen.findByRole('button', { name: 'Loading older messages…' })
        expect(loading).toBeDisabled()
        expect(loading).toHaveAttribute('aria-busy', 'true')
        releaseOlder()

        await screen.findByText('Message 0')
        const shown = screen.getAllByText(/^Message \d$/).map((entry) => entry.textContent)
        expect(shown).toEqual(['Message 0', 'Message 1', 'Message 2', 'Message 3'])
        expect(screen.queryByRole('button', { name: /older messages/ })).not.toBeInTheDocument()
        expect(pageRequests).toEqual(['newest', 'cursor-1'])
        // An older page never moves the live cursor.
        expect(useStore.getState().homeConversationCache.conversationsById['home-1']?.watermark).toBe('10')
    })

    it('reports a failed older page and retries it', async () => {
        let failures = 1
        respondToPage = (url) => {
            if (url.searchParams.get('before')) {
                return failures-- > 0 ? json({ detail: 'store busy' }, 503) : json(pageOf([0, 1], null, 9))
            }
            return json(pageOf([2, 3], 'cursor-1'))
        }
        const user = await openHomeChat()
        await user.click(screen.getByRole('button', { name: 'Load older messages' }))

        const alert = await screen.findByRole('alert')
        expect(alert).toHaveTextContent('store busy')
        await user.click(within(alert).getByRole('button', { name: 'Retry' }))
        await screen.findByText('Message 0')
        expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    })

    it('reloads the newest window when moved turns invalidate the older cursor, then offers older messages again', async () => {
        let moved = false
        respondToPage = (url) => {
            if (url.searchParams.get('before') === 'cursor-1') {
                moved = true
                return json({ code: 'window_reset', reason: 'order_changed', generation: 'generation-test', watermark: '12' }, 409)
            }
            return json(moved ? pageOf([3, 2], 'cursor-2', 12) : pageOf([2, 3], 'cursor-1'))
        }
        const user = await openHomeChat()
        await user.click(screen.getByRole('button', { name: 'Load older messages' }))

        await waitFor(() => expect(pageRequests).toEqual(['newest', 'cursor-1', 'newest']))
        await waitFor(() => expect(useStore.getState().homeConversationCache.conversationsById['home-1']?.olderCursor).toBe('cursor-2'))
        expect(screen.getByRole('button', { name: 'Load older messages' })).toBeEnabled()
        expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    })

    it('clears history at a reset and discards an older page that lands during or after it', async () => {
        const olderPage = held()
        const reload = held()
        let resetDone = false
        respondToPage = (url) => {
            if (url.searchParams.get('before') === 'cursor-1') return olderPage.response
            return resetDone ? reload.response : json(pageOf([2, 3], 'cursor-1'))
        }
        const user = await openHomeChat()
        await user.click(screen.getByRole('button', { name: 'Load older messages' }))
        await waitFor(() => expect(pageRequests).toEqual(['newest', 'cursor-1']))

        resetDone = true
        emitLive('conversation.reset', resetPayload)
        // The invalid history goes at once, before the reload answers.
        expect(screen.queryByText('Message 3')).not.toBeInTheDocument()
        expect(record()).toMatchObject({ resetting: true, olderCursor: null })

        olderPage.release(json(pageOf([0, 1], null, 9)))
        await waitFor(() => expect(screen.queryByRole('button', { name: 'Loading older messages…' })).not.toBeInTheDocument())
        expect(screen.queryByText('Message 0')).not.toBeInTheDocument()

        reload.release(json(pageOf([5, 6], 'cursor-9', 20, 'generation-2')))
        await screen.findByText('Message 6')
        expect(screen.queryByText('Message 0')).not.toBeInTheDocument()
        expect(record()).toMatchObject({ generation: 'generation-2', olderCursor: 'cursor-9', resetting: false })
    })

    it('keeps the cleared history and reports the error when the reload after a reset fails', async () => {
        let resetDone = false
        respondToPage = () => (resetDone ? json({ detail: 'store busy' }, 503) : json(pageOf([2, 3], 'cursor-1')))
        await openHomeChat()
        resetDone = true
        emitLive('conversation.reset', resetPayload)
        await waitFor(() => expect(pageRequests).toEqual(['newest', 'newest']))
        expect(await screen.findByText(/store busy/)).toBeInTheDocument()
        expect(screen.queryByText('Message 3')).not.toBeInTheDocument()
        expect(screen.queryByRole('button', { name: /older messages/ })).not.toBeInTheDocument()
        // Live changes still wait for a window; the stream's next window restores the chat.
        emitLive('conversation.changes', conversationBatch([turnRow('home-1', message(4), '11')], { from_revision: '10' }))
        expect(screen.queryByText('Message 4')).not.toBeInTheDocument()
        emitLive('conversation.window', pageOf([7, 8], null, 30, 'generation-2'))
        expect(await screen.findByText('Message 8')).toBeInTheDocument()
        expect(record()).toMatchObject({ generation: 'generation-2', resetting: false })
    })

    it('drops the older-page recovery window when a newer-generation live window arrives first', async () => {
        const recovery = held()
        respondToPage = (url) => {
            if (url.searchParams.get('before') === 'cursor-1') {
                return json({ code: 'window_reset', reason: 'generation_changed', generation: 'generation-2', watermark: '0' }, 409)
            }
            return pageRequests.length > 2 ? recovery.response : json(pageOf([2, 3], 'cursor-1'))
        }
        const user = await openHomeChat()
        await user.click(screen.getByRole('button', { name: 'Load older messages' }))
        await waitFor(() => expect(pageRequests).toEqual(['newest', 'cursor-1', 'newest']))

        emitLive('conversation.window', pageOf([7, 8], 'cursor-g2', 30, 'generation-2'))
        await screen.findByText('Message 8')
        // Read before the live window, in the old generation: applying it would revert the chat.
        recovery.release(json(pageOf([2, 3], 'cursor-stale', 12)))
        await waitFor(() => expect(screen.queryByRole('button', { name: 'Loading older messages…' })).not.toBeInTheDocument())
        expect(screen.queryByText('Message 3')).not.toBeInTheDocument()
        expect(record()).toMatchObject({ generation: 'generation-2', olderCursor: 'cursor-g2', watermark: '30' })
        expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    })

    it('discards a pre-reset older page even when the reloaded window repeats its cursor', async () => {
        const olderPage = held()
        respondToPage = (url) => (url.searchParams.get('before') === 'cursor-1' && pageRequests.length === 2
            ? olderPage.response
            : json(url.searchParams.get('before') ? pageOf([0, 1], null, 9) : pageOf([2, 3], 'cursor-1')))
        const user = await openHomeChat()
        await user.click(screen.getByRole('button', { name: 'Load older messages' }))
        await waitFor(() => expect(pageRequests).toEqual(['newest', 'cursor-1']))

        emitLive('conversation.reset', resetPayload)
        // The reload completes with the same window, so the same older cursor comes back.
        await screen.findByText('Message 3')
        expect(record()).toMatchObject({ resetting: false, olderCursor: 'cursor-1' })

        olderPage.release(json(pageOf([0, 1], null, 9)))
        await waitFor(() => expect(screen.queryByRole('button', { name: 'Loading older messages…' })).not.toBeInTheDocument())
        expect(screen.queryByText('Message 0')).not.toBeInTheDocument()
        expect(record()?.olderCursor).toBe('cursor-1')
        // A request issued for the reloaded window still loads.
        await user.click(screen.getByRole('button', { name: 'Load older messages' }))
        await screen.findByText('Message 0')
    })

    it('discards a recovery window that lands after a later reset completed', async () => {
        const recovery = held()
        respondToPage = (url) => {
            if (url.searchParams.get('before') === 'cursor-1') {
                return json({ code: 'window_reset', reason: 'order_changed', generation: 'generation-test', watermark: '12' }, 409)
            }
            if (pageRequests.length === 3) return recovery.response
            // The later reset's reload reads the same window again, older cursor included.
            return json(pageOf([2, 3], 'cursor-1', pageRequests.length > 3 ? 12 : 10))
        }
        const user = await openHomeChat()
        await user.click(screen.getByRole('button', { name: 'Load older messages' }))
        await waitFor(() => expect(pageRequests).toEqual(['newest', 'cursor-1', 'newest']))

        emitLive('conversation.reset', { ...resetPayload, generation: 'generation-test' })
        await waitFor(() => expect(record()).toMatchObject({ resetting: false, olderCursor: 'cursor-1', watermark: '12' }))
        expect(pageRequests).toEqual(['newest', 'cursor-1', 'newest', 'newest'])

        recovery.release(json(pageOf([7, 8], 'cursor-7', 11)))
        await waitFor(() => expect(screen.queryByRole('button', { name: 'Loading older messages…' })).not.toBeInTheDocument())
        expect(screen.queryByText('Message 8')).not.toBeInTheDocument()
        expect(screen.getByText('Message 3')).toBeInTheDocument()
        expect(record()).toMatchObject({ olderCursor: 'cursor-1', watermark: '12' })
    })

    it('applies live changes the server files under its own spelling of the project path', async () => {
        respondToPage = () => json(pageOf([2, 3], null))
        await openHomeChat()
        act(() => {
            window.dispatchEvent(new CustomEvent('spark:conversation-live-event', {
                detail: { type: 'conversation.changes', conversationId: 'home-1', projectPath: `/private${HOME}`, payload: conversationBatch([turnRow('home-1', message(4), '11')], { from_revision: '10' }) },
            }))
        })
        expect(await screen.findByText('Message 4')).toBeInTheDocument()
        expect(useStore.getState().homeConversationCache.conversationsById['home-1']).toMatchObject({ project_path: HOME, watermark: '11' })
    })

    it('shows a chat deleted elsewhere as unavailable and stops sending to it', async () => {
        respondToPage = () => json(pageOf([2, 3], null))
        const user = await openHomeChat()
        act(() => {
            window.dispatchEvent(new CustomEvent('spark:conversation-live-event', {
                detail: { type: 'conversation.changes', conversationId: 'home-1', projectPath: HOME, payload: conversationBatch([tombstoneRow('conversation', 'home-1', 'home-1', '11')], { from_revision: '10' }) },
            }))
        })
        expect(await screen.findByText('This chat is no longer available.')).toBeInTheDocument()
        expect(screen.queryByText('Message 3')).not.toBeInTheDocument()
        await user.type(screen.getByTestId('project-ai-conversation-input'), 'Anyone there?')
        expect(screen.getByTestId('project-ai-conversation-send-button')).toBeDisabled()
        expect(within(group(HOME)).queryByRole('button', { name: 'Chat home-1' })).not.toBeInTheDocument()
    })

    it('discards the chat and shows it unavailable when it is gone after a reset', async () => {
        let gone = false
        respondToPage = () => (gone ? json({ detail: 'not found' }, 404) : json(pageOf([2, 3], null)))
        await openHomeChat()
        gone = true
        act(() => {
            window.dispatchEvent(new CustomEvent('spark:conversation-live-event', {
                detail: { type: 'conversation.reset', conversationId: 'home-1', projectPath: HOME, payload: { code: 'resync_required', reason: 'generation_changed', generation: 'generation-2', watermark: '0' } },
            }))
        })
        expect(await screen.findByText('This chat is no longer available.')).toBeInTheDocument()
        expect(useStore.getState().homeConversationCache.conversationsById['home-1']).toBeUndefined()
        expect(pageRequests).toEqual(['newest', 'newest'])
    })
})

