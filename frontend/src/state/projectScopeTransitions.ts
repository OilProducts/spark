import { isAbsoluteProjectPath, normalizeProjectPath } from '@/lib/projectPaths'
import { lastUsedProjectPath } from '@/features/projects/model/projectChoices'
import {
    resolveProjectSessionState,
} from './store-helpers'
import type {
    AppState,
    HydratedProjectRecord,
    ProjectSessionState,
    RegisteredProject,
} from './store-types'

type ProjectScopeTransitionState = Pick<
    AppState,
    | 'projectRegistry'
    | 'projectSessionsByPath'
    | 'activeProjectPath'
> & Partial<Pick<
    AppState,
    | 'projectPagePath'
    | 'homeConversationCache'
    | 'homeConversationSessionsById'
    | 'homeThreadSummariesStatusByProjectPath'
    | 'homeThreadSummariesErrorByProjectPath'
    | 'homeProjectSessionsByPath'
    | 'homeProjectGitMetadataByPath'
>>

// Server records carry native paths (C:\repo); registry keys are normalized (C:/repo).
const pruneRemovedProjectsState = (
    state: AppState,
    removedPaths: string[],
    projectSessionsByPath: Record<string, ProjectSessionState>,
) => {
    if (removedPaths.length === 0) {
        return {
            projectSessionsByPath,
        }
    }

    const removedPathSet = new Set(removedPaths)
    const nextProjectSessionStates = { ...projectSessionsByPath }
    const nextHomeProjectSessionsByPath = { ...state.homeProjectSessionsByPath }
    const nextHomeThreadSummariesStatusByProjectPath = { ...state.homeThreadSummariesStatusByProjectPath }
    const nextHomeThreadSummariesErrorByProjectPath = { ...state.homeThreadSummariesErrorByProjectPath }
    const nextHomeProjectGitMetadataByPath = { ...state.homeProjectGitMetadataByPath }
    const nextHomeSummariesByProjectPath = { ...state.homeConversationCache.summariesByProjectPath }
    const removedConversationIds = new Set<string>()

    removedPaths.forEach((removedPath) => {
        delete nextProjectSessionStates[removedPath]
        delete nextHomeProjectSessionsByPath[removedPath]
        delete nextHomeThreadSummariesStatusByProjectPath[removedPath]
        delete nextHomeThreadSummariesErrorByProjectPath[removedPath]
        delete nextHomeProjectGitMetadataByPath[removedPath]
        ;(nextHomeSummariesByProjectPath[removedPath] ?? []).forEach((summary) => {
            removedConversationIds.add(summary.conversation_id)
        })
        delete nextHomeSummariesByProjectPath[removedPath]
    })

    const nextHomeConversationsById = { ...state.homeConversationCache.conversationsById }
    Object.entries(state.homeConversationCache.conversationsById).forEach(([conversationId, conversation]) => {
        if (conversation.scope !== 'run_node' && removedPathSet.has(normalizeProjectPath(conversation.project_path))) {
            removedConversationIds.add(conversationId)
            delete nextHomeConversationsById[conversationId]
        }
    })
    const nextHomeConversationSessionsById = { ...state.homeConversationSessionsById }
    removedConversationIds.forEach((conversationId) => {
        delete nextHomeConversationSessionsById[conversationId]
    })

    return {
        projectSessionsByPath: nextProjectSessionStates,
        homeConversationCache: {
            ...state.homeConversationCache,
            conversationsById: nextHomeConversationsById,
            summariesByProjectPath: nextHomeSummariesByProjectPath,
        },
        homeConversationSessionsById: nextHomeConversationSessionsById,
        homeThreadSummariesStatusByProjectPath: nextHomeThreadSummariesStatusByProjectPath,
        homeThreadSummariesErrorByProjectPath: nextHomeThreadSummariesErrorByProjectPath,
        homeProjectSessionsByPath: nextHomeProjectSessionsByPath,
        homeProjectGitMetadataByPath: nextHomeProjectGitMetadataByPath,
    }
}

export const buildRegisteredProject = (project: HydratedProjectRecord): RegisteredProject | null => {
    const normalizedPath = normalizeProjectPath(project.directoryPath)
    if (!normalizedPath || !isAbsoluteProjectPath(normalizedPath)) {
        return null
    }
    return {
        directoryPath: normalizedPath,
        ...(project.createdAt ? { createdAt: project.createdAt } : {}),
        ...(project.displayName ? { displayName: project.displayName } : {}),
        ...(project.isDefault ? { isDefault: true } : {}),
        ...(project.folderExists === false ? { folderExists: false } : {}),
        isFavorite: project.isFavorite === true,
        lastAccessedAt: typeof project.lastAccessedAt === 'string' ? project.lastAccessedAt : null,
    }
}

const updateProjectSessionRegistry = (
    projectSessionsByPath: Record<string, ProjectSessionState>,
    projectPath: string,
    activeConversationId: string | null | undefined,
) => {
    const existingConversationId = projectSessionsByPath[projectPath]?.conversationId ?? null
    return {
        ...projectSessionsByPath,
        [projectPath]: resolveProjectSessionState(
            {
                ...projectSessionsByPath[projectPath],
                // Preserve an already-selected local chat on background refreshes; seed from server only when unset.
                conversationId:
                    existingConversationId !== null
                        ? existingConversationId
                        : typeof activeConversationId === 'string'
                            ? activeConversationId
                            : null,
            },
        ),
    }
}

export const buildHydrateProjectRegistryTransition = (
    state: AppState,
    projects: HydratedProjectRecord[],
): ProjectScopeTransitionState => {
    const nextProjectRegistry: Record<string, RegisteredProject> = {}
    let nextProjectSessionStates = { ...state.projectSessionsByPath }

    projects.forEach((project) => {
        const registeredProject = buildRegisteredProject(project)
        if (!registeredProject) {
            return
        }
        nextProjectRegistry[registeredProject.directoryPath] = registeredProject
        nextProjectSessionStates = updateProjectSessionRegistry(
            nextProjectSessionStates,
            registeredProject.directoryPath,
            project.activeConversationId,
        )
    })

    const removedPaths = Object.keys(state.projectRegistry).filter(
        (projectPath) => !nextProjectRegistry[projectPath],
    )
    const pruned = pruneRemovedProjectsState(state, removedPaths, nextProjectSessionStates)

    // A fresh session reopens the project used last, on the chat it records as open; else Home.
    const nextActiveProjectPath =
        state.activeProjectPath && nextProjectRegistry[state.activeProjectPath]
            ? state.activeProjectPath
            : lastUsedProjectPath(nextProjectRegistry)
    return {
        ...pruned,
        projectRegistry: nextProjectRegistry,
        activeProjectPath: nextActiveProjectPath,
        projectPagePath: state.projectPagePath && nextProjectRegistry[state.projectPagePath] ? state.projectPagePath : null,
    }
}

export const buildRemoveProjectTransition = (
    state: AppState,
    directoryPath: string,
    nextActiveProjectPath: string | null = null,
): ProjectScopeTransitionState | null => {
    const normalizedPath = normalizeProjectPath(directoryPath)
    if (!normalizedPath || !state.projectRegistry[normalizedPath]) {
        return null
    }

    const nextProjectRegistry = { ...state.projectRegistry }
    delete nextProjectRegistry[normalizedPath]

    const pruned = pruneRemovedProjectsState(state, [normalizedPath], state.projectSessionsByPath)

    const normalizedFallbackPath = nextActiveProjectPath ? normalizeProjectPath(nextActiveProjectPath) : null
    const derivedFallbackPath =
        normalizedFallbackPath && nextProjectRegistry[normalizedFallbackPath]
            ? normalizedFallbackPath
            // Every activation stamps lastAccessedAt, so this is the project used most recently.
            : lastUsedProjectPath(nextProjectRegistry)
    const nextResolvedActiveProjectPath =
        state.activeProjectPath === normalizedPath ? derivedFallbackPath : state.activeProjectPath
    return {
        ...pruned,
        projectRegistry: nextProjectRegistry,
        activeProjectPath: nextResolvedActiveProjectPath,
        projectPagePath: state.projectPagePath === normalizedPath ? null : state.projectPagePath,
    }
}

export const buildSetActiveProjectTransition = (
    state: AppState,
    projectPath: string | null,
): ProjectScopeTransitionState | null => {
    const normalizedProjectPath = typeof projectPath === 'string' ? normalizeProjectPath(projectPath) : null
    if (projectPath !== null && (!normalizedProjectPath || !isAbsoluteProjectPath(normalizedProjectPath))) {
        return null
    }

    const nextProjectPath = normalizedProjectPath
    const nextProjectSessionStates = { ...state.projectSessionsByPath }
    const nextProjectRegistry = { ...state.projectRegistry }
    const nextProjectScope = nextProjectPath
        ? resolveProjectSessionState(nextProjectSessionStates[nextProjectPath])
        : null

    if (nextProjectPath && nextProjectScope) {
        nextProjectSessionStates[nextProjectPath] = nextProjectScope
    }

    if (nextProjectPath && nextProjectRegistry[nextProjectPath]) {
        nextProjectRegistry[nextProjectPath] = {
            ...nextProjectRegistry[nextProjectPath],
            lastAccessedAt: new Date().toISOString(),
        }
    }

    return {
        projectRegistry: nextProjectRegistry,
        projectSessionsByPath: nextProjectSessionStates,
        activeProjectPath: nextProjectPath,
    }
}

export const buildRegisterProjectTransition = (
    state: AppState,
    normalizedPath: string,
) => {
    const nextActiveProjectPath = state.activeProjectPath ?? normalizedPath
    const shouldActivateNewProject = !state.activeProjectPath
    const nowIso = new Date().toISOString()
    const nextProjectSessionStates = { ...state.projectSessionsByPath }
    const nextProjectRegistry = {
        ...state.projectRegistry,
        [normalizedPath]: {
            directoryPath: normalizedPath,
            isFavorite: false,
            createdAt: nowIso,
            lastAccessedAt: shouldActivateNewProject ? nowIso : null,
        },
    }
    nextProjectSessionStates[normalizedPath] = resolveProjectSessionState(
        nextProjectSessionStates[normalizedPath],
    )

    return {
        projectRegistry: nextProjectRegistry,
        projectRegistrationError: null,
        activeProjectPath: nextActiveProjectPath,
        projectSessionsByPath: nextProjectSessionStates,
    }
}
