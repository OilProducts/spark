import type {
    ProjectSessionState,
    RouteState,
    UiDefaults,
    ViewMode,
} from './store-types'
import { getActiveEnvironmentId } from '@/lib/activeEnvironment'
import { isAbsoluteProjectPath, normalizeProjectPath } from '@/lib/projectPaths'

export const DEFAULT_UI_DEFAULTS: UiDefaults = {
    llm_model: '',
    llm_provider: '',
    reasoning_effort: '',
}

export const ROUTE_STATE_STORAGE_KEY = 'spark.ui_route_state'
export const VIEW_MODE_SESSION_KEY = 'spark.ui_view_mode'
const VIEW_MODES: ViewMode[] = ['overview', 'home', 'board', 'triggers', 'settings']

export const DEFAULT_PROJECT_SESSION_STATE: ProjectSessionState = {
    conversationId: null,
}

export const resolveProjectSessionState = (
    workspace: Partial<ProjectSessionState> | undefined,
): ProjectSessionState => {
    return {
        ...DEFAULT_PROJECT_SESSION_STATE,
        ...workspace,
    }
}

export const DEFAULT_ROUTE_STATE: RouteState = {
    activeProjectPath: null,
    projectPagePath: null,
    selectedTriggerId: null,
    settingsCategory: 'models',
}

const asAbsoluteProjectPath = (value: unknown) => {
    const normalized = typeof value === 'string' ? normalizeProjectPath(value) : null
    return normalized && isAbsoluteProjectPath(normalized) ? normalized : null
}

const asId = (value: unknown) => (typeof value === 'string' && value ? value : null)

export const loadRouteState = (): RouteState => {
    if (typeof window === 'undefined') {
        return { ...DEFAULT_ROUTE_STATE }
    }
    try {
        const raw = window.localStorage.getItem(ROUTE_STATE_STORAGE_KEY)
        if (!raw) return { ...DEFAULT_ROUTE_STATE }
        const parsed = JSON.parse(raw) as Partial<Record<keyof RouteState, unknown>>
        return {
            activeProjectPath: asAbsoluteProjectPath(parsed.activeProjectPath),
            projectPagePath: asAbsoluteProjectPath(parsed.projectPagePath),
            selectedTriggerId: asId(parsed.selectedTriggerId),
            settingsCategory: asId(parsed.settingsCategory) ?? DEFAULT_ROUTE_STATE.settingsCategory,
        }
    } catch {
        return { ...DEFAULT_ROUTE_STATE }
    }
}

// Each environment keeps the view it was last on.
const viewModeSessionKey = (environmentId: string | null) => `${VIEW_MODE_SESSION_KEY}:${environmentId ?? 'local'}`

/** Spark opens on the Overview; a reload keeps the view you were on, as does a switch back to an environment. */
export const loadSessionViewMode = (environmentId = getActiveEnvironmentId()): ViewMode => {
    try {
        const mode = window.sessionStorage.getItem(viewModeSessionKey(environmentId)) as ViewMode
        return VIEW_MODES.includes(mode) ? mode : 'overview'
    } catch {
        return 'overview'
    }
}

export const saveSessionViewMode = (mode: ViewMode, environmentId = getActiveEnvironmentId()) => {
    try {
        window.sessionStorage.setItem(viewModeSessionKey(environmentId), mode)
    } catch {
        // Ignore storage failures (private mode, quota, etc.)
    }
}

export const saveRouteState = (state: RouteState) => {
    if (typeof window === 'undefined') return
    try {
        window.localStorage.setItem(ROUTE_STATE_STORAGE_KEY, JSON.stringify(state))
    } catch {
        // Ignore storage failures (private mode, quota, etc.)
    }
}
