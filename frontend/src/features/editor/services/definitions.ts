import type { ModelSettings } from '@/lib/api/settingsApi'
import { workspaceUrl } from '@/lib/api/apiClient'
import { fetchSpark } from '@/lib/fetchSpark'

export type DefinitionLayer = 'bundled' | 'user' | 'user_copy' | 'project' | 'project_copy'
export type DefinitionKind = 'flow' | 'model_profile'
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
}
export type DefinitionList = { items: DefinitionItem[] }

async function workspaceRequest<T>(route: string, project: string): Promise<T> {
    const query = new URLSearchParams({ project_path: project })
    const response = await fetchSpark(workspaceUrl(`${route}?${query}`))
    const value = await response.json().catch(() => ({}))
    if (!response.ok) throw new Error(value.detail || `Request failed (${response.status})`)
    return value as T
}

/** The project's definitions by layer. */
export const fetchDefinitions = (project: string) => workspaceRequest<DefinitionList>('/definitions', project)

export const fetchModelProfiles = (project: string) => workspaceRequest<DefinitionItem[]>('/model-profiles', project)
