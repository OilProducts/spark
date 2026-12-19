// eslint-disable-next-line @typescript-eslint/no-restricted-imports -- triggerKey names a trigger; it calls no API
import { triggerKey } from '@/lib/api/workspaceApi'
import { getActiveEnvironmentId } from '@/lib/activeEnvironment'
import { NARROW_VIEWPORT_MAX_WIDTH } from '@/lib/useNarrowViewport'
import type { AppState, ViewMode } from '@/store'

/** The URL names a view by its label, where that differs from the view's name in the app. */
const VIEW_LABELS: Partial<Record<ViewMode, string>> = { home: 'chats' }
const VIEWS: ViewMode[] = ['overview', 'home', 'board', 'triggers', 'settings']
const viewName = (view: ViewMode) => VIEW_LABELS[view] ?? view

/**
 * Where the app is, as one browser history entry: the view and its selection.
 */
export interface Place {
    /** The environment the place is in: a remote one's id, or null (or absent) for this machine. */
    envId?: string | null
    view: ViewMode
    projectPagePath?: string | null
    /** A legacy link may name a chat directly. */
    conversationId?: string
    projectPath?: string | null
    triggerId?: string | null
}

export function historyPlace(): Place | undefined {
    const entry = window.history.state?.sparkPlace as Place | undefined
    return entry && VIEWS.includes(entry.view) ? entry : undefined
}

export function placeOf(state: AppState): Place {
    const envId = getActiveEnvironmentId()
    const view = state.viewMode
    if (view === 'home') return { envId, view, projectPagePath: state.projectPagePath }
    if (view === 'triggers') return { envId, view, triggerId: state.triggersSession.selectedTriggerId }
    return { envId, view }
}

/** Places with the same key are one history entry; other selections change in place. */
const placeKey = (place: Place) =>
    [place.envId, place.view, place.projectPagePath, place.projectPath, place.triggerId].join('\n')

/**
 * The trigger list may pick or drop a trigger by itself when
 * none is picked or the picked one goes, and an entry for that would bounce Back straight off.
 * A phone opens Triggers on the list and picks none itself, so a trigger picked there is the
 * user's, and Back returns to the list.
 */
export function addsEntry(state: AppState, from: Place, to: Place): boolean {
    if (placeKey(from) === placeKey(to)) return false
    if (from.view !== 'triggers' || to.view !== 'triggers') return true
    if (!from.triggerId && to.triggerId && window.innerWidth <= NARROW_VIEWPORT_MAX_WIDTH) return true
    return Boolean(to.triggerId) && state.triggersSession.triggers.some((trigger) => triggerKey(trigger) === from.triggerId)
}

/** Whether a move closes a trigger the list still has, as a phone's All triggers does; one that goes away closes by itself. */
export const closesTrigger = (state: AppState, from: Place, to: Place) =>
    Boolean(from.triggerId) && to.view === 'triggers' && !to.triggerId
    && state.triggersSession.triggers.some((trigger) => triggerKey(trigger) === from.triggerId)

export function placeHash(place: Place): string {
    // A remote environment's place names it; this machine's links stay as they were.
    const env = place.envId ? `env=${encodeURIComponent(place.envId)}` : ''
    const [triggerProject, item] = place.triggerId ? JSON.parse(place.triggerId) as [string, string] : []
    const project = place.projectPath ?? triggerProject
    const hash = `#/${viewName(place.view)}${item ? `/${encodeURIComponent(item)}` : ''}`
    const query = [project ? `project=${encodeURIComponent(project)}` : '', env].filter(Boolean).join('&')
    return query ? `${hash}?${query}` : hash
}

/**
 * The place a link names, or null when it names none. A trigger link without a
 * project names it in `projectInView`, the project the app shows.
 * A link with no `env` names a place on this machine.
 */
export function parsePlaceHash(hash: string, projectInView: string | null = null): Place | null {
    const place = parseViewHash(hash, projectInView)
    const envId = new URLSearchParams(hash.split('?')[1]).get('env')
    return place && envId ? { ...place, envId } : place
}

function parseViewHash(hash: string, projectInView: string | null): Place | null {
    const [path, query] = hash.split('?')
    if (!path.startsWith('#/')) return null
    let segments: string[]
    try {
        segments = path.slice(2).split('/').filter(Boolean).map((segment) => decodeURIComponent(segment))
    } catch {
        return null
    }
    const [name, item] = segments
    // Older links name a view as the app does (#/home); they still open it.
    const view = VIEWS.find((mode) => viewName(mode) === name || mode === name)
    const projectPath = new URLSearchParams(query).get('project') ?? projectInView
    // Older mission links carry the chat ID. Role names alone cannot identify a chat.
    if (name === 'missions' || name === 'roles') {
        if (name === 'missions' && item && projectPath) return { view: 'home', projectPath, conversationId: item }
        return { view: 'home', projectPagePath: projectPath }
    }
    if (!view) return null
    if (view === 'triggers' && item && projectPath) return { view, triggerId: triggerKey({ project_path: projectPath, id: item }) }
    // A bare view link keeps whichever item was open in that view.
    return { view }
}
