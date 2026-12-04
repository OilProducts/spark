import { CanvasSessionModeProvider } from '@/features/workflow-canvas/canvasSessionContext'
import { nodeTypes } from '@/features/workflow-canvas/flowCanvasShared'
import { Sidebar } from '@/features/editor/Sidebar'
import { useStore } from '@/store'
import { ReactFlow, ReactFlowProvider, type Node, useEdgesState, useNodesState } from '@xyflow/react'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const { fetchFlowListMock, deleteFlowMock } = vi.hoisted(() => ({
    fetchFlowListMock: vi.fn(async () => ['shape-test.dot']),
    deleteFlowMock: vi.fn(async () => undefined),
}))

vi.mock('@/lib/api/attractorApi', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@/lib/api/attractorApi')>()
    return {
        ...actual,
        fetchFlowListValidated: fetchFlowListMock,
        deleteFlowValidated: deleteFlowMock,
    }
})

vi.mock('@/lib/useFlowSaveScheduler', () => ({
    useFlowSaveScheduler: () => ({
        scheduleSave: vi.fn(),
        flushPendingSave: vi.fn(),
    }),
}))

const renderWithFlowProvider = (node: ReactNode) =>
    render(<ReactFlowProvider>{node}</ReactFlowProvider>)

const installDomMatrixReadOnlyStub = () => {
    class MockDOMMatrixReadOnly {
        m22: number

        constructor(transform?: string) {
            const scaleMatch = typeof transform === 'string'
                ? transform.match(/scale\(([^)]+)\)/)
                : null
            this.m22 = scaleMatch ? Number.parseFloat(scaleMatch[1]) || 1 : 1
        }
    }

    Object.defineProperty(window, 'DOMMatrixReadOnly', {
        configurable: true,
        writable: true,
        value: MockDOMMatrixReadOnly,
    })
    Object.defineProperty(globalThis, 'DOMMatrixReadOnly', {
        configurable: true,
        writable: true,
        value: MockDOMMatrixReadOnly,
    })
}

    const resetSidebarState = () => {
    useStore.setState({
        activeFlow: 'shape-test.dot',
        executionFlow: null,
        selectedNodeId: 'task',
        selectedEdgeId: null,
        diagnostics: [],
        edgeDiagnostics: {},
        nodeDiagnostics: {},
        editorNodeInspectorSessionsByNodeId: {},
    })
}

const SidebarShapeHarness = ({ nodes }: { nodes: Node[] }) => {
    const [canvasNodes, , onNodesChange] = useNodesState(nodes)
    const [canvasEdges, , onEdgesChange] = useEdgesState([])

    return (
        <CanvasSessionModeProvider mode="editor">
            <div style={{ width: 900, height: 600 }}>
                <ReactFlow
                    nodes={canvasNodes}
                    edges={canvasEdges}
                    onNodesChange={onNodesChange}
                    onEdgesChange={onEdgesChange}
                    nodeTypes={nodeTypes}
                    fitView
                />
            </div>
            <Sidebar />
        </CanvasSessionModeProvider>
    )
}

describe('Sidebar node shape authoring', () => {
    beforeEach(() => {
        cleanup()
        fetchFlowListMock.mockClear()
        deleteFlowMock.mockClear()
        installDomMatrixReadOnlyStub()
        resetSidebarState()
    })

    afterEach(() => {
        cleanup()
    })

    it('updates the rendered node silhouette immediately when node kind changes in the inspector', async () => {
        renderWithFlowProvider(
            <SidebarShapeHarness
                nodes={[
                    {
                        id: 'task',
                        type: 'taskNode',
                        position: { x: 0, y: 0 },
                        selected: true,
                        style: { width: 220, height: 110 },
                        data: {
                            label: 'Task',
                            kind: 'agent_task',
                            shape: 'box',
                            type: 'codergen',
                        },
                    },
                ]}
            />,
        )

        expect(screen.getByTestId('workflow-node-frame-box')).toBeInTheDocument()

        const inspectorPanel = screen.getByTestId('inspector-panel')
        const kindSelect = inspectorPanel.querySelector('select')
        expect(kindSelect).toBeTruthy()
        fireEvent.change(kindSelect as HTMLSelectElement, { target: { value: 'human_gate' } })

        await waitFor(() => {
            expect(screen.getByTestId('workflow-node-frame-hexagon')).toBeInTheDocument()
        })

        fireEvent.change(kindSelect as HTMLSelectElement, { target: { value: 'map' } })

        await waitFor(() => {
            expect(screen.getByTestId('workflow-node-frame-layers')).toBeInTheDocument()
        })
    })

    it('does not expose shape/type drift warnings in the kind-based inspector', async () => {
        renderWithFlowProvider(
            <SidebarShapeHarness
                nodes={[
                    {
                        id: 'task',
                        type: 'taskNode',
                        position: { x: 0, y: 0 },
                        selected: true,
                        style: { width: 220, height: 110 },
                        data: {
                            label: 'Task',
                            kind: 'agent_task',
                            shape: 'box',
                            type: 'wait.human',
                        },
                    },
                ]}
            />,
        )

        expect(screen.queryByTestId('node-shape-type-warning')).not.toBeInTheDocument()
        expect(screen.getByText('Step type')).toBeInTheDocument()
        expect(screen.getByTestId('workflow-node-frame-box')).toBeInTheDocument()
    })

    it('preserves advanced visibility and context drafts across remounts', async () => {
        const initialNodes: Node[] = [
            {
                id: 'task',
                type: 'taskNode',
                position: { x: 0, y: 0 },
                selected: true,
                style: { width: 220, height: 110 },
                data: {
                    label: 'Task',
                    kind: 'agent_task',
                    shape: 'box',
                    type: 'codergen',
                },
            },
        ]
        const firstRender = renderWithFlowProvider(
            <SidebarShapeHarness nodes={initialNodes} />,
        )

        fireEvent.change(screen.getByTestId('node-reads-context-editor-textarea'), {
            target: { value: 'draft.invalid' },
        })
        expect(screen.getByTestId('node-reads-context-editor-error')).toHaveTextContent(
            'Context keys must use the context.* namespace or one Spark supplies, such as parallel.* or internal.*: draft.invalid',
        )

        // What Spark supplies, such as a fan-in's branch results, is a valid read.
        fireEvent.change(screen.getByTestId('node-reads-context-editor-textarea'), {
            target: { value: 'parallel.results\ninternal.project_work_dir' },
        })
        expect(screen.queryByTestId('node-reads-context-editor-error')).toBeNull()
        fireEvent.change(screen.getByTestId('node-reads-context-editor-textarea'), {
            target: { value: 'draft.invalid' },
        })

        fireEvent.click(screen.getByRole('button', { name: 'Show advanced' }))
        expect(screen.getByRole('button', { name: 'Hide advanced' })).toBeVisible()
        expect(screen.getByText('Max retries')).toBeVisible()

        firstRender.unmount()
        renderWithFlowProvider(<SidebarShapeHarness nodes={initialNodes} />)

        await waitFor(() => {
            expect(screen.getByRole('button', { name: 'Hide advanced' })).toBeVisible()
        })
        expect(screen.getByTestId('node-reads-context-editor-textarea')).toHaveValue('draft.invalid')
        expect(screen.getByTestId('node-reads-context-editor-error')).toHaveTextContent(
            'Context keys must use the context.* namespace or one Spark supplies, such as parallel.* or internal.*: draft.invalid',
        )
        expect(screen.getByText('Max retries')).toBeVisible()
    })

    it('keeps the stored context keys when the first inspector edit is the advanced toggle', () => {
        useStore.setState({ preferredAdvancedControls: false })
        renderWithFlowProvider(
            <SidebarShapeHarness
                nodes={[
                    {
                        id: 'task',
                        type: 'taskNode',
                        position: { x: 0, y: 0 },
                        selected: true,
                        style: { width: 220, height: 110 },
                        data: {
                            label: 'Task',
                            kind: 'agent_task',
                            shape: 'box',
                            'spark.reads_context': '["context.request.summary"]',
                            'spark.writes_context': '["context.plan"]',
                        },
                    },
                ]}
            />,
        )

        expect(screen.getByTestId('node-reads-context-editor-textarea')).toHaveValue('context.request.summary')
        fireEvent.click(screen.getByRole('button', { name: 'Show advanced' }))
        expect(screen.getByTestId('node-reads-context-editor-textarea')).toHaveValue('context.request.summary')
        expect(screen.getByTestId('node-writes-context-editor-textarea')).toHaveValue('context.plan')
    })
})
