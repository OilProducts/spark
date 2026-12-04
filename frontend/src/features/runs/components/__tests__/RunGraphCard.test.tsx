import { RunGraphCard } from '@/features/runs/components/RunGraphCard'
import type { RunRecord } from '@/features/runs/model/shared'
import { useStore } from '@/store'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const { loadRunGraphPreviewMock } = vi.hoisted(() => ({
    loadRunGraphPreviewMock: vi.fn(),
}))

vi.mock('@/features/runs/services/runGraphTransport', () => ({
    loadRunGraphPreview: loadRunGraphPreviewMock,
}))

const makeRun = (runId = 'run-graph', overrides: Partial<RunRecord> = {}): RunRecord => ({
    run_id: runId,
    flow_name: 'review.dot',
    status: 'completed',
    outcome: 'success',
    outcome_reason_code: null,
    outcome_reason_message: null,
    working_directory: '/tmp/project-one/workdir',
    project_path: '/tmp/project-one',
    git_branch: 'main',
    git_commit: 'abcdef0',
    spec_id: null,
    plan_id: null,
    model: 'gpt-5.4',
    started_at: '2026-03-22T00:00:00Z',
    ended_at: '2026-03-22T00:05:00Z',
    last_error: '',
    token_usage: 89,
    current_node: 'done',
    continued_from_run_id: null,
    continued_from_node: null,
    continued_from_flow_mode: null,
    continued_from_flow_name: null,
    ...overrides,
})

const resetRunGraphState = () => {
    useStore.setState(useStore.getInitialState(), true)
}

describe('RunGraphCard', () => {
    beforeEach(() => {
        resetRunGraphState()
        loadRunGraphPreviewMock.mockReset()
    })

    afterEach(() => {
        vi.restoreAllMocks()
    })

    it('shows restoring state before the first authoritative graph load instead of an empty placeholder', async () => {
        const run = makeRun()
        useStore.getState().setRunsSelectedRunId(run.run_id)
        let resolvePreview!: (value: unknown) => void
        loadRunGraphPreviewMock.mockImplementation(() => new Promise((resolve) => {
            resolvePreview = resolve
        }))

        act(() => {
            useStore.getState().updateRunDetailSession(run.run_id, {
                isGraphCollapsed: false,
            })
        })

        render(<RunGraphCard run={run} nodeStatusesById={{}} selectedNodeId={null} onSelectNode={() => {}} />)

        await waitFor(() => {
            expect(screen.getByTestId('run-graph-loading')).toBeVisible()
        })
        expect(screen.queryByText('No run graph preview is available for this run.')).not.toBeInTheDocument()
        expect(loadRunGraphPreviewMock).toHaveBeenCalledWith(
            run.run_id,
            expect.any(Object),
            { expandChildren: false },
        )

        await act(async () => {
            resolvePreview({
                status: 'ok',
                graph: {
                    graph_attrs: {},
                    nodes: [],
                    edges: [],
                },
                diagnostics: [],
                errors: [],
            })
        })

        await waitFor(() => {
            expect(screen.getByText('No run graph preview is available for this run.')).toBeVisible()
        })
    })

    it('reloads the run graph with expanded child previews when the toggle is enabled', async () => {
        const run = makeRun('run-expanded')
        useStore.getState().setRunsSelectedRunId(run.run_id)
        loadRunGraphPreviewMock.mockResolvedValue({
            status: 'ok',
            graph: {
                graph_attrs: {},
                nodes: [
                    { id: 'start', label: 'Start', shape: 'Mdiamond' },
                    { id: 'manager', label: 'Manager', shape: 'house' },
                ],
                edges: [
                    { from: 'start', to: 'manager' },
                ],
            },
            diagnostics: [],
            errors: [],
        })

        act(() => {
            useStore.getState().updateRunDetailSession(run.run_id, {
                isGraphCollapsed: false,
            })
        })

        render(<RunGraphCard run={run} nodeStatusesById={{}} selectedNodeId={null} onSelectNode={() => {}} />)

        await screen.findByTestId('run-graph-panel')
        await act(async () => {
            screen.getByRole('button', { name: 'Expanded' }).click()
        })

        await waitFor(() => {
            expect(loadRunGraphPreviewMock).toHaveBeenLastCalledWith(
                run.run_id,
                expect.any(Object),
                { expandChildren: true },
            )
        })
        expect(useStore.getState().runDetailSessionsByRunId[run.run_id]?.expandChildFlows).toBe(true)
    })

    it('goes to a step chosen by name, listing them in the flow\'s order', async () => {
        const run = makeRun('run-go-to-step')
        useStore.getState().setRunsSelectedRunId(run.run_id)
        loadRunGraphPreviewMock.mockResolvedValue({
            status: 'ok',
            graph: {
                graph_attrs: {},
                nodes: [
                    { id: 'apply', label: 'Apply', shape: 'box' },
                    { id: 'review', label: 'Review', shape: 'box' },
                    { id: 'start', label: 'Start', shape: 'Mdiamond' },
                    { id: 'failed', label: 'Failed', kind: 'exit' },
                ],
                // An exit the start already reaches still lists after the steps.
                edges: [{ from: 'start', to: 'failed' }, { from: 'start', to: 'review' }, { from: 'review', to: 'apply' }],
            },
            diagnostics: [],
            errors: [],
        })
        act(() => {
            useStore.getState().updateRunDetailSession(run.run_id, { isGraphCollapsed: false })
        })
        render(<RunGraphCard run={run} nodeStatusesById={{}} selectedNodeId={null} onSelectNode={vi.fn()} />)

        await screen.findByTestId('rf__node-review')
        const goTo = screen.getByRole('combobox', { name: 'Go to step' })
        expect(within(goTo).getAllByRole('option').map((option) => option.textContent)).toEqual(['Go to step', 'Start', 'Review', 'Apply', 'Failed'])
        const viewport = () => (document.querySelector('.react-flow__viewport') as HTMLElement).style.transform
        const before = viewport()
        fireEvent.change(goTo, { target: { value: 'review' } })
        await waitFor(() => expect(viewport()).not.toBe(before))
        expect(goTo).toHaveValue('')
    })

    it('keeps the view controls out of the canvas and shows the minimap only when asked and while its toggle fits', async () => {
        // React Flow reads its canvas size from offsetWidth/offsetHeight, which jsdom leaves at 0.
        let canvasWidth = 1024
        vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockImplementation(() => canvasWidth)
        vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(() => 400)
        const run = makeRun('run-controls')
        useStore.getState().setRunsSelectedRunId(run.run_id)
        loadRunGraphPreviewMock.mockResolvedValue({
            status: 'ok',
            graph: {
                graph_attrs: {},
                nodes: [{ id: 'start', label: 'Start', shape: 'Mdiamond' }],
                edges: [],
            },
            diagnostics: [],
            errors: [],
        })

        act(() => {
            useStore.getState().updateRunDetailSession(run.run_id, {
                isGraphCollapsed: false,
            })
        })

        render(
            <RunGraphCard
                run={run}
                nodeStatusesById={{}}
                selectedNodeId={null}
                onSelectNode={vi.fn()}
            />,
        )

        await screen.findByTestId('rf__node-start')
        const canvas = screen.getByTestId('run-graph-canvas')
        expect(canvas.querySelector('.react-flow__controls')).toBeNull()
        expect(canvas).not.toContainElement(screen.getByTestId('canvas-view-controls'))
        expect(canvas.querySelector('.react-flow__minimap')).toBeNull()
        await act(async () => {
            screen.getByTestId('canvas-minimap-toggle').click()
        })
        expect(canvas.querySelector('.react-flow__minimap')).not.toBeNull()
        expect(screen.getByTestId('canvas-minimap-toggle')).toHaveAttribute('aria-pressed', 'true')
        // Narrower than its toggle, the minimap goes with it, so it is never left with no way to hide it.
        canvasWidth = 400
        act(() => window.dispatchEvent(new Event('resize')))
        expect(canvas.querySelector('.react-flow__minimap')).toBeNull()
    })

    it('shows stored agent settings on agent nodes including pending ones, uses profile when set, omits unset parts, and shows nothing on non-agent nodes', async () => {
        const run = makeRun('run-agent-settings', {
            status: 'running',
            outcome: null,
            current_node: 'implement',
            agent_settings: {
                implement: {
                    provider: 'claude-code',
                    model: 'claude-opus-5-5[1m]',
                    reasoning_effort: 'high',
                },
                review: {
                    provider: 'openai',
                    model: 'gpt-5.4',
                    reasoning_effort: 'medium',
                },
                acp_check: {
                    provider: 'acp:fake',
                    model: 'harness default',
                    reasoning_effort: null,
                },
                provider_only: {
                    provider: 'codex',
                    model: null,
                    reasoning_effort: null,
                },
            },
        })
        useStore.getState().setRunsSelectedRunId(run.run_id)
        loadRunGraphPreviewMock.mockResolvedValue({
            status: 'ok',
            graph: {
                graph_attrs: {},
                nodes: [
                    { id: 'start', label: 'Start', kind: 'start' },
                    { id: 'implement', label: 'Implement', kind: 'agent_task' },
                    { id: 'review', label: 'Review', kind: 'agent_task' },
                    { id: 'acp_check', label: 'Check', kind: 'agent_task' },
                    { id: 'provider_only', label: 'Fallback', kind: 'agent_task' },
                    { id: 'gate', label: 'Approve', kind: 'human_gate' },
                    { id: 'done', label: 'Done', kind: 'exit' },
                ],
                edges: [
                    { from: 'start', to: 'implement' },
                    { from: 'implement', to: 'review' },
                    { from: 'review', to: 'acp_check' },
                    { from: 'acp_check', to: 'provider_only' },
                    { from: 'provider_only', to: 'gate' },
                    { from: 'gate', to: 'done' },
                ],
            },
            diagnostics: [],
            errors: [],
        })

        render(
            <RunGraphCard
                run={run}
                nodeStatusesById={{ implement: 'running' }}
                selectedNodeId={null}
                onSelectNode={vi.fn()}
            />,
        )

        const implementNode = await screen.findByTestId('rf__node-implement')
        const reviewNode = screen.getByTestId('rf__node-review')
        const acpNode = screen.getByTestId('rf__node-acp_check')
        const providerOnlyNode = screen.getByTestId('rf__node-provider_only')
        const startNode = screen.getByTestId('rf__node-start')
        const gateNode = screen.getByTestId('rf__node-gate')
        const doneNode = screen.getByTestId('rf__node-done')

        // Running node shows provider · model · effort verbatim and exposes full text as tooltip/title.
        const implementLine = within(implementNode).getByTestId('node-agent-settings')
        expect(implementLine).toHaveTextContent('claude-code · claude-opus-5-5[1m] · high')
        expect(implementLine).toHaveAttribute('title', 'claude-code · claude-opus-5-5[1m] · high')
        expect(implementNode.querySelector('[data-node-id="implement"]')).toHaveAttribute(
            'title',
            'claude-code · claude-opus-5-5[1m] · high',
        )

        // Pending (idle) node shows provider · model · effort.
        expect(reviewNode.querySelector('[data-node-id="review"]')).toHaveAttribute('data-node-status', 'idle')
        expect(within(reviewNode).getByTestId('node-agent-settings')).toHaveTextContent('openai · gpt-5.4 · medium')
        expect(reviewNode.querySelector('[data-node-id="review"]')).toHaveAttribute(
            'title',
            'openai · gpt-5.4 · medium',
        )

        // Pending node with no effort omits effort and keeps 'harness default' verbatim.
        expect(within(acpNode).getByTestId('node-agent-settings')).toHaveTextContent('acp:fake · harness default')
        expect(within(providerOnlyNode).getByTestId('node-agent-settings')).toHaveTextContent('codex')

        // Non-agent nodes show no settings line and no node title.
        for (const nonAgent of [startNode, gateNode, doneNode]) {
            expect(within(nonAgent).queryByTestId('node-agent-settings')).not.toBeInTheDocument()
            expect(nonAgent.querySelector('[data-node-id]')).not.toHaveAttribute('title')
        }
    })

    it('does not show parent agent settings on expanded child flow nodes', async () => {
        const run = makeRun('run-expanded-child-settings', {
            agent_settings: {
                implement: {
                    provider: 'claude-code',
                    model: 'claude-opus-5-5[1m]',
                    reasoning_effort: 'high',
                },
            },
        })
        useStore.getState().setRunsSelectedRunId(run.run_id)
        useStore.getState().updateRunDetailSession(run.run_id, { expandChildFlows: true })
        loadRunGraphPreviewMock.mockResolvedValue({
            status: 'ok',
            graph: {
                graph_attrs: {},
                nodes: [
                    { id: 'implement', label: 'Implement', kind: 'agent_task' },
                    { id: 'manager', label: 'Subflow', kind: 'subflow' },
                ],
                edges: [{ from: 'implement', to: 'manager' }],
                child_previews: {
                    manager: {
                        flow_name: 'child.yaml',
                        flow_label: 'Child Flow',
                        graph: {
                            nodes: [{ id: 'implement', label: 'Child Implement', kind: 'agent_task' }],
                            edges: [],
                        },
                    },
                },
            },
            diagnostics: [],
            errors: [],
        })

        render(<RunGraphCard run={run} nodeStatusesById={{}} selectedNodeId={null} onSelectNode={vi.fn()} />)

        const parentNode = await screen.findByTestId('rf__node-implement')
        const childNode = screen.getByTestId('rf__node-__child_preview__manager__implement')
        expect(within(parentNode).getByTestId('node-agent-settings')).toHaveTextContent('claude-code · claude-opus-5-5[1m] · high')
        expect(within(childNode).queryByTestId('node-agent-settings')).not.toBeInTheDocument()
    })

    it('shows no settings line on agent nodes when the run record has no agent_settings', async () => {
        const run = makeRun('run-without-agent-settings')
        useStore.getState().setRunsSelectedRunId(run.run_id)
        loadRunGraphPreviewMock.mockResolvedValue({
            status: 'ok',
            graph: {
                graph_attrs: {},
                nodes: [{ id: 'implement', label: 'Implement', kind: 'agent_task' }],
                edges: [],
            },
            diagnostics: [],
            errors: [],
        })

        render(<RunGraphCard run={run} nodeStatusesById={{}} selectedNodeId={null} onSelectNode={vi.fn()} />)

        const implementNode = await screen.findByTestId('rf__node-implement')
        expect(within(implementNode).queryByTestId('node-agent-settings')).not.toBeInTheDocument()
        expect(implementNode.querySelector('[data-node-id="implement"]')).not.toHaveAttribute('title')
    })

    it('renders map nodes with their distinct frame and expands their child_previews', async () => {
        const run = makeRun('run-map-graph', {
            status: 'completed',
            outcome: 'success',
            current_node: 'done',
        })
        useStore.getState().setRunsSelectedRunId(run.run_id)
        useStore.getState().updateRunDetailSession(run.run_id, { expandChildFlows: true })
        loadRunGraphPreviewMock.mockResolvedValue({
            status: 'ok',
            graph: {
                graph_attrs: {},
                nodes: [
                    { id: 'start', label: 'Start', kind: 'start' },
                    { id: 'fan_items', label: 'Fan Items', kind: 'map' },
                    { id: 'done', label: 'Done', kind: 'exit' },
                ],
                edges: [
                    { from: 'start', to: 'fan_items' },
                    { from: 'fan_items', to: 'done' },
                ],
                child_previews: {
                    fan_items: {
                        flow_name: 'workers/item',
                        flow_label: 'Item Worker',
                        graph: {
                            nodes: [{ id: 'work', label: 'Work Item', kind: 'agent_task' }],
                            edges: [],
                        },
                    },
                },
            },
            diagnostics: [],
            errors: [],
        })

        render(<RunGraphCard run={run} nodeStatusesById={{ fan_items: 'success' }} selectedNodeId={null} onSelectNode={vi.fn()} />)

        const mapNode = await screen.findByTestId('rf__node-fan_items')
        expect(within(mapNode).getByTestId('workflow-node-frame-layers')).toBeInTheDocument()
        expect(within(mapNode).getByText('Fan Items')).toBeInTheDocument()
        expect(screen.getByTestId('rf__node-__child_preview__fan_items__work')).toBeInTheDocument()
    })
})


it('rejects a delayed graph failure after its session is removed and recreated', async () => {
    useStore.setState(useStore.getInitialState(), true)
    const run = makeRun('recreated')
    useStore.getState().setRunsSelectedRunId(run.run_id)
    let rejectPreview!: (error: Error) => void
    loadRunGraphPreviewMock.mockImplementation(() => new Promise((_, reject) => { rejectPreview = reject }))
    const error = vi.spyOn(console, 'error').mockImplementation(() => {})
    render(<RunGraphCard run={run} nodeStatusesById={{}} selectedNodeId={null} onSelectNode={() => {}} />)
    act(() => {
        useStore.getState().clearRunDetailSession(run.run_id)
        useStore.getState().setRunsSelectedRunId(run.run_id)
    })
    await act(async () => rejectPreview(new Error('obsolete graph failure')))
    expect(useStore.getState().runDetailSessionsByRunId[run.run_id].graphError).toBeNull()
    error.mockRestore()
})

it('retains a cached graph on refresh failure and hides it when the child variant changes', async () => {
    useStore.setState(useStore.getInitialState(), true)
    const run = makeRun('cached-variant')
    useStore.getState().setRunsSelectedRunId(run.run_id)
    useStore.getState().updateRunDetailSession(run.run_id, {
        graphExpanded: false, graphStatus: 'ready',
        graphNodes: [{ id: 'cached', type: 'default', position: { x: 0, y: 0 }, data: { label: 'Cached graph node' } }],
    })
    let rejectPreview!: (error: Error) => void
    loadRunGraphPreviewMock.mockImplementation(() => new Promise((_, reject) => { rejectPreview = reject }))
    const error = vi.spyOn(console, 'error').mockImplementation(() => {})
    render(<RunGraphCard run={run} nodeStatusesById={{}} selectedNodeId={null} onSelectNode={() => {}} />)
    expect(screen.getByText('Cached graph node')).toBeInTheDocument()
    await act(async () => rejectPreview(new Error('refresh failure')))
    expect(screen.getByText('Cached graph node')).toBeInTheDocument()
    const calls = loadRunGraphPreviewMock.mock.calls.length
    act(() => screen.getByTestId('run-graph-refresh-button').click())
    expect(loadRunGraphPreviewMock.mock.calls.length).toBe(calls + 1)
    act(() => useStore.getState().updateRunDetailSession(run.run_id, { expandChildFlows: true }))
    expect(screen.queryByText('Cached graph node')).not.toBeInTheDocument()
    expect(useStore.getState().runDetailSessionsByRunId[run.run_id].graphNodes).toHaveLength(1)
    error.mockRestore()
})
