import { useEffect } from 'react'

import { useDialogController } from '@/components/app/dialog-controller'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import { Well } from '@/components/app/well'
import { isFinalCheck, useActiveEnvironment } from '@/lib/activeEnvironment'
import { useRemoteDesktopUpdater } from './hooks/useRemoteDesktopUpdater'
import {
    checkForDesktopUpdates,
    getUpdaterInvoke,
    installDesktopUpdateAndRestart,
    loadDesktopUpdaterStatus,
    openDesktopReleaseNotes,
    useDesktopUpdater,
    type DesktopUpdaterStatus,
} from './services/desktopUpdater'

export function DesktopUpdatesCard({ active = true }: { active?: boolean }) {
    const { activeEnvironmentId: id, selectedEnvironmentId, activeCheck, links } = useActiveEnvironment()
    if (window.__SPARK_PREVIEW__) return null
    if (id === null) return <LocalUpdates active={active} />
    if (!id || selectedEnvironmentId !== id || isFinalCheck(activeCheck)) return null
    // Pairing the same machine again starts a new session, including its outstanding confirmations.
    const link = links.find(row => row.environment_id === id)
    return <RemoteUpdates key={JSON.stringify([id, link])} id={id} active={active} />
}

function RemoteUpdates({ id, active }: { id: string; active: boolean }) {
    const updates = useRemoteDesktopUpdater(id, active)
    return updates.supported ? <UpdatesCard {...updates} /> : null
}

function LocalUpdates({ active }: { active: boolean }) {
    const { confirm } = useDialogController()
    const { status, checking, installing, error } = useDesktopUpdater()
    const canUpdate = Boolean(getUpdaterInvoke())

    useEffect(() => {
        if (!canUpdate || !active) return
        void loadDesktopUpdaterStatus()
    }, [canUpdate, active])

    if (!canUpdate) return null

    return <UpdatesCard {...{ status, checking, installing, error }} check={checkForDesktopUpdates}
        install={() => installDesktopUpdateAndRestart(confirm)} />
}

function UpdatesCard({ status, checking, installing, error, check, install, machine, verification, disabled, installed }: {
    status: DesktopUpdaterStatus | null
    checking: boolean
    installing: boolean
    error: string | null
    check: () => void
    install: () => void
    machine?: string
    verification?: string
    disabled?: boolean
    installed?: string
}) {
    const state = status?.state ?? null
    const isUnconfigured = state?.kind === 'unconfigured'
    const available = state?.kind === 'available' ? state : null
    const displayedError = error ?? (state?.kind === 'error' ? state.message : null)

    return (
        <Card className="gap-4 py-4" data-testid="desktop-updates-card">
            <CardHeader className="gap-1 px-4">
                <h2 className="text-base font-semibold">Desktop updates</h2>
                <p className="text-sm text-muted-foreground">
                    {machine ? `Signed updates for Spark Desktop on ${machine}.` : 'Signed updates for this Spark Desktop installation.'}
                </p>
            </CardHeader>
            <CardContent className="space-y-3 px-4 pt-0">
                <Well className="flex items-center justify-between gap-4 px-3 py-2">
                    <div className="min-w-0 space-y-0.5">
                        <div className="text-sm font-medium text-foreground">Installed version</div>
                        <div className="text-xs text-muted-foreground">
                            {installed ? `v${installed}` : status ? `v${status.current_version}` : 'Loading…'}
                        </div>
                    </div>
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={disabled || checking || installing || isUnconfigured}
                        onClick={check}
                    >
                        {checking ? 'Checking…' : 'Check for updates'}
                    </Button>
                </Well>

                {verification && <p role="status" data-testid="remote-update-verification" className="text-sm">{verification}</p>}
                {checking ? <p role="status" className="text-sm text-muted-foreground">Checking for updates…</p> : null}
                {installing ? <p role="status" className="text-sm text-muted-foreground">Installing update and restarting…</p> : null}

                {!checking && isUnconfigured && state ? (
                    <p className="text-sm text-muted-foreground">{state.message}</p>
                ) : null}

                {!checking && state?.kind === 'up_to_date' ? (
                    <p role="status" className="text-sm text-muted-foreground">
                        Spark Desktop is up to date.
                    </p>
                ) : null}

                {available ? (
                    <div className="space-y-2 rounded-lg border border-border p-3 text-sm">
                        <p className="font-medium text-foreground">
                            Spark {available.version} is available
                        </p>
                        {available.notes ? (
                            <p className="whitespace-pre-wrap text-muted-foreground">{available.notes}</p>
                        ) : null}
                        <div className="flex flex-wrap gap-2 pt-1">
                            <Button
                                size="sm"
                                disabled={disabled || checking || installing}
                                onClick={install}
                            >
                                {installing ? 'Installing update…' : 'Restart to update'}
                            </Button>
                            {machine === undefined && available.release_url ? (
                                <Button
                                    size="sm"
                                    variant="outline"
                                    onClick={() => void openDesktopReleaseNotes(available.release_url!)}
                                >
                                    Release notes
                                </Button>
                            ) : null}
                        </div>
                    </div>
                ) : null}

                {displayedError ? (
                    <p role="alert" className="text-sm text-destructive">{displayedError}</p>
                ) : null}
            </CardContent>
        </Card>
    )
}
