import type { Dispatch, SetStateAction } from 'react'
import {
    buildModelCatalog,
    EMPTY_MODEL_SETTINGS,
    matchAvailableModel,
    recordRecentModel,
    resolveEffortCommand,
    selectModelSettings,
    type ModelDiscoveryState,
} from '@/components/model-chooser/modelSelection'
import { getActiveEnvironmentId, getActiveEnvironmentState, subscribeActiveEnvironment } from '@/lib/activeEnvironment'
import type { ModelSettings } from '@/lib/api/settingsApi'
import {
    retryConversationTurnValidated,
    sendConversationTurnValidated,
    type ConversationAcceptance,
    type ConversationBatch,
    type ConversationChatMode,
    updateConversationSettingsValidated,
} from '@/lib/api/workspaceApi'
import { randomHexId } from '@/lib/utils'
import { homeSessionStart, openByItself, opensByItself } from '@/state/homeSessionSlice'
import { useStore, whenEnvironmentShown } from '@/store'
import type { AppState } from '@/state/store-types'
import type { PendingConversationTurnState, PendingUserMessage } from '../model/conversationState'
import type { NormalizedConversationRecord } from '../model/projectsHomeState'
import { slashCommands } from '../model/slashCommands'
import type { ComposerAttachment } from '../model/types'
import { clearSentAttachments, keptAttachments, refusedAttachmentsFit, restoreRefusedAttachments } from './useComposerAttachments'

// Prevents duplicate turn submits while a turn waits for an in-flight settings save to commit, and says
// whether it is a message's or a mode switch's. A chat is one in its environment's chats as shown: the same
// conversation ID elsewhere, or once a switch away and back starts them anew, is another chat.
const awaitingSettingsTurn = new Map<string, boolean>()
const chatKey = (environmentId: string | null, conversationId: string) => `${environmentId ?? 'local'}\n${homeSessionStart()}\n${conversationId}`
// Each chat's turns in flight, oldest first, as its environment's chats show it: the newest ends its pending
// turn, and the last to settle its sending state.
const turnsInFlight = new Map<string, object[]>()

// Each project's chat as its environment's projects loaded, or the latest the app opened by itself in its
// place, until you open another there: none you chose yet. A switch away and back starts them anew.
const openedByLoad = new Map<string, string | null>()
let loadedSession = homeSessionStart()
const openChatOf = (state: AppState, projectPath: string) => state.projectSessionsByPath[projectPath]?.conversationId ?? null
useStore.subscribe((state, previous) => {
    if (homeSessionStart() !== loadedSession) {
        openedByLoad.clear()
        loadedSession = homeSessionStart()
    }
    if (state.projectRegistry === previous.projectRegistry && state.projectSessionsByPath === previous.projectSessionsByPath) return
    for (const projectPath of Object.keys(state.projectRegistry)) {
        const chat = openChatOf(state, projectPath)
        if (!previous.projectRegistry[projectPath]) openedByLoad.set(projectPath, chat)
        else if (openedByLoad.get(projectPath) === chat) continue
        else if (openedByLoad.has(projectPath) && opensByItself()) openedByLoad.set(projectPath, chat)
        else openedByLoad.delete(projectPath)
    }
})

// Its environment's workspace is closed: another environment is chosen, or a connection is still being checked.
const workspaceClosed = (environmentId: string | null) => {
    const { selectedEnvironmentId, status } = getActiveEnvironmentState()
    return selectedEnvironmentId !== environmentId || status !== 'ready'
}

/**
 * Applies what a refused turn puts back once its environment is shown and `ready`, such as with its project's
 * chats loaded. A switch away first holds it again for that environment's next showing, which starts its chats anew.
 * Its workspace closes while a connection is checked, its environment still active: it waits then too, so a
 * switch that goes through holds it for that next showing, rather than wiping it with the chats it left, and one
 * that fails or is cancelled shows it as the workspace opens again.
 */
function whenShownAndReady(environmentId: string | null, ready: () => boolean, apply: () => void) {
    whenEnvironmentShown(environmentId, () => {
        const session = homeSessionStart()
        const attempt = () => {
            const restarted = homeSessionStart() !== session
            if (!restarted && (workspaceClosed(environmentId) || !ready())) return
            stop()
            if (restarted) whenShownAndReady(environmentId, ready, apply)
            else apply()
        }
        const stops = [useStore.subscribe(attempt), subscribeActiveEnvironment(attempt)]
        const stop = () => stops.forEach((unsubscribe) => unsubscribe())
        attempt()
    })
}

export type ChatPanel = 'agents' | 'usage' | 'context' | 'status' | 'skills' | 'instructions' | 'help'
type OpenPanel = (panel: ChatPanel) => void
type ThreadCommand = { kind: 'thread'; name: 'new' | 'rename' | 'fork'; arg: string }

export type ConversationComposerCommand =
    | ThreadCommand
    | { kind: 'open'; name: ChatPanel }
    | { kind: 'invalid'; error: string }
    | { kind: 'task'; name: string }
    | {
        kind: 'switch_mode'
        chatMode: ConversationChatMode
    }
    | {
        kind: 'switch_and_send'
        chatMode: ConversationChatMode
        message: string
    }
    | {
        kind: 'open_model_picker'
    }
    | {
        kind: 'set_model'
        query: string
    }
    | {
        kind: 'set_effort'
        effort: string
    }

export function parseConversationComposerCommand(value: string): ConversationComposerCommand | null {
    const trimmed = value.trim()
    if (trimmed === '/') return { kind: 'open', name: 'help' }
    const match = trimmed.match(/^\/(\w+)(?:\s+([\s\S]*))?$/)
    if (!match) return null
    const spec = slashCommands.find(entry => entry.name === match[1])
    if (!spec) return null
    const command = spec.name
    const arg = (match[2] || '').trim()
    if (command === 'model') {
        return arg ? { kind: 'set_model', query: arg } : { kind: 'open_model_picker' }
    }
    if (command === 'effort') {
        return { kind: 'set_effort', effort: arg }
    }
    if ((!arg && 'required' in spec) || (arg && !spec.acceptsArgument)) {
        return { kind: 'invalid', error: `Use ${spec.usage}` }
    }
    switch (command) {
        case 'skills': case 'agents': case 'context': case 'usage':
        case 'status': case 'help': case 'instructions':
            return { kind: 'open', name: command }
        case 'new': case 'fork': case 'rename':
            return { kind: 'thread', name: command, arg }
        case 'plan': case 'chat':
            break
        default:
            // Work commands travel as the user's original text, including on retry.
            return { kind: 'task', name: command }
    }
    // Stripping a mode prefix must not turn an unvalidated message into a command.
    const firstWord = arg.split(/\s/, 1)[0]
    if (slashCommands.some(entry => '/' + entry.name === firstWord)) {
        return { kind: 'invalid', error: `Run /${command} first, then send ${firstWord} separately.` }
    }
    const chatMode = command
    if (!arg) {
        return {
            kind: 'switch_mode',
            chatMode,
        }
    }
    return {
        kind: 'switch_and_send',
        chatMode,
        message: arg,
    }
}

type UseConversationComposerArgs = {
    activeProjectPath: string | null
    chatDraft: string
    attachments: ComposerAttachment[]
    isUploadBlocking: boolean
    isChatInputDisabled: boolean
    /** Locks model/effort commands while hydrating, starting a turn, or when the chat is unavailable. */
    isModelSettingsLocked?: boolean
    modelSettings?: ModelSettings
    inheritedModelSettings?: ModelSettings
    modelDiscovery?: ModelDiscoveryState | null
    onModelSettingsChange?: (value: ModelSettings) => void
    onOpenModelPicker?: () => void
    onThreadCommand?: (command: ThreadCommand) => void
    canEditInstructions?: boolean
    /**
     * Awaits any in-flight model settings save so a competing send uses acknowledged settings without
     * 409 conflicts: false when one failed, else the settings revision they acknowledged (true when none ran).
     */
    waitForPendingSettingsSave?: (conversationId: string) => Promise<boolean | string>
    /** Set when the active harness does not support Plan mode; blocks `/plan` before switching. */
    planModeUnsupportedReason?: string | null
    ensureConversationId: () => string | null
    getCurrentConversationId: (projectPath: string) => string | null
    getConversationRecord: (conversationId: string) => NormalizedConversationRecord | undefined
    /** Merges a request's own result rows; they never move the live cursor. */
    applyConversationBatch: (
        projectPath: string,
        conversationId: string,
        batch: ConversationBatch,
        kind: 'live' | 'mutation',
        source?: string,
        options?: { forceWorkspaceSync?: boolean },
    ) => void
    formatErrorMessage: (error: unknown, fallback: string) => string
    setChatDraft: Dispatch<SetStateAction<string>>
    setPanelError: (message: string | null) => void
    setPendingConversationTurn: Dispatch<SetStateAction<PendingConversationTurnState | null>>
}

export function useConversationComposer({
    activeProjectPath,
    chatDraft,
    attachments,
    isUploadBlocking,
    isChatInputDisabled,
    isModelSettingsLocked = false,
    modelSettings = EMPTY_MODEL_SETTINGS,
    inheritedModelSettings,
    modelDiscovery = null,
    onModelSettingsChange,
    onOpenModelPicker,
    onThreadCommand,
    canEditInstructions,
    waitForPendingSettingsSave,
    planModeUnsupportedReason = null,
    ensureConversationId,
    getCurrentConversationId,
    getConversationRecord,
    applyConversationBatch,
    formatErrorMessage,
    setChatDraft,
    setPanelError,
    setPendingConversationTurn,
}: UseConversationComposerArgs) {
    const awaitSettingsReady = async (conversationId: string, environmentId: string | null, message = false): Promise<boolean | string> => {
        if (!waitForPendingSettingsSave) return true
        const key = chatKey(environmentId, conversationId)
        if (awaitingSettingsTurn.has(key)) return false
        awaitingSettingsTurn.set(key, message)
        try {
            return await waitForPendingSettingsSave(conversationId)
        } finally {
            awaitingSettingsTurn.delete(key)
        }
    }

    // A request goes to the environment it started in, captured before any await; once another
    // environment is shown, its answer changes nothing there.
    const isShown = (environmentId: string | null) => getActiveEnvironmentId() === environmentId
    // Nor, once a switch away and back has started the chats anew, does a send begun before then: it
    // shows in the chats it started in, never in a newer send's pending and sending state.
    const showsHere = () => {
        const environmentId = getActiveEnvironmentId()
        const session = homeSessionStart()
        return () => isShown(environmentId) && homeSessionStart() === session
    }
    // The project's chats show once the projects have loaded with it.
    const projectShown = () => Boolean(activeProjectPath && useStore.getState().projectRegistry[activeProjectPath])

    // The `/plan` and `/chat` commands and the header's mode control take the same path.
    const switchChatMode = async (conversationId: string, chatMode: ConversationChatMode) => {
        if (!activeProjectPath) {
            return
        }
        const environmentId = getActiveEnvironmentId()
        const initialRevision = getConversationRecord(conversationId)?.settingsRevision
        const ready = await awaitSettingsReady(conversationId, environmentId)
        if (!ready) {
            return
        }
        // Shown, the chat's record holds every acknowledged save; after a switch it is gone, and the
        // pending settings save, if one ran, acknowledged the newest revision.
        const expectedRevision = (isShown(environmentId) ? getConversationRecord(conversationId)?.settingsRevision : undefined)
            ?? (typeof ready === 'string' ? ready : initialRevision)
            ?? '0'
        if (isShown(environmentId)) setPanelError(null)
        try {
            // Changed and unchanged settings both answer with the conversation row; the reducer
            // keeps whichever of it and a live update is newer. It changes that chat's mode only: a chat
            // opened since, by you or by the app, stays open.
            const ack = await updateConversationSettingsValidated(conversationId, {
                project_path: activeProjectPath,
                chat_mode: chatMode,
                expected_revision: expectedRevision,
            }, environmentId)
            if (!isShown(environmentId)) return
            applyConversationBatch(activeProjectPath, conversationId, ack.changes, 'mutation', 'settings-response')
        } catch (error) {
            const message = formatErrorMessage(error, 'Unable to switch the project chat mode.')
            if (isShown(environmentId)) setPanelError(message)
        }
    }

    const onSwitchChatMode = async (chatMode: ConversationChatMode) => {
        if (!activeProjectPath || isChatInputDisabled) {
            return
        }
        const conversationId = ensureConversationId()
        if (conversationId) {
            await switchChatMode(conversationId, chatMode)
        }
    }

    const onSendChatMessage = async (open?: OpenPanel) => {
        if (!activeProjectPath) {
            return
        }
        const trimmed = chatDraft.trim()
        const sending = attachments.filter((entry) => entry.attachment !== null)
        if (!trimmed && sending.length === 0) {
            return
        }
        const parsedCommand = parseConversationComposerCommand(trimmed)
        if (parsedCommand?.kind === 'invalid') {
            setPanelError(parsedCommand.error)
            return
        }
        if (parsedCommand?.kind === 'open') {
            if (parsedCommand.name === 'instructions' && !canEditInstructions) {
                setPanelError('Open a saved chat on this machine to edit its instructions.')
                return
            }
            setPanelError(null)
            setChatDraft(parsedCommand.name === 'help' ? '/' : '')
            open?.(parsedCommand.name)
            return
        }
        if (parsedCommand?.kind === 'thread') {
            if (attachments.length && parsedCommand.name !== 'rename') {
                setPanelError('Send or remove attached files before switching chats.')
                return
            }
            onThreadCommand?.(parsedCommand)
            return
        }
        if (parsedCommand?.kind === 'task' && parsedCommand.name === 'compact'
            && (attachments.length || !getCurrentConversationId(activeProjectPath))) {
            setPanelError('Use /compact in an existing idle chat without attaching files.')
            return
        }
        if (
            parsedCommand?.kind === 'open_model_picker'
            || parsedCommand?.kind === 'set_model'
            || parsedCommand?.kind === 'set_effort'
        ) {
            if (isModelSettingsLocked) {
                setPanelError('Model settings cannot be changed right now.')
                return
            }
            if (parsedCommand.kind === 'open_model_picker') {
                setPanelError(null)
                setChatDraft('')
                onOpenModelPicker?.()
                return
            }
            if (parsedCommand.kind === 'set_model') {
                const { rows } = buildModelCatalog(modelDiscovery, false)
                const matched = matchAvailableModel(parsedCommand.query, rows, modelDiscovery)
                if (!matched.ok) {
                    setPanelError(matched.error)
                    return
                }
                const next = {
                    ...selectModelSettings(modelSettings, matched.choice, modelDiscovery, inheritedModelSettings),
                    reasoning_effort: modelSettings.reasoning_effort,
                }
                recordRecentModel({
                    provider: matched.choice.provider,
                    model: matched.choice.model,
                })
                setPanelError(null)
                setChatDraft('')
                onModelSettingsChange?.(next)
                return
            }
            const resolved = resolveEffortCommand(
                parsedCommand.effort,
                modelSettings,
                inheritedModelSettings,
                modelDiscovery,
            )
            if (!resolved.ok) {
                setPanelError(resolved.error)
                return
            }
            setPanelError(null)
            setChatDraft('')
            onModelSettingsChange?.(resolved.next)
            return
        }
        if (isChatInputDisabled || isUploadBlocking) {
            return
        }
        const environmentId = getActiveEnvironmentId()
        const live = showsHere()
        const conversationId = ensureConversationId()
        if (!conversationId) {
            return
        }
        // A chat's first accepted send lists it; until then, once left, it can't be opened again.
        const listed = Boolean(useStore.getState().homeConversationCache.summariesByProjectPath[activeProjectPath]
            ?.some((summary) => summary.conversation_id === conversationId))
        const currentDraft = () => useStore.getState().homeProjectSessionsByPath[activeProjectPath]?.chatDraft ?? ''
        const setDraft = (draft: string) => {
            if (isShown(environmentId)) useStore.getState().updateHomeProjectSession(activeProjectPath, { chatDraft: draft })
        }
        // A send that doesn't go puts its text, files and `error` back in the chat it was sent in while that is
        // open, now or once it opens again, ahead of anything added since, once its files fit there with those
        // added since; another chat, or a new one, opened meanwhile keeps its own draft. A chat no list names, as
        // before its first send, opens again for them in place of the chat its environment's projects loaded on
        // while you have neither chosen another nor written anything there, nor sent from there while it waits.
        // ponytail: held for the page's life if a listed chat never opens again, as when it is deleted.
        const putBack = (error: string) => {
            const openChat = () => useStore.getState().projectSessionsByPath[activeProjectPath]?.conversationId ?? null
            // The chats' showing in which the open chat sent, or had a message wait on its settings, while this
            // waited: it waits for their next showing.
            let sentWhileWaiting: number | null = null
            const unchosen = () => {
                const open = openChat()
                if (open && (useStore.getState().sendingChats[open] || awaitingSettingsTurn.get(chatKey(environmentId, open)))) {
                    sentWhileWaiting = homeSessionStart()
                }
                return sentWhileWaiting !== homeSessionStart() && openedByLoad.has(activeProjectPath) && !currentDraft()
                    && !(open && useStore.getState().homeConversationSessionsById[open]?.attachments.length)
            }
            let held = false
            whenShownAndReady(environmentId, () => {
                if (!projectShown() || (openChat() !== conversationId && (listed || !unchosen()))) return false
                if (refusedAttachmentsFit(conversationId, sending)) return true
                // Told once: telling updates the store, which asks again.
                if (!held) {
                    held = true
                    setPanelError(`${error} It comes back once its files fit this chat's draft.`)
                }
                return false
            }, () => {
                // Each step below asks the others again. The project's open chat holds this send from now, so no
                // other chat no list names takes its place; its files go first, so another send refused for this
                // chat finds them there and waits for room. Opening it is the app's choice, not yours, so it
                // adds no history entry.
                openedByLoad.delete(activeProjectPath)
                if (sending.length > 0) restoreRefusedAttachments(conversationId, sending)
                if (openChat() !== conversationId) {
                    openByItself(() => useStore.getState().updateProjectSessionState(activeProjectPath, { conversationId }))
                }
                setDraft([chatDraft, currentDraft()].filter(Boolean).join('\n\n'))
                setPanelError(error)
            })
        }

        const chatMode = parsedCommand && 'chatMode' in parsedCommand ? parsedCommand.chatMode : null
        if (chatMode === 'plan' && planModeUnsupportedReason) {
            setPanelError(planModeUnsupportedReason)
            return
        }
        if (parsedCommand?.kind === 'switch_mode' && sending.length === 0) {
            setChatDraft('')
            await switchChatMode(conversationId, parsedCommand.chatMode)
            return
        }
        if (!(await awaitSettingsReady(conversationId, environmentId, true))) {
            // Its settings didn't save, so it stays unsent. Shown still, its draft is as it was. Once its chats were
            // left, they no longer hold it; nor, if the switch goes through, does the store its workspace closed on for
            // another environment's connection check. The send then holds its text, as a sent one does, and puts it
            // back with why when they show again, or when its workspace does after the check fails.
            if (!live() || workspaceClosed(environmentId)) {
                if (live() && currentDraft() === chatDraft) setDraft('')
                putBack('The message was not sent: its chat settings did not save.')
            }
            return
        }
        const messageToSend = parsedCommand?.kind === 'switch_and_send'
            ? parsedCommand.message
            : parsedCommand?.kind === 'switch_mode' ? '' : trimmed
        // Files removed while its settings saved stay out of it, and with them gone it may carry nothing.
        const kept = keptAttachments(sending)
        if (!messageToSend && kept.length === 0) return
        // Switched away while settings saved: the message still goes, but nothing here shows it.
        if (live()) setPanelError(null)
        const sentAttachments = kept.map((entry) => entry.attachment!)
        const attachmentIds = sentAttachments.map((attachment) => attachment.id)
        // The server records the message under this id, so the pending entry is
        // replaced in place and a resent request cannot add a second turn.
        const clientTurnId = `turn-${randomHexId()}`
        const updatePendingMessages = (update: (messages: PendingUserMessage[]) => PendingUserMessage[]) => {
            if (!live()) return
            const store = useStore.getState()
            store.updateHomeConversationSession(conversationId, {
                pendingMessages: update(store.homeConversationSessionsById[conversationId]?.pendingMessages ?? []),
            })
        }
        updatePendingMessages((messages) => [...messages, {
            id: clientTurnId,
            kind: 'message',
            role: 'user',
            content: messageToSend,
            timestamp: new Date().toISOString(),
            status: 'pending',
            ...(sentAttachments.length > 0 ? { attachments: sentAttachments } : {}),
        }])
        const turn = runTurn(conversationId, live, 'Unable to send the project chat turn.', () => sendConversationTurnValidated(conversationId, {
            project_path: activeProjectPath,
            message: messageToSend,
            client_turn_id: clientTurnId,
            ...(attachmentIds.length > 0 ? { attachment_ids: attachmentIds } : {}),
            chat_mode: chatMode,
        }, environmentId), () => {
            // Accepted: clear what was sent, keeping anything attached meanwhile.
            clearSentAttachments(conversationId, kept.map((entry) => entry.localId))
        })
        // The message shows in the transcript, and its chat as sending, now, so the composer clears now; a refused
        // send puts it back.
        if (live() && currentDraft() === chatDraft) {
            setDraft('')
        }
        const refusal = await turn
        if (refusal !== null) {
            updatePendingMessages((messages) => messages.filter((message) => message.id !== clientTurnId))
            putBack(refusal)
        }
    }

    /** Resends a failed turn's message as a new turn; the draft is left alone. */
    const onRetryTurn = async (turnId: string) => {
        const conversationId = activeProjectPath ? getCurrentConversationId(activeProjectPath) : null
        if (!activeProjectPath || !conversationId || isChatInputDisabled) {
            return
        }
        const environmentId = getActiveEnvironmentId()
        const live = showsHere()
        if (!(await awaitSettingsReady(conversationId, environmentId, true))) {
            return
        }
        if (live()) setPanelError(null)
        const refusal = await runTurn(conversationId, live, 'Unable to retry the project chat turn.', () => retryConversationTurnValidated(conversationId, turnId, activeProjectPath, environmentId))
        // Its error shows in its environment's chats, now or once they show again.
        if (refusal !== null) whenShownAndReady(environmentId, projectShown, () => setPanelError(refusal))
    }

    /**
     * Starts a turn through `start`, tracking it as running until the server answers. Resolves to null once
     * it is accepted, else to the refusal's message, for the caller to show.
     */
    const runTurn = async (
        conversationId: string,
        live: () => boolean,
        failure: string,
        start: () => Promise<ConversationAcceptance>,
        onAccepted?: () => void,
    ): Promise<string | null> => {
        if (!activeProjectPath) {
            return failure
        }
        const refusal = (error: unknown) => formatErrorMessage(error, failure)
        // Nothing here shows a turn from chats left since it began, even ones of this environment shown
        // again: its answer never ends a newer send's pending and sending state, nor merges into them.
        if (!live()) {
            return start().then(() => null, refusal)
        }
        const afterRevision = getConversationRecord(conversationId)?.latestRevision ?? '0'
        setPendingConversationTurn({ conversationId, afterRevision })
        const key = chatKey(getActiveEnvironmentId(), conversationId)
        const turn = {}
        const turns = turnsInFlight.get(key) ?? []
        turns.push(turn)
        turnsInFlight.set(key, turns)
        const newest = () => turns.at(-1) === turn
        // The project's pending turn is its open chat's newest: once another chat opens, it is that chat's send.
        const endPending = () => {
            if (newest() && getCurrentConversationId(activeProjectPath) === conversationId) setPendingConversationTurn(null)
        }
        // The activity bar follows the turn even after the chat is left.
        const { setSendingChat } = useStore.getState()
        setSendingChat(conversationId, true)
        try {
            const acceptance = await start()
            if (!live()) return null
            onAccepted?.()
            endPending()
            const shouldKeepFocusOnReplyThread = getCurrentConversationId(activeProjectPath) === conversationId
            // The accepted user turn carries the sent client_turn_id, so it replaces the pending
            // message in place; a resend of that id returns the same acceptance and rows.
            applyConversationBatch(activeProjectPath, conversationId, acceptance.changes, 'mutation', 'send-response', {
                forceWorkspaceSync: shouldKeepFocusOnReplyThread,
            })
            // An earlier turn's answer that carries the chat past a newer turn's start leaves that turn pending.
            const pending = useStore.getState().homeProjectSessionsByPath[activeProjectPath]?.pendingConversationTurn
            const latestRevision = getConversationRecord(conversationId)?.latestRevision
            if (!newest() && pending?.conversationId === conversationId && latestRevision && latestRevision !== pending.afterRevision) {
                setPendingConversationTurn({ conversationId, afterRevision: latestRevision })
            }
            return null
        } catch (error) {
            return refusal(error)
        } finally {
            // A newer turn of this chat, still in flight, keeps its pending state, and any other its sending state.
            if (live()) endPending()
            turns.splice(turns.indexOf(turn), 1)
            if (turns.length === 0) {
                turnsInFlight.delete(key)
                if (live()) setSendingChat(conversationId, false)
            }
        }
    }

    const onChatComposerSubmit = (open?: OpenPanel) => {
        void onSendChatMessage(open)
    }

    return {
        onChatComposerSubmit,
        onRetryTurn,
        onSwitchChatMode,
    }
}
