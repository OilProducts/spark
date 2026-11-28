import type { DiagnosticEntry } from '@/state/store-types'
import { fetchSpark, UNREACHABLE_MESSAGE } from '../fetchSpark'

export { fetchSpark }

type UnknownRecord = Record<string, unknown>

export class ApiSchemaError extends Error {
    endpoint: string

    constructor(endpoint: string, message: string) {
        super(`${endpoint}: ${message}`)
        this.name = 'ApiSchemaError'
        this.endpoint = endpoint
    }
}

export class ApiHttpError extends Error {
    endpoint: string
    status: number
    detail: string | null
    /** The error's JSON body, for callers that read more than its reason. */
    payload: unknown

    constructor(endpoint: string, status: number, detail: string | null, payload: unknown = null) {
        // People read the message: the server's reason when it gives one; the endpoint stays on the error.
        // A proxy's 502-504 means Spark itself didn't answer.
        super(detail ? detail.charAt(0).toUpperCase() + detail.slice(1)
            : status >= 502 && status <= 504 ? UNREACHABLE_MESSAGE
            : `Spark couldn’t complete the request (HTTP ${status}).`)
        this.name = 'ApiHttpError'
        this.endpoint = endpoint
        this.status = status
        this.detail = detail
        this.payload = payload
    }
}

export function expectObjectRecord(value: unknown, endpoint: string): UnknownRecord {
    if (!value || typeof value !== 'object' || Array.isArray(value)) {
        throw new ApiSchemaError(endpoint, 'Expected object response payload.')
    }
    return value as UnknownRecord
}

export function expectString(value: unknown, endpoint: string, fieldName: string): string {
    if (typeof value !== 'string') {
        throw new ApiSchemaError(endpoint, `Expected "${fieldName}" to be a string.`)
    }
    return value
}

export function asOptionalString(value: unknown): string | undefined {
    if (typeof value !== 'string') {
        return undefined
    }
    return value
}

export function asOptionalNullableString(value: unknown): string | null | undefined {
    if (value === null) {
        return null
    }
    return asOptionalString(value)
}

export function asStringRecord(value: unknown): Record<string, string> | undefined {
    if (!value || typeof value !== 'object' || Array.isArray(value)) {
        return undefined
    }
    const nextRecord: Record<string, string> = {}
    Object.entries(value as UnknownRecord).forEach(([key, entryValue]) => {
        if (typeof entryValue === 'string') {
            nextRecord[key] = entryValue
        }
    })
    return nextRecord
}

export function asOptionalStringArray(value: unknown): string[] | undefined {
    if (!Array.isArray(value)) {
        return undefined
    }
    if (!value.every((entry) => typeof entry === 'string')) {
        return undefined
    }
    return [...value]
}

export function asUnknownRecord(value: unknown): Record<string, unknown> | null {
    if (!value || typeof value !== 'object' || Array.isArray(value)) {
        return null
    }
    return value as Record<string, unknown>
}

export function parseDiagnosticEntry(value: unknown, endpoint: string): DiagnosticEntry | null {
    const record = asUnknownRecord(value)
    if (!record) {
        return null
    }
    const severity = typeof record.severity === 'string' ? record.severity : null
    const message = typeof record.message === 'string' ? record.message : null
    const ruleId = typeof record.rule_id === 'string'
        ? record.rule_id
        : typeof record.rule === 'string'
            ? record.rule
            : null
    if (!severity || !message || !ruleId) {
        return null
    }
    if (severity !== 'error' && severity !== 'warning' && severity !== 'info') {
        throw new ApiSchemaError(endpoint, `Expected diagnostic severity to be error|warning|info; got "${severity}".`)
    }
    const edgeRaw = record.edge
    const edge = Array.isArray(edgeRaw)
        && edgeRaw.length === 2
        && typeof edgeRaw[0] === 'string'
        && typeof edgeRaw[1] === 'string'
        ? [edgeRaw[0], edgeRaw[1]] as [string, string]
        : undefined
    return {
        rule_id: ruleId,
        severity,
        message,
        line: typeof record.line === 'number' ? record.line : undefined,
        node_id: typeof record.node_id === 'string'
            ? record.node_id
            : typeof record.node === 'string'
                ? record.node
                : undefined,
        node_label: typeof record.node_label === 'string' ? record.node_label : undefined,
        edge,
        decision: typeof record.decision === 'string' ? record.decision : undefined,
        fix: typeof record.fix === 'string' ? record.fix : undefined,
    }
}

export function parseDiagnosticList(value: unknown, endpoint: string, fieldName: string): DiagnosticEntry[] | undefined {
    if (value === undefined) {
        return undefined
    }
    if (!Array.isArray(value)) {
        throw new ApiSchemaError(endpoint, `Expected "${fieldName}" to be an array when present.`)
    }
    return value
        .map((entry) => parseDiagnosticEntry(entry, endpoint))
        .filter((entry): entry is DiagnosticEntry => entry !== null)
}

export function parseHttpErrorDetail(payload: unknown): string | null {
    const record = asUnknownRecord(payload)
    if (!record) {
        return null
    }
    if (typeof record.error === 'string' && record.error.trim().length > 0) {
        return record.error.trim()
    }
    if (typeof record.detail === 'string' && record.detail.trim().length > 0) {
        return record.detail.trim()
    }
    const detailRecord = asUnknownRecord(record.detail)
    if (detailRecord && typeof detailRecord.error === 'string' && detailRecord.error.trim().length > 0) {
        return detailRecord.error.trim()
    }
    return null
}

export async function parseJsonPayload(response: Response, endpoint: string): Promise<unknown> {
    try {
        return await response.json()
    } catch {
        throw new ApiSchemaError(endpoint, 'Expected JSON response body.')
    }
}

export async function extractHttpError(response: Response, endpoint: string): Promise<ApiHttpError> {
    let detail: string | null = null
    let payload: unknown = null
    try {
        const bodyText = await response.text()
        if (bodyText.trim().length > 0) {
            try {
                payload = JSON.parse(bodyText) as unknown
                detail = parseHttpErrorDetail(payload)
            } catch {
                // A proxy's plain-text gateway error ("Error: connect ECONNREFUSED") isn't Spark's reason.
                detail = response.status >= 502 && response.status <= 504 ? null : bodyText.trim()
            }
        }
    } catch {
        detail = null
    }
    return new ApiHttpError(endpoint, response.status, detail, payload)
}

export async function fetchJsonWithValidation<T>(
    url: string,
    init: RequestInit | undefined,
    endpoint: string,
    parser: (payload: unknown, endpoint: string) => T,
): Promise<T> {
    const response = await fetchSpark(url, init)
    if (!response.ok) {
        throw await extractHttpError(response, endpoint)
    }
    const payload = await parseJsonPayload(response, endpoint)
    return parser(payload, endpoint)
}

export async function fetchTextWithValidation<T>(
    url: string,
    init: RequestInit | undefined,
    endpoint: string,
    parser: (payload: unknown, endpoint: string) => T,
): Promise<T> {
    const response = await fetchSpark(url, init)
    if (!response.ok) {
        throw await extractHttpError(response, endpoint)
    }
    const payload = await response.text()
    return parser(payload, endpoint)
}

export { isAbortError } from '../abortError'

export function parseSettingsFeedback(record: Record<string, unknown>, endpoint: string): { sources?: Record<string, string>; validation_errors?: string[] } {
    const sources = record.sources == null ? undefined : Object.fromEntries(Object.entries(expectObjectRecord(record.sources, endpoint))
        .map(([key, value]) => [key, expectString(value, endpoint, 'sources')]))
    if (record.validation_errors != null && !Array.isArray(record.validation_errors)) throw new ApiSchemaError(endpoint, 'Expected validation errors.')
    return { sources, validation_errors: (record.validation_errors as unknown[] | undefined)?.map((value) => expectString(value, endpoint, 'validation_errors')) }
}

// Malformed field shapes require an explicit replacement draft, followed by Save.
// The server still returns the original stored section and never invents an effective value.
export function parseRepairableStored<T>(record: Record<string, unknown>, parse: (value: unknown) => T): { stored: T | null; repair_defaults?: T | null } {
    try { return { stored: record.stored == null ? null : parse(record.stored) } }
    catch (error) {
        if (!(error instanceof ApiSchemaError) || !Array.isArray(record.validation_errors) || !record.validation_errors.length || record.repair_defaults === undefined) throw error
        return { stored: null, repair_defaults: record.repair_defaults === null ? null : parse(record.repair_defaults) }
    }
}
