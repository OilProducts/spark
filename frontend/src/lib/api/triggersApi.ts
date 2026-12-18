import {
    ApiSchemaError,
    asOptionalNullableString,
    asUnknownRecord,
    expectObjectRecord,
    expectString,
} from './shared'
import { fetchWorkspaceJsonValidated } from './apiClient'

export type TriggerSourceType = 'schedule' | 'poll' | 'webhook' | 'flow_event'

export interface TriggerActionResponse {
    mode?: string
    /** Retired legacy target fields preserved on read so legacy definitions can be shown for rebinding. */
    mission_id?: string | null
    role?: string | null
    conversation_id?: string | null
    message?: string | null
    flow_name: string
    static_context?: Record<string, unknown>
}

export interface TriggerStateResponse {
    last_fired_at?: string | null
    last_result?: string | null
    last_error?: string | null
    /** Why the last activation failed; the trigger stays inactive until activated again. */
    activation_error?: string | null
    next_run_at?: string | null
    recent_history: Array<{
        timestamp: string
        status: string
        message: string
        run_id?: string | null
    }>
}

export interface TriggerResponse {
    revision: string
    id: string
    /** The project whose definitions hold the trigger; with `id`, its identity. */
    project_path: string
    name: string
    enabled: boolean
    protected: boolean
    source_type: TriggerSourceType
    created_at: string
    updated_at: string
    action: TriggerActionResponse
    source: Record<string, unknown>
    state: TriggerStateResponse
    webhook_secret?: string | null
}

function parseTriggerStateResponse(value: unknown, endpoint: string): TriggerStateResponse {
    const record = expectObjectRecord(value, endpoint)
    const recentHistory = Array.isArray(record.recent_history)
        ? record.recent_history
            .map((entry) => asUnknownRecord(entry))
            .filter((entry): entry is Record<string, unknown> => entry !== null)
            .filter((entry) => typeof entry.timestamp === 'string' && typeof entry.status === 'string' && typeof entry.message === 'string')
            .map((entry) => ({
                timestamp: String(entry.timestamp),
                status: String(entry.status),
                message: String(entry.message),
                run_id: asOptionalNullableString(entry.run_id),
            }))
        : []
    return {
        last_fired_at: asOptionalNullableString(record.last_fired_at),
        last_result: asOptionalNullableString(record.last_result),
        last_error: asOptionalNullableString(record.last_error),
        activation_error: asOptionalNullableString(record.activation_error),
        next_run_at: asOptionalNullableString(record.next_run_at),
        recent_history: recentHistory,
    }
}

export function parseTriggerResponse(payload: unknown, endpoint = '/workspace/api/triggers'): TriggerResponse {
    const record = expectObjectRecord(payload, endpoint)
    const sourceType = expectString(record.source_type, endpoint, 'source_type')
    if (
        sourceType !== 'schedule'
        && sourceType !== 'poll'
        && sourceType !== 'webhook'
        && sourceType !== 'flow_event'
    ) {
        throw new ApiSchemaError(endpoint, `Unsupported trigger source_type "${sourceType}".`)
    }
    const actionRecord = expectObjectRecord(record.action, endpoint)
    return {
        revision: expectString(record.revision, endpoint, 'revision'),
        id: expectString(record.id, endpoint, 'id'),
        project_path: expectString(record.project_path, endpoint, 'project_path'),
        name: expectString(record.name, endpoint, 'name'),
        enabled: record.enabled === true,
        protected: record.protected === true,
        source_type: sourceType,
        created_at: expectString(record.created_at, endpoint, 'created_at'),
        updated_at: expectString(record.updated_at, endpoint, 'updated_at'),
        action: {
            mode: asOptionalNullableString(actionRecord.mode) ?? 'static',
            mission_id: asOptionalNullableString(actionRecord.mission_id),
            role: asOptionalNullableString(actionRecord.role),
            conversation_id: asOptionalNullableString(actionRecord.conversation_id),
            message: asOptionalNullableString(actionRecord.message),
            // Only a static action launches a flow, so only it must name one.
            flow_name: (actionRecord.mode ?? 'static') === 'static' ? expectString(actionRecord.flow_name, endpoint, 'action.flow_name') : asOptionalNullableString(actionRecord.flow_name) ?? '',
            static_context: asUnknownRecord(actionRecord.static_context) ?? {},
        },
        source: asUnknownRecord(record.source) ?? {},
        state: parseTriggerStateResponse(record.state, endpoint),
        webhook_secret: asOptionalNullableString(record.webhook_secret),
    }
}

export function parseTriggerListResponse(payload: unknown, endpoint = '/workspace/api/triggers'): TriggerResponse[] {
    if (!Array.isArray(payload)) {
        throw new ApiSchemaError(endpoint, 'Expected an array of triggers.')
    }
    return payload.map((entry) => parseTriggerResponse(entry, endpoint))
}

/**
 * A trigger's identity: its project plus its id, since ids are unique only
 * within a project. Selection, drafts and revealed secrets are keyed by it.
 */
export const triggerKey = (trigger: { project_path: string; id: string }) =>
    JSON.stringify([trigger.project_path, trigger.id])

const triggerPath = (projectPath: string, triggerId: string) =>
    `/triggers/${encodeURIComponent(triggerId)}?project_path=${encodeURIComponent(projectPath)}`

/** Every registered project's triggers, or only `projectPath`'s. */
export async function fetchTriggerListValidated(projectPath?: string): Promise<TriggerResponse[]> {
    const query = projectPath ? `?project_path=${encodeURIComponent(projectPath)}` : ''
    return fetchWorkspaceJsonValidated(`/triggers${query}`, undefined, '/workspace/api/triggers', parseTriggerListResponse)
}

/** A definition that cannot run, or a project whose definitions could not be listed. */
export interface TriggerIssueResponse {
    project_path: string
    trigger_id: string | null
    error: string
}

export function parseTriggerIssuesResponse(payload: unknown, endpoint = '/workspace/api/trigger-issues'): TriggerIssueResponse[] {
    if (!Array.isArray(payload)) {
        throw new ApiSchemaError(endpoint, 'Expected an array of trigger issues.')
    }
    return payload.map((entry) => {
        const record = expectObjectRecord(entry, endpoint)
        return {
            project_path: expectString(record.project_path, endpoint, 'project_path'),
            trigger_id: asOptionalNullableString(record.trigger_id) ?? null,
            error: expectString(record.error, endpoint, 'error'),
        }
    })
}

/** The definitions the trigger list cannot show, because they cannot run. */
export async function fetchTriggerIssuesValidated(): Promise<TriggerIssueResponse[]> {
    return fetchWorkspaceJsonValidated('/trigger-issues', undefined, '/workspace/api/trigger-issues', parseTriggerIssuesResponse)
}

export async function createTriggerValidated(payload: {
    project_path: string
    name: string
    enabled: boolean
    source_type: TriggerSourceType
    action: Record<string, unknown>
    source: Record<string, unknown>
}): Promise<TriggerResponse> {
    return fetchWorkspaceJsonValidated(
        '/triggers',
        {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        },
        '/workspace/api/triggers',
        parseTriggerResponse,
    )
}

export async function updateTriggerValidated(
    projectPath: string,
    triggerId: string,
    payload: {
        expected_revision: string
        name?: string
        enabled?: boolean
        action?: Record<string, unknown>
        source?: Record<string, unknown>
        regenerate_webhook_secret?: boolean
    },
): Promise<TriggerResponse> {
    return fetchWorkspaceJsonValidated(
        triggerPath(projectPath, triggerId),
        {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        },
        '/workspace/api/triggers/{id}',
        parseTriggerResponse,
    )
}

export async function deleteTriggerValidated(
    projectPath: string,
    triggerId: string,
    expectedRevision: string,
): Promise<{ status: 'deleted'; id: string }> {
    return fetchWorkspaceJsonValidated(
        `${triggerPath(projectPath, triggerId)}&expected_revision=${encodeURIComponent(expectedRevision)}`,
        {
            method: 'DELETE',
        },
        '/workspace/api/triggers/{id}',
        (payload, endpoint) => {
            const record = expectObjectRecord(payload, endpoint)
            return {
                status: expectString(record.status, endpoint, 'status') === 'deleted' ? 'deleted' : 'deleted',
                id: expectString(record.id, endpoint, 'id'),
            }
        },
    )
}
