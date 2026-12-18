import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { markAttentionSeen, readAttentionWatermark } from '@/features/overview/model/overviewModel'
import { markChatRead, readChatReadState } from '@/features/projects/model/chatReadState'
import type { AttentionItem } from '@/lib/api/attentionApi'
import { useStore } from '@/store'
import { switchEnvironment } from '@/test/environments'

// Each environment's browser state lives under its own keys: the same names in another never touch it.
beforeEach(() => {
    useStore.setState(useStore.getInitialState(), true)
})

afterEach(() => {
    vi.useRealTimers()
    vi.resetAllMocks()
})

it('keeps the Overview watermarks per environment', async () => {
    const seen = (at: string) => {
        markAttentionSeen([{ updated_at: at } as AttentionItem])
    }
    seen('2026-11-01T00:00:00Z')
    await switchEnvironment('env-r')
    expect(readAttentionWatermark()).toBeNull()
    seen('2026-11-20T00:00:00Z')

    await switchEnvironment(null)
    expect(readAttentionWatermark()).toEqual(Date.parse('2026-11-01T00:00:00Z'))
    await switchEnvironment('env-r')
    expect(readAttentionWatermark()).toEqual(Date.parse('2026-11-20T00:00:00Z'))
})

it('keeps chat read state per environment', async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    vi.setSystemTime(1_000)
    markChatRead('conversation-1', '5')
    await switchEnvironment('env-r')
    vi.setSystemTime(2_000)
    expect(readChatReadState()).toEqual({ since: 2_000, revisions: {} })
    markChatRead('conversation-1', '9')

    await switchEnvironment(null)
    expect(readChatReadState()).toEqual({ since: 1_000, revisions: { 'conversation-1': '5' } })
    await switchEnvironment('env-r')
    expect(readChatReadState()).toEqual({ since: 2_000, revisions: { 'conversation-1': '9' } })
})

it("keeps an environment's chat read state steady when storage refuses writes", async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    vi.setSystemTime(1_000)
    const local = readChatReadState()
    const setItem = vi.spyOn(window.localStorage, 'setItem').mockImplementation(() => { throw new DOMException('Full', 'QuotaExceededError') })
    try {
        // A new environment's first read cannot be stored; its snapshot is still one object.
        await switchEnvironment('env-full')
        vi.setSystemTime(2_000)
        const fresh = readChatReadState()
        vi.setSystemTime(3_000)
        expect(readChatReadState()).toBe(fresh)
        expect(fresh).toEqual({ since: 2_000, revisions: {} })

        markChatRead('conversation-1', '9')
        const read = readChatReadState()
        expect(read).toEqual({ since: 2_000, revisions: { 'conversation-1': '9' } })
        expect(readChatReadState()).toBe(read)

        await switchEnvironment(null)
        expect(readChatReadState()).toBe(local)
    } finally {
        setItem.mockRestore()
    }
})
