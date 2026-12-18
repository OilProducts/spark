import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ActivityBar } from '../ActivityBar'
import {
    clearAllUserRequestDrafts,
    openAttentionItem,
    readUserRequestDraft,
    refreshAttention,
    resetAttentionState,
    snoozeAttentionItem,
} from '../useAttention'
import type { AttentionItem } from '@/lib/api/attentionApi'
import { resetActiveEnvironmentForTests } from '@/lib/activeEnvironment'
import { useStore } from '@/store'
import { deferred, switchEnvironment } from '@/test/environments'

const json = (payload: unknown, status = 200) =>
    new Response(JSON.stringify(payload), { status, headers: { 'Content-Type': 'application/json' } })

const userRequest = (overrides: Partial<AttentionItem> = {}): AttentionItem => ({
    kind: 'user_request',
    id: 'request-1',
    title: 'final-echo',
    question: 'Approve the launch date?',
    project_path: '/work/app',
    conversation_id: 'conv-1',
    conversation_handle: 'final-echo',
    updated_at: '2026-12-18T10:00:00Z',
    ...overrides,
})

let pendingItems: AttentionItem[] = []
let failAttention = false
let postedAnswers: Array<{ url: string; body: unknown }> = []
let answerHandler: (url: string, body: unknown) => Promise<Response> | Response = () =>
    json({ id: 'request-1', status: 'resolved', version: 2 })

beforeEach(() => {
    window.localStorage.clear()
    resetActiveEnvironmentForTests()
    resetAttentionState()
    clearAllUserRequestDrafts()
    useStore.setState(useStore.getInitialState(), true)
    useStore.getState().setViewMode('home')
    useStore.getState().hydrateProjectRegistry([
        { directoryPath: '/work/app', displayName: 'app', isDefault: false, isFavorite: false, lastAccessedAt: null },
    ])
    pendingItems = []
    failAttention = false
    postedAnswers = []
    answerHandler = () => json({ id: 'request-1', status: 'resolved', version: 2 })

    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input)
        const method = init?.method ?? 'GET'
        if (url.endsWith('/workspace/api/attention')) {
            if (failAttention) return json({ error: 'Attention unavailable' }, 503)
            return json({ items: pendingItems })
        }
        if (method === 'POST' && url.includes('/workspace/api/conversation-requests/')) {
            const body = typeof init?.body === 'string' ? JSON.parse(init.body) : init?.body
            postedAnswers.push({ url, body })
            return answerHandler(url, body)
        }
        return json({})
    }))
})

afterEach(() => {
    resetAttentionState()
    clearAllUserRequestDrafts()
    resetActiveEnvironmentForTests()
    window.localStorage.clear()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
})

describe('Inbox human requests', () => {
    it('answers a user_request inline, prevents accidental Enter submit, preserves draft on error, and refreshes on success', async () => {
        const user = userEvent.setup()
        const req = userRequest()
        pendingItems = [req]

        render(<ActivityBar />)
        const bell = screen.getByTestId('attention-bell')
        await waitFor(() => expect(screen.getByTestId('attention-bell-count')).toHaveTextContent('1'))

        await user.click(bell)
        expect(screen.getByTestId('attention-bell-item')).toHaveTextContent('Request for you')
        expect(screen.getByTestId('attention-bell-item')).toHaveTextContent('final-echo')
        expect(screen.getByTestId('attention-bell-item')).toHaveTextContent('Approve the launch date?')

        await user.click(screen.getByTestId('attention-bell-reply'))
        const input = screen.getByTestId('user-request-reply-input')
        expect(input).toHaveFocus()
        expect(screen.getByTestId('user-request-reply-submit')).toBeDisabled()

        // Plain Enter inserts a newline instead of submitting accidentally.
        await user.type(input, 'Line one{Enter}Line two')
        expect(postedAnswers).toHaveLength(0)
        expect(input).toHaveValue('Line one\nLine two')
        expect(screen.getByTestId('user-request-reply-submit')).toBeEnabled()

        // Server failure keeps the draft intact and shows the error.
        answerHandler = () => json({ error: 'Conflict: already handled' }, 409)
        await user.click(screen.getByTestId('user-request-reply-submit'))
        expect(await screen.findByTestId('user-request-reply-error')).toHaveTextContent('Conflict: already handled')
        expect(screen.getByTestId('user-request-reply-input')).toHaveValue('Line one\nLine two')
        expect(readUserRequestDraft(req.id, null)).toBe('Line one\nLine two')

        // Closing and reopening preserves the unsent draft; Escape closes reply without closing the Inbox.
        await user.keyboard('{Escape}')
        expect(screen.queryByTestId('user-request-reply-form')).toBeNull()
        expect(screen.getByTestId('attention-bell-list')).toBeVisible()
        await user.click(screen.getByTestId('attention-bell-reply'))
        expect(screen.getByTestId('user-request-reply-input')).toHaveValue('Line one\nLine two')

        // Submitting with Ctrl+Enter resolves the request, clears the draft, and refreshes attention.
        const inFlight = deferred<Response>()
        answerHandler = () => inFlight.promise
        await user.keyboard('{Control>}{Enter}{/Control}')
        await waitFor(() => expect(postedAnswers).toHaveLength(2))
        // Repeated submit attempts while in flight are ignored.
        fireEvent.submit(screen.getByTestId('user-request-reply-form'))
        expect(postedAnswers).toHaveLength(2)
        expect(postedAnswers[1]).toEqual({
            url: '/workspace/api/conversation-requests/request-1',
            body: {
                conversation_handle: 'user',
                status: 'resolved',
                message: 'Line one\nLine two',
            },
        })

        pendingItems = []
        inFlight.resolve(json({ id: req.id, status: 'resolved', version: 2 }))
        await waitFor(() => expect(screen.queryByTestId('attention-bell-item')).toBeNull())
        expect(readUserRequestDraft(req.id, null)).toBe('')
        expect(screen.getByText('Nothing is waiting on you.')).toBeVisible()
    })

    it('restricts answering to LocalOwner and isolates drafts across environments', async () => {
        const user = userEvent.setup()
        pendingItems = [userRequest()]

        render(<ActivityBar />)
        await waitFor(() => expect(screen.getByTestId('attention-bell-count')).toHaveTextContent('1'))
        await user.click(screen.getByTestId('attention-bell'))
        await user.click(screen.getByTestId('attention-bell-reply'))
        await user.type(screen.getByTestId('user-request-reply-input'), 'Local draft')

        await switchEnvironment('env-remote')
        act(() => {
            resetAttentionState()
            refreshAttention()
        })
        await waitFor(() => expect(screen.getByTestId('attention-bell-remote-readonly')).toBeVisible())
        expect(screen.queryByTestId('attention-bell-reply')).toBeNull()
        expect(screen.queryByTestId('user-request-reply-form')).toBeNull()
        expect(postedAnswers).toHaveLength(0)

        // Switching back to local restores LocalOwner reply capability and the local draft.
        await switchEnvironment(null)
        act(() => {
            resetAttentionState()
            refreshAttention()
        })
        await waitFor(() => expect(screen.getByTestId('attention-bell-reply')).toBeVisible())
        await user.click(screen.getByTestId('attention-bell-reply'))
        expect(screen.getByTestId('user-request-reply-input')).toHaveValue('Local draft')
    })

    it('opens mission and chat/role user requests to their source views and lets Overview open the Inbox reply form', async () => {
        const user = userEvent.setup()
        const chatReq = userRequest({ id: 'req-chat', title: 'helper', conversation_id: 'conv-role', conversation_kind: 'role' })
        const missionReq = userRequest({ id: 'req-mission', title: 'ship-mission', conversation_id: 'conv-m1', mission_id: 'mission-1' })
        const boardMissionReq = userRequest({ id: 'req-board', title: 'board-mission', conversation_id: 'conv-m2' })
        useStore.setState({
            missionBoard: [{
                id: 'mission-2',
                project_path: '/work/app',
                conversation_id: 'conv-m2',
                status: 'running',
                fields: { title: 'Board mission', archived: false },
            } as never],
        })
        pendingItems = [chatReq, missionReq, boardMissionReq]

        render(<ActivityBar />)
        await waitFor(() => expect(screen.getByTestId('attention-bell-count')).toHaveTextContent('3'))

        // Calling openAttentionItem (as Overview's Needs you does) opens Inbox and focuses the reply input, even if snoozed.
        act(() => snoozeAttentionItem(chatReq))
        await waitFor(() => expect(screen.getByTestId('attention-bell-count')).toHaveTextContent('2'))
        act(() => openAttentionItem(chatReq))
        expect(await screen.findByTestId('user-request-reply-input')).toHaveFocus()
        expect(screen.getByTestId('attention-bell-snoozed-list')).toBeVisible()

        // Explicit Open on a role/chat request opens Chats on that conversation.
        const openButtons = screen.getAllByTestId('attention-bell-open')
        await user.click(openButtons[0])
        expect(useStore.getState().viewMode).toBe('missions')
        expect(useStore.getState().selectedMission).toEqual({ id: 'mission-1', projectPath: '/work/app' })

        // Board-matched mission request opens Missions even without wire mission_id.
        await user.click(screen.getByTestId('attention-bell'))
        await user.click(screen.getAllByTestId('attention-bell-open')[1])
        expect(useStore.getState().viewMode).toBe('missions')
        expect(useStore.getState().selectedMission).toEqual({ id: 'mission-2', projectPath: '/work/app' })

        // Role request opens Chats on its conversation.
        await user.click(screen.getByTestId('attention-bell'))
        await user.click(screen.getAllByTestId('attention-bell-open')[2])
        expect(useStore.getState().viewMode).toBe('home')
        expect(useStore.getState().projectSessionsByPath['/work/app']?.conversationId).toBe('conv-role')
    })

    it('supports reversible per-environment snoozing, clears overview unread dot, resurfaces newer questions, and keeps failures distinguishable', async () => {
        const user = userEvent.setup()
        const req = userRequest({ updated_at: '2026-12-18T10:00:00Z' })
        pendingItems = [req]

        render(<ActivityBar />)
        await waitFor(() => expect(screen.getByTestId('attention-bell-count')).toHaveTextContent('1'))
        // Overview dot lights up for a new unread request while on Chats view.
        expect(screen.getByTestId('activity-overview-dot')).toHaveAttribute('data-dot', 'unread')

        await user.click(screen.getByTestId('attention-bell'))
        await user.click(screen.getByTestId('attention-bell-snooze'))

        // Snoozing clears active count & overview dot, but never implies completion.
        expect(screen.queryByTestId('attention-bell-count')).toBeNull()
        expect(screen.queryByTestId('activity-overview-dot')).toBeNull()
        expect(screen.getByTestId('attention-bell')).toHaveAccessibleName('Inbox: 1 snoozed item still waiting on you')
        expect(screen.getByTestId('attention-bell-all-snoozed')).toHaveTextContent('1 waiting item is snoozed.')
        expect(screen.queryByText('Nothing is waiting on you.')).toBeNull()

        // Failed refresh stays clearly distinguishable even while all known items are snoozed.
        failAttention = true
        act(() => refreshAttention())
        await waitFor(() => expect(screen.getByTestId('attention-bell-failed')).toBeVisible())
        expect(screen.getByTestId('attention-bell')).toHaveAccessibleName('Inbox: could not check what is waiting on you')
        expect(screen.getByTestId('attention-bell-error')).toHaveTextContent('Couldn’t refresh; this list may be out of date.')
        failAttention = false
        await user.click(screen.getByRole('button', { name: 'Try again' }))
        await waitFor(() => expect(screen.queryByTestId('attention-bell-error')).toBeNull())
        expect(screen.queryByTestId('attention-bell-failed')).toBeNull()

        // Showing snoozed and unsnoozing restores the item.
        await user.click(screen.getByTestId('attention-bell-snoozed-toggle'))
        expect(screen.getByTestId('attention-bell-snoozed-list')).toBeVisible()
        await user.click(screen.getByTestId('attention-bell-unsnooze'))
        expect(screen.getByTestId('attention-bell-count')).toHaveTextContent('1')
        expect(screen.getByTestId('activity-overview-dot')).toHaveAttribute('data-dot', 'unread')

        // Re-snooze in local, then verify remote environment is unaffected (browser-local per environment).
        await user.click(screen.getByTestId('attention-bell-snooze'))
        expect(screen.queryByTestId('attention-bell-count')).toBeNull()

        await switchEnvironment('env-remote')
        act(() => {
            resetAttentionState()
            refreshAttention()
        })
        await waitFor(() => expect(screen.getByTestId('attention-bell-count')).toHaveTextContent('1'))

        // Back in local, it is still snoozed until a newer updated_at arrives (new question resurfaces).
        await switchEnvironment(null)
        act(() => {
            resetAttentionState()
            refreshAttention()
        })
        await waitFor(() => expect(screen.getByTestId('attention-bell-all-snoozed')).toBeVisible())

        pendingItems = [userRequest({ updated_at: '2026-12-18T10:05:00Z', question: 'Follow-up question?' })]
        act(() => refreshAttention())
        await waitFor(() => expect(screen.getByTestId('attention-bell-count')).toHaveTextContent('1'))
        expect(screen.getByTestId('attention-bell-item')).toHaveTextContent('Follow-up question?')
        expect(screen.getByTestId('activity-overview-dot')).toHaveAttribute('data-dot', 'unread')
    })
})
