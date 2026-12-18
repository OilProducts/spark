import { getActiveEnvironmentId } from '@/lib/activeEnvironment'
import { fetchWorkspaceJsonValidated } from '@/lib/api/apiClient'
import { ApiSchemaError, expectObjectRecord, expectString } from '@/lib/api/shared'
import { getTauriInvoke } from '@/lib/tauri'
import type { Appearance } from '@/lib/theme'
import { randomHexId } from '@/lib/utils'

const ID_KEY = 'spark.client_id'
const validId = (value: string) => /^[A-Za-z0-9_-]{1,80}$/.test(value)

export async function clientIdentity(): Promise<string> {
    const invoke = getTauriInvoke()
    if (invoke) {
        const id = await invoke<string>('desktop_client_identity')
        if (typeof id !== 'string' || !validId(id)) throw new Error('Invalid Desktop client identity.')
        return id
    }
    const stored = localStorage.getItem(ID_KEY)
    if (stored !== null) {
        if (!validId(stored)) throw new Error('Invalid browser client identity in spark.client_id.')
        return stored
    }
    const id = `browser-${randomHexId()}`
    localStorage.setItem(ID_KEY, id)
    return id
}

export interface ClientPreferences {
    chat_project_order?: string[]
    home_sidebar_primary_split_ratio?: number | null
    show_thinking?: boolean | null
    appearance?: Appearance | null
}
export interface ClientPreferencesView {
    client_id: string
    revision: string
    stored: ClientPreferences
    effective: ClientPreferences
}
export function parseClientPreferences(payload: unknown, endpoint: string): ClientPreferencesView {
    const record = expectObjectRecord(expectObjectRecord(payload, endpoint).preferences, endpoint)
    if (record.scope !== 'client') throw new ApiSchemaError(endpoint, 'Expected client scope.')
    const preferences = (value: unknown): ClientPreferences => {
        const fields = expectObjectRecord(value, endpoint)
        if (fields.chat_project_order != null) {
            if (!Array.isArray(fields.chat_project_order) || !fields.chat_project_order.every((key) => typeof key === 'string')) throw new ApiSchemaError(endpoint, 'Invalid chat project order.')
        }
        const ratio = fields.home_sidebar_primary_split_ratio
        if (ratio != null && (typeof ratio !== 'number' || !Number.isFinite(ratio) || ratio < 0 || ratio > 1)) throw new ApiSchemaError(endpoint, 'Invalid home sidebar split.')
        if (fields.show_thinking != null && typeof fields.show_thinking !== 'boolean') throw new ApiSchemaError(endpoint, 'Invalid show_thinking.')
        if (fields.appearance != null && fields.appearance !== 'system' && fields.appearance !== 'light' && fields.appearance !== 'dark') throw new ApiSchemaError(endpoint, 'Invalid appearance.')
        // Keep unknown and historical fields intact when saving a different setting.
        return { ...fields }
    }
    const effective = preferences(record.effective)
    return { client_id: expectString(record.client_id, endpoint, 'client_id'), revision: expectString(record.revision, endpoint, 'revision'),
        stored: preferences(record.stored), effective }
}
// The environment defaults to the active one when called, before any await.
export async function fetchClientPreferences(environmentId = getActiveEnvironmentId()): Promise<ClientPreferencesView> {
    const id = await clientIdentity()
    return fetchWorkspaceJsonValidated(`/settings?client_id=${encodeURIComponent(id)}`, undefined, '/workspace/api/settings', parseClientPreferences, environmentId)
}
export async function saveClientPreferences(view: ClientPreferencesView, preferences: ClientPreferences, environmentId = getActiveEnvironmentId()): Promise<ClientPreferencesView> {
    const result = await fetchWorkspaceJsonValidated('/settings', {
        method: 'PATCH', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ expected_revision: view.revision, section: 'client_preferences', value: { client_id: view.client_id, preferences } }),
    }, '/workspace/api/settings', parseClientPreferences, environmentId)
    // Saved after a switch: the settings shown are another environment's, and didn't change.
    if (getActiveEnvironmentId() === environmentId) window.dispatchEvent(new Event('spark:settings-live-event'))
    return result
}

export function completePreferenceInteraction(patch: Partial<ClientPreferences>) {
    window.dispatchEvent(new CustomEvent('spark:preferences-completed', { detail: patch }))
}
