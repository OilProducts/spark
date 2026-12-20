import { useState, type ComponentType, type PropsWithChildren } from 'react'
import { fireEvent, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, it, vi } from 'vitest'
import { SubagentThreads } from '@/components/app/transcript/SubagentThreads'
import { ChatPane } from '../components/ChatPane'
import { useScrollFollow } from '../hooks/useScrollFollow'
import { slashCommands } from '../model/slashCommands'

function setup(wrapper?: ComponentType<PropsWithChildren>) {
    const submit = vi.fn()
    function Chat() {
        const [draft, setDraft] = useState('')
        return <ChatPane follow={useScrollFollow(null, false)} scrolls hasContent={false} composer={{
            draft, onDraftChange: setDraft, placeholder: 'Reply', inputDisabled: false, sendDisabled: false, sendLabel: 'Send',
            onSubmit: () => { submit(draft); setDraft(draft === '/help' || draft === '/' ? '/' : '') },
        }}>{null}</ChatPane>
    }
    render(<Chat />, { wrapper })
    return {
        user: userEvent.setup(), submit,
        input: screen.getByRole('textbox', { name: 'Message' }),
        button: screen.getByRole('button', { name: 'Slash commands' }),
    }
}

it('opens from the toolbar, describes all commands, and inserts a choice without sending', async () => {
    const { user, input, button, submit } = setup()
    await user.click(button)
    expect(input).toHaveFocus()
    expect(input).toHaveValue('/')
    const list = screen.getByRole('listbox', { name: 'Slash commands' })
    expect(input).toHaveAttribute('aria-controls', list.id)
    const options = within(list).getAllByRole('option')
    expect(options).toHaveLength(slashCommands.length)
    slashCommands.forEach((command, index) => {
        expect(options[index]).toHaveTextContent(command.usage)
        expect(options[index]).toHaveTextContent(command.description)
    })
    await user.click(within(list).getByRole('option', { name: /\/swarm/ }))
    expect(input).toHaveValue('/swarm ')
    expect(input).toHaveFocus()
    expect(screen.queryByRole('listbox')).toBeNull()
    expect(submit).not.toHaveBeenCalled()
    await user.keyboard('Organize a concert{Enter}')
    expect(submit).toHaveBeenCalledWith('/swarm Organize a concert')
})

it('filters prefixes, wraps selection, and keeps Enter completion separate from running a command', async () => {
    const { user, input, submit } = setup()
    await user.type(input, '/re')
    const choices = screen.getAllByRole('option')
    expect(choices.length).toBeGreaterThan(1)
    for (const choice of choices) expect(choice).toHaveTextContent(/^\/re/)
    expect(input).toHaveAttribute('aria-activedescendant', choices[0].id)
    await user.keyboard('{ArrowUp}')
    expect(choices.at(-1)).toHaveAttribute('aria-selected', 'true')
    await user.keyboard('{ArrowDown}')
    expect(choices[0]).toHaveAttribute('aria-selected', 'true')
    await user.keyboard('name{Enter}')
    expect(input).toHaveValue('/rename ')
    fireEvent.keyDown(input, { key: 'Enter', repeat: true })
    expect(submit).not.toHaveBeenCalled()
    await user.keyboard('Summer festival{Enter}')
    expect(submit).toHaveBeenCalledWith('/rename Summer festival')
})

it('Tab completes app actions, then Enter runs the exact draft and /help reopens the list', async () => {
    const { user, input, submit } = setup()
    await user.type(input, '/he{Tab}')
    expect(input).toHaveFocus()
    expect(input).toHaveValue('/help')
    expect(submit).not.toHaveBeenCalled()
    expect(screen.queryByRole('listbox')).toBeNull()
    await user.keyboard('{Enter}')
    expect(submit).toHaveBeenCalledWith('/help')
    expect(screen.getByRole('listbox')).toBeVisible()
    await user.keyboard('{Escape}{Enter}')
    expect(screen.getByRole('listbox')).toBeVisible()
    await user.keyboard('model{Enter}')
    expect(submit).toHaveBeenCalledWith('/model')
})

it('dismisses with Escape or blur, reopens on demand and leaves ordinary drafts and paths alone', async () => {
    const { user, input, button, submit } = setup()
    await user.type(input, '/sw{Escape}')
    expect(screen.queryByRole('listbox')).toBeNull()
    expect(input).toHaveValue('/sw')
    await user.click(button)
    expect(screen.getByRole('listbox')).toBeVisible()
    await user.click(document.body)
    expect(screen.queryByRole('listbox')).toBeNull()
    for (const draft of ['/new/gallery', '/etc', 'See /plan', '/swarm concert']) {
        await user.clear(input)
        await user.type(input, draft)
        expect(screen.queryByRole('listbox')).toBeNull()
        expect(button).toBeDisabled()
        await user.keyboard('{Enter}')
        expect(submit).toHaveBeenLastCalledWith(draft)
    }
})

it('leaves IME keys and Shift+Enter to the textarea', async () => {
    const { user, input, submit } = setup()
    await user.type(input, '/mo')
    fireEvent.compositionStart(input)
    expect(screen.queryByRole('listbox')).toBeNull()
    fireEvent.keyDown(input, { key: 'Enter' })
    fireEvent.compositionEnd(input)
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true })
    fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 })
    expect(input).toHaveValue('/mo')
    await user.keyboard('{Shift>}{Enter}{/Shift}')
    expect(input).toHaveValue('/mo\n')
    expect(submit).not.toHaveBeenCalled()
})

it('uses the first Escape for suggestions and the next for the split transcript', async () => {
    const { user, input } = setup(({ children }) => (
        <SubagentThreads testIdPrefix="t" showThinking={false} formatTimestamp={() => ''} entries={[{
            id: 'entry', kind: 'tool_call', role: 'system', timestamp: '2026-10-01T10:00:00Z',
            toolCall: { id: 'one', kind: 'subagent', title: 'Research', status: 'running', command: null, filePaths: [] },
        }]}>{children}</SubagentThreads>
    ))
    await user.click(screen.getByTestId('t-subagent-tab-one'))
    await user.click(screen.getByTestId('t-subagent-split-toggle'))
    await user.type(input, '/')
    expect(screen.getByRole('listbox')).toBeVisible()
    await user.keyboard('{Escape}')
    expect(screen.queryByRole('listbox')).toBeNull()
    expect(screen.getByTestId('t-subagent-view')).toHaveAttribute('data-split', 'true')
    await user.keyboard('{Escape}')
    expect(screen.queryByTestId('t-subagent-view')).toBeNull()
})
