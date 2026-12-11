import { ApiHttpError } from '@/lib/api/shared'
import type { LanInviteReceipt, PairingCodeReceipt } from '@/lib/api/environmentsApi'

export {
    addEnvironmentLink,
    createLanInvite,
    createPairingCode,
    fetchEnvironmentDescriptor,
    fetchEnvironmentLinks,
    fetchLinkProjects,
    fetchPeerTokens,
    parseInvitePreview,
    removeEnvironmentLink,
    revokePeerToken,
    updateLanSharing,
    type AddEnvironmentLinkInput,
    type InvitePreview,
    type LanInviteReceipt,
    type PairingCodeReceipt,
} from '@/lib/api/environmentsApi'

export type MachineErrorContext =
    | 'enable-sharing'
    | 'disable-sharing'
    | 'sharing-status'
    | 'create-invite'
    | 'create-code'
    | 'connect-invite'
    | 'manual-link'
    | 'revoke-access'
    | 'remove-machine'
    | 'list-projects'

const BUSY_PORT_RE = /address already in use|port.*(?:in use|busy)|busy port|addrinuse/i
const UNREACHABLE_RE = /could not reach|unreachable|connection refused|timed out|failed to fetch|networkerror/i

function extractRawErrorDetail(error: unknown): string {
    if (error instanceof ApiHttpError) return error.detail ?? error.message
    if (error instanceof Error) return error.message
    return typeof error === 'string' ? error : ''
}

export function isBusyPortError(errorOrMessage: unknown): boolean {
    const text = typeof errorOrMessage === 'string' ? errorOrMessage : extractRawErrorDetail(errorOrMessage)
    return BUSY_PORT_RE.test(text)
}

/** True when a connect attempt failed due to transient network/reachability issues and can be retried safely. */
export function isTransientConnectError(error: unknown): boolean {
    if (error instanceof ApiHttpError && error.status >= 502 && error.status <= 504) return true
    if (error instanceof TypeError) return true
    return UNREACHABLE_RE.test(extractRawErrorDetail(error))
}

/**
 * Maps raw backend, Tauri, and network errors to plain language without ever echoing server error
 * details (which may contain submitted invite or pairing secrets).
 */
export function friendlyMachineError(error: unknown, context: MachineErrorContext): string {
    const detail = extractRawErrorDetail(error)
    switch (context) {
        case 'enable-sharing':
            return isBusyPortError(detail)
                ? 'Could not turn on network sharing. Another app is using the sharing port. Check for another copy of Spark, then try again.'
                : 'Could not turn on network sharing. Check your network and try again.'
        case 'disable-sharing':
            return 'Could not turn off network sharing.'
        case 'sharing-status':
            if (isBusyPortError(detail)) return 'The sharing port was in use.'
            if (/bind/i.test(detail)) return 'Spark could not open the sharing port.'
            if (/identity|certificate/i.test(detail)) return 'Spark could not set up a secure connection.'
            return 'Spark could not start network sharing.'
        case 'create-invite':
            return 'Could not create invite. Refresh to check sharing and try again.'
        case 'create-code':
            return 'Could not create pairing code.'
        case 'connect-invite':
            if (/expired|already (been )?used/i.test(detail)) {
                return 'This invite expired or has already been used. Create a new invite on the other machine and paste it here.'
            }
            if (/security identity/i.test(detail)) {
                return 'Spark could not verify the other machine. Check its name and create a new invite there.'
            }
            if (/cannot link to itself/i.test(detail)) {
                return 'This invite is for the current machine. Paste it on the other machine instead.'
            }
            if (isTransientConnectError(error)) {
                return 'Could not reach the other machine. Check that Spark is open, sharing is on, and both machines are on the same network, then try again.'
            }
            return 'Could not connect. Check that both machines are on the same network and try a new invite.'
        case 'manual-link':
            return 'Could not connect. Check the machine details and try a new pairing code.'
        case 'revoke-access':
            return 'Could not revoke access.'
        case 'remove-machine':
            return 'Could not remove machine.'
        case 'list-projects':
            return 'Could not load projects. Check that Spark is open on the other machine and both machines are on the same network.'
    }
}

export function formatLocalDateTime(value: string): string {
    const parsed = new Date(value)
    if (Number.isNaN(parsed.getTime())) return value
    return parsed.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })
}

export const formField = (data: FormData, name: string) => String(data.get(name) ?? '').trim()

export const revealElement = (element: HTMLElement | null) => {
    element?.scrollIntoView({ block: 'nearest' })
}

const msLeft = (expiresAt: string) => Date.parse(expiresAt) - Date.now()

/** Drops the secret once the receipt expires; the expiry stays for the notice. An unreadable expiry counts as expired. */
export const expirePairingReceipt = (receipt: PairingCodeReceipt | null) =>
    receipt?.code && !(msLeft(receipt.expires_at) > 0) ? { ...receipt, code: '' } : receipt

export const expireInviteReceipt = (receipt: LanInviteReceipt | null) =>
    receipt?.invite && !(msLeft(receipt.expires_at) > 0) ? { ...receipt, invite: '' } : receipt

/** Re-arms if the wall clock moves back so a receipt never stays live past its expiry. */
export function armExpiryTimer(expiresAt: string, onExpire: () => void) {
    let timer = 0
    const check = () => {
        const left = msLeft(expiresAt)
        // setTimeout fires at once for delays past 2^31-1 ms.
        if (left > 0) timer = window.setTimeout(check, Math.min(left, 2 ** 31 - 1))
        else onExpire()
    }
    check()
    return () => window.clearTimeout(timer)
}
