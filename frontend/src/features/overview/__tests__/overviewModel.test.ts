import { beforeEach, describe, expect, it } from 'vitest'

import type { AttentionItem } from '@/lib/api/attentionApi'
import {
    chatPreview,
    hasUnread,
    lastChat,
    markAttentionSeen,
    readAttentionWatermark,
    type Chat,
} from '../model/overviewModel'

const chat = (id: string, updatedAt: string): Chat => ({
    conversation_id: id, project_path: '/work/app', title: id, created_at: updatedAt, updated_at: updatedAt, revision: 1,
})
const at = (value: string) => Date.parse(value)

it('distinguishes owner messages from automatic inbox batches in previews', () => {
    const row = { ...chat('a', ''), last_message_role: 'user' }
    expect(chatPreview({ ...row, last_message_preview: 'Use the first option' })).toBe('You · Use the first option')
    expect(chatPreview({ ...row, last_message_preview: '[Inbox: 1 event delivered asynchronously (peer message). Peer messages come' })).toBe('Inbox delivery')
})

describe('most recently updated chat', () => {
    it('uses the most recently updated chat across the list', () => {
        const latest = chat('a', '2026-10-02T10:00:00Z')
        expect(lastChat([latest, chat('b', '2026-10-02T09:00:00Z')])).toBe(latest)
    })

    it('has nothing to show without chats', () => {
        expect(lastChat([])).toBeNull()
    })
})

describe('needs you dot', () => {
    beforeEach(() => window.localStorage.clear())
    const question = (id: string, updatedAt: string): AttentionItem => ({ kind: 'chat_question', id, title: id, project_path: '/work/app', updated_at: updatedAt })

    it('shows for any pending attention before the first visit, and clears once shown', () => {
        const item = question('chat-a', '2026-09-01T08:00:00Z')
        expect(hasUnread([item])).toBe(true)
        markAttentionSeen([item])
        expect(hasUnread([item])).toBe(false)
    })

    it('shows again for a reopened request, which carries a later update time', () => {
        markAttentionSeen([question('chat-a', '2026-10-02T10:00:00Z')])
        expect(hasUnread([])).toBe(false)
        expect(hasUnread([question('chat-a', '2026-10-02T11:00:00Z')])).toBe(true)
    })

    it('never moves the watermark backward, and not before attention loads', () => {
        markAttentionSeen([])
        expect(readAttentionWatermark()).toBeNull()
        markAttentionSeen([question('b', '2026-10-02T11:00:00Z')])
        markAttentionSeen([question('a', '2026-10-02T10:00:00Z')])
        expect(readAttentionWatermark()).toBe(at('2026-10-02T11:00:00Z'))
    })
})
