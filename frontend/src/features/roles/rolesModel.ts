import type { ModelSettings } from '@/lib/api/settingsApi'
import { workspaceUrl } from '@/lib/api/apiClient'
import { fetchSpark } from '@/lib/fetchSpark'
import { runHasEnded } from '@/features/runs/model/shared'
export type DefinitionLayer = 'bundled' | 'user' | 'user_copy' | 'project' | 'project_copy'
export type DefinitionKind = 'flow' | 'role' | 'model_profile'
export type InboxEvent = { seq: number; id: string; at: string; kind: string; source: string; payload?: unknown }
/** A started role's record and its newest inbox events. */
export type LiveRole = {
    name: string
    title: string
    state: 'idle' | 'working' | 'stopped'
    conversation_id: string
    /** Present once the role's conversation exists. */
    conversation_handle?: string | null
    budget: { concurrent_runs: number }
    runs: { run_id: string; status: string }[]
    remote_missions?: { finished: boolean }[]
    recent_events: InboxEvent[]
}
export type DefinitionItem = {
    kind: DefinitionKind
    name: string
    layer: DefinitionLayer
    path: string
    title?: string
    description?: string
    /** The chosen model profile's own defaults or its file error. */
    settings?: ModelSettings
    error?: string
    /** A role file that declares `standing: true`. */
    standing?: boolean
    /** The started role, or null. */
    live?: LiveRole | null
}
export type DefinitionList = { items: DefinitionItem[] }
export type DefinitionFile = { name: string; content: string }
export type RoleFileDetail = DefinitionItem & { files: DefinitionFile[]; bundled_diff: string | null }


async function workspaceRequest<T>(route: string, project: string, params: Record<string, string> = {}, init?: RequestInit): Promise<T> {
    const query = new URLSearchParams({ project_path: project, ...params })
    const response = await fetchSpark(workspaceUrl(`${route}?${query}`), init)
    const value = await response.json().catch(() => ({}))
    if (!response.ok) throw new Error(value.detail || `Request failed (${response.status})`)
    return value as T
}

const rolePath = (role: string, rest: string) => `/roles/${encodeURIComponent(role)}/${rest}`

/** The project's definitions by layer. */
export const fetchDefinitions = (project: string) => workspaceRequest<DefinitionList>('/definitions', project)

export const fetchModelProfiles = (project: string) => workspaceRequest<DefinitionItem[]>('/model-profiles', project)

/** A role's winning file and, when shadowing a bundled file, its diff from bundled. */
export const fetchRoleFile = (project: string, role: string) => workspaceRequest<RoleFileDetail>(rolePath(role, 'file'), project)

/** A role's memory files, or one file's text. */
export function fetchRoleMemory<T>(project: string, role: string, file?: string): Promise<T> {
    return workspaceRequest<T>(rolePath(role, 'memory'), project, file === undefined ? {} : { file })
}

/** Starts a standing role, creating its conversation if it has none. */
export const startRole = (project: string, role: string) =>
    workspaceRequest<{ conversation_id: string }>(rolePath(role, 'start'), project, {}, { method: 'POST' })

/** What a role's row and detail offer: open its conversation, start it, or nothing. */
export function roleAction(item: Pick<DefinitionItem, 'standing' | 'live'>): 'open' | 'start' | null {
    if (item.live?.conversation_handle) return 'open'
    return item.standing ? 'start' : null
}

/** Flow and role files are markdown under YAML frontmatter; show the frontmatter as a YAML block. */
export function renderableMarkdown(text: string): string {
    const { yaml, body } = splitFrontmatter(text)
    return yaml === null ? text : `\`\`\`yaml\n${yaml}\n\`\`\`\n\n${body}`
}

function splitFrontmatter(text: string): { yaml: string | null; body: string } {
    const match = /^---\r?\n([\s\S]*?)\r?\n---\r?\n?/.exec(text)
    return match ? { yaml: match[1], body: text.slice(match[0].length) } : { yaml: null, body: text }
}

/** A file's top-level frontmatter keys and their values, and the markdown body. */
export function frontmatterFields(text: string): { fields: [string, string][]; body: string } {
    const { yaml, body } = splitFrontmatter(text)
    const fields: [string, string][] = []
    // ponytail: top-level `key: value` lines; a nested value (budget, execution) is kept as its indented text.
    for (const line of (yaml ?? '').split(/\r?\n/)) {
        const field = /^([\w-]+):\s*(.*)$/.exec(line)
        if (field) fields.push([field[1], field[2]])
        else if (fields.length && line.trim()) fields[fields.length - 1][1] += `${fields[fields.length - 1][1] ? '\n' : ''}${line.trim()}`
    }
    return { fields, body }
}

/** An item's origin when it is not bundled only: project, user, or a copy shadowing a lower layer. */
export function definitionBadges(item: Pick<DefinitionItem, 'layer'>): string[] {
    if (item.layer === 'project') return ['project']
    if (item.layer === 'user') return ['user']
    if (item.layer === 'user_copy' || item.layer === 'project_copy') return ['customized']
    return []
}

/** "2/4 concurrent": current usage against the role's limit. */
export function budgetLine(role: LiveRole): string {
    const running = role.runs.filter((run) => !runHasEnded(run.status)).length
    const missions = role.remote_missions?.filter(child => !child.finished).length ?? 0
    return `${running + missions}/${role.budget.concurrent_runs} concurrent`
}
