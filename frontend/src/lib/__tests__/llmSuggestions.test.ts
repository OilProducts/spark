import { effortNames, sessionControls } from '@/lib/llmSuggestions'
import { modelSettingsForApi, parseModelSettingsView } from '@/lib/api/settingsApi'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { fetchLlmProfiles } from '@/lib/api/llmProfilesApi'
import { ApiSchemaError } from '@/lib/api/shared'
import { UNREACHABLE_MESSAGE } from '@/lib/fetchSpark'
import { resetLlmProfilesCache, useLlmProfiles } from '@/lib/useLlmProfiles'
import { act, renderHook, waitFor } from '@testing-library/react'

describe('llm suggestions', () => {
  it('offers select options beyond model and thought level as session controls, by exact ID', () => {
    const status = { status: 'available' as const, error: null, config_options: [
      { id: 'model', name: 'Model', category: 'model', type: 'select', currentValue: 'a', options: [{ value: 'a', name: 'A' }] },
      { id: 'effort', name: 'Effort', category: 'thought_level', type: 'select', currentValue: 'Lo', options: [{ value: 'Lo', name: 'Low' }, { value: 'Hi/2', name: 'High' }] },
      { id: 'Mode/ID', name: 'Approval', category: 'mode', type: 'select', currentValue: 'Ask',
        options: [{ group: 'manual', name: 'Manual', options: [{ value: 'Ask', name: 'Ask first' }] }, { group: 'auto', name: 'Automatic', options: [{ value: 'Auto/Edit', name: 'Auto edit' }] }] },
      { id: 'second-model', name: 'Fallback model', category: 'model', type: 'select', currentValue: 'b', options: [{ value: 'b', name: 'B' }] },
      { id: 'verbose', name: 'Verbose', type: 'boolean', currentValue: false },
      { id: 'dial', name: 'Dial', type: 'slider', currentValue: 3 },
    ] }
    expect(sessionControls(status)).toEqual([
      { id: 'Mode/ID', name: 'Approval', description: undefined, values: [
        { value: 'Ask', name: 'Ask first', group: 'Manual' }, { value: 'Auto/Edit', name: 'Auto edit', group: 'Automatic' }] },
      { id: 'second-model', name: 'Fallback model', description: undefined, values: [{ value: 'b', name: 'B' }] },
    ])
    expect(effortNames(status)).toEqual({ Lo: 'Low', 'Hi/2': 'High' })
    expect(sessionControls({ status: 'available', error: null })).toEqual([])
  })

  it('carries session controls through model settings, with none sent as a reset', () => {
    const view = (effective: Record<string, unknown>) => parseModelSettingsView({ models: {
      scope: 'conversation', source: 'conversation', revision: '1', stored: null, effective,
    } }, '/settings').effective
    const base = { provider: 'acp:fake', llm_profile: null, model: null, reasoning_effort: null }
    expect(view({ ...base, session_config: { 'Mode/ID': 'Auto/Edit' } })?.session_config).toEqual({ 'Mode/ID': 'Auto/Edit' })
    expect(view(base)).not.toHaveProperty('session_config')
    expect(() => view({ ...base, session_config: { mode: 3 } })).toThrow()
    expect(modelSettingsForApi({ provider: null, llm_profile: null, model: null, reasoning_effort: null, session_config: {} })).toBeNull()
  })
})

describe('fetchLlmProfiles', () => {
  afterEach(() => vi.unstubAllGlobals())
  const respond = (response: Response) => vi.stubGlobal('fetch', vi.fn(async () => response))

  it('reads usable profiles from the attractor catalog', async () => {
    respond(new Response(JSON.stringify({ profiles: [
      { id: 'team', provider: 'openai', models: ['gpt-5.4'], configured: true },
      { id: 'empty', provider: 'openai', models: [] },
      'junk',
    ] }), { status: 200 }))
    await expect(fetchLlmProfiles()).resolves.toEqual([
      { id: 'team', label: null, provider: 'openai', reasoning_efforts: [], models: ['gpt-5.4'], default_model: null, configured: true },
    ])
    expect(vi.mocked(fetch).mock.calls[0][0]).toBe('/attractor/api/llm-profiles')
  })

  it('reports HTTP, body and reachability failures instead of an empty catalog', async () => {
    respond(new Response(JSON.stringify({ detail: 'profiles unreadable' }), { status: 500 }))
    await expect(fetchLlmProfiles()).rejects.toMatchObject({ name: 'ApiHttpError', status: 500, message: 'Profiles unreadable' })
    respond(new Response('not json', { status: 200 }))
    await expect(fetchLlmProfiles()).rejects.toBeInstanceOf(ApiSchemaError)
    respond(new Response(JSON.stringify({ profiles: null }), { status: 200 }))
    await expect(fetchLlmProfiles()).rejects.toBeInstanceOf(ApiSchemaError)
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('Failed to fetch') }))
    await expect(fetchLlmProfiles()).rejects.toThrow(UNREACHABLE_MESSAGE)
  })
})

describe('useLlmProfiles', () => {
  afterEach(() => {
    resetLlmProfilesCache()
    vi.unstubAllGlobals()
    vi.restoreAllMocks()
  })

  it('reports a failed refresh and withdraws the catalog it can no longer vouch for', async () => {
    const team = { id: 'team', provider: 'openai', models: ['gpt-5.4'], configured: true }
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ profiles: [team] }), { status: 200 })))
    const error = vi.spyOn(console, 'error').mockImplementation(() => {})
    const { result } = renderHook(() => useLlmProfiles())
    await waitFor(() => expect(result.current.map((profile) => profile.id)).toEqual(['team']))

    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ detail: 'bad profile config' }), { status: 400 })))
    act(() => { window.dispatchEvent(new Event('spark:settings-live-event')) })
    await waitFor(() => expect(result.current).toEqual([]))
    expect(error).toHaveBeenCalledWith(expect.objectContaining({ name: 'ApiHttpError', status: 400 }))
  })
})
