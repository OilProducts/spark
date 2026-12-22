import { useState, type ComponentType, type PropsWithChildren } from 'react'
import { act, fireEvent, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { SubagentThreads } from '@/components/app/transcript/SubagentThreads'
import { ChatPane } from '../components/ChatPane'
import { useScrollFollow } from '../hooks/useScrollFollow'
import { deferred, switchEnvironment } from '@/test/environments'
import { slashCommands } from '../model/slashCommands'

function setup(wrapper?: ComponentType<PropsWithChildren>) {
    const submit = vi.fn()
    function Chat({ scope = 'first' }: { scope?: string }) {
        const [draft, setDraft] = useState('')
        return <ChatPane follow={useScrollFollow(null, false)} scrolls hasContent={false} composer={{
            dictationScope: scope, draft, onDraftChange: setDraft, placeholder: 'Reply', inputDisabled: false, sendDisabled: false, sendLabel: 'Send',
            onSubmit: () => { submit(draft); setDraft(draft === '/help' || draft === '/' ? '/' : '') },
        }}>{null}</ChatPane>
    }
    const view = render(<Chat />, { wrapper })
    return {
        user: userEvent.setup(), submit, unmount: view.unmount,
        switchChat: (scope: string) => view.rerender(<Chat scope={scope} />),
        input: screen.getByRole<HTMLTextAreaElement>('textbox', { name: 'Message' }),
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

afterEach(() => {
    delete window.__TAURI__
    vi.useRealTimers()
})

const mic = () => screen.getByRole('button', { name: 'Start dictation' })
const stop = () => screen.getByRole('button', { name: 'Stop dictation' })
function desktop() {
    const invoke = vi.fn().mockResolvedValue(true)
    window.__TAURI__ = { core: { invoke } }
    const chat = setup()
    // jsdom has no layout. A hidden composer returns the original empty list.
    const layout = vi.spyOn(chat.input, 'getClientRects').mockReturnValue([new DOMRect()] as unknown as DOMRectList)
    return { ...chat, invoke, layout }
}

it('leaves dictation out of browser chats', () => {
    setup()
    expect(screen.queryByRole('button', { name: 'Start dictation' })).toBeNull()
})

it('requires a separate download and another explicit start before recording', async () => {
    const { user, invoke } = desktop()
    invoke.mockResolvedValueOnce(false)
    await user.click(mic())
    expect(screen.getByRole('status')).toHaveTextContent('466 MiB')
    expect(invoke.mock.calls).toEqual([['desktop_dictation_ready']])
    await user.click(screen.getByRole('button', { name: 'Download' }))
    expect(invoke.mock.calls).toEqual([['desktop_dictation_ready'], ['desktop_dictation_install']])
    expect(screen.getByRole('status')).toHaveTextContent('Ready')
    expect(mic()).toBeEnabled()
})

it('inserts local speech at the latest selection in a linked chat without sending', async () => {
    await switchEnvironment('peer')
    const { user, invoke, input, submit } = desktop()
    const transcript = deferred<string>()
    await user.type(input, 'Review later')
    await user.keyboard('{Control>}{Shift>}M{/Shift}{/Control}')
    expect(stop()).toBeEnabled()
    const session = invoke.mock.calls[1][1].session
    expect(invoke).toHaveBeenCalledWith('desktop_dictation_start', { session })
    invoke.mockReturnValueOnce(transcript.promise)
    await user.click(stop())
    expect(invoke).toHaveBeenCalledWith('desktop_dictation_stop', { session })
    await user.type(input, ' please{Enter}')
    input.setSelectionRange(7, 12)
    await act(async () => transcript.resolve('today'))
    expect(input).toHaveValue('Review today please')
    expect(input).toHaveFocus()
    await user.keyboard('!')
    expect(input).toHaveValue('Review today! please')
    expect(submit).not.toHaveBeenCalled()
})

it('cancels a pending start with Escape and ignores its late result after another attempt', async () => {
    const { user, invoke, input } = desktop()
    const pending = deferred<void>()
    invoke.mockResolvedValueOnce(true).mockReturnValueOnce(pending.promise)
    await user.click(mic())
    const first = invoke.mock.calls[1][1]
    await user.keyboard('{Escape}')
    expect(invoke).toHaveBeenCalledWith('desktop_dictation_cancel', first)
    await user.click(mic())
    expect(invoke.mock.calls[4][1]).not.toEqual(first)
    await act(async () => pending.resolve())
    expect(invoke).toHaveBeenLastCalledWith('desktop_dictation_cancel', first)
    expect(stop()).toBeEnabled()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(input).toHaveValue('')
})

it.each(['chat', 'environment', 'hidden', 'pagehide', 'unmount'])('discards an in-flight transcript on %s change', async change => {
    const { user, invoke, input, switchChat, unmount, layout } = desktop()
    await user.type(input, 'Keep this')
    await user.click(mic())
    const transcript = deferred<string>()
    invoke.mockReturnValueOnce(transcript.promise)
    await user.click(stop())
    if (change === 'chat') {
        switchChat('second')
        switchChat('first')
    } else if (change === 'environment') await act(async () => switchEnvironment('peer'))
    else if (change === 'hidden') {
        layout.mockRestore()
        act(() => (ResizeObserver as unknown as { notify(element: Element): void }).notify(input))
    } else if (change === 'pagehide') fireEvent(window, new Event('pagehide'))
    else unmount()
    expect(invoke).toHaveBeenCalledWith('desktop_dictation_cancel', invoke.mock.calls[1][1])
    await act(async () => transcript.resolve('Wrong chat'))
    expect(input).toHaveValue('Keep this')
})

it('stops at one minute and surfaces native errors without losing edits', async () => {
    const { invoke, input, submit } = desktop()
    vi.useFakeTimers()
    fireEvent.change(input, { target: { value: 'Keep me' } })
    await act(async () => { fireEvent.click(mic()) })
    invoke.mockRejectedValueOnce('Speech recognition failed')
    await act(async () => vi.advanceTimersByTimeAsync(60_000))
    expect(invoke).toHaveBeenCalledWith('desktop_dictation_stop', invoke.mock.calls[1][1])
    expect(screen.getByRole('alert')).toHaveTextContent('Speech recognition failed')
    expect(input).toHaveValue('Keep me')
    expect(mic()).toBeEnabled()
    expect(submit).not.toHaveBeenCalled()
})

it('does not open the mic if the composer disappears during the readiness check', async () => {
    const { user, invoke, layout } = desktop()
    const ready = deferred<boolean>()
    invoke.mockReturnValueOnce(ready.promise)
    await user.click(mic())
    layout.mockRestore()
    await act(async () => ready.resolve(true))
    expect(invoke.mock.calls).toEqual([['desktop_dictation_ready']])
})
