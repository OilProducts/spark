import { create } from 'zustand'

import { getActiveEnvironmentId, useActiveEnvironment } from '@/lib/activeEnvironment'
import {
    MAX_CONVERSATION_INSTRUCTIONS_BYTES,
    updateConversationInstructionsValidated,
    utf8ByteLength,
} from '@/lib/api/workspaceApi'
import { useStore } from '@/store'
import {
    applyConversationInstructionsToCache,
    extractApiErrorMessage,
    type NormalizedConversationRecord,
} from '../model/projectsHomeState'

export interface ConversationInstructionsController {
    conversationId: string
    savedInstructions: string
    draft: string
    byteLength: number
    maxBytes: number
    isDirty: boolean
    isOverLimit: boolean
    saving: boolean
    error: string | null
    setDraft: (value: string) => void
    revert: () => void
    save: () => Promise<boolean>
}

// Local chats only. Keep unsaved edits when switching chats, even mid-save.
type Entry = { draft: string; saving?: boolean; error?: string }
const useDrafts = create<Map<string, Entry>>(() => new Map())

function setEntry(id: string, entry?: Entry) {
    const drafts = new Map(useDrafts.getState())
    if (entry) drafts.set(id, entry)
    else drafts.delete(id)
    useDrafts.setState(drafts, true)
}

export function resetConversationInstructionsStateForTests() {
    useDrafts.setState(new Map(), true)
}

export function useConversationInstructions(
    conversation: NormalizedConversationRecord | null,
    unavailable: boolean,
): ConversationInstructionsController | null {
    const { activeEnvironmentId } = useActiveEnvironment()
    const entry = useDrafts(drafts => conversation ? drafts.get(conversation.conversation_id) : undefined)
    if (activeEnvironmentId !== null || unavailable || !conversation || conversation.deleted
        || conversation.scope !== 'workspace' || conversation.revision === '0') return null

    const { conversation_id: conversationId, revision } = conversation
    const savedInstructions = conversation.instructions?.trim() ?? ''
    const draft = entry?.draft ?? savedInstructions
    const trimmed = draft.trim()
    const byteLength = utf8ByteLength(trimmed)
    const isOverLimit = byteLength > MAX_CONVERSATION_INSTRUCTIONS_BYTES
    const isDirty = trimmed !== savedInstructions

    async function save() {
        if (getActiveEnvironmentId() !== null || isOverLimit || !isDirty) return false
        const current = useDrafts.getState().get(conversationId)
        if (current?.saving || current?.draft !== draft) return false
        setEntry(conversationId, { draft, saving: true })
        try {
            await updateConversationInstructionsValidated(conversationId, trimmed, null)
            if (getActiveEnvironmentId() === null) {
                useStore.getState().commitHomeConversationCache(cache =>
                    applyConversationInstructionsToCache(cache, conversationId, trimmed || null, revision),
                )
            }
            setEntry(conversationId)
            return true
        } catch (error) {
            setEntry(conversationId, { draft, error: extractApiErrorMessage(error, 'Could not save instructions.') })
            return false
        }
    }

    return {
        conversationId,
        savedInstructions,
        draft,
        byteLength,
        maxBytes: MAX_CONVERSATION_INSTRUCTIONS_BYTES,
        isDirty,
        isOverLimit,
        saving: entry?.saving ?? false,
        error: entry?.error ?? null,
        setDraft: value => setEntry(conversationId, { draft: value }),
        revert: () => setEntry(conversationId),
        save,
    }
}
