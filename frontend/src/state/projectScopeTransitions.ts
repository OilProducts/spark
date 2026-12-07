import { isAbsoluteProjectPath, normalizeProjectPath } from '@/lib/projectPaths'
import { lastUsedProjectPath } from '@/features/projects/model/projectChoices'
import {
    DEFAULT_WORKING_DIRECTORY,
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
    | 'workingDir'
    | 'activeFlow'
    | 'selectedNodeId'
    | 'selectedEdgeId'
    | 'flowMetadata'
    | 'flowMetadataErrors'
    | 'flowMetadataUserEditVersion'
    | 'diagnostics'
    | 'nodeDiagnostics'
    | 'edgeDiagnostics'
    | 'hasValidationErrors'
    | 'saveState'
    | 'saveStateVersion'
    | 'saveErrorMessage'
    | 'saveErrorKind'
    | 'saveErrorProblems'
    | 'runsListSession'
    | 'runDetailSessionsByRunId'
> & Partial<Pick<
    AppState,
    | 'projectPagePath'
    | 'selectedMission'
    | 'selectedRole'
    | 'missionBoard'
    | 'homeConversationCache'
    | 'homeConversationSessionsById'
    | 'homeThreadSummariesStatusByProjectPath'
    | 'homeThreadSummariesErrorByProjectPath'
    | 'homeProjectSessionsByPath'
    | 'homeProjectGitMetadataByPath'
>>

// Server records carry native paths (C:\repo); registry keys are normalized (C:/repo).
// A path belongs to the deepest registered project holding it, so removing /work keeps /work/child's runs.
const pathBelongsToProject = (path: string | null | undefined, projectPath: string, registry: AppState['projectRegistry']) => {
    const normalized = normalizeProjectPath(path ?? '')
    const holds = (root: string) => {
        if (normalized === root) return true
        if (root === '/') return normalized.startsWith('/') && !normalized.startsWith('//')
        return normalized.startsWith(root.endsWith('/') ? root : `${root}/`)
    }
    return holds(projectPath) && !Object.keys(registry).some((other) => other.length > projectPath.length && holds(other))
}

// A run's explicit project owns it, matched exactly: removing C:/work keeps a run started with --project C:\work\child.
// Only a run recorded without a project goes by where it worked.
const runBelongsToProject = (
    run:
        | {
            project_path?: string | null
            working_directory?: string | null
        }
        | null
        | undefined,
    projectPath: string,
    registry: AppState['projectRegistry'],
) => Boolean(run) && (run?.project_path
    ? normalizeProjectPath(run.project_path) === projectPath
    : pathBelongsToProject(run?.working_directory, projectPath, registry))

const pruneRunsSessionsForProjects = (
    state: Pick<AppState, 'runsListSession' | 'runDetailSessionsByRunId' | 'projectRegistry'>,
    removedPaths: string[],
) => {
    const removedPathSet = new Set(removedPaths)
    const removedRunIds = new Set<string>()

    state.runsListSession.runs.forEach((run) => {
        if (removedPaths.some((projectPath) => runBelongsToProject(run, projectPath, state.projectRegistry))) {
            removedRunIds.add(run.run_id)
        }
    })

    Object.entries(state.runDetailSessionsByRunId).forEach(([runId, session]) => {
        if (removedPaths.some((projectPath) => runBelongsToProject(session.record, projectPath, state.projectRegistry))) {
            removedRunIds.add(runId)
        }
    })

    const { selectedRunId, projectFilter } = state.runsListSession
    return {
        runsListSession: {
            ...state.runsListSession,
            runs: state.runsListSession.runs.filter((run) => !removedRunIds.has(run.run_id)),
            selectedRunId: selectedRunId && removedRunIds.has(selectedRunId) ? null : selectedRunId,
            projectFilter: projectFilter && removedPathSet.has(projectFilter) ? null : projectFilter,
        },
        runDetailSessionsByRunId: Object.fromEntries(
            Object.entries(state.runDetailSessionsByRunId).filter(([runId]) => !removedRunIds.has(runId)),
        ),
    }
}

const pruneRemovedProjectsState = (
    state: AppState,
    removedPaths: string[],
    projectSessionsByPath: Record<string, ProjectSessionState>,
) => {
    if (removedPaths.length === 0) {
        return {
            projectSessionsByPath,
            runsListSession: state.runsListSession,
            runDetailSessionsByRunId: state.runDetailSessionsByRunId,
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
        selectedMission: removedPathSet.has(normalizeProjectPath(state.selectedMission?.projectPath ?? ''))
            ? null
            : state.selectedMission,
        selectedRole: state.selectedRole && removedPathSet.has(normalizeProjectPath(state.selectedRole.projectPath))
            ? null
            : state.selectedRole,
        missionBoard: state.missionBoard.filter(
            (mission) => !removedPathSet.has(normalizeProjectPath(mission.project_path)),
        ),
        ...pruneRunsSessionsForProjects(state, removedPaths),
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

// Flows are per project, so the open flow does not survive a project switch.
const preserveEditorSession = (state: AppState, nextActiveProjectPath: string | null) => ({
    activeFlow: nextActiveProjectPath === state.activeProjectPath ? state.activeFlow : null,
    selectedNodeId: state.selectedNodeId,
    selectedEdgeId: state.selectedEdgeId,
    flowMetadata: state.flowMetadata,
    flowMetadataErrors: state.flowMetadataErrors,
    flowMetadataUserEditVersion: state.flowMetadataUserEditVersion,
    diagnostics: state.diagnostics,
    nodeDiagnostics: state.nodeDiagnostics,
    edgeDiagnostics: state.edgeDiagnostics,
    hasValidationErrors: state.hasValidationErrors,
    saveState: state.saveState,
    saveStateVersion: state.saveStateVersion,
    saveErrorMessage: state.saveErrorMessage,
    saveErrorKind: state.saveErrorKind,
    saveErrorProblems: state.saveErrorProblems,
})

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
        ...(typeof project.executionProfileId === 'string' ? { executionProfileId: project.executionProfileId } : {}),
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
            projectPath,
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
    const nextActiveProjectScope = nextActiveProjectPath
        ? resolveProjectSessionState(pruned.projectSessionsByPath[nextActiveProjectPath], nextActiveProjectPath)
        : null
    return {
        ...preserveEditorSession(state, nextActiveProjectPath),
        ...pruned,
        projectRegistry: nextProjectRegistry,
        activeProjectPath: nextActiveProjectPath,
        projectPagePath: state.projectPagePath && nextProjectRegistry[state.projectPagePath] ? state.projectPagePath : null,
        workingDir: nextActiveProjectPath
            ? nextActiveProjectScope?.workingDir || DEFAULT_WORKING_DIRECTORY
            : DEFAULT_WORKING_DIRECTORY,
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
    const nextActiveProjectScope = nextResolvedActiveProjectPath
        ? resolveProjectSessionState(
            pruned.projectSessionsByPath[nextResolvedActiveProjectPath],
            nextResolvedActiveProjectPath,
        )
        : null
    return {
        ...preserveEditorSession(state, nextResolvedActiveProjectPath),
        ...pruned,
        projectRegistry: nextProjectRegistry,
        activeProjectPath: nextResolvedActiveProjectPath,
        projectPagePath: state.projectPagePath === normalizedPath ? null : state.projectPagePath,
        workingDir: nextResolvedActiveProjectPath
            ? nextActiveProjectScope?.workingDir || DEFAULT_WORKING_DIRECTORY
            : DEFAULT_WORKING_DIRECTORY,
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
        ? resolveProjectSessionState(nextProjectSessionStates[nextProjectPath], nextProjectPath)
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
        ...preserveEditorSession(state, nextProjectPath),
        projectRegistry: nextProjectRegistry,
        projectSessionsByPath: nextProjectSessionStates,
        activeProjectPath: nextProjectPath,
        workingDir: nextProjectPath && nextProjectScope ? nextProjectScope.workingDir : DEFAULT_WORKING_DIRECTORY,
        runsListSession: state.runsListSession,
        runDetailSessionsByRunId: state.runDetailSessionsByRunId,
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
        normalizedPath,
    )
    const nextActiveProjectScope = resolveProjectSessionState(
        nextProjectSessionStates[nextActiveProjectPath],
        nextActiveProjectPath,
    )

    return {
        projectRegistry: nextProjectRegistry,
        projectRegistrationError: null,
        activeProjectPath: nextActiveProjectPath,
        projectSessionsByPath: nextProjectSessionStates,
        activeFlow: state.activeFlow,
        workingDir: state.activeProjectPath ? state.workingDir : nextActiveProjectScope.workingDir,
    }
}
