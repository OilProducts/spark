import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { DesktopUpdateNotice } from '@/app/DesktopUpdateNotice'
import { DialogProvider } from '@/components/app/dialog-controller'
import {
    EXPECTED_PROTOCOL_VERSION,
    EXPECTED_UI_API_VERSION,
    getActiveEnvironmentId,
    resetActiveEnvironmentForTests,
    selectEnvironment,
} from '@/lib/activeEnvironment'
import { DesktopUpdatesCard } from '../DesktopUpdatesCard'
import {
    resetDesktopUpdaterForTests,
    type DesktopUpdaterStatus,
    type InstallUpdateOutcome,
} from '../services/desktopUpdater'

const { openUrl } = vi.hoisted(() => ({ openUrl: vi.fn().mockResolvedValue(undefined) }))
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl }))

const AVAILABLE_STATUS: DesktopUpdaterStatus = {
    current_version: '0.1.0',
    state: {
        kind: 'available',
        version: '0.2.0',
        notes: '## Highlights\nFaster startup and signed desktop updates.',
        pub_date: '2026-12-13T12:00:00Z',
        release_url: 'https://github.com/OilProducts/spark/releases/tag/v0.2.0',
    },
}

describe('Desktop updates UX', () => {
    beforeEach(() => {
        vi.clearAllMocks()
        resetDesktopUpdaterForTests()
        resetActiveEnvironmentForTests()
        delete window.__TAURI__
    })

    afterEach(() => {
        vi.useRealTimers()
        cleanup()
        delete window.__TAURI__
        vi.unstubAllGlobals()
        resetDesktopUpdaterForTests()
        resetActiveEnvironmentForTests()
    })

    it.each(['browser', 'preview'])('hides updates and skips updater commands in %s mode', async mode => {
        vi.useFakeTimers()
        const invoke = vi.fn()
        if (mode === 'preview') {
            vi.stubGlobal('__SPARK_PREVIEW__', true)
            window.__TAURI__ = { core: { invoke } }
        }
        render(
            <DialogProvider>
                <DesktopUpdateNotice />
                <DesktopUpdatesCard />
            </DialogProvider>,
        )
        await act(async () => {
            vi.advanceTimersByTime(5000)
        })
        expect(screen.queryByTestId('desktop-update-notice')).toBeNull()
        expect(screen.queryByTestId('desktop-updates-card')).toBeNull()
        expect(invoke).not.toHaveBeenCalled()
    })

    it('renders nothing and invokes zero updater commands while viewing a remote environment', async () => {
        vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({
            environment_id: 'env-remote-1',
            display_name: 'Linux Box',
            protocol_version: EXPECTED_PROTOCOL_VERSION,
            ui_api_version: EXPECTED_UI_API_VERSION,
            spark_version: '0.1.0',
        }), { status: 200, headers: { 'Content-Type': 'application/json' } })))
        const activated = await selectEnvironment('env-remote-1', {
            link: {
                environment_id: 'env-remote-1',
                origin: 'https://linux.example',
                label: 'Linux Box',
                created_at: '2026-12-13T00:00:00Z',
            },
        })
        expect(activated).toBe(true)
        expect(getActiveEnvironmentId()).toBe('env-remote-1')

        vi.useFakeTimers()
        const invoke = vi.fn()
        window.__TAURI__ = { core: { invoke } }

        render(
            <DialogProvider>
                <DesktopUpdateNotice />
                <DesktopUpdatesCard />
            </DialogProvider>,
        )
        await act(async () => {
            vi.advanceTimersByTime(5000)
        })
        expect(screen.queryByTestId('desktop-update-notice')).toBeNull()
        expect(screen.queryByTestId('desktop-updates-card')).toBeNull()
        expect(invoke).not.toHaveBeenCalled()
    })

    it('runs a single startup check in local desktop mode, shows banner, and unifies Remind me later with Dismiss', async () => {
        vi.useFakeTimers()
        const invoke = vi.fn(async (command: string) => {
            if (command === 'desktop_check_for_updates') return AVAILABLE_STATUS
            if (command === 'desktop_updater_status') return AVAILABLE_STATUS
            throw new Error(`Unexpected command: ${command}`)
        })
        window.__TAURI__ = { core: { invoke } }

        render(
            <DialogProvider>
                <DesktopUpdateNotice />
                <DesktopUpdatesCard />
            </DialogProvider>,
        )

        await act(async () => {
            await vi.advanceTimersByTimeAsync(3100)
        })
        vi.useRealTimers()

        expect(invoke).toHaveBeenCalledWith('desktop_check_for_updates')
        const notice = await screen.findByTestId('desktop-update-notice')
        expect(notice).toHaveAttribute('role', 'status')
        expect(notice).toHaveTextContent('Spark 0.2.0 is available')
        expect(notice).toHaveTextContent('Highlights')

        const user = userEvent.setup()
        // Release notes button opens the GitHub release URL via opener plugin.
        await user.click(screen.getAllByRole('button', { name: 'Release notes' })[0])
        expect(openUrl).toHaveBeenCalledWith('https://github.com/OilProducts/spark/releases/tag/v0.2.0')

        // Failing to open release notes surfaces a release-notes error (without Check again),
        // and a subsequent successful open clears the error.
        openUrl.mockRejectedValueOnce(new Error('Opener blocked by policy'))
        await user.click(screen.getAllByRole('button', { name: 'Release notes' })[0])
        const openErrorNotice = await screen.findByTestId('desktop-update-error-notice')
        expect(openErrorNotice).toHaveTextContent('Unable to open release notes')
        expect(openErrorNotice).toHaveTextContent('Opener blocked by policy')
        expect(screen.queryByRole('button', { name: 'Check again' })).toBeNull()
        await user.click(screen.getByRole('button', { name: 'Release notes' }))
        expect(screen.queryByTestId('desktop-update-error-notice')).toBeNull()
        expect(await screen.findByTestId('desktop-update-notice')).toBeVisible()

        // Remind me later hides the banner for the session while keeping Settings card actionable.
        await user.click(screen.getByRole('button', { name: 'Remind me later' }))
        expect(screen.queryByTestId('desktop-update-notice')).toBeNull()
        expect(screen.getByTestId('desktop-updates-card')).toHaveTextContent('Spark 0.2.0 is available')

        // Reset and verify the X Dismiss button performs the exact same session-scoped deferral.
        cleanup()
        resetDesktopUpdaterForTests()
        vi.useFakeTimers()
        render(
            <DialogProvider>
                <DesktopUpdateNotice />
                <DesktopUpdatesCard />
            </DialogProvider>,
        )
        await act(async () => {
            await vi.advanceTimersByTimeAsync(3100)
        })
        vi.useRealTimers()
        const noticeAgain = await screen.findByTestId('desktop-update-notice')
        expect(noticeAgain).toBeVisible()
        await user.click(screen.getByRole('button', { name: 'Dismiss' }))
        expect(screen.queryByTestId('desktop-update-notice')).toBeNull()
        expect(screen.getByTestId('desktop-updates-card')).toHaveTextContent('Spark 0.2.0 is available')
    })

    it('supports manual check in Settings and active-work confirmation before restarting', async () => {
        const user = userEvent.setup()
        const invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => {
            if (command === 'desktop_updater_status') {
                return { current_version: '0.1.0', state: { kind: 'idle' } } satisfies DesktopUpdaterStatus
            }
            if (command === 'desktop_check_for_updates') {
                return AVAILABLE_STATUS
            }
            if (command === 'desktop_install_update_and_restart') {
                if (args?.forceWithActiveWork) {
                    return { kind: 'restarting' } satisfies InstallUpdateOutcome
                }
                return {
                    kind: 'blocked_by_active_work',
                    active_work: { active_sessions: 1 },
                } satisfies InstallUpdateOutcome
            }
            throw new Error(`Unexpected command: ${command}`)
        })
        window.__TAURI__ = { core: { invoke } }

        render(
            <DialogProvider>
                <DesktopUpdatesCard />
            </DialogProvider>,
        )

        await waitFor(() => expect(screen.getByText('v0.1.0')).toBeVisible())
        await user.click(screen.getByRole('button', { name: 'Check for updates' }))
        expect(await screen.findByText('Spark 0.2.0 is available')).toBeVisible()

        // First click gets blocked_by_active_work and shows exact session counts.
        await user.click(screen.getByRole('button', { name: 'Restart to update' }))
        const dialog = await screen.findByRole('alertdialog')
        expect(dialog).toHaveTextContent('1 active session')

        // Cancelling does not re-invoke install.
        await user.click(screen.getByRole('button', { name: 'Cancel' }))
        expect(invoke).toHaveBeenCalledWith('desktop_install_update_and_restart', { forceWithActiveWork: false })
        expect(invoke).not.toHaveBeenCalledWith('desktop_install_update_and_restart', { forceWithActiveWork: true })

        // Confirming re-invokes with forceWithActiveWork: true.
        await user.click(screen.getByRole('button', { name: 'Restart to update' }))
        await screen.findByRole('alertdialog')
        await user.click(screen.getByTestId('shared-dialog-confirm'))
        await waitFor(() => {
            expect(invoke).toHaveBeenCalledWith('desktop_install_update_and_restart', { forceWithActiveWork: true })
        })
        expect(screen.getByText('Installing update and restarting…')).toBeVisible()
    })

    it('reports unconfigured state and check/install errors honestly without crashing', async () => {
        const user = userEvent.setup()
        const invoke = vi.fn(async (command: string) => {
            if (command === 'desktop_updater_status') {
                return {
                    current_version: '0.1.0',
                    state: {
                        kind: 'unconfigured',
                        message: 'Desktop updates are not configured in this build.',
                    },
                } satisfies DesktopUpdaterStatus
            }
            throw new Error('Unexpected')
        })
        window.__TAURI__ = { core: { invoke } }

        render(
            <DialogProvider>
                <DesktopUpdatesCard />
            </DialogProvider>,
        )

        expect(await screen.findByText('Desktop updates are not configured in this build.')).toBeVisible()
        expect(screen.getByRole('button', { name: 'Check for updates' })).toBeDisabled()

        // Now verify error reporting on failed manual check.
        cleanup()
        resetDesktopUpdaterForTests()
        const failingInvoke = vi.fn(async (command: string) => {
            if (command === 'desktop_updater_status') {
                return { current_version: '0.1.0', state: { kind: 'up_to_date' } } satisfies DesktopUpdaterStatus
            }
            if (command === 'desktop_check_for_updates') {
                throw 'Signature verification failed'
            }
            throw new Error('Unexpected')
        })
        window.__TAURI__ = { core: { invoke: failingInvoke } }

        render(
            <DialogProvider>
                <DesktopUpdatesCard />
            </DialogProvider>,
        )

        expect(await screen.findByText('Spark Desktop is up to date.')).toBeVisible()
        await user.click(screen.getByRole('button', { name: 'Check for updates' }))
        const alert = await screen.findByRole('alert')
        expect(alert).toHaveTextContent('Signature verification failed')

        // A failed installer launch from the banner transitions state to error and shows an error notice.
        cleanup()
        resetDesktopUpdaterForTests()
        vi.useFakeTimers()
        const installFailInvoke = vi.fn(async (command: string) => {
            if (command === 'desktop_check_for_updates') return AVAILABLE_STATUS
            if (command === 'desktop_install_update_and_restart') {
                throw 'Unable to start update installer: access denied'
            }
            throw new Error(`Unexpected command: ${command}`)
        })
        window.__TAURI__ = { core: { invoke: installFailInvoke } }

        render(
            <DialogProvider>
                <DesktopUpdateNotice />
            </DialogProvider>,
        )
        await act(async () => {
            await vi.advanceTimersByTimeAsync(3100)
        })
        vi.useRealTimers()
        await screen.findByTestId('desktop-update-notice')
        await user.click(screen.getByRole('button', { name: 'Restart to update' }))
        const errorNotice = await screen.findByTestId('desktop-update-error-notice')
        expect(errorNotice).toHaveAttribute('role', 'alert')
        expect(errorNotice).toHaveTextContent('Unable to start update installer: access denied')
        expect(screen.queryByTestId('desktop-update-notice')).toBeNull()
    })
})
