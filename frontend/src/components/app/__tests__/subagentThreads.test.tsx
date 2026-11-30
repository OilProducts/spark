import { fireEvent, render, screen, within } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import type { TranscriptToolCall } from '@/components/app/transcript/SegmentRows'
import { SubagentThreads } from '@/components/app/transcript/SubagentThreads'
import { Transcript, type ToolOutputSource } from '@/components/app/transcript/Transcript'
import type { ConversationTimelineEntry } from '@/features/projects/model/types'

type Entry = ConversationTimelineEntry
const at = '2026-10-01T10:00:00Z'
const user = (id: string, content: string): Entry => ({ id, kind: 'message', role: 'user', content, timestamp: at, status: 'complete' })
const said = (id: string, content: string, parentCallId?: string): Entry => ({ id, kind: 'message', role: 'assistant', content, timestamp: at, status: 'complete', parentCallId })
const thought = (id: string, parentCallId: string): Entry => ({
    id, kind: 'message', role: 'assistant', content: `**Thought ${id}**`, timestamp: at, status: 'complete', presentation: 'thinking', parentCallId,
})
const call = (id: string, extra: Partial<TranscriptToolCall> = {}): Entry => ({
    id: `s-${id}`, kind: 'tool_call', role: 'system', timestamp: at,
    toolCall: { id, kind: 'command_execution', status: 'completed', title: 'Ran command', command: `run ${id}`, filePaths: [], ...extra },
})
const agent = (id: string, extra: Partial<TranscriptToolCall> = {}) => call(id, {
    kind: 'subagent', title: `Task ${id}`, command: null, subagentType: 'Explore', prompt: `Brief for ${id}.`, output: `Reply **${id}**.`, ...extra,
})

function Threads({ entries, showThinking = false, toolOutput }: { entries: Entry[]; showThinking?: boolean; toolOutput?: ToolOutputSource }) {
    return (
        <SubagentThreads testIdPrefix="t" entries={entries} showThinking={showThinking} formatTimestamp={() => ''} toolOutput={toolOutput}>
            <Transcript testIdPrefix="t" entries={entries} showThinking={showThinking} formatTimestamp={() => ''} toolOutput={toolOutput} />
        </SubagentThreads>
    )
}

const ENTRIES = [
    user('u1', 'Look around.'),
    agent('one'),
    thought('one-thought', 'one'),
    said('one-note', 'Checking *src*.', 'one'),
    call('grep', { kind: 'dynamic_tool', title: 'Grep', command: null, parentCallId: 'one' }),
    agent('two', { status: 'running', output: null, toolUses: 2, progress: 'Reading files' }),
    said('main-answer', 'All done.'),
]

describe('SubagentThreads', () => {
    it('adds no chrome to a transcript without subagents', () => {
        render(<Threads entries={[user('u1', 'Hi.'), call('a'), said('a1', 'Hello.')]} />)
        expect(screen.queryByTestId('t-subagent-bar')).toBeNull()
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
        expect(screen.getByTestId('t-main-thread')).not.toHaveClass('hidden')
        expect(screen.getByText('Hello.')).toBeVisible()
    })

    it('pins a bar naming Main and each subagent, and opens one as a full conversation in place', () => {
        const { rerender } = render(<Threads entries={ENTRIES} />)
        const bar = screen.getByTestId('t-subagent-bar')
        expect(bar).toHaveClass('sticky', 'border-b')
        expect(screen.getByTestId('t-subagent-tab-main')).toHaveAttribute('aria-current', 'true')
        expect(screen.getByTestId('t-subagent-tab-one')).toHaveTextContent('Explore · Task one')
        const running = screen.getByTestId('t-subagent-tab-two')
        expect(running).toHaveTextContent('2')
        expect(running.querySelector('[data-slot="status-dot"]')).toHaveClass('animate-pulse')

        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        const view = screen.getByTestId('t-subagent-view')
        expect(screen.getByTestId('t-main-thread')).toHaveClass('hidden')
        expect(screen.getByTestId('t-subagent-tab-one')).toHaveAttribute('aria-current', 'true')
        // Its prompt opens it as the user's message; its narration, calls and Markdown reply follow; the main answer does not.
        expect(within(view).getByText('Brief for one.').closest('li')).toHaveClass('justify-end')
        expect(within(view).getByText('src', { selector: 'em' })).toBeVisible()
        expect(within(view).getByTestId('t-subagent-tool-call-toggle-grep')).toBeInTheDocument()
        expect(within(view).getByText('one', { selector: 'strong' })).toBeVisible()
        expect(within(view).queryByText('All done.')).toBeNull()
        expect(within(view).queryByText('Thought one-thought')).toBeNull()
        rerender(<Threads entries={ENTRIES} showThinking />)
        expect(within(screen.getByTestId('t-subagent-view')).getByText('Thought one-thought')).toBeVisible()

        // Siblings switch in the view; Close and Main both return to the main thread.
        expect(screen.getByTestId('t-subagent-position')).toHaveTextContent('1 of 2')
        fireEvent.click(screen.getByRole('button', { name: 'Next subagent' }))
        expect(screen.getByTestId('t-subagent-view-live')).toHaveTextContent('Reading files')
        fireEvent.click(screen.getByTestId('t-subagent-close'))
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
        expect(screen.getByTestId('t-main-thread')).not.toHaveClass('hidden')
        fireEvent.click(screen.getByTestId('t-subagent-tab-two'))
        fireEvent.click(screen.getByTestId('t-subagent-tab-main'))
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
    })

    it('opens a subagent from its inline header in place or split beside the main thread', () => {
        render(<Threads entries={ENTRIES} />)
        fireEvent.click(screen.getByTestId('t-subagent-split-one'))
        const view = screen.getByTestId('t-subagent-view')
        expect(view).toHaveAttribute('data-split', 'true')
        // Side by side when wide; a narrow surface shows the subagent alone.
        expect(screen.getByTestId('t-main-thread')).not.toHaveClass('hidden')
        expect(screen.getByTestId('t-main-thread')).toHaveClass('@max-3xl/threads:hidden')
        const toggle = screen.getByTestId('t-subagent-split-toggle')
        expect(toggle).toHaveAttribute('aria-pressed', 'true')
        fireEvent.click(toggle)
        expect(toggle).toHaveAttribute('aria-pressed', 'false')
        expect(screen.getByTestId('t-main-thread')).toHaveClass('hidden')

        fireEvent.click(screen.getByTestId('t-subagent-tab-main'))
        fireEvent.click(screen.getByTestId('t-subagent-open-two'))
        expect(screen.getByTestId('t-subagent-view')).not.toHaveAttribute('data-split')
        expect(screen.getByRole('region', { name: 'Subagent: Task two' })).toBeInTheDocument()
    })

    it('keeps the bar to running and latest-turn subagents, with the rest under All', () => {
        const older = Array.from({ length: 5 }, (_, index) => agent(`old${index}`))
        render(<Threads entries={[user('u1', 'First.'), ...older, user('u2', 'Again.'), agent('latest')]} />)
        const bar = screen.getByTestId('t-subagent-bar')
        expect(within(bar).getAllByRole('button').map((button) => button.textContent))
            .toEqual(['Main', 'Explore · Task old2', 'Explore · Task old3', 'Explore · Task old4', 'Explore · Task latest', 'All (6)'])
    })

    it('keeps an older running subagent in the bar past a latest turn of finished ones', () => {
        const latest = Array.from({ length: 4 }, (_, index) => agent(`new${index}`))
        render(<Threads entries={[user('u1', 'First.'), agent('slow', { status: 'running', output: null }), user('u2', 'Again.'), ...latest]} />)
        const labels = within(screen.getByTestId('t-subagent-bar')).getAllByRole('button').map((button) => button.textContent)
        expect(labels).toEqual(['Main', 'Explore · Task slow', 'Explore · Task new1', 'Explore · Task new2', 'Explore · Task new3', 'All (5)'])
    })

    it('keeps a subagent with its entries when a user message lands mid-turn, inline and focused', () => {
        const entries = [user('u1', 'Go.'), agent('one'), user('u2', 'Also this.'), said('late', 'Late *finding*.', 'one'), said('after', 'Main again.')]
        render(<Threads entries={entries} />)
        const main = screen.getByTestId('t-main-thread')
        expect(within(main).getByTestId('t-subagent-one')).toHaveTextContent('Late finding.')
        expect(within(main).getAllByText(/Late/)).toHaveLength(1)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        expect(within(screen.getByTestId('t-subagent-view')).getByText('finding', { selector: 'em' })).toBeVisible()
    })

    it('keeps the full-output control for a truncated reply inline and focused, even when the last message repeats the preview', async () => {
        const load = vi.fn(async () => 'The **whole** reply.')
        const entries = [
            user('u1', 'Go.'),
            agent('big', { output: 'The preview.', outputTruncated: true, outputSize: 9000 }),
            said('big-last', 'The preview.', 'big'),
        ]
        const { unmount } = render(<Threads entries={entries} toolOutput={{ scope: 'c', load }} />)
        const inline = screen.getByTestId('t-subagent-reply-big')
        expect(inline).toHaveTextContent('Showing preview of 9,000 bytes.')
        expect(within(inline).queryByText('The preview.')).toBeNull()
        fireEvent.click(within(inline).getByRole('button', { name: 'Show full output' }))
        expect(await within(screen.getByTestId('t-subagent-reply-big')).findByText('whole', { selector: 'strong' })).toBeVisible()
        expect(load).toHaveBeenCalledWith(expect.objectContaining({ id: 's-big' }))
        unmount()

        load.mockClear()
        render(<Threads entries={entries} toolOutput={{ scope: 'c2', load }} />)
        fireEvent.click(screen.getByTestId('t-subagent-tab-big'))
        const focused = screen.getByTestId('t-subagent-view-reply')
        fireEvent.click(within(focused).getByRole('button', { name: 'Show full output' }))
        expect(await within(screen.getByTestId('t-subagent-view-reply')).findByText('whole', { selector: 'strong' })).toBeVisible()
        expect(load).toHaveBeenCalledTimes(1)
    })

    it('keeps a subagent\'s rows out of Main until it loads, then attaches them', () => {
        const children = [said('early-note', 'Early *note*.', 'late'), call('early-grep', { kind: 'dynamic_tool', title: 'Grep', command: null, parentCallId: 'late' })]
        const { rerender } = render(<Threads entries={[user('u1', 'Go.'), ...children, said('main', 'Main reply.')]} />)
        expect(screen.queryByText('note', { selector: 'em' })).toBeNull()
        expect(screen.queryByTestId('t-tool-call-toggle-early-grep')).toBeNull()
        expect(screen.getByText('Main reply.')).toBeVisible()
        rerender(<Threads entries={[user('u1', 'Go.'), agent('late'), ...children, said('main', 'Main reply.')]} />)
        const block = screen.getByTestId('t-subagent-late')
        expect(within(block).getByText('note', { selector: 'em' })).toBeVisible()
        expect(within(block).getByTestId('t-tool-call-toggle-early-grep')).toBeInTheDocument()
    })

    it('names fewer subagents as the bar narrows, the selected first, and always offers the rest under All', () => {
        const running = ['a', 'b', 'c', 'd'].map((id) => agent(id, { status: 'running', output: null }))
        render(<Threads entries={[user('u1', 'Go.'), ...running]} />)
        const tab = (id: string) => screen.getByTestId(`t-subagent-tab-${id}`)
        // Newest running leads; each next one waits for a wider bar, so a phone shows one readable label.
        expect(tab('d')).not.toHaveClass('@max-md/threads:hidden')
        expect(tab('c')).toHaveClass('@max-md/threads:hidden')
        expect(tab('b')).toHaveClass('@max-xl/threads:hidden')
        expect(tab('a')).toHaveClass('@max-2xl/threads:hidden')
        // All lists every thread until the bar can name them all.
        const all = screen.getByTestId('t-subagent-all')
        expect(all).toHaveTextContent('All (4)')
        expect(all).toHaveClass('@2xl/threads:hidden')
        fireEvent.click(tab('a'))
        expect(tab('a').className).not.toMatch(/hidden/)
        expect(tab('d')).toHaveClass('@max-md/threads:hidden')
    })

    it('offers its own Show thinking in the focused view when given the preference', () => {
        const toggle = vi.fn()
        render(
            <SubagentThreads testIdPrefix="t" entries={ENTRIES} showThinking={false} onShowThinkingChange={toggle} formatTimestamp={() => ''}>
                <Transcript testIdPrefix="t" entries={ENTRIES} showThinking={false} formatTimestamp={() => ''} />
            </SubagentThreads>,
        )
        fireEvent.click(screen.getByTestId('t-subagent-tab-two'))
        // Nothing to reveal in one without thinking.
        expect(screen.queryByTestId('t-subagent-thinking')).toBeNull()
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        fireEvent.click(screen.getByTestId('t-subagent-thinking'))
        expect(toggle).toHaveBeenCalledWith(true)
    })

    it('drops a selection whose subagent left the transcript', () => {
        const { rerender } = render(<Threads entries={ENTRIES} />)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        rerender(<Threads entries={[user('u1', 'Other chat.'), agent('else')]} />)
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
        expect(screen.getByTestId('t-main-thread')).not.toHaveClass('hidden')
    })

    it('gives each subagent its own scroll position across focused and split switches', () => {
        render(<Threads entries={ENTRIES} />)
        for (const enableSplit of [false, true]) {
            fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
            if (enableSplit && screen.getByTestId('t-subagent-split-toggle').getAttribute('aria-pressed') !== 'true') {
                fireEvent.click(screen.getByTestId('t-subagent-split-toggle'))
            }
            const firstView = screen.getByTestId('t-subagent-view')
            firstView.scrollTop = 420
            fireEvent.scroll(firstView)
            fireEvent.click(screen.getByTestId('t-subagent-tab-two'))
            const secondView = screen.getByTestId('t-subagent-view')
            expect(secondView).not.toBe(firstView)
            expect(secondView.scrollTop).toBe(0)
            secondView.scrollTop = 180
            fireEvent.scroll(secondView)
            fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
            expect(screen.getByTestId('t-subagent-view').scrollTop).toBe(420)
            // Reset back to 0 so the split iteration exercises a fresh second subagent start too.
            fireEvent.click(screen.getByTestId('t-subagent-tab-two'))
            const reset = screen.getByTestId('t-subagent-view')
            reset.scrollTop = 0
            fireEvent.scroll(reset)
        }
    })
})
