import { type StateCreator } from 'zustand'
import { requestNavigation } from '@/lib/activeEnvironment'
import { isAbsoluteProjectPath, normalizeProjectPath } from '@/lib/projectPaths'
import {
    buildHydrateProjectRegistryTransition,
    buildRegisteredProject,
    buildRegisterProjectTransition,
    buildRemoveProjectTransition,
    buildSetActiveProjectTransition,
} from './projectScopeTransitions'
import {
    DEFAULT_ROUTE_STATE,
    loadRouteState,
    loadSessionViewMode,
    resolveProjectSessionState,
} from './store-helpers'
import type {
    AppState,
    ProjectRegistrationResult,
    RouteState,
    WorkspaceSlice,
} from './store-types'

/**
 * The workspace's state in a fresh environment, open on `route`: the view that environment last
 * showed this session and the route's selections. All of it belongs to one environment.
 */
export const initialWorkspaceState = (route: RouteState = DEFAULT_ROUTE_STATE) => ({
    viewMode: loadSessionViewMode(),
    projectPagePath: route.projectPagePath,
    projectPageSettingsRequest: null,
    settingsCategory: route.settingsCategory,
    activeProjectPath: route.activeProjectPath,
    projectRegistry: {},
    projectSessionsByPath: route.activeProjectPath
        ? { [route.activeProjectPath]: resolveProjectSessionState({}) }
        : {},
    projectRegistrationError: null,
}) satisfies Partial<WorkspaceSlice>

export { requestNavigation }

// Set while the store is applying a server project-registry hydration (bootstrap or live refresh), not a user action.
let hydratingProjectRegistryDepth = 0
/** Whether the store update in progress is hydrating the project registry from the server. */
export const isHydratingProjectRegistry = () => hydratingProjectRegistryDepth > 0

export const createWorkspaceSlice: StateCreator<AppState, [], [], WorkspaceSlice> = (rawSet, get) => {
    // Leaving Board, Settings or a project page can discard unsaved changes, so these
    // transitions ask first. Other views stay mounted and keep their drafts.
    const set = (
        update: Partial<AppState> | ((state: AppState) => Partial<AppState>),
        apply: (commit: () => void) => void = (commit) => commit(),
    ) => {
        const next = typeof update === 'function' ? update(get()) : update
        const proceed = () => apply(() => rawSet((state) => typeof update === 'function' ? update(state) : update))
        const current = get()
        const navigates = (next.projectPagePath !== undefined && next.projectPagePath !== current.projectPagePath)
            || ((current.viewMode === 'settings' || current.viewMode === 'board') && next.viewMode !== undefined && next.viewMode !== current.viewMode)
        if (navigates) requestNavigation(proceed)
        else proceed()
    }
    return ({
    ...initialWorkspaceState(loadRouteState()),
    setViewMode: (mode) => set({ viewMode: mode }),
    openProjectPage: (projectPath, section) => set({
        projectPagePath: projectPath,
        projectPageSettingsRequest: section === 'settings' ? {} : null,
    }),
    setSettingsCategory: (category) => set({ settingsCategory: category }),
    hydrateProjectRegistry: (projects) =>
        set(
            (state) => buildHydrateProjectRegistryTransition(state, projects),
            (commit) => {
                hydratingProjectRegistryDepth += 1
                try {
                    commit()
                } finally {
                    hydratingProjectRegistryDepth -= 1
                }
            },
        ),
    upsertProjectRegistryEntry: (project) =>
        set((state) => {
            const registeredProject = buildRegisteredProject(project)
            if (!registeredProject) {
                return state
            }
            const normalizedPath = registeredProject.directoryPath
            const nextProjectRegistry = {
                ...state.projectRegistry,
                [normalizedPath]: registeredProject,
            }
            const nextProjectSessionStates = {
                ...state.projectSessionsByPath,
                [normalizedPath]: resolveProjectSessionState(
                    {
                        ...state.projectSessionsByPath[normalizedPath],
                        conversationId: typeof project.activeConversationId === 'string'
                            ? project.activeConversationId
                            : state.projectSessionsByPath[normalizedPath]?.conversationId ?? null,
                    },
                ),
            }
            return {
                projectRegistry: nextProjectRegistry,
                projectSessionsByPath: nextProjectSessionStates,
            }
        }),
    removeProject: (directoryPath, nextActiveProjectPath = null) =>
        set((state) => {
            const nextState = buildRemoveProjectTransition(state, directoryPath, nextActiveProjectPath)
            if (!nextState) {
                return state
            }
            return nextState
        }),
    setActiveProjectPath: (projectPath) =>
        set((state) => {
            const nextState = buildSetActiveProjectTransition(state, projectPath)
            if (!nextState) {
                return state
            }
            // Choosing a chat's project shows the chat, not a project page.
            return { ...nextState, projectPagePath: null }
        }),
    registerProject: (directoryPath) => {
        let result: ProjectRegistrationResult = {
            ok: false,
            error: 'Project directory path is required.',
        }
        set((state) => {
            const normalizedPath = normalizeProjectPath(directoryPath)
            if (!normalizedPath) {
                result = {
                    ok: false,
                    error: 'Project directory path is required.',
                }
                return { projectRegistrationError: result.error }
            }
            if (!isAbsoluteProjectPath(normalizedPath)) {
                result = {
                    ok: false,
                    normalizedPath,
                    error: 'Project directory path must be absolute.',
                }
                return { projectRegistrationError: result.error }
            }

            const duplicate = Boolean(state.projectRegistry[normalizedPath])
            if (duplicate) {
                result = {
                    ok: false,
                    normalizedPath,
                    error: `Project already registered: ${normalizedPath}`,
                }
                return { projectRegistrationError: result.error }
            }

            const nextState = buildRegisterProjectTransition(state, normalizedPath)
            result = {
                ok: true,
                normalizedPath,
            }
            return nextState
        })
        return result
    },
    toggleProjectFavorite: (projectPath) =>
        set((state) => {
            const normalizedPath = normalizeProjectPath(projectPath)
            const project = state.projectRegistry[normalizedPath]
            if (!project) {
                return state
            }
            const nextProjectRegistry = {
                ...state.projectRegistry,
                [normalizedPath]: {
                    ...project,
                    isFavorite: !project.isFavorite,
                },
            }
            return {
                projectRegistry: nextProjectRegistry,
            }
        }),
    setProjectRegistrationError: (error) => set({ projectRegistrationError: error }),
    clearProjectRegistrationError: () => set({ projectRegistrationError: null }),
    updateProjectSessionState: (projectPath, patch) =>
        set((state) => {
            const normalizedProjectPath = normalizeProjectPath(projectPath)
            if (!normalizedProjectPath || !isAbsoluteProjectPath(normalizedProjectPath)) {
                return {}
            }
            const nextProjectSessionStates = { ...state.projectSessionsByPath }
            const scoped = resolveProjectSessionState(nextProjectSessionStates[normalizedProjectPath])
            const nextScopedWorkspace = {
                ...scoped,
                ...patch,
            }
            nextProjectSessionStates[normalizedProjectPath] = nextScopedWorkspace
            // A project's draft belongs to its selected chat, so switching chats clears it.
            // Restoring a selection onto a project with none keeps text typed meanwhile.
            const homeSession = state.homeProjectSessionsByPath[normalizedProjectPath]
            const switchesChat = scoped.conversationId !== null && nextScopedWorkspace.conversationId !== scoped.conversationId
            const draftReset = homeSession && switchesChat
                ? {
                    homeProjectSessionsByPath: {
                        ...state.homeProjectSessionsByPath,
                        [normalizedProjectPath]: {
                            ...homeSession,
                            chatDraft: '',
                            pendingConversationTurn: null,
                        },
                    },
                }
                : {}
            return {
                projectSessionsByPath: nextProjectSessionStates,
                ...draftReset,
            }
        }),
})
}
