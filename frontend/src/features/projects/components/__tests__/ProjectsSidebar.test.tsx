import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, it, vi } from 'vitest'

import { useStore } from '@/store'
import { markChatRead } from '../../model/chatReadState'
import type { ProjectConversationSummary } from '../../model/types'
import { ProjectsSidebar } from '../ProjectsSidebar'

const PROJECT = '/tmp/status-project'
const later = new Date(Date.now() + 60_000).toISOString()
const chat = (id: string, overrides: Partial<ProjectConversationSummary> = {}): ProjectConversationSummary => ({
    conversation_id: id,
    conversation_handle: `${id}-handle`,
    project_path: PROJECT,
    title: id,
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
    revision: '1',
    ...overrides,
})

function sidebar(chats: ProjectConversationSummary[], activeConversationId: string | null) {
    return (
        <ProjectsSidebar
            activeProjectPath={PROJECT}
            activeConversationId={activeConversationId}
            conversationSummariesByProjectPath={{ [PROJECT]: chats }}
            conversationSummariesStatusByProjectPath={{ [PROJECT]: 'ready' }}
            pendingDeleteConversationId={null}
            onCreateConversationThread={() => {}}
            onSelectConversationThread={() => {}}
            onDeleteConversationThread={() => {}}
            formatConversationAgeShort={() => '2h'}
        />
    )
}

function renderSidebar(chats: ProjectConversationSummary[], activeConversationId: string | null) {
    return render(sidebar(chats, activeConversationId))
}

const row = (id: string) => document.querySelector<HTMLElement>(`[data-testid="chats-chat-row"][data-conversation-id="${id}"]`)!

it('pages through large projects and searches beyond the visible chats', async () => {
    const user = userEvent.setup()
    useStore.getState().registerProject(PROJECT)
    renderSidebar([
        ...Array.from({ length: 45 }, (_, index) => chat(`chat-${index}`, { created_at: `2026-02-01T00:00:${54 - index}Z` })),
        chat('archive', { conversation_handle: 'blue-hawk', last_message_preview: 'An **older** reply' }),
    ], 'chat-0')

    const rows = () => screen.getAllByTestId('chats-chat-row')
    expect(rows()).toHaveLength(5)
    screen.getByTestId('chats-project-more').focus()
    await user.keyboard('{Enter}')
    expect(rows()).toHaveLength(25)
    const search = screen.getByRole('searchbox')
    expect(search).toHaveFocus()
    await user.click(screen.getByTestId('chats-project-more'))
    expect(rows()).toHaveLength(45)
    expect(row('chat-25')).toHaveFocus()
    expect(row('archive')).toBeNull()
    for (const query of ['ARCHIVE', 'blue-hawk', 'older reply']) {
        await user.clear(search)
        await user.type(search, query)
        expect(rows()).toHaveLength(1)
        expect(row('archive')).toBeVisible()
    }
    await user.type(search, 'x')
    expect(screen.getByText('No matching chats')).toBeVisible()
    await user.keyboard('{Escape}')
    expect(rows()).toHaveLength(25)
    await user.keyboard('{Escape}')
    expect(rows()).toHaveLength(5)
    expect(search).not.toBeInTheDocument()
    expect(screen.getByTestId('chats-project-more')).toHaveFocus()
})

it('marks each chat as waiting on you, working, unread or read, and reads the open one', () => {
    useStore.getState().registerProject(PROJECT)
    useStore.getState().setViewMode('home')
    markChatRead('read', '1')
    markChatRead('unread', '1')
    const chats = [
        chat('waiting', { needs_attention: true }),
        chat('working', { running: true }),
        chat('unread', { revision: '4' }),
        chat('read'),
        chat('fresh', { updated_at: later }),
    ]
    const { rerender } = renderSidebar(chats, null)

    expect(row('waiting')).toHaveAttribute('data-chat-status', 'needs-you')
    expect(screen.getByText('Needs you')).toBeInTheDocument()
    expect(row('working')).toHaveAttribute('data-chat-status', 'working')
    expect(screen.getByText('Working…')).toBeInTheDocument()
    expect(row('unread')).toHaveAttribute('data-chat-status', 'unread')
    expect(row('unread')).toHaveAccessibleDescription(/^Unread ·\s*unread-handle · 2h$/)
    expect(row('read')).toHaveAttribute('data-chat-status', 'read')
    // A chat that changed after tracking began, never opened here, is new to you.
    expect(row('fresh')).toHaveAttribute('data-chat-status', 'unread')

    // Opening a chat reads it.
    rerender(sidebar(chats, 'unread'))
    expect(row('unread')).toHaveAttribute('data-chat-status', 'read')
})

it('leaves the open chat unread while another view is showing', () => {
    useStore.getState().registerProject(PROJECT)
    useStore.getState().setViewMode('runs')
    markChatRead('open', '1')
    renderSidebar([chat('open', { revision: '3' })], 'open')
    expect(row('open')).toHaveAttribute('data-chat-status', 'unread')
})

const order = () => screen.getAllByTestId('chats-chat-row').map(node => node.dataset.conversationId)

it('keeps five roots steady through a burst, updates the disclosure and follows direct sends', async () => {
    const user = userEvent.setup()
    useStore.getState().registerProject(PROJECT)
    const main = ['a', 'b', 'c', 'd', 'e'].map(id => chat(id))
    const { rerender } = renderSidebar(main, 'a')
    const workers = ['r1', 'r2', 'r3', 'r4'].map(id => chat(id, { running: true, created_by_conversation_id: 'a' }))
    rerender(sidebar([...workers, ...main], 'a'))
    expect(order()).toEqual(['a', 'b', 'c', 'd', 'e'])
    await user.click(screen.getByRole('button', { name: 'Show agents for a, 4 working' }))
    const expanded = ['a', 'r1', 'r2', 'r3', 'r4', 'b', 'c', 'd', 'e']
    expect(order()).toEqual(expanded)
    const idle = workers.reverse().map(worker => ({ ...worker, running: false, updated_at: later }))
    rerender(sidebar([...main.slice().reverse(), ...idle], 'a'))
    expect(order()).toEqual(expanded)
    await user.click(screen.getByRole('button', { name: 'Hide agents for a, 4 agents' }))
    rerender(sidebar([...main.slice(0, 4), chat('e', { last_user_activity_at: '2026-01-01T00:00:00.123456789Z' }), ...idle], 'a'))
    expect(order()).toEqual(['e', 'a', 'b', 'c', 'd'])
})

it('keeps a selected descendant visible, signals hidden questions and searches all agents', async () => {
    const user = userEvent.setup()
    useStore.getState().registerProject(PROJECT)
    useStore.getState().setViewMode('home')
    const chats = [
        ...['a', 'b', 'c', 'd', 'e', 'leader'].map(id => chat(id)),
        chat('agent', { created_by_conversation_id: 'leader' }),
        chat('review', { created_by_conversation_id: 'agent', needs_attention: true }),
    ]
    const { rerender } = renderSidebar(chats, 'a')
    expect(screen.getByTestId('chats-project-more')).toHaveTextContent('Needs you')
    rerender(sidebar(chats, 'review'))
    expect(order()).toEqual(['a', 'b', 'c', 'd', 'e', 'leader', 'review'])
    expect(row('review')).toHaveAttribute('aria-current', 'true')
    expect(screen.getByRole('button', { name: 'Show agents for leader, 1 needs you' })).toBeVisible()
    expect(row('agent')).toBeNull()
    await user.click(screen.getByTestId('chats-project-more'))
    await user.type(screen.getByRole('searchbox'), 'agent-handle')
    expect(order()).toEqual(['agent'])
    await user.keyboard('{Escape}{Escape}')
    expect(row('review')).toBeVisible()
    rerender(sidebar(chats.slice(1, 5).concat(chats.slice(6)), null))
    expect(row('agent')).toBeVisible()
    expect(screen.getByRole('button', { name: 'Show agents for agent, 1 needs you' })).toBeVisible()
})

it('lets earlier agents be opened without crowding out the latest four', async () => {
    const user = userEvent.setup()
    useStore.getState().registerProject(PROJECT)
    renderSidebar([chat('parent'), ...['a', 'b', 'c', 'd', 'e'].map(id => chat(id, { created_by_conversation_id: 'parent' }))], null)
    await user.click(screen.getByRole('button', { name: 'Show agents for parent, 5 agents' }))
    expect(order()).toEqual(['parent', 'b', 'c', 'd', 'e'])
    await user.click(screen.getByRole('button', { name: '1 earlier agent' }))
    expect(row('a')).toHaveFocus()
    expect(order()).toEqual(['parent', 'a', 'b', 'c', 'd', 'e'])
})

it('signals an Inbox request from a folded agent even with the project closed', async () => {
    const user = userEvent.setup()
    useStore.getState().registerProject(PROJECT)
    vi.stubGlobal('fetch', async () => Response.json({ items: [
        { kind: 'user_request', id: 'question', conversation_id: 'reviewer', project_path: PROJECT },
    ] }))
    try {
        renderSidebar([chat('lead'), chat('reviewer', { created_by_conversation_id: 'lead' })], null)
        expect(await screen.findByRole('button', { name: 'Show agents for lead, 1 needs you' })).toBeVisible()
        await user.click(screen.getByTestId('chats-project-toggle'))
        expect(screen.getByText('Needs you')).toBeVisible()
    } finally {
        vi.unstubAllGlobals()
    }
})
