import { act, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react'
import { describe, expect, it, onTestFinished, vi } from 'vitest'

import * as api from '@/lib/api/conversationsApi'
import type { AttentionItem } from '@/lib/api/attentionApi'
import { useStore } from '@/store'
import { OverviewPanel } from '../OverviewPanel'
import { registerInboxRequestOpener, snoozeAttentionItem, unsnoozeAttentionItem } from '@/app/useAttention'
import { ActivityBar } from '@/app/ActivityBar'
import { useOverviewUnread } from '../hooks/useOverviewUnread'
import { hasUnread, markAttentionSeen, type Chat } from '../model/overviewModel'

let pending: AttentionItem[] = []
let attentionDown = false
vi.mock('@/lib/api/attentionApi', async (original) => ({
    ...await original<typeof import('@/lib/api/attentionApi')>(),
    fetchPendingAttention: () => (attentionDown ? Promise.reject(new Error('503')) : Promise.resolve(pending)),
}))
let chats: Chat[] = []
let chatsDown = false
// The project path of each thread-list request; the Overview asks once for every project.
let chatListRequests: (string | null)[] = []
vi.mock('@/lib/api/workspaceApi', async (original) => {
    const client = await original<typeof import('@/lib/api/workspaceApi')>()
    const { summarySnapshot } = await import('@/test/conversationWire')
    return {
        ...client,
        fetchProjectConversationListValidated: (projectPath: string | null) => {
            chatListRequests.push(projectPath)
            if (chatsDown) return Promise.reject(new Error('503'))
            return Promise.resolve(client.parseConversationSummarySnapshotResponse(summarySnapshot(chats)))
        },
    }
})

const question = (chatId: string, questionId: string): AttentionItem => ({
    kind: 'chat_question', id: `${chatId}:${questionId}`, title: chatId, project_path: '/work/app', conversation_id: chatId, updated_at: '2026-10-02T09:00:00Z',
})
const rows = () => screen.queryAllByTestId('overview-needs-you-item').map((row) => row.querySelector('.truncate.text-sm')?.textContent)
const poll = async (next: AttentionItem[], expected: string[]) => {
    pending = next
    act(() => { window.dispatchEvent(new Event('focus')) })
    await waitFor(() => expect(rows()).toEqual(expected))
}

describe('Overview needs you', () => {
    it('hides snoozed items without marking them seen and shows them when restored', async () => {
        reset()
        const item = question('chat-a', 'question-1')
        pending = [item]
        onTestFinished(() => { unsnoozeAttentionItem(item); pending = [] })
        snoozeAttentionItem(item)
        render(<OverviewPanel />)
        expect(await screen.findByTestId('overview-needs-you-empty')).toBeVisible()
        expect(hasUnread([item])).toBe(true)
        act(() => unsnoozeAttentionItem(item))
        expect(await screen.findByTestId('overview-needs-you-item')).toHaveTextContent('chat-a')
    })

    it('keeps two chats at the same question apart as one advances and resolves', async () => {
        pending = [question('chat-a', 'question-1'), question('chat-b', 'question-1')]
        render(<OverviewPanel />)
        await waitFor(() => expect(rows()).toEqual(['chat-a', 'chat-b']))

        await poll([question('chat-a', 'question-2'), question('chat-b', 'question-1')], ['chat-a', 'chat-b'])
        await poll([question('chat-b', 'question-1')], ['chat-b'])
    })

    it('says what each question asks and when, in place of the kind', async () => {
        pending = [{ ...question('chat-a', 'question-1'), question: 'Ship v1.2.0?' }, question('chat-b', 'question-1')]
        render(<OverviewPanel />)
        await waitFor(() => expect(rows()).toEqual(['chat-a', 'chat-b']))
        const [asked, plain] = screen.getAllByTestId('overview-needs-you-item')
        expect(asked).toHaveAccessibleName(/Ship v1.2.0\? app Answer in chat/)
        expect(plain).toHaveAccessibleName(/Chat waiting for your answer app Answer in chat/)
        expect(screen.getAllByTestId('overview-needs-you-time')[0]).toHaveTextContent(/^Oct 2/)
    })
})

describe('Overview needs you, for triggers', () => {
    it('lists a failing trigger with why, and opens it in Triggers', async () => {
        pending = []
        const initial = useStore.getInitialState()
        onTestFinished(() => useStore.setState({ triggersSession: initial.triggersSession, viewMode: initial.viewMode }))
        const state = { last_fired_at: '2026-10-02T09:00:00Z', last_result: 'failed', last_error: 'Release version is required.', next_run_at: null, recent_history: [] }
        const trigger = {
            id: 'nightly', project_path: '/work/app', name: 'Nightly release', enabled: true, protected: false, revision: 'r1', source_type: 'schedule' as const,
            created_at: '2026-10-01T09:00:00Z', updated_at: '2026-10-01T09:00:00Z', action: { mode: 'conversation', conversation_id: 'c', message: 'Check' }, source: {}, state,
        }
        useStore.setState({ triggersSession: { ...initial.triggersSession, triggers: [trigger, { ...trigger, id: 'fine', state: { ...state, last_result: 'success', last_error: null } }] } })
        render(<><OverviewPanel /><ActivityBar /></>)
        const row = await screen.findByTestId('overview-needs-you-trigger')
        // The Inbox counts and lists it too, as Needs you does.
        const bell = screen.getByTestId('attention-bell')
        await waitFor(() => expect(bell).toHaveAccessibleName('Inbox: 1 item waiting on you'))
        fireEvent.click(bell)
        expect(screen.getByTestId('attention-bell-trigger')).toHaveTextContent(/^Trigger · Last firing failed.*Nightly releaseRelease version is required\. · app$/)
        fireEvent.click(bell)
        expect(screen.getAllByTestId('overview-needs-you-trigger')).toHaveLength(1)
        expect(row).toHaveTextContent('Nightly release')
        expect(row).toHaveTextContent('Trigger · Last firing failed: Release version is required.')
        expect(screen.queryByTestId('overview-needs-you-empty')).toBeNull()
        // A long queue must still make every question and the trigger reachable.
        await poll([1, 2, 3, 4].map(n => question('chat-' + n, 'q')), ['chat-1', 'chat-2', 'chat-3'])
        expect(screen.queryByTestId('overview-needs-you-trigger')).toBeNull()
        fireEvent.click(screen.getByTestId('overview-needs-you-show-all'))
        expect(rows()).toEqual(['chat-1', 'chat-2', 'chat-3', 'chat-4'])
        pending = []
        fireEvent.click(screen.getByTestId('overview-needs-you-trigger'))
        expect(useStore.getState().viewMode).toBe('triggers')
        expect(useStore.getState().triggersSession.selectedTriggerId).toContain('nightly')
    })
})

describe('Overview needs you, when the check fails', () => {
    it('says it could not check instead of saying nothing is waiting, and recovers on Try again', async () => {
        const { projectRegistry, homeConversationCache } = useStore.getState()
        onTestFinished(() => { chats = []; useStore.setState({ projectRegistry, homeConversationCache }) })
        useStore.getState().hydrateProjectRegistry([{ directoryPath: '/work/app', displayName: 'app', isDefault: false, isFavorite: false, lastAccessedAt: null }])
        chats = [{ conversation_id: 'chat-a', project_path: '/work/app', title: 'chat-a', created_at: '', updated_at: '', revision: '1' }]
        pending = [question('chat-a', 'question-1')]
        render(<OverviewPanel />)
        await waitFor(() => expect(rows()).toEqual(['chat-a']))

        attentionDown = true
        act(() => { window.dispatchEvent(new Event('focus')) })
        expect(await screen.findByTestId('overview-needs-you-error')).toHaveTextContent('Couldn’t refresh')
        expect(rows()).toEqual(['chat-a']) // the last known item stays
        expect(screen.queryByTestId('overview-needs-you-empty')).toBeNull()

        attentionDown = false
        pending = []
        fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
        await waitFor(() => expect(screen.queryByTestId('overview-needs-you-error')).toBeNull())
        expect(screen.getByTestId('overview-needs-you-empty')).toHaveTextContent('Nothing is waiting on you.')
    })
})

it('shares the collaboration feeds with an expanded member’s focused graph', async () => {
    reset()
    const { projectRegistry, homeConversationCache } = useStore.getState()
    onTestFinished(() => {
        vi.restoreAllMocks()
        chats = []
        pending = []
        useStore.setState({ projectRegistry, homeConversationCache })
    })
    chats = ['curator', 'archivist'].map(id => ({
        conversation_id: id, project_path: '/gallery', title: id === 'archivist' ? 'New thread' : id, created_at: '', updated_at: '', revision: '1',
        running: true, needs_attention: id === 'curator',
    }))
    pending = [{ kind: 'user_request', id: 'q', conversation_id: 'curator', title: 'Prints', question: 'Approve the prints?', project_path: '/gallery', updated_at: '' }]
    const links = vi.spyOn(api, 'fetchPeerLinks').mockResolvedValue([{ source: 'curator', target: 'archivist', count: 1, last_at: '' }])
    const requests = vi.spyOn(api, 'fetchPeerRequests').mockResolvedValue([])
    useStore.getState().hydrateProjectRegistry([{ directoryPath: '/gallery', displayName: 'Gallery', isDefault: false, isFavorite: false, lastAccessedAt: null }])
    const { unmount } = render(<OverviewPanel />)
    const groups = within(await screen.findByTestId('overview-collaborations'))
    const working = within(screen.getByTestId('overview-running'))
    expect(working.getByRole('button', { name: /New thread.*Gallery/ })).toBeVisible()
    expect(working.queryByText('curator')).toBeNull()
    fireEvent.click(await groups.findByRole('button', { name: /curator.*1 needs you/ }))
    const reply = vi.fn()
    onTestFinished(registerInboxRequestOpener(reply))
    fireEvent.click(screen.getByTestId('overview-needs-you-item'))
    expect(reply).toHaveBeenCalledWith(pending[0])
    act(() => snoozeAttentionItem(pending[0]))
    expect(screen.queryByTestId('overview-needs-you-item')).toBeNull()
    fireEvent.click(groups.getByText(/Approve the prints/))
    expect(reply).toHaveBeenCalledTimes(2)
    act(() => unsnoozeAttentionItem(pending[0]))
    fireEvent.click(groups.getByRole('button', { name: 'Agent graph for New thread' }))
    expect(await screen.findByLabelText('Focus conversation')).toHaveValue('archivist')
    expect(chatListRequests).toEqual([null])
    expect(links).toHaveBeenCalledTimes(1)
    expect(requests).toHaveBeenCalledTimes(1)
    unmount()
})

describe('Overview last chat', () => {
    it('leads with the latest update, keeps the selected chat reachable and separates running chats', async () => {
        reset()
        const previous = useStore.getState()
        onTestFinished(() => { chats = []; useStore.setState(previous) })
        const path = '/work/notes'
        useStore.getState().hydrateProjectRegistry([{ directoryPath: path, displayName: 'Notes', isDefault: false, isFavorite: false, lastAccessedAt: null }])
        useStore.getState().setActiveProjectPath(path)
        useStore.getState().updateProjectSessionState(path, { conversationId: 'selected' })
        chats = ['selected', 'older', 'newer', 'running'].map((id, i) => ({
            conversation_id: id, title: id, project_path: path, created_at: '', updated_at: new Date(i * 60000).toISOString(),
            last_message_preview: 'Preview of ' + id, running: id === 'running', revision: '1',
        }))
        render(<OverviewPanel />)
        const recent = within(await screen.findByTestId('overview-last-chat'))
        expect(await recent.findByTestId('overview-last-chat-title')).toHaveTextContent('newer')
        expect(recent.getByTestId('overview-continue')).toHaveTextContent('Preview of newer')
        expect(recent.getByRole('button', { name: /selected.*Continue/ })).toBeVisible()
        expect(recent.queryByText('running')).toBeNull()
        expect(screen.getByTestId('overview-running-item')).toHaveTextContent('Preview of running')
    })

    it('says the chats could not load instead of "No chats yet", and loads them on Try again', async () => {
        reset()
        const initialCache = useStore.getState().homeConversationCache
        onTestFinished(() => useStore.setState({ homeConversationCache: initialCache }))
        chatsDown = true
        act(() => { useStore.getState().hydrateProjectRegistry([{ directoryPath: '/work/app', displayName: 'app', isDefault: false, isFavorite: false, lastAccessedAt: null }]) })
        render(<OverviewPanel />)
        expect(await screen.findByTestId('overview-chats-error')).toHaveTextContent('Couldn’t load your chats.')
        expect(screen.queryByText('No chats yet.')).toBeNull()

        chatsDown = false
        chats = [{ conversation_id: 'chat-1', project_path: '/work/app', title: 'Ship the fix', created_at: '', updated_at: new Date().toISOString(), revision: 1 }]
        fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
        await waitFor(() => expect(screen.getByTestId('overview-last-chat-title').textContent).toBe('Ship the fix'))
        expect(screen.queryByTestId('overview-chats-error')).toBeNull()
    })

    it('says the chats could not load when Spark is down before any project has loaded', async () => {
        reset()
        const initialRegistry = useStore.getState().projectRegistry
        onTestFinished(() => { chatsDown = false; useStore.setState({ projectRegistry: initialRegistry }) })
        act(() => { useStore.setState({ projectRegistry: {} }) })
        chatsDown = true
        render(<OverviewPanel />)
        expect(await screen.findByTestId('overview-chats-error')).toHaveTextContent('Couldn’t load your chats.')
        expect(screen.queryByText('Loading chats…')).toBeNull()
    })
})

describe('Overview last chat, before the projects list', () => {
    it('keeps loading, not "No chats yet", while chats wait on the projects they belong to', async () => {
        reset()
        const initialRegistry = useStore.getState().projectRegistry
        const initialCache = useStore.getState().homeConversationCache
        onTestFinished(() => { chats = []; useStore.setState({ projectRegistry: initialRegistry, homeConversationCache: initialCache }) })
        act(() => { useStore.setState({ projectRegistry: {} }) })
        chats = [{ conversation_id: 'chat-1', project_path: '/work/app', title: 'Ship the fix', created_at: '', updated_at: new Date().toISOString(), revision: 1 }]
        render(<OverviewPanel />)
        await waitFor(() => expect(Object.keys(useStore.getState().homeConversationCache.summariesByProjectPath)).toContain('/work/app'))
        expect(screen.getByText('Loading chats…')).toBeInTheDocument()
        expect(screen.queryByText('No chats yet.')).toBeNull()

        act(() => { useStore.getState().hydrateProjectRegistry([{ directoryPath: '/work/app', displayName: 'app', isDefault: false, isFavorite: false, lastAccessedAt: null }]) })
        await waitFor(() => expect(screen.getByTestId('overview-last-chat-title').textContent).toBe('Ship the fix'))
    })
})

describe('Overview needs you seen', () => {
    it('keeps shown attention seen when the Overview is left before attention loads', () => {
        window.localStorage.clear()
        const item = question('chat-a', 'question-1')
        markAttentionSeen([item])
        render(<OverviewPanel />).unmount()
        expect(hasUnread([item])).toBe(false)
    })
})

describe('Overview dot', () => {
    it('stays off while the Overview is open, and shows elsewhere for what it has not shown', () => {
        window.localStorage.clear()
        const item = question('chat-a', 'question-1')
        act(() => { useStore.getState().setViewMode('overview') })
        const { result, rerender } = renderHook(() => useOverviewUnread([item]))
        expect(result.current).toBe(false)
        act(() => { useStore.getState().setViewMode('home') })
        rerender()
        expect(result.current).toBe(true)
    })
})

const reset = () => {
    pending = []
    chats = []
    chatListRequests = []
    window.localStorage.clear()
}

describe('Overview on a fresh install', () => {
    it('offers Home immediately and keeps the optional project chooser available', async () => {
        reset()
        // Earlier tests leave chats in the shared thread-list cache.
        act(() => { useStore.setState({ homeConversationCache: useStore.getInitialState().homeConversationCache }) })
        const initialMode = useStore.getState().viewMode
        onTestFinished(() => useStore.setState({ viewMode: initialMode }))
        const onAddProject = vi.fn()
        window.addEventListener('spark:add-project', onAddProject)
        onTestFinished(() => window.removeEventListener('spark:add-project', onAddProject))
        render(<OverviewPanel />)

        expect(await screen.findByTestId('overview-get-started')).toHaveTextContent('Choose Home')
        expect(screen.getByTestId('overview-new-chat')).toBeVisible()
        expect(screen.queryByTestId('overview-needs-you-empty')).toBeNull()
        fireEvent.click(screen.getByRole('button', { name: 'Add a project' }))
        expect(useStore.getState().viewMode).toBe('home')
        expect(onAddProject).toHaveBeenCalledTimes(1)

    })
})
