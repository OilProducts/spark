import { useState } from 'react'
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it, vi } from 'vitest'
import userEvent from '@testing-library/user-event'

import { groupTranscript, type TranscriptItemClass } from '@/components/app/transcript/groupTranscript'
import {
    AssistantTurnHeader,
    ShowThinkingToggle,
    ThinkingRow,
    ToolCallGroupRow,
    ToolCallRow,
    type TranscriptToolCallEntry,
} from '@/components/app/transcript/SegmentRows'
import { Transcript } from '@/components/app/transcript/Transcript'
import type { ConversationTimelineEntry } from '@/features/projects/model/types'
import { SidePanelRow } from '@/components/app/side-panel-row'

const loadOutput = vi.fn(async (_entry: TranscriptToolCallEntry) => 'full output')

const entry = (id: string, command: string, status: TranscriptToolCallEntry['toolCall']['status'] = 'completed', output?: string): TranscriptToolCallEntry => ({
    id,
    timestamp: '2026-10-01T10:00:00Z',
    toolCall: { id, kind: 'command_execution', status, title: 'Ran command', command, output: output ?? null, filePaths: [] },
})

const ENTRIES = [
    entry('a', "/bin/zsh -lc 'git status --short'", 'completed', 'M src/App.tsx'),
    entry('b', "/bin/zsh -lc 'npm test'", 'failed', 'exit 1'),
    entry('c', 'cat AGENTS.md'),
]

function Group() {
    const [open, setOpen] = useState(false)
    const [expanded, setExpanded] = useState<Record<string, boolean>>({})
    const [block] = groupTranscript(ENTRIES, (item): TranscriptItemClass => ({ kind: 'tool_call', toolCall: item.toolCall }))
    if (block.kind !== 'tool_group') throw new Error('expected a group')
    return (
        <ul>
            <ToolCallGroupRow summary={block.summary} isExpanded={open} onToggle={() => setOpen(!open)} testId="group">
                {block.members.map((member) => (
                    <ToolCallRow
                        key={member.toolCall.id}
                        variant="line"
                        entry={member.item}
                        isExpanded={expanded[member.toolCall.id] === true}
                        onToggleToolCallExpanded={(id) => setExpanded((current) => ({ ...current, [id]: !current[id] }))}
                        testIdPrefix="t"
                    />
                ))}
            </ToolCallGroupRow>
        </ul>
    )
}

describe('ToolCallGroupRow', () => {
    it('summarizes the group, counts failures, and expands to compact command lines', () => {
        render(<Group />)
        const toggle = screen.getByTestId('group')
        expect(toggle).toHaveTextContent('Ran 3 commands· 1 failed')
        expect(toggle).toHaveAttribute('aria-expanded', 'false')
        expect(screen.queryByText('git status --short')).not.toBeInTheDocument()

        fireEvent.click(toggle)
        expect(toggle).toHaveAttribute('aria-expanded', 'true')
        // Lines show the command without its shell wrapper and keep the original in the tooltip.
        const first = screen.getByTestId('t-tool-call-toggle-a')
        expect(first).toHaveTextContent('git status --short')
        expect(first).not.toHaveTextContent('/bin/zsh')
        expect(first).toHaveAttribute('title', "/bin/zsh -lc 'git status --short'")
        const failed = screen.getByTestId('t-tool-call-toggle-b')
        expect(failed).toHaveTextContent('Failed')
        expect(screen.getByTestId('t-tool-call-toggle-a')).not.toHaveTextContent('Failed')

        // A line still reveals that call's output, with the full command.
        fireEvent.click(first)
        expect(first).toHaveAttribute('aria-expanded', 'true')
        expect(screen.getByText('M src/App.tsx', { selector: 'pre' })).toBeVisible()
        expect(screen.getByText("/bin/zsh -lc 'git status --short'", { selector: 'p' })).toBeVisible()
        expect(screen.queryByText('exit 1', { selector: 'pre' })).not.toBeInTheDocument()
        fireEvent.click(failed)
        expect(failed).toHaveAttribute('aria-expanded', 'true')
        expect(screen.getByText('exit 1', { selector: 'pre' })).toBeVisible()
    })

    it('says Running… while a call is still running', () => {
        const [block] = groupTranscript([entry('r', 'sleep 1', 'running')], (item): TranscriptItemClass => ({ kind: 'tool_call', toolCall: item.toolCall }))
        if (block.kind !== 'tool_group') throw new Error('expected a group')
        render(<ul><ToolCallGroupRow summary={block.summary} isExpanded={false} onToggle={() => {}} testId="g" /></ul>)
        expect(screen.getByTestId('g')).toHaveTextContent('Ran 1 command· Running…')
    })
})

describe('transcript rows', () => {
    it('renders a thinking row without a Thought: prefix', () => {
        render(<ul><ThinkingRow entry={{ id: 'th', role: 'assistant', status: 'complete', timestamp: '', content: '**Checking tests**\n\nbody', presentation: 'thinking' }} isExpanded={false} onToggleThinkingEntryExpanded={() => {}} formatConversationTimestamp={() => ''} /></ul>)
        expect(screen.getByRole('button', { name: 'Checking tests' })).toBeVisible()
        expect(screen.queryByText(/Thought:/)).not.toBeInTheDocument()
    })

    it('labels the thinking toggle with what a click does', () => {
        const onPressedChange = vi.fn()
        const { rerender } = render(<ShowThinkingToggle pressed={false} onPressedChange={onPressedChange} />)
        const button = screen.getByRole('button', { name: 'Show thinking' })
        fireEvent.click(button)
        expect(onPressedChange).toHaveBeenCalledWith(true)
        rerender(<ShowThinkingToggle pressed onPressedChange={onPressedChange} />)
        expect(button).toHaveAccessibleName('Hide thinking')
        fireEvent.click(button)
        expect(onPressedChange).toHaveBeenCalledWith(false)
    })

    it('opens an assistant turn with the mark, Spark and muted meta', () => {
        render(<AssistantTurnHeader meta="Oct 1 · worked 16s" data-testid="turn" />)
        const header = screen.getByTestId('turn')
        expect(header).toHaveTextContent('Spark')
        expect(header).toHaveTextContent('worked 16s')
        expect(within(header).getByRole('presentation', { hidden: true })).toHaveAttribute('src', '/assets/spark-app-icon.png')
    })

    it('shows each reported file change as its path, operation and literal coloured diff', async () => {
        const edit: TranscriptToolCallEntry = {
            id: 'edit',
            timestamp: '',
            toolCall: {
                id: 'edit',
                kind: 'file_change',
                status: 'completed',
                title: 'Apply file changes',
                filePaths: ['src/a.rs', 'src/old.rs', 'notes.txt'],
                fileChanges: [
                    { path: 'src/a.rs', kind: 'update', diff: 'diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n ctx\n--- removed comment\n+<b>bold</b>\n' },
                    { path: 'src/new.rs', move_from: 'src/old.rs', kind: 'move', diff: '+moved\n' },
                    { path: 'src/a.rs', diff: '', truncated: true },
                ],
            },
        }
        const { rerender } = render(<ul><ToolCallRow entry={edit} isExpanded={false} onToggleToolCallExpanded={() => {}} /></ul>)
        expect(screen.queryByText('Updated')).not.toBeInTheDocument()

        rerender(<ul><ToolCallRow entry={edit} isExpanded onToggleToolCallExpanded={() => {}} /></ul>)
        expect(screen.getByText('Updated')).toBeVisible()
        expect(screen.getByText('Moved')).toBeVisible()
        expect(screen.getByText('src/old.rs → src/new.rs')).toBeVisible()
        expect(screen.getByText('Preview truncated')).toBeVisible()
        // Only the path no diff names is listed on its own.
        expect(screen.getByText('notes.txt', { selector: 'li' })).toBeVisible()
        expect(screen.queryByText('src/old.rs', { selector: 'li' })).not.toBeInTheDocument()
        // File headers are metadata; inside a hunk the first character decides, and text stays text.
        expect(screen.getByText('--- a/src/a.rs')).toHaveClass('text-muted-foreground')
        expect(screen.getByText('+++ b/src/a.rs')).not.toHaveClass('text-success')
        expect(screen.getByText('--- removed comment')).toHaveClass('text-destructive')
        expect(screen.getByText('+<b>bold</b>')).toHaveClass('text-success')
        expect(screen.getByText('ctx')).not.toHaveAttribute('class')
        expect(screen.getByText('+moved')).toHaveClass('text-success')
        expect(document.querySelector('b')).toBeNull()

        // Each diff is a named tab stop, so the keyboard can scroll whatever its box clips.
        const user = userEvent.setup()
        await user.tab()
        expect(screen.getByTestId('project-tool-call-toggle-edit')).toHaveFocus()
        await user.tab()
        expect(screen.getByRole('group', { name: 'Diff of src/a.rs' })).toHaveFocus()
        await user.tab()
        expect(screen.getByRole('group', { name: 'Diff of src/new.rs' })).toHaveFocus()
    })

    it('truncates long commandless execute titles and non-command titles without overflow and wraps them when expanded', () => {
        const longScript = "python3 - <<'EOF'\n" + 'x = 1\n'.repeat(40) + 'EOF'
        const acpCommand: TranscriptToolCallEntry = {
            id: 'acp-cmd',
            timestamp: '',
            toolCall: {
                id: 'acp-cmd',
                kind: 'command_execution',
                status: 'completed',
                title: longScript,
                command: null,
                output: 'ok',
                filePaths: [],
            },
        }
        const longDynamicTitle = 'Dynamic tool ' + 'a'.repeat(200)
        const dynamicTool: TranscriptToolCallEntry = {
            id: 'dyn-long',
            timestamp: '',
            toolCall: {
                id: 'dyn-long',
                kind: 'dynamic_tool',
                status: 'completed',
                title: longDynamicTitle,
                output: null,
                filePaths: [],
            },
        }
        const { rerender } = render(
            <ul>
                <ToolCallRow entry={acpCommand} isExpanded={false} onToggleToolCallExpanded={() => {}} />
                <ToolCallRow entry={dynamicTool} isExpanded={false} onToggleToolCallExpanded={() => {}} />
            </ul>,
        )

        const cmdToggle = screen.getByTestId('project-tool-call-toggle-acp-cmd')
        expect(cmdToggle).toHaveAttribute('title', longScript)
        const cmdText = within(cmdToggle).getByText(/python3/)
        expect(cmdText).toHaveClass('truncate')
        expect(cmdText).not.toHaveClass('shrink-0')

        const dynToggle = screen.getByTestId('project-tool-call-toggle-dyn-long')
        const dynTitle = within(dynToggle).getByText(longDynamicTitle)
        expect(dynTitle).toHaveClass('truncate')
        expect(dynTitle).not.toHaveClass('shrink-0')

        rerender(
            <ul>
                <ToolCallRow entry={acpCommand} isExpanded onToggleToolCallExpanded={() => {}} />
                <ToolCallRow entry={dynamicTool} isExpanded onToggleToolCallExpanded={() => {}} />
            </ul>,
        )
        const expandedCmd = screen.getByText((content, element) => element?.tagName === 'P' && content.includes("python3 - <<'EOF'"))
        expect(expandedCmd).toHaveClass('whitespace-pre-wrap', 'break-words')
        const expandedDyn = screen.getByText(longDynamicTitle, { selector: 'p' })
        expect(expandedDyn).toHaveClass('whitespace-pre-wrap', 'break-words')
    })

})

describe('shared primitives', () => {
    it('marks a selected side-panel row as current', () => {
        const { rerender } = render(<SidePanelRow tone="success" title="Implement CR-0143" meta="Implement Change · 39m" trailing="2" />)
        const row = screen.getByRole('button', { name: /Implement CR-0143/ })
        expect(row).not.toHaveAttribute('aria-current')
        expect(row).toHaveTextContent('Implement Change · 39m')
        expect(row).toHaveTextContent('2')
        rerender(<SidePanelRow tone="neutral" hollow selected title="Draft" />)
        expect(screen.getByRole('button', { name: 'Draft' })).toHaveAttribute('aria-current', 'true')
    })

})

describe('Transcript', () => {
    const at = '2026-10-01T10:00:00Z'
    const call = (id: string, extra: Partial<TranscriptToolCallEntry['toolCall']> = {}): ConversationTimelineEntry => ({
        id: `s-${id}`, kind: 'tool_call', role: 'system', timestamp: at,
        toolCall: { id, kind: 'command_execution', status: 'completed', title: 'Ran command', command: `run ${id}`, output: `${id} output`, filePaths: [], ...extra },
    })
    const message = (id: string, role: 'user' | 'assistant', content: string): ConversationTimelineEntry => ({ id, kind: 'message', role, content, timestamp: at, status: 'complete' })
    const thought = (id: string, status: 'streaming' | 'complete'): ConversationTimelineEntry => ({
        id, kind: 'message', role: 'assistant', content: `**Thought ${id}**\n\ndetails`, timestamp: at, status, presentation: 'thinking',
    })
    const view = (entries: ConversationTimelineEntry[], props: Partial<Parameters<typeof Transcript>[0]> = {}) => (
        <Transcript testIdPrefix="t" entries={entries} showThinking={false} formatTimestamp={() => ''} {...props} />
    )

    it('folds consecutive tool calls into one group whose lines expand, and keeps a lone call a plain row', () => {
        render(view([call('a'), call('b'), message('m', 'assistant', 'Between.'), call('c')]))
        const group = screen.getByTestId('t-tool-group-a')
        expect(group).toHaveTextContent('Ran 2 commands')
        expect(screen.queryByTestId('t-tool-call-toggle-a')).toBeNull()
        fireEvent.click(group)
        fireEvent.click(screen.getByTestId('t-tool-call-toggle-a'))
        expect(screen.getByText('a output')).toBeVisible()
        expect(screen.queryByTestId('t-tool-group-c')).toBeNull()
        expect(screen.getByTestId('t-tool-call-toggle-c')).toHaveTextContent('run c')
    })

    it('marks a hidden live thought, hides a finished one, and shows both on request', () => {
        const entries = [thought('live', 'streaming'), message('m', 'assistant', 'Answer.'), thought('done', 'complete')]
        const { rerender } = render(view(entries))
        expect(screen.getAllByText('Thinking')).toHaveLength(1)
        expect(screen.queryByText('Thought live')).toBeNull()
        expect(screen.queryByText('Thought done')).toBeNull()
        rerender(view(entries, { showThinking: true }))
        expect(screen.getByText('Thought live')).toBeVisible()
        expect(screen.getByText('Thought done')).toBeVisible()
        expect(screen.queryByText('Thinking')).toBeNull()
        // Readable without a click; each entry still collapses and reopens on its own.
        expect(screen.getAllByText('details')).toHaveLength(2)
        fireEvent.click(screen.getByTestId('t-thinking-toggle-done'))
        expect(screen.getAllByText('details')).toHaveLength(1)
        fireEvent.click(screen.getByTestId('t-thinking-toggle-done'))
        expect(screen.getAllByText('details')).toHaveLength(2)
    })

    it('keeps thoughts between tool calls visible when shown, and folds across them when hidden', () => {
        const entries = [call('a'), thought('between', 'complete'), call('b'), call('c')]
        const { rerender } = render(view(entries, { showThinking: true }))
        expect(screen.getByText('Thought between')).toBeVisible()
        expect(screen.getByTestId('t-tool-call-toggle-a')).toBeVisible()
        expect(screen.getByTestId('t-tool-group-b')).toHaveTextContent('Ran 2 commands')
        rerender(view(entries))
        expect(screen.queryByText('Thought between')).toBeNull()
        expect(screen.getByTestId('t-tool-group-a')).toHaveTextContent('Ran 3 commands')
    })

    it('fetches a truncated call\'s full output once when it opens with an output source, and never without one', async () => {
        const truncated = call('big', { output: 'preview', outputSize: 4096, outputTruncated: true })
        loadOutput.mockClear()
        const { unmount } = render(view([truncated]))
        fireEvent.click(screen.getByTestId('t-tool-call-toggle-big'))
        expect(screen.getByText('preview')).toBeVisible()
        expect(loadOutput).not.toHaveBeenCalled()
        unmount()

        render(view([truncated], { toolOutput: { scope: 'conv', load: loadOutput } }))
        const toggle = screen.getByTestId('t-tool-call-toggle-big')
        fireEvent.click(toggle)
        expect(await screen.findByText('full output')).toBeVisible()
        fireEvent.click(toggle)
        fireEvent.click(toggle)
        await waitFor(() => expect(screen.getByText('full output')).toBeVisible())
        expect(loadOutput).toHaveBeenCalledTimes(1)
        expect(loadOutput).toHaveBeenCalledWith(expect.objectContaining({ id: 's-big' }))
    })

    it('opens each assistant turn with a header carrying the worked meta, or renders one flat list', () => {
        const entries: ConversationTimelineEntry[] = [
            message('u1', 'user', 'Go.'),
            call('a'),
            { id: 'sep', kind: 'final_separator', role: 'system', timestamp: at, label: 'Worked for 16s' },
            message('a1', 'assistant', 'Done.'),
            message('u2', 'user', 'Again.'),
            message('a2', 'assistant', 'Done again.'),
        ]
        const { rerender } = render(view(entries))
        expect(screen.getAllByText('Spark', { selector: 'span' })).toHaveLength(2)
        expect(screen.getByTestId('t-assistant-turn-s-a')).toHaveTextContent(/worked 16s/)
        expect(screen.queryByText('Worked for 16s')).toBeNull()
        rerender(view(entries.filter((entry) => entry.kind !== 'final_separator'), { turns: false }))
        expect(screen.queryByText('Spark', { selector: 'span' })).toBeNull()
        expect(screen.getByText('Done again.')).toBeVisible()
    })

    it('lets a surface hide an entry with null and fall back to the default row with undefined', () => {
        render(view([message('u1', 'user', 'Hidden.'), message('a1', 'assistant', 'Default.'), message('a2', 'assistant', 'Replaced.')], {
            turns: false,
            renderEntry: (item) => item.id === 'u1' ? null : item.id === 'a2' ? <li data-testid="custom">Custom</li> : undefined,
        }))
        expect(screen.queryByText('Hidden.')).toBeNull()
        expect(screen.getByText('Default.')).toBeVisible()
        expect(screen.getByTestId('custom')).toHaveTextContent('Custom')
        expect(screen.queryByText('Replaced.')).toBeNull()
    })
})

describe('Transcript opened at its end', () => {
    afterEach(() => vi.restoreAllMocks())
    const messages = (prefix: string, count: number): ConversationTimelineEntry[] => Array.from({ length: count }, (_, index) => ({
        id: `${prefix}${index}`, kind: 'message', role: 'user', content: `${prefix}${index}.`, timestamp: '2026-10-01T10:00:00Z', status: 'complete',
    }))
    // jsdom lays nothing out: every row is 50px tall in a 400px scroller.
    const layOut = () => {
        vi.spyOn(Element.prototype, 'clientHeight', 'get').mockReturnValue(400)
        vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) { return this.querySelectorAll('li').length * 50 })
    }
    const view = (entries: ConversationTimelineEntry[], startsAtEnd = true, more = false) => (
        <div data-testid="scroller" style={{ overflowY: 'auto' }}>
            {more && <button data-load>Load older messages</button>}
            <Transcript entries={entries} testIdPrefix="t" showThinking={false} formatTimestamp={(value) => value} startsAtEnd={startsAtEnd} />
        </div>
    )
    const shown = () => screen.getAllByRole('listitem').map((row) => /[a-z]\d+\./.exec(row.textContent!)![0])

    it('mounts the newest rows first, or every row when it opens elsewhere', () => {
        const first = renderToStaticMarkup(view(messages('m', 200)))
        expect(first).toContain('m199.')
        expect(first).not.toContain('m0.')
        expect(renderToStaticMarkup(view(messages('m', 200), false))).toContain('m0.')
    })

    it('holds the first visible row when the last page removes the load button', async () => {
        layOut()
        const entries = messages('m', 20)
        const { rerender } = render(view(entries, true, true))
        const scroller = screen.getByTestId('scroller')
        let y = 0
        // The browser clamps scrollTop at zero. The button takes 36px until the older rows arrive.
        Object.defineProperties(scroller, {
            scrollTop: { get: () => y, set: (value: number) => { y = Math.max(0, value) } },
            scrollHeight: { get: () => scroller.querySelectorAll('li').length * 50 + (scroller.querySelector('[data-load]') ? 36 : 0) },
        })
        await waitFor(() => expect(shown()).toHaveLength(20))
        scroller.scrollTop = 0
        rerender(view([...messages('o', 1), ...entries], false))
        await waitFor(() => expect(shown()).toHaveLength(21))
        expect(scroller.scrollTop).toBe(50 - 36)
    })

    it('then mounts every older row in order, holding the reading place', async () => {
        layOut()
        const entries = messages('m', 200)
        const { rerender } = render(view(entries))
        await waitFor(() => expect(shown()).toEqual(entries.map((item) => `${item.id}.`)))
        // An older page arrives above someone reading 100px down.
        const scroller = screen.getByTestId('scroller')
        scroller.scrollTop = 100
        const older = messages('o', 60)
        rerender(view([...older, ...entries], false))
        await waitFor(() => expect(shown()).toHaveLength(260))
        expect(shown()[0]).toBe('o0.')
        expect(scroller.scrollTop).toBe(100 + 60 * 50)
        // Another chat starts over from its own rows.
        rerender(view(messages('n', 120)))
        await waitFor(() => expect(shown()).toEqual(messages('n', 120).map((item) => `${item.id}.`)))
    })
})
