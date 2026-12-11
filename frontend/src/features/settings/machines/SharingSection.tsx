import type { FormEvent, RefObject } from 'react'
import { Laptop, Send, Server } from 'lucide-react'
import { DisclosureSummary } from '@/components/app/disclosure-summary'
import { StatusPill } from '@/components/app/status'
import { Button } from '@/components/ui/button'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import type { ActiveMachineName, EnvironmentDescriptor, LanSharingStatus, ResourceStatus } from '@/lib/activeEnvironment'
import { formatLocalDateTime, isBusyPortError, revealElement, type LanInviteReceipt } from '../services/machinesService'
import { CopyButton, SectionFeedback, type FeedbackState } from './SectionFeedback'

type SharingSectionProps = {
    activeMachine: ActiveMachineName
    descriptor: EnvironmentDescriptor | null
    sharing: LanSharingStatus | null
    sharingStatus: ResourceStatus
    loading: boolean
    busy: boolean
    switchRef: RefObject<HTMLButtonElement | null>
    inviteReceipt: LanInviteReceipt | null
    feedback: FeedbackState
    resetKey: number
    onToggleSharing: (nextEnabled: boolean, trigger?: HTMLElement | null) => void
    onCreateInvite: (event: FormEvent<HTMLFormElement>) => void
    onGetInviteToCopy: () => string | null
    onCopyError: (message: string) => void
    onCopySuccess: () => void
}

export function SharingSection({
    activeMachine,
    descriptor,
    sharing,
    sharingStatus,
    loading,
    busy,
    switchRef,
    inviteReceipt,
    feedback,
    resetKey,
    onToggleSharing,
    onCreateInvite,
    onGetInviteToCopy,
    onCopyError,
    onCopySuccess,
}: SharingSectionProps) {
    if (activeMachine.isRemote) {
        return (
            <section className="flex items-start gap-3 rounded-xl bg-info/10 p-4">
                <Server aria-hidden="true" className="size-5 shrink-0 text-info" />
                <div className="min-w-0">
                    <p className="text-xs font-medium text-info">Managing a remote machine</p>
                    <h3 className="font-semibold text-foreground">{activeMachine.name}</h3>
                    {activeMachine.reportedName ? (
                        <p className="text-xs text-muted-foreground">Reported name: {activeMachine.reportedName}</p>
                    ) : null}
                    <p className="mt-1 text-xs text-muted-foreground">
                        Changes here affect {activeMachine.name}. Open Spark on that machine to manage sharing and invites.
                    </p>
                </div>
            </section>
        )
    }

    const checking = sharingStatus === 'loading' || (sharingStatus === 'idle' && loading)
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
                    {checking ? (
                        <StatusPill tone="neutral" className="bg-background">Checking…</StatusPill>
                    ) : !available ? (
                        <StatusPill tone="warning">Unavailable</StatusPill>
                    ) : sharing.active ? (
                        <StatusPill tone="success">Sharing on</StatusPill>
                    ) : sharing.enabled ? (
                        <StatusPill tone="warning">Not active</StatusPill>
                    ) : (
                        <StatusPill tone="neutral" className="bg-background">Sharing off</StatusPill>
                    )}
                </div>
            </div>

            <div className="flex items-center justify-between gap-4 border-t border-border pt-3">
                <div className="min-w-0 space-y-1">
                    <label htmlFor="lan-sharing-switch" className="font-medium text-foreground">
                        Share this machine on my network
                    </label>
                    <p id="sharing-help" className="text-xs leading-relaxed text-muted-foreground">
                        {checking ? (
                            'Checking sharing status…'
                        ) : !available ? (
                            'Could not check sharing. Refresh to try again.'
                        ) : sharing.active ? (
                            <>
                                Invite a machine on the same network to open projects and run tasks here.
                                {sharing.port != null ? (
                                    <>
                                        {' '}
                                        <span className="inline-block rounded-md bg-background px-1.5 py-0.5 font-medium tabular-nums text-foreground">
                                            Port {sharing.port}
                                        </span>
                                    </>
                                ) : null}
                            </>
                        ) : sharing.enabled ? (
                            isBusyPortError(sharing.error)
                                ? `Sharing is enabled but could not start. Another app is using ${sharing.port ? `port ${sharing.port}` : 'the sharing port'}. Check for another copy of Spark, then retry.`
                                : 'Sharing is enabled but could not start. Try again or restart Spark.'
                        ) : (
                            'Turn on sharing to invite another machine on the same network.'
                        )}
                    </p>
                    {available && sharing.enabled && !sharing.active ? (
                        <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            className="mt-2"
                            disabled={busy}
                            onClick={(event) => onToggleSharing(true, event.currentTarget)}
                        >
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
                    onCheckedChange={(checked) => onToggleSharing(checked)}
                />
            </div>

            {available && sharing.active ? (
                <>
                    <form
                        className="flex flex-col gap-2 border-t border-border pt-3 sm:flex-row sm:items-end"
                        aria-label="Create invite"
                        onSubmit={onCreateInvite}
                    >
                        <Field className="min-w-0 flex-1">
                            <FieldLabel htmlFor="lan-invite-label">Invited machine’s name (optional)</FieldLabel>
                            <Input
                                className="bg-background"
                                id="lan-invite-label"
                                name="invite_label"
                                placeholder="e.g. Kitchen laptop"
                                autoComplete="off"
                            />
                        </Field>
                        <Button type="submit" variant="outline" disabled={busy}>
                            <Send aria-hidden="true" />
                            Create invite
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
                                    getValue={onGetInviteToCopy}
                                    errorHint="Open Show invite and copy it manually."
                                    onError={onCopyError}
                                    onCopied={onCopySuccess}
                                    resetKey={resetKey}
                                />
                            </div>
                            <p>
                                On the other machine, open Settings → System → Machines and paste this invite under Connect. Keep it private.
                            </p>
                            <details>
                                <DisclosureSummary className="py-1 text-xs">Show invite</DisclosureSummary>
                                <div className="select-all break-all font-mono" data-testid="lan-invite-value">
                                    {inviteReceipt.invite}
                                </div>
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
