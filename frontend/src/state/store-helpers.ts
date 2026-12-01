import type {
    DiagnosticEntry,
    FlowDefinitionMetadata,
    FlowMetadataErrors,
    ProjectSessionState,
    RouteState,
    UiDefaults,
    ViewMode,
} from './store-types'
import type { ModelSettings } from '@/lib/api/settingsApi'
import { getActiveEnvironmentId } from '@/lib/activeEnvironment'
import { isAbsoluteProjectPath, normalizeProjectPath } from '@/lib/projectPaths'

export const DEFAULT_UI_DEFAULTS: UiDefaults = {
    llm_model: '',
    llm_provider: '',
    llm_profile: '',
    reasoning_effort: '',
}

/**
 * The model settings a flow's agent steps run with when they set none, resolved as a launch does
 * over `below`, the project's (else the workspace's) effective settings: the flow's harness
 * selection, else below's. Below's controls apply only under the same harness, and a flow naming
 * its own model takes no Service tier from below.
 */
export const flowStepModelDefaults = (flow: FlowDefinitionMetadata, below: ModelSettings | undefined) => {
    const text = (value: unknown) => value == null ? '' : String(value)
    const flowHarness = flow.llm_profile || flow.llm_provider || ''
    // ponytail: harnesses compare by selector text; resolve aliases here if the editor ever writes them.
    const own = !flowHarness || flowHarness === (below?.llm_profile || below?.provider || '') ? below : undefined
    const thinking = flow.thinking || text(own?.thinking)
    return {
        llm_provider: flowHarness ? (flow.llm_profile ? '' : text(flow.llm_provider)) : (below?.llm_profile ? '' : text(below?.provider)),
        llm_profile: flowHarness ? text(flow.llm_profile) : text(below?.llm_profile),
        llm_model: flow.llm_model || text(own?.model),
        reasoning_effort: flow.reasoning_effort || text(own?.reasoning_effort),
        thinking,
        thinking_budget_tokens: thinking === 'budget' ? flow.thinking_budget_tokens || text(own?.thinking_budget_tokens) : '',
        reasoning_mode: flow.reasoning_mode || text(own?.reasoning_mode),
        reasoning_summary: flow.reasoning_summary || text(own?.reasoning_summary),
        service_tier: flow.service_tier || (!flow.llm_model || flow.llm_model === text(own?.model) ? text(own?.service_tier) : ''),
    }
}

export const ROUTE_STATE_STORAGE_KEY = 'spark.ui_route_state'
export const VIEW_MODE_SESSION_KEY = 'spark.ui_view_mode'
const VIEW_MODES: ViewMode[] = ['overview', 'home', 'missions', 'editor', 'triggers', 'settings', 'runs', 'roles']
export const DEFAULT_WORKING_DIRECTORY = './test-app'

export const DEFAULT_PROJECT_SESSION_STATE: ProjectSessionState = {
    workingDir: DEFAULT_WORKING_DIRECTORY,
    conversationId: null,
}

const STRING_GRAPH_ATTR_KEYS: (keyof FlowDefinitionMetadata)[] = [
    'schema_version',
    'id',
    'title',
    'description',
    'inputs',
    'spark.result_node',
    'goal',
    'llm_model',
    'llm_provider',
    'llm_profile',
    'reasoning_effort',
    'thinking',
    'thinking_budget_tokens',
    'reasoning_mode',
    'reasoning_summary',
    'service_tier',
    'session_config',
]

const MAX_RETRIES_KEY: keyof FlowDefinitionMetadata = 'max_retries'

export const buildDiagnosticMaps = (diagnostics: DiagnosticEntry[]) => {
    const nodeDiagnostics: Record<string, DiagnosticEntry[]> = {}
    const edgeDiagnostics: Record<string, DiagnosticEntry[]> = {}

    diagnostics.forEach((diag) => {
        if (diag.node_id) {
            if (!nodeDiagnostics[diag.node_id]) {
                nodeDiagnostics[diag.node_id] = []
            }
            nodeDiagnostics[diag.node_id].push(diag)
        }
        if (diag.edge && diag.edge.length === 2) {
            const key = `${diag.edge[0]}->${diag.edge[1]}`
            if (!edgeDiagnostics[key]) {
                edgeDiagnostics[key] = []
            }
            edgeDiagnostics[key].push(diag)
        }
    })

    return { nodeDiagnostics, edgeDiagnostics }
}

const isKnownGraphAttrKey = (key: string): boolean => {
    if (key === MAX_RETRIES_KEY) {
        return true
    }
    return STRING_GRAPH_ATTR_KEYS.includes(key as keyof FlowDefinitionMetadata)
}

export const normalizeGraphAttrValue = (key: keyof FlowDefinitionMetadata, value: string): string => {
    if (key === MAX_RETRIES_KEY) {
        const trimmed = value.trim()
        if (!trimmed) return ''
        if (!/^\d+$/.test(trimmed)) return trimmed
        return `${Math.max(0, parseInt(trimmed, 10))}`
    }
    // Text keeps its spaces while being typed; saving trims it (buildFlowDefinitionFromCanonicalFlowModel).
    return value
}

export const validateGraphAttrValue = (key: keyof FlowDefinitionMetadata, value: string): string | null => {
    if (key === MAX_RETRIES_KEY) {
        if (!value) return null
        if (!/^\d+$/.test(value)) {
            return 'Max retries default must be a non-negative integer.'
        }
        return null
    }
    return null
}

export const normalizeGraphAttrs = (attrs: FlowDefinitionMetadata): FlowDefinitionMetadata => {
    const normalized: Record<string, unknown> = {}
    const entries = Object.entries(attrs) as [string, unknown][]
    entries.forEach(([key, rawValue]) => {
        if (rawValue === undefined) {
            return
        }
        if (!isKnownGraphAttrKey(key)) {
            normalized[key] = rawValue
            return
        }
        if (rawValue !== null) {
            normalized[key] = normalizeGraphAttrValue(key as keyof FlowDefinitionMetadata, String(rawValue))
        }
    })
    return normalized as FlowDefinitionMetadata
}

export const deriveGraphAttrErrors = (attrs: FlowDefinitionMetadata): FlowMetadataErrors => {
    const errors: FlowMetadataErrors = {}
    const entries = Object.entries(attrs) as [keyof FlowDefinitionMetadata, FlowDefinitionMetadata[keyof FlowDefinitionMetadata]][]
    entries.forEach(([key, rawValue]) => {
        const value = rawValue === undefined || rawValue === null ? '' : String(rawValue)
        const normalizedValue = normalizeGraphAttrValue(key, value)
        const error = validateGraphAttrValue(key, normalizedValue)
        if (error) {
            errors[key] = error
        }
    })
    return errors
}

export const resolveProjectSessionState = (
    workspace: Partial<ProjectSessionState> | undefined,
    projectPath: string | null,
): ProjectSessionState => {
    const defaultWorkingDir = projectPath || DEFAULT_WORKING_DIRECTORY
    return {
        ...DEFAULT_PROJECT_SESSION_STATE,
        ...workspace,
        workingDir: workspace?.workingDir || defaultWorkingDir,
    }
}

export const DEFAULT_ROUTE_STATE: RouteState = {
    activeProjectPath: null,
    projectPagePath: null,
    selectedRunId: null,
    selectedTriggerId: null,
    selectedMission: null,
    activeFlow: null,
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
        const mission = parsed.selectedMission as { id?: unknown; projectPath?: unknown } | null | undefined
        const missionId = asId(mission?.id)
        const missionProjectPath = asAbsoluteProjectPath(mission?.projectPath)
        return {
            activeProjectPath: asAbsoluteProjectPath(parsed.activeProjectPath),
            projectPagePath: asAbsoluteProjectPath(parsed.projectPagePath),
            selectedRunId: asId(parsed.selectedRunId),
            selectedTriggerId: asId(parsed.selectedTriggerId),
            selectedMission: missionId && missionProjectPath ? { id: missionId, projectPath: missionProjectPath } : null,
            activeFlow: asId(parsed.activeFlow),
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
