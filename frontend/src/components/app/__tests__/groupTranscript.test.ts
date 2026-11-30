import { describe, expect, it } from 'vitest'

import { groupBlocks, groupTranscript, subagentTree, summarizeToolGroup, type TranscriptBlock, type TranscriptItemClass } from '@/components/app/transcript/groupTranscript'
import type { TranscriptToolCall } from '@/components/app/transcript/SegmentRows'

type Item =
    | { kind: 'tool'; toolCall: TranscriptToolCall }
    | { kind: 'thinking'; id: string; parentCallId?: string }
    | { kind: 'message'; id: string; parentCallId?: string }

const call = (id: string, overrides: Partial<TranscriptToolCall> = {}): Item => ({
    kind: 'tool',
    toolCall: { id, kind: 'command_execution', status: 'completed', title: 'Ran command', command: `cmd ${id}`, filePaths: [], ...overrides },
})
const thinking = (id: string, parentCallId?: string): Item => ({ kind: 'thinking', id, parentCallId })
const message = (id: string, parentCallId?: string): Item => ({ kind: 'message', id, parentCallId })
const id = (item: Item) => item.kind === 'tool' ? item.toolCall.id : item.id

const classify = (item: Item): TranscriptItemClass =>
    item.kind === 'tool' ? { kind: 'tool_call', toolCall: item.toolCall } : { kind: 'other', parentCallId: item.parentCallId }

// A subagent's own entries grouped the way its thread groups them.
const shape = (items: Item[]) => {
    const { topLevel, childrenOf } = subagentTree(items, classify)
    const shapeBlocks = (blocks: TranscriptBlock<Item>[]): string[] => blocks.map((block) =>
        block.kind === 'item' ? id(block.item)
            : block.kind === 'subagent' ? `${block.id}{${shapeBlocks(groupBlocks(block.children, classify, childrenOf)).join(' ')}}`
                : `[${block.members.map((member) => member.toolCall.id).join(' ')}]`)
    return shapeBlocks(groupBlocks(topLevel, classify, childrenOf))
}

describe('groupTranscript', () => {
    it('never folds a subagent: it is its own block holding all its own entries, recursively', () => {
        const items = [
            message('m1'), call('a'), call('agent', { kind: 'subagent' }),
            thinking('t1', 'agent'), call('c1', { parentCallId: 'agent' }), call('c2', { parentCallId: 'agent' }), message('note', 'agent'),
            call('inner', { kind: 'subagent', parentCallId: 'agent' }), call('deep', { parentCallId: 'inner' }),
            call('b'), call('orphan', { parentCallId: 'missing' }), message('m2'),
        ]
        expect(shape(items)).toEqual(['m1', '[a]', 'agent{t1 [c1 c2] note inner{[deep]}}', '[b]', 'm2'])
        const agent = groupTranscript(items, classify)[2]
        expect(agent.kind === 'subagent' ? agent.children.map(id) : null).toEqual(['t1', 'c1', 'c2', 'note', 'inner'])
    })

    it('attaches an entry to its subagent wherever either sits, and keeps one whose subagent is not loaded out of the main thread', () => {
        const items = [
            call('early', { parentCallId: 'agent' }), message('inbetween'), call('agent', { kind: 'subagent' }),
            call('deep', { parentCallId: 'inner' }), call('inner', { kind: 'subagent', parentCallId: 'agent' }),
        ]
        expect(shape(items)).toEqual(['inbetween', 'agent{[early] inner{[deep]}}'])
        // Before its subagent arrives, or past the loaded history, a child waits out of view; so does a malformed cycle.
        expect(shape([message('note', 'agent'), call('early', { parentCallId: 'agent' }), message('m1')])).toEqual(['m1'])
        expect(shape([
            call('self', { kind: 'subagent', parentCallId: 'self' }),
            call('x', { kind: 'subagent', parentCallId: 'y' }), call('y', { kind: 'subagent', parentCallId: 'x' }), message('m1'),
        ])).toEqual(['m1'])
    })

    it('keeps a subagent\'s first call per id, dropping a repeat, even one naming itself its parent', () => {
        const items = [call('a', { kind: 'subagent' }), call('a', { kind: 'subagent', parentCallId: 'a' }), message('note', 'a'), call('a', { kind: 'subagent' }), message('m1')]
        const blocks = groupTranscript(items, classify)
        expect(blocks.map((block) => block.kind === 'subagent' ? `${block.id}:${block.children.map(id).join(',')}` : block.kind)).toEqual(['a:note', 'item'])
        expect(blocks[0].kind === 'subagent' && blocks[0].item).toBe(items[0])
    })

    it('folds only directly consecutive tool calls; a message or thinking ends the group', () => {
        expect(shape([message('m1'), call('a'), call('b'), message('m2'), call('c')]))
            .toEqual(['m1', '[a b]', 'm2', '[c]'])
        expect(shape([thinking('t0'), call('a'), thinking('t1'), call('b'), call('c'), thinking('t2'), thinking('t3'), call('d'), thinking('t4')]))
            .toEqual(['t0', '[a]', 't1', '[b c]', 't2', 't3', '[d]', 't4'])
    })

    it('names a group after its first call and summarizes it', () => {
        const [block] = groupTranscript([
            call('a'), call('b', { status: 'failed' }), call('c', { kind: 'file_change', command: null, filePaths: ['x.ts'] }),
            call('d', { kind: 'dynamic_tool', command: null, status: 'running' }),
        ], classify)
        expect(block.kind).toBe('tool_group')
        if (block.kind !== 'tool_group') return
        expect(block.id).toBe('tool-group:a')
        expect(block.summary).toEqual({ commands: 2, files: 1, tools: 1, failed: 1, running: true, label: 'Ran 2 commands, edited 1 file, used 1 tool' })
    })

})

describe('summarizeToolGroup', () => {
    const tool = (kind: TranscriptToolCall['kind'], status: TranscriptToolCall['status'] = 'completed'): TranscriptToolCall =>
        ({ id: kind, kind, status, title: kind, filePaths: [] })

    it.each([
        [[tool('command_execution')], 'Ran 1 command'],
        [[tool('command_execution'), tool('command_execution')], 'Ran 2 commands'],
        [[tool('file_change'), tool('file_change')], 'Edited 2 files'],
        [[tool('dynamic_tool')], 'Used 1 tool'],
        [[tool('file_change'), tool('command_execution')], 'Ran 1 command, edited 1 file'],
    ])('labels %j as %s', (calls, label) => {
        expect(summarizeToolGroup(calls).label).toBe(label)
    })

    it('counts the files edit calls changed, not the calls', () => {
        const edit = (paths: string[]): TranscriptToolCall => ({
            ...tool('file_change'), filePaths: [], fileChanges: paths.map((path) => ({ path, diff: '+x\n' })),
        })
        expect(summarizeToolGroup([edit(['a', 'b', 'c'])]).label).toBe('Edited 3 files')
        expect(summarizeToolGroup([edit(['a']), edit(['a']), tool('command_execution')]).label).toBe('Ran 1 command, edited 1 file')
    })

    it('counts failures and reports a running call', () => {
        expect(summarizeToolGroup([tool('command_execution', 'failed'), tool('command_execution', 'failed'), tool('command_execution', 'yielded')]))
            .toMatchObject({ failed: 2, running: false })
        expect(summarizeToolGroup([tool('command_execution', 'running')])).toMatchObject({ failed: 0, running: true })
    })
})
