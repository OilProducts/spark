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

const edge = (blocks: readonly Block[], index: number) => ({ id: idOf(blocks[index]), atStart: index === 0 })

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
export class HoldPlace extends Component<{ firstId: string | undefined; listRef: RefObject<Element | null>; children: ReactNode }> {
    getSnapshotBeforeUpdate(previous: { firstId: string | undefined }): number | null {
        const scroller = previous.firstId === this.props.firstId ? null : scrollerOf(this.props.listRef.current)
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
export function useTailFirst(blocks: readonly Block[], startsAtEnd: boolean, listRef: RefObject<Element | null>) {
    // Held by entry, as blocks regroup and older ones arrive before it.
    const [first, setFirst] = useState<{ id: string; atStart: boolean } | null>(null)
    let start = first === null ? -1 : blocks.findIndex((block) => holds(block, first.id))
    if (start < 0 && blocks.length > 0) {
        start = startsAtEnd ? windowBefore(blocks, blocks.length) : 0
        setFirst(edge(blocks, start))
    } else if (first?.atStart && start > 0) {
        // Mount the first batch as the load button disappears. An empty prepend would
        // need a negative scrollTop to hold the first row, which browsers clamp to zero.
        start = windowBefore(blocks, start)
        setFirst(edge(blocks, start))
    }

    // Before the first paint: the estimate may fall short of the view.
    useLayoutEffect(() => {
        if (start <= 0) return
        const scroller = scrollerOf(listRef.current)
        if (!scroller?.clientHeight) setFirst(edge(blocks, 0))
        else if (scroller.scrollHeight <= scroller.clientHeight) {
            setFirst(edge(blocks, Math.max(0, start - Math.ceil((blocks.length - start) / 3))))
        }
    }, [start, blocks, listRef])

    useEffect(() => {
        if (start > 0) startTransition(() => setFirst(edge(blocks, windowBefore(blocks, start))))
    }, [start, blocks])

    return { firstBlock: start, firstId: first?.id }
}
