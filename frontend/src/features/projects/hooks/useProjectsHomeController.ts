import { useInheritedModelSettingsView } from '@/components/model-chooser/useInheritedModelSettings'
import { useModelOptions } from '@/components/model-chooser/useModelOptions'
import { effectiveModelSettings as withInheritedModelSettings } from '@/components/model-chooser/modelSelection'
import { useLlmProfiles } from '@/lib/useLlmProfiles'
import { getActiveEnvironmentId } from '@/lib/activeEnvironment'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useStore } from '@/store'
import { useNarrowViewport } from '@/lib/useNarrowViewport'
import type { ModelSettings } from '@/lib/api/settingsApi'
import type { FormReply } from '@/lib/forms'
import {
    ConversationResetError,
    compareRevisions,
    conversationAttachmentUrl,
    fetchConversationPageValidated,
    submitConversationRequestUserInputValidated,
    interruptConversationTurnValidated,
    updateConversationSettingsValidated,
    type ConversationChatMode,
} from '@/lib/workspaceClient'
import { useScrollFollow } from './useScrollFollow'
import { useConversationComposer } from './useConversationComposer'
import { useComposerAttachments } from './useComposerAttachments'
import { useConversationReviews } from './useConversationReviews'
import { useProjectConversationCache } from './useProjectConversationCache'
import { useProjectsHomeInteractionState } from './useProjectsHomeInteractionState'
import { usePersistProjectState } from './usePersistProjectState'
import { useProjectThreadActions } from './projectThreadActions'
import { debugProjectChat } from '../model/projectChatDebug'
import { isThinkingEntry } from '../model/conversationTimeline'
import { buildProjectsHomeViewModel, isPendingMessageRecorded } from '../model/projectsHomeViewModel'
import { projectLabel } from '../model/projectChoices'
import { latestContextUsage } from '../components/ContextMeter'
import {
    buildProjectConversationId,
    extractApiErrorMessage,
    formatConversationAgeShort,
    formatConversationTimestamp,
} from '../model/projectsHomeState'

const INHERITED_MODEL_SETTINGS: ModelSettings = { provider: null, llm_profile: null, model: null, reasoning_effort: null }
const NO_MODEL_SELECTED_MESSAGE = 'No model is selected. Choose a model in Settings.'
const INHERITED_LOAD_FAILED_MESSAGE = 'Unable to load the default model settings.'

type SettingsSave = {
    values: ModelSettings | null
    promise: Promise<boolean>
    revision?: string
    /** The acknowledged harness when the save started; null when unknown. */
    baseline: string | null
    switchesHarness: boolean
}

// A harness keeps its kind: a profile and a native provider with the same id are different harnesses.
const harnessOf = (settings: ModelSettings | null | undefined) => settings?.llm_profile
    ? `profile:${settings.llm_profile}`
    : settings?.provider ? `provider:${settings.provider}` : null
// An unknown harness on either side counts as a switch.
const isHarnessSwitch = (baseline: string | null, target: string | null) => !baseline || !target || target !== baseline

const getConversationRecord = (conversationId: string) => useStore.getState().homeConversationCache.conversationsById[conversationId]

export function useProjectsHomeController() {
    const upsertProjectRegistryEntry = useStore((state) => state.upsertProjectRegistryEntry)
    const activeProjectPath = useStore((state) => state.activeProjectPath)
    const projectSessionsByPath = useStore((state) => state.projectSessionsByPath)
    const homeThreadSummariesStatusByProjectPath = useStore((state) => state.homeThreadSummariesStatusByProjectPath)
    const projectRegistry = useStore((state) => state.projectRegistry)
    const clearHomeConversationSession = useStore((state) => state.clearHomeConversationSession)
    const updateProjectSessionState = useStore((state) => state.updateProjectSessionState)
    const projectGitMetadata = useStore((state) => state.homeProjectGitMetadataByPath)
    const model = useStore((state) => state.model)
    const uiDefaults = useStore((state) => state.uiDefaults)
    const setRunsSelectedRunId = useStore((state) => state.setRunsSelectedRunId)
    const setViewMode = useStore((state) => state.setViewMode)

    const persistProjectState = usePersistProjectState(upsertProjectRegistryEntry)

    const isNarrowViewport = useNarrowViewport()
    const activeProjectScope = activeProjectPath ? projectSessionsByPath[activeProjectPath] : null
    const activeConversationId = activeProjectScope?.conversationId ?? null
    const inheritedModelView = useInheritedModelSettingsView(activeProjectPath)
    const llmProfiles = useLlmProfiles()
    const [modelPickerOpen, setModelPickerOpen] = useState(false)
    const {
        applyConversationBatch,
        applyConversationPage,
        commitConversationCache,
        conversationCache,
    } = useProjectConversationCache({
        persistProjectState,
        projectSessionsByPath,
        updateProjectSessionState,
    })
    const activeConversationRecord = activeConversationId
        ? conversationCache.conversationsById[activeConversationId] || null
        : null
    // Until the snapshot loads, the thread list already knows the chat's title and age.
    const activeConversationSummary = activeProjectPath && activeConversationId
        ? conversationCache.summariesByProjectPath[activeProjectPath]?.find((entry) => entry.conversation_id === activeConversationId) ?? null
        : null
    const isConversationUnavailable = Boolean(activeConversationId && conversationCache.unavailableConversationIds?.[activeConversationId])
    const isConversationHistoryLoading = Boolean(activeConversationId) && activeConversationRecord === null && !isConversationUnavailable
    const {
        chatDraft,
        expandedThinkingEntries,
        expandedToolCalls,
        panelError,
        pendingConversationTurn,
        pendingDeleteConversationId,
        pendingMessages,
        setChatDraft,
        setPanelError,
        setPendingConversationTurn,
        setPendingDeleteConversationId,
        toggleThinkingEntryExpanded,
        toggleToolCallExpanded,
    } = useProjectsHomeInteractionState({
        activeConversationId,
        activeProjectPath,
    })
    const [requestUserInputActionError, setRequestUserInputActionError] = useState<string | null>(null)
    const [submittingRequestUserInputIds, setSubmittingRequestUserInputIds] = useState<Record<string, boolean>>({})
    // The transcript's "Show thinking" toggle lives in the sheet header, so it stays in view.
    const showThinking = useStore((state) => state.preferredShowThinking)
    const setShowThinking = useStore((state) => state.setPreferredShowThinking)
    // Settings edits round-trip through the server before the conversation
    // snapshot updates; showing the requested values while the save is in
    // flight keeps the selects consistent (no stale model from the previous
    // provider shown under a freshly picked provider).
    // A draft remembers whether any edit its save carries changes the harness, until that save settles.
    const [chatSettingsDrafts, setChatSettingsDrafts] = useState<Record<string, { values: ModelSettings; baseline: string | null; switchesHarness: boolean }>>({})
    const pendingChatDraft = activeConversationId ? chatSettingsDrafts[activeConversationId] ?? null : null
    const pendingChatSettings = pendingChatDraft?.values ?? null
    const chatSettingsSaves = useRef(new Map<string, SettingsSave>())
    const projectsHomeViewModel = useMemo(() => buildProjectsHomeViewModel({
        activeConversationId,
        activeConversationRecord,
        activeProjectPath,
        pendingConversationTurn,
        pendingMessages,
        projectGitMetadata,
        uiDefaults,
    }), [
        activeConversationId,
        activeConversationRecord,
        activeProjectPath,
        activeProjectScope,
        pendingConversationTurn,
        pendingMessages,
        projectGitMetadata,
        uiDefaults,
    ])
    const activeConversationHistory = projectsHomeViewModel.activeConversationHistory
    const {
        activeChatMode,
        activeProjectChatProvider: storedChatProvider,
        activeProjectChatModel: storedChatModel,
        activeProjectChatReasoningEffort: storedChatReasoningEffort,
        activeFlowLaunchesById,
        activeFlowRunRequestsById,
        activeProposedPlansById,
        activeRunRecoveriesById,
        chatSendButtonLabel,
        hasRenderableConversationHistory,
        isChatInputDisabled,
        isConversationTurnStarting,
        latestFlowLaunchId,
        latestFlowRunRequestId,
    } = projectsHomeViewModel
    const recordModelView = activeConversationRecord?.model_settings_view
    const inheritsRole = recordModelView?.source === 'role'
    const inheritsProjectOrWorkspace = Boolean(
        recordModelView
        && !recordModelView.stored
        && recordModelView.source !== 'conversation'
        && !inheritsRole,
    )
    const liveInheritedView = inheritedModelView.status === 'loaded' ? inheritedModelView.view : undefined
    const liveInheritedEffective = liveInheritedView?.effective ?? undefined
    const liveInheritedSource = liveInheritedView?.source
    const activeModelView = inheritsRole
        ? recordModelView
        : inheritsProjectOrWorkspace
            ? (liveInheritedView ?? recordModelView)
            : (recordModelView ?? liveInheritedView)
    const effectiveModelSettings = activeModelView ? activeModelView.effective : undefined
    // Where "Use default" lands: a role chat's role default, else the live project/workspace default. A standing
    // role's chat with its own choice hides the role default from this view, so its reset destination is unknown.
    const roleHidesResetDestination = Boolean(activeConversationSummary?.standing_role) && recordModelView?.source === 'conversation'
    const resetDestinationView = inheritsRole ? recordModelView : roleHidesResetDestination ? undefined : liveInheritedView
    const pendingInherits = Boolean(pendingChatSettings && !pendingChatSettings.provider && !pendingChatSettings.llm_profile)
    // A pending "Use default" resolves against the reset destination, as the backend will once it saves.
    const pendingEffectiveSettings = pendingChatSettings
        ? withInheritedModelSettings(pendingChatSettings, resetDestinationView?.effective ?? undefined)
        : null
    const acknowledgedChatProvider = activeModelView
        ? (effectiveModelSettings?.llm_profile || effectiveModelSettings?.provider || '')
        : storedChatProvider
    const activeProjectChatProvider = pendingEffectiveSettings
        ? pendingEffectiveSettings.llm_profile || pendingEffectiveSettings.provider || ''
        : acknowledgedChatProvider
    const currentModelSettings = useMemo<ModelSettings>(() => pendingChatSettings ?? (
        activeModelView
            ? (effectiveModelSettings ?? INHERITED_MODEL_SETTINGS)
            : {
                provider: !activeConversationRecord && uiDefaults.llm_profile ? null : storedChatProvider || null,
                llm_profile: !activeConversationRecord ? uiDefaults.llm_profile || null : null,
                model: storedChatModel || null,
                reasoning_effort: storedChatReasoningEffort || null,
            }
    ), [pendingChatSettings, activeModelView, effectiveModelSettings, activeConversationRecord, uiDefaults.llm_profile, storedChatProvider, storedChatModel, storedChatReasoningEffort])
    // A saved chat's revision is unknown until its snapshot loads, so its settings can't be edited yet.
    const isConversationHydrating = Boolean(activeProjectPath && activeConversationId && !activeConversationRecord
        && conversationCache.summariesByProjectPath[activeProjectPath]?.some((entry) => entry.conversation_id === activeConversationId))
    const editableModelSettings = pendingChatSettings ?? activeConversationRecord?.model_settings_view?.stored ?? INHERITED_MODEL_SETTINGS
    const discovery = useModelOptions(activeProjectPath)
    // Codex's models are known once its check is in.
    const activeProjectChatModelsResponse = discovery?.payload?.providers.codex.status === 'checking' ? undefined : discovery?.payload
    const activeProjectChatModels = activeProjectChatModelsResponse?.models || []
    const activeProviderStatus = activeProjectChatProvider ? discovery?.payload?.providers?.[activeProjectChatProvider] : undefined
    const planModeCapability = activeProviderStatus?.capabilities?.plan_mode
    const planModeUnsupportedReason = planModeCapability?.state === 'unsupported'
        ? (planModeCapability.reason || 'Plan mode is unavailable for this harness.')
        : activeProjectChatProvider?.startsWith('acp:') && planModeCapability?.state !== 'supported'
            ? 'Plan mode is unavailable for this ACP harness.'
            : null
    const isCodexProvider = activeProjectChatProvider === 'codex'
    const codexModels = activeProjectChatModels.filter((model) => model.provider === 'codex')
    const activeProjectChatModel = pendingEffectiveSettings
        ? pendingEffectiveSettings.model || ''
        : activeModelView
            ? (effectiveModelSettings?.model || '')
            : storedChatModel
    // An explicit pending choice has no backend view until it saves; the acknowledged view's errors are stale for it.
    const statusModelView = pendingChatSettings
        ? (pendingInherits ? resetDestinationView : undefined)
        : activeModelView
    // Fresh chats and "Use default" are checked against the inherited view, so nothing is ready until it loads.
    const awaitsInheritedView = !statusModelView && (pendingInherits || (!pendingChatSettings && !activeConversationRecord))
    // A send during a harness switch would go out under the harness it replaces; same-harness edits queue the send instead.
    // A pending reset follows live default changes, so its harness is checked on every render as well as on each edit.
    const pendingSwitchesHarness = Boolean(pendingChatDraft) && isHarnessSwitch(pendingChatDraft!.baseline, harnessOf(pendingEffectiveSettings))
    const isHarnessSwitchSaving = Boolean(pendingChatDraft?.switchesHarness) || pendingSwitchesHarness
    const backendModelError = statusModelView?.validation_errors?.filter(Boolean).join(' ') || null
    const backendModelAvailabilityMessage = backendModelError
        ?? (statusModelView && statusModelView.effective === null ? NO_MODEL_SELECTED_MESSAGE : null)
        ?? (awaitsInheritedView && inheritedModelView.status === 'failed' ? INHERITED_LOAD_FAILED_MESSAGE : null)
    const isCodexModelSelectable = codexModels.some((model) => model.id === activeProjectChatModel)
    const codexAvailabilityMessage = isCodexProvider
        ? activeProjectChatModelsResponse?.providers.codex.status === 'unavailable'
            ? activeProjectChatModelsResponse.providers.codex.error || 'Codex model discovery failed.'
            : activeProjectChatModelsResponse?.providers.codex.status === 'available' && codexModels.length === 0
                ? 'No Codex models are available.'
                : activeProjectChatModelsResponse && activeProjectChatModel && !isCodexModelSelectable
                    ? 'The saved Codex model is no longer available. Select another model.'
                    : null
        : null
    const chatModelAvailabilityMessage = backendModelAvailabilityMessage ?? codexAvailabilityMessage
    // Whether a harness needs a model is the backend's rule: an empty Codex model is left to its validation.
    const isChatModelReady = !chatModelAvailabilityMessage && !awaitsInheritedView && !isHarnessSwitchSaving
        && (!isCodexProvider || Boolean(activeProjectChatModelsResponse))
    const isChatSubmissionDisabled = isConversationTurnStarting || !isChatModelReady
    const follow = useScrollFollow(activeConversationId, hasRenderableConversationHistory)

    const activateConversationThread = useCallback((projectPath: string, conversationId: string, source = 'unknown') => {
        debugProjectChat('activate conversation thread', {
            source,
            projectPath,
            conversationId,
        })
        updateProjectSessionState(projectPath, { conversationId })
        void persistProjectState(projectPath, {
            active_conversation_id: conversationId,
            last_accessed_at: new Date().toISOString(),
        })
    }, [persistProjectState, updateProjectSessionState])

    const ensureConversationId = useCallback(() => {
        if (!activeProjectPath) {
            return null
        }
        const existing = activeConversationId
            ?? useStore.getState().projectSessionsByPath[activeProjectPath]?.conversationId
            ?? null
        if (existing) {
            return existing
        }
        const conversationId = buildProjectConversationId(activeProjectPath)
        activateConversationThread(activeProjectPath, conversationId, 'ensure-conversation')
        return conversationId
    }, [activeConversationId, activeProjectPath, activateConversationThread])

    useEffect(() => {
        setRequestUserInputActionError(null)
        setSubmittingRequestUserInputIds({})
        setModelPickerOpen(false)
    }, [activeConversationId, activeProjectPath])

    useEffect(() => {
        if (!pendingConversationTurn || !activeConversationRecord) {
            return
        }
        if (
            pendingConversationTurn.conversationId === activeConversationRecord.conversation_id
            && compareRevisions(activeConversationRecord.latestRevision, pendingConversationTurn.afterRevision) > 0
        ) {
            setPendingConversationTurn(null)
        }
    }, [activeConversationRecord, pendingConversationTurn, setPendingConversationTurn])

    // A sent message stays pending until the server records it under its id.
    useEffect(() => {
        if (!activeConversationRecord || !pendingMessages.some((message) => isPendingMessageRecorded(activeConversationRecord, message.id))) {
            return
        }
        const conversationId = activeConversationRecord.conversation_id
        const store = useStore.getState()
        store.updateHomeConversationSession(conversationId, {
            pendingMessages: (store.homeConversationSessionsById[conversationId]?.pendingMessages ?? [])
                .filter((message) => !isPendingMessageRecorded(activeConversationRecord, message.id)),
        })
    }, [activeConversationRecord, pendingMessages])

    const attachmentUrl = useMemo(() => (
        activeConversationId && activeProjectPath
            ? (attachmentId: string) => conversationAttachmentUrl(activeConversationId, attachmentId, activeProjectPath)
            : undefined
    ), [activeConversationId, activeProjectPath])
    const composerAttachments = useComposerAttachments({
        activeConversationId,
        activeProjectPath,
        ensureConversationId,
        setPanelError,
    })

    const isModelSettingsLocked = isConversationHydrating || isConversationTurnStarting || isConversationUnavailable
    // On a fresh chat, wait until the actual project/workspace default loads before resolving inherited settings.
    // On an open inherited chat, track live project/workspace default updates while respecting role precedence.
    const isFreshInheritedChat = !activeConversationRecord && !pendingChatSettings
    const resolvedInheritedModelSettings = isFreshInheritedChat
        ? liveInheritedEffective
        : inheritsRole
            ? recordModelView?.effective ?? undefined
            : editableModelSettings === INHERITED_MODEL_SETTINGS
                ? (inheritedModelView.status === 'loading'
                    ? undefined
                    : (liveInheritedView ? (liveInheritedView.effective ?? undefined) : (recordModelView?.effective ?? currentModelSettings)))
                : resetDestinationView?.effective ?? undefined
    const resolvedModelSettingsSource = pendingChatSettings
        ? (pendingInherits ? (inheritsRole || roleHidesResetDestination ? 'role' : liveInheritedSource) : 'conversation')
        : inheritsRole
            ? 'role'
            : inheritsProjectOrWorkspace
                ? (liveInheritedSource ?? recordModelView?.source)
                : (recordModelView?.source ?? liveInheritedSource)

    // What "Use default" lands on when it names no model: a harness's own default, nothing, or not known here.
    const modelDefaultLabel = roleHidesResetDestination
        ? 'Role default'
        : resolvedInheritedModelSettings?.provider || resolvedInheritedModelSettings?.llm_profile
            ? 'Provider default'
            : resolvedInheritedModelSettings || resetDestinationView ? 'No default model' : 'Default not loaded'

    const persistChatSettings = useCallback((values: ModelSettings | null): Promise<boolean> => {
        if (!activeProjectPath) return Promise.resolve(false)
        const conversationId = ensureConversationId()
        if (!conversationId) return Promise.resolve(false)
        setPanelError(null)
        // Compared with the harness acknowledged when the save started, so neither a later edit back to it nor a
        // live update showing the new one ends the switch before its save settles. Unknown harnesses count as a switch.
        const resolved = withInheritedModelSettings(values ?? INHERITED_MODEL_SETTINGS, resetDestinationView?.effective ?? undefined)
        const running = chatSettingsSaves.current.get(conversationId)
        const save: SettingsSave = running ?? {
            values,
            promise: Promise.resolve(true),
            baseline: activeModelView ? harnessOf(effectiveModelSettings) : null,
            switchesHarness: false,
        }
        save.values = values
        save.switchesHarness ||= isHarnessSwitch(save.baseline, harnessOf(resolved))
        const draft = { values: values ?? currentModelSettings, baseline: save.baseline, switchesHarness: save.switchesHarness }
        setChatSettingsDrafts((drafts) => ({ ...drafts, [conversationId]: draft }))
        if (running) return running.promise
        // Coalesced saves go to the environment the first started in; after a switch, their answers show nowhere.
        const environmentId = getActiveEnvironmentId()
        const shown = () => getActiveEnvironmentId() === environmentId
        const run = (async (): Promise<boolean> => {
            let revision = getConversationRecord(conversationId)?.settingsRevision ?? '0'
            try {
                // Coalesce edits while a save is in flight, then use its acknowledged revision.
                // A failed save stops the queue and drops the rejected optimistic draft so the composer reflects acknowledged settings.
                while (true) {
                    const saving = save.values
                    const ack = await updateConversationSettingsValidated(conversationId, {
                        project_path: activeProjectPath,
                        expected_revision: revision,
                        model_settings: saving,
                    }, environmentId)
                    revision = ack.revision
                    save.revision = revision
                    if (shown()) applyConversationBatch(activeProjectPath, conversationId, ack.changes, 'mutation', 'chat-settings-response')
                    if (save.values === saving) break
                }
                return true
            } catch (error) {
                if (shown()) setPanelError(extractApiErrorMessage(error, 'Unable to update the project chat settings.'))
                return false
            } finally {
                if (chatSettingsSaves.current.get(conversationId) === save) {
                    chatSettingsSaves.current.delete(conversationId)
                    setChatSettingsDrafts((drafts) => {
                        if (!(conversationId in drafts)) return drafts
                        const next = { ...drafts }
                        delete next[conversationId]
                        return next
                    })
                }
            }
        })()
        save.promise = run
        chatSettingsSaves.current.set(conversationId, save)
        return run
    }, [activeProjectPath, applyConversationBatch, ensureConversationId, setPanelError, currentModelSettings, resetDestinationView, activeModelView, effectiveModelSettings])

    // A switch first seen on render (a live default change under a pending reset) stays one until its save settles.
    useEffect(() => {
        if (!activeConversationId || !pendingSwitchesHarness || pendingChatDraft?.switchesHarness) return
        const running = chatSettingsSaves.current.get(activeConversationId)
        if (running) running.switchesHarness = true
        setChatSettingsDrafts((drafts) => drafts[activeConversationId]
            ? { ...drafts, [activeConversationId]: { ...drafts[activeConversationId]!, switchesHarness: true } }
            : drafts)
    }, [activeConversationId, pendingSwitchesHarness, pendingChatDraft?.switchesHarness])

    // A request waiting on these saves gets the settings revision they acknowledged, as it can't read
    // it from the chat's record once a switch reset it.
    const waitForPendingSettingsSave = useCallback(async (conversationId: string): Promise<boolean | string> => {
        let acknowledged: boolean | string = true
        while (true) {
            const running = chatSettingsSaves.current.get(conversationId)
            if (!running) return acknowledged
            const ok = await running.promise
            if (!ok) return false
            acknowledged = running.revision ?? acknowledged
        }
    }, [])

    const {
        onChatComposerSubmit,
        onRetryTurn,
        onSwitchChatMode,
    } = useConversationComposer({
        activeProjectPath,
        chatDraft,
        attachments: composerAttachments.attachments,
        isUploadBlocking: composerAttachments.isUploadBlocking,
        isChatInputDisabled: isChatSubmissionDisabled || isConversationUnavailable,
        isModelSettingsLocked,
        modelSettings: editableModelSettings,
        inheritedModelSettings: resolvedInheritedModelSettings,
        modelDiscovery: discovery,
        llmProfiles,
        onModelSettingsChange: (value: ModelSettings) => { void persistChatSettings(value) },
        onOpenModelPicker: () => setModelPickerOpen(true),
        waitForPendingSettingsSave,
        planModeUnsupportedReason,
        ensureConversationId,
        getCurrentConversationId: (projectPath) => (
            useStore.getState().projectSessionsByPath[projectPath]?.conversationId ?? null
        ),
        getConversationRecord,
        applyConversationBatch,
        formatErrorMessage: extractApiErrorMessage,
        setChatDraft,
        setPanelError,
        setPendingConversationTurn,
    })

    const {
        onCreateConversationThread,
        onDeleteConversationThread,
        onSelectConversationThread,
    } = useProjectThreadActions({
        activateConversationThread,
        updateProjectSessionState,
        clearHomeConversationSession,
        setPanelError,
        setPendingDeleteConversationId,
        commitConversationCache,
        persistProjectState,
    })

    const {
        onReviewFlowRunRequest,
        onReviewProposedPlan,
        pendingFlowRunRequestId,
        pendingProposedPlanId,
    } = useConversationReviews({
        activeConversationId,
        activeProjectPath,
        applyConversationBatch,
        formatErrorMessage: extractApiErrorMessage,
        model,
        setPanelError,
    })

    const onOpenFlowRun = useCallback((request: { run_id?: string | null; flow_name: string }) => {
        if (!request.run_id) {
            return
        }
        setRunsSelectedRunId(request.run_id)
        setViewMode('runs')
    }, [setRunsSelectedRunId, setViewMode])

    const onStopTurn = useCallback(async () => {
        if (!activeConversationId || !activeProjectPath) return
        try {
            const interrupted = await interruptConversationTurnValidated(activeConversationId, activeProjectPath)
            if (!interrupted) setPanelError('This turn is no longer running or does not support Stop.')
        } catch (error) {
            setPanelError(extractApiErrorMessage(error, 'Unable to stop the turn.'))
        }
    }, [activeConversationId, activeProjectPath, setPanelError])

    const onSubmitRequestUserInput = useCallback(async (requestId: string, answers: Record<string, string>, form?: FormReply) => {
        if (!activeConversationId || !activeProjectPath) {
            return
        }
        setRequestUserInputActionError(null)
        setSubmittingRequestUserInputIds((current) => ({
            ...current,
            [requestId]: true,
        }))
        try {
            const ack = await submitConversationRequestUserInputValidated(
                activeConversationId,
                requestId,
                {
                    project_path: activeProjectPath,
                    answers,
                    form,
                },
            )
            applyConversationBatch(activeProjectPath, activeConversationId, ack.changes, 'mutation', 'request-user-input-answer')
        } catch (error) {
            const message = extractApiErrorMessage(error, 'Unable to submit the requested input.')
            setRequestUserInputActionError(message)
        } finally {
            setSubmittingRequestUserInputIds((current) => {
                const next = { ...current }
                delete next[requestId]
                return next
            })
        }
    }, [activeConversationId, activeProjectPath, applyConversationBatch])

    // Older pages load on request; the newest window loads with the chat.
    const [olderMessages, setOlderMessages] = useState<{ conversationId: string; loading: boolean; error: string | null } | null>(null)
    const activeOlderMessages = olderMessages?.conversationId === activeConversationId ? olderMessages : null
    const onLoadOlderMessages = useCallback(async () => {
        const record = activeConversationId ? getConversationRecord(activeConversationId) : undefined
        const cursor = record?.olderCursor
        if (!activeProjectPath || !record || !cursor) return
        const conversationId = record.conversation_id
        setOlderMessages({ conversationId, loading: true, error: null })
        // A newer window, a reset or a generation change replaces the window this request was
        // issued for, and its response is then stale for good, even if the cursor comes back.
        const { windowEpoch } = record
        const isCurrentWindow = () => {
            const current = getConversationRecord(conversationId)
            return current?.windowEpoch === windowEpoch && current.olderCursor === cursor && !current.resetting
        }
        try {
            try {
                const page = await fetchConversationPageValidated(conversationId, activeProjectPath, cursor)
                if (isCurrentWindow()) {
                    applyConversationPage(activeProjectPath, page, 'older', 'older-page')
                }
            } catch (error) {
                if (!(error instanceof ConversationResetError)) throw error
                // Turns moved or the store changed under the cursor: start again from the newest window.
                const page = await fetchConversationPageValidated(conversationId, activeProjectPath)
                if (isCurrentWindow()) {
                    applyConversationPage(activeProjectPath, page, 'window', 'older-page-reset')
                }
            }
            setOlderMessages(null)
        } catch (error) {
            setOlderMessages({ conversationId, loading: false, error: extractApiErrorMessage(error, 'Unable to load older messages.') })
        }
    }, [activeConversationId, activeProjectPath, applyConversationPage])

    const activeProjectLabel = activeProjectPath ? projectLabel(projectRegistry, activeProjectPath) : null

    return {
        isNarrowViewport,
        historyProps: {
            activeConversationId,
            activeProjectPath,
            activeProjectLabel,
            attachmentUrl,
            isConversationHistoryLoading,
            hasRenderableConversationHistory,
            activeConversationHistory,
            activeFlowRunRequestsById,
            activeFlowLaunchesById,
            activeProposedPlansById,
            activeRunRecoveriesById,
            latestFlowRunRequestId,
            latestFlowLaunchId,
            expandedToolCalls,
            expandedThinkingEntries,
            showThinking,
            pendingFlowRunRequestId,
            pendingProposedPlanId,
            requestUserInputActionError,
            submittingRequestUserInputIds,
            formatConversationTimestamp,
            onSubmitRequestUserInput,
            onToggleToolCallExpanded: toggleToolCallExpanded,
            onToggleThinkingEntryExpanded: toggleThinkingEntryExpanded,
            onReviewFlowRunRequest,
            onReviewProposedPlan,
            onOpenFlowRun,
            onRetryTurn,
            isConversationUnavailable,
            hasOlderMessages: Boolean(activeConversationRecord?.olderCursor),
            isLoadingOlderMessages: activeOlderMessages?.loading === true,
            olderMessagesError: activeOlderMessages?.error ?? null,
            onLoadOlderMessages,
        },
        sidebarProps: {
            isNarrowViewport,
            activeProjectPath,
            activeConversationId,
            conversationSummariesByProjectPath: conversationCache.summariesByProjectPath,
            conversationSummariesStatusByProjectPath: homeThreadSummariesStatusByProjectPath,
            pendingDeleteConversationId,
            onCreateConversationThread,
            onSelectConversationThread,
            onDeleteConversationThread,
            formatConversationAgeShort,
        },
        surfaceProps: {
            activeProjectLabel,
            activeProjectPath,
            hasOpenChat: Boolean(activeConversationId),
            activeConversationTitle: activeConversationRecord?.title ?? activeConversationSummary?.title ?? null,
            activeConversationHandle: activeConversationRecord?.conversation_handle || activeConversationSummary?.conversation_handle || null,
            activeConversationUpdatedAt: activeConversationRecord?.updated_at ?? activeConversationSummary?.updated_at ?? null,
            activeChatMode,
            planModeSupported: !planModeUnsupportedReason,
            contextUsage: latestContextUsage((activeConversationRecord?.orderedTurnIds ?? []).map((turnId) => activeConversationRecord?.turnsById[turnId])),
            onChatModeChange: isFreshInheritedChat && inheritedModelView.status === 'loading'
                ? undefined
                : (mode: ConversationChatMode) => { void onSwitchChatMode(mode) },
            hasThinking: activeConversationHistory.some((entry) => isThinkingEntry(entry) && entry.content.trim().length > 0),
            showThinking,
            onShowThinkingChange: setShowThinking,
            // The picker edits what this conversation stores; effective settings would hide inheritance.
            modelSettings: editableModelSettings,
            // While nothing is stored, the conversation's effective settings are what it inherits.
            inheritedModelSettings: resolvedInheritedModelSettings,
            modelDefaultLabel,
            onModelSettingsChange: (value: ModelSettings) => { void persistChatSettings(value) },
            isModelSettingsLocked,
            modelPickerOpen,
            onModelPickerOpenChange: setModelPickerOpen,
            chatModelAvailabilityMessage,
            hasRenderableConversationHistory,
            follow,
            isNarrowViewport,
            chatDraft,
            attachments: composerAttachments.attachments,
            onAddAttachments: composerAttachments.addFiles,
            onRetryAttachment: composerAttachments.retry,
            onRemoveAttachment: composerAttachments.remove,
            isAttachmentSendPending: composerAttachments.isSending,
            isUploadBlocking: composerAttachments.isUploadBlocking,
            chatSendButtonLabel,
            // A deleted chat takes no more messages.
            isChatInputDisabled: isChatInputDisabled || isConversationUnavailable,
            isChatSendDisabled: isChatSubmissionDisabled || isConversationUnavailable,
            panelError,
            onStopTurn: projectsHomeViewModel.hasActiveAssistantTurn ? onStopTurn : undefined,
            onChatComposerSubmit,
            onChatDraftChange: setChatDraft,
            modelSettingsSource: resolvedModelSettingsSource,
        },
    }
}
