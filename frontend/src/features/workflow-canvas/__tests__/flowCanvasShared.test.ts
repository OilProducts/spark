import { buildHydratedFlowGraph, layoutWithElk } from '@/features/workflow-canvas/flowCanvasShared'
import { filterAuthoredEdges, filterAuthoredNodes } from '@/features/workflow-canvas/derivedPreview'
import { routeLabels } from '@/features/workflow-canvas/ValidationEdge'
import { buildFlowLayoutFromNodesAndEdges, EDGE_RENDER_ROUTE_KEY, readNodeRect } from '@/lib/flowLayout'
import type { PreviewResponsePayload } from '@/lib/api/attractorApi'
import {
    buildCanonicalFlowModelFromEditorState,
    buildFlowDefinitionFromCanonicalFlowModel,
    duplicateDecisionsInFlow,
    type CanonicalEditorStateInput,
} from '@/lib/canonicalFlowModel'
import type { EdgeRoute } from '@/lib/edgeRouting'
import { formatDecisionMap, parseDecisionMap } from '@/lib/flowContracts'
import { describe, expect, it } from 'vitest'

type LooseRecord = Record<string, unknown>

interface LooseFlowNode extends LooseRecord {
    kind?: string
    label?: string
    config?: LooseRecord & { kind?: string; flow_ref?: string; prompt?: string; branches?: string[]; join?: string }
    extensions?: LooseRecord
    execution?: LooseRecord
    routes?: Record<string, LooseFlowRoute>
}

interface LooseFlowRoute extends LooseRecord {
    to: string
    description?: string
    label?: string
    extensions?: LooseRecord
}

interface LooseFlowDefinition extends LooseRecord {
    title?: string
    goal?: string
    metadata?: LooseRecord
    defaults?: {
        llm_model?: string
        llm_provider?: string
        reasoning_effort?: string
    }
    nodes?: Record<string, LooseFlowNode>
}

// The FlowDefinition the editor saves for this canvas state.
function buildFlow(
    flowName: string,
    nodes: CanonicalEditorStateInput['nodes'],
    edges: CanonicalEditorStateInput['edges'],
    flowMetadata: CanonicalEditorStateInput['flowMetadata'],
    flow: CanonicalEditorStateInput['flow'] = null,
) {
    return buildFlowDefinitionFromCanonicalFlowModel(
        flowName,
        buildCanonicalFlowModelFromEditorState(flowName, { nodes, edges, flowMetadata, flow }),
    ) as LooseFlowDefinition & { nodes: Record<string, LooseFlowNode>; inputs?: unknown }
}

// The server's derived preview edges: every route, then a fork's branches and join.
function previewEdges(flow: LooseFlowDefinition) {
    return Object.entries(flow.nodes ?? {}).flatMap(([from, node]) => [
        ...Object.entries(node.routes ?? {}).map(([decision, route]) => ({
            source: from, target: route.to, from, to: route.to, kind: 'route', decision,
            description: route.description ?? '', label: route.label ?? '',
        })),
        ...(node.kind === 'parallel'
            ? [
                ...(node.config?.branches ?? []).map((to) => ({ source: from, target: to, from, to, kind: 'branch', decision: null, description: '', label: '' })),
                { source: from, target: node.config?.join, from, to: node.config?.join, kind: 'join', decision: null, description: '', label: '' },
            ]
            : []),
    ])
}

function flowDefinitionToPreviewGraph(flow: LooseFlowDefinition): NonNullable<PreviewResponsePayload['graph']> {
    const graphAttrs = {
        ...(flow.metadata ?? {}),
        label: flow.title,
        goal: flow.goal,
        llm_model: flow.defaults?.llm_model,
        llm_provider: flow.defaults?.llm_provider,
        reasoning_effort: flow.defaults?.reasoning_effort,
    }
    const nodes = Object.entries(flow.nodes ?? {}).map(([id, typedNode]) => {
        return {
            ...(typedNode.extensions ?? {}),
            ...(typedNode.execution ?? {}),
            id,
            label: typedNode.label,
            kind: typedNode.kind,
            type: typedNode.kind === 'subflow' ? 'stack.manager_loop' : typedNode.kind,
            prompt: typedNode.config?.prompt,
        }
    })
    return {
        metadata: graphAttrs,
        nodes,
        edges: previewEdges(flow),
    }
}

function getRenderRoute(edge: { data?: Record<string, unknown> | undefined }): EdgeRoute | null {
    const route = edge.data?.[EDGE_RENDER_ROUTE_KEY]
    if (!Array.isArray(route)) {
        return null
    }
    const normalized = route
        .map((point) => {
            if (
                !point
                || typeof point !== 'object'
                || !Number.isFinite((point as { x?: unknown }).x)
                || !Number.isFinite((point as { y?: unknown }).y)
            ) {
                return null
            }
            return {
                x: (point as { x: number }).x,
                y: (point as { y: number }).y,
            }
        })
        .filter((point): point is EdgeRoute[number] => point !== null)

    return normalized.length >= 2 ? normalized : null
}

describe('flowCanvasShared', () => {
    it('hydrates mixed-kind graphs with kind-derived node types and dimensions', () => {
        const preview: PreviewResponsePayload = {
            status: 'ok',
            graph: {
                metadata: {},
                nodes: [
                    { id: 'start', label: 'Start', kind: 'start' },
                    { id: 'human', label: 'Human', kind: 'human_gate' },
                    { id: 'manager', label: 'Manager', kind: 'subflow' },
                    { id: 'custom', label: 'Custom', kind: 'custom' },
                ],
                edges: [],
            },
        }

        const hydrated = buildHydratedFlowGraph('shape-canvas.yaml', preview, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        })

        expect(hydrated).not.toBeNull()
        expect(hydrated?.nodes).toMatchObject([
            {
                id: 'start',
                type: 'startNode',
                style: { width: 168, height: 92 },
                data: { shape: 'Mdiamond' },
            },
            {
                id: 'human',
                type: 'humanGateNode',
                style: { width: 228, height: 92 },
                data: { shape: 'hexagon' },
            },
            {
                id: 'manager',
                type: 'managerNode',
                style: { width: 212, height: 104 },
                data: { shape: 'house' },
            },
            {
                id: 'custom',
                type: 'taskNode',
                style: { width: 200, height: 84 },
                data: { shape: 'box' },
            },
        ])
    })

    it('routes fan-in to distinct ports and keeps a self-loop outside its step', async () => {
        const preview: PreviewResponsePayload = {
            status: 'ok',
            graph: {
                metadata: {},
                nodes: [
                    { id: 'start', label: 'Start', shape: 'Mdiamond' },
                    { id: 'left', label: 'Left', shape: 'box' },
                    { id: 'right', label: 'Right', shape: 'box' },
                    { id: 'join', label: 'Join', shape: 'tripleoctagon' },
                ],
                edges: [
                    { from: 'start', to: 'left' },
                    { from: 'start', to: 'right' },
                    { from: 'left', to: 'join' },
                    { from: 'right', to: 'join' },
                    { from: 'left', to: 'left', label: 'Retry' },
                ],
            },
        }

        const hydrated = buildHydratedFlowGraph('routing-canvas.yaml', preview, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        })

        expect(hydrated).not.toBeNull()
        const layoutGraph = await layoutWithElk(hydrated?.nodes ?? [], hydrated?.edges ?? [])
        expect(layoutGraph.layout.edgeLayouts).not.toEqual({})
        const { start, left, right, join } = layoutGraph.layout.nodePositions
        expect(start.y).toBeLessThan(Math.min(left.y, right.y))
        expect(join.y).toBeGreaterThan(Math.max(left.y, right.y))
        expect(layoutGraph.edges).toHaveLength(5)
        for (const edge of layoutGraph.edges) {
            expect(getRenderRoute(edge)).not.toBeNull()
        }
        const repeatLayout = await layoutWithElk(hydrated?.nodes ?? [], hydrated?.edges ?? [])
        expect(repeatLayout.layout).toEqual(layoutGraph.layout)

        const leftJoinRoute = getRenderRoute(
            layoutGraph.edges.find((edge) => edge.source === 'left' && edge.target === 'join') ?? {},
        )
        const rightJoinRoute = getRenderRoute(
            layoutGraph.edges.find((edge) => edge.source === 'right' && edge.target === 'join') ?? {},
        )

        expect(leftJoinRoute?.at(-1)).not.toEqual(rightJoinRoute?.at(-1))

        const loop = layoutGraph.edges.find((edge) => edge.source === 'left' && edge.target === 'left')
        expect(loop?.label).toBe('Retry')
        const route = getRenderRoute(loop ?? {}) ?? []
        const rect = readNodeRect(layoutGraph.nodes.find((node) => node.id === 'left')!)
        const rightEdge = rect.x + rect.width
        expect(route[0]).not.toEqual(route.at(-1))
        for (const port of [route[0], route.at(-1)]) {
            expect(port?.x).toBe(rightEdge)
            expect(port?.y).toBeGreaterThanOrEqual(rect.y)
            expect(port?.y).toBeLessThanOrEqual(rect.y + rect.height)
        }
        const routeXs = route.map(({ x }) => x)
        expect(Math.min(...routeXs)).toBeGreaterThanOrEqual(rightEdge)
        expect(Math.max(...routeXs)).toBeGreaterThan(rightEdge)
    })

    it('restores saved node positions and routed edges when saved layout exists', async () => {
        const preview: PreviewResponsePayload = {
            status: 'ok',
            graph: {
                metadata: {},
                nodes: [
                    { id: 'start', label: 'Start', shape: 'Mdiamond' },
                    { id: 'task', label: 'Task', shape: 'box' },
                    { id: 'exit', label: 'Exit', shape: 'Msquare' },
                ],
                edges: [
                    { from: 'start', to: 'task' },
                    { from: 'task', to: 'exit' },
                ],
            },
        }

        const hydrated = buildHydratedFlowGraph('restore-layout.yaml', preview, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        })

        expect(hydrated).not.toBeNull()
        const firstLayout = await layoutWithElk(hydrated?.nodes ?? [], hydrated?.edges ?? [])
        const movedTask = { x: 500, y: 180 }
        const movedNodes = firstLayout.nodes.map((node) => node.id === 'task' ? { ...node, position: movedTask } : node)
        const { layout: savedLayout } = buildFlowLayoutFromNodesAndEdges(movedNodes, firstLayout.edges)
        expect(savedLayout.nodePositions.task).not.toEqual(firstLayout.layout.nodePositions.task)
        // Keep the endpoints, but take a detour between the steps that fresh routing would skip.
        const savedEdge = savedLayout.edgeLayouts['start->task#0']
        const [from] = savedEdge.route
        const to = savedEdge.route.at(-1)!
        const detourX = to.x + 120
        savedEdge.route = [
            from,
            { x: from.x, y: from.y + 16 },
            { x: detourX, y: from.y + 16 },
            { x: detourX, y: to.y - 16 },
            { x: to.x, y: to.y - 16 },
            to,
        ]

        const restored = await layoutWithElk(hydrated?.nodes ?? [], hydrated?.edges ?? [], { savedLayout })
        expect(restored.nodes.find((node) => node.id === 'task')?.position).toEqual(movedTask)
        expect(restored.layout.edgeLayouts).toEqual(savedLayout.edgeLayouts)
        const restoredEdge = restored.edges.find((edge) => edge.source === 'start' && edge.target === 'task')
        expect(getRenderRoute(restoredEdge ?? {})).toEqual(savedEdge.route)
    })

    it('routes reciprocal edges as distinct polylines', async () => {
        const preview: PreviewResponsePayload = {
            status: 'ok',
            graph: {
                metadata: {},
                nodes: [
                    { id: 'implement', label: 'Implement', shape: 'box' },
                    { id: 'evaluate', label: 'Evaluate', shape: 'box' },
                ],
                edges: [
                    { from: 'implement', to: 'evaluate' },
                    { from: 'evaluate', to: 'implement', label: 'Fix' },
                ],
            },
        }

        const hydrated = buildHydratedFlowGraph('software-development/implement-change-request.yaml', preview, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        })

        expect(hydrated).not.toBeNull()
        const layoutGraph = await layoutWithElk(hydrated?.nodes ?? [], hydrated?.edges ?? [])
        const forwardRoute = getRenderRoute(
            layoutGraph.edges.find((edge) => edge.source === 'implement' && edge.target === 'evaluate') ?? {},
        )
        const backRoute = getRenderRoute(
            layoutGraph.edges.find((edge) => edge.source === 'evaluate' && edge.target === 'implement') ?? {},
        )

        expect(forwardRoute).not.toBeNull()
        expect(backRoute).not.toBeNull()
        expect(backRoute).not.toEqual(forwardRoute)
    })

    it('adds and routes a single level of namespaced child previews only when expanded', async () => {
        const preview: PreviewResponsePayload = {
            status: 'ok',
            graph: {
                metadata: {},
                nodes: [
                    { id: 'start', label: 'Start', shape: 'Mdiamond' },
                    { id: 'manager', label: 'Manager', shape: 'house', type: 'stack.manager_loop' },
                ],
                edges: [
                    { from: 'start', to: 'manager' },
                ],
                child_previews: {
                    manager: {
                        flow_name: 'child-worker.yaml',
                        flow_path: '/tmp/child-worker.yaml',
                        flow_label: 'Child Worker',
                        read_only: true,
                        provenance: 'derived_child_preview',
                        graph: {
                            metadata: {},
                            nodes: [
                                { id: 'child_start', label: 'Child Start', shape: 'Mdiamond' },
                                { id: 'nested_manager', label: 'Nested Manager', shape: 'house', type: 'stack.manager_loop' },
                            ],
                            edges: [
                                { from: 'child_start', to: 'nested_manager' },
                            ],
                            child_previews: {
                                nested_manager: {
                                    flow_name: 'grandchild.yaml',
                                    flow_path: '/tmp/grandchild.yaml',
                                    flow_label: 'Grandchild',
                                    graph: {
                                        metadata: {},
                                        nodes: [
                                            { id: 'grandchild_start', label: 'Grandchild Start', shape: 'Mdiamond' },
                                        ],
                                        edges: [],
                                    },
                                },
                            },
                        },
                    },
                },
            },
        }

        const defaults = {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        }
        const collapsed = buildHydratedFlowGraph('parent.yaml', preview, defaults)
        expect(collapsed?.nodes.map((node) => node.id)).toEqual(['start', 'manager'])
        const hydrated = buildHydratedFlowGraph('parent.yaml', preview, defaults, { expandChildren: true })

        expect(hydrated).not.toBeNull()
        expect(hydrated?.nodes.map((node) => node.id)).toEqual(expect.arrayContaining([
            'start',
            'manager',
            '__child_preview_cluster__manager',
            '__child_preview__manager__child_start',
            '__child_preview__manager__nested_manager',
        ]))
        expect(hydrated?.nodes.find((node) => node.id === '__child_preview__manager__child_start')?.selectable).toBe(false)
        expect(hydrated?.nodes.find((node) => node.id === '__child_preview_cluster__manager')?.data).toMatchObject({
            label: 'Child Worker',
        })
        expect(hydrated?.nodes.some((node) => node.id.includes('grandchild'))).toBe(false)
        expect(hydrated?.edges.find((edge) => edge.id === 'e-manager-child-preview-link')).toMatchObject({
            source: 'manager',
            target: '__child_preview__manager__child_start',
        })
        const layout = await layoutWithElk(hydrated?.nodes ?? [], hydrated?.edges ?? [])
        const childLink = layout.edges.find((edge) => edge.id === 'e-manager-child-preview-link')
        expect(getRenderRoute(childLink ?? {})).not.toBeNull()
        const childRoute = layout.edges.find((edge) => edge.source === '__child_preview__manager__child_start'
            && edge.target === '__child_preview__manager__nested_manager')
        expect(getRenderRoute(childRoute ?? {})).not.toBeNull()
    })

    it('hydrates typed FlowDefinition previews, expands children, and round-trips the FlowDefinition without metadata loss', () => {
        const flow = {
            schema_version: '2',
            id: 'typed_parent',
            title: 'Typed Parent',
            description: 'Typed description',
            goal: 'Typed goal',
            inputs: [
                {
                    key: 'context.ticket',
                    label: 'Ticket',
                    type: 'string',
                    description: 'Ticket id',
                    required: true,
                    default: 'SP-1',
                },
            ],
            defaults: {
                max_retries: 2,
                llm_model: 'gpt-5.4',
                llm_provider: 'openai',
                reasoning_effort: 'high',
            },
            nodes: {
                start: {
                    kind: 'start',
                    label: 'Start',
                    config: { kind: 'start' },
                    ui: { x: 10, y: 20 },
                    routes: { next: { to: 'review', description: 'Enter the first workflow step.', extensions: { lane: 'main' } } },
                },
                review: {
                    kind: 'human_gate',
                    label: 'Human Review',
                    description: 'Approval point',
                    config: {
                        kind: 'human_gate',
                        prompt: 'Approve?',
                    },
                    retry: { max_retries: 1 },
                    execution: { llm_model: 'gpt-5.4-mini' },
                    routes: {
                        approve: { to: 'child', label: 'Approve', description: 'The proposal is approved.' },
                        reject: { to: 'done', label: 'Reject', description: 'The proposal is rejected.' },
                    },
                },
                child: {
                    kind: 'subflow',
                    label: 'Child Flow',
                    config: {
                        kind: 'subflow',
                        flow_ref: 'child.yaml',
                        input_map: { 'context.ticket': 'context.ticket' },
                        output_map: { 'context.verdict': 'context.child_verdict' },
                        results: { completed: 'child_completed' },
                    },
                    routes: { child_completed: { to: 'done', description: 'The child flow completed.' } },
                },
                done: {
                    kind: 'exit',
                    label: 'Done',
                    config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } },
                },
            },
            metadata: { owner: 'workflow-team' },
        }
        const childFlow = {
            schema_version: '2',
            id: 'typed_child',
            title: 'Typed Child',
            nodes: {
                child_start: {
                    kind: 'start',
                    label: 'Child Start',
                    config: { kind: 'start' },
                    routes: { next: { to: 'child_done', description: 'Enter the first workflow step.' } },
                },
                child_done: { kind: 'exit', label: 'Child Done', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } } },
            },
        }
        const preview: PreviewResponsePayload = {
            status: 'ok',
            flow,
            graph: {
                ...flowDefinitionToPreviewGraph(flow),
                child_previews: {
                    child: {
                        flow_name: 'child.yaml',
                        flow_path: '/tmp/child.yaml',
                        flow_label: 'Typed Child',
                        graph: flowDefinitionToPreviewGraph(childFlow),
                    },
                },
            },
        }

        const hydrated = buildHydratedFlowGraph('typed-parent.yaml', preview, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        }, {
            expandChildren: true,
        })

        expect(hydrated).not.toBeNull()
        expect(hydrated?.nodes.find((node) => node.id === 'start')).toMatchObject({
            type: 'startNode',
            data: { kind: 'start', config: { kind: 'start' } },
        })
        expect(hydrated?.nodes.find((node) => node.id === 'review')).toMatchObject({
            type: 'humanGateNode',
            data: {
                kind: 'human_gate',
                prompt: 'Approve?',
                retry: { max_retries: 1 },
                execution: { llm_model: 'gpt-5.4-mini' },
            },
        })
        expect(hydrated?.nodes.find((node) => node.id === 'child')).toMatchObject({
            type: 'managerNode',
            data: { kind: 'subflow', flow_ref: 'child.yaml' },
        })
        expect(hydrated?.nodes.find((node) => node.id === 'done')).toMatchObject({
            type: 'exitNode',
            data: { kind: 'exit' },
        })
        expect(hydrated?.nodes.some((node) => node.id === '__child_preview__child__child_start')).toBe(true)

        const roundTripped = buildFlow(
            'typed-parent.yaml',
            filterAuthoredNodes(hydrated?.nodes ?? []),
            filterAuthoredEdges(hydrated?.edges ?? []),
            hydrated?.flowMetadata ?? {},
            hydrated?.flow,
        )

        expect(roundTripped).toMatchObject({
            schema_version: '2',
            id: 'typed_parent',
            title: 'Typed Parent',
            description: 'Typed description',
            goal: 'Typed goal',
            defaults: {
                max_retries: 2,
                llm_model: 'gpt-5.4',
                llm_provider: 'openai',
                reasoning_effort: 'high',
            },
            metadata: { owner: 'workflow-team' },
        })
        expect(roundTripped.inputs).toEqual(flow.inputs)
        expect(roundTripped.nodes.review).toMatchObject({
            kind: 'human_gate',
            label: 'Human Review',
            description: 'Approval point',
            config: {
                kind: 'human_gate',
                prompt: 'Approve?',
            },
            retry: { max_retries: 1 },
            execution: { llm_model: 'gpt-5.4-mini' },
        })
        expect(roundTripped.nodes.child.config).toEqual(flow.nodes.child.config)
        for (const [nodeId, node] of Object.entries(flow.nodes)) {
            expect(roundTripped.nodes[nodeId].routes).toEqual((node as LooseFlowNode).routes)
        }
        expect(roundTripped.nodes.done.config).toEqual(flow.nodes.done.config)
        expect(roundTripped).not.toHaveProperty('edges')
    })

    it('keeps role a node field so editing one role-bearing node leaves the others unchanged', () => {
        const done = { done: { to: 'done', description: 'Reviewed.' } }
        const flow = {
            schema_version: '2',
            id: 'roles',
            title: 'Roles',
            nodes: {
                start: { kind: 'start', label: 'Start', config: { kind: 'start' }, routes: { next: { to: 'first', description: 'Enter the first workflow step.' } } },
                first: { kind: 'agent_task', label: 'First', role: 'reviewer', config: { kind: 'agent_task', prompt: 'Review A.' }, contracts: { response: 'decision_envelope' }, routes: { done: { to: 'second', description: 'Reviewed.' } } },
                second: { kind: 'agent_task', label: 'Second', role: 'reviewer', config: { kind: 'agent_task', prompt: 'Review B.' }, contracts: { response: 'decision_envelope' }, routes: done },
                done: { kind: 'exit', label: 'Done', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } } },
            },
        }
        const hydrated = buildHydratedFlowGraph('roles', { status: 'ok', flow, graph: flowDefinitionToPreviewGraph(flow) }, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        })
        const edited = (hydrated?.nodes ?? []).map((node) => (
            node.id === 'first' ? { ...node, data: { ...node.data, prompt: 'Review A twice.' } } : node
        ))
        const saved = buildFlow('roles', edited, hydrated?.edges ?? [], hydrated?.flowMetadata ?? {}, hydrated?.flow)

        expect(saved.nodes.second).toEqual(flow.nodes.second)
        expect(saved.nodes.done).toEqual(flow.nodes.done)
        expect(saved.nodes.first).toEqual({ ...flow.nodes.first, config: { kind: 'agent_task', prompt: 'Review A twice.' } })
    })

    it('saves a cleared Session as absent while preserving or renaming it otherwise', () => {
        const flow = {
            schema_version: '2',
            id: 'sessions',
            title: 'Sessions',
            nodes: {
                start: { kind: 'start', label: 'Start', config: { kind: 'start' }, routes: { next: { to: 'work', description: 'Enter the first workflow step.' } } },
                work: { kind: 'agent_task', label: 'Work', runtime: { session: 'implementer' }, config: { kind: 'agent_task', prompt: 'Work.' }, routes: { done: { to: 'done', description: 'Worked.' } } },
                done: { kind: 'exit', label: 'Done', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } } },
            },
        }
        const saveWith = (source: typeof flow, edit: (data: Record<string, unknown>) => Record<string, unknown>) => {
            const hydrated = buildHydratedFlowGraph('sessions', { status: 'ok', flow: source, graph: flowDefinitionToPreviewGraph(source) }, {
                llm_model: '',
                llm_provider: '',
                reasoning_effort: '',
            })
            const edited = (hydrated?.nodes ?? []).map((node) => (
                node.id === 'work' ? { ...node, data: edit({ ...node.data }) } : node
            ))
            return buildFlow('sessions', edited, hydrated?.edges ?? [], hydrated?.flowMetadata ?? {}, hydrated?.flow)
        }

        const preserved = saveWith(flow, (data) => data)
        expect(preserved.nodes.work.runtime).toEqual({ session: 'implementer' })
        const withoutAttr = saveWith(flow, (data) => {
            delete data.session
            return data
        })
        expect(withoutAttr.nodes.work.runtime).toEqual({ session: 'implementer' })

        const renamed = saveWith(flow, (data) => ({ ...data, session: 'reviewer' }))
        expect(renamed.nodes.work.runtime).toEqual({ session: 'reviewer' })

        const cleared = saveWith(flow, (data) => ({ ...data, session: '' }))
        expect(cleared.nodes.work.runtime?.session).toBeUndefined()
        const reloaded = saveWith(cleared as typeof flow, (data) => data)
        expect(reloaded.nodes.work.runtime?.session).toBeUndefined()

        const isolated = saveWith(flow, (data) => ({ ...data, session: '', isolated: true, model_profile: 'review' }))
        expect(isolated.nodes.work.runtime).toEqual({ isolated: true })
        expect(isolated.nodes.work.model_profile).toBe('review')
        expect(isolated.nodes.work.extensions).toBeUndefined()
        const reset = saveWith(isolated as typeof flow, (data) => {
            expect(data.isolated).toBe(true)
            expect(data.model_profile).toBe('review')
            return { ...data, isolated: false, model_profile: '' }
        })
        expect(reset.nodes.work.runtime?.isolated).toBeUndefined()
        expect(reset.nodes.work.model_profile).toBeUndefined()
    })

    it('saves cleared flow inputs, defaults, metadata and node fields as cleared, and the result settings where the runtime reads them', () => {
        const flow = {
            schema_version: '2',
            id: 'cleared',
            title: 'Cleared',
            inputs: [{ key: 'context.request.version', label: 'Version', type: 'string', required: true }],
            defaults: { llm_model: 'model-a', llm_provider: 'provider-a', reasoning_effort: 'high', max_retries: 2 },
            metadata: { team: 'ops', 'spark.result_node': 'work' },
            nodes: {
                start: { kind: 'start', label: 'Start', config: { kind: 'start' }, routes: { next: { to: 'work', description: 'Enter the first workflow step.' } } },
                work: { kind: 'agent_task', label: 'Work', description: 'Does the work.', execution: { llm_model: 'model-b', reasoning_effort: 'low' }, retry: { max_retries: 3 }, runtime: { class: 'heavy' }, config: { kind: 'agent_task', prompt: 'Work.' }, contracts: { response: 'decision_envelope', reads_context: ['context.request.version'] }, routes: { done: { to: 'done', description: 'Worked.' } } },
                done: { kind: 'exit', label: 'Done', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } } },
            },
        }
        const hydrated = buildHydratedFlowGraph('cleared', { status: 'ok', flow, graph: flowDefinitionToPreviewGraph(flow) }, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        })
        const unchanged = buildFlow('cleared', hydrated?.nodes ?? [], hydrated?.edges ?? [], hydrated?.flowMetadata ?? {}, hydrated?.flow)
        expect(unchanged.inputs).toEqual(flow.inputs)
        expect(unchanged.defaults).toEqual(flow.defaults)
        expect(unchanged.metadata).toEqual(flow.metadata)
        expect(unchanged.nodes.work).toEqual(flow.nodes.work)

        const metadata = { ...hydrated?.flowMetadata, inputs: '', llm_model: '', llm_provider: '', reasoning_effort: '', max_retries: '' } as Record<string, unknown>
        delete metadata.team
        const nodes = (hydrated?.nodes ?? []).map((node) => {
            if (node.id === 'work') {
                return { ...node, data: { ...node.data, description: '', llm_model: '', reasoning_effort: '', max_retries: '', class: '', 'spark.reads_context': '[]' } }
            }
            if (node.id === 'done') {
                return { ...node, data: { ...node.data, config: { ...(node.data.config as object), result_summary: true, result_summary_prompt: 'Say what shipped.' } } }
            }
            return node
        })
        const saved = buildFlow('cleared', nodes, hydrated?.edges ?? [], metadata, hydrated?.flow)

        expect(saved.inputs).toEqual([])
        expect(saved.defaults ?? {}).toEqual({})
        expect(saved.metadata).toEqual({ 'spark.result_node': 'work' })
        expect(saved.nodes.work).toEqual({
            kind: 'agent_task',
            label: 'Work',
            config: { kind: 'agent_task', prompt: 'Work.' },
            contracts: { response: 'decision_envelope' },
            routes: { done: { to: 'done', description: 'Worked.' } },
        })
        expect(saved.nodes.done.config).toEqual({
            kind: 'exit',
            result: { name: 'completed', outcome: 'success' },
            result_summary: true,
            result_summary_prompt: 'Say what shipped.',
        })
    })

    it('does not materialize implicit node or graph defaults when saving after apply-to-nodes style edits', () => {
        const preview: PreviewResponsePayload = {
            status: 'ok',
            graph: {
                metadata: {
                    label: 'Implement Spec Program',
                },
                nodes: [
                    { id: 'start', label: 'Start', shape: 'Mdiamond' },
                    { id: 'extract_requirements', label: 'Extract Requirements', shape: 'box', prompt: 'Read spec' },
                ],
                edges: [
                    { from: 'start', to: 'extract_requirements' },
                ],
            },
        }

        const hydrated = buildHydratedFlowGraph('implement-spec.yaml', preview, {
            llm_model: 'gpt-5.4',
            llm_provider: 'openai',
            reasoning_effort: 'high',
        })

        expect(hydrated).not.toBeNull()
        expect(hydrated?.flowMetadata.ui_default_llm_model).toBeUndefined()
        expect(hydrated?.nodes[1]?.data).not.toHaveProperty('error_policy')
        expect(hydrated?.nodes[1]?.data).not.toHaveProperty('goal_gate')
        expect(hydrated?.nodes[1]?.data).not.toHaveProperty('auto_status')
        expect(hydrated?.nodes[1]?.data).not.toHaveProperty('allow_partial')

        const updatedNodes = (hydrated?.nodes ?? []).map((node) => ({
            ...node,
            data: {
                ...node.data,
                llm_model: 'gpt-5.4',
                llm_provider: 'openai',
                reasoning_effort: 'high',
            },
        }))
        const saved = JSON.stringify(buildFlow('implement-spec.yaml', updatedNodes, hydrated?.edges ?? [], hydrated?.flowMetadata ?? {}))

        expect(saved).toContain('"llm_model":"gpt-5.4"')
        expect(saved).toContain('"llm_provider":"openai"')
        expect(saved).toContain('"reasoning_effort":"high"')
        expect(saved).not.toContain('"error_policy"')
        expect(saved).not.toContain('"goal_gate"')
        expect(saved).not.toContain('"auto_status"')
        expect(saved).not.toContain('"allow_partial"')
        expect(saved).not.toContain('ui_default_llm_model')
        expect(saved).not.toContain('ui_default_llm_provider')
        expect(saved).not.toContain('ui_default_reasoning_effort')
    })

    it('filters derived child preview nodes and edges out of the saved flow', () => {
        const preview: PreviewResponsePayload = {
            status: 'ok',
            graph: {
                metadata: {},
                nodes: [
                    { id: 'manager', label: 'Manager', shape: 'house', type: 'stack.manager_loop' },
                ],
                edges: [],
                child_previews: {
                    manager: {
                        flow_name: 'child.yaml',
                        flow_path: '/tmp/child.yaml',
                        flow_label: 'Child',
                        graph: {
                            metadata: {},
                            nodes: [
                                { id: 'child_task', label: 'Child Task', shape: 'box' },
                            ],
                            edges: [],
                        },
                    },
                },
            },
        }

        const hydrated = buildHydratedFlowGraph('parent.yaml', preview, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        }, {
            expandChildren: true,
        })

        expect(hydrated).not.toBeNull()
        const saved = buildFlow(
            'parent.yaml',
            filterAuthoredNodes(hydrated?.nodes ?? []),
            filterAuthoredEdges(hydrated?.edges ?? []),
            hydrated?.flowMetadata ?? {},
        )

        expect(Object.keys(saved.nodes)).toEqual(['manager'])
        expect(JSON.stringify(saved)).not.toContain('__child_preview__manager__child_task')
        expect(JSON.stringify(saved)).not.toContain('__child_preview_cluster__')
    })
})

it('serializes and clears reasoning controls in node execution and graph defaults', () => {
    const controls = { reasoning_summary: 'detailed', service_tier: 'fast' }
    const nodes = [{ id: 'work', position: { x: 0, y: 0 }, data: { shape: 'box', prompt: 'hello', ...controls } }]
    const flow = buildFlow('reasoning.yaml', nodes, [], controls)
    expect(flow.defaults).toMatchObject(controls)
    expect(flow.nodes.work.execution).toMatchObject(controls)
    // A reload restores the authored tier to the flow defaults and the node.
    const hydrated = buildHydratedFlowGraph('reasoning.yaml', { status: 'ok', flow, graph: flowDefinitionToPreviewGraph(flow) }, { llm_model: '', llm_provider: '', reasoning_effort: '' })
    expect(hydrated?.flowMetadata.service_tier).toBe('fast')
    expect(hydrated?.nodes.find((node) => node.id === 'work')?.data.service_tier).toBe('fast')
    const cleared = { reasoning_summary: '', service_tier: '' }
    const updated = JSON.stringify(buildFlow('reasoning.yaml', [{ ...nodes[0], data: { ...nodes[0].data, ...cleared } }], [], cleared, flow))
    for (const field of Object.keys(controls)) expect(updated).not.toContain(`"${field}"`)
})

it('saves, reloads and clears harness session controls in node execution and graph defaults, IDs exactly', () => {
    const controls = { 'Mode/ID': 'Auto/Edit' }
    const text = JSON.stringify(controls)
    const nodes = [{ id: 'work', position: { x: 0, y: 0 }, data: { shape: 'box', prompt: 'hello', llm_provider: 'acp:fake', session_config: text } }]
    const flow = buildFlow('controls.yaml', nodes, [], { llm_provider: 'acp:fake', session_config: text })
    expect(flow.defaults?.session_config).toEqual(controls)
    expect(flow.nodes.work.execution?.session_config).toEqual(controls)
    const hydrated = buildHydratedFlowGraph('controls.yaml', { status: 'ok', flow, graph: flowDefinitionToPreviewGraph(flow) }, { llm_model: '', llm_provider: '', reasoning_effort: '' })
    expect(hydrated?.flowMetadata.session_config).toBe(text)
    expect(hydrated?.nodes.find((node) => node.id === 'work')?.data.session_config).toBe(text)
    const cleared = JSON.stringify(buildFlow('controls.yaml', [{ ...nodes[0], data: { ...nodes[0].data, session_config: '' } }], [], { llm_provider: 'acp:fake', session_config: '' }, flow))
    expect(cleared).not.toContain('session_config')
})

describe('schema-2 routes and fork structure', () => {
    const hydrate = (flow: LooseFlowDefinition) => {
        const hydrated = buildHydratedFlowGraph('routes', { status: 'ok', flow, graph: flowDefinitionToPreviewGraph(flow) }, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        })
        if (!hydrated) throw new Error('expected a hydrated graph')
        return hydrated
    }
    const exitNode = (name: string, outcome: string) => ({ kind: 'exit', label: name, config: { kind: 'exit', result: { name, outcome } } })
    const reviewFlow = {
        schema_version: '2',
        id: 'review_loop',
        title: 'Review loop',
        nodes: {
            start: { kind: 'start', label: 'Start', config: { kind: 'start' }, routes: { next: { to: 'review', description: 'Enter the first workflow step.' } } },
            review: {
                kind: 'human_gate',
                label: 'Review',
                config: { kind: 'human_gate', prompt: 'Ship it?' },
                routes: {
                    approve: { to: 'done', label: 'Approve', description: 'Approved for shipping.' },
                    waive: { to: 'done', label: 'Waive', description: 'Shipped without review.' },
                    reject: { to: 'failed', label: 'Reject', description: 'Rejected.' },
                },
            },
            done: exitNode('completed', 'success'),
            failed: exitNode('blocked', 'failure'),
        },
    }

    it('routes each decision, including two decisions to the same node, and saves them back into the routes map', async () => {
        const hydrated = hydrate(reviewFlow)
        const reviewEdges = hydrated.edges.filter((edge) => edge.source === 'review')
        expect(reviewEdges.map((edge) => [edge.target, edge.data?.decision, edge.data?.label])).toEqual([
            ['done', 'approve', 'Approve'],
            ['done', 'waive', 'Waive'],
            ['failed', 'reject', 'Reject'],
        ])
        expect(new Set(reviewEdges.map((edge) => edge.id)).size).toBe(3)

        const layout = await layoutWithElk(hydrated.nodes, hydrated.edges)
        const sameTargetRoutes = layout.edges
            .filter((edge) => edge.source === 'review' && edge.target === 'done')
            .map(getRenderRoute)
        expect(sameTargetRoutes).toHaveLength(2)
        expect(sameTargetRoutes).not.toContain(null)
        expect(sameTargetRoutes[0]).not.toEqual(sameTargetRoutes[1])

        const saved = buildFlow('routes', hydrated.nodes, hydrated.edges, hydrated.flowMetadata, hydrated.flow)
        expect(saved.nodes).toEqual(reviewFlow.nodes)
        expect(saved.schema_version).toBe('2')
        expect(saved).not.toHaveProperty('edges')
        expect(JSON.stringify(saved)).not.toMatch(/"(condition|weight|transition|loop_restart)"/)

        const edited = hydrated.edges.map((edge) => (
            edge.source === 'review' && edge.data?.decision === 'waive'
                ? { ...edge, target: 'failed', data: { ...edge.data, decision: 'defer', description: 'Deferred.', label: 'Defer' } }
                : edge
        ))
        const drawn = { id: 'new-edge', source: 'done', target: 'failed' }
        const resaved = buildFlow('routes', hydrated.nodes, [...edited, drawn], hydrated.flowMetadata, hydrated.flow)
        expect(resaved.nodes.review.routes).toEqual({
            approve: reviewFlow.nodes.review.routes.approve,
            defer: { to: 'failed', label: 'Defer', description: 'Deferred.' },
            reject: reviewFlow.nodes.review.routes.reject,
        })
        // A drawn edge gets a free decision ID and omits an empty description.
        expect(resaved.nodes.done.routes).toEqual({ next: { to: 'failed' } })
    })

    it('omits empty or blank route descriptions when saving while preserving non-empty ones', () => {
        const flow = {
            schema_version: '2',
            id: 'optional_desc',
            title: 'Optional desc',
            nodes: {
                start: { kind: 'start', label: 'Start', config: { kind: 'start' }, routes: { next: { to: 'check' } } },
                check: {
                    kind: 'tool',
                    label: 'Check',
                    config: { kind: 'tool', command: 'true', exit_codes: { '0': 'ok', '1': 'fail' } },
                    routes: {
                        ok: { to: 'done' },
                        fail: { to: 'failed', description: 'Nonzero exit.' },
                    },
                },
                done: exitNode('completed', 'success'),
                failed: exitNode('blocked', 'failure'),
            },
        }
        const hydrated = hydrate(flow)
        const edited = hydrated.edges.map((edge) => (
            edge.source === 'check' && edge.data?.decision === 'ok'
                ? { ...edge, data: { ...edge.data, description: '   ' } }
                : edge
        ))
        const saved = buildFlow('optional_desc', hydrated.nodes, edited, hydrated.flowMetadata, hydrated.flow)
        expect(saved.nodes.start.routes).toEqual({ next: { to: 'check' } })
        expect(saved.nodes.check.routes).toEqual({
            ok: { to: 'done' },
            fail: { to: 'failed', description: 'Nonzero exit.' },
        })
    })

    it('keeps decision IDs that name object properties, such as constructor', () => {
        const hydrated = hydrate(reviewFlow)
        const renamed = hydrated.edges.map((edge) => (
            edge.source === 'review' && edge.data?.decision === 'waive'
                ? { ...edge, data: { ...edge.data, decision: 'constructor' } }
                : edge.source === 'review' && edge.data?.decision === 'reject'
                    ? { ...edge, data: { ...edge.data, decision: 'hasOwnProperty'.toLowerCase() } }
                    : edge
        ))
        const saved = buildFlow('routes', hydrated.nodes, renamed, hydrated.flowMetadata, hydrated.flow)
        expect(Object.keys(saved.nodes.review.routes).sort()).toEqual(['approve', 'constructor', 'hasownproperty'])
        expect(saved.nodes.review.routes.constructor).toEqual({ ...reviewFlow.nodes.review.routes.waive })
        const rehydrated = hydrate(saved)
        expect(rehydrated.edges.filter((edge) => edge.source === 'review').map((edge) => edge.data?.decision).sort())
            .toEqual(['approve', 'constructor', 'hasownproperty'])
    })

    it('never renames a duplicated explicit decision; preview reports it and save refuses it', () => {
        const hydrated = hydrate(reviewFlow)
        const duplicated = hydrated.edges.map((edge) => (
            edge.source === 'review' && edge.data?.decision === 'waive'
                ? { ...edge, data: { ...edge.data, decision: 'approve' } }
                : edge
        ))
        const saved = buildFlow('routes', hydrated.nodes, duplicated, hydrated.flowMetadata, hydrated.flow)
        const keys = Object.keys(saved.nodes.review.routes).sort()
        expect(keys).toContain('approve')
        expect(keys).not.toContain('next')
        // The second declaration keeps a key that can never validate.
        expect(keys).toContain('approve (duplicate 2)')
        expect(duplicateDecisionsInFlow(saved)).toEqual(['review.approve'])
        expect(duplicateDecisionsInFlow(buildFlow('routes', hydrated.nodes, hydrated.edges, hydrated.flowMetadata, hydrated.flow)))
            .toEqual([])
    })

    it('round-trips switch configuration and case keys with their JSON scalar types', () => {
        const switchFlow = {
            schema_version: '2',
            id: 'switching',
            title: 'Switching',
            nodes: {
                start: { kind: 'start', label: 'Start', config: { kind: 'start' }, routes: { next: { to: 'route', description: 'Enter the first workflow step.' } } },
                route: {
                    kind: 'switch',
                    label: 'Route',
                    contracts: { reads_context: ['context.count'] },
                    config: { kind: 'switch', on: 'context.count', cases: { '0': 'zero', '"0"': 'text_zero', 'true': 'zero' }, otherwise: 'other' },
                    routes: {
                        other: { to: 'failed', description: 'Any other value.' },
                        text_zero: { to: 'done', description: 'The string "0".' },
                        zero: { to: 'done', description: 'Number zero or true.' },
                    },
                },
                done: exitNode('completed', 'success'),
                failed: exitNode('blocked', 'failure'),
            },
        }
        const hydrated = hydrate(switchFlow)
        expect(hydrated.nodes.find((node) => node.id === 'route')?.type).toBe('switchNode')
        expect(hydrated.edges.filter((edge) => edge.source === 'route').map((edge) => edge.data?.decision)).toEqual(['other', 'text_zero', 'zero'])

        const saved = buildFlow('switching', hydrated.nodes, hydrated.edges, hydrated.flowMetadata, hydrated.flow)
        expect(saved.nodes.route).toEqual(switchFlow.nodes.route)
        expect(Object.keys(saved.nodes.route.config?.cases as object)).toEqual(['0', '"0"', 'true'])

        const text = formatDecisionMap(switchFlow.nodes.route.config.cases)
        expect(text).toBe('0 = zero\n"0" = text_zero\ntrue = zero')
        expect(parseDecisionMap(`${text}\n"a=b" = other\n\n`)).toEqual({
            map: { ...switchFlow.nodes.route.config.cases, '"a=b"': 'other' },
            errors: [],
        })
        // Incomplete or repeated lines are errors, never a silently reduced map.
        expect(parseDecisionMap('0 = clean\n0 = conflicts').errors).toEqual(['Line 2 repeats key 0.'])
        expect(parseDecisionMap('0 = clean\n"ready" =').errors).toEqual(['Line 2 needs `key = decision`.'])
        expect(parseDecisionMap('incomplete').errors).toEqual(['Line 1 needs `key = decision`.'])
    })

    it('derives fork branch and join edges and saves them as the fork config, never as routes', () => {
        const forkFlow = {
            schema_version: '2',
            id: 'forking',
            title: 'Forking',
            nodes: {
                start: { kind: 'start', label: 'Start', config: { kind: 'start' }, routes: { next: { to: 'fork', description: 'Enter the first workflow step.' } } },
                fork: { kind: 'parallel', label: 'Fork', config: { kind: 'parallel', branches: ['a', 'b'], join: 'join', tolerate_branch_execution_errors: true } },
                a: { kind: 'agent_task', label: 'A', config: { kind: 'agent_task', prompt: 'A.' }, contracts: { response: 'decision_envelope' }, routes: { done: { to: 'join', description: 'Done.' } } },
                b: { kind: 'agent_task', label: 'B', config: { kind: 'agent_task', prompt: 'B.' }, contracts: { response: 'decision_envelope' }, routes: { done: { to: 'join', description: 'Done.' } } },
                join: { kind: 'fan_in', label: 'Join', config: { kind: 'fan_in' }, routes: { next: { to: 'done', description: 'All branches settled.' } } },
                done: exitNode('completed', 'success'),
            },
        }
        const hydrated = hydrate(forkFlow)
        expect(hydrated.edges.filter((edge) => edge.source === 'fork').map((edge) => [edge.target, edge.data?.kind])).toEqual([
            ['a', 'branch'],
            ['b', 'branch'],
            ['join', 'join'],
        ])
        const saved = buildFlow('forking', hydrated.nodes, hydrated.edges, hydrated.flowMetadata, hydrated.flow)
        expect(saved.nodes).toEqual(forkFlow.nodes)

        const withoutB = hydrated.edges.filter((edge) => !(edge.source === 'fork' && edge.target === 'b'))
        expect(buildFlow('forking', hydrated.nodes, withoutB, hydrated.flowMetadata, hydrated.flow).nodes.fork.config)
            .toEqual({ ...forkFlow.nodes.fork.config, branches: ['a'] })
    })

    it('gives every agent task the decision response contract and drops it from other kinds', () => {
        const hydrated = hydrate({
            schema_version: '2',
            id: 'kinds',
            title: 'Kinds',
            nodes: {
                start: { kind: 'start', label: 'Start', config: { kind: 'start' }, routes: { next: { to: 'work', description: 'Begin.' } } },
                work: { kind: 'agent_task', label: 'Work', config: { kind: 'agent_task', prompt: 'Work.' }, routes: { done: { to: 'done', description: 'Done.' } } },
                done: exitNode('completed', 'success'),
            },
        })
        const added = { ...hydrated.nodes[1], id: 'step_1', data: { label: 'New step', kind: 'agent_task' } }
        const saved = buildFlow('kinds', [...hydrated.nodes, added], hydrated.edges, hydrated.flowMetadata, hydrated.flow)
        expect(saved.nodes.work.contracts).toEqual({ response: 'decision_envelope' })
        expect(saved.nodes.step_1.contracts).toEqual({ response: 'decision_envelope' })
        const gate = hydrated.nodes.map((node) => node.id === 'work' ? { ...node, data: { ...node.data, kind: 'human_gate' } } : node)
        expect(buildFlow('kinds', gate, hydrated.edges, hydrated.flowMetadata, saved).nodes.work.contracts).toBeUndefined()
    })

    it('hydrates map nodes with distinct visual identity, expands child previews, and round-trips all map config fields losslessly', () => {
        const mapFlow = {
            schema_version: '2',
            id: 'map_parent',
            title: 'Map Parent',
            nodes: {
                start: {
                    kind: 'start',
                    label: 'Start',
                    config: { kind: 'start' },
                    routes: { next: { to: 'fan_out_items', description: 'Enter the map step.' } },
                },
                fan_out_items: {
                    kind: 'map',
                    label: 'Fan Out Items',
                    config: {
                        kind: 'map',
                        flow_ref: 'workers/item',
                        items_from: 'context.items',
                        outputs_to: 'context.item_results',
                        max_parallel: 3,
                        id_field: 'id',
                        depends_on_field: 'depends_on',
                        execution_field: 'exec',
                        on_item_failure: 'continue',
                        input_map: {
                            'context.item': 'item',
                            'context.title': 'item.title',
                            'context.idx': 'index',
                            'context.deps': 'dependency_outputs',
                            'context.branch': 'context.branch',
                        },
                        output_map: {
                            'context.worker_summary': 'summary',
                        },
                    },
                    contracts: {
                        writes_context: ['context.item_results'],
                    },
                    routes: {
                        done: { to: 'done', description: 'All items succeeded.' },
                        empty: { to: 'done', description: 'No items to process.' },
                        partial: { to: 'done', description: 'Some items succeeded.' },
                        failed: { to: 'failed', description: 'No items succeeded.' },
                    },
                },
                done: exitNode('completed', 'success'),
                failed: exitNode('blocked', 'failure'),
            },
        }
        const workerFlow = {
            schema_version: '2',
            id: 'worker_item',
            title: 'Item Worker',
            nodes: {
                worker_start: {
                    kind: 'start',
                    label: 'Start',
                    config: { kind: 'start' },
                    routes: { next: { to: 'worker_done', description: 'Begin.' } },
                },
                worker_done: exitNode('completed', 'success'),
            },
        }
        const preview: PreviewResponsePayload = {
            status: 'ok',
            flow: mapFlow,
            graph: {
                ...flowDefinitionToPreviewGraph(mapFlow),
                child_previews: {
                    fan_out_items: {
                        flow_name: 'workers/item',
                        flow_path: '/tmp/workers/item',
                        flow_label: 'Item Worker',
                        graph: flowDefinitionToPreviewGraph(workerFlow),
                    },
                },
            },
        }

        const hydrated = buildHydratedFlowGraph('map-parent', preview, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        }, { expandChildren: true })

        expect(hydrated).not.toBeNull()
        const mapNode = hydrated?.nodes.find((node) => node.id === 'fan_out_items')
        expect(mapNode).toMatchObject({
            type: 'mapNode',
            style: { width: 216, height: 96 },
            data: {
                kind: 'map',
                shape: 'layers',
                flow_ref: 'workers/item',
                items_from: 'context.items',
                outputs_to: 'context.item_results',
                max_parallel: 3,
                id_field: 'id',
                depends_on_field: 'depends_on',
                execution_field: 'exec',
                on_item_failure: 'continue',
            },
        })
        expect(hydrated?.nodes.some((node) => node.id === '__child_preview__fan_out_items__worker_start')).toBe(true)
        expect(hydrated?.edges.find((edge) => edge.id === 'e-fan_out_items-child-preview-link')).toMatchObject({
            source: 'fan_out_items',
            target: '__child_preview__fan_out_items__worker_start',
        })

        const saved = buildFlow(
            'map-parent',
            filterAuthoredNodes(hydrated?.nodes ?? []),
            filterAuthoredEdges(hydrated?.edges ?? []),
            hydrated?.flowMetadata ?? {},
            hydrated?.flow,
        )
        expect(saved.nodes.fan_out_items).toEqual(mapFlow.nodes.fan_out_items)

        // Clearing optional fields omits them cleanly while preserving required map fields.
        const clearedNodes = filterAuthoredNodes(hydrated?.nodes ?? []).map((node) => (
            node.id === 'fan_out_items'
                ? {
                    ...node,
                    data: {
                        ...node.data,
                        config: {
                            kind: 'map',
                            flow_ref: 'workers/item',
                            items_from: 'context.items',
                            outputs_to: 'context.item_results',
                            on_item_failure: 'fail_fast',
                        },
                        max_parallel: '',
                        id_field: '',
                        depends_on_field: '',
                        execution_field: '',
                        on_item_failure: 'fail_fast',
                        input_map: {},
                        output_map: {},
                    },
                }
                : node
        ))
        const savedCleared = buildFlow(
            'map-parent',
            clearedNodes,
            filterAuthoredEdges(hydrated?.edges ?? []),
            hydrated?.flowMetadata ?? {},
            hydrated?.flow,
        )
        expect(savedCleared.nodes.fan_out_items.config).toEqual({
            kind: 'map',
            flow_ref: 'workers/item',
            items_from: 'context.items',
            outputs_to: 'context.item_results',
            on_item_failure: 'fail_fast',
        })
    })

    it('preserves route clears_context and tri-state exit result_summary across open and save', () => {
        const flow = {
            schema_version: '2',
            id: 'route_clear_and_tristate_summary',
            title: 'Route Clear And Tristate Summary',
            nodes: {
                start: {
                    kind: 'start',
                    label: 'Start',
                    config: { kind: 'start' },
                    routes: { next: { to: 'work' } },
                },
                work: {
                    kind: 'agent_task',
                    label: 'Work',
                    config: { kind: 'agent_task', prompt: 'Do work.' },
                    contracts: { response: 'decision_envelope' },
                    routes: {
                        retry: {
                            to: 'work',
                            description: 'Retry after clearing stale review state.',
                            clears_context: ['context.review.summary', 'context.review.required_changes'],
                        },
                        done: {
                            to: 'done_default',
                            description: 'Complete with default summary behavior.',
                        },
                        raw: {
                            to: 'done_off',
                            description: 'Complete without summary.',
                        },
                        forced: {
                            to: 'done_on',
                            description: 'Complete with forced summary.',
                        },
                    },
                },
                done_default: {
                    kind: 'exit',
                    label: 'Done Default',
                    config: {
                        kind: 'exit',
                        result: { name: 'completed', outcome: 'success' },
                    },
                },
                done_off: {
                    kind: 'exit',
                    label: 'Done Off',
                    config: {
                        kind: 'exit',
                        result: { name: 'raw_done', outcome: 'success' },
                        result_summary: false,
                    },
                },
                done_on: {
                    kind: 'exit',
                    label: 'Done On',
                    config: {
                        kind: 'exit',
                        result: { name: 'forced_done', outcome: 'success' },
                        result_summary: true,
                        result_summary_prompt: 'Summarize concisely.',
                    },
                },
            },
        }
        const preview: PreviewResponsePayload = {
            status: 'ok',
            flow,
            graph: {
                metadata: { id: 'route_clear_and_tristate_summary', label: 'Route Clear And Tristate Summary' },
                nodes: Object.keys(flow.nodes).map((id) => ({ id })),
                edges: [
                    { from: 'start', to: 'work', decision: 'next' },
                    { from: 'work', to: 'work', decision: 'retry' },
                    { from: 'work', to: 'done_default', decision: 'done' },
                    { from: 'work', to: 'done_off', decision: 'raw' },
                    { from: 'work', to: 'done_on', decision: 'forced' },
                ],
            },
        }
        const hydrated = buildHydratedFlowGraph('route-clear', preview, {
            llm_model: '',
            llm_provider: '',
            reasoning_effort: '',
        })
        expect(hydrated).not.toBeNull()

        const saved = buildFlow(
            'route-clear',
            hydrated?.nodes ?? [],
            filterAuthoredEdges(hydrated?.edges ?? []),
            hydrated?.flowMetadata ?? {},
            hydrated?.flow,
        )

        expect(saved.nodes.work.routes.retry).toEqual({
            to: 'work',
            description: 'Retry after clearing stale review state.',
            clears_context: ['context.review.summary', 'context.review.required_changes'],
        })
        expect(saved.nodes.work.routes.retry.extensions).toBeUndefined()
        expect(saved.nodes.work.routes.done.clears_context).toBeUndefined()

        expect(saved.nodes.done_default.config).toEqual({
            kind: 'exit',
            result: { name: 'completed', outcome: 'success' },
        })
        expect('result_summary' in saved.nodes.done_default.config).toBe(false)
        expect(saved.nodes.done_off.config).toEqual({
            kind: 'exit',
            result: { name: 'raw_done', outcome: 'success' },
            result_summary: false,
        })
        expect(saved.nodes.done_on.config).toEqual({
            kind: 'exit',
            result: { name: 'forced_done', outcome: 'success' },
            result_summary: true,
            result_summary_prompt: 'Summarize concisely.',
        })
    })
})

describe('routeLabels', () => {
    const edge = (id: string, source: string, data: Record<string, unknown>, hidden = false) => ({ id, source, target: `${id}_to`, data, hidden })
    it('names a choosing node\'s routes by decision, keeps explicit labels and leaves a lone route bare', () => {
        const labels = routeLabels([
            edge('a', 'review', { decision: 'needs_changes' }),
            edge('b', 'review', { decision: 'approved', label: 'Ship it' }),
            edge('c', 'build', { decision: 'done' }),
            edge('d', 'build', { decision: 'retry' }, true),
        ])
        expect(Object.fromEntries(labels)).toEqual({ a: 'needs changes', b: 'Ship it', c: '', d: '' })
    })
})
