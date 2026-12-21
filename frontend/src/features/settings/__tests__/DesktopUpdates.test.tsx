import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { DesktopUpdateNotice } from '@/app/DesktopUpdateNotice'
import { DialogProvider } from '@/components/app/dialog-controller'
import {
    EXPECTED_PROTOCOL_VERSION,
    EXPECTED_UI_API_VERSION,
    getActiveEnvironmentId,
    getActiveEnvironmentState,
    notifyEnvironmentLinksChanged,
    resetActiveEnvironmentForTests,
    selectEnvironment,
} from '@/lib/activeEnvironment'
import { deferred } from '@/test/environments'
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

    it('hides updates for a linked machine without the capability', async () => {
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
        expect(invoke).toHaveBeenCalledWith('desktop_install_update_and_restart', { expectedVersion: '0.2.0', forceWithActiveWork: false })
        expect(invoke).not.toHaveBeenCalledWith('desktop_install_update_and_restart', { expectedVersion: '0.2.0', forceWithActiveWork: true })

        // Confirming re-invokes with forceWithActiveWork: true.
        await user.click(screen.getByRole('button', { name: 'Restart to update' }))
        await screen.findByRole('alertdialog')
        await user.click(screen.getByTestId('shared-dialog-confirm'))
        await waitFor(() => {
            expect(invoke).toHaveBeenCalledWith('desktop_install_update_and_restart', { expectedVersion: '0.2.0', forceWithActiveWork: true })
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
    const link = { environment_id: 'work', label: 'Studio', origin: 'https://studio', created_at: '2026-12-01' }
    const proxy = '/workspace/api/environments/links/work/proxy'
    const json = (payload: unknown, status = 200) => new Response(JSON.stringify(payload), { status })
    async function remote() {
        const descriptor = {
            environment_id: 'work', display_name: 'Workstation', desktop_updates: true,
            protocol_version: EXPECTED_PROTOCOL_VERSION, ui_api_version: EXPECTED_UI_API_VERSION, spark_version: '0.1.0',
        }
        const verify = vi.fn(async () => json(descriptor))
        const post = vi.fn(async (_body: Record<string, unknown>) => json(AVAILABLE_STATUS))
        vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
            if (url === '/environment') return json({ ...descriptor, environment_id: 'local' })
            if (url === proxy + '/workspace/api/environment') return verify()
            if (url === proxy + '/environment/desktop-update' && init?.method === 'POST') return post(JSON.parse(String(init.body)))
            throw new Error('Unexpected request ' + url)
        }))
        notifyEnvironmentLinksChanged(() => [link])
        expect(await selectEnvironment('work')).toBe(true)
        const show = () => render(<DialogProvider><DesktopUpdateNotice /><DesktopUpdatesCard /></DialogProvider>)
        return { descriptor, verify, post, show }
    }
    const restart = async () => {
        fireEvent.click(await screen.findByRole('button', { name: 'Restart to update' }))
        return within(await screen.findByRole('alertdialog', { name: 'Update Studio to v0.2.0?' }))
    }
    const expectInstall = { environment_id: 'work', action: 'install', expected_version: '0.2.0', force_with_active_work: false }

    it('never queries a linked updater in Preview and disables unconfigured targets', async () => {
        const { post, show } = await remote()
        vi.stubGlobal('__SPARK_PREVIEW__', true)
        const { unmount } = show()
        expect(screen.queryByTestId('desktop-updates-card')).toBeNull()
        expect(post).not.toHaveBeenCalled()
        unmount()
        vi.stubGlobal('__SPARK_PREVIEW__', false)
        post.mockResolvedValueOnce(json({ current_version: '0.1.0', state: { kind: 'unconfigured', message: 'Not configured' } }))
        show()
        expect(await screen.findByText('Not configured')).toBeVisible()
        expect(screen.getByRole('button', { name: 'Check for updates' })).toBeDisabled()
        expect(screen.queryByText('Restart to update')).toBeNull()
    })

    it('uses the proxy for linked updates, with separate confirmation before interrupting work', async () => {
        const { post, show } = await remote()
        const invoke = vi.fn()
        window.__TAURI__ = { core: { invoke } }
        post.mockResolvedValueOnce(json({ current_version: '0.1.0', state: { kind: 'idle' } }))
        show()
        const check = screen.getByRole('button', { name: 'Check for updates' })
        await waitFor(() => expect(check).toBeEnabled())
        fireEvent.click(check)
        expect(await screen.findByText(/Faster startup/)).toBeVisible()
        expect(screen.queryByText('Release notes')).toBeNull()
        expect(screen.queryByTestId('desktop-update-notice')).toBeNull()
        expect(post.mock.calls).toEqual([[{ action: 'status', environment_id: 'work' }], [{ action: 'check', environment_id: 'work' }]])
        fireEvent.click((await restart()).getByText('Cancel'))
        expect(post).toHaveBeenCalledTimes(2)
        const blocked = { kind: 'blocked_by_active_work', active_work: { active_sessions: 2 } }
        post.mockResolvedValueOnce(json(blocked)).mockResolvedValueOnce(json(blocked)).mockResolvedValueOnce(json({ kind: 'restarting' }))
        for (const answer of ['Cancel', 'Interrupt and restart']) {
            fireEvent.click((await restart()).getByText('Restart to update'))
            const dialog = await screen.findByRole('alertdialog', { name: 'Update while work is active?' })
            expect(dialog).toHaveTextContent(/Studio.*0.2.0.*2 active sessions/)
            expect(post).toHaveBeenLastCalledWith(expectInstall)
            fireEvent.click(within(dialog).getByText(answer))
        }
        expect(await screen.findByTestId('remote-update-verification')).toHaveTextContent('Waiting for Studio')
        expect(post.mock.calls.slice(2)).toEqual([[expectInstall], [expectInstall], [{ ...expectInstall, force_with_active_work: true }]])
        expect(invoke).not.toHaveBeenCalled()
        expect(openUrl).not.toHaveBeenCalled()
    })

    it.each([200, 502, 503, 504, 0])('verifies only the authenticated version after install response %i and never repeats install', async code => {
        const { descriptor, verify, post, show } = await remote()
        show()
        const dialog = await restart()
        if (code === 0) post.mockRejectedValueOnce(new TypeError('Disconnected'))
        else post.mockResolvedValueOnce(json({ kind: 'restarting' }, code))
        vi.useFakeTimers()
        await act(async () => { fireEvent.click(dialog.getByText('Restart to update')) })
        const progress = screen.getByTestId('remote-update-verification')
        if (code !== 200) expect(progress).toHaveTextContent('Install unconfirmed')
        verify.mockResolvedValueOnce(json({}, 503))
        await act(() => vi.advanceTimersByTimeAsync(4000))
        expect(progress).toHaveTextContent('Waiting for Studio')
        expect(screen.getByRole('button', { name: 'Check for updates' })).toBeDisabled()
        descriptor.spark_version = '0.2.0'
        await act(() => vi.advanceTimersByTimeAsync(2000))
        expect(progress).toHaveTextContent('Studio is running v0.2.0.')
        expect(screen.getByText('v0.2.0')).toBeVisible()
        const checks = verify.mock.calls.length
        await act(() => vi.advanceTimersByTimeAsync(100000))
        expect(verify).toHaveBeenCalledTimes(checks)
        expect(post).toHaveBeenCalledTimes(2)
        expect(post).toHaveBeenLastCalledWith(expectInstall)
    })

    it('stops verifying an unchanged version and requires a fresh manual check', async () => {
        const { post, show } = await remote()
        show()
        const dialog = await restart()
        post.mockResolvedValueOnce(json({ kind: 'restarting' }))
        vi.useFakeTimers()
        await act(async () => { fireEvent.click(dialog.getByText('Restart to update')) })
        await act(() => vi.advanceTimersByTimeAsync(91000))
        expect(screen.getByRole('alert')).toHaveTextContent('Could not verify v0.2.0')
        expect(screen.getByRole('button', { name: 'Check for updates' })).toBeEnabled()
        expect(screen.queryByText('Restart to update')).toBeNull()
        expect(post).toHaveBeenCalledTimes(2)
    })

    it('reports a stale version instead of treating a refusal as a restart', async () => {
        const { post, show } = await remote()
        show()
        const dialog = await restart()
        post.mockResolvedValueOnce(json({ detail: 'Update no longer available' }, 409))
        fireEvent.click(dialog.getByText('Restart to update'))
        expect(await screen.findByRole('alert')).toHaveTextContent('Update no longer available')
        expect(screen.queryByTestId('remote-update-verification')).toBeNull()
        expect(screen.queryByText('Restart to update')).toBeNull()
    })

    it('closes stale confirmation when a link is replaced and ignores late responses on another tab', async () => {
        const { post, show } = await remote()
        show()
        const dialog = await restart()
        post.mockResolvedValueOnce(json({ kind: 'blocked_by_active_work', active_work: { active_sessions: 1 } }))
        fireEvent.click(dialog.getByText('Restart to update'))
        await screen.findByRole('alertdialog', { name: 'Update while work is active?' })
        const late = deferred<Response>()
        post.mockReturnValueOnce(late.promise)
        act(() => notifyEnvironmentLinksChanged(() => [{ ...link, created_at: '2026-12-15' }]))
        expect(screen.queryByRole('alertdialog')).toBeNull()
        expect(screen.queryByText('Restart to update')).toBeNull()
        expect(post).toHaveBeenLastCalledWith({ action: 'status', environment_id: 'work' })
        await act(async () => { await selectEnvironment(null) })
        await act(async () => late.resolve(json(AVAILABLE_STATUS)))
        expect(screen.queryByTestId('desktop-updates-card')).toBeNull()
        expect(post).toHaveBeenCalledTimes(3)
    })

    it('lets the existing gate handle revoked access during restart', async () => {
        const { post, verify, show } = await remote()
        show()
        const dialog = await restart()
        post.mockResolvedValueOnce(json({ kind: 'restarting' }))
        vi.useFakeTimers()
        await act(async () => { fireEvent.click(dialog.getByText('Restart to update')) })
        verify.mockResolvedValueOnce(json({}, 401))
        await act(() => vi.advanceTimersByTimeAsync(2000))
        expect(getActiveEnvironmentState().status).toBe('refused')
        expect(screen.queryByTestId('desktop-updates-card')).toBeNull()
        await act(() => vi.advanceTimersByTimeAsync(10000))
        expect(verify).toHaveBeenCalledTimes(2)
    })
})
