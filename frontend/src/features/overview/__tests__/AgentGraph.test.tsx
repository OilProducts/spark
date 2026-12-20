import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, it, onTestFinished, vi } from 'vitest'
import * as api from '@/lib/api/conversationsApi'
import { resetActiveEnvironmentForTests } from '@/lib/activeEnvironment'
import { switchEnvironment } from '@/test/environments'
import { AgentGraph } from '../AgentGraph'
import { agentNetwork, agentsById, linkedAgentNetwork } from '../model/agentGraph'

function renderGraph() {
    const chats = ['editor', 'artist', 'guide'].map(id => ({
        conversation_id: id, title: id, created_by_conversation_id: id === 'editor' ? null : 'editor',
        project_path: '/museum', revision: '1', created_at: '', updated_at: '', inbox_paused: id === 'guide', running: id === 'artist',
    }))
    const agents = agentsById(chats)
    const retry = vi.fn()
    render(<AgentGraph conversationId="editor" data={{
        chats, network: agentNetwork(agents, []), links: [], error: false, requestsFailed: false,
        requestsLoading: false, loaded: true, failed: false, retry, unavailable: [], machinesLoading: false,
    }} />)
    return retry
}

it('changes only explicitly chosen chats, reports partial failure and supports resuming', async () => {
    onTestFinished(() => vi.restoreAllMocks())
    const put = vi.spyOn(api, 'setInboxPaused').mockImplementation(async id => {
        if (id === 'artist') throw new Error('Chat unavailable')
    })
    const user = userEvent.setup()
    const refresh = renderGraph()
    await user.click(screen.getByRole('button', { name: 'Agent graph for editor' }))
    await user.click(screen.getByRole('button', { name: 'List' }))
    expect(screen.getByText('Inbox paused')).toBeVisible()
    await user.click(screen.getByRole('button', { name: 'Chat controls' }))
    const menu = within(screen.getByRole('dialog', { name: 'Chat controls' }))
    expect(menu.getAllByRole('checkbox')).toHaveLength(3)
    expect(menu.getByRole('button', { name: 'Pause (0)' })).toBeDisabled()
    menu.getByRole('checkbox', { name: /editor/ }).focus()
    await user.keyboard(' ')
    await user.click(menu.getByRole('checkbox', { name: /artist/ }))
    await user.click(menu.getByRole('button', { name: 'Pause (2)' }))
    expect(put).toHaveBeenCalledTimes(2)
    expect(put).toHaveBeenCalledWith('editor', true)
    expect(put).toHaveBeenCalledWith('artist', true)
    expect(menu.getByRole('status')).toHaveTextContent('Paused delivery for 1 of 2')
    expect(menu.getByRole('alert')).toHaveTextContent(/artist.*Chat unavailable/)
    expect(refresh).toHaveBeenCalledTimes(1)
    await user.click(menu.getByRole('checkbox', { name: /guide/ }))
    await user.click(menu.getByRole('button', { name: 'Resume (1)' }))
    expect(put).toHaveBeenLastCalledWith('guide', false)
    expect(menu.queryByRole('alert')).toBeNull()
    await user.keyboard('{Escape}')
})

it('confirms interruption of selected working chats and reports a declined stop', async () => {
    onTestFinished(() => vi.restoreAllMocks())
    const stop = vi.spyOn(api, 'interruptConversationTurnValidated').mockResolvedValue(false)
    const user = userEvent.setup()
    renderGraph()
    await user.click(screen.getByRole('button', { name: 'Agent graph for editor' }))
    await user.click(screen.getByRole('button', { name: 'Chat controls' }))
    const menu = within(screen.getByRole('dialog', { name: 'Chat controls' }))
    await user.click(menu.getByRole('checkbox', { name: /editor/ }))
    await user.click(menu.getByRole('checkbox', { name: /artist/ }))
    await user.click(menu.getByRole('button', { name: 'Interrupt (1)' }))
    expect(stop).not.toHaveBeenCalled()
    await user.click(menu.getByRole('button', { name: 'Confirm interrupt' }))
    expect(stop).toHaveBeenCalledTimes(1)
    expect(stop).toHaveBeenCalledWith('artist', '/museum', null)
    expect(menu.getByRole('alert')).toHaveTextContent(/artist.*does not support Stop/)
})

it('shows a one-way sender without offering local controls, and respects a known deletion', async () => {
    const chats = [{ conversation_id: 'same', project_path: '/museum', title: 'Local chat', created_at: '', updated_at: '', revision: '1' }]
    const links = [{ source: 'same', target: 'same', last_at: '2026-12-19T00:00:00Z', count: 1,
        source_environment_id: 'desk', source_environment_label: 'Desk', source_handle: 'amber-fox' }]
    const active = { chats, links, requests: [] }
    const network = linkedAgentNetwork('local', active, [], [])
    const user = userEvent.setup()
    render(<AgentGraph conversationId="same" data={{
        chats, network, links, error: false, requestsFailed: false, requestsLoading: false, loaded: true, failed: false,
        retry: vi.fn(), unavailable: [], machinesLoading: false,
    }} />)
    await user.click(screen.getByRole('button', { name: 'Agent graph for Local chat' }))
    await user.click(screen.getByRole('button', { name: 'List' }))
    expect(screen.getByRole('button', { name: /amber-fox.*Unavailable.*Desk/ })).toBeDisabled()
    await user.click(screen.getByRole('button', { name: 'Chat controls' }))
    const menu = within(screen.getByRole('dialog', { name: 'Chat controls' }))
    expect(menu.getAllByRole('checkbox')).toHaveLength(1)
    expect(menu.getByRole('checkbox', { name: /Local chat/ })).toBeVisible()
    const deleted = linkedAgentNetwork('local', active, [{ environmentId: 'desk', label: 'Desk', chats: [], links: [], requests: [] }], [])
    expect(deleted.groups).toEqual([])
})

it('keeps delivery read-only for linked environments', async () => {
    onTestFinished(resetActiveEnvironmentForTests)
    await switchEnvironment('env-other')
    renderGraph()
    await userEvent.click(screen.getByRole('button', { name: 'Agent graph for editor' }))
    expect(screen.getByLabelText('Focus conversation')).toHaveValue('editor')
    expect(screen.queryByRole('button', { name: 'Chat controls' })).toBeNull()
})

it('supports controlled open state without rendering a trigger button', async () => {
    const chats = [{
        conversation_id: 'solo', title: 'Solo chat', created_by_conversation_id: null,
        project_path: '/museum', revision: '1', created_at: '', updated_at: '', inbox_paused: false, running: false,
    }]
    const onOpenChange = vi.fn()
    render(<AgentGraph
        conversationId="solo"
        open
        onOpenChange={onOpenChange}
        showTrigger={false}
        data={{
            chats, network: agentNetwork(agentsById(chats), []), links: [], error: false, requestsFailed: false,
            requestsLoading: false, loaded: true, failed: false, retry: vi.fn(), unavailable: [], machinesLoading: false,
        }}
    />)
    expect(screen.queryByRole('button', { name: /Agent graph/ })).toBeNull()
    expect(screen.getByRole('dialog', { name: 'Agent graph' })).toBeVisible()
    expect(screen.getByLabelText('Focus conversation')).toHaveValue('solo')
    await userEvent.keyboard('{Escape}')
    expect(onOpenChange).toHaveBeenCalledWith(false)
})
