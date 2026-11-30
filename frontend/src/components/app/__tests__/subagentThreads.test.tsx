import { act, fireEvent, render, screen, within } from '@testing-library/react'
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

function Threads({ entries, showThinking = false, toolOutput, scope, insetClassName }: {
    entries: Entry[]
    showThinking?: boolean
    toolOutput?: ToolOutputSource
    scope?: string
    insetClassName?: string
}) {
    return (
        <SubagentThreads testIdPrefix="t" entries={entries} showThinking={showThinking} formatTimestamp={() => ''} toolOutput={toolOutput} scope={scope} insetClassName={insetClassName}>
            <div data-testid="main-scroller" style={{ overflowY: 'auto' }}>
                <Transcript testIdPrefix="t" entries={entries} showThinking={showThinking} formatTimestamp={() => ''} toolOutput={toolOutput} />
            </div>
        </SubagentThreads>
    )
}

const QUIET_JSON = '{\n    "ratio": 1.50,\n    "id": 12345678901234567890,\n    "notes": ["a", "b"]\n}'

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
        expect(bar).toHaveClass('sticky', 'border-b', 'bg-background', 'from-muted/60', 'py-2')
        // The current thread stands raised; Main never gives up its width.
        expect(screen.getByTestId('t-subagent-tab-main')).toHaveAttribute('aria-current', 'true')
        expect(screen.getByTestId('t-subagent-tab-main')).toHaveClass('shrink-0', 'bg-background', 'shadow-xs', 'font-medium')
        expect(screen.getByTestId('t-subagent-tab-one')).toHaveClass('border-transparent', 'hover:text-foreground')
        expect(screen.getByTestId('t-subagent-tab-one')).toHaveTextContent('Explore · Task one')
        const running = screen.getByTestId('t-subagent-tab-two')
        expect(running).toHaveTextContent('2')
        expect(running.querySelector('[data-slot="status-dot"]')).toHaveClass('animate-pulse')

        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        const view = screen.getByTestId('t-subagent-view')
        expect(screen.getByTestId('t-main-thread')).toHaveClass('hidden')
        expect(screen.getByTestId('t-subagent-tab-one')).toHaveAttribute('aria-current', 'true')
        // Its prompt leads as a formatted brief, not a message of the user's; its narration, calls and Markdown reply follow; the main answer does not.
        expect(within(screen.getByTestId('t-subagent-view-prompt')).getByText('Brief for one.')).toBeVisible()
        expect(within(view).getByText('Brief for one.').closest('li')).toBeNull()
        expect(view.firstElementChild).toHaveClass('mx-auto', 'max-w-3xl')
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
        // Each Split names its own subagent to assistive tech.
        expect(screen.getByTestId('t-subagent-split-two')).toHaveAccessibleName('Split view: Task two, subagent 2')
        fireEvent.click(screen.getByRole('button', { name: 'Split view: Task one, subagent 1' }))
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

    it('keeps a subagent with its entries when a user message lands mid-turn', () => {
        const entries = [user('u1', 'Go.'), agent('one'), user('u2', 'Also this.'), said('late', 'Late *finding*.', 'one'), said('after', 'Main again.')]
        render(<Threads entries={entries} />)
        const main = screen.getByTestId('t-main-thread')
        expect(within(main).getByTestId('t-subagent-one')).toBeInTheDocument()
        expect(within(main).queryByText(/Late/)).toBeNull()
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        expect(within(screen.getByTestId('t-subagent-view')).getByText('finding', { selector: 'em' })).toBeVisible()
    })

    it('keeps the full-output control for a truncated reply, even when the last message repeats the preview', async () => {
        const load = vi.fn(async () => 'The **whole** reply.')
        const entries = [
            user('u1', 'Go.'),
            agent('big', { output: 'The preview.', outputTruncated: true, outputSize: 9000 }),
            said('big-last', 'The preview.', 'big'),
        ]
        render(<Threads entries={entries} toolOutput={{ scope: 'c2', load }} />)
        fireEvent.click(screen.getByTestId('t-subagent-tab-big'))
        const focused = screen.getByTestId('t-subagent-view-reply')
        expect(focused).toHaveTextContent('Showing preview of 9,000 bytes.')
        expect(within(focused).queryByText('The preview.')).toBeNull()
        fireEvent.click(within(focused).getByRole('button', { name: 'Show full output' }))
        expect(await within(screen.getByTestId('t-subagent-view-reply')).findByText('whole', { selector: 'strong' })).toBeVisible()
        expect(load).toHaveBeenCalledWith(expect.objectContaining({ id: 's-big' }))
        expect(load).toHaveBeenCalledTimes(1)
    })

    it('keeps a subagent\'s rows out of Main until it loads, then attaches them', () => {
        const children = [said('early-note', 'Early *note*.', 'late'), call('early-grep', { kind: 'dynamic_tool', title: 'Grep', command: null, parentCallId: 'late' })]
        const { rerender } = render(<Threads entries={[user('u1', 'Go.'), ...children, said('main', 'Main reply.')]} />)
        expect(screen.queryByText('note', { selector: 'em' })).toBeNull()
        expect(screen.queryByTestId('t-tool-call-toggle-early-grep')).toBeNull()
        expect(screen.getByText('Main reply.')).toBeVisible()
        rerender(<Threads entries={[user('u1', 'Go.'), agent('late'), ...children, said('main', 'Main reply.')]} />)
        expect(screen.getByTestId('t-subagent-late')).toHaveTextContent('1 tool call')
        fireEvent.click(screen.getByTestId('t-subagent-open-late'))
        const view = screen.getByTestId('t-subagent-view')
        expect(within(view).getByText('note', { selector: 'em' })).toBeVisible()
        expect(within(view).getByTestId('t-subagent-tool-call-toggle-early-grep')).toBeInTheDocument()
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
        // Coming back does not reopen it.
        rerender(<Threads entries={ENTRIES} />)
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
    })

    it('starts another chat or visit\'s subagents at their tops, even one with the same id', () => {
        const { rerender } = render(<Threads entries={ENTRIES} scope="a" />)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        const view = screen.getByTestId('t-subagent-view')
        view.scrollTop = 420
        fireEvent.scroll(view)
        rerender(<Threads entries={ENTRIES} scope="b" />)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        expect(screen.getByTestId('t-subagent-view').scrollTop).toBe(0)
    })

    it('shows a subagent whose call id repeats once, in the bar and in Main, and never inside its own thread', () => {
        const again = { ...agent('one', { parentCallId: 'one' }), id: 's-one-again' }
        render(<Threads entries={[user('u1', 'Go.'), agent('one'), again, { ...agent('one'), id: 's-one-third' }]} />)
        expect(screen.getAllByTestId('t-subagent-tab-one')).toHaveLength(1)
        expect(screen.queryByTestId('t-subagent-all')).toBeNull()
        expect(within(screen.getByTestId('t-main-thread')).getAllByTestId('t-subagent-one')).toHaveLength(1)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        const view = screen.getByTestId('t-subagent-view')
        expect(within(view).queryByTestId('t-subagent-subagent-one')).toBeNull()
        expect(within(view).getByText('Brief for one.')).toBeVisible()
    })

    it('starts each subagent\'s reply afresh when stepping to the next, its copy feedback included', async () => {
        const writeText = vi.fn(async () => undefined)
        Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
        render(<Threads entries={[user('u1', 'Go.'), agent('one'), agent('two')]} />)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        fireEvent.click(within(screen.getByTestId('t-subagent-view-reply')).getByRole('button', { name: 'Copy subagent reply' }))
        expect(await screen.findByRole('button', { name: 'Copy subagent reply copied' })).toBeInTheDocument()
        expect(writeText).toHaveBeenCalledWith('Reply **one**.')
        fireEvent.click(screen.getByRole('button', { name: 'Next subagent' }))
        expect(screen.getByTestId('t-subagent-position')).toHaveTextContent('2 of 2')
        expect(within(screen.getByTestId('t-subagent-view-reply')).getByRole('button', { name: 'Copy subagent reply' })).toBeInTheDocument()
        expect(screen.queryByRole('button', { name: 'Copy subagent reply copied' })).toBeNull()
    })

    it('tells apart the Split of subagents that share a title', () => {
        // Even a title that reads like another's numbering.
        const titles = { a: 'Same', b: 'Same', c: 'Same, subagent 2', d: 'Other' }
        render(<Threads entries={[user('u1', 'Go.'), ...Object.entries(titles).map(([id, title]) => agent(id, { title }))]} />)
        const names = Object.keys(titles).map((id) => screen.getByTestId(`t-subagent-split-${id}`).getAttribute('aria-label'))
        expect(names).toEqual(['Split view: Same, subagent 1', 'Split view: Same, subagent 2', 'Split view: Same, subagent 2, subagent 3', 'Split view: Other, subagent 4'])
        expect(new Set(names).size).toBe(names.length)
    })

    it('tells apart a subagent\'s Split beside Main from a nested one of the same title in its view', () => {
        render(<Threads entries={[user('u1', 'Go.'), agent('parent', { title: 'Same' }), agent('nested', { title: 'Same', parentCallId: 'parent' })]} />)
        fireEvent.click(screen.getByTestId('t-subagent-split-parent'))
        expect(within(screen.getByTestId('t-main-thread')).getByTestId('t-subagent-split-parent')).toHaveAccessibleName('Split view: Same, subagent 1')
        expect(within(screen.getByTestId('t-subagent-view')).getByTestId('t-subagent-subagent-split-nested')).toHaveAccessibleName('Split view: Same, subagent 2')
    })

    it('keeps focus on Next while stepping through subagents, and in the view once Next runs out', () => {
        render(<Threads entries={[...ENTRIES, agent('three')]} />)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        const next = screen.getByRole('button', { name: 'Next subagent' })
        next.focus()
        fireEvent.click(next)
        expect(screen.getByTestId('t-subagent-position')).toHaveTextContent('2 of 3')
        expect(next).toHaveFocus()
        fireEvent.click(next)
        expect(screen.getByTestId('t-subagent-position')).toHaveTextContent('3 of 3')
        expect(next).toBeDisabled()
        expect(screen.getByTestId('t-subagent-view')).toHaveFocus()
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
    it('names only the subagents the transcript shows, never one whose parent never loaded or that leads back to itself', () => {
        render(<Threads entries={[
            user('u1', 'Go.'),
            agent('one'),
            agent('child', { parentCallId: 'one' }),
            agent('orphan', { parentCallId: 'missing' }),
            agent('x', { parentCallId: 'y' }),
            agent('y', { parentCallId: 'x' }),
        ]} />)
        expect(screen.getByTestId('t-subagent-tab-one')).toBeInTheDocument()
        expect(screen.getByTestId('t-subagent-tab-child')).toBeInTheDocument()
        expect(screen.getByTestId('t-subagent-all')).toHaveTextContent('All (2)')
        for (const id of ['orphan', 'x', 'y']) expect(screen.queryByTestId(`t-subagent-tab-${id}`)).toBeNull()
    })

    it('anchors each subagent in Main in one line, and opens a nested one from its view the same way', () => {
        const entries = [...ENTRIES, agent('deep', { parentCallId: 'one', summary: 'Deep dive done.' })]
        render(<Threads entries={entries} />)
        const main = screen.getByTestId('t-main-thread')
        // Where it was delegated: its live step or own summary in a line, never its brief, narration, calls or reply.
        expect(screen.queryByTestId('t-subagent-note-one')).toBeNull()
        expect(within(main).queryByText(/Reply/)).toBeNull()
        expect(screen.getByTestId('t-subagent-note-two')).toHaveTextContent('Reading files')
        expect(screen.getByTestId('t-subagent-two')).toHaveClass('before:animate-pulse')
        expect(within(main).queryByText('Brief for one.')).toBeNull()
        expect(within(main).queryByText('src', { selector: 'em' })).toBeNull()
        expect(within(main).queryByTestId('t-tool-call-toggle-grep')).toBeNull()
        expect(within(main).queryByTestId('t-subagent-deep')).toBeNull()

        fireEvent.click(screen.getByTestId('t-subagent-split-one'))
        const view = screen.getByTestId('t-subagent-view')
        expect(within(view).getByTestId('t-subagent-subagent-note-deep')).toHaveTextContent('Deep dive done.')
        fireEvent.click(within(view).getByTestId('t-subagent-subagent-open-deep'))
        expect(screen.getByRole('region', { name: 'Subagent: Task deep' })).toHaveAttribute('data-split', 'true')
    })

    it('shows the empty state only for a subagent with nothing at all, and a JSON reply as a code block', () => {
        const entries = [
            user('u1', 'Go.'),
            agent('quiet', { prompt: null, output: `  ${QUIET_JSON}\n` }),
            agent('busy', { prompt: null, output: null, status: 'running' }),
            agent('none', { prompt: null, output: null }),
            agent('bad', { status: 'failed', output: null }),
        ]
        render(<Threads entries={entries} />)
        const empty = 'This subagent has not said anything yet.'
        fireEvent.click(screen.getByTestId('t-subagent-open-quiet'))
        expect(screen.queryByText(empty)).toBeNull()
        // As written: its own numbers and line breaks, not a reserialization.
        expect(screen.getByTestId('t-subagent-view-reply').querySelector('pre')?.textContent).toContain(QUIET_JSON)
        fireEvent.click(screen.getByTestId('t-subagent-tab-busy'))
        expect(screen.queryByText(empty)).toBeNull()
        expect(screen.getByTestId('t-subagent-view-live')).toHaveTextContent('Working…')
        fireEvent.click(screen.getByTestId('t-subagent-tab-none'))
        expect(screen.getByText(empty)).toBeVisible()
        fireEvent.click(screen.getByTestId('t-subagent-tab-bad'))
        expect(screen.getByTestId('t-subagent-view-status')).toHaveTextContent('Failed')
        expect(screen.queryByText(empty)).toBeNull()
    })

    it('renders a duplicate JSON reply once as a fenced JSON code block', () => {
        const entries = [
            user('u1', 'Go.'),
            agent('dup-json', { prompt: null, output: QUIET_JSON }),
            said('dup-json-msg', QUIET_JSON, 'dup-json'),
        ]
        render(<Threads entries={entries} />)
        fireEvent.click(screen.getByTestId('t-subagent-open-dup-json'))
        const view = screen.getByTestId('t-subagent-view')
        expect(screen.queryByTestId('t-subagent-view-reply')).toBeNull()
        const pres = view.querySelectorAll('pre')
        expect(pres).toHaveLength(1)
        expect(pres[0].textContent).toContain(QUIET_JSON)
    })

    it('formats a JSON message as a code block only once it is complete, not while it streams', () => {
        const json = '{"ratio": 1.5}'
        const { rerender } = render(<Threads entries={[user('u1', 'Go.'), { ...said('j', json), status: 'streaming' }]} />)
        expect(screen.getByTestId('t-main-thread').querySelector('pre')).toBeNull()
        rerender(<Threads entries={[user('u1', 'Go.'), said('j', json)]} />)
        expect(screen.getByTestId('t-main-thread').querySelector('pre')?.textContent).toContain(json)
    })

    it('leaves the reader where they are in a subagent while it streams', () => {
        const { rerender } = render(<Threads entries={ENTRIES} />)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        const view = screen.getByTestId('t-subagent-view')
        // Mid-scroll: the browser has moved it, its scroll event not yet seen.
        view.scrollTop = 300
        rerender(<Threads entries={[...ENTRIES, said('one-more', 'More.', 'one')]} />)
        expect(screen.getByTestId('t-subagent-view')).toBe(view)
        expect(view.scrollTop).toBe(300)
    })

    it('puts Main back where it was left after a look at a subagent, inside it and in the page around it', () => {
        render(<div data-testid="page" style={{ overflowY: 'auto' }}><Threads entries={ENTRIES} /></div>)
        const scroller = screen.getByTestId('main-scroller')
        const page = screen.getByTestId('page')
        scroller.scrollTop = 250
        fireEvent.scroll(scroller)
        page.scrollTop = 900
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        // Hidden, the browser drops its position, and the page clamps to the shorter subagent.
        scroller.scrollTop = 0
        page.scrollTop = 120
        fireEvent.click(screen.getByTestId('t-subagent-tab-two'))
        fireEvent.click(screen.getByTestId('t-subagent-tab-main'))
        expect(scroller.scrollTop).toBe(250)
        expect(page.scrollTop).toBe(900)

        // Untouched at the top, Main returns to the top, wherever a subagent was read down the page.
        page.scrollTop = 0
        scroller.scrollTop = 0
        fireEvent.click(screen.getByTestId('t-subagent-open-one'))
        page.scrollTop = 650
        fireEvent.click(screen.getByTestId('t-subagent-tab-main'))
        expect(page.scrollTop).toBe(0)
    })

    it('puts back only what scrolls, and a scroller at its top stays there', () => {
        render(<div data-testid="page" style={{ overflowY: 'auto' }}><div data-testid="clip" style={{ overflow: 'hidden' }}><Threads entries={ENTRIES} /></div></div>)
        const page = screen.getByTestId('page')
        const clip = screen.getByTestId('clip')
        // Barely taller than its box, at its top: not at its end.
        Object.defineProperty(page, 'scrollHeight', { configurable: true, value: 503 })
        Object.defineProperty(page, 'clientHeight', { configurable: true, value: 500 })
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        // Opening the subagent scrolled the clipping box into place; it is not Main's to put back.
        clip.scrollTop = 80
        fireEvent.click(screen.getByTestId('t-subagent-tab-main'))
        expect(page.scrollTop).toBe(0)
        expect(clip.scrollTop).toBe(80)
    })

    it('keeps Main\'s place when a Split narrows past showing it, and puts it back as it shows again', () => {
        const notify = (target: Element) => act(() => (ResizeObserver as unknown as { notify: (target: Element) => void }).notify(target))
        render(<Threads entries={ENTRIES} />)
        const main = screen.getByTestId('t-main-thread')
        const scroller = screen.getByTestId('main-scroller')
        fireEvent.click(screen.getByTestId('t-subagent-split-one'))
        scroller.scrollTop = 250
        fireEvent.scroll(scroller)
        // The surface narrows: Main hides, and the browser drops its position.
        main.style.display = 'none'
        notify(main)
        scroller.scrollTop = 0
        // Stepping to another subagent while narrow leaves the kept place alone.
        fireEvent.click(screen.getByRole('button', { name: 'Next subagent' }))
        main.style.display = ''
        notify(main)
        expect(scroller.scrollTop).toBe(250)

        main.style.display = 'none'
        notify(main)
        scroller.scrollTop = 0
        // Closing the subagent drops the Split that hid Main, before its size is next observed.
        main.style.display = ''
        fireEvent.click(screen.getByTestId('t-subagent-close'))
        expect(scroller.scrollTop).toBe(250)
    })

    it('keeps the page\'s place around Main when a Split narrows past showing it, not where the page clamps to after', () => {
        const notify = (target: Element) => act(() => (ResizeObserver as unknown as { notify: (target: Element) => void }).notify(target))
        render(<div data-testid="page" style={{ overflowY: 'auto' }}><Threads entries={ENTRIES} /></div>)
        const page = screen.getByTestId('page')
        const main = screen.getByTestId('t-main-thread')
        fireEvent.click(screen.getByTestId('t-subagent-split-one'))
        page.scrollTop = 400
        fireEvent.scroll(page)
        main.style.display = 'none'
        notify(main)
        // The page, now showing the subagent alone, clamps; that is not Main's place.
        page.scrollTop = 50
        fireEvent.scroll(page)
        main.style.display = ''
        fireEvent.click(screen.getByTestId('t-subagent-close'))
        expect(page.scrollTop).toBe(400)
    })

    it('never puts another chat or visit at the place Main was left in the last one', () => {
        const { rerender } = render(<div data-testid="page" style={{ overflowY: 'auto' }}><Threads entries={ENTRIES} scope="a" /></div>)
        const page = screen.getByTestId('page')
        page.scrollTop = 300
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        page.scrollTop = 50
        rerender(<div data-testid="page" style={{ overflowY: 'auto' }}><Threads entries={ENTRIES} scope="b" /></div>)
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
        expect(page.scrollTop).toBe(50)
    })

    it('keeps the reader\'s place in an open subagent when Split toggles', () => {
        render(<Threads entries={ENTRIES} />)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        const view = screen.getByTestId('t-subagent-view')
        view.scrollTop = 240
        fireEvent.scroll(view)
        // Read on; the scroll event has not arrived when Split is pressed.
        view.scrollTop = 420
        fireEvent.click(screen.getByTestId('t-subagent-split-toggle'))
        expect(screen.getByTestId('t-subagent-view')).toBe(view)
        expect(view).toHaveAttribute('data-split', 'true')
        expect(view.scrollTop).toBe(420)
    })

    it('opens another chat or visit on Main, and does not bring back the old selection on return', () => {
        const { rerender } = render(<Threads entries={ENTRIES} scope="a" />)
        fireEvent.click(screen.getByTestId('t-subagent-split-one'))
        rerender(<Threads entries={ENTRIES} scope="b" />)
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
        rerender(<Threads entries={ENTRIES} scope="a" />)
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        expect(screen.getByTestId('t-subagent-view')).not.toHaveAttribute('data-split')
    })

    it('closes the subagent on Escape from anywhere in its pane before the pane closes', () => {
        // The pane dismisses itself on an Escape no one handled, as a mission's details do.
        const dismissed = vi.fn()
        render(
            <section data-escape-pane onKeyDown={(event) => { if (event.key === 'Escape' && !event.defaultPrevented) dismissed() }}>
                <button type="button">Pane header</button>
                <Threads entries={ENTRIES} />
            </section>,
        )
        fireEvent.click(screen.getByTestId('t-subagent-open-one'))
        const view = screen.getByTestId('t-subagent-view')
        // The row that opened it went out of view with Main; focus stays where Escape can reach.
        expect(view).toHaveFocus()
        fireEvent.keyDown(view, { key: 'Escape' })
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
        expect(dismissed).not.toHaveBeenCalled()
        // The focused view went with it; Main's tab holds focus so the next Escape reaches the pane.
        expect(screen.getByTestId('t-subagent-tab-main')).toHaveFocus()
        fireEvent.keyDown(screen.getByTestId('t-subagent-tab-main'), { key: 'Escape' })
        expect(dismissed).toHaveBeenCalledTimes(1)

        // From the pane's own controls outside the threads, too.
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        const header = screen.getByRole('button', { name: 'Pane header' })
        header.focus()
        fireEvent.keyDown(header, { key: 'Escape' })
        expect(screen.queryByTestId('t-subagent-view')).toBeNull()
        expect(header).toHaveFocus()
        expect(dismissed).toHaveBeenCalledTimes(1)
        fireEvent.keyDown(header, { key: 'Escape' })
        expect(dismissed).toHaveBeenCalledTimes(2)
    })

    it('leaves Escape from outside its pane, such as a portaled menu, alone', () => {
        render(<><button type="button">Elsewhere</button><section data-escape-pane><Threads entries={ENTRIES} /></section></>)
        fireEvent.click(screen.getByTestId('t-subagent-tab-one'))
        fireEvent.keyDown(screen.getByRole('button', { name: 'Elsewhere' }), { key: 'Escape' })
        expect(screen.getByTestId('t-subagent-view')).toBeInTheDocument()
    })

    it('spaces a split evenly either side of its divider, with or without the surface\'s own inset', () => {
        const { unmount } = render(<Threads entries={ENTRIES} />)
        fireEvent.click(screen.getByTestId('t-subagent-split-one'))
        const view = screen.getByTestId('t-subagent-view')
        expect(view).toHaveClass('@3xl/threads:border-l', '@3xl/threads:pl-6')
        expect(view.firstElementChild).not.toHaveClass('max-w-3xl')
        expect(screen.getByTestId('t-main-thread').parentElement).toHaveClass('gap-6')
        unmount()
        // A main thread with its own inset already keeps its distance from the divider.
        render(<Threads entries={ENTRIES} insetClassName="px-6" />)
        expect(screen.getByTestId('t-main-thread').parentElement).not.toHaveClass('gap-6')
    })
})
