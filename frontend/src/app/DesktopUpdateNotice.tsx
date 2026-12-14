import { useEffect } from 'react'
import { openUrl } from '@tauri-apps/plugin-opener'

import { AppNotice } from '@/components/app/app-notice'
import { useDialogController } from '@/components/app/dialog-controller'
import { Button } from '@/components/ui/button'
import {
    checkForDesktopUpdates,
    deferUpdateVersion,
    dismissInstallError,
    installDesktopUpdateAndRestart,
    scheduleStartupDesktopUpdateCheck,
    useDesktopUpdater,
} from '@/features/settings/services/desktopUpdater'
import { useActiveEnvironment } from '@/lib/activeEnvironment'
import { getTauriInvoke } from '@/lib/tauri'

function summarizeReleaseNotes(notes: string | null): string {
    if (!notes) {
        return 'A signed Spark Desktop update is ready to install.'
    }
    const firstLine = notes
        .split(/\r?\n/)
        .map((line) => line.replace(/^#+\s*/, '').trim())
        .find((line) => line.length > 0)
    if (!firstLine) {
        return 'A signed Spark Desktop update is ready to install.'
    }
    return firstLine.length > 180 ? `${firstLine.slice(0, 177)}…` : firstLine
}

/**
 * Local-desktop-only startup update check and unobtrusive update banner.
 * Never renders or calls Tauri updater commands in browser mode or while viewing a remote environment.
 */
export function DesktopUpdateNotice() {
    const { activeEnvironmentId } = useActiveEnvironment()
    const { confirm } = useDialogController()
    const { status, checking, installing, installError, deferredVersion } = useDesktopUpdater()
    const isLocalDesktop = Boolean(getTauriInvoke()) && activeEnvironmentId === null

    useEffect(() => {
        if (!isLocalDesktop) return
        return scheduleStartupDesktopUpdateCheck()
    }, [isLocalDesktop])

    if (!isLocalDesktop) return null

    if (installError) {
        return (
            <AppNotice
                key={`install-error:${installError}`}
                tone="error"
                data-testid="desktop-update-error-notice"
                title="Spark update failed"
                onDismiss={dismissInstallError}
                actions={(
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={checking}
                        onClick={() => void checkForDesktopUpdates()}
                    >
                        {checking ? 'Checking…' : 'Check again'}
                    </Button>
                )}
            >
                {installError}
            </AppNotice>
        )
    }

    if (!status || status.state.kind !== 'available') return null
    if (deferredVersion === status.state.version) return null

    const { version, notes, release_url } = status.state

    return (
        <AppNotice
            key={version}
            tone="info"
            data-testid="desktop-update-notice"
            title={`Spark ${version} is available`}
            onDismiss={() => deferUpdateVersion(version)}
            actions={(
                <>
                    <Button
                        size="sm"
                        disabled={installing}
                        onClick={() => void installDesktopUpdateAndRestart(confirm)}
                    >
                        {installing ? 'Installing update…' : 'Update and restart'}
                    </Button>
                    {release_url ? (
                        <Button
                            size="sm"
                            variant="outline"
                            onClick={() => void openUrl(release_url).catch(() => {})}
                        >
                            Release notes
                        </Button>
                    ) : null}
                    <Button
                        size="sm"
                        variant="ghost"
                        disabled={installing}
                        onClick={() => deferUpdateVersion(version)}
                    >
                        Remind me later
                    </Button>
                </>
            )}
        >
            {summarizeReleaseNotes(notes)}
        </AppNotice>
    )
}
