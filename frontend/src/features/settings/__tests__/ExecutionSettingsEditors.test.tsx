import { cleanup, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { DialogProvider } from '@/components/app/dialog-controller'
import { fetchAgentSettings, saveAgentSettings } from '../services/executionSettings'
import { AgentSettingsEditor } from '../AgentSettingsEditor'

vi.mock('../services/executionSettings', async (original) => ({ ...await original<typeof import('../services/executionSettings')>(), fetchAgentSettings: vi.fn(), saveAgentSettings: vi.fn() }))
afterEach(() => { cleanup(); vi.resetAllMocks() })

it('saves environment inheritance and agent trace with the section revision', async () => {
    const stored = { environment_inheritance: 'inherit_core_only' as const, native: { agent_trace: false } }
    vi.mocked(fetchAgentSettings).mockResolvedValue({ revision: 'one', stored, effective: stored })
    vi.mocked(saveAgentSettings).mockImplementation(async (_, value) => ({ revision: 'two', stored: value, effective: value }))
    render(<DialogProvider><AgentSettingsEditor /></DialogProvider>)
    const user = userEvent.setup()
    const inheritance = await screen.findByLabelText('Environment variables for ACP harnesses')
    expect(inheritance).toHaveValue('inherit_core_only')
    expect(screen.getByRole('button', { name: /^Save/ })).toBeDisabled()
    await user.selectOptions(inheritance, 'inherit_all')
    await user.click(screen.getByRole('switch', { name: 'Agent trace log' }))
    expect(saveAgentSettings).not.toHaveBeenCalled()
    await user.click(screen.getByRole('button', { name: /^Save/ }))
    await screen.findByRole('status')
    expect(saveAgentSettings).toHaveBeenCalledWith('one', {
        environment_inheritance: 'inherit_all',
        native: { agent_trace: true },
    })
})

it('shows why unreadable agent settings can’t be read and repairs them for saving', async () => {
    const repair = { environment_inheritance: 'inherit_core_only' as const, native: { agent_trace: true } }
    vi.mocked(fetchAgentSettings).mockResolvedValue({
        revision: 'one',
        stored: null,
        repair_defaults: repair,
        effective: null,
        validation_errors: ['Invalid agents section: `environment_inheritance` has the wrong type.'],
    })
    vi.mocked(saveAgentSettings).mockImplementation(async (_, value) => ({ revision: 'two', stored: value, effective: value }))
    render(<DialogProvider><AgentSettingsEditor /></DialogProvider>)
    const user = userEvent.setup()
    expect(await screen.findByText(/`environment_inheritance` has the wrong type/)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Reset what can’t be read' }))
    expect(screen.getByLabelText('Environment variables for ACP harnesses')).toHaveValue('inherit_core_only')
    expect(screen.getByRole('switch', { name: 'Agent trace log' })).toBeChecked()
    await user.click(screen.getByRole('button', { name: /^Save/ }))
    expect(saveAgentSettings).toHaveBeenCalledWith('one', repair)
})
