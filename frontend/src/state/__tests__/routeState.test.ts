import { beforeEach, expect, it } from 'vitest'

import { DEFAULT_ROUTE_STATE, loadRouteState, loadSessionViewMode, ROUTE_STATE_STORAGE_KEY, saveRouteState, saveSessionViewMode } from '../store-helpers'

beforeEach(() => {
    window.localStorage.clear()
    window.sessionStorage.clear()
})

it('opens on the Overview, and a reload in the same session keeps the view', () => {
    expect(loadSessionViewMode()).toBe('overview')
    saveSessionViewMode('triggers')
    expect(loadSessionViewMode()).toBe('triggers')
    saveSessionViewMode('nowhere' as never)
    expect(loadSessionViewMode()).toBe('overview')
    saveSessionViewMode('runs' as never)
    expect(loadSessionViewMode()).toBe('overview')
})

it('remembers the last selection in each view', () => {
    const route = {
        activeProjectPath: '/work/app',
        projectPagePath: '/home/me',
        selectedTriggerId: 'trigger-1',
        settingsCategory: 'execution',
    }
    saveRouteState(route)
    expect(loadRouteState()).toEqual(route)
})

it('drops values it cannot use and falls back to the defaults', () => {
    expect(loadRouteState()).toEqual(DEFAULT_ROUTE_STATE)
    window.localStorage.setItem(ROUTE_STATE_STORAGE_KEY, JSON.stringify({
        viewMode: 'nowhere', activeProjectPath: 'relative/path', projectPagePath: 7,
        selectedRunId: '', activeFlow: null,
    }))
    expect(loadRouteState()).toEqual(DEFAULT_ROUTE_STATE)
    window.localStorage.setItem(ROUTE_STATE_STORAGE_KEY, '{not json')
    expect(loadRouteState()).toEqual(DEFAULT_ROUTE_STATE)
})

it('saves each view\'s selection as it changes', async () => {
    const { useStore } = await import('@/store')
    useStore.getState().updateTriggersSession({ selectedTriggerId: 'trigger-saved' })
    useStore.getState().setSettingsCategory('system')
    expect(JSON.parse(window.localStorage.getItem(ROUTE_STATE_STORAGE_KEY) ?? '{}')).toMatchObject({
        selectedTriggerId: 'trigger-saved',
        settingsCategory: 'system',
    })
})
