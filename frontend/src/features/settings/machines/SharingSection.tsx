import { useEffect, useRef, useState, type Dispatch, type FormEvent, type SetStateAction } from 'react'
import { Laptop, Send, Server } from 'lucide-react'
import { DisclosureSummary } from '@/components/app/disclosure-summary'
import type { useDialogController } from '@/components/app/dialog-controller'
import { StatusPill } from '@/components/app/status'
import { Button } from '@/components/ui/button'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import {
    refreshLocalTokens,
    setLocalSharing,
    useActiveEnvironment,
    type ActiveMachineName,
} from '@/lib/activeEnvironment'
import { createLanInvite, updateLanSharing, type LanInviteReceipt } from '@/lib/api/environmentsApi'
import {
    armExpiryTimer,
    expireInviteReceipt,
    formatLocalDateTime,
    formField,
    friendlyMachineError,
    isBusyPortError,
    revealElement,
} from './machineHelpers'
import { CopyButton, EMPTY_FEEDBACK, SectionFeedback, type FeedbackState } from './SectionFeedback'

type ConfirmOptions = Parameters<ReturnType<typeof useDialogController>['confirm']>[0]

type SharingSectionProps = {
    active: boolean
    activeMachine: ActiveMachineName
    busy: boolean
    resetKey: number
    feedback: FeedbackState
    onFeedbackChange: Dispatch<SetStateAction<FeedbackState>>
    onBusyChange: (busy: boolean) => void
    onReportError: (message: string) => void
    onConfirmAction: (
        trigger: HTMLElement | null,
        options: ConfirmOptions,
        progress: string,
        formatError: (error: unknown) => string,
        action: () => Promise<void>,
    ) => Promise<void>
}

export function SharingSection({
    active, activeMachine, busy, resetKey, feedback, onFeedbackChange, onBusyChange, onReportError, onConfirmAction,
}: SharingSectionProps) {
    const env = useActiveEnvironment()
    const descriptor = env.localDescriptor
    const sharing = env.localSharing
    const sharingStatus = env.localSharingStatus
    const loading = env.localMachinesLoading

    const [inviteReceipt, setInviteReceipt] = useState<LanInviteReceipt | null>(null)
    const switchRef = useRef<HTMLButtonElement | null>(null)
    const mountedRef = useRef(true)

    useEffect(() => {
        mountedRef.current = true
        return () => { mountedRef.current = false }
    }, [])

    useEffect(() => {
        if (active) setInviteReceipt(expireInviteReceipt)
    }, [active, resetKey])

    useEffect(() => {
        if (activeMachine.isRemote) return
        if (sharingStatus === 'failed' || (sharingStatus === 'ready' && !sharing?.active)) setInviteReceipt(null)
    }, [activeMachine.isRemote, sharingStatus, sharing?.active])

    useEffect(() => {
        if (!inviteReceipt?.invite) {
            onFeedbackChange((prev) => (prev.srOnlyStatus ? { ...prev, status: null, srOnlyStatus: false } : prev))
            return
        }
        return armExpiryTimer(inviteReceipt.expires_at, () => setInviteReceipt(expireInviteReceipt))
    }, [inviteReceipt, onFeedbackChange])

    if (activeMachine.isRemote) {
        return (
            <section className="flex items-start gap-3 rounded-xl bg-info/10 p-4">
                <Server aria-hidden="true" className="size-5 shrink-0 text-info" />
                <div className="min-w-0">
                    <p className="text-xs font-medium text-info">Managing a remote machine</p>
                    <h3 className="font-semibold text-foreground">{activeMachine.name}</h3>
                    {activeMachine.reportedName ? <p className="text-xs text-muted-foreground">Reported name: {activeMachine.reportedName}</p> : null}
                    <p className="mt-1 text-xs text-muted-foreground">
                        Changes here affect {activeMachine.name}. Open Spark on that machine to manage sharing and invites.
                    </p>
                </div>
            </section>
        )
    }

    const handleToggleSharing = async (nextEnabled: boolean, trigger: HTMLElement | null = switchRef.current) => {
        const options: ConfirmOptions = nextEnabled
            ? {
                title: sharing?.enabled ? 'Restart network sharing?' : 'Share this machine on your network?',
                description: 'Paired machines can open projects and run tasks on this machine. On supported Desktop builds they can also install signed updates and restart Spark. You can turn sharing off at any time.',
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
        await onConfirmAction(
            trigger,
            options,
            nextEnabled ? 'Starting sharing…' : 'Stopping sharing…',
            (err) => friendlyMachineError(err, nextEnabled ? 'enable-sharing' : 'disable-sharing'),
            async () => {
                const next = await updateLanSharing(nextEnabled ? { enabled: true, confirmed: true } : { enabled: false })
                setLocalSharing(next)
                if (mountedRef.current) {
                    if (!next.active) setInviteReceipt(null)
                    onFeedbackChange(next.enabled ? EMPTY_FEEDBACK : { status: 'Network sharing stopped. Saved permissions are unchanged.' })
                    await refreshLocalTokens()
                }
            },
        )
    }

    const handleCreateInvite = async (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        if (sharingStatus !== 'ready' || !sharing?.active) return
        const form = event.currentTarget
        onBusyChange(true)
        onFeedbackChange({ progress: 'Creating invite…' })
        try {
            const receipt = await createLanInvite(formField(new FormData(form), 'invite_label'))
            if (!mountedRef.current) return
            const checked = expireInviteReceipt(receipt)
            setInviteReceipt(checked)
            onFeedbackChange(checked?.invite ? { status: 'Created a single-use invite.', srOnlyStatus: true } : EMPTY_FEEDBACK)
            form.reset()
        } catch (err) {
            onReportError(friendlyMachineError(err, 'create-invite'))
        } finally {
            onBusyChange(false)
            if (mountedRef.current) onFeedbackChange((prev) => (prev.progress ? { ...prev, progress: null } : prev))
        }
    }

    const handleGetInviteToCopy = () => {
        const current = expireInviteReceipt(inviteReceipt)
        if (current?.invite) return current.invite
        setInviteReceipt(current)
        onFeedbackChange((prev) => (prev.status ? { ...prev, status: null } : prev))
        return null
    }

    const checking = sharingStatus === 'loading' || sharingStatus === 'idle'
    const available = sharingStatus === 'ready' && sharing !== null
    const localName = descriptor?.display_name || sharing?.display_name || (loading ? 'Loading…' : 'Name unavailable')

    return (
        <section className="space-y-3 rounded-xl bg-muted p-4">
            <div className="flex items-center gap-3">
                <Laptop aria-hidden="true" className="size-5 shrink-0 text-muted-foreground" />
                <div className="min-w-0 flex-1">
                    <p className="text-xs text-muted-foreground">This machine</p>
                    <h3 className="font-semibold text-foreground">{localName}</h3>
                </div>
                <div aria-live="polite">
                    {checking ? <StatusPill tone="neutral" className="bg-background">Checking…</StatusPill>
                        : !available ? <StatusPill tone="warning">Unavailable</StatusPill>
                            : sharing.active ? <StatusPill tone="success">Sharing on</StatusPill>
                                : sharing.enabled ? <StatusPill tone="warning">Not active</StatusPill>
                                    : <StatusPill tone="neutral" className="bg-background">Sharing off</StatusPill>}
                </div>
            </div>

            <div className="flex items-center justify-between gap-4 border-t border-border pt-3">
                <div className="min-w-0 space-y-1">
                    <label htmlFor="lan-sharing-switch" className="font-medium text-foreground">Share this machine on my network</label>
                    <p id="sharing-help" className="text-xs leading-relaxed text-muted-foreground">
                        {checking ? 'Checking sharing status…'
                            : !available ? 'Could not check sharing. Refresh to try again.'
                                : sharing.active ? (
                                    <>
                                        Invite a trusted machine to open projects and run tasks here. On supported Desktop builds it can also install signed updates and restart Spark.
                                        {sharing.port != null ? (
                                            <> <span className="inline-block rounded-md bg-background px-1.5 py-0.5 font-medium tabular-nums text-foreground">Port {sharing.port}</span></>
                                        ) : null}
                                    </>
                                ) : sharing.enabled ? (
                                    isBusyPortError(sharing.error)
                                        ? `Sharing is enabled but could not start. Another app is using ${sharing.port ? `port ${sharing.port}` : 'the sharing port'}. Check for another copy of Spark, then retry.`
                                        : 'Sharing is enabled but could not start. Try again or restart Spark.'
                                ) : 'Turn on sharing to invite another machine on the same network.'}
                    </p>
                    {available && sharing.enabled && !sharing.active ? (
                        <Button type="button" variant="outline" size="sm" className="mt-2" disabled={busy} onClick={(e) => void handleToggleSharing(true, e.currentTarget)}>
                            Retry sharing
                        </Button>
                    ) : null}
                    {available && sharing.error && !sharing.enabled ? (
                        <p className="text-xs text-warning">Sharing failed to start last time.</p>
                    ) : null}
                </div>
                <Switch
                    ref={switchRef}
                    id="lan-sharing-switch"
                    aria-describedby="sharing-help"
                    checked={Boolean(available && sharing.enabled)}
                    disabled={busy || !available}
                    onCheckedChange={(checked) => void handleToggleSharing(checked)}
                />
            </div>

            {available && sharing.active ? (
                <>
                    <form className="flex flex-col gap-2 border-t border-border pt-3 sm:flex-row sm:items-end" aria-label="Create invite" onSubmit={(event) => void handleCreateInvite(event)}>
                        <Field className="min-w-0 flex-1">
                            <FieldLabel htmlFor="lan-invite-label">Invited machine’s name (optional)</FieldLabel>
                            <Input className="bg-background" id="lan-invite-label" name="invite_label" placeholder="e.g. Kitchen laptop" autoComplete="off" />
                        </Field>
                        <Button type="submit" variant="outline" disabled={busy}>
                            <Send aria-hidden="true" />Create invite
                        </Button>
                    </form>

                    {inviteReceipt?.invite ? (
                        <div ref={revealElement} className="space-y-2 rounded-lg bg-background p-3 text-xs text-muted-foreground">
                            <div className="flex flex-wrap items-center justify-between gap-2">
                                <div>
                                    <p className="text-sm font-semibold text-foreground">
                                        Single-use invite{inviteReceipt.label ? ` for ${inviteReceipt.label}` : ''}
                                    </p>
                                    <p>Expires at {formatLocalDateTime(inviteReceipt.expires_at)}</p>
                                </div>
                                <CopyButton
                                    label="Copy invite"
                                    subject="invite"
                                    showIcon
                                    getValue={handleGetInviteToCopy}
                                    errorHint="Open Show invite and copy it manually."
                                    onError={(message) => onFeedbackChange({ error: message })}
                                    onCopied={() => onFeedbackChange((prev) => (prev.error ? { ...prev, error: null } : prev))}
                                    resetKey={resetKey}
                                />
                            </div>
                            <p>On the other machine, open Settings → System → Machines and paste this invite under Connect. Keep it private.</p>
                            <details>
                                <DisclosureSummary className="py-1 text-xs">Show invite</DisclosureSummary>
                                <div className="select-all break-all font-mono" data-testid="lan-invite-value">{inviteReceipt.invite}</div>
                            </details>
                        </div>
                    ) : inviteReceipt ? (
                        <p role="alert" className="text-xs text-warning">
                            The invite expired at {formatLocalDateTime(inviteReceipt.expires_at)}. Create a new one to connect a machine.
                        </p>
                    ) : null}
                </>
            ) : null}

            <SectionFeedback feedback={feedback} scroll={false} />
        </section>
    )
}
