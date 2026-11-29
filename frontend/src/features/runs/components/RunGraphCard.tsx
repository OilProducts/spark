import { buildDiagnosticMaps, normalizeGraphAttrs } from '@/state/store-helpers'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { RefreshCw, SquarePen } from 'lucide-react'
import {
    Background,
    MarkerType,
    ReactFlow,
    ReactFlowProvider,
    type Dimensions,
    type Edge,
    type Node,
    type NodeChange,
} from '@xyflow/react'
import '@xyflow/react/dist/style.css'

import { isAbortError } from '@/lib/abortError'
import { useStore, type NodeStatus } from '@/store'
import {
    buildHydratedFlowGraph,
    CanvasMiniMap,
    CanvasSessionModeProvider,
    CanvasViewControls,
    ChildFlowExpansionToggle,
    edgeTypes,
    isDerivedPreviewNode,
    layoutWithElk,
    nodeTypes,
    nowMs,
    useReadableFraming,
} from '@/features/workflow-canvas'
import { InlineError } from '@/components/app/inline-error'
import { Well } from '@/components/app/well'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import {
    Empty,
    EmptyDescription,
    EmptyHeader,
} from '@/components/ui/empty'
import { diagnosticSentence } from '@/lib/problemText'
import { formatRunAgentSettingsLine, type RunRecord } from '../model/shared'
import { loadRunGraphPreview } from '../services/runGraphTransport'

const MIN_GRAPH_PANE_HEIGHT = 280
const MAX_GRAPH_PANE_HEIGHT = 960
const GRAPH_PANE_KEYBOARD_STEP = 32

const clampGraphPaneHeight = (height: number) => (
    Math.min(MAX_GRAPH_PANE_HEIGHT, Math.max(MIN_GRAPH_PANE_HEIGHT, Math.round(height)))
)

// The view controls sit in the card header and the minimap shows only for a graph too big to
// show whole, or when asked for, so nothing covers a graph that shows all there is.
// The sides leave room for self-loops, which reach past their node's box.
const FRAME_PADDING = { top: 16, right: 40, bottom: 16, left: 40 } as const
const MINIMAP_SIZE = { width: 120, height: 84 }

const EMPTY_DIAGNOSTICS: import('@/store').DiagnosticEntry[] = []
const EMPTY_GRAPH_NODES: Node[] = []
const EMPTY_GRAPH_EDGES: Edge[] = []
const NO_TAKEN_ROUTES: ReadonlySet<string> = new Set()
const TAKEN_ROUTE_STYLE = { stroke: 'hsl(var(--foreground))', strokeWidth: 2 }

/** A route as a run's visits name it: the node it leaves and the decision that chose it. */
export const routeKey = (nodeId: string, decision: unknown) => `${nodeId}\n${String(decision ?? '')}`

type RunGraphCanvasInnerProps = {
    run: RunRecord
    refreshToken: number
    nodeStatusesById: Record<string, NodeStatus>
    takenRoutes: ReadonlySet<string>
    selectedNodeId: string | null
    onSelectNode: (nodeId: string | null) => void
    paneHeight: number | 'fill'
    showMinimap: boolean
    /** Told, as each loaded graph opens, whether some of it is out of view. */
    onFramed: (overflows: boolean) => void
}

function RunGraphCanvasInner({
    run,
    refreshToken,
    nodeStatusesById,
    takenRoutes,
    selectedNodeId,
    onSelectNode,
    paneHeight,
    showMinimap,
    onFramed,
}: RunGraphCanvasInnerProps) {
    const runDetailSession = useStore((state) => state.runDetailSessionsByRunId[run.run_id] ?? null)
    const updateRunDetailSession = useStore((state) => state.updateRunDetailSession)
    const activeLoadRef = useRef(0)
    const paneRef = useRef<HTMLDivElement>(null)
    const frame = useReadableFraming(paneRef)
    // Open on the step that needs attention: the selected one, else the one waiting, running, failed or interrupted.
    const focusNodeIdRef = useRef<string | null>(null)
    const matchingVariant = runDetailSession?.graphExpanded === (runDetailSession?.expandChildFlows ?? false)
    const nodes = matchingVariant ? runDetailSession?.graphNodes ?? EMPTY_GRAPH_NODES : EMPTY_GRAPH_NODES
    const graphEdges = matchingVariant ? runDetailSession?.graphEdges ?? EMPTY_GRAPH_EDGES : EMPTY_GRAPH_EDGES
    // The routes the run took stand out from the ones it didn't, arrowhead and label too.
    const edges = useMemo(() => graphEdges.map((edge) => (
        takenRoutes.has(routeKey(edge.source, edge.data?.decision))
            ? {
                ...edge,
                data: { ...edge.data, taken: true },
                style: TAKEN_ROUTE_STYLE,
                markerEnd: { type: MarkerType.ArrowClosed, color: TAKEN_ROUTE_STYLE.stroke },
            }
            : edge
    )), [graphEdges, takenRoutes])

    // React Flow measures each step but keeps the size to itself unless it is handed back;
    // the minimap draws only steps whose size it is given.
    const [measured, setMeasured] = useState<ReadonlyMap<string, Dimensions>>(new Map())
    const onNodesChange = useCallback((changes: NodeChange[]) => {
        const sized = changes.flatMap((change) => (
            change.type === 'dimensions' && change.dimensions ? [[change.id, change.dimensions] as const] : []
        ))
        if (sized.length > 0) setMeasured((current) => new Map([...current, ...sized]))
    }, [])

    const decoratedNodes = useMemo(() => (
        nodes.map((node) => {
            const status = nodeStatusesById[node.id] ?? 'idle'
            const selected = node.id === selectedNodeId
            const size = measured.get(node.id)
            const runAgentSettingsLine = isDerivedPreviewNode(node)
                ? null
                : formatRunAgentSettingsLine(run.agent_settings?.[node.id])
            if (
                (node.data?.status ?? 'idle') === status
                && Boolean(node.selected) === selected
                && node.measured === size
                && (node.data?.runAgentSettingsLine ?? null) === runAgentSettingsLine
            ) {
                return node
            }
            return {
                ...node,
                selected,
                measured: size,
                data: {
                    ...node.data,
                    status,
                    runAgentSettingsLine,
                },
            }
        })
    ), [nodes, nodeStatusesById, selectedNodeId, measured, run.agent_settings])

    useEffect(() => {
        const statusIds = Object.keys(nodeStatusesById)
        focusNodeIdRef.current = selectedNodeId
            ?? statusIds.find((id) => nodeStatusesById[id] === 'waiting')
            ?? statusIds.find((id) => nodeStatusesById[id] === 'running')
            ?? statusIds.find((id) => nodeStatusesById[id] === 'failed')
            ?? statusIds.find((id) => nodeStatusesById[id] === 'interrupted')
            ?? null
    })

    // Each loaded graph opens whole when it stays readable, else readable around its focus.
    useEffect(() => {
        const fits = frame(nodes, { padding: FRAME_PADDING, focusNodeId: focusNodeIdRef.current })
        if (fits !== null) onFramed(!fits)
        // eslint-disable-next-line react-hooks/exhaustive-deps -- framed once per loaded graph
    }, [nodes, frame])

    useEffect(() => {
        const loadId = activeLoadRef.current + 1
        activeLoadRef.current = loadId
        const controller = new AbortController()
        let cancelled = false
        const lifetime = useStore.getState().runDetailSessionsByRunId[run.run_id]?.lifetime
        const isCurrentLoad = () => !cancelled && activeLoadRef.current === loadId && lifetime !== undefined
            && useStore.getState().runDetailSessionsByRunId[run.run_id]?.lifetime === lifetime

        updateRunDetailSession(run.run_id, {
            graphStatus: 'loading',
            graphError: null,
        })

        const startLoad = async () => {
            try {
                const preview = await loadRunGraphPreview(
                    run.run_id,
                    { signal: controller.signal },
                    { expandChildren: runDetailSession?.expandChildFlows ?? false },
                )
                if (!isCurrentLoad()) {
                    return
                }

                const hydratedGraph = buildHydratedFlowGraph(
                    run.flow_name || run.run_id,
                    preview,
                    {
                        llm_model: '',
                        llm_provider: '',
                        llm_profile: '',
                        reasoning_effort: '',
                    },
                    { expandChildren: runDetailSession?.expandChildFlows ?? false },
                )
                if (!hydratedGraph) {
                    updateRunDetailSession(run.run_id, {
                        graphStatus: 'error',
                        graphError: 'Run graph preview did not include a renderable graph.',
                    })
                    return
                }

                const layoutStart = nowMs()
                const laidOutGraph = await layoutWithElk(hydratedGraph.nodes, hydratedGraph.edges)
                if (!isCurrentLoad()) {
                    return
                }

                updateRunDetailSession(run.run_id, {
                    graphAttrs: normalizeGraphAttrs(hydratedGraph.flowMetadata),
                    diagnostics: preview.diagnostics ?? [],
                    ...buildDiagnosticMaps(preview.diagnostics ?? []),
                    graphExpanded: runDetailSession?.expandChildFlows ?? false,
                    graphStatus: 'ready',
                    graphError: null,
                    graphNodes: laidOutGraph.nodes,
                    graphEdges: laidOutGraph.edges,
                    graphLastLayoutMs: Math.max(0, nowMs() - layoutStart),
                })
            } catch (error) {
                if (controller.signal.aborted || isAbortError(error)) {
                    return
                }
                console.error(error)
                if (!isCurrentLoad()) {
                    return
                }
                updateRunDetailSession(run.run_id, {
                    graphStatus: 'error',
                    graphError: error instanceof Error ? error.message : 'Unable to load the run graph preview.',
                })
            }
        }

        void startLoad()

        return () => {
            cancelled = true
            controller.abort()
        }
    }, [
        refreshToken,
        run.flow_name,
        run.run_id,
        runDetailSession?.expandChildFlows,
        updateRunDetailSession,
    ])

    return (
        <div
            ref={paneRef}
            data-testid="run-graph-canvas"
            className={
                paneHeight === 'fill'
                    ? 'min-h-0 flex-1 overflow-hidden rounded-xl border border-border bg-background'
                    : 'overflow-hidden rounded-xl border border-border bg-background'
            }
            style={paneHeight === 'fill' ? undefined : { height: `${paneHeight}px` }}
        >
            {/* Its own id: React Flow names its arrowhead markers and grid pattern by it, and the
                editor's canvas, mounted but hidden, would otherwise own the shared ids. */}
            <ReactFlow
                id="run-graph"
                nodes={decoratedNodes}
                onNodesChange={onNodesChange}
                edges={edges}
                nodesDraggable={false}
                nodesConnectable={false}
                elementsSelectable={true}
                nodeTypes={nodeTypes}
                edgeTypes={edgeTypes}
                onNodeClick={(_, node: Node) => {
                    onSelectNode(node.id === selectedNodeId ? null : node.id)
                }}
                onPaneClick={() => {
                    onSelectNode(null)
                }}
                defaultEdgeOptions={{
                    markerEnd: {
                        type: MarkerType.ArrowClosed,
                    },
                }}
                deleteKeyCode={null}
                multiSelectionKeyCode={null}
                proOptions={{ hideAttribution: true }}
            >
                {showMinimap ? (
                    <CanvasMiniMap position="bottom-right" style={MINIMAP_SIZE} />
                ) : null}
                <Background gap={24} size={1} />
            </ReactFlow>
        </div>
    )
}

interface RunGraphCardProps {
    run: RunRecord
    nodeStatusesById: Record<string, NodeStatus>
    /** The routes the run took, by `routeKey`. */
    takenRoutes?: ReadonlySet<string>
    selectedNodeId: string | null
    onSelectNode: (nodeId: string | null) => void
    onOpenInEditor?: () => void
    openInEditorDisabledReason?: string | null
    /** Fill the parent column instead of using the session pane height. */
    fillHeight?: boolean
}

export function RunGraphCard({
    run,
    nodeStatusesById,
    takenRoutes = NO_TAKEN_ROUTES,
    selectedNodeId,
    onSelectNode,
    onOpenInEditor,
    openInEditorDisabledReason,
    fillHeight = false,
}: RunGraphCardProps) {
    const diagnostics = useStore((state) => {
        const session = state.runDetailSessionsByRunId[run.run_id]
        return session?.graphExpanded === session?.expandChildFlows ? session?.diagnostics ?? EMPTY_DIAGNOSTICS : EMPTY_DIAGNOSTICS
    })
    const [refreshToken, setRefreshToken] = useState(0)
    const [minimapChoice, setMinimapChoice] = useState<boolean | null>(null)
    const [graphOverflows, setGraphOverflows] = useState(false)
    const showMinimap = minimapChoice ?? graphOverflows
    const runDetailSession = useStore((state) => state.runDetailSessionsByRunId[run.run_id] ?? null)
    const updateRunDetailSession = useStore((state) => state.updateRunDetailSession)
    const graphStatus = runDetailSession?.graphStatus ?? 'idle'
    const graphError = runDetailSession?.graphError ?? null
    const expandChildFlows = runDetailSession?.expandChildFlows ?? false
    const paneHeight = clampGraphPaneHeight(runDetailSession?.graphPaneHeight ?? 512)
    const hasRenderableGraph = (runDetailSession?.graphNodes.length ?? 0) > 0 || (runDetailSession?.graphEdges.length ?? 0) > 0
    // A step by its label, as the graph shows it.
    const nodeLabel = (nodeId: string) => {
        const label = runDetailSession?.graphNodes.find((node) => node.id === nodeId)?.data?.label
        return typeof label === 'string' && label.trim() ? label.trim() : nodeId
    }
    const resizeStateRef = useRef<{ startY: number; startHeight: number } | null>(null)

    const setPaneHeight = (height: number) => {
        updateRunDetailSession(run.run_id, { graphPaneHeight: clampGraphPaneHeight(height) })
    }

    return (
        <ReactFlowProvider>
        <Card
            data-testid="run-graph-panel"
            className={fillHeight ? 'flex h-full min-h-0 flex-col gap-2 border-0 py-0' : 'gap-2 border-0 py-0'}
        >
            <CardHeader className="px-0">
                {/* One row: which graph, then how it is viewed. Narrow, it drops the zoom buttons and
                    minimap as the editor's toolbar does (the wheel still zooms), Open in editor its words,
                    and its heading, which the pressed Graph toggle beside it already says. */}
                <div className="@container/canvas-toolbar flex flex-wrap items-center gap-x-3 gap-y-2">
                    <h2 className="shrink-0 whitespace-nowrap text-base font-semibold text-foreground @max-md/canvas-toolbar:sr-only">
                        Run graph
                    </h2>
                    <ChildFlowExpansionToggle
                        expanded={expandChildFlows}
                        onChange={(nextExpanded) => updateRunDetailSession(run.run_id, { expandChildFlows: nextExpanded })}
                        testId="run-child-flow-toggle"
                    />
                    <div className="ml-auto flex items-center gap-2">
                        <div className="flex items-center gap-0.5">
                            <CanvasViewControls minimap={{ shown: showMinimap, onToggle: () => setMinimapChoice(!showMinimap) }} />
                            <Button
                                onClick={() => setRefreshToken((current) => current + 1)}
                                data-testid="run-graph-refresh-button"
                                variant="ghost"
                                size="icon-sm"
                                aria-label="Refresh graph"
                                title="Refresh graph"
                            >
                                <RefreshCw aria-hidden="true" className={graphStatus === 'loading' ? 'animate-spin' : undefined} />
                            </Button>
                        </div>
                        {onOpenInEditor ? (
                            <Button
                                onClick={onOpenInEditor}
                                data-testid="run-graph-open-in-editor-button"
                                variant="outline"
                                size="sm"
                                disabled={Boolean(openInEditorDisabledReason)}
                                title={openInEditorDisabledReason ?? 'Open this flow in the Editor with the selected node focused'}
                            >
                                <SquarePen aria-hidden="true" />
                                <span className="@max-xl/canvas-toolbar:sr-only">Open in editor</span>
                            </Button>
                        ) : null}
                    </div>
                </div>
            </CardHeader>
            <CardContent
                className={fillHeight ? 'flex min-h-0 flex-1 flex-col gap-2 px-0' : 'space-y-2 px-0'}
            >
                {graphStatus !== 'ready' && !graphError ? (
                    <p data-testid="run-graph-loading" className="text-sm text-muted-foreground" aria-live="polite">Restoring run graph…</p>
                ) : null}
                {graphError ? (
                    <InlineError data-testid="run-graph-error">{graphError}</InlineError>
                ) : null}
                {diagnostics.length > 0 ? (
                    <Well data-testid="run-graph-diagnostics" className="p-3">
                        <p className="text-sm font-semibold text-foreground">
                            Problems found in this flow
                        </p>
                        <ul className="mt-2 space-y-2 text-sm">
                            {diagnostics.slice(0, 6).map((diagnostic, index) => (
                                <li key={`${diagnostic.rule_id}-${diagnostic.node_id || 'graph'}-${index}`}>
                                    <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                                        <span className="capitalize">{diagnostic.severity}</span>
                                        {diagnostic.node_id ? <span>· {nodeLabel(diagnostic.node_id)}</span> : null}
                                    </div>
                                    <p className="mt-1 text-sm text-foreground">{diagnosticSentence(diagnostic, nodeLabel)}</p>
                                </li>
                            ))}
                        </ul>
                    </Well>
                ) : null}
                {graphStatus === 'ready' && !hasRenderableGraph ? (
                    <Empty>
                        <EmptyHeader>
                            <EmptyDescription>
                                No run graph preview is available for this run.
                            </EmptyDescription>
                        </EmptyHeader>
                    </Empty>
                ) : null}
                <div className={!hasRenderableGraph && (graphError || graphStatus === 'ready') ? 'hidden' : 'contents'}>
                    <CanvasSessionModeProvider mode="runs" runId={run.run_id}>
                            <RunGraphCanvasInner
                                run={run}
                                refreshToken={refreshToken}
                                nodeStatusesById={nodeStatusesById}
                                takenRoutes={takenRoutes}
                                selectedNodeId={selectedNodeId}
                                onSelectNode={onSelectNode}
                                paneHeight={fillHeight ? 'fill' : paneHeight}
                                showMinimap={showMinimap}
                                onFramed={setGraphOverflows}
                            />
                    </CanvasSessionModeProvider>
                </div>
                {fillHeight ? null : (
                <div
                    data-testid="run-graph-resize-handle"
                    role="separator"
                    aria-label="Resize run graph"
                    aria-orientation="horizontal"
                    aria-valuenow={paneHeight}
                    aria-valuemin={MIN_GRAPH_PANE_HEIGHT}
                    aria-valuemax={MAX_GRAPH_PANE_HEIGHT}
                    tabIndex={0}
                    onPointerDown={(event) => {
                        event.preventDefault()
                        event.currentTarget.setPointerCapture(event.pointerId)
                        resizeStateRef.current = { startY: event.clientY, startHeight: paneHeight }
                    }}
                    onPointerMove={(event) => {
                        const resizeState = resizeStateRef.current
                        if (!resizeState) {
                            return
                        }
                        setPaneHeight(resizeState.startHeight + (event.clientY - resizeState.startY))
                    }}
                    onPointerUp={(event) => {
                        useStore.getState().setClientRunPresentation({ graph_height: paneHeight })
                        resizeStateRef.current = null
                        event.currentTarget.releasePointerCapture(event.pointerId)
                    }}
                    onKeyDown={(event) => {
                        if (event.key === 'ArrowUp') {
                            event.preventDefault()
                            setPaneHeight(paneHeight - GRAPH_PANE_KEYBOARD_STEP)
                            useStore.getState().setClientRunPresentation({ graph_height: clampGraphPaneHeight(paneHeight - GRAPH_PANE_KEYBOARD_STEP) })
                        } else if (event.key === 'ArrowDown') {
                            event.preventDefault()
                            setPaneHeight(paneHeight + GRAPH_PANE_KEYBOARD_STEP)
                            useStore.getState().setClientRunPresentation({ graph_height: clampGraphPaneHeight(paneHeight + GRAPH_PANE_KEYBOARD_STEP) })
                        }
                    }}
                    className="group flex h-3 cursor-row-resize items-center justify-center rounded-sm hover:bg-accent/50 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
                >
                    <span className="h-1 w-12 rounded-full bg-border transition-colors group-hover:bg-muted-foreground/70" />
                </div>
                )}
            </CardContent>
        </Card>
        </ReactFlowProvider>
    )
}
