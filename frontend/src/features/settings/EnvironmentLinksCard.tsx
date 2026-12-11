import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react'
import { flushSync } from 'react-dom'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { useDialogController } from '@/components/app/dialog-controller'
import { InlineError } from '@/components/app/inline-error'
import { Well } from '@/components/app/well'
import {
    getActiveEnvironmentId,
    notifyEnvironmentLinksChanged,
    selectEnvironment,
    useActiveEnvironment,
} from '@/lib/activeEnvironment'
import { useStore } from '@/store'
import {
    addEnvironmentLink,
    createLanInvite,
    createPairingCode,
    fetchEnvironmentDescriptor,
    fetchEnvironmentLinks,
    fetchLanSharing,
    fetchLinkProjects,
    fetchPeerTokens,
    parseInvitePreview,
    removeEnvironmentLink,
    revokePeerToken,
    updateLanSharing,
    type AddEnvironmentLinkInput,
    type EnvironmentDescriptor,
    type EnvironmentLink,
    type LanInviteReceipt,
    type LanSharingStatus,
    type PairingCodeReceipt,
    type PeerToken,
} from '@/lib/api/environmentsApi'

type ProjectLookup = { loading?: boolean; projects?: string[]; error?: string }

/** `revoked` marks a revoke the server confirmed before a listing supplied its time. */
type TokenRow = PeerToken & { revoked?: boolean }

const formField = (data: FormData, name: string) => String(data.get(name) ?? '').trim()

const errorText = (err: unknown, fallback: string) => (err instanceof Error ? err.message : fallback)

/** Relinking an environment ID rewrites its row, but can keep its origin and, within a second, its created_at. */
const sameLink = (a: EnvironmentLink, b: EnvironmentLink) =>
    a.environment_id === b.environment_id
    && a.origin === b.origin
    && a.label === b.label
    && a.cert_sha256 === b.cert_sha256
    && a.created_at === b.created_at

const firstEnabledIn = (scope: Element | null) => scope?.querySelector<HTMLElement>('button:enabled, input:enabled') ?? null

/**
 * A mutation the server confirmed: a revoked token, a created link, or the removed link as the user confirmed it. A created
 * link carries the ticket taken as its add was sent, and the link versions the sending card listed before then.
 */
type Mutation =
    | { revoked: PeerToken }
    | { linked: EnvironmentLink; sent: number; before: EnvironmentLink[] }
    | { unlinked: EnvironmentLink }

// Leaving Settings unmounts the card and switching environments remounts it, so a request can settle after its card
// is gone. It then reaches only the cards for its originating environment, or waits until that environment remounts.
type LiveCard = { environmentId: string | null; settle: (mutation: Mutation) => void; showError: (message: string) => void }
const liveCards = new Set<LiveCard>()
const undeliveredErrors = new Map<string | null, string>()
// Link listings (a refresh's or a removal check's) and link adds take ascending tickets, shared by every card, as their
// requests are sent, and a confirmed link change takes one as it shows. Start order stands in for read order only where
// no listed row shows which listing read later.
let lastTicket = 0
// Link removals the server confirmed, with the environment they were made on and the last ticket taken then. Unlike what
// a card lists, they outlive the card, so a card opened afterwards still knows the link version is gone.
// ponytail: grows by one per confirmed removal while the page is open.
const confirmedRemovals: { environmentId: string | null; link: EnvironmentLink; at: number }[] = []

const msLeft = (expiresAt: string) => Date.parse(expiresAt) - Date.now()

/** Drops the secret once the receipt expires; the expiry stays for the notice. An unreadable expiry counts as expired. */
const expirePairingReceipt = (receipt: PairingCodeReceipt | null) =>
    receipt?.code && !(msLeft(receipt.expires_at) > 0) ? { ...receipt, code: '' } : receipt

const expireInviteReceipt = (receipt: LanInviteReceipt | null) =>
    receipt?.invite && !(msLeft(receipt.expires_at) > 0) ? { ...receipt, invite: '' } : receipt

/** Re-arms if the wall clock moves back so a receipt never stays live past its expiry. */
function armExpiryTimer(expiresAt: string, onExpire: () => void) {
    let timer = 0
    const check = () => {
        const left = msLeft(expiresAt)
        // setTimeout fires at once for delays past 2^31-1 ms.
        if (left > 0) timer = window.setTimeout(check, Math.min(left, 2 ** 31 - 1))
        else onExpire()
    }
    check()
    return () => window.clearTimeout(timer)
}

export function EnvironmentLinksCard({ active = true }: { active?: boolean }) {
    const { activeEnvironmentId } = useActiveEnvironment()
    const isLocalEnvironment = activeEnvironmentId === null
    const [descriptor, setDescriptor] = useState<EnvironmentDescriptor | null>(null)
    const [sharing, setSharing] = useState<LanSharingStatus | null>(null)
    const [sharingLoaded, setSharingLoaded] = useState(false)
    const [inviteReceipt, setInviteReceipt] = useState<LanInviteReceipt | null>(null)
    const [tokens, setTokens] = useState<TokenRow[]>([])
    const [links, setLinks] = useState<EnvironmentLink[]>([])
    const [tokensLoaded, setTokensLoaded] = useState(false)
    const [linksLoaded, setLinksLoaded] = useState(false)
    const [loading, setLoading] = useState(false)
    const [error, setError] = useState<string | null>(null)
    // A links listing failure, kept apart with its listing's ticket so a newer listing that succeeds clears only it.
    const [linksError, setLinksError] = useState<{ ticket: number; message: string } | null>(null)
    const [status, setStatus] = useState('')
    const [pairingCode, setPairingCode] = useState<PairingCodeReceipt | null>(null)
    const [busy, setBusy] = useState(false)
    const [projectsByEnv, setProjectsByEnv] = useState<Record<string, ProjectLookup>>({})
    const refreshSeqRef = useRef(0)
    // The links shown, also kept here so a removal check can tell whether they still have the link it found replaced.
    const linksRef = useRef<EnvironmentLink[]>([])
    // The ticket of the links shown. Links show only from a ticket above it, so a listing that started earlier and lands
    // later drops only its links result, while a newer listing that fails leaves the shown links in place.
    const linksShownRef = useRef(0)
    // Every link version this card has listed, with the last ticket taken when it first did. Only a listing that lands
    // after an add was sent can have its link, so one that has it then shows the add came first; a version listed before
    // the add was sent is older than the add, even one with the same public fields, as a relink within its second has.
    // ponytail: grows with the distinct link versions listed while the card is mounted, a handful in practice.
    const listedLinksRef = useRef<{ link: EnvironmentLink; first: number }[]>([])
    // Link versions a removal check found replaced or gone, with the last ticket taken when it did: a listing sent by then
    // that still has one read before that check, whenever it started. ponytail: grows by one per removal that finds its
    // link changed.
    const supersededLinksRef = useRef<{ link: EnvironmentLink; until: number }[]>([])
    // Counts errors shown by actions, so a refresh leaves visible any error reported after it started.
    const errorCountRef = useRef(0)
    // The Projects lookup, cached or in flight, per environment; removing or replacing its link drops it so its answer is ignored.
    const lookupsRef = useRef(new Map<string, EnvironmentLink>())
    const liveCardRef = useRef<LiveCard | null>(null)
    const sharingSwitchRef = useRef<HTMLButtonElement | null>(null)
    const { confirm } = useDialogController()

    const showError = useCallback((message: string, keepShown = false) => {
        errorCountRef.current += 1
        setStatus('')
        setError((prev) => [keepShown ? prev : null, message].filter(Boolean).join(' '))
        if (!keepShown) setLinksError(null)
    }, [])

    const showLinks = useCallback((next: EnvironmentLink[]) => {
        linksRef.current = next
        setLinks(next)
    }, [])

    const forgetProjects = useCallback((environmentId: string) => {
        lookupsRef.current.delete(environmentId)
        setProjectsByEnv((prev) => {
            const next = { ...prev }
            delete next[environmentId]
            return next
        })
    }, [])

    // Shows `next`, if any, in place of the link `old` as it was, dropping a Projects result looked up for that version.
    const replaceLink = useCallback((old: EnvironmentLink, next?: EnvironmentLink) => {
        const lookup = lookupsRef.current.get(old.environment_id)
        if (lookup && sameLink(lookup, old)) forgetProjects(old.environment_id)
        showLinks([...linksRef.current.filter((row) => !sameLink(row, old)), ...(next ? [next] : [])])
    }, [forgetProjects, showLinks])

    // Shows a link listing, unless it read before a removal check that found one of its links replaced, and drops Projects
    // results for links it no longer has as they were when looked up.
    const showListedLinks = useCallback((ticket: number, listed: EnvironmentLink[]) => {
        if (supersededLinksRef.current.some((old) => ticket <= old.until && listed.some((row) => sameLink(row, old.link)))) return
        linksShownRef.current = ticket
        setLinksError((prev) => (prev && prev.ticket < ticket ? null : prev))
        for (const row of listed) {
            if (!listedLinksRef.current.some((seen) => sameLink(seen.link, row))) listedLinksRef.current.push({ link: row, first: lastTicket })
        }
        for (const [environmentId, lookup] of lookupsRef.current) {
            if (!listed.some((row) => sameLink(row, lookup))) forgetProjects(environmentId)
        }
        showLinks(listed)
        setLinksLoaded(true)
    }, [forgetProjects, showLinks])

    const refresh = useCallback(async () => {
        const seq = ++refreshSeqRef.current
        const linksTicket = ++lastTicket
        const errorCount = errorCountRef.current
        setPairingCode(expirePairingReceipt)
        setInviteReceipt(expireInviteReceipt)
        setLoading(true)
        const [descriptorResult, tokensResult, linksResult, sharingResult] = await Promise.allSettled([
            fetchEnvironmentDescriptor(),
            fetchPeerTokens(),
            fetchEnvironmentLinks(),
            isLocalEnvironment ? fetchLanSharing(null) : Promise.resolve(null),
        ])
        if (seq !== refreshSeqRef.current) return
        const errors: string[] = []
        if (descriptorResult.status === 'fulfilled') setDescriptor(descriptorResult.value)
        else errors.push(`Could not load this environment: ${errorText(descriptorResult.reason, 'unknown error.')}`)
        if (tokensResult.status === 'fulfilled') setTokens(tokensResult.value)
        else errors.push(`Could not load peer tokens: ${errorText(tokensResult.reason, 'unknown error.')}`)
        setTokensLoaded(tokensResult.status === 'fulfilled')
        if (isLocalEnvironment) {
            if (sharingResult.status === 'fulfilled') {
                setSharing(sharingResult.value)
                setSharingLoaded(true)
                if (!sharingResult.value?.active) setInviteReceipt(null)
            } else {
                errors.push(`Could not load network sharing status: ${errorText(sharingResult.reason, 'unknown error.')}`)
                setSharingLoaded(false)
            }
        }
        if (linksTicket > linksShownRef.current) {
            if (linksResult.status === 'fulfilled') {
                showListedLinks(linksTicket, linksResult.value)
            } else {
                setStatus('')
                setLinksError({ ticket: linksTicket, message: `Could not load linked environments: ${errorText(linksResult.reason, 'unknown error.')}` })
                setLinksLoaded(false)
            }
        }
        // An error an action reported after this refresh started stays, beside any listing errors.
        const newerError = errorCountRef.current !== errorCount
        if (errors.length > 0) {
            setStatus('')
            setError((prev) => [newerError ? prev : null, ...errors].filter(Boolean).join(' '))
        } else if (!newerError) {
            setError(null)
        }
        setLoading(false)
    }, [isLocalEnvironment, showListedLinks])

    // Shows a confirmed mutation at once, even if the follow-up listing fails, and retires listings started before it.
    // A card that has not listed the revoked token yet adds it; a removal keeps a replacement listed for the same ID.
    const applyMutation = useCallback((mutation: Mutation) => {
        refreshSeqRef.current += 1
        if ('revoked' in mutation) {
            const id = mutation.revoked.token_id
            setTokens((prev) => prev.some((row) => row.token_id === id)
                ? prev.map((row) => row.token_id === id ? { ...row, revoked: true } : row)
                : [...prev, { ...mutation.revoked, revoked: true }])
            return
        }
        if ('linked' in mutation) {
            // A new pairing replaces the credential, so no Projects result for that environment holds.
            const { linked: created, sent, before } = mutation
            forgetProjects(created.environment_id)
            // A version listed before the add was sent, here or by the card that sent it, is older than the add.
            const older = (row: EnvironmentLink) => before.some((seen) => sameLink(seen, row))
                || listedLinksRef.current.some((seen) => seen.first < sent && sameLink(seen.link, row))
            // What a card shows after first listing the created link once the add was sent is newer: the add came before
            // that listing. So is the absence of a link version whose removal was confirmed since: the add saved before that
            // deletion. Where no listing shows which came first, the row the card shows for that ID is newer if the server
            // stamped it later, since links carry no other save order (created_at is fixed-width UTC, so it compares as
            // text). Otherwise the add replaces that row; within one second, the add confirmed last counts as saved last.
            // ponytail: a server clock set back, or two saves of one ID in the same second whose responses arrive in the
            // opposite order, shows the earlier save until a listing succeeds, as does a card that first lists an earlier
            // pairing with the same public fields while the add is pending; telling them apart needs a write order from
            // the server.
            const since = listedLinksRef.current.some((seen) => seen.first >= sent && sameLink(seen.link, created))
                || confirmedRemovals.some((removal) => removal.environmentId === activeEnvironmentId && removal.at >= sent
                    && sameLink(removal.link, created))
            if (since && !older(created)) return
            const shown = linksRef.current.find((row) => row.environment_id === created.environment_id)
            if (shown && !older(shown) && shown.created_at > created.created_at) return
            linksShownRef.current = ++lastTicket
            showLinks([...linksRef.current.filter((row) => row.environment_id !== created.environment_id), created])
        } else {
            linksShownRef.current = ++lastTicket
            replaceLink(mutation.unlinked)
            // Only a listing can say no links remain.
            setLinksLoaded(false)
        }
    }, [activeEnvironmentId, forgetProjects, replaceLink, showLinks])

    useEffect(() => {
        if (!active) return
        void refresh()
    }, [active, refresh])

    useEffect(() => {
        // A hidden card refreshes once shown instead.
        const card = {
            environmentId: activeEnvironmentId,
            settle: (mutation: Mutation) => {
                applyMutation(mutation)
                if (active) void refresh()
            },
            showError,
        }
        liveCards.add(card)
        liveCardRef.current = card
        const pendingError = undeliveredErrors.get(activeEnvironmentId)
        if (pendingError) {
            undeliveredErrors.delete(activeEnvironmentId)
            showError(pendingError)
        }
        return () => {
            liveCards.delete(card)
            liveCardRef.current = null
        }
    }, [active, activeEnvironmentId, applyMutation, refresh, showError])

    // Expire receipts on time while mounted; refresh() re-checks them whenever the card becomes active.
    useEffect(() => {
        if (!pairingCode?.code) return
        return armExpiryTimer(pairingCode.expires_at, () => setPairingCode(expirePairingReceipt))
    }, [pairingCode])

    useEffect(() => {
        if (!inviteReceipt?.invite) return
        return armExpiryTimer(inviteReceipt.expires_at, () => setInviteReceipt(expireInviteReceipt))
    }, [inviteReceipt])

    const copyText = async (label: string, value: string) => {
        if (!navigator.clipboard?.writeText) {
            showError(`Clipboard is unavailable; could not copy ${label}.`)
            return
        }
        try {
            await navigator.clipboard.writeText(value)
            setStatus(`Copied ${label}.`)
            setError(null)
            setLinksError(null)
        } catch {
            showError(`Could not copy ${label}.`)
        }
    }

    const copyPairingCode = (receipt: PairingCodeReceipt) => {
        const current = expirePairingReceipt(receipt)
        if (current?.code) void copyText('pairing code', current.code)
        else setPairingCode(current)
    }

    const copyLanInvite = (receipt: LanInviteReceipt) => {
        const current = expireInviteReceipt(receipt)
        if (current?.invite) void copyText('invite', current.invite)
        else setInviteReceipt(current)
    }

    // Shows an action's failure here, beside any error shown while it ran (each action clears earlier ones as it starts,
    // so a refresh that finished meanwhile keeps its errors), or, once this card is gone, only in a mounted card for the
    // same environment, else queued for when that environment mounts again.
    const reportError = (message: string, targetEnv: string | null = activeEnvironmentId) => {
        if (liveCardRef.current && targetEnv === activeEnvironmentId) return showError(message, true)
        const shown = Array.from(liveCards).find((card) => card.environmentId === targetEnv)
        if (shown) shown.showError(message)
        else {
            const existing = undeliveredErrors.get(targetEnv)
            undeliveredErrors.set(targetEnv, [existing, message].filter(Boolean).join(' '))
        }
    }

    // Confirms, then runs an action with the card busy. The shared dialog has no trigger of its own to refocus, so focus
    // returns to the control that opened it once the dialog closes or the action settles, or, if that control is gone, to
    // the first enabled control in its section, else in the card. Focus the user has moved elsewhere meanwhile stays put.
    const confirmThenRun = async (
        trigger: HTMLElement | null,
        options: Parameters<typeof confirm>[0],
        failure: string,
        action: () => Promise<void>,
    ) => {
        const section = trigger?.closest('section') ?? null
        const card = trigger?.closest('[data-slot="card"]') ?? null
        if (!(await confirm(options))) {
            if (trigger) window.setTimeout(() => trigger.focus(), 0)
            return
        }
        setBusy(true)
        setError(null)
        setLinksError(null)
        try {
            await action()
        } catch (err) {
            reportError(errorText(err, failure))
        } finally {
            flushSync(() => setBusy(false))
            if (!document.activeElement || document.activeElement === document.body) {
                const target = trigger?.isConnected ? trigger : firstEnabledIn(section) ?? firstEnabledIn(card)
                target?.focus()
            }
        }
    }

    const settleMutation = async (message: string, mutation: Mutation) => {
        applyMutation(mutation)
        setStatus(message)
        for (const card of liveCards) {
            if (card !== liveCardRef.current && card.environmentId === activeEnvironmentId) card.settle(mutation)
        }
        // A card that is gone would list whichever environment is active now.
        if (liveCardRef.current) await refresh()
    }

    const handleToggleSharing = async (nextEnabled: boolean) => {
        if (!isLocalEnvironment) return
        if (nextEnabled) {
            await confirmThenRun(sharingSwitchRef.current, {
                title: 'Share this machine on your network?',
                description: 'Paired Spark machines on your local network will be able to open projects and run tasks on this machine. Only machines you invite can connect, and you can turn sharing off at any time.',
                confirmLabel: 'Turn on sharing',
                cancelLabel: 'Cancel',
            }, 'Could not turn on network sharing.', async () => {
                const next = await updateLanSharing({ enabled: true, confirmed: true })
                refreshSeqRef.current += 1
                setLoading(false)
                if (!liveCardRef.current) return
                setSharing(next)
                setSharingLoaded(true)
                setStatus(next.active ? 'Network sharing is on.' : 'Network sharing updated.')
            })
            return
        }
        setBusy(true)
        setError(null)
        setLinksError(null)
        try {
            const next = await updateLanSharing({ enabled: false })
            refreshSeqRef.current += 1
            setLoading(false)
            if (!liveCardRef.current) return
            setSharing(next)
            setSharingLoaded(true)
            setInviteReceipt(null)
            setStatus('Network sharing turned off.')
        } catch (err) {
            reportError(errorText(err, 'Could not turn off network sharing.'))
        } finally {
            setBusy(false)
        }
    }

    const handleCreateInvite = async (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        if (!isLocalEnvironment) return
        const form = event.currentTarget
        const label = formField(new FormData(form), 'invite_label')
        setBusy(true)
        setError(null)
        setLinksError(null)
        try {
            const receipt = await createLanInvite(label)
            if (!liveCardRef.current) return
            setInviteReceipt(expireInviteReceipt(receipt))
            setStatus('Created a single-use invite.')
            form.reset()
        } catch (err) {
            reportError(errorText(err, 'Could not create invite.'))
        } finally {
            setBusy(false)
        }
    }

    const handleCreateCode = async (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        const form = event.currentTarget
        const label = formField(new FormData(form), 'code_label')
        setBusy(true)
        setError(null)
        setLinksError(null)
        try {
            const receipt = await createPairingCode(label)
            setPairingCode(expirePairingReceipt(receipt))
            setStatus('Created a single-use pairing code.')
            form.reset()
        } catch (err) {
            reportError(errorText(err, 'Could not create pairing code.'))
        } finally {
            setBusy(false)
        }
    }

    const handleRevoke = (token: PeerToken, trigger: HTMLElement) => {
        const name = token.label || token.token_id
        return confirmThenRun(trigger, {
            title: 'Revoke access?',
            description: `${name} will no longer be able to connect to this machine.`,
            confirmLabel: 'Revoke access',
            cancelLabel: 'Cancel',
            confirmVariant: 'destructive',
        }, 'Could not revoke access.', async () => {
            await revokePeerToken(token.token_id)
            await settleMutation(`Revoked access for ${name}.`, { revoked: token })
        })
    }

    const submitAddLink = async (input: AddEnvironmentLinkInput, form: HTMLFormElement, statusVerb: 'Linked' | 'Connected to') => {
        const sent = ++lastTicket
        const created = await addEnvironmentLink(input)
        const before = listedLinksRef.current.filter((seen) => seen.first < sent).map((seen) => seen.link)
        form.reset()
        if (isLocalEnvironment) notifyEnvironmentLinksChanged((rows) => [...rows.filter((row) => row.environment_id !== created.environment_id), created])
        await settleMutation(`${statusVerb} ${created.label || created.environment_id}.`, { linked: created, sent, before })
    }

    const handleConnectInvite = async (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        const form = event.currentTarget
        const invite = formField(new FormData(form), 'invite')
        let preview
        try {
            preview = parseInvitePreview(invite)
        } catch (err) {
            showError(errorText(err, 'That invite is not valid.'))
            return
        }
        const trigger = form.querySelector<HTMLElement>('button[type="submit"]') ?? form
        await confirmThenRun(trigger, {
            title: `Connect to ${preview.display_name}?`,
            description: `You will be able to open projects and run tasks on ${preview.display_name} from here. ${preview.display_name} will not get access to this machine.`,
            confirmLabel: 'Connect',
            cancelLabel: 'Cancel',
        }, 'Could not connect to that machine.', async () => {
            await submitAddLink({ invite }, form, 'Connected to')
        })
    }

    const handleAddLink = async (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        const form = event.currentTarget
        const data = new FormData(form)
        const origin = formField(data, 'link_origin')
        const expected_id = formField(data, 'link_expected_id')
        const code = formField(data, 'link_code')
        const cert_sha256 = formField(data, 'link_cert_sha256')
        const label = formField(data, 'link_label')
        if (!origin || !expected_id || !code) {
            showError('Enter the remote origin, expected environment ID, and pairing code.')
            return
        }
        setBusy(true)
        setError(null)
        setLinksError(null)
        try {
            await submitAddLink({ origin, expected_id, code, label, ...(cert_sha256 ? { cert_sha256 } : {}) }, form, 'Linked')
        } catch (err) {
            reportError(errorText(err, 'Could not add environment link.'))
        } finally {
            setBusy(false)
        }
    }

    const handleRemoveLink = (link: EnvironmentLink, trigger: HTMLElement) => {
        const name = link.label || link.environment_id
        return confirmThenRun(trigger, {
            title: `Remove ${name}?`,
            description: `Removing ${name} (${link.origin}) forgets this connection on this machine and pauses any open delegations to it. It does not revoke access on ${name} — revoke it there if you no longer want it paired.`,
            confirmLabel: 'Remove',
            cancelLabel: 'Cancel',
            confirmVariant: 'destructive',
        }, 'Could not remove machine.', async () => {
            // DELETE goes by environment ID alone, and relinking that ID (here or in another tab) replaces its row, so only
            // delete the link the user confirmed if the server still has it as it was.
            // ponytail: a relink landing between this check and the DELETE, or one matching the row's origin, label and
            // second, still loses; closing that needs a conditional DELETE on the server, which this change leaves out of scope.
            const linksTicket = ++lastTicket
            const latest = await fetchEnvironmentLinks()
            // Requests go to whichever environment is active when sent, and the user can switch while the check runs.
            const nowActive = getActiveEnvironmentId()
            if (nowActive !== activeEnvironmentId) {
                const from = descriptor?.display_name || 'the previous environment'
                reportError(
                    `You switched environments before the link to ${name} on ${from} was removed, so nothing was removed.`,
                    nowActive,
                )
                return
            }
            const current = latest.find((row) => row.environment_id === link.environment_id)
            if (!current || !sameLink(current, link)) {
                // Shown unless newer link state already is: links from a later listing or a change confirmed since. Those stay,
                // but if they still have the link this check found replaced, its row becomes what the check found. A refresh
                // still in flight then drops only its links result if it started earlier or still lists that link.
                supersededLinksRef.current.push({ link, until: lastTicket })
                if (linksTicket > linksShownRef.current) showListedLinks(linksTicket, latest)
                else if (linksRef.current.some((row) => sameLink(row, link))) replaceLink(link, current)
                throw new Error(`The link to ${name} changed since you chose to remove it, so nothing was removed. Review the current link before removing it again.`)
            }
            await removeEnvironmentLink(link.environment_id)
            confirmedRemovals.push({ environmentId: activeEnvironmentId, link, at: lastTicket })
            if (isLocalEnvironment) notifyEnvironmentLinksChanged((rows) => rows.filter((row) => !sameLink(row, link)))
            await settleMutation(`Removed ${name}.`, { unlinked: link })
        })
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
            setStatus('')
            setProjectsByEnv((prev) => ({
                ...prev,
                [link.environment_id]: { error: errorText(err, 'Could not list projects.') },
            }))
        }
    }

    const activeTokens = tokens.filter((row) => !row.revoked_at && !row.revoked)
    const sharingSummary = !sharingLoaded && loading
        ? 'Checking network sharing status…'
        : sharing?.active
            ? 'Sharing is active on your local network. Paired Spark machines can connect.'
            : sharing?.enabled
                ? 'Sharing is enabled, but not currently active.'
                : 'Not shared. Only this machine can access Spark.'

    return (
        <Card className="gap-4 py-4">
            <CardHeader className="px-4">
                <div className="flex flex-wrap items-center justify-between gap-2">
                    <h2 className="text-base font-semibold">Machines</h2>
                    <Button size="sm" variant="ghost" disabled={loading || busy} onClick={() => void refresh()}>
                        Refresh
                    </Button>
                </div>
            </CardHeader>
            <CardContent className="space-y-5 px-4 text-sm">
                <p className="text-muted-foreground">
                    Share this machine on your local network or connect to other Spark machines so you can open their projects and run tasks.
                </p>

                <section className="space-y-3">
                    <h3 className="text-sm font-medium text-foreground">This machine</h3>
                    {descriptor ? (
                        <Well className="space-y-3 px-3 py-2.5">
                            <div className="font-medium text-foreground">{descriptor.display_name}</div>
                            {isLocalEnvironment ? (
                                <div className="flex items-center justify-between gap-4 border-t border-border pt-2.5">
                                    <div className="min-w-0 space-y-0.5">
                                        <label htmlFor="lan-sharing-switch" className="text-sm font-medium text-foreground">
                                            Share this machine on my network
                                        </label>
                                        <div className="text-xs text-muted-foreground">{sharingSummary}</div>
                                    </div>
                                    <Switch
                                        ref={sharingSwitchRef}
                                        id="lan-sharing-switch"
                                        aria-label="Share this machine on my network"
                                        checked={Boolean(sharing?.enabled)}
                                        disabled={busy || !sharingLoaded}
                                        onCheckedChange={(checked) => void handleToggleSharing(checked)}
                                    />
                                </div>
                            ) : (
                                <p className="text-xs text-muted-foreground">
                                    Sharing and invites are managed directly on that machine.
                                </p>
                            )}
                            {isLocalEnvironment && sharing?.error ? <InlineError dense>{sharing.error}</InlineError> : null}
                        </Well>
                    ) : loading ? (
                        <p role="status" className="text-muted-foreground">Loading machine…</p>
                    ) : isLocalEnvironment && sharingLoaded ? (
                        <Well className="space-y-3 px-3 py-2.5">
                            <div className="flex items-center justify-between gap-4">
                                <div className="min-w-0 space-y-0.5">
                                    <label htmlFor="lan-sharing-switch" className="text-sm font-medium text-foreground">
                                        Share this machine on my network
                                    </label>
                                    <div className="text-xs text-muted-foreground">{sharingSummary}</div>
                                </div>
                                <Switch
                                    ref={sharingSwitchRef}
                                    id="lan-sharing-switch"
                                    aria-label="Share this machine on my network"
                                    checked={Boolean(sharing?.enabled)}
                                    disabled={busy}
                                    onCheckedChange={(checked) => void handleToggleSharing(checked)}
                                />
                            </div>
                            {sharing?.error ? <InlineError dense>{sharing.error}</InlineError> : null}
                        </Well>
                    ) : !isLocalEnvironment ? (
                        <p className="text-xs text-muted-foreground">
                            Sharing and invites are managed directly on that machine.
                        </p>
                    ) : null}

                    {isLocalEnvironment && sharing?.active ? (
                        <div className="space-y-2">
                            <form className="flex flex-wrap items-end gap-2" aria-label="Create invite" onSubmit={(event) => void handleCreateInvite(event)}>
                                <Field className="min-w-[12rem] flex-1">
                                    <FieldLabel htmlFor="lan-invite-label">Machine name (optional)</FieldLabel>
                                    <Input id="lan-invite-label" name="invite_label" placeholder="Laptop" autoComplete="off" />
                                </Field>
                                <Button type="submit" size="sm" variant="outline" disabled={busy}>Create invite</Button>
                            </form>
                            {inviteReceipt?.invite ? (
                                <Well className="space-y-1.5 px-3 py-2">
                                    <div className="flex flex-wrap items-center justify-between gap-2">
                                        <span className="text-xs font-medium text-foreground">Single-use invite (shown once)</span>
                                        <Button size="sm" variant="outline" onClick={() => copyLanInvite(inviteReceipt)}>Copy invite</Button>
                                    </div>
                                    <div className="break-all font-mono text-xs text-foreground" data-testid="lan-invite-value">{inviteReceipt.invite}</div>
                                    <div className="text-xs text-muted-foreground">Expires at {inviteReceipt.expires_at}</div>
                                </Well>
                            ) : inviteReceipt ? (
                                <p className="text-xs text-muted-foreground">The invite expired at {inviteReceipt.expires_at}. Create a new one to connect a machine.</p>
                            ) : null}
                        </div>
                    ) : null}
                </section>

                <section className="space-y-2">
                    <h3 className="text-sm font-medium text-foreground">Machines with access to this machine</h3>
                    {activeTokens.length === 0 ? (
                        tokensLoaded ? <p className="text-xs text-muted-foreground">No other machines have access to this machine.</p> : null
                    ) : (
                        <ul className="space-y-2">
                            {activeTokens.map((token) => {
                                const name = token.label || token.token_id
                                return (
                                    <li key={token.token_id}>
                                        <Well className="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
                                            <div className="min-w-0 space-y-0.5">
                                                <div className="font-medium text-foreground">{name}</div>
                                                <div className="text-xs text-muted-foreground">Added {token.created_at}</div>
                                            </div>
                                            {token.is_current ? (
                                                <div className="flex items-center gap-2">
                                                    <span className="text-xs text-muted-foreground">Current connection</span>
                                                    <Button
                                                        size="sm"
                                                        variant="ghost"
                                                        aria-label={`Cannot revoke ${name}: it authenticates this connection`}
                                                        title="This token authenticates this connection; revoke it from another environment or this machine."
                                                        disabled
                                                    >
                                                        Revoke
                                                    </Button>
                                                </div>
                                            ) : (
                                                <Button size="sm" variant="ghost" aria-label={`Revoke ${name}`} disabled={busy} onClick={(event) => void handleRevoke(token, event.currentTarget)}>
                                                    Revoke
                                                </Button>
                                            )}
                                        </Well>
                                    </li>
                                )
                            })}
                        </ul>
                    )}
                </section>

                <section className="space-y-3">
                    <h3 className="text-sm font-medium text-foreground">Machines I can use</h3>
                    {links.length === 0 ? (
                        linksLoaded ? <p className="text-xs text-muted-foreground">No machines connected yet.</p> : null
                    ) : (
                        <ul className="space-y-2">
                            {links.map((link) => {
                                const name = link.label || link.environment_id
                                const lookup = projectsByEnv[link.environment_id]
                                return (
                                    <li key={link.environment_id}>
                                        <Well className="space-y-2 px-3 py-2">
                                            <div className="flex flex-wrap items-center justify-between gap-2">
                                                <div className="min-w-0 space-y-0.5">
                                                    <div className="font-medium text-foreground">{name}</div>
                                                    <div className="break-all text-xs text-muted-foreground">{link.origin}</div>
                                                </div>
                                                <div className="flex flex-wrap gap-2">
                                                    {isLocalEnvironment ? (
                                                        <Button
                                                            size="sm"
                                                            variant="outline"
                                                            aria-label={`Switch to ${name}`}
                                                            disabled={busy}
                                                            onClick={() => void selectEnvironment(link.environment_id, {
                                                                link,
                                                                // The switch already passed this workspace's guards, which still listen until it unmounts.
                                                                onActivated: () => useStore.setState({ viewMode: 'overview' }),
                                                            })}
                                                        >
                                                            Switch
                                                        </Button>
                                                    ) : null}
                                                    <Button size="sm" variant="outline" aria-label={`Projects on ${name}`} disabled={lookup?.loading || busy} onClick={() => void handleInspectProjects(link)}>
                                                        {lookup?.projects ? 'Hide projects' : lookup?.loading ? 'Loading…' : 'Projects'}
                                                    </Button>
                                                    <Button size="sm" variant="ghost" aria-label={`Remove ${name}`} disabled={busy} onClick={(event) => void handleRemoveLink(link, event.currentTarget)}>
                                                        Remove
                                                    </Button>
                                                </div>
                                            </div>
                                            {lookup?.error ? <InlineError>{lookup.error}</InlineError> : null}
                                            {lookup?.projects ? (
                                                lookup.projects.length === 0 ? (
                                                    <p className="text-xs text-muted-foreground">No registered projects on this machine.</p>
                                                ) : (
                                                    <ul className="space-y-1 border-t border-border pt-2 font-mono text-xs text-muted-foreground">
                                                        {lookup.projects.map((path) => <li key={path} className="break-all">{path}</li>)}
                                                    </ul>
                                                )
                                            ) : null}
                                        </Well>
                                    </li>
                                )
                            })}
                        </ul>
                    )}

                    <form className="flex flex-wrap items-end gap-2" aria-label="Connect to a machine" onSubmit={(event) => void handleConnectInvite(event)}>
                        <Field className="min-w-[14rem] flex-1">
                            <FieldLabel htmlFor="connect-invite">Paste an invite</FieldLabel>
                            <Input id="connect-invite" name="invite" placeholder="spark-invite-v1:..." autoComplete="off" />
                        </Field>
                        <Button type="submit" size="sm" disabled={busy}>Connect</Button>
                    </form>
                </section>

                <details className="border-t border-border pt-2">
                    <summary className="text-sm font-medium text-muted-foreground hover:text-foreground">Advanced</summary>
                    <div className="mt-3 space-y-5">
                        {descriptor ? (
                            <div className="space-y-2">
                                <h4 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">Environment ID</h4>
                                <Well className="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
                                    <div className="min-w-0 space-y-0.5">
                                        <div className="break-all font-mono text-xs text-foreground">{descriptor.environment_id}</div>
                                        <div className="text-xs text-muted-foreground">
                                            protocol v{descriptor.protocol_version}{descriptor.ui_api_version > 0 ? ` · UI API v${descriptor.ui_api_version}` : ''}
                                        </div>
                                    </div>
                                    <Button size="sm" variant="outline" onClick={() => void copyText('environment ID', descriptor.environment_id)}>
                                        Copy ID
                                    </Button>
                                </Well>
                            </div>
                        ) : null}

                        <div className="space-y-2">
                            <h4 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">Manual pairing code</h4>
                            <form className="flex flex-wrap items-end gap-2" aria-label="Create pairing code" onSubmit={(event) => void handleCreateCode(event)}>
                                <Field className="min-w-[12rem] flex-1">
                                    <FieldLabel htmlFor="pair-code-label">Token label (optional)</FieldLabel>
                                    <Input id="pair-code-label" name="code_label" placeholder="Build server" autoComplete="off" />
                                </Field>
                                <Button type="submit" size="sm" variant="outline" disabled={busy}>Create pairing code</Button>
                            </form>
                            {pairingCode?.code ? (
                                <Well className="space-y-1.5 px-3 py-2">
                                    <div className="flex flex-wrap items-center justify-between gap-2">
                                        <span className="text-xs font-medium text-foreground">Single-use pairing code (shown once)</span>
                                        <Button size="sm" variant="outline" onClick={() => copyPairingCode(pairingCode)}>Copy code</Button>
                                    </div>
                                    <div className="break-all font-mono text-xs text-foreground" data-testid="pairing-code-value">{pairingCode.code}</div>
                                    <div className="text-xs text-muted-foreground">Expires at {pairingCode.expires_at}</div>
                                </Well>
                            ) : pairingCode ? (
                                <p className="text-xs text-muted-foreground">The pairing code expired at {pairingCode.expires_at}. Create a new one to pair.</p>
                            ) : null}
                        </div>

                        <div className="space-y-2">
                            <h4 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">Manual link</h4>
                            <form className="space-y-3" aria-label="Link another environment" onSubmit={(event) => void handleAddLink(event)}>
                                <Field>
                                    <FieldLabel htmlFor="link-origin">Remote origin</FieldLabel>
                                    <Input id="link-origin" name="link_origin" placeholder="https://build.example:8000" autoComplete="off" />
                                </Field>
                                <Field>
                                    <FieldLabel htmlFor="link-expected-id">Remote environment ID</FieldLabel>
                                    <Input id="link-expected-id" name="link_expected_id" autoComplete="off" />
                                </Field>
                                <Field>
                                    <FieldLabel htmlFor="link-code">Pairing code</FieldLabel>
                                    <Input id="link-code" name="link_code" autoComplete="off" />
                                </Field>
                                <Field>
                                    <FieldLabel htmlFor="link-cert-sha256">Certificate SHA-256 (optional)</FieldLabel>
                                    <Input id="link-cert-sha256" name="link_cert_sha256" placeholder="Optional TLS fingerprint" autoComplete="off" />
                                </Field>
                                <Field>
                                    <FieldLabel htmlFor="link-label">Link label (optional)</FieldLabel>
                                    <Input id="link-label" name="link_label" autoComplete="off" />
                                </Field>
                                <Button type="submit" size="sm" disabled={busy}>Add link</Button>
                            </form>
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
                                                <Well className="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
                                                    <div className="min-w-0 space-y-0.5">
                                                        <div className="break-all font-mono text-xs text-foreground">
                                                            {token.token_id}{token.label ? ` · ${token.label}` : ''}
                                                        </div>
                                                        <div className="break-all text-xs text-muted-foreground">
                                                            created {token.created_at}
                                                            {token.revoked_at ? ` · revoked ${token.revoked_at}` : ''}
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

                {status ? <p role="status" className="text-xs text-muted-foreground">{status}</p> : null}
                {error || linksError ? <InlineError>{[error, linksError?.message].filter(Boolean).join(' ')}</InlineError> : null}
            </CardContent>
        </Card>
    )
}
