import { DEFAULT_UI_DEFAULTS, deriveGraphAttrErrors, loadRouteState, normalizeGraphAttrs, ROUTE_STATE_STORAGE_KEY } from '@/state/store-helpers'
import { afterEach, describe, expect, it } from 'vitest'

describe('normalizeGraphAttrs', () => {
    it('keeps unknown metadata values as supplied, without touching the input', () => {
        const unknown = {
            launcher: { enabled: true, owner: null, targets: [{ port: 80 }, null, ['a']] },
            list: [1, 'two', { three: false }],
            flag: false,
            count: 0,
            text: ' padded ',
            nothing: null,
        }
        const supplied = Object.freeze({ ...unknown })
        const snapshot = JSON.stringify(supplied)

        expect(normalizeGraphAttrs(supplied)).toEqual(unknown)
        expect(JSON.stringify(supplied)).toBe(snapshot)
    })

    it('drops undefined values', () => {
        expect(normalizeGraphAttrs({ extra: undefined })).toEqual({})
    })

    it('still normalizes recognized settings to strings, keeping text as typed, and omits their nulls', () => {
        const normalized = normalizeGraphAttrs({
            title: 'Nightly ',
            max_retries: 3,
            thinking_budget_tokens: 500 as unknown as string,
            goal: null as unknown as string,
            llm_model: undefined,
        })
        expect(normalized).toEqual({ title: 'Nightly ', max_retries: '3', thinking_budget_tokens: '500' })
    })

    it('still validates recognized settings beside structured metadata', () => {
        const normalized = normalizeGraphAttrs({ max_retries: ' -1 ', launcher: { enabled: true } })
        expect(normalized.max_retries).toBe('-1')
        expect(deriveGraphAttrErrors(normalized)).toEqual({
            max_retries: 'Max retries default must be a non-negative integer.',
        })
    })
})

describe('workspace model defaults', () => {
    it('starts with no default provider or model while loading', () => {
        expect(DEFAULT_UI_DEFAULTS).toEqual({ llm_provider: '', llm_profile: '', llm_model: '', reasoning_effort: '' })
    })
})

describe('loadRouteState', () => {
    afterEach(() => window.localStorage.clear())

    it('restores drive and UNC project paths in the registry key form', () => {
        window.localStorage.setItem(ROUTE_STATE_STORAGE_KEY, JSON.stringify({
            activeProjectPath: 'C:\\Users\\chris\\repo',
            projectPagePath: '\\\\fileserver\\share\\repo',
            selectedMission: { id: 'm-1', projectPath: 'C:\\Users\\chris\\repo' },
        }))
        expect(loadRouteState()).toMatchObject({
            activeProjectPath: 'C:/Users/chris/repo',
            projectPagePath: '//fileserver/share/repo',
            selectedMission: { id: 'm-1', projectPath: 'C:/Users/chris/repo' },
        })
    })
})
