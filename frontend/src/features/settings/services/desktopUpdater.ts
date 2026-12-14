import { useSyncExternalStore } from 'react'
import { openUrl } from '@tauri-apps/plugin-opener'

import { getActiveEnvironmentId } from '@/lib/activeEnvironment'
import { getTauriInvoke } from '@/lib/tauri'

export type ActiveWorkSummary = {
    active_runs: number
    active_sessions: number
}

export type DesktopUpdaterState =
    | { kind: 'idle' }
    | { kind: 'unconfigured'; message: string }
    | { kind: 'up_to_date' }
    | {
        kind: 'available'
        version: string
        notes: string | null
        pub_date: string | null
        release_url: string | null
    }
    | { kind: 'error'; message: string }

export type DesktopUpdaterStatus = {
    current_version: string
    state: DesktopUpdaterState
}

export type InstallUpdateOutcome =
    | { kind: 'blocked_by_active_work'; active_work: ActiveWorkSummary }
    | { kind: 'restarting' }

export type DesktopUpdaterNoticeError = {
    title: string
    message: string
    showCheckAgain: boolean
}

export type DesktopUpdaterSnapshot = {
    status: DesktopUpdaterStatus | null
    checking: boolean
    installing: boolean
    error: string | null
    noticeError: DesktopUpdaterNoticeError | null
    deferredVersion: string | null
}

export type ConfirmActiveWorkFn = (options: {
    title: string
    description: string
    confirmLabel?: string
    cancelLabel?: string
    confirmVariant?: 'default' | 'destructive'
}) => Promise<boolean>

const INITIAL_SNAPSHOT: DesktopUpdaterSnapshot = {
    status: null,
    checking: false,
    installing: false,
    error: null,
    noticeError: null,
    deferredVersion: null,
}

let snapshot: DesktopUpdaterSnapshot = INITIAL_SNAPSHOT
let startupCheckScheduled = false
let inFlightCheck: Promise<DesktopUpdaterStatus | null> | null = null
const listeners = new Set<() => void>()

function updateSnapshot(patch: Partial<DesktopUpdaterSnapshot>) {
    snapshot = { ...snapshot, ...patch }
    for (const listener of listeners) {
        listener()
    }
}

function subscribe(listener: () => void): () => void {
    listeners.add(listener)
    return () => {
        listeners.delete(listener)
    }
}

function getSnapshot(): DesktopUpdaterSnapshot {
    return snapshot
}

export function useDesktopUpdater(): DesktopUpdaterSnapshot {
    return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

export function isLocalDesktopSession(): boolean {
    return Boolean(getTauriInvoke()) && getActiveEnvironmentId() === null
}

function extractErrorMessage(error: unknown, fallback: string): string {
    if (error instanceof Error && error.message.trim()) {
        return error.message
    }
    if (typeof error === 'string' && error.trim()) {
        return error
    }
    return fallback
}

function parseUpdaterStatus(payload: unknown): DesktopUpdaterStatus | null {
    if (!payload || typeof payload !== 'object') return null
    const record = payload as Record<string, unknown>
    if (typeof record.current_version !== 'string') return null
    const rawState = record.state
    if (!rawState || typeof rawState !== 'object') return null
    const state = rawState as Record<string, unknown>
    switch (state.kind) {
        case 'idle':
            return { current_version: record.current_version, state: { kind: 'idle' } }
        case 'up_to_date':
            return { current_version: record.current_version, state: { kind: 'up_to_date' } }
        case 'unconfigured':
            if (typeof state.message !== 'string') return null
            return {
                current_version: record.current_version,
                state: { kind: 'unconfigured', message: state.message },
            }
        case 'error':
            if (typeof state.message !== 'string') return null
            return {
                current_version: record.current_version,
                state: { kind: 'error', message: state.message },
            }
        case 'available':
            if (typeof state.version !== 'string') return null
            return {
                current_version: record.current_version,
                state: {
                    kind: 'available',
                    version: state.version,
                    notes: typeof state.notes === 'string' ? state.notes : null,
                    pub_date: typeof state.pub_date === 'string' ? state.pub_date : null,
                    release_url: typeof state.release_url === 'string' ? state.release_url : null,
                },
            }
        default:
            return null
    }
}

function parseInstallOutcome(payload: unknown): InstallUpdateOutcome | null {
    if (!payload || typeof payload !== 'object') return null
    const record = payload as Record<string, unknown>
    if (record.kind === 'restarting') {
        return { kind: 'restarting' }
    }
    if (record.kind === 'blocked_by_active_work' && record.active_work && typeof record.active_work === 'object') {
        const work = record.active_work as Record<string, unknown>
        if (typeof work.active_runs === 'number' && typeof work.active_sessions === 'number') {
            return {
                kind: 'blocked_by_active_work',
                active_work: {
                    active_runs: work.active_runs,
                    active_sessions: work.active_sessions,
                },
            }
        }
    }
    return null
}

export async function loadDesktopUpdaterStatus(): Promise<DesktopUpdaterStatus | null> {
    const invoke = getTauriInvoke()
    if (!invoke || getActiveEnvironmentId() !== null) return null
    try {
        const raw = await invoke<unknown>('desktop_updater_status')
        const parsed = parseUpdaterStatus(raw)
        if (parsed) {
            updateSnapshot({
                status: parsed,
                error: parsed.state.kind === 'error' ? parsed.state.message : null,
            })
        }
        return parsed
    } catch (error) {
        updateSnapshot({
            error: extractErrorMessage(error, 'Unable to read desktop update status.'),
        })
        return null
    }
}

export async function checkForDesktopUpdates(): Promise<DesktopUpdaterStatus | null> {
    const invoke = getTauriInvoke()
    if (!invoke || getActiveEnvironmentId() !== null) return null
    if (inFlightCheck) return inFlightCheck

    startupCheckScheduled = true
    updateSnapshot({ checking: true, error: null, noticeError: null })
    const task = (async () => {
        try {
            const raw = await invoke<unknown>('desktop_check_for_updates')
            const parsed = parseUpdaterStatus(raw)
            if (!parsed) {
                throw new Error('Unexpected desktop updater response.')
            }
            updateSnapshot({
                status: parsed,
                checking: false,
                error: parsed.state.kind === 'error' ? parsed.state.message : null,
            })
            return parsed
        } catch (error) {
            const message = extractErrorMessage(error, 'Unable to check for updates.')
            updateSnapshot({
                status: snapshot.status
                    ? { ...snapshot.status, state: { kind: 'error', message } }
                    : null,
                checking: false,
                error: message,
            })
            return null
        } finally {
            inFlightCheck = null
        }
    })()
    inFlightCheck = task
    return task
}

export function scheduleStartupDesktopUpdateCheck(delayMs = 3000): () => void {
    if (startupCheckScheduled || !isLocalDesktopSession()) {
        return () => {}
    }
    const timer = window.setTimeout(() => {
        if (startupCheckScheduled || !isLocalDesktopSession()) return
        startupCheckScheduled = true
        void checkForDesktopUpdates()
    }, delayMs)
    return () => {
        window.clearTimeout(timer)
    }
}

export function deferUpdateVersion(version: string) {
    updateSnapshot({ deferredVersion: version })
}

export function dismissNoticeError() {
    updateSnapshot({
        noticeError: null,
        error: snapshot.error === snapshot.noticeError?.message ? null : snapshot.error,
    })
}

export async function openDesktopReleaseNotes(url: string): Promise<void> {
    try {
        await openUrl(url)
        if (snapshot.noticeError && !snapshot.noticeError.showCheckAgain) {
            dismissNoticeError()
        }
    } catch (error) {
        const message = extractErrorMessage(error, `Unable to open release notes (${url}).`)
        updateSnapshot({
            error: message,
            noticeError: {
                title: 'Unable to open release notes',
                message,
                showCheckAgain: false,
            },
        })
    }
}

export function formatActiveWorkWarning(activeWork: ActiveWorkSummary): string {
    const parts: string[] = []
    if (activeWork.active_runs > 0) {
        parts.push(`${activeWork.active_runs} active ${activeWork.active_runs === 1 ? 'run' : 'runs'}`)
    }
    if (activeWork.active_sessions > 0) {
        parts.push(`${activeWork.active_sessions} active ${activeWork.active_sessions === 1 ? 'session' : 'sessions'}`)
    }
    const summary = parts.length > 0 ? parts.join(' and ') : 'active work'
    return `Spark currently has ${summary} in progress (including active mission runs and turns). Installing this update now will interrupt running work and restart Spark Desktop.`
}

export async function installDesktopUpdateAndRestart(
    confirm: ConfirmActiveWorkFn,
): Promise<InstallUpdateOutcome | null> {
    const invoke = getTauriInvoke()
    if (!invoke || getActiveEnvironmentId() !== null || snapshot.installing) {
        return null
    }

    const runInstall = async (forceWithActiveWork: boolean): Promise<InstallUpdateOutcome> => {
        const raw = await invoke<unknown>('desktop_install_update_and_restart', {
            forceWithActiveWork,
        })
        const parsed = parseInstallOutcome(raw)
        if (!parsed) {
            throw new Error('Unexpected desktop update install response.')
        }
        return parsed
    }

    updateSnapshot({ installing: true, error: null, noticeError: null })
    try {
        const outcome = await runInstall(false)
        if (outcome.kind === 'blocked_by_active_work') {
            updateSnapshot({ installing: false })
            const confirmed = await confirm({
                title: 'Update while work is active?',
                description: formatActiveWorkWarning(outcome.active_work),
                confirmLabel: 'Update and restart',
                cancelLabel: 'Cancel',
                confirmVariant: 'destructive',
            })
            if (!confirmed) {
                return outcome
            }
            updateSnapshot({ installing: true, error: null, noticeError: null })
            const forced = await runInstall(true)
            if (forced.kind !== 'restarting') {
                updateSnapshot({ installing: false })
            }
            return forced
        }
        return outcome
    } catch (error) {
        const message = extractErrorMessage(error, 'Unable to install update.')
        updateSnapshot({
            status: snapshot.status
                ? { ...snapshot.status, state: { kind: 'error', message } }
                : null,
            installing: false,
            error: message,
            noticeError: {
                title: 'Spark update failed',
                message,
                showCheckAgain: true,
            },
        })
        return null
    }
}

export function resetDesktopUpdaterForTests() {
    snapshot = INITIAL_SNAPSHOT
    startupCheckScheduled = false
    inFlightCheck = null
    for (const listener of listeners) {
        listener()
    }
}
