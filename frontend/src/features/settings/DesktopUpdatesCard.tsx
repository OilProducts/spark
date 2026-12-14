import { useEffect } from 'react'
import { openUrl } from '@tauri-apps/plugin-opener'

import { useDialogController } from '@/components/app/dialog-controller'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import { Well } from '@/components/app/well'
import { useActiveEnvironment } from '@/lib/activeEnvironment'
import { getTauriInvoke } from '@/lib/tauri'
import {
    checkForDesktopUpdates,
    installDesktopUpdateAndRestart,
    loadDesktopUpdaterStatus,
    useDesktopUpdater,
} from './services/desktopUpdater'

export function DesktopUpdatesCard({ active = true }: { active?: boolean }) {
    const { activeEnvironmentId } = useActiveEnvironment()
    const { confirm } = useDialogController()
    const { status, checking, installing, error } = useDesktopUpdater()
    const isLocalDesktop = Boolean(getTauriInvoke()) && activeEnvironmentId === null

    useEffect(() => {
        if (!isLocalDesktop || !active) return
        void loadDesktopUpdaterStatus()
    }, [isLocalDesktop, active])

    if (!isLocalDesktop) return null

    const state = status?.state ?? null
    const isUnconfigured = state?.kind === 'unconfigured'
    const available = state?.kind === 'available' ? state : null
    const displayedError = error ?? (state?.kind === 'error' ? state.message : null)

    return (
        <Card className="gap-4 py-4" data-testid="desktop-updates-card">
            <CardHeader className="gap-1 px-4">
                <h2 className="text-base font-semibold">Desktop updates</h2>
                <p className="text-sm text-muted-foreground">
                    Signed updates for this Spark Desktop installation.
                </p>
            </CardHeader>
            <CardContent className="space-y-3 px-4 pt-0">
                <Well className="flex items-center justify-between gap-4 px-3 py-2">
                    <div className="min-w-0 space-y-0.5">
                        <div className="text-sm font-medium text-foreground">Installed version</div>
                        <div className="text-xs text-muted-foreground">
                            {status ? `v${status.current_version}` : 'Loading…'}
                        </div>
                    </div>
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={checking || installing || isUnconfigured}
                        onClick={() => void checkForDesktopUpdates()}
                    >
                        {checking ? 'Checking…' : 'Check for updates'}
                    </Button>
                </Well>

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
                                disabled={checking || installing}
                                onClick={() => void installDesktopUpdateAndRestart(confirm)}
                            >
                                {installing ? 'Installing update…' : 'Update and restart'}
                            </Button>
                            {available.release_url ? (
                                <Button
                                    size="sm"
                                    variant="outline"
                                    onClick={() => void openUrl(available.release_url!).catch(() => {})}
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
