import type { RegisteredProject } from '@/state/store-types'
import { formatProjectPathLabel, normalizeProjectPath } from '@/lib/projectPaths'
import type { ProjectConversationSummary } from './types'

type Registry = Record<string, RegisteredProject>

/** A project's name: Home by its display name, others by their folder. */
export function projectLabel(registry: Registry, projectPath: string | null | undefined): string {
    if (!projectPath) return 'No project'
    return registry[normalizeProjectPath(projectPath)]?.displayName ?? formatProjectPathLabel(projectPath)
}

const lastAccessed = (project: RegisteredProject) => project.lastAccessedAt ?? ''

/** Home first, then the other projects by most recent use. */
export function orderProjects(registry: Registry): RegisteredProject[] {
    return Object.values(registry).sort((left, right) => (
        Number(Boolean(right.isDefault)) - Number(Boolean(left.isDefault))
        || lastAccessed(right).localeCompare(lastAccessed(left))
        || left.directoryPath.localeCompare(right.directoryPath)
    ))
}

/** The project used most recently, or Home when none has been. */
export function lastUsedProjectPath(registry: Registry): string | null {
    const projects = Object.values(registry)
    const used = projects
        .filter((project) => project.lastAccessedAt)
        .sort((left, right) => lastAccessed(right).localeCompare(lastAccessed(left)))[0]
    return (used ?? projects.find((project) => project.isDefault) ?? projects[0])?.directoryPath ?? null
}

/** The project worked in most recently: the last one used, or where the latest run started when that was later. */
export function recentProjectPath(registry: Registry, runs: { project_path?: string | null; started_at?: string | null }[]): string | null {
    const used = lastUsedProjectPath(registry)
    const usedAt = Date.parse(used ? registry[used]?.lastAccessedAt ?? '' : '') || 0
    let latest: { projectPath: string; at: number } | null = null
    for (const run of runs) {
        const at = Date.parse(run.started_at ?? '') || 0
        // A run records the server's native path (C:\repo); the registry key is normalized (C:/repo).
        const projectPath = normalizeProjectPath(run.project_path ?? '')
        if (registry[projectPath] && at > (latest?.at ?? 0)) latest = { projectPath, at }
    }
    return latest && latest.at > usedAt ? latest.projectPath : used
}

/**
 * The project a new chat starts in: the one it came from
 * (such as the chat you were in) when that is still registered, else the last used.
 */
export function defaultProjectChoice(registry: Registry, origin?: string | null): string | null {
    return origin && registry[origin] ? origin : lastUsedProjectPath(registry)
}

export type ChatGroup<Chat> = { project: RegisteredProject; chats: Chat[] }

// A re-registered folder is a new entry in the sidebar.
export const chatProjectKey = (project: RegisteredProject) => JSON.stringify([project.directoryPath, project.createdAt])

// All server timestamps are UTC. Strip the suffix so whole seconds sort
// before fractions of that second, without losing sub-millisecond precision.
function activity(chat: Pick<ProjectConversationSummary, 'created_at' | 'last_user_activity_at'>) {
    return (chat.last_user_activity_at || chat.created_at).replace(/Z$/, '')
}

/** Flatten local descendants under the highest available creator in this project. */
export function groupAgents(chats: ProjectConversationSummary[]) {
    const byId = new Map(chats.map(chat => [chat.conversation_id, chat]))
    const agents = new Map<string, ProjectConversationSummary[]>()
    const roots = chats.filter(chat => {
        let root = chat
        const seen = new Set<string>()
        while (root.created_by_conversation_id) {
            const parent = byId.get(root.created_by_conversation_id)
            if (!parent) break
            if (seen.has(parent.conversation_id)) return true // Malformed cycles must stay reachable.
            seen.add(parent.conversation_id)
            root = parent
        }
        if (root === chat) return true
        const children = agents.get(root.conversation_id) ?? []
        children.push(chat)
        agents.set(root.conversation_id, children)
        return false
    })
    for (const children of agents.values()) {
        children.sort((a, b) => a.created_at.localeCompare(b.created_at) || a.conversation_id.localeCompare(b.conversation_id))
    }
    return { roots, agents }
}

/** Home, pinned projects, then the rest. New registrations lead each custom order. */
export function groupChatsByProject<Chat extends Pick<ProjectConversationSummary, 'conversation_id' | 'created_at' | 'last_user_activity_at'>>(
    registry: Registry,
    chatsByProjectPath: Record<string, Chat[]>,
    order: string[] = [],
): ChatGroup<Chat>[] {
    const rank = new Map(order.map((key, index) => [key, index]))
    return Object.values(registry).sort((left, right) => (
        Number(Boolean(right.isDefault)) - Number(Boolean(left.isDefault))
        || Number(right.isFavorite) - Number(left.isFavorite)
        || (rank.get(chatProjectKey(left)) ?? -1) - (rank.get(chatProjectKey(right)) ?? -1)
        || (right.createdAt ?? '').localeCompare(left.createdAt ?? '')
        || left.directoryPath.localeCompare(right.directoryPath)
    )).map((project) => ({
        project,
        chats: [...(chatsByProjectPath[project.directoryPath] ?? [])]
            .sort((left, right) => activity(right).localeCompare(activity(left))
                || left.conversation_id.localeCompare(right.conversation_id)),
    }))
}

export const isFolderMissing = (project: RegisteredProject | undefined) => project?.folderExists === false

/** True when a trigger targets a path that is not a registered project. */
export function isUnregisteredTarget(registry: Registry, projectPath: string | null | undefined): boolean {
    if (!projectPath) return false
    return !registry[normalizeProjectPath(projectPath)]
}
