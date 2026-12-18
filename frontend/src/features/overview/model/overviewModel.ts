import type { ConversationSummaryResponse } from '@/lib/api/conversationsApi'
import type { AttentionItem } from '@/lib/api/attentionApi'
import { getActiveEnvironmentId } from '@/lib/activeEnvironment'

export type Chat = ConversationSummaryResponse
export const timeOf = (value: string | null | undefined) => Date.parse(value ?? '') || 0

export function chatPreview(chat: Chat) {
    const text = chat.last_message_preview
    if (!text || chat.last_message_role !== 'user') return text
    // Inbox batches are carried in user turns. Their delivery instructions aren't the owner's words.
    return /^\[Inbox: \d+ events? delivered asynchronously/.test(text) ? 'Inbox delivery' : `You · ${text}`
}

export function lastChat(chats: Chat[]): Chat | null {
    return chats.reduce<Chat | null>((latest, chat) =>
        !latest || timeOf(chat.updated_at) > timeOf(latest.updated_at) ? chat : latest, null)
}

export function hasUnread(attention: AttentionItem[], attentionWatermark = readAttentionWatermark()): boolean {
    return attention.some((item) => attentionWatermark === null || timeOf(item.updated_at) > attentionWatermark)
}

// The newest server time the Overview has shown in each environment; null before the first visit.
const listeners = new Set<() => void>()
const environmentKey = () => `spark.overview_attention_watermark:${getActiveEnvironmentId() ?? 'local'}`

export function readAttentionWatermark(): number | null {
    try {
        const value = window.localStorage.getItem(environmentKey())
        return value === null ? null : Number(value) || 0
    } catch {
        return null
    }
}

/** Moves a watermark forward to the newest of the given times; never back, and not at all without times. */
export function markAttentionSeen(attention: AttentionItem[]) {
    const times = attention.map((item) => timeOf(item.updated_at))
    const current = readAttentionWatermark()
    const newest = Math.max(...times)
    if (times.length === 0 || (current !== null && newest <= current)) return
    try {
        window.localStorage.setItem(environmentKey(), String(newest))
    } catch {
        // Ignore storage failures (private mode, quota, etc.)
    }
    listeners.forEach((listener) => listener())
}

export function subscribeWatermarks(listener: () => void) {
    listeners.add(listener)
    return () => { listeners.delete(listener) }
}
