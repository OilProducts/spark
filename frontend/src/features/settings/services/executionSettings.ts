import { fetchWorkspaceJsonValidated } from '@/lib/api/apiClient'
export { fetchProjectChatModelsValidated as fetchHarnessCatalog, type HarnessSetupStatus, type ProjectChatModelCapability, type ProjectChatModelProviderStatusResponse, type ProjectChatModelsResponse } from '@/lib/api/projectsApi'
import { parseRepairableStored, parseSettingsFeedback, ApiSchemaError, expectObjectRecord, expectString } from '@/lib/api/shared'

export interface NativeAgentSettings {
    codex_binary?: string | null
    codex_runtime_root?: string | null
    codex_seed_dir?: string | null
    claude_binary?: string | null
    claude_config_dir?: string | null
    claude_permission_mode?: string | null
    codex_jsonrpc_trace?: boolean | null
    agent_trace?: boolean | null
}
export interface AgentSettings {
    native?: NativeAgentSettings
    environment_inheritance?: 'inherit_all' | 'inherit_none' | 'inherit_core_only'
}
/** Stands in for a saved environment value; saving it back keeps the value. */
export const HIDDEN_ENV_VALUE = 'spark-hidden-value'
export type EnvTemplate = { text: string } | { json: unknown }
export interface AcpHarnessRegistration {
    name: string
    executable: string
    args?: string[]
    env?: Record<string, string>
    permission_policy?: 'allow' | 'deny'
    system_instructions?: { env?: Record<string, EnvTemplate>; args?: string[]; config?: Record<string, string> } | null
}
/** A stored registration as written, which may be incomplete when `error` says why it cannot be used. */
export interface AcpHarnessEntry { registration: Partial<AcpHarnessRegistration>; error: string | null }
export interface DetectedAcpHarness { id: string; name: string; executable: string; args: string[] }
export interface AgentSettingsView { revision: string; stored: AgentSettings | null; repair_defaults?: AgentSettings | null; effective: AgentSettings | null; active_startup?: NativeAgentSettings; sources?: Record<string, string>; validation_errors?: string[]; acp_harnesses?: Record<string, AcpHarnessEntry>; detected_acp_harnesses?: DetectedAcpHarness[] }
function parseAgents(payload: unknown, endpoint: string): AgentSettingsView {
    const view = expectObjectRecord(expectObjectRecord(payload, endpoint).agents, endpoint)
    const parse = (value: unknown): AgentSettings => {
        const fields = expectObjectRecord(value, endpoint)
        if (fields.native != null) {
            const native = expectObjectRecord(fields.native, endpoint)
            for (const key of ['codex_binary', 'codex_runtime_root', 'codex_seed_dir', 'claude_binary', 'claude_config_dir', 'claude_permission_mode']) {
                if (native[key] != null && typeof native[key] !== 'string') throw new ApiSchemaError(endpoint, `Invalid ${key}.`)
            }
            for (const key of ['codex_jsonrpc_trace', 'agent_trace']) {
                if (native[key] != null && typeof native[key] !== 'boolean') throw new ApiSchemaError(endpoint, `Invalid ${key}.`)
            }
        }
        if (fields.environment_inheritance != null && !['inherit_all', 'inherit_none', 'inherit_core_only'].includes(String(fields.environment_inheritance))) throw new ApiSchemaError(endpoint, 'Invalid environment inheritance.')
        return fields as unknown as AgentSettings
    }
    const startup = view.active_startup == null ? undefined : expectObjectRecord(view.active_startup, endpoint)
    const active_startup = startup && Object.fromEntries(['codex_runtime_root', 'codex_seed_dir', 'claude_config_dir']
        .map((key) => [key, startup[key] == null ? null : expectString(startup[key], endpoint, key)]))
    const acp_harnesses = Object.fromEntries(Object.entries(expectObjectRecord(view.acp_harnesses ?? {}, endpoint)).map(([id, entry]) => {
        const fields = expectObjectRecord(entry, endpoint)
        return [id, { registration: expectObjectRecord(fields.registration ?? {}, endpoint) as Partial<AcpHarnessRegistration>, error: fields.error == null ? null : expectString(fields.error, endpoint, 'error') }]
    }))
    const detected_acp_harnesses = Array.isArray(view.detected_acp_harnesses) ? view.detected_acp_harnesses.map((entry) => {
        const fields = expectObjectRecord(entry, endpoint)
        const args = Array.isArray(fields.args) ? fields.args.map((arg) => expectString(arg, endpoint, 'args')) : []
        return { id: expectString(fields.id, endpoint, 'id'), name: expectString(fields.name, endpoint, 'name'), executable: expectString(fields.executable, endpoint, 'executable'), args }
    }) : []
    return { revision: expectString(view.revision, endpoint, 'revision'), ...parseRepairableStored(view, parse), active_startup, effective: view.effective == null ? null : parse(view.effective), ...parseSettingsFeedback(view, endpoint), acp_harnesses, detected_acp_harnesses }
}
export function fetchAgentSettings(): Promise<AgentSettingsView> {
    return fetchWorkspaceJsonValidated('/settings', undefined, '/workspace/api/settings', parseAgents)
}
export function saveAgentSettings(revision: string, value: AgentSettings): Promise<AgentSettingsView> {
    return fetchWorkspaceJsonValidated('/settings', { method: 'PATCH', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ expected_revision: revision, section: 'agents', value }) }, '/workspace/api/settings', parseAgents)
}

/** Adds or replaces the ACP harness `id`, or removes it when `registration` is null. */
export function saveAcpHarness(revision: string, id: string, registration: AcpHarnessRegistration | null): Promise<AgentSettingsView> {
    return fetchWorkspaceJsonValidated('/settings', { method: 'PATCH', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ expected_revision: revision, section: 'acp_harness', value: { id, registration } }) }, '/workspace/api/settings', parseAgents)
}

/** Stops the sign-in in progress for ACP harness `id`. */
export function cancelAcpSignIn(id: string): Promise<unknown> {
    return fetchWorkspaceJsonValidated(`/projects/acp-sign-in?harness_id=${encodeURIComponent(id)}`, { method: 'DELETE' }, '/workspace/api/projects/acp-sign-in', (payload) => payload)
}

/** Signs in to ACP harness `id` with a method it offered, waiting while the user finishes; what its check then found. */
export function signInAcpHarness(id: string, methodId: string): Promise<{ setup_status: string; error: string | null }> {
    return fetchWorkspaceJsonValidated('/projects/acp-sign-in', { method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ harness_id: id, method_id: methodId }) }, '/workspace/api/projects/acp-sign-in', (payload, endpoint) => {
        const result = expectObjectRecord(payload, endpoint)
        return { setup_status: expectString(result.setup_status, endpoint, 'setup_status'), error: result.error == null ? null : expectString(result.error, endpoint, 'error') }
    })
}
