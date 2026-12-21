import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { useDialogController } from '@/components/app/dialog-controller'
import {
    environmentProxyPrefix, getActiveEnvironmentState, reverifyActiveEnvironment, sameLink,
    selectActiveMachineName, useActiveEnvironment,
} from '@/lib/activeEnvironment'
import { ApiHttpError, fetchJsonWithValidation } from '@/lib/api/shared'
import { formatActiveWorkWarning, parseInstallOutcome, parseUpdaterStatus, type DesktopUpdaterStatus } from '../services/desktopUpdater'

function request(environmentId: string, action: 'status' | 'check' | 'install', version?: string, force = false) {
    const url = environmentProxyPrefix(environmentId) + '/environment/desktop-update'
    return fetchJsonWithValidation(url, {
        method: 'POST', redirect: 'error', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
            environment_id: environmentId, action,
            ...(action === 'install' && { expected_version: version, force_with_active_work: force }),
        }),
    }, 'Desktop update', payload => payload)
}

async function readStatus(id: string, action: 'status' | 'check') {
    const status = parseUpdaterStatus(await request(id, action))
    if (!status?.current_version || (status.state.kind === 'available' && !status.state.version.trim())) {
        throw new Error('Unexpected desktop updater response.')
    }
    return status
}

const message = (error: unknown) => error instanceof Error ? error.message : 'Desktop update request failed.'

export function useRemoteDesktopUpdater(id: string, active: boolean) {
    const env = useActiveEnvironment()
    const { confirm } = useDialogController()
    const { name } = selectActiveMachineName(env)
    const link = env.links.find(row => row.environment_id === id)
    const descriptor = env.activeCheck.remoteDescriptor
    const supported = descriptor?.desktop_updates === true && descriptor.environment_id === id && env.status === 'ready'
    const version = descriptor?.spark_version
    const [status, setStatus] = useState<DesktopUpdaterStatus | null>(null)
    const [error, setError] = useState<string | null>(null)
    const [pending, setPending] = useState<'check' | 'confirm' | 'install' | null>(null)
    const stale = status && (status.current_version !== version ||
        (status.state.kind === 'available' && status.state.version === version))
    const [verification, setVerification] = useState<{ expected: string; uncertain: boolean }>()
    const [confirmed, setConfirmed] = useState<string>()
    const awaitingStatus = !status && !error && !verification && !confirmed
    const verified = verification && env.activeCheck.status === 'ready' && version === verification.expected
    const mounted = useRef(false)
    useLayoutEffect(() => {
        mounted.current = true
        return () => { mounted.current = false }
    }, [])

    const live = () => {
        const now = getActiveEnvironmentState()
        const current = now.links.find(row => row.environment_id === id)
        return mounted.current && now.activeEnvironmentId === id && now.selectedEnvironmentId === id &&
            now.status === 'ready' && now.remoteDescriptor?.desktop_updates === true && now.remoteDescriptor.spark_version === version &&
            (link && current ? sameLink(link, current) : link === current)
    }

    useEffect(() => {
        if (!active || !supported || !awaitingStatus || pending) return
        let cancelled = false
        readStatus(id, 'status').then(next => {
            if (!cancelled) setStatus(next)
        }).catch(error => { if (!cancelled) setError(message(error)) })
        return () => { cancelled = true }
    }, [id, active, supported, awaitingStatus, pending])

    // The installer can close the socket before responding. Only repeat the authenticated
    // version check, never the install, and let the workspace gate handle final failures.
    useEffect(() => {
        if (!verification) return
        if (verified) {
            setStatus(null)
            setConfirmed(verification.expected)
            setVerification(undefined)
            return
        }
        const timer = window.setInterval(() => void reverifyActiveEnvironment(), 2000)
        const timeout = window.setTimeout(() => {
            setError(`Could not verify v${verification.expected}. Check the installed version before trying again.`)
            setVerification(undefined)
        }, 90_000)
        return () => { window.clearInterval(timer); window.clearTimeout(timeout) }
    }, [verification, verified])

    const check = async () => {
        if (!live()) return
        setPending('check')
        setStatus(null)
        setError(null)
        setConfirmed(undefined)
        try {
            const next = await readStatus(id, 'check')
            if (live()) {
                setStatus(next)
                if (next.current_version !== version) void reverifyActiveEnvironment()
            }
        } catch (error) {
            if (live()) setError(message(error))
        } finally {
            setPending(null)
        }
    }

    const install = async () => {
        if (!live() || stale || status?.state.kind !== 'available') return
        const expected = status.state.version
        const title = `Update ${name} to v${expected}?`
        setPending('confirm')
        try {
            if (!await confirm({
                title, description: `Spark Desktop on ${name} will restart. This tab will reconnect automatically.`,
                confirmLabel: 'Restart to update', cancelLabel: 'Cancel', live,
            }) || !live()) return
            setPending('install')
            let outcome = parseInstallOutcome(await request(id, 'install', expected))
            if (outcome?.kind === 'blocked_by_active_work') {
                setPending('confirm')
                if (!live() || !await confirm({
                    title: 'Update while work is active?',
                    description: title + ' ' + formatActiveWorkWarning(outcome.active_work),
                    confirmLabel: 'Interrupt and restart', cancelLabel: 'Cancel', confirmVariant: 'destructive', live,
                }) || !live()) return
                setPending('install')
                outcome = parseInstallOutcome(await request(id, 'install', expected, true))
                if (outcome?.kind === 'blocked_by_active_work') {
                    setError(formatActiveWorkWarning(outcome.active_work))
                    return
                }
            }
            setVerification({ expected, uncertain: !outcome })
        } catch (error) {
            if (error instanceof ApiHttpError && ![502, 503, 504].includes(error.status)) {
                setError(message(error))
                if (error.status === 401 && live()) void reverifyActiveEnvironment()
            } else setVerification({ expected, uncertain: true })
        } finally {
            setPending(null)
        }
    }

    return {
        supported, machine: name, check, install,
        error: error ?? (stale && !verification ? 'The installed version changed. Check for updates again.' : null),
        status: verification || error || stale ? null : status,
        installed: version,
        checking: pending === 'check',
        installing: pending === 'install',
        disabled: pending === 'confirm' || Boolean(verification) || awaitingStatus,
        verification: verification ? `${verification.uncertain ? 'Install unconfirmed. ' : ''}Waiting for ${name} to restart…`
            : confirmed && confirmed === version ? `${name} is running v${confirmed}.` : undefined,
    }
}
