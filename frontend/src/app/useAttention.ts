import { useEffect, useRef, useSyncExternalStore } from 'react'

import { useStore } from '@/store'
import { requestNavigation } from '@/state/workspaceSlice'
import { revealSelection } from '@/components/app/view-layout'
import { answerUserRequest, ATTENTION_CHANGED_EVENT, fetchPendingAttention, type AttentionItem } from '@/lib/api/attentionApi'
export { answerUserRequest, type AttentionItem }
import { triggerKey } from '@/lib/api/triggersApi'
export { triggerKey }
import { getActiveEnvironmentId, getActiveEnvironmentState, selectEnvironment, useActiveEnvironment } from '@/lib/activeEnvironment'
import { peerEnvironment } from '@/lib/peerEnvironment'
import type { ConversationPeerIdentity } from '@/features/projects/model/types'
import { formatDate, formatTime } from '@/lib/format'

/** The open chat's heading, which takes focus when a chat is opened from elsewhere. */
export const CHAT_HEADING_ID = 'chat-title'

const ATTENTION_POLL_MS = 15_000

export const ATTENTION_KIND_LABELS: Record<AttentionItem['kind'], string> = {
    chat_question: 'Chat waiting for your answer',
    user_request: 'Request for you',
}

/** Stable identity of an attention item across polls and surfaces. */
export function attentionItemKey(item: Pick<AttentionItem, 'kind' | 'id'>): string {
    return `${item.kind}:${item.id}`
}

/** Only LocalOwner (this machine, not a proxied remote link) can answer human requests. */
export function useCanAnswerUserRequest(): boolean {
    return useActiveEnvironment().activeEnvironmentId === null
}

export function attentionTitle(item: AttentionItem): string {
    return item.title || item.conversation_handle || item.id
}

/**
 * When each item came in: "12:52 AM" today, a date before. Items with one title that share a
 * minute today, show the second too, so each tells apart.
 */
export function attentionTimes(items: AttentionItem[], now: number): (item: AttentionItem) => string {
    const today = new Date(now).toDateString()
    const key = (item: AttentionItem) => `${attentionTitle(item)}\n${formatDate(item.updated_at, now)}`
    const counts = new Map<string, number>()
    items.forEach((item) => counts.set(key(item), (counts.get(key(item)) ?? 0) + 1))
    return (item) => (counts.get(key(item)) ?? 0) > 1 && new Date(item.updated_at).toDateString() === today
        ? formatTime(item.updated_at, true)
        : formatDate(item.updated_at, now)
}

// One shared list for every view that shows it, so the Inbox and the Overview never disagree.
let attentionItems: AttentionItem[] | null = null
// Whether the latest check failed: an empty list is then unknown, not an all-clear.
let attentionFailed = false
const attentionListeners = new Set<() => void>()
let attentionRequest = 0
let attentionGeneration = 0

/** Clears cached attention and cancels in-flight polls when switching environments. */
export function resetAttentionState() {
    attentionRequest += 1
    attentionGeneration += 1
    attentionItems = null
    attentionFailed = false
    attentionListeners.forEach((listener) => listener())
}

/** Monotonic generation bumped whenever attention state resets (e.g. on environment switch). */
export function useAttentionGeneration(): number {
    return useSyncExternalStore(subscribeAttention, () => attentionGeneration)
}

/** Fetches pending attention now; anything that answers or resolves an item calls this so the Inbox clears at once. */
export function refreshAttention() {
    const request = ++attentionRequest
    fetchPendingAttention()
        .then((next) => {
            if (request !== attentionRequest) return
            attentionItems = next
            attentionFailed = false
            attentionListeners.forEach((listener) => listener())
        })
        .catch(() => {
            // A failed check keeps the last known items and says it failed.
            if (request !== attentionRequest || attentionFailed) return
            attentionFailed = true
            attentionListeners.forEach((listener) => listener())
        })
}

function subscribeAttention(listener: () => void) {
    attentionListeners.add(listener)
    if (attentionListeners.size === 1) {
        refreshAttention()
        const interval = window.setInterval(refreshAttention, ATTENTION_POLL_MS)
        window.addEventListener('focus', refreshAttention)
        window.addEventListener(ATTENTION_CHANGED_EVENT, refreshAttention)
        stopAttentionPolling = () => {
            window.clearInterval(interval)
            window.removeEventListener('focus', refreshAttention)
            window.removeEventListener(ATTENTION_CHANGED_EVENT, refreshAttention)
        }
    }
    return () => {
        attentionListeners.delete(listener)
        if (attentionListeners.size === 0) stopAttentionPolling()
    }
}
let stopAttentionPolling = () => {}

/** Pending attention, polled and refreshed when a chat's status changes; null until the first fetch resolves. */
export function useAttentionItems() {
    const items = useSyncExternalStore(subscribeAttention, () => attentionItems)
    const waitingChats = useStore((state) => Object.values(state.homeConversationCache.summariesByProjectPath).flat()
        .filter((chat) => chat.needs_attention).map((chat) => chat.conversation_id).join(','))
    const firstStatuses = useRef(waitingChats)
    useEffect(() => {
        if (waitingChats !== firstStatuses.current) refreshAttention()
    }, [waitingChats])
    return items
}

/** Whether the latest check for pending attention failed; views say so instead of "nothing is waiting". */
export function useAttentionFailed() {
    return useSyncExternalStore(subscribeAttention, () => attentionFailed)
}

/** Map of `kind:id` -> `updated_at` when snoozed, scoped per environment in browser storage. */
export type SnoozedAttentionMap = Readonly<Record<string, string>>

// ponytail: per-browser snooze entries stay until unsnoozed; prune or sync server-side if snoozing must roam.
const SNOOZED_ATTENTION_KEY = 'spark.attention_snoozed'
const EMPTY_SNOOZED: SnoozedAttentionMap = Object.freeze({})
const snoozeListeners = new Set<() => void>()
const snoozeCache = new Map<string, { raw: string | null; map: SnoozedAttentionMap }>()
const snoozeStorageKey = (environmentId: string | null) => `${SNOOZED_ATTENTION_KEY}:${environmentId ?? 'local'}`

function readRawSnooze(key: string): string | null {
    try {
        return window.localStorage.getItem(key)
    } catch {
        return snoozeCache.get(key)?.raw ?? null
    }
}

export function readSnoozedAttention(environmentId: string | null = getActiveEnvironmentId()): SnoozedAttentionMap {
    const key = snoozeStorageKey(environmentId)
    const raw = readRawSnooze(key)
    const cached = snoozeCache.get(key)
    if (cached && cached.raw === raw) return cached.map
    let map: SnoozedAttentionMap = EMPTY_SNOOZED
    if (raw) {
        try {
            const parsed = JSON.parse(raw) as unknown
            if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
                const entries = Object.entries(parsed as Record<string, unknown>)
                    .filter((entry): entry is [string, string] => typeof entry[1] === 'string')
                if (entries.length > 0) map = Object.freeze(Object.fromEntries(entries))
            }
        } catch {
            // Unreadable storage falls back to nothing snoozed.
        }
    }
    snoozeCache.set(key, { raw, map })
    return map
}

function writeSnoozedAttention(environmentId: string | null, next: Record<string, string>) {
    const key = snoozeStorageKey(environmentId)
    const keys = Object.keys(next)
    const map: SnoozedAttentionMap = keys.length > 0 ? Object.freeze({ ...next }) : EMPTY_SNOOZED
    let raw: string | null = keys.length > 0 ? JSON.stringify(map) : null
    try {
        if (raw === null) window.localStorage.removeItem(key)
        else window.localStorage.setItem(key, raw)
    } catch {
        // Storage refused the write (private mode, quota, etc.): keep the snapshot in memory for this session.
        raw = readRawSnooze(key)
    }
    snoozeCache.set(key, { raw, map })
    snoozeListeners.forEach((listener) => listener())
}

function subscribeSnoozedAttention(listener: () => void) {
    snoozeListeners.add(listener)
    const onStorage = (event: StorageEvent) => {
        if (!event.key || event.key.startsWith(`${SNOOZED_ATTENTION_KEY}:`)) listener()
    }
    window.addEventListener('storage', onStorage)
    return () => {
        snoozeListeners.delete(listener)
        window.removeEventListener('storage', onStorage)
    }
}

/** Browser-local snoozed attention map for the active environment. */
export function useSnoozedAttention(): SnoozedAttentionMap {
    const { activeEnvironmentId } = useActiveEnvironment()
    return useSyncExternalStore(
        subscribeSnoozedAttention,
        () => readSnoozedAttention(activeEnvironmentId),
    )
}

/**
 * Whether an attention item is snoozed at its current update time.
 * Any newer `updated_at` (or different identity) resurfaces automatically so new questions are never hidden.
 */
export function isAttentionSnoozed(
    item: Pick<AttentionItem, 'kind' | 'id' | 'updated_at'>,
    snoozed: SnoozedAttentionMap = readSnoozedAttention(),
): boolean {
    const snoozedAt = snoozed[attentionItemKey(item)]
    if (snoozedAt === undefined) return false
    if (item.updated_at === snoozedAt) return true
    const itemTime = Date.parse(item.updated_at)
    const snoozedTime = Date.parse(snoozedAt)
    if (Number.isFinite(itemTime) && Number.isFinite(snoozedTime)) {
        return itemTime <= snoozedTime
    }
    return false
}

export function partitionAttentionItems(
    items: readonly AttentionItem[],
    snoozed: SnoozedAttentionMap = readSnoozedAttention(),
): { active: AttentionItem[]; snoozed: AttentionItem[] } {
    const active: AttentionItem[] = []
    const hidden: AttentionItem[] = []
    for (const item of items) {
        if (isAttentionSnoozed(item, snoozed)) hidden.push(item)
        else active.push(item)
    }
    return { active, snoozed: hidden }
}

/** Temporarily snoozes an attention item locally in this browser; never resolves or completes it. */
export function snoozeAttentionItem(
    item: Pick<AttentionItem, 'kind' | 'id' | 'updated_at'>,
    environmentId: string | null = getActiveEnvironmentId(),
) {
    const current = readSnoozedAttention(environmentId)
    const key = attentionItemKey(item)
    if (current[key] === item.updated_at) return
    writeSnoozedAttention(environmentId, { ...current, [key]: item.updated_at })
}

/** Restores a snoozed attention item back into active attention. */
export function unsnoozeAttentionItem(
    item: Pick<AttentionItem, 'kind' | 'id'>,
    environmentId: string | null = getActiveEnvironmentId(),
) {
    const current = readSnoozedAttention(environmentId)
    const key = attentionItemKey(item)
    if (!(key in current)) return
    const next = { ...current }
    delete next[key]
    writeSnoozedAttention(environmentId, next)
}

// In-memory unsent answer drafts keyed by environment and request id, so failed submissions or
// closing/reopening the Inbox never lose what the user typed, and environments stay isolated.
const userRequestDrafts = new Map<string, string>()
const draftListeners = new Set<() => void>()
const draftKey = (requestId: string, environmentId: string | null) => `${environmentId ?? 'local'}:${requestId}`

export function readUserRequestDraft(requestId: string, environmentId: string | null = getActiveEnvironmentId()): string {
    return userRequestDrafts.get(draftKey(requestId, environmentId)) ?? ''
}

export function writeUserRequestDraft(requestId: string, value: string, environmentId: string | null = getActiveEnvironmentId()) {
    const key = draftKey(requestId, environmentId)
    if (value.length === 0) userRequestDrafts.delete(key)
    else userRequestDrafts.set(key, value)
    draftListeners.forEach((listener) => listener())
}

export function clearUserRequestDraft(requestId: string, environmentId: string | null = getActiveEnvironmentId()) {
    const key = draftKey(requestId, environmentId)
    if (!userRequestDrafts.delete(key)) return
    draftListeners.forEach((listener) => listener())
}

export function clearAllUserRequestDrafts() {
    if (userRequestDrafts.size === 0) return
    userRequestDrafts.clear()
    draftListeners.forEach((listener) => listener())
}

function subscribeUserRequestDrafts(listener: () => void) {
    draftListeners.add(listener)
    return () => { draftListeners.delete(listener) }
}

export function useUserRequestDraft(requestId: string): [string, (value: string) => void] {
    const { activeEnvironmentId } = useActiveEnvironment()
    const draft = useSyncExternalStore(
        subscribeUserRequestDrafts,
        () => readUserRequestDraft(requestId, activeEnvironmentId),
    )
    const setDraft = (value: string) => writeUserRequestDraft(requestId, value, activeEnvironmentId)
    return [draft, setDraft]
}

/**
 * Opens a chat in the Chats view and focuses its heading, as the control that opened it goes away
 * with its view; leaving a project page asks first, so a cancelled leave keeps the shown chat.
 * A `draft` replaces its composer text, unsent.
 */
export function openChat(projectPath: string, conversationId: string, draft?: string) {
    const open = () => {
        revealSelection()
        useStore.setState({ projectPagePath: null })
        useStore.getState().updateProjectSessionState(projectPath, { conversationId })
        if (draft !== undefined) useStore.getState().updateHomeProjectSession(projectPath, { chatDraft: draft })
        useStore.getState().setActiveProjectPath(projectPath)
        useStore.getState().setViewMode('home')
        requestAnimationFrame(() => document.getElementById(CHAT_HEADING_ID)?.focus({ preventScroll: true }))
    }
    if (useStore.getState().projectPagePath) requestNavigation(open)
    else open()
}

/** Opens a trigger in Triggers; a trigger's id only names it within its project. */
export function openTrigger(projectPath: string, triggerId: string) {
    revealSelection()
    useStore.getState().updateTriggersSession({ selectedTriggerId: triggerKey({ project_path: projectPath, id: triggerId }), createFormOpen: false })
    useStore.getState().setViewMode('triggers')
}

/** Only the mounted workspace can use its Chats panel's thread selector. */
export function openPeerConversation(
    peer: Pick<ConversationPeerIdentity, 'conversationId' | 'projectPath' | 'environmentId' | 'environmentLabel'>,
    selectThread = openChat,
) {
    const { conversationId, projectPath } = peer
    if (!conversationId || !projectPath) return
    const environment = peerEnvironment(peer, getActiveEnvironmentState())
    if (!environment) {
        selectThread(projectPath, conversationId)
        return
    }
    if (!environment.reachable) return
    void selectEnvironment(environment.target, {
        onActivated: () => {
            useStore.setState({
                viewMode: 'home',
                projectPagePath: null,
            })
            openChat(projectPath, conversationId)
        },
    })
}

let inboxRequestOpener: ((item: AttentionItem) => void) | null = null

/** Registers the mounted Inbox popover so Overview or other views can open and focus a user request's reply form. */
export function registerInboxRequestOpener(opener: ((item: AttentionItem) => void) | null): () => void {
    inboxRequestOpener = opener
    return () => {
        if (inboxRequestOpener === opener) inboxRequestOpener = null
    }
}

/** Opens the underlying chat for an attention item. */
export function openAttentionSource(item: AttentionItem) {
    if (!item.conversation_id || !item.project_path) {
        useStore.getState().setViewMode('home')
        return
    }
    openChat(item.project_path, item.conversation_id)
}

/** Opens a user request in the Inbox popover so it can be answered; falls back to its source conversation if no Inbox is mounted. */
export function openUserRequest(item: AttentionItem): boolean {
    if (inboxRequestOpener) {
        inboxRequestOpener(item)
        return true
    }
    openAttentionSource(item)
    return false
}

/** Opens an attention item where it can be answered. */
export function openAttentionItem(item: AttentionItem) {
    if (item.kind === 'user_request') {
        openUserRequest(item)
        return
    }
    openAttentionSource(item)
}
