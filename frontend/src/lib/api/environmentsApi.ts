import { getTauriInvoke } from '@/lib/tauri'
import { fetchWorkspaceJsonValidated } from './apiClient'
import {
    parseEnvironmentLink,
    parseEnvironmentLinks,
    parseLanSharingStatus,
    parsePeerTokens,
    type EnvironmentDescriptor,
    type EnvironmentLink,
    type LanSharingStatus,
    type PeerToken,
} from '../activeEnvironment'
import {
    ApiSchemaError,
    asOptionalString,
    asOptionalStringArray,
    asUnknownRecord,
    expectObjectRecord,
    expectString,
    fetchJsonWithValidation,
} from './shared'

export { fetchEnvironmentDescriptor } from '../activeEnvironment'
export { type EnvironmentDescriptor, type EnvironmentLink, type LanSharingStatus, type PeerToken }

export type PairingCodeReceipt = {
    environment_id: string
    code: string
    expires_at: string
}

export type LanInviteReceipt = {
    invite: string
    environment_id: string
    display_name: string
    label: string
    expires_at: string
    origins: string[]
}

export type InvitePreview = {
    display_name: string
    environment_id: string
    origins: string[]
}

export type AddEnvironmentLinkInput =
    | { invite: string; label?: string }
    | { origin: string; expected_id: string; code: string; label?: string; cert_sha256?: string }

const INVITE_PREFIX = 'spark-invite-v1:'

function parseLanInviteReceipt(payload: unknown, endpoint: string): LanInviteReceipt {
    const record = expectObjectRecord(payload, endpoint)
    const origins = record.origins === undefined ? [] : asOptionalStringArray(record.origins)
    if (!origins) {
        throw new ApiSchemaError(endpoint, 'Expected "origins" to be an array of strings.')
    }
    return {
        invite: expectString(record.invite, endpoint, 'invite'),
        environment_id: expectString(record.environment_id, endpoint, 'environment_id'),
        display_name: asOptionalString(record.display_name) ?? '',
        label: asOptionalString(record.label) ?? '',
        expires_at: expectString(record.expires_at, endpoint, 'expires_at'),
        origins,
    }
}

/**
 * Decodes a copyable `spark-invite-v1:<base64url(json)>` string client-side for pre-connect confirmation.
 * Never echoes the raw invite or pairing secret in error messages or return values.
 */
export function parseInvitePreview(raw: string): InvitePreview {
    const trimmed = raw.trim()
    if (!trimmed) {
        throw new Error('Paste an invite from the other machine first.')
    }
    if (!trimmed.startsWith(INVITE_PREFIX)) {
        throw new Error('That doesn’t look like a Spark invite. Use Copy invite on the other machine and paste it here.')
    }
    const encoded = trimmed.slice(INVITE_PREFIX.length)
    if (!encoded || !/^[A-Za-z0-9_-]+$/.test(encoded) || encoded.length % 4 === 1) {
        throw new Error('That invite looks incomplete. Copy the full invite from the other machine and try again.')
    }
    let decoded: unknown
    try {
        const padded = encoded.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (encoded.length % 4)) % 4)
        const binary = atob(padded)
        const bytes = Uint8Array.from(binary, (char) => char.charCodeAt(0))
        const jsonText = new TextDecoder('utf-8', { fatal: true }).decode(bytes)
        decoded = JSON.parse(jsonText) as unknown
    } catch {
        throw new Error('That invite looks incomplete. Copy the full invite from the other machine and try again.')
    }
    const record = asUnknownRecord(decoded)
    if (!record) {
        throw new Error('That invite is invalid. Create a new invite on the other machine.')
    }
    if (record.v !== 1) {
        throw new Error('This invite version is not supported. Update Spark on both machines and try again.')
    }
    const display_name = asOptionalString(record.display_name)?.trim() ?? ''
    const environment_id = asOptionalString(record.environment_id)?.trim() ?? ''
    const cert_sha256 = asOptionalString(record.cert_sha256)?.trim() ?? ''
    const code = asOptionalString(record.code)?.trim() ?? ''
    const rawOrigins = asOptionalStringArray(record.origins)
    if (!display_name || !environment_id || !cert_sha256 || !code || !rawOrigins || rawOrigins.length === 0) {
        throw new Error('That invite is incomplete or invalid. Create a new invite on the other machine and try again.')
    }
    const origins: string[] = []
    for (const rawOrigin of rawOrigins) {
        let parsed: URL
        try {
            parsed = new URL(rawOrigin.trim())
        } catch {
            throw new Error('That invite contains an invalid network address. Create a new invite on the other machine and try again.')
        }
        if (parsed.protocol !== 'https:' || parsed.username || parsed.password || parsed.pathname !== '/' || parsed.search || parsed.hash) {
            throw new Error('That invite contains an invalid network address. Create a new invite on the other machine and try again.')
        }
        if (!origins.includes(parsed.origin)) {
            origins.push(parsed.origin)
        }
    }
    return { display_name, environment_id, origins }
}

function parsePairingCode(payload: unknown, endpoint: string): PairingCodeReceipt {
    const record = expectObjectRecord(payload, endpoint)
    return {
        environment_id: asOptionalString(record.environment_id) ?? '',
        code: expectString(record.code, endpoint, 'code'),
        expires_at: expectString(record.expires_at, endpoint, 'expires_at'),
    }
}

/** A peer relays its `GET /workspace/api/projects`: an array of project records. */
function parseLinkProjects(payload: unknown, endpoint: string): string[] {
    if (!Array.isArray(payload)) {
        throw new ApiSchemaError(endpoint, 'Expected an array of projects.')
    }
    return payload.map((item) => expectString(expectObjectRecord(item, endpoint).project_path, endpoint, 'project_path'))
}

export async function updateLanSharing(input: { enabled: boolean; confirmed?: boolean; port?: number }): Promise<LanSharingStatus> {
    const invoke = getTauriInvoke()
    if (invoke) {
        let payload: unknown
        try {
            payload = await invoke<unknown>('set_desktop_lan_sharing_enabled', {
                enabled: input.enabled,
                confirmedWarning: input.confirmed === true,
                port: input.port ?? null,
            })
        } catch (err) {
            throw typeof err === 'string' && err.trim() ? new Error(err) : err
        }
        return parseLanSharingStatus(payload, 'tauri:set_desktop_lan_sharing_enabled')
    }
    const body: Record<string, unknown> = { enabled: input.enabled }
    if (input.confirmed !== undefined) body.confirmed = input.confirmed
    if (input.port !== undefined) body.port = input.port
    return fetchJsonWithValidation(
        '/environment/sharing',
        {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(body),
        },
        'PUT /environment/sharing',
        parseLanSharingStatus,
    )
}

export function createLanInvite(label = ''): Promise<LanInviteReceipt> {
    const trimmed = label.trim()
    return fetchJsonWithValidation(
        '/environment/invites',
        {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(trimmed ? { label: trimmed } : {}),
        },
        'POST /environment/invites',
        parseLanInviteReceipt,
    )
}

export function createPairingCode(label: string): Promise<PairingCodeReceipt> {
    return fetchWorkspaceJsonValidated(
        '/environment/pairing-codes',
        {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(label.trim() ? { label: label.trim() } : {}),
        },
        'POST /workspace/api/environment/pairing-codes',
        parsePairingCode,
    )
}

export function fetchPeerTokens(): Promise<PeerToken[]> {
    return fetchWorkspaceJsonValidated('/environment/tokens', undefined, 'GET /workspace/api/environment/tokens', parsePeerTokens)
}

export function revokePeerToken(tokenId: string): Promise<void> {
    return fetchWorkspaceJsonValidated(
        `/environment/tokens/${encodeURIComponent(tokenId)}/revoke`,
        { method: 'POST' },
        'POST /workspace/api/environment/tokens/:id/revoke',
        () => undefined,
    )
}

export function fetchEnvironmentLinks(): Promise<EnvironmentLink[]> {
    return fetchWorkspaceJsonValidated('/environments/links', undefined, 'GET /workspace/api/environments/links', parseEnvironmentLinks)
}

export function addEnvironmentLink(input: AddEnvironmentLinkInput): Promise<EnvironmentLink> {
    const body = 'invite' in input
        ? {
            invite: input.invite.trim(),
            ...(input.label?.trim() ? { label: input.label.trim() } : {}),
        }
        : {
            origin: input.origin.trim(),
            expected_id: input.expected_id.trim(),
            code: input.code.trim(),
            label: input.label?.trim() ?? '',
            ...(input.cert_sha256?.trim() ? { cert_sha256: input.cert_sha256.trim() } : {}),
        }
    return fetchWorkspaceJsonValidated(
        '/environments/links',
        {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(body),
        },
        'POST /workspace/api/environments/links',
        parseEnvironmentLink,
    )
}

export function removeEnvironmentLink(environmentId: string): Promise<void> {
    return fetchWorkspaceJsonValidated(
        `/environments/links/${encodeURIComponent(environmentId)}`,
        { method: 'DELETE' },
        'DELETE /workspace/api/environments/links/:id',
        () => undefined,
    )
}

export function fetchLinkProjects(environmentId: string): Promise<string[]> {
    return fetchWorkspaceJsonValidated(
        `/environments/links/${encodeURIComponent(environmentId)}/projects`,
        undefined,
        'GET /workspace/api/environments/links/:id/projects',
        parseLinkProjects,
    )
}
