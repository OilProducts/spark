import { useEffect } from 'react'

import { AppNotice } from '@/components/app/app-notice'
import { useDialogController } from '@/components/app/dialog-controller'
import { Button } from '@/components/ui/button'
import {
    checkForDesktopUpdates,
    deferUpdateVersion,
    dismissNoticeError,
    installDesktopUpdateAndRestart,
    openDesktopReleaseNotes,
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
    const { status, checking, installing, noticeError, deferredVersion } = useDesktopUpdater()
    const isLocalDesktop = Boolean(getTauriInvoke()) && activeEnvironmentId === null

    useEffect(() => {
        if (!isLocalDesktop) return
        return scheduleStartupDesktopUpdateCheck()
    }, [isLocalDesktop])

    if (!isLocalDesktop) return null

    if (noticeError) {
        return (
            <AppNotice
                key={`updater-error:${noticeError.title}:${noticeError.message}`}
                tone="error"
                data-testid="desktop-update-error-notice"
                title={noticeError.title}
                onDismiss={dismissNoticeError}
                actions={noticeError.showCheckAgain ? (
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={checking}
                        onClick={() => void checkForDesktopUpdates()}
                    >
                        {checking ? 'Checking…' : 'Check again'}
                    </Button>
                ) : undefined}
            >
                {noticeError.message}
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
                        disabled={checking || installing}
                        onClick={() => void installDesktopUpdateAndRestart(confirm)}
                    >
                        {installing ? 'Installing update…' : 'Restart to update'}
                    </Button>
                    {release_url ? (
                        <Button
                            size="sm"
                            variant="outline"
                            onClick={() => void openDesktopReleaseNotes(release_url)}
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
