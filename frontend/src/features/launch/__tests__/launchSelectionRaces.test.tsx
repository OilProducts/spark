import { act, renderHook } from '@testing-library/react'
import { beforeEach, expect, it, vi } from 'vitest'
import { resetStoreForEnvironmentSwitch, useStore } from '@/store'
import { switchEnvironment } from '@/test/environments'
import { DialogProvider } from '@/components/app/dialog-controller'
import { fetchPipelineStartValidated, fetchPipelineContinueValidated, type PipelineStartResponse } from '@/lib/api/attractorApi'
import { useStartPipeline } from '../hooks/useStartPipeline'

vi.mock('@/lib/api/workspaceApi', () => ({ fetchProjectMetadataValidated: vi.fn().mockResolvedValue({ branch: 'main' }) }))
vi.mock('@/lib/api/attractorApi', async (original) => ({
    ...await original<typeof import('@/lib/api/attractorApi')>(),
    fetchPipelineStartValidated: vi.fn(), fetchPipelineContinueValidated: vi.fn(),
}))
const form = { projectPath: '/a', workingDirectory: '/a', flowSource: 'flow', model: null }
let complete: (response: PipelineStartResponse) => void
beforeEach(() => {
    useStore.setState(useStore.getInitialState(), true)
    const state = useStore.getState()
    state.registerProject('/a')
    state.registerProject('/b')
    state.setRunsSelectedRunId('b')
    const delayed = () => new Promise<PipelineStartResponse>((resolve) => { complete = resolve })
    vi.mocked(fetchPipelineStartValidated).mockImplementation(delayed)
    vi.mocked(fetchPipelineContinueValidated).mockImplementation(delayed)
})

it.each(['launch', 'continuation'])('selects a delayed %s even after the chat project changed', async (kind) => {
    const { result } = renderHook(() => useStartPipeline(), { wrapper: DialogProvider })
    let request!: Promise<unknown>
    await act(async () => {
        request = kind === 'launch'
            ? result.current.startFlow(form)
            : result.current.continueFromRun('source', form, { startNodeId: 'review', flowSourceMode: 'snapshot' })
    })
    act(() => useStore.getState().setActiveProjectPath('/b'))
    await act(async () => { complete({ status: 'started', pipeline_id: 'new-a' }); await request })
    expect(useStore.getState().runsListSession.selectedRunId).toBe('new-a')
    expect(useStore.getState().runDetailSessionsByRunId['new-a'].record).toBeNull()
})

it('does not recreate selections or sessions for a removed launch project', async () => {
    const { result } = renderHook(() => useStartPipeline(), { wrapper: DialogProvider })
    let request!: Promise<unknown>
    await act(async () => { request = result.current.startFlow(form) })
    act(() => useStore.getState().removeProject('/a', '/b'))
    await act(async () => { complete({ status: 'queued', pipeline_id: 'removed-a' }); await request })
    expect(useStore.getState().runsListSession.selectedRunId).toBe('b')
    expect(useStore.getState().runDetailSessionsByRunId['removed-a']).toBeUndefined()
})

it.each(['launch', 'continuation'])('leaves the run chosen after a switch away and back to a delayed %s', async (kind) => {
    const { result } = renderHook(() => useStartPipeline(), { wrapper: DialogProvider })
    let request!: Promise<unknown>
    await act(async () => {
        request = kind === 'launch'
            ? result.current.startFlow(form)
            : result.current.continueFromRun('source', form, { startNodeId: 'review', flowSourceMode: 'snapshot' })
    })
    // Away and back: this machine's workspace starts anew, its projects load, and another run is chosen there.
    await switchEnvironment('env-r')
    resetStoreForEnvironmentSwitch(false)
    await switchEnvironment(null)
    resetStoreForEnvironmentSwitch(true)
    act(() => {
        useStore.getState().registerProject('/a')
        useStore.getState().setRunsSelectedRunId('newer')
    })
    await act(async () => {
        complete({ status: 'started', pipeline_id: 'new-a' })
        await expect(request).resolves.toEqual({ status: 'cancelled' })
    })
    expect(useStore.getState().runsListSession.selectedRunId).toBe('newer')
    expect(useStore.getState().runDetailSessionsByRunId['new-a']).toBeUndefined()
})
