import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react'
import { flushSync } from 'react-dom'
import { ArrowDownLeft, ArrowUpRight, RefreshCw } from 'lucide-react'
import { DisclosureSummary } from '@/components/app/disclosure-summary'
import { useDialogController } from '@/components/app/dialog-controller'
import { InlineError } from '@/components/app/inline-error'
import { SectionHeading } from '@/components/app/section-heading'
import { Well } from '@/components/app/well'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import {
    applyLocalLinkAdded,
    applyLocalLinkRemoved,
    applyLocalLinkSuperseded,
    applyLocalTokenRevoked,
    getActiveEnvironmentId,
    LinkListTracker,
    localLinksSeenBefore,
    recordConfirmedLinkRemoval,
    refreshLocalLinks,
    refreshLocalMachines,
    refreshLocalTokens,
    registerLocalRefreshListener,
    sameLink,
    selectActiveMachineName,
    selectEnvironment,
    setLocalSharing,
    takeLinkTicket,
    useActiveEnvironment,
    type EnvironmentDescriptor,
    type EnvironmentLink,
    type LanSharingStatus,
    type PeerToken,
    type PeerTokenRow,
    type ResourceStatus,
} from '@/lib/activeEnvironment'
import { useStore } from '@/store'
import { ConnectMachineSection } from './machines/ConnectMachineSection'
import { CopyButton, EMPTY_FEEDBACK, SectionFeedback, type FeedbackState } from './machines/SectionFeedback'
import { SharingSection } from './machines/SharingSection'
import {
    addEnvironmentLink,
    armExpiryTimer,
    createLanInvite,
    createPairingCode,
    expireInviteReceipt,
    expirePairingReceipt,
    fetchEnvironmentDescriptor,
    fetchEnvironmentLinks,
    fetchLinkProjects,
    fetchPeerTokens,
    formatLocalDateTime,
    formField,
    friendlyMachineError,
    removeEnvironmentLink,
    revealElement,
    revokePeerToken,
    updateLanSharing,
    type AddEnvironmentLinkInput,
    type LanInviteReceipt,
    type PairingCodeReceipt,
} from './services/machinesService'

type ProjectLookup = { loading?: boolean; projects?: string[]; error?: string }
type SectionKey = 'sharing' | 'links' | 'access' | 'code' | 'manualLink'

type RemoteMutation =
    | { revoked: PeerToken }
    | { linked: EnvironmentLink; sent: number; before: EnvironmentLink[] }
    | { unlinked: EnvironmentLink }

type LiveCard = {
    environmentId: string | null
    active: boolean
    deliverError: (section: SectionKey, message: string) => void
    settleRemote: (mutation: RemoteMutation) => void
}

// Leaving Settings unmounts the card and switching environments remounts it, so an action error
// settling after unmount reaches only a card for its originating environment, or waits until it remounts.
const liveCards = new Set<LiveCard>()
const hasActiveCard = (environmentId: string | null) =>
    Array.from(liveCards).some((card) => card.environmentId === environmentId && card.active)
const undeliveredErrors = new Map<string | null, { section: SectionKey; message: string }[]>()

const firstEnabledIn = (scope: Element | null) =>
    scope?.querySelector<HTMLElement>('button:enabled, input:enabled') ?? null

const appendError = (prev: FeedbackState, message: string): FeedbackState => ({
    error: [prev.error, message].filter(Boolean).join('\n'),
})

export function EnvironmentLinksCard({ active = true }: { active?: boolean }) {
    const env = useActiveEnvironment()
    const { activeEnvironmentId } = env
    const isLocalEnvironment = activeEnvironmentId === null

    // Remote-only state (local state lives in the unified activeEnvironment store).
    const [remoteDescriptor, setRemoteDescriptor] = useState<EnvironmentDescriptor | null>(null)
    const [remoteDescriptorStatus, setRemoteDescriptorStatus] = useState<ResourceStatus>('idle')
    const [remoteTokens, setRemoteTokens] = useState<PeerTokenRow[]>([])
    const [remoteTokensStatus, setRemoteTokensStatus] = useState<ResourceStatus>('idle')
    const [remoteLinks, setRemoteLinks] = useState<EnvironmentLink[]>([])
    const [remoteLinksLoaded, setRemoteLinksLoaded] = useState(false)
    const [remoteLinksError, setRemoteLinksError] = useState<{ ticket: number; message: string } | null>(null)
    const [remoteLoading, setRemoteLoading] = useState(false)
    const remoteLinksRef = useRef<EnvironmentLink[]>([])
    const remoteTrackerRef = useRef(new LinkListTracker(activeEnvironmentId))
    const remoteRefreshSeqRef = useRef(0)

    // Unified view over local (shared store) or remote (card state).
    const descriptor = isLocalEnvironment ? env.localDescriptor : remoteDescriptor
    const descriptorStatus = isLocalEnvironment ? env.localDescriptorStatus : remoteDescriptorStatus
    const sharing = isLocalEnvironment ? env.localSharing : null
    const sharingStatus = isLocalEnvironment ? env.localSharingStatus : 'idle'
    const tokens = isLocalEnvironment ? env.localTokens : remoteTokens
    const tokensStatus = isLocalEnvironment ? env.localTokensStatus : remoteTokensStatus
    const links = isLocalEnvironment ? env.links : remoteLinks
    const linksLoaded = isLocalEnvironment ? env.linksLoaded : remoteLinksLoaded
    const linksListingError = isLocalEnvironment ? env.linksError : remoteLinksError?.message ?? null
    const loading = isLocalEnvironment ? env.localMachinesLoading : remoteLoading
    const tokensLoaded = tokensStatus === 'ready'

    const activeMachine = selectActiveMachineName(env, descriptor)
    const machineLabel = activeMachine.isRemote ? activeMachine.name : 'this machine'

    // Per-section feedback (no shared card-wide router).
    const [sharingFeedback, setSharingFeedback] = useState<FeedbackState>(EMPTY_FEEDBACK)
    const [linksFeedback, setLinksFeedback] = useState<FeedbackState>(EMPTY_FEEDBACK)
    const [accessFeedback, setAccessFeedback] = useState<FeedbackState>(EMPTY_FEEDBACK)
    const [idFeedback, setIdFeedback] = useState<FeedbackState>(EMPTY_FEEDBACK)
    const [codeFeedback, setCodeFeedback] = useState<FeedbackState>(EMPTY_FEEDBACK)
    const [manualLinkFeedback, setManualLinkFeedback] = useState<FeedbackState>(EMPTY_FEEDBACK)
    const [resetKey, setResetKey] = useState(0)

    const [inviteReceipt, setInviteReceipt] = useState<LanInviteReceipt | null>(null)
    const [pairingCode, setPairingCode] = useState<PairingCodeReceipt | null>(null)
    const [busy, setBusy] = useState(false)
    const [projectsByEnv, setProjectsByEnv] = useState<Record<string, ProjectLookup>>({})
    const lookupsRef = useRef(new Map<string, EnvironmentLink>())
    const liveCardRef = useRef<LiveCard | null>(null)
    const sharingSwitchRef = useRef<HTMLButtonElement | null>(null)
    const { confirm } = useDialogController()

    const setSectionFeedback = useCallback((section: SectionKey, updater: FeedbackState | ((prev: FeedbackState) => FeedbackState)) => {
        const setter = {
            sharing: setSharingFeedback,
            links: setLinksFeedback,
            access: setAccessFeedback,
            code: setCodeFeedback,
            manualLink: setManualLinkFeedback,
        }[section]
        setter(updater)
    }, [])

    const clearTransientStatuses = useCallback(() => {
        setResetKey((value) => value + 1)
        const stripStatus = (prev: FeedbackState) => (prev.status ? { ...prev, status: null } : prev)
        setSharingFeedback(stripStatus)
        setLinksFeedback(stripStatus)
        setAccessFeedback(stripStatus)
        setIdFeedback(stripStatus)
        setCodeFeedback(stripStatus)
        setManualLinkFeedback(stripStatus)
    }, [])

    const forgetProjects = useCallback((environmentId: string) => {
        lookupsRef.current.delete(environmentId)
        setProjectsByEnv((prev) => {
            if (!(environmentId in prev)) return prev
            const next = { ...prev }
            delete next[environmentId]
            return next
        })
    }, [])

    // Drop cached/in-flight Projects lookups whenever a link is removed or replaced with another version.
    useEffect(() => {
        for (const [environmentId, lookup] of lookupsRef.current) {
            if (!links.some((row) => sameLink(row, lookup))) forgetProjects(environmentId)
        }
    }, [links, forgetProjects])

    // Withdraw any active invite receipt whenever local sharing is inactive or cannot be confirmed.
    useEffect(() => {
        if (!isLocalEnvironment) return
        if (sharingStatus === 'failed' || (sharingStatus === 'ready' && !sharing?.active)) {
            setInviteReceipt(null)
        }
    }, [isLocalEnvironment, sharingStatus, sharing?.active])

    const showRemoteLinks = useCallback((next: EnvironmentLink[]) => {
        remoteLinksRef.current = next
        setRemoteLinks(next)
    }, [])

    const refreshRemote = useCallback(async () => {
        const seq = ++remoteRefreshSeqRef.current
        const linksTicket = takeLinkTicket()
        setRemoteLoading(true)
        setRemoteDescriptorStatus((prev) => (prev === 'idle' ? 'loading' : prev))
        setRemoteTokensStatus((prev) => (prev === 'idle' ? 'loading' : prev))
        const [descriptorResult, tokensResult, linksResult] = await Promise.allSettled([
            fetchEnvironmentDescriptor(),
            fetchPeerTokens(),
            fetchEnvironmentLinks(),
        ])
        if (seq !== remoteRefreshSeqRef.current) return
        if (descriptorResult.status === 'fulfilled') {
            setRemoteDescriptor(descriptorResult.value)
            setRemoteDescriptorStatus('ready')
        } else {
            setRemoteDescriptorStatus('failed')
        }
        if (tokensResult.status === 'fulfilled') {
            setRemoteTokens(tokensResult.value)
            setRemoteTokensStatus('ready')
        } else {
            setRemoteTokensStatus('failed')
        }
        if (linksResult.status === 'fulfilled') {
            if (remoteTrackerRef.current.acceptListing(linksTicket, linksResult.value)) {
                setRemoteLinksError((prev) => (prev && prev.ticket < linksTicket ? null : prev))
                showRemoteLinks(linksResult.value)
                setRemoteLinksLoaded(true)
            }
        } else if (linksTicket > remoteTrackerRef.current.shownTicket) {
            setRemoteLinksError({ ticket: linksTicket, message: 'Could not load connected machines. Try refreshing.' })
            setRemoteLinksLoaded(false)
        }
        setRemoteLoading(false)
    }, [showRemoteLinks])

    const refresh = useCallback(async () => {
        setPairingCode(expirePairingReceipt)
        setInviteReceipt(expireInviteReceipt)
        if (isLocalEnvironment) {
            await refreshLocalMachines()
        } else {
            await refreshRemote()
        }
    }, [isLocalEnvironment, refreshRemote])

    const applyRemoteMutation = useCallback((mutation: RemoteMutation) => {
        remoteRefreshSeqRef.current += 1
        if ('revoked' in mutation) {
            const id = mutation.revoked.token_id
            setRemoteTokens((prev) => prev.some((row) => row.token_id === id)
                ? prev.map((row) => (row.token_id === id ? { ...row, revoked: true } : row))
                : [...prev, { ...mutation.revoked, revoked: true }])
            return
        }
        if ('linked' in mutation) {
            forgetProjects(mutation.linked.environment_id)
            const next = remoteTrackerRef.current.applyAdded(remoteLinksRef.current, mutation.linked, mutation.sent, mutation.before)
            if (next) showRemoteLinks(next)
        } else {
            const next = remoteTrackerRef.current.applyRemoved(remoteLinksRef.current, mutation.unlinked)
            showRemoteLinks(next)
            setRemoteLinksLoaded(false)
        }
    }, [forgetProjects, showRemoteLinks])

    // Load on activate; on local view, share the single window.focus listener with EnvironmentBootstrap.
    useEffect(() => {
        if (!active) return
        void refresh()
        if (!isLocalEnvironment) return
        return registerLocalRefreshListener('machines')
    }, [active, isLocalEnvironment, refresh])

    // Register mounted card to receive late errors or remote mutations from an unmounted instance.
    useEffect(() => {
        const deliverError = (section: SectionKey, message: string) => {
            setSectionFeedback(section, (prev) => appendError(prev, message))
        }
        const card: LiveCard = {
            environmentId: activeEnvironmentId,
            active,
            deliverError,
            settleRemote: (mutation) => {
                applyRemoteMutation(mutation)
                if (active) void refreshRemote()
            },
        }
        liveCards.add(card)
        liveCardRef.current = card
        const queued = undeliveredErrors.get(activeEnvironmentId)
        if (queued?.length) {
            undeliveredErrors.delete(activeEnvironmentId)
            for (const item of queued) deliverError(item.section, item.message)
        }
        return () => {
            liveCards.delete(card)
            liveCardRef.current = null
        }
    }, [active, activeEnvironmentId, applyRemoteMutation, refreshRemote, setSectionFeedback])

    // Expire single-use receipts on time while mounted and clear their creation status on expiry.
    useEffect(() => {
        if (!pairingCode?.code) {
            setCodeFeedback((prev) => (prev.status ? { ...prev, status: null } : prev))
            return
        }
        return armExpiryTimer(pairingCode.expires_at, () => {
            setPairingCode(expirePairingReceipt)
        })
    }, [pairingCode])

    useEffect(() => {
        if (!inviteReceipt?.invite) {
            setSharingFeedback((prev) => (prev.srOnlyStatus ? { ...prev, status: null, srOnlyStatus: false } : prev))
            return
        }
        return armExpiryTimer(inviteReceipt.expires_at, () => {
            setInviteReceipt(expireInviteReceipt)
        })
    }, [inviteReceipt])

    const reportSectionError = (section: SectionKey, message: string, targetEnv: string | null = activeEnvironmentId) => {
        if (liveCardRef.current && targetEnv === activeEnvironmentId) {
            setSectionFeedback(section, (prev) => appendError(prev, message))
            return
        }
        const shown = Array.from(liveCards).find((card) => card.environmentId === targetEnv)
        if (shown) {
            shown.deliverError(section, message)
        } else {
            const existing = undeliveredErrors.get(targetEnv) ?? []
            undeliveredErrors.set(targetEnv, [...existing, { section, message }])
        }
    }

    const confirmThenRun = async (
        trigger: HTMLElement | null,
        options: Parameters<typeof confirm>[0],
        section: SectionKey,
        progress: string,
        formatError: (error: unknown) => string,
        action: () => Promise<void>,
    ) => {
        const container = trigger?.closest('section') ?? null
        const cardElement = trigger?.closest('[data-slot="card"]') ?? null
        if (!(await confirm(options))) {
            if (trigger) window.setTimeout(() => { if (trigger.isConnected) trigger.focus() }, 0)
            return
        }
        setBusy(true)
        setSectionFeedback(section, { progress })
        try {
            await action()
        } catch (err) {
            reportSectionError(section, formatError(err))
        } finally {
            flushSync(() => setBusy(false))
            if (liveCardRef.current) {
                setSectionFeedback(section, (prev) => (prev.progress ? { ...prev, progress: null } : prev))
            }
            if (!document.activeElement || document.activeElement === document.body) {
                const target = trigger?.isConnected
                    ? trigger
                    : firstEnabledIn(container)
                        ?? container?.querySelector<HTMLElement>('[role="status"]')
                        ?? firstEnabledIn(cardElement)
                target?.focus()
            }
        }
    }

    const handleToggleSharing = async (nextEnabled: boolean, trigger: HTMLElement | null = sharingSwitchRef.current) => {
        if (!isLocalEnvironment) return
        const options = nextEnabled
            ? {
                title: sharing?.enabled ? 'Restart network sharing?' : 'Share this machine on your network?',
                description: 'Paired Spark machines on your local network will be able to open projects and run tasks on this machine. You can turn sharing off at any time.',
                confirmLabel: sharing?.enabled ? 'Start sharing' : 'Turn on sharing',
                cancelLabel: 'Cancel',
            }
            : {
                title: 'Turn off sharing?',
                description: !sharing?.active
                    ? 'Sharing will stay off when Spark restarts. Saved permissions will be kept.'
                    : 'Paired machines will no longer be able to connect through network sharing. Their permissions will be saved for when you turn it back on.',
                confirmLabel: 'Turn off sharing',
                cancelLabel: 'Cancel',
            }

        await confirmThenRun(
            trigger,
            options,
            'sharing',
            nextEnabled ? 'Starting sharing…' : 'Stopping sharing…',
            (err) => friendlyMachineError(err, nextEnabled ? 'enable-sharing' : 'disable-sharing'),
            async () => {
                const next = await updateLanSharing(nextEnabled ? { enabled: true, confirmed: true } : { enabled: false })
                // Always persist into the shared local store even if Settings unmounted while waiting.
                setLocalSharing(next)
                if (liveCardRef.current) {
                    if (!next.active) setInviteReceipt(null)
                    setSharingFeedback(next.enabled ? EMPTY_FEEDBACK : { status: 'Network sharing stopped. Saved permissions are unchanged.' })
                }
                if (hasActiveCard(null)) await refreshLocalTokens()
            },
        )
    }

    const handleCreateInvite = async (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        if (!isLocalEnvironment || sharingStatus !== 'ready' || !sharing?.active) return
        const form = event.currentTarget
        const label = formField(new FormData(form), 'invite_label')
        setBusy(true)
        setSharingFeedback({ progress: 'Creating invite…' })
        try {
            const receipt = await createLanInvite(label)
            if (!liveCardRef.current) return
            const checked = expireInviteReceipt(receipt)
            setInviteReceipt(checked)
            setSharingFeedback(checked?.invite ? { status: 'Created a single-use invite.', srOnlyStatus: true } : EMPTY_FEEDBACK)
            form.reset()
        } catch (err) {
            reportSectionError('sharing', friendlyMachineError(err, 'create-invite'))
        } finally {
            setBusy(false)
            if (liveCardRef.current) setSharingFeedback((prev) => (prev.progress ? { ...prev, progress: null } : prev))
        }
    }

    const handleGetInviteToCopy = () => {
        const current = expireInviteReceipt(inviteReceipt)
        if (current?.invite) return current.invite
        setInviteReceipt(current)
        setSharingFeedback((prev) => (prev.status ? { ...prev, status: null } : prev))
        return null
    }

    const handleCreateCode = async (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        if (!isLocalEnvironment) return
        const form = event.currentTarget
        const label = formField(new FormData(form), 'code_label')
        setBusy(true)
        setCodeFeedback({ progress: 'Creating pairing code…' })
        try {
            const receipt = await createPairingCode(label)
            if (!liveCardRef.current) return
            const checked = expirePairingReceipt(receipt)
            setPairingCode(checked)
            setCodeFeedback(checked?.code ? { status: 'Created a single-use pairing code.', srOnlyStatus: true } : EMPTY_FEEDBACK)
            form.reset()
        } catch (err) {
            reportSectionError('code', friendlyMachineError(err, 'create-code'))
        } finally {
            setBusy(false)
            if (liveCardRef.current) setCodeFeedback((prev) => (prev.progress ? { ...prev, progress: null } : prev))
        }
    }

    const handleGetCodeToCopy = () => {
        const current = expirePairingReceipt(pairingCode)
        if (current?.code) return current.code
        setPairingCode(current)
        setCodeFeedback((prev) => (prev.status ? { ...prev, status: null } : prev))
        return null
    }

    const handleRevoke = (token: PeerToken, trigger: HTMLElement) => {
        const name = token.label || 'Unnamed machine'
        return confirmThenRun(
            trigger,
            {
                title: 'Revoke access?',
                description: `This removes the permission granted to ${name} on ${formatLocalDateTime(token.created_at)}. Other permissions still work, even if they have the same name.`,
                confirmLabel: 'Revoke access',
                cancelLabel: 'Cancel',
                confirmVariant: 'destructive',
            },
            'access',
            `Revoking permission for ${name}…`,
            (err) => friendlyMachineError(err, 'revoke-access'),
            async () => {
                await revokePeerToken(token.token_id)
                if (isLocalEnvironment) {
                    applyLocalTokenRevoked(token)
                    if (liveCardRef.current) setAccessFeedback({ status: `Revoked one permission for ${name}.` })
                    if (hasActiveCard(null)) await refreshLocalMachines()
                } else {
                    applyRemoteMutation({ revoked: token })
                    if (liveCardRef.current) setAccessFeedback({ status: `Revoked one permission for ${name}.` })
                    for (const card of liveCards) {
                        if (card !== liveCardRef.current && card.environmentId === activeEnvironmentId) {
                            card.settleRemote({ revoked: token })
                        }
                    }
                    if (liveCardRef.current) await refreshRemote()
                }
            },
        )
    }

    const submitAddLink = async (input: AddEnvironmentLinkInput) => {
        const sent = takeLinkTicket()
        const before = isLocalEnvironment ? localLinksSeenBefore(sent) : remoteTrackerRef.current.seenBefore(sent)
        const created = await addEnvironmentLink(input)
        forgetProjects(created.environment_id)
        if (isLocalEnvironment) {
            applyLocalLinkAdded(created, sent, before)
            if (hasActiveCard(null)) await refreshLocalMachines()
        } else {
            applyRemoteMutation({ linked: created, sent, before })
            for (const card of liveCards) {
                if (card !== liveCardRef.current && card.environmentId === activeEnvironmentId) {
                    card.settleRemote({ linked: created, sent, before })
                }
            }
            if (liveCardRef.current) await refreshRemote()
        }
        return created.label || created.environment_id
    }

    const handleAddManualLink = async (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        const form = event.currentTarget
        const data = new FormData(form)
        const origin = formField(data, 'link_origin')
        const expected_id = formField(data, 'link_expected_id')
        const code = formField(data, 'link_code')
        const cert_sha256 = formField(data, 'link_cert_sha256')
        const label = formField(data, 'link_label')
        if (!origin || !expected_id || !code) {
            setManualLinkFeedback({ error: 'Enter the remote origin, expected environment ID, and pairing code.' })
            return
        }
        setBusy(true)
        setManualLinkFeedback({ progress: 'Connecting…' })
        // Clear the single-use pairing code immediately so rejected secrets are never left in the DOM.
        const codeInput = form.querySelector<HTMLInputElement>('#link-code')
        if (codeInput) codeInput.value = ''
        try {
            const addedName = await submitAddLink({ origin, expected_id, code, label, ...(cert_sha256 ? { cert_sha256 } : {}) })
            form.reset()
            if (liveCardRef.current) setManualLinkFeedback({ status: `Linked ${addedName}.` })
        } catch (err) {
            reportSectionError('manualLink', friendlyMachineError(err, 'manual-link'))
        } finally {
            setBusy(false)
            if (liveCardRef.current) setManualLinkFeedback((prev) => (prev.progress ? { ...prev, progress: null } : prev))
        }
    }

    const handleRemoveLink = (link: EnvironmentLink, trigger: HTMLElement) => {
        const name = link.label || link.environment_id
        return confirmThenRun(
            trigger,
            {
                title: `Remove ${name}?`,
                description: `This forgets the connection on ${machineLabel} and pauses work sent to ${name}. To revoke access too, open Machines on ${name}.`,
                confirmLabel: 'Remove',
                cancelLabel: 'Cancel',
                confirmVariant: 'destructive',
            },
            'links',
            `Removing ${name}…`,
            (err) => friendlyMachineError(err, 'remove-machine'),
            async () => {
                // DELETE goes by environment ID alone, and relinking that ID replaces its row, so only
                // delete the link the user confirmed if the server still has it unchanged.
                // ponytail: a relink landing between this check and the DELETE, or matching origin/label/second,
                // still loses; closing that needs a conditional DELETE on the server.
                const linksTicket = takeLinkTicket()
                const latest = await (isLocalEnvironment ? refreshLocalLinks() : fetchEnvironmentLinks())
                const nowActive = getActiveEnvironmentId()
                if (nowActive !== activeEnvironmentId) {
                    const from = descriptor?.display_name || activeMachine.name || 'the previous machine'
                    reportSectionError(
                        'links',
                        `You switched machines before the link to ${name} on ${from} was removed, so nothing was removed.`,
                        nowActive,
                    )
                    return
                }
                const current = latest.find((row) => row.environment_id === link.environment_id)
                if (!current || !sameLink(current, link)) {
                    if (isLocalEnvironment) {
                        applyLocalLinkSuperseded(linksTicket, latest, link, current)
                    } else {
                        const { links: nextLinks, acceptedLatest } = remoteTrackerRef.current.applySuperseded(
                            remoteLinksRef.current,
                            linksTicket,
                            latest,
                            link,
                            current,
                        )
                        showRemoteLinks(nextLinks)
                        if (acceptedLatest) {
                            setRemoteLinksError((prev) => (prev && prev.ticket < linksTicket ? null : prev))
                            setRemoteLinksLoaded(true)
                        }
                    }
                    reportSectionError(
                        'links',
                        `The link to ${name} changed since you chose to remove it, so nothing was removed. Review the current link before removing it again.`,
                    )
                    return
                }
                await removeEnvironmentLink(link.environment_id)
                if (isLocalEnvironment) {
                    applyLocalLinkRemoved(link)
                    if (liveCardRef.current) setLinksFeedback({ status: `Removed ${name}.` })
                    if (hasActiveCard(null)) await refreshLocalMachines()
                } else {
                    recordConfirmedLinkRemoval(activeEnvironmentId, link)
                    applyRemoteMutation({ unlinked: link })
                    if (liveCardRef.current) setLinksFeedback({ status: `Removed ${name}.` })
                    for (const card of liveCards) {
                        if (card !== liveCardRef.current && card.environmentId === activeEnvironmentId) {
                            card.settleRemote({ unlinked: link })
                        }
                    }
                    if (liveCardRef.current) await refreshRemote()
                }
            },
        )
    }

    const handleInspectProjects = async (link: EnvironmentLink) => {
        const existing = projectsByEnv[link.environment_id]
        if (existing?.projects) {
            forgetProjects(link.environment_id)
            return
        }
        const lookup = { ...link }
        lookupsRef.current.set(link.environment_id, lookup)
        setProjectsByEnv((prev) => ({ ...prev, [link.environment_id]: { loading: true } }))
        try {
            const projects = await fetchLinkProjects(link.environment_id)
            if (lookupsRef.current.get(link.environment_id) !== lookup) return
            setProjectsByEnv((prev) => ({ ...prev, [link.environment_id]: { projects } }))
        } catch (err) {
            if (lookupsRef.current.get(link.environment_id) !== lookup) return
            clearTransientStatuses()
            setProjectsByEnv((prev) => ({
                ...prev,
                [link.environment_id]: { error: friendlyMachineError(err, 'list-projects') },
            }))
        }
    }

    const activeTokens = tokens.filter((row) => !row.revoked_at && !row.revoked)
    const headerError = descriptorStatus === 'failed' ? 'Could not load the machine name. Try refreshing.' : null
    const accessListingError = tokensStatus === 'failed' ? 'Could not check which machines have access. Try refreshing.' : null

    return (
        <Card className="gap-4 py-4 text-sm [overflow-wrap:anywhere]">
            <CardHeader className="px-4">
                <SectionHeading
                    className="text-base"
                    action={
                        <Button
                            size="sm"
                            variant="ghost"
                            disabled={loading || busy}
                            onClick={() => {
                                clearTransientStatuses()
                                void refresh()
                            }}
                        >
                            <RefreshCw className={loading ? 'size-3.5 animate-spin' : 'size-3.5'} aria-hidden="true" />
                            Refresh
                        </Button>
                    }
                >
                    Machines
                </SectionHeading>
                <SectionFeedback listingError={headerError} scroll={false} />
            </CardHeader>

            <CardContent className="space-y-5 px-4 pt-0">
                <SharingSection
                    activeMachine={activeMachine}
                    descriptor={descriptor}
                    sharing={sharing}
                    sharingStatus={sharingStatus}
                    loading={loading}
                    busy={busy}
                    switchRef={sharingSwitchRef}
                    inviteReceipt={inviteReceipt}
                    feedback={sharingFeedback}
                    resetKey={resetKey}
                    onToggleSharing={(nextEnabled, trigger) => void handleToggleSharing(nextEnabled, trigger)}
                    onCreateInvite={(event) => void handleCreateInvite(event)}
                    onGetInviteToCopy={handleGetInviteToCopy}
                    onCopyError={(message) => setSharingFeedback({ error: message })}
                    onCopySuccess={() => setSharingFeedback((prev) => (prev.error ? { ...prev, error: null } : prev))}
                />

                <ConnectMachineSection
                    isLocalEnvironment={isLocalEnvironment}
                    machineName={machineLabel}
                    busy={busy}
                    resetKey={resetKey}
                    onBusyChange={setBusy}
                    onConnect={(invite) => submitAddLink({ invite })}
                />

                <ConnectedMachinesSection
                    isLocalEnvironment={isLocalEnvironment}
                    machineLabel={machineLabel}
                    links={links}
                    linksLoaded={linksLoaded}
                    loading={loading}
                    busy={busy}
                    projectsByEnv={projectsByEnv}
                    feedback={linksFeedback}
                    listingError={linksListingError}
                    onInspectProjects={(link) => void handleInspectProjects(link)}
                    onRemoveLink={(link, trigger) => void handleRemoveLink(link, trigger)}
                />

                <AccessSection
                    isLocalEnvironment={isLocalEnvironment}
                    machineLabel={machineLabel}
                    sharing={sharing}
                    sharingStatus={sharingStatus}
                    activeTokens={activeTokens}
                    tokensLoaded={tokensLoaded}
                    tokensStatus={tokensStatus}
                    busy={busy}
                    feedback={accessFeedback}
                    listingError={accessListingError}
                    onRevoke={(token, trigger) => void handleRevoke(token, trigger)}
                />

                <AdvancedMachinesSection
                    isLocalEnvironment={isLocalEnvironment}
                    descriptor={descriptor}
                    sharing={sharing}
                    links={links}
                    tokens={tokens}
                    tokensLoaded={tokensLoaded}
                    pairingCode={pairingCode}
                    busy={busy}
                    resetKey={resetKey}
                    idFeedback={idFeedback}
                    codeFeedback={codeFeedback}
                    manualLinkFeedback={manualLinkFeedback}
                    onIdCopyError={(message) => setIdFeedback({ error: message })}
                    onIdCopySuccess={() => setIdFeedback(EMPTY_FEEDBACK)}
                    onCreateCode={(event) => void handleCreateCode(event)}
                    onGetCodeToCopy={handleGetCodeToCopy}
                    onCodeCopyError={(message) => setCodeFeedback({ error: message })}
                    onCodeCopySuccess={() => setCodeFeedback((prev) => (prev.error ? { ...prev, error: null } : prev))}
                    onAddManualLink={(event) => void handleAddManualLink(event)}
                />
            </CardContent>
        </Card>
    )
}

function ConnectedMachinesSection({
    isLocalEnvironment,
    machineLabel,
    links,
    linksLoaded,
    loading,
    busy,
    projectsByEnv,
    feedback,
    listingError,
    onInspectProjects,
    onRemoveLink,
}: {
    isLocalEnvironment: boolean
    machineLabel: string
    links: EnvironmentLink[]
    linksLoaded: boolean
    loading: boolean
    busy: boolean
    projectsByEnv: Record<string, ProjectLookup>
    feedback: FeedbackState
    listingError: string | null
    onInspectProjects: (link: EnvironmentLink) => void
    onRemoveLink: (link: EnvironmentLink, trigger: HTMLElement) => void
}) {
    return (
        <section className="space-y-2 border-t border-border pt-4">
            <SectionHeading as="h3" count={linksLoaded ? links.length : null} className="relative pl-6 text-balance">
                <ArrowUpRight className="absolute left-0 top-0.5 size-4 text-muted-foreground" aria-hidden="true" />
                {isLocalEnvironment ? 'Machines I can use' : `Machines ${machineLabel} can use`}
            </SectionHeading>
            <SectionFeedback feedback={feedback} listingError={listingError} />
            {!linksLoaded && (loading || links.length > 0 || !listingError) ? (
                <p className="text-xs text-muted-foreground">
                    {loading ? 'Loading connected machines…' : links.length > 0 ? 'Showing the last known connections.' : 'Connections unavailable.'}
                </p>
            ) : null}
            {linksLoaded && links.length === 0 ? (
                <p className="text-xs text-muted-foreground">No machines connected yet.</p>
            ) : null}
            <ul className="space-y-2">
                {links.map((link) => {
                    const name = link.label || link.environment_id
                    const lookup = projectsByEnv[link.environment_id]
                    return (
                        <li key={link.environment_id}>
                            <Well className="space-y-2 p-3">
                                <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
                                    <div className="min-w-0">
                                        <div className="text-balance font-medium text-foreground">{name}</div>
                                        <div className="text-xs text-muted-foreground">
                                            {lookup?.projects
                                                ? 'Projects loaded'
                                                : lookup?.error
                                                    ? 'Projects unavailable'
                                                    : `Added ${formatLocalDateTime(link.created_at)}`}
                                        </div>
                                    </div>
                                    <div className="flex shrink-0 flex-wrap items-center gap-1.5 max-[360px]:[&_button]:px-2">
                                        {isLocalEnvironment ? (
                                            <Button
                                                size="sm"
                                                variant="outline"
                                                aria-label={`Switch to ${name}`}
                                                disabled={busy}
                                                onClick={() => void selectEnvironment(link.environment_id, {
                                                    link,
                                                    // The switch already passed this workspace's guards.
                                                    onActivated: () => useStore.setState({ viewMode: 'overview' }),
                                                })}
                                            >
                                                Switch
                                            </Button>
                                        ) : null}
                                        <Button
                                            size="sm"
                                            variant="outline"
                                            aria-label={`Projects on ${name}`}
                                            aria-expanded={Boolean(lookup?.projects)}
                                            disabled={lookup?.loading || busy}
                                            onClick={() => onInspectProjects(link)}
                                        >
                                            {lookup?.projects ? 'Hide projects' : lookup?.loading ? 'Loading…' : 'Projects'}
                                        </Button>
                                        <Button
                                            size="sm"
                                            variant="ghost"
                                            className="px-2 text-destructive hover:bg-destructive/10"
                                            aria-label={`Remove ${name}`}
                                            disabled={busy}
                                            onClick={(event) => onRemoveLink(link, event.currentTarget)}
                                        >
                                            Remove
                                        </Button>
                                    </div>
                                </div>
                                {lookup?.error ? <InlineError dense>{lookup.error}</InlineError> : null}
                                {lookup?.projects ? (
                                    lookup.projects.length === 0 ? (
                                        <p className="text-xs text-muted-foreground">No registered projects on this machine.</p>
                                    ) : (
                                        <ul className="space-y-1 border-t border-border pt-2 font-mono text-xs text-muted-foreground">
                                            {lookup.projects.map((path) => (
                                                <li key={path} className="break-all">{path}</li>
                                            ))}
                                        </ul>
                                    )
                                ) : null}
                            </Well>
                        </li>
                    )
                })}
            </ul>
        </section>
    )
}

function AccessSection({
    isLocalEnvironment,
    machineLabel,
    sharing,
    sharingStatus,
    activeTokens,
    tokensLoaded,
    tokensStatus,
    busy,
    feedback,
    listingError,
    onRevoke,
}: {
    isLocalEnvironment: boolean
    machineLabel: string
    sharing: LanSharingStatus | null
    sharingStatus: ResourceStatus
    activeTokens: PeerTokenRow[]
    tokensLoaded: boolean
    tokensStatus: ResourceStatus
    busy: boolean
    feedback: FeedbackState
    listingError: string | null
    onRevoke: (token: PeerToken, trigger: HTMLElement) => void
}) {
    const showSharingInactiveNotice = isLocalEnvironment && activeTokens.length > 0 && (
        (sharingStatus === 'ready' && sharing !== null && !sharing.active)
        || sharingStatus === 'failed'
    )

    return (
        <section className="space-y-2 border-t border-border pt-4">
            <SectionHeading as="h3" count={tokensLoaded ? activeTokens.length : null} className="relative pl-6 text-balance">
                <ArrowDownLeft className="absolute left-0 top-0.5 size-4 text-muted-foreground" aria-hidden="true" />
                Machines with access to {machineLabel}
            </SectionHeading>
            {tokensLoaded && activeTokens.length > 1 ? (
                <p className="text-xs text-muted-foreground">
                    {activeTokens.length} saved permissions. Each pairing grants a separate permission.
                </p>
            ) : null}
            {showSharingInactiveNotice ? (
                <p className="text-xs text-muted-foreground">
                    {sharingStatus === 'ready'
                        ? 'Network sharing is inactive. These machines can reconnect through sharing when it starts again.'
                        : 'These machines have permission to connect, but Spark could not check whether sharing is active.'}
                </p>
            ) : null}
            <SectionFeedback feedback={feedback} listingError={listingError} />
            {!tokensLoaded ? (
                tokensStatus === 'loading' || tokensStatus === 'idle' ? (
                    <p className="text-xs text-muted-foreground">Checking access…</p>
                ) : activeTokens.length > 0 ? (
                    <p className="text-xs text-muted-foreground">Showing the last known access list.</p>
                ) : null
            ) : null}
            {tokensLoaded && activeTokens.length === 0 ? (
                <p className="text-xs text-muted-foreground">No machines have been granted access.</p>
            ) : null}
            <ul className="space-y-2">
                {activeTokens.map((token) => {
                    const name = token.label || 'Unnamed machine'
                    return (
                        <li key={token.token_id}>
                            <Well className="flex flex-wrap items-center justify-between gap-2 p-3">
                                <div className="min-w-0">
                                    <div className="text-balance font-medium text-foreground">{name}</div>
                                    <div className="text-xs text-muted-foreground">
                                        Granted {formatLocalDateTime(token.created_at)}
                                    </div>
                                </div>
                                {token.is_current ? (
                                    <span className="max-w-[45%] text-right text-xs font-medium text-info">
                                        Current connection
                                    </span>
                                ) : (
                                    <Button
                                        size="sm"
                                        variant="ghost"
                                        className="text-destructive hover:bg-destructive/10"
                                        aria-label={`Revoke ${name}`}
                                        disabled={busy}
                                        onClick={(event) => onRevoke(token, event.currentTarget)}
                                    >
                                        Revoke
                                    </Button>
                                )}
                            </Well>
                        </li>
                    )
                })}
            </ul>
        </section>
    )
}

function AdvancedMachinesSection({
    isLocalEnvironment,
    descriptor,
    sharing,
    links,
    tokens,
    tokensLoaded,
    pairingCode,
    busy,
    resetKey,
    idFeedback,
    codeFeedback,
    manualLinkFeedback,
    onIdCopyError,
    onIdCopySuccess,
    onCreateCode,
    onGetCodeToCopy,
    onCodeCopyError,
    onCodeCopySuccess,
    onAddManualLink,
}: {
    isLocalEnvironment: boolean
    descriptor: EnvironmentDescriptor | null
    sharing: LanSharingStatus | null
    links: EnvironmentLink[]
    tokens: PeerTokenRow[]
    tokensLoaded: boolean
    pairingCode: PairingCodeReceipt | null
    busy: boolean
    resetKey: number
    idFeedback: FeedbackState
    codeFeedback: FeedbackState
    manualLinkFeedback: FeedbackState
    onIdCopyError: (message: string) => void
    onIdCopySuccess: () => void
    onCreateCode: (event: FormEvent<HTMLFormElement>) => void
    onGetCodeToCopy: () => string | null
    onCodeCopyError: (message: string) => void
    onCodeCopySuccess: () => void
    onAddManualLink: (event: FormEvent<HTMLFormElement>) => void
}) {
    return (
        <details className="rounded-xl bg-muted/60 px-3 py-1">
            <DisclosureSummary>Advanced pairing &amp; machine IDs</DisclosureSummary>
            <div className="mb-3 mt-2 space-y-5">
                {isLocalEnvironment && sharing?.error && !sharing.active ? (
                    <div className="space-y-1 text-xs text-muted-foreground">
                        <h4 className="font-medium uppercase tracking-wide">Last sharing error</h4>
                        <p>{friendlyMachineError(new Error(sharing.error), 'sharing-status')}</p>
                    </div>
                ) : null}

                {descriptor ? (
                    <div className="space-y-2">
                        <h4 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">Environment ID</h4>
                        <Well className="flex flex-wrap items-center justify-between gap-2 bg-background px-3 py-2">
                            <div className="min-w-0 space-y-0.5">
                                <div className="break-all font-mono text-xs text-foreground">{descriptor.environment_id}</div>
                                <div className="text-xs text-muted-foreground">
                                    protocol v{descriptor.protocol_version}
                                    {descriptor.ui_api_version > 0 ? ` · UI API v${descriptor.ui_api_version}` : ''}
                                </div>
                            </div>
                            <CopyButton
                                label="Copy ID"
                                subject="environment ID"
                                value={descriptor.environment_id}
                                onError={onIdCopyError}
                                onCopied={onIdCopySuccess}
                                resetKey={resetKey}
                            />
                        </Well>
                        <SectionFeedback feedback={idFeedback} />
                    </div>
                ) : null}

                {links.length > 0 ? (
                    <div className="space-y-1 text-xs text-muted-foreground">
                        <h4 className="font-medium uppercase tracking-wide">Connected machine addresses</h4>
                        {links.map((link) => (
                            <p key={link.environment_id}>
                                {link.label || link.environment_id} · <span className="break-all">{link.origin}</span>
                            </p>
                        ))}
                    </div>
                ) : null}

                {isLocalEnvironment ? (
                    <div className="space-y-2">
                        <h4 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">Manual pairing code</h4>
                        <form className="flex flex-wrap items-end gap-2" aria-label="Create pairing code" onSubmit={onCreateCode}>
                            <Field className="min-w-[12rem] flex-1">
                                <FieldLabel htmlFor="pair-code-label">Token label (optional)</FieldLabel>
                                <Input className="bg-background" id="pair-code-label" name="code_label" placeholder="Build server" autoComplete="off" />
                            </Field>
                            <Button type="submit" size="sm" variant="outline" disabled={busy}>Create pairing code</Button>
                        </form>
                        {pairingCode?.code ? (
                            <Well ref={revealElement} className="space-y-1.5 bg-background px-3 py-2">
                                <div className="flex flex-wrap items-center justify-between gap-2">
                                    <span className="text-xs font-medium text-foreground">Single-use pairing code (shown once)</span>
                                    <CopyButton
                                        label="Copy code"
                                        subject="pairing code"
                                        getValue={onGetCodeToCopy}
                                        onError={onCodeCopyError}
                                        onCopied={onCodeCopySuccess}
                                        resetKey={resetKey}
                                    />
                                </div>
                                <div className="break-all font-mono text-xs text-foreground" data-testid="pairing-code-value">
                                    {pairingCode.code}
                                </div>
                                <div className="text-xs text-muted-foreground">
                                    Expires at {formatLocalDateTime(pairingCode.expires_at)}
                                </div>
                            </Well>
                        ) : pairingCode ? (
                            <p className="text-xs text-muted-foreground">
                                The pairing code expired at {formatLocalDateTime(pairingCode.expires_at)}. Create a new one to pair.
                            </p>
                        ) : null}
                        <SectionFeedback feedback={codeFeedback} />
                    </div>
                ) : null}

                <div className="space-y-2">
                    <h4 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">Manual link</h4>
                    <form className="space-y-3" aria-label="Link another environment" onSubmit={onAddManualLink}>
                        <Field>
                            <FieldLabel htmlFor="link-origin">Remote origin</FieldLabel>
                            <Input className="bg-background" id="link-origin" name="link_origin" placeholder="https://build.example:8000" autoComplete="off" />
                        </Field>
                        <Field>
                            <FieldLabel htmlFor="link-expected-id">Remote environment ID</FieldLabel>
                            <Input className="bg-background" id="link-expected-id" name="link_expected_id" autoComplete="off" />
                        </Field>
                        <Field>
                            <FieldLabel htmlFor="link-code">Pairing code</FieldLabel>
                            <Input className="bg-background" id="link-code" type="password" name="link_code" readOnly={busy} autoComplete="off" />
                        </Field>
                        <Field>
                            <FieldLabel htmlFor="link-cert-sha256">Certificate SHA-256 (optional)</FieldLabel>
                            <Input className="bg-background" id="link-cert-sha256" name="link_cert_sha256" placeholder="Optional TLS fingerprint" autoComplete="off" />
                        </Field>
                        <Field>
                            <FieldLabel htmlFor="link-label">Link label (optional)</FieldLabel>
                            <Input className="bg-background" id="link-label" name="link_label" autoComplete="off" />
                        </Field>
                        <Button type="submit" size="sm" disabled={busy}>Add link</Button>
                    </form>
                    <SectionFeedback feedback={manualLinkFeedback} />
                </div>

                <div className="space-y-2">
                    <h4 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">Peer token IDs &amp; revoked tokens</h4>
                    {tokens.length === 0 ? (
                        tokensLoaded ? <p className="text-xs text-muted-foreground">No peer tokens issued yet.</p> : null
                    ) : (
                        <ul className="space-y-2">
                            {tokens.map((token) => {
                                const isRevoked = Boolean(token.revoked_at || token.revoked)
                                return (
                                    <li key={token.token_id}>
                                        <Well className="flex flex-wrap items-center justify-between gap-2 bg-background px-3 py-2">
                                            <div className="min-w-0 space-y-0.5">
                                                <div className="break-all font-mono text-xs text-foreground">
                                                    {token.token_id}{token.label ? ` · ${token.label}` : ''}
                                                </div>
                                                <div className="break-all text-xs text-muted-foreground">
                                                    Created {formatLocalDateTime(token.created_at)}
                                                    {token.revoked_at ? ` · revoked ${formatLocalDateTime(token.revoked_at)}` : ''}
                                                </div>
                                            </div>
                                            <span className="text-xs text-muted-foreground">{isRevoked ? 'Revoked' : 'Active'}</span>
                                        </Well>
                                    </li>
                                )
                            })}
                        </ul>
                    )}
                </div>
            </div>
        </details>
    )
}
