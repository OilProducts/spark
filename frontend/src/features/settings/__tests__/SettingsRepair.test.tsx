import { cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { DialogProvider } from '@/components/app/dialog-controller'
import { RuntimeSettingsEditor } from '../RuntimeSettingsEditor'

afterEach(() => { cleanup(); vi.unstubAllGlobals() })
it('starts a replacement draft for invalid stored field types and requires explicit Save', async () => {
    const defaults = { runs_dir:null, ui_dir:null, project_roots:[] }
    let view: Record<string, unknown> = {scope:'workspace', revision:'one', stored:{project_roots:42}, effective:null,
        repair_defaults:defaults, restart_fields:[], validation_errors:['Invalid runtime section.']}
    const writes: Record<string, unknown>[] = []
    vi.stubGlobal('fetch', vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
        if (init?.method === 'PATCH') {
            const body = JSON.parse(String(init.body)) as Record<string, unknown>
            writes.push(body)
            view = {...view, revision:'two', stored:body.value, effective:defaults, validation_errors:[]}
        }
        return new Response(JSON.stringify({runtime:view}), {status:200, headers:{'Content-Type':'application/json'}})
    }))
    const user = userEvent.setup()
    render(<DialogProvider><RuntimeSettingsEditor /></DialogProvider>)
    await screen.findByText('Invalid runtime section.')
    await user.click(screen.getByRole('button', {name:'Reset to defaults'}))
    expect(writes).toHaveLength(0)
    await user.type(screen.getByLabelText('Runs directory'), '/replacement')
    await user.click(screen.getByRole('button', {name: /^Save/}))
    await waitFor(() => expect(writes).toHaveLength(1))
    expect(writes[0]).toEqual({expected_revision:'one',section:'runtime',value:{...defaults,runs_dir:'/replacement'}})
})

it.each([42, 'missing-profile'])('retains the revision and scoped error for stored execution selection %s until explicit repair', async (stored) => {
    const { ProjectExecutionSettings } = await import('@/features/projects/components/ProjectExecutionSettings')
    const writes: unknown[] = []
    vi.stubGlobal('fetch', vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
        if (init?.method === 'PATCH') {
            writes.push(JSON.parse(String(init.body)))
            return new Response(JSON.stringify({ detail: 'Settings changed since this document was read. Reload before saving.' }), { status: 409 })
        }
        return new Response(JSON.stringify({
            execution: { revision: 'invalid-selection-revision', stored, effective: null, validation_errors: ['Invalid project execution profile selection.'] },
            execution_placement: {
                config: { filename: 'settings.toml', path: '/settings.toml', loaded: true },
                profiles: [{ id: 'native', enabled: true, mode: 'native' }], validation_errors: [],
            },
        }), { status: 200 })
    }))
    const user = userEvent.setup()
    render(<DialogProvider><ProjectExecutionSettings projectPath="/project" /></DialogProvider>)
    expect(await screen.findByTestId('project-settings-error')).toHaveTextContent('Invalid project execution profile selection.')
    const select = screen.getByTestId('project-default-execution-profile')
    expect(select).toBeEnabled()
    expect(select).toHaveTextContent('Select a replacement or workspace default')
    expect(screen.getByTestId('project-settings-save-button')).toBeDisabled()
    await user.click(select)
    await user.click(screen.getByRole('option', { name: 'native', exact: true }))
    expect(writes).toHaveLength(0)
    await user.click(select)
    await user.click(screen.getByRole('option', { name: 'Use workspace default' }))
    expect(writes).toHaveLength(0)
    await user.click(screen.getByTestId('project-settings-save-button'))
    expect(await screen.findByTestId('project-settings-save-error')).toHaveTextContent('Settings changed')
    expect(writes).toEqual([{ project_path: '/project', expected_revision: 'invalid-selection-revision', execution_profile_id: null }])
    expect(select).toHaveTextContent('Use workspace default')
})

it('treats unset workspace model defaults as valid without showing a repair error', async () => {
    const { ModelDefaultsController } = await import('../ModelDefaultsController')
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({
        models: { scope: 'workspace', source: 'workspace', revision: 'absent', stored: null, effective: null, validation_errors: [] },
    }), { status: 200, headers: { 'Content-Type': 'application/json' } })))
    render(<ModelDefaultsController />)
    await waitFor(() => expect(fetch).toHaveBeenCalled())
    expect(screen.queryByTestId('model-defaults-error')).toBeNull()
})

it('parses and repairs malformed model defaults when repair_defaults is null', async () => {
    const { UtilityModelSettingsEditor } = await import('../UtilityModelSettingsEditor')
    let view: Record<string, unknown> = {
        scope: 'workspace',
        source: 'workspace',
        revision: 'bad-one',
        stored: { provider: 42 },
        effective: null,
        repair_defaults: null,
        validation_errors: ['Invalid utility model settings; check field names and types.'],
    }
    const writes: Record<string, unknown>[] = []
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
        if (init?.method === 'PATCH') {
            const body = JSON.parse(String(init.body)) as Record<string, unknown>
            writes.push(body)
            view = { scope: 'workspace', source: 'workspace', revision: 'clean-two', stored: null, effective: null, validation_errors: [] }
            return new Response(JSON.stringify({ utility_models: view }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        }
        if (url.includes('/llm-profiles')) return new Response(JSON.stringify({ profiles: [] }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        if (url.includes('/settings')) return new Response(JSON.stringify({ utility_models: view }), { status: 200, headers: { 'Content-Type': 'application/json' } })
        return new Response(JSON.stringify({}), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }))
    const user = userEvent.setup()
    render(<DialogProvider><UtilityModelSettingsEditor projectPath={null} /></DialogProvider>)
    await screen.findByText('Invalid utility model settings; check field names and types.')
    await user.click(screen.getByRole('button', { name: 'Reset to defaults' }))
    expect(writes).toHaveLength(0)
    await user.click(screen.getByRole('button', { name: 'Save utility model' }))
    await waitFor(() => expect(writes).toHaveLength(1))
    expect(writes[0]).toEqual({
        expected_revision: 'bad-one',
        section: 'utility_models',
        value: null,
    })
})

it('offers Reset to defaults for a hand-edited empty utility models section and saves the cleared section', async () => {
    const { UtilityModelSettingsEditor } = await import('../UtilityModelSettingsEditor')
    const error = 'Invalid model settings; choose a provider or remove the section.'
    let view: Record<string, unknown> = { scope: 'workspace', source: 'workspace',
        revision: 'empty-one', stored: {}, effective: null, repair_defaults: null, validation_errors: [error] }
    const writes: Record<string, unknown>[] = []
    vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
        const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } })
        if (init?.method === 'PATCH') {
            writes.push(JSON.parse(String(init.body)) as Record<string, unknown>)
            view = { ...view, revision: 'clean-two', stored: null, repair_defaults: undefined, validation_errors: [] }
            return json({ utility_models: view })
        }
        if (url.includes('/llm-profiles')) return json({ profiles: [] })
        if (url.includes('/settings')) return json({ utility_models: view })
        return json({})
    }))
    const user = userEvent.setup()
    render(<DialogProvider><UtilityModelSettingsEditor projectPath={null} /></DialogProvider>)
    await screen.findByText(error)
    expect(screen.getByRole('button', { name: 'Save utility model' })).toBeDisabled()
    await user.click(screen.getByRole('button', { name: 'Reset to defaults' }))
    expect(screen.queryByRole('button', { name: 'Reset to defaults' })).toBeNull()
    expect(writes).toHaveLength(0)
    await user.click(screen.getByRole('button', { name: 'Save utility model' }))
    await waitFor(() => expect(writes).toHaveLength(1))
    expect(writes[0]).toEqual({ expected_revision: 'empty-one', section: 'utility_models', value: null })
    await waitFor(() => expect(screen.queryByText(error)).toBeNull())
})
