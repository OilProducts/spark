import { parseFormQuestion, type FormQuestion, type FormReply } from '@/lib/forms'
import { fetchWorkspaceJsonValidated } from './apiClient'
import {
    parseEnvironmentLink,
    parseEnvironmentLinks,
    type EnvironmentDescriptor,
    type EnvironmentLink,
} from '../activeEnvironment'
import {
    ApiSchemaError,
    asOptionalNullableString,
    asOptionalString,
    asOptionalStringArray,
    asUnknownRecord,
    expectObjectRecord,
    expectString,
    fetchJsonWithValidation,
} from './shared'

export { fetchEnvironmentDescriptor } from '../activeEnvironment'
export { type EnvironmentDescriptor, type EnvironmentLink }

export type PairingCodeReceipt = {
    environment_id: string
    code: string
    expires_at: string
}

export type LanSharingStatus = {
    enabled: boolean
    active: boolean
    port: number | null
    display_name: string
    cert_sha256: string | null
    origins: string[]
    error: string | null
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

export type PeerToken = {
    token_id: string
    label: string
    created_at: string
    revoked_at: string | null
    /** The token authenticating the request that listed it. */
    is_current: boolean
}

type DelegationQuestionOption = {
    label: string
    value?: string
    description?: string
}

type DelegationSubQuestion = {
    id: string
    header?: string
    question: string
    question_type?: string
    options?: DelegationQuestionOption[]
    allow_other: boolean
    is_secret: boolean
}

export type DelegationQuestion = {
    question_id: string
    prompt?: string
    origin?: string
    question_type?: string
    options?: DelegationQuestionOption[]
    questions?: DelegationSubQuestion[]
    form?: FormQuestion
    // A child run's gate names its run, node and flow: children may share question IDs and prompts.
    run_id?: string
    node_id?: string
    flow_name?: string
}

type DelegationLastState = {
    phase?: string
    status?: string
    target_kind?: string
    target_id?: string
    questions: DelegationQuestion[]
}

export type DelegationOut = {
    delegation_id: string
    environment_id: string
    project_path: string
    kind: string
    request_key: string
    phase: string
    target_id: string | null
    paused: string | null
    cancel_requested_at: string | null
    created_at: string
    // When the follower first sent it; null means the linked environment never saw it.
    submitted_at: string | null
    updated_at: string
    last_state: DelegationLastState | null
    result: Record<string, unknown> | null
}

export type DelegationAnswerBody = {
    run_id?: string
    selected_value?: string
    answers?: Record<string, string>
    form?: FormReply
}

const INVITE_PREFIX = 'spark-invite-v1:'

function parseLanSharingStatus(payload: unknown, endpoint: string): LanSharingStatus {
    const record = expectObjectRecord(payload, endpoint)
    if (typeof record.enabled !== 'boolean') {
        throw new ApiSchemaError(endpoint, 'Expected "enabled" to be a boolean.')
    }
    if (typeof record.active !== 'boolean') {
        throw new ApiSchemaError(endpoint, 'Expected "active" to be a boolean.')
    }
    if (record.port !== null && record.port !== undefined && typeof record.port !== 'number') {
        throw new ApiSchemaError(endpoint, 'Expected "port" to be a number or null.')
    }
    const origins = record.origins === undefined ? [] : asOptionalStringArray(record.origins)
    if (!origins) {
        throw new ApiSchemaError(endpoint, 'Expected "origins" to be an array of strings.')
    }
    return {
        enabled: record.enabled,
        active: record.active,
        port: record.port ?? null,
        display_name: asOptionalString(record.display_name) ?? '',
        cert_sha256: asOptionalNullableString(record.cert_sha256) ?? null,
        origins,
        error: asOptionalNullableString(record.error) ?? null,
    }
}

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
        throw new Error('That does not look like a Spark invite. Paste the full invite starting with "spark-invite-v1:".')
    }
    const encoded = trimmed.slice(INVITE_PREFIX.length)
    if (!encoded || !/^[A-Za-z0-9_-]+$/.test(encoded) || encoded.length % 4 === 1) {
        throw new Error('That invite is incomplete or malformed. Ask the other machine for a fresh invite.')
    }
    let decoded: unknown
    try {
        const padded = encoded.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (encoded.length % 4)) % 4)
        const binary = atob(padded)
        const bytes = Uint8Array.from(binary, (char) => char.charCodeAt(0))
        const jsonText = new TextDecoder('utf-8', { fatal: true }).decode(bytes)
        decoded = JSON.parse(jsonText) as unknown
    } catch {
        throw new Error('That invite is incomplete or malformed. Ask the other machine for a fresh invite.')
    }
    const record = asUnknownRecord(decoded)
    if (!record) {
        throw new Error('That invite is malformed. Ask the other machine for a fresh invite.')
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

function parsePeerTokens(payload: unknown, endpoint: string): PeerToken[] {
    const record = expectObjectRecord(payload, endpoint)
    const items = Array.isArray(record.tokens) ? record.tokens : []
    return items.map((item) => {
        const row = expectObjectRecord(item, endpoint)
        return {
            token_id: expectString(row.token_id, endpoint, 'token_id'),
            label: asOptionalString(row.label) ?? '',
            created_at: asOptionalString(row.created_at) ?? '',
            revoked_at: asOptionalNullableString(row.revoked_at) ?? null,
            is_current: row.is_current === true,
        }
    })
}

/** A peer relays its `GET /workspace/api/projects`: an array of project records. */
function parseLinkProjects(payload: unknown, endpoint: string): string[] {
    if (!Array.isArray(payload)) {
        throw new ApiSchemaError(endpoint, 'Expected an array of projects.')
    }
    return payload.map((item) => expectString(expectObjectRecord(item, endpoint).project_path, endpoint, 'project_path'))
}

function parseOptions(value: unknown): DelegationQuestionOption[] | undefined {
    if (!Array.isArray(value)) return undefined
    const options: DelegationQuestionOption[] = []
    for (const item of value) {
        const record = asUnknownRecord(item)
        const label = asOptionalString(record?.label) ?? asOptionalString(record?.value)
        if (!label) continue
        options.push({
            label,
            value: asOptionalString(record?.value),
            description: asOptionalString(record?.description),
        })
    }
    return options.length > 0 ? options : undefined
}

function parseQuestions(value: unknown): DelegationQuestion[] {
    if (!Array.isArray(value)) return []
    const questions: DelegationQuestion[] = []
    for (const item of value) {
        const record = asUnknownRecord(item)
        const question_id = asOptionalString(record?.question_id)
        if (!question_id) continue
        const subQuestions = Array.isArray(record?.questions)
            ? record.questions
                .map((entry) => asUnknownRecord(entry))
                .filter((entry): entry is Record<string, unknown> => Boolean(entry && typeof entry.id === 'string'))
                .map((entry) => ({
                    id: String(entry.id),
                    header: asOptionalString(entry.header),
                    question: asOptionalString(entry.question) ?? String(entry.id),
                    question_type: asOptionalString(entry.question_type),
                    options: parseOptions(entry.options),
                    allow_other: (entry.allow_other ?? entry.isOther) === true,
                    is_secret: (entry.is_secret ?? entry.isSecret) === true,
                }))
            : undefined
        questions.push({
            question_id,
            prompt: asOptionalString(record?.prompt) ?? asOptionalString(record?.text),
            origin: asOptionalString(record?.origin),
            question_type: asOptionalString(record?.question_type),
            options: parseOptions(record?.options),
            questions: subQuestions && subQuestions.length > 0 ? subQuestions : undefined,
            form: parseFormQuestion(record?.form) ?? undefined,
            run_id: asOptionalString(record?.run_id),
            node_id: asOptionalString(record?.node_id),
            flow_name: asOptionalString(record?.flow_name),
        })
    }
    return questions
}

function parseDelegation(payload: unknown, endpoint: string): DelegationOut {
    const row = expectObjectRecord(payload, endpoint)
    const lastRecord = asUnknownRecord(row.last_state)
    const last_state: DelegationLastState | null = lastRecord
        ? {
            phase: asOptionalString(lastRecord.phase),
            status: asOptionalString(lastRecord.status),
            target_kind: asOptionalString(lastRecord.target_kind),
            target_id: asOptionalString(lastRecord.target_id),
            questions: parseQuestions(lastRecord.questions),
        }
        : null
    return {
        delegation_id: expectString(row.delegation_id, endpoint, 'delegation_id'),
        environment_id: expectString(row.environment_id, endpoint, 'environment_id'),
        project_path: asOptionalString(row.project_path) ?? '',
        kind: asOptionalString(row.kind) ?? '',
        request_key: asOptionalString(row.request_key) ?? '',
        phase: asOptionalString(row.phase) ?? 'created',
        target_id: asOptionalNullableString(row.target_id) ?? null,
        paused: asOptionalNullableString(row.paused) ?? null,
        cancel_requested_at: asOptionalNullableString(row.cancel_requested_at) ?? null,
        created_at: asOptionalString(row.created_at) ?? '',
        submitted_at: asOptionalNullableString(row.submitted_at) ?? null,
        updated_at: asOptionalString(row.updated_at) ?? '',
        last_state,
        result: asUnknownRecord(row.result),
    }
}

function parseDelegations(payload: unknown, endpoint: string): DelegationOut[] {
    const record = expectObjectRecord(payload, endpoint)
    const items = Array.isArray(record.delegations) ? record.delegations : []
    return items.map((item) => parseDelegation(item, endpoint))
}

export function fetchLanSharing(): Promise<LanSharingStatus> {
    return fetchJsonWithValidation('/environment/sharing', undefined, 'GET /environment/sharing', parseLanSharingStatus)
}

export async function updateLanSharing(input: { enabled: boolean; confirmed?: boolean; port?: number }): Promise<LanSharingStatus> {
    const invoke = window.__TAURI__?.core?.invoke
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

export function fetchDelegations(filter?: { open?: boolean; paused?: boolean }): Promise<DelegationOut[]> {
    const params = new URLSearchParams()
    if (filter?.open) params.set('open', 'true')
    if (filter?.paused) params.set('paused', 'true')
    const suffix = params.toString() ? `?${params.toString()}` : ''
    return fetchWorkspaceJsonValidated(`/delegations${suffix}`, undefined, 'GET /workspace/api/delegations', parseDelegations)
}

export function cancelDelegation(delegationId: string): Promise<DelegationOut> {
    return fetchWorkspaceJsonValidated(
        `/delegations/${encodeURIComponent(delegationId)}/cancel`,
        { method: 'POST' },
        'POST /workspace/api/delegations/:id/cancel',
        parseDelegation,
    )
}

export function answerDelegationQuestion(delegationId: string, questionId: string, body: DelegationAnswerBody): Promise<void> {
    return fetchWorkspaceJsonValidated(
        `/delegations/${encodeURIComponent(delegationId)}/questions/${encodeURIComponent(questionId)}/answer`,
        {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(body),
        },
        'POST /workspace/api/delegations/:id/questions/:qid/answer',
        () => undefined,
    )
}
