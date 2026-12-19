import type {
    HomeSessionSlice,
    ResourceStatus,
    TriggersSessionSlice,
} from './viewSessionTypes'

export type ViewMode = 'overview' | 'home' | 'board' | 'triggers' | 'settings'
export type { ResourceStatus }

export interface RegisteredProject {
    createdAt?: string
    directoryPath: string
    displayName?: string
    isDefault?: boolean
    /** False when the project's folder is gone from disk. */
    folderExists?: boolean
    isFavorite: boolean
    lastAccessedAt: string | null
}

export interface ProjectRegistrationResult {
    ok: boolean
    normalizedPath?: string
    error?: string
}

export interface UiDefaults {
    llm_model: string
    llm_provider: string
    reasoning_effort: string
    reasoning_summary?: string
}

/** Where the app reopens: the view and the last selection in each view. */
export interface RouteState {
    activeProjectPath: string | null
    projectPagePath: string | null
    selectedTriggerId: string | null
    settingsCategory: string
}

export interface ProjectSessionState {
    conversationId: string | null
}

export type ProjectSessionStatePatch = Partial<ProjectSessionState>

export interface HydratedProjectRecord {
    createdAt?: string
    directoryPath: string
    displayName?: string
    isDefault?: boolean
    folderExists?: boolean
    isFavorite: boolean
    lastAccessedAt: string | null
    activeConversationId?: string | null
}

export interface WorkspaceSlice {
    viewMode: ViewMode
    setViewMode: (mode: ViewMode) => void
    /**
     * The project of the chat the Chats view shows. It never filters what
     * other views list: every list spans all projects.
     */
    activeProjectPath: string | null
    setActiveProjectPath: (projectPath: string | null) => void
    /** The project whose page the Chats view shows instead of a chat. */
    projectPagePath: string | null
    /** Set anew each time a project's page is opened at its settings, which the page then scrolls to. */
    projectPageSettingsRequest: object | null
    openProjectPage: (projectPath: string | null, section?: 'settings') => void
    /** The Settings category the Settings view shows. */
    settingsCategory: string
    setSettingsCategory: (category: string) => void
    projectRegistry: Record<string, RegisteredProject>
    hydrateProjectRegistry: (projects: HydratedProjectRecord[]) => void
    upsertProjectRegistryEntry: (project: HydratedProjectRecord) => void
    removeProject: (directoryPath: string, nextActiveProjectPath?: string | null) => void
    projectSessionsByPath: Record<string, ProjectSessionState>
    projectRegistrationError: string | null
    registerProject: (directoryPath: string) => ProjectRegistrationResult
    toggleProjectFavorite: (projectPath: string) => void
    setProjectRegistrationError: (error: string | null) => void
    clearProjectRegistrationError: () => void
    updateProjectSessionState: (projectPath: string, patch: ProjectSessionStatePatch) => void
}

export interface PreferencesSlice {
    /** Whether the environment's stored preferences have loaded; until then each holds its default. */
    clientPreferencesLoaded: boolean
    chatProjectOrder: string[]
    preferredShowThinking: boolean
    setPreferredShowThinking: (show: boolean) => void
    preferredHomeSidebarPrimarySplitRatio: number | null
    /** The workspace's model defaults, which chats fall back to. */
    uiDefaults: UiDefaults
    setUiDefaults: (values: Partial<UiDefaults>) => void
}

export type AppState =
    & WorkspaceSlice
    & TriggersSessionSlice
    & HomeSessionSlice
    & PreferencesSlice
