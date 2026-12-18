import { useCallback, useSyncExternalStore } from 'react'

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

interface EntryState {
    draft?: string
    error: string | null
    saving: boolean
}

const EMPTY_ENTRY: Readonly<EntryState> = Object.freeze({ error: null, saving: false })

// Keyed by `${environmentId ?? 'local'}:${conversationId}` so drafts, errors, and in-flight saves
// never bleed across chats or environments.
const entries = new Map<string, EntryState>()
const listeners = new Set<() => void>()

const entryKey = (conversationId: string, environmentId: string | null) =>
    `${environmentId ?? 'local'}:${conversationId}`

function emit() {
    listeners.forEach((listener) => listener())
}

function subscribe(listener: () => void) {
    listeners.add(listener)
    return () => {
        listeners.delete(listener)
    }
}

function readEntry(key: string | null): Readonly<EntryState> {
    if (!key) return EMPTY_ENTRY
    return entries.get(key) ?? EMPTY_ENTRY
}

function updateEntry(key: string, updater: (previous: Readonly<EntryState>) => EntryState) {
    const next = updater(entries.get(key) ?? EMPTY_ENTRY)
    if (next.draft === undefined && next.error === null && !next.saving) {
        entries.delete(key)
    } else {
        entries.set(key, next)
    }
    emit()
}

export function resetConversationInstructionsStateForTests() {
    if (entries.size === 0) return
    entries.clear()
    emit()
}

/**
 * Persistent instructions editor state for an existing local ordinary chat.
 * Returns `null` on linked environments, unsent/deleted/unavailable chats, and run nodes.
 */
export function useConversationInstructions(
    conversation: NormalizedConversationRecord | null,
    unavailable: boolean,
): ConversationInstructionsController | null {
    const { activeEnvironmentId } = useActiveEnvironment()
    const eligible = Boolean(
        activeEnvironmentId === null
        && conversation
        && !unavailable
        && !conversation.deleted
        && conversation.scope === 'workspace'
        && conversation.revision !== '0',
    )
    const conversationId = eligible && conversation ? conversation.conversation_id : null
    const revision = eligible && conversation ? conversation.revision : '0'
    const savedInstructions = eligible && conversation ? (conversation.instructions ?? '').trim() : ''
    const key = conversationId ? entryKey(conversationId, null) : null

    const entry = useSyncExternalStore(subscribe, () => readEntry(key))

    const setDraft = useCallback((value: string) => {
        if (!key) return
        updateEntry(key, (previous) => ({
            ...previous,
            draft: value,
            error: null,
        }))
    }, [key])

    const revert = useCallback(() => {
        if (!key) return
        updateEntry(key, (previous) => ({
            ...previous,
            draft: undefined,
            error: null,
        }))
    }, [key])

    const save = useCallback(async (): Promise<boolean> => {
        if (!conversationId || !key) return false
        const currentEnv = getActiveEnvironmentId()
        if (currentEnv !== null || currentEnv !== activeEnvironmentId) return false
        const currentEntry = readEntry(key)
        if (currentEntry.saving) return false

        const rawDraft = currentEntry.draft !== undefined ? currentEntry.draft : savedInstructions
        const trimmed = rawDraft.trim()
        if (utf8ByteLength(trimmed) > MAX_CONVERSATION_INSTRUCTIONS_BYTES) {
            updateEntry(key, (previous) => ({
                ...previous,
                draft: rawDraft,
                error: 'Conversation instructions cannot exceed 32 KiB.',
            }))
            return false
        }
        if (trimmed === savedInstructions) {
            updateEntry(key, (previous) => ({
                ...previous,
                draft: undefined,
                error: null,
            }))
            return true
        }

        const targetId = conversationId
        const targetRevision = revision
        const targetKey = key

        updateEntry(targetKey, (previous) => ({
            ...previous,
            draft: rawDraft,
            saving: true,
            error: null,
        }))

        try {
            await updateConversationInstructionsValidated(targetId, trimmed, null)
            if (getActiveEnvironmentId() === null) {
                useStore.getState().commitHomeConversationCache((current) =>
                    applyConversationInstructionsToCache(current, targetId, trimmed || null, targetRevision),
                )
            }
            updateEntry(targetKey, (previous) => ({
                ...previous,
                // Preserve any newer edits typed while the save was in flight.
                draft: previous.draft === rawDraft ? undefined : previous.draft,
                saving: false,
                error: null,
            }))
            return true
        } catch (error) {
            updateEntry(targetKey, (previous) => ({
                ...previous,
                draft: previous.draft !== undefined ? previous.draft : rawDraft,
                saving: false,
                error: extractApiErrorMessage(error, 'Could not save instructions.'),
            }))
            return false
        }
    }, [activeEnvironmentId, conversationId, key, revision, savedInstructions])

    if (!eligible || !conversationId) return null

    const draft = entry.draft !== undefined ? entry.draft : savedInstructions
    const trimmed = draft.trim()
    const byteLength = utf8ByteLength(trimmed)
    const isOverLimit = byteLength > MAX_CONVERSATION_INSTRUCTIONS_BYTES
    const isDirty = trimmed !== savedInstructions

    return {
        conversationId,
        savedInstructions,
        draft,
        byteLength,
        maxBytes: MAX_CONVERSATION_INSTRUCTIONS_BYTES,
        isDirty,
        isOverLimit,
        saving: entry.saving,
        error: entry.error,
        setDraft,
        revert,
        save,
    }
}
