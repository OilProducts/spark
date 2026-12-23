import { Component, startTransition, useEffect, useLayoutEffect, useState, type ReactNode, type RefObject } from 'react'
import type { TranscriptBlock } from './groupTranscript'

type Block = TranscriptBlock<{ id: string; content?: string }>

const holds = (block: Block, id: string) => block.kind === 'tool_group' ? block.members.some(({ item }) => item.id === id) : block.item.id === id
const idOf = (block: Block) => block.kind === 'tool_group' ? block.members[0].item.id : block.item.id

/** About a line per 80 characters or line of text. Only how much mounts at a time depends on it. */
function roughHeight(block: Block): number {
    const text = block.kind === 'item' ? block.item.content ?? '' : ''
    return 40 + 22 * (text.length / 80 + text.split(/\n+/).length - 1)
}

/** The first of the blocks before `end` that fill a window; at least one. */
function windowBefore(blocks: readonly Block[], end: number): number {
    let start = end
    for (let height = window.innerHeight; start > 0 && height > 0;) height -= roughHeight(blocks[--start])
    return start
}

function scrollerOf(element: Element | null): Element | null {
    let parent = element?.parentElement ?? null
    while (parent && !['auto', 'scroll'].includes(getComputedStyle(parent).overflowY)) parent = parent.parentElement
    return parent
}

/** Holds what is in view in place, measured up from the end, when blocks mount or arrive before it. */
export class HoldPlace extends Component<{ start: number; listRef: RefObject<Element | null>; children: ReactNode }> {
    getSnapshotBeforeUpdate(previous: { start: number }): number | null {
        const scroller = previous.start === this.props.start ? null : scrollerOf(this.props.listRef.current)
        return scroller && scroller.scrollHeight - scroller.scrollTop
    }

    componentDidUpdate(_props: unknown, _state: unknown, fromEnd: number | null) {
        const scroller = fromEnd === null ? null : scrollerOf(this.props.listRef.current)
        if (scroller) scroller.scrollTop = scroller.scrollHeight - fromEnd!
    }

    render() {
        return this.props.children
    }
}

/**
 * The index of the first block to mount. A long chat opened at its end first mounts the blocks
 * that fill its view, then the ones before them, a window at a time without blocking input, until
 * every block is mounted. An older page that loads later mounts the same way. `HoldPlace` keeps
 * what is in view where it is meanwhile.
 */
export function useTailFirst(blocks: readonly Block[], startsAtEnd: boolean, listRef: RefObject<Element | null>): number {
    // Held by entry, as blocks regroup and older ones arrive before it.
    const [firstId, setFirstId] = useState<string | null>(null)
    let start = firstId === null ? -1 : blocks.findIndex((block) => holds(block, firstId))
    if (start < 0 && blocks.length > 0) {
        // Another chat, or an entry no longer shown: start over.
        start = startsAtEnd ? windowBefore(blocks, blocks.length) : 0
        setFirstId(idOf(blocks[start]))
    }

    // Before the first paint: the estimate may fall short of the view.
    useLayoutEffect(() => {
        if (start <= 0) return
        const scroller = scrollerOf(listRef.current)
        if (!scroller?.clientHeight) setFirstId(idOf(blocks[0]))
        else if (scroller.scrollHeight <= scroller.clientHeight) {
            setFirstId(idOf(blocks[Math.max(0, start - Math.ceil((blocks.length - start) / 3))]))
        }
    }, [start, blocks, listRef])

    useEffect(() => {
        if (start > 0) startTransition(() => setFirstId(idOf(blocks[windowBefore(blocks, start)])))
    }, [start, blocks])

    return start
}
