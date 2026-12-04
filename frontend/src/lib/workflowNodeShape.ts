import type { CSSProperties } from 'react'

export type WorkflowNodeShape =
    | 'Mdiamond'
    | 'Msquare'
    | 'box'
    | 'hexagon'
    | 'diamond'
    | 'component'
    | 'tripleoctagon'
    | 'parallelogram'
    | 'house'
    | 'layers'

export type WorkflowNodeType =
    | 'startNode'
    | 'exitNode'
    | 'taskNode'
    | 'humanGateNode'
    | 'switchNode'
    | 'parallelNode'
    | 'fanInNode'
    | 'toolNode'
    | 'managerNode'
    | 'mapNode'

export const NODE_KIND_TO_SHAPE: Record<string, WorkflowNodeShape> = {
    start: 'Mdiamond',
    exit: 'Msquare',
    agent_task: 'box',
    human_gate: 'hexagon',
    switch: 'diamond',
    parallel: 'component',
    fan_in: 'tripleoctagon',
    tool: 'parallelogram',
    subflow: 'house',
    map: 'layers',
}

export type WorkflowNodeDimensions = {
    width: number
    height: number
}

// Frames fit a caption line and a two-line label with little spare air, so a fitted graph
// keeps its labels as large as possible.
const BOX_DIMENSIONS: WorkflowNodeDimensions = { width: 200, height: 84 }

const SHAPE_NODE_TYPE: Record<WorkflowNodeShape, WorkflowNodeType> = {
    Mdiamond: 'startNode',
    Msquare: 'exitNode',
    box: 'taskNode',
    hexagon: 'humanGateNode',
    diamond: 'switchNode',
    component: 'parallelNode',
    tripleoctagon: 'fanInNode',
    parallelogram: 'toolNode',
    house: 'managerNode',
    layers: 'mapNode',
}

const SHAPE_DIMENSIONS: Record<WorkflowNodeShape, WorkflowNodeDimensions> = {
    Mdiamond: { width: 168, height: 92 },
    Msquare: { width: 152, height: 76 },
    box: BOX_DIMENSIONS,
    hexagon: { width: 228, height: 92 },
    diamond: { width: 176, height: 100 },
    component: { width: 212, height: 92 },
    tripleoctagon: { width: 220, height: 100 },
    parallelogram: { width: 212, height: 84 },
    house: { width: 212, height: 104 },
    layers: { width: 216, height: 96 },
}

export function isWorkflowNodeShape(value?: string | null): value is WorkflowNodeShape {
    return Boolean(value && value in SHAPE_NODE_TYPE)
}

export function normalizeWorkflowNodeShape(value?: string | null): WorkflowNodeShape {
    return isWorkflowNodeShape(value) ? value : 'box'
}

export function getReactFlowNodeTypeForShape(value?: string | null): WorkflowNodeType {
    return SHAPE_NODE_TYPE[normalizeWorkflowNodeShape(value)]
}

export function getShapeNodeDimensions(value?: string | null): WorkflowNodeDimensions {
    return SHAPE_DIMENSIONS[normalizeWorkflowNodeShape(value)]
}

export function getShapeNodeStyle(value?: string | null): CSSProperties {
    const { width, height } = getShapeNodeDimensions(value)
    return { width, height }
}

export function getNodeStyleDimension(styleValue: unknown): number | null {
    if (typeof styleValue === 'number' && Number.isFinite(styleValue)) {
        return styleValue
    }
    if (typeof styleValue === 'string') {
        const parsed = Number.parseFloat(styleValue)
        return Number.isFinite(parsed) ? parsed : null
    }
    return null
}
