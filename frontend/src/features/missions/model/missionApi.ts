import { workspaceUrl } from '@/lib/api/apiClient'
import { ApiSchemaError, expectObjectRecord, extractHttpError, fetchJsonWithValidation, fetchSpark } from '@/lib/api/shared'

export type Budget = { concurrent_runs: number; total_runs: number }
export type Fields = { title: string; description: string; archived: boolean; budget?: Budget; playbook?: string | null }
export type Playbook = { name: string; title: string; description: string; text?: string }
export type Status = 'draft' | 'running' | 'needs_you' | 'closed'
export type RemoteMission = { id: string; project_path: string; title: string; status: string; finished: boolean; environment_id: string; environment_label?: string | null }
export type RosterEntry = { environment_id?: string; environment_label?: string; run_id: string; flow_name: string; summary: string; launched_at: string; status: string }
export type Mission = {
    id: string; project_path: string; source_conversation_id?: string | null; revision: number; created_at?: string; updated_at?: string; fields: Fields; activity: { revision: number; actor: string; at: string; note: string; before?: Fields; after?: Fields }[]
    wait_reason?: string | null; waiting?: boolean
    status?: Status; conversation_id?: string | null; runs?: RosterEntry[]; remote_missions?: RemoteMission[]; cursor?: number; event_seq?: number
    closed?: { status: 'done' | 'failed' | 'canceled'; reason: string; at: string; actor?: string } | null; started_at?: string | null
    /** The playbook as it was on Start. */
    playbook?: Playbook | null
    /** The run question a Needs you mission waits on, as the run asked it. */
    question?: unknown
}
export type Board = { missions: Mission[] }

export class MissionConflict extends Error {}

/** Reads with no body; posts to `action` routes; creates without an id; otherwise patches. An empty project reads every project's missions. */
export async function request<T>(project: string, id = '', body?: unknown, action = ''): Promise<T> {
    const method = body === undefined ? undefined : action || !id ? 'POST' : 'PATCH'
    const query = project ? `${action.includes('?') ? '&' : '?'}project_path=${encodeURIComponent(project)}` : ''
    const response = await fetchSpark(workspaceUrl(`/missions${id ? `/${encodeURIComponent(id)}` : ''}${action}${query}`), method ? { method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) } : undefined)
    if (response.status === 409) {
        const value = await response.json().catch(() => null) as { detail?: string } | null
        throw new MissionConflict((action && value?.detail) || 'This mission changed on the server. Your edits are preserved. Refresh and reconcile the latest revision before saving.')
    }
    // Spark's reason when it gives one; a proxy's plain-text error page reads as Spark being unreachable.
    if (!response.ok) throw await extractHttpError(response, '/workspace/api/missions')
    return await response.json() as T
}

/** The playbooks a project's missions can pick. */
export function fetchPlaybooks(project: string): Promise<Playbook[]> {
    return fetchJsonWithValidation(workspaceUrl(`/playbooks?project_path=${encodeURIComponent(project)}`), undefined, '/workspace/api/playbooks', (payload, endpoint) => {
        if (!Array.isArray(payload)) throw new ApiSchemaError(endpoint, 'Expected a playbook list.')
        return payload.map((entry) => expectObjectRecord(entry, endpoint) as Playbook)
    })
}

/** One playbook with its current text. */
export function fetchPlaybook(project: string, name: string): Promise<Playbook> {
    return fetchJsonWithValidation(workspaceUrl(`/playbooks/${encodeURIComponent(name)}?project_path=${encodeURIComponent(project)}`), undefined, '/workspace/api/playbooks/{name}', (payload, endpoint) => expectObjectRecord(payload, endpoint) as Playbook)
}
