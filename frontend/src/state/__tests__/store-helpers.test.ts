import { DEFAULT_UI_DEFAULTS, loadRouteState, ROUTE_STATE_STORAGE_KEY } from '@/state/store-helpers'
import { afterEach, describe, expect, it } from 'vitest'

describe('workspace model defaults', () => {
    it('starts with no default provider or model while loading', () => {
        expect(DEFAULT_UI_DEFAULTS).toEqual({ llm_provider: '', llm_model: '', reasoning_effort: '' })
    })
})

describe('loadRouteState', () => {
    afterEach(() => window.localStorage.clear())

    it('restores drive and UNC project paths in the registry key form', () => {
        window.localStorage.setItem(ROUTE_STATE_STORAGE_KEY, JSON.stringify({
            activeProjectPath: 'C:\\Users\\alice\\repo',
            projectPagePath: '\\\\fileserver\\share\\repo',
        }))
        expect(loadRouteState()).toMatchObject({
            activeProjectPath: 'C:/Users/alice/repo',
            projectPagePath: '//fileserver/share/repo',
        })
    })
})
