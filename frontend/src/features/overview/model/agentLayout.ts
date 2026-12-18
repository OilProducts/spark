import type { ELK, ElkNode } from 'elkjs/lib/elk-api'
import type { Edge, Node } from '@xyflow/react'

const ELK_OPTIONS = {
    'elk.algorithm': 'layered',
    'elk.direction': 'DOWN',
    'elk.edgeRouting': 'ORTHOGONAL',
    'elk.layered.spacing.nodeNodeBetweenLayers': '48',
    'elk.spacing.nodeNode': '40',
    'elk.spacing.edgeNode': '24',
    'elk.layered.cycleBreaking.strategy': 'DEPTH_FIRST',
    'elk.layered.considerModelOrder.strategy': 'NODES_AND_EDGES',
    'elk.layered.layering.strategy': 'COFFMAN_GRAHAM',
    'elk.layered.nodePlacement.strategy': 'NETWORK_SIMPLEX',
    'elk.layered.thoroughness': '30',
}

// ELK is 1.6 MB: it loads with the first layout, not with the app.
let elk: Promise<ELK> | null = null
const loadElk = () => (elk ??= import('elkjs/lib/elk.bundled.js').then(({ default: Elk }) => new Elk()))

export async function computeElkLayout(nodes: Node[], edges: Edge[]) {
    const layout: ElkNode = await (await loadElk()).layout({
        id: 'root',
        layoutOptions: ELK_OPTIONS,
        children: nodes.map(({ id, width, height }) => ({ id, width, height })),
        edges: edges.map(({ id, source, target }) => ({ id, sources: [source], targets: [target] })),
    })
    return {
        layoutMap: new Map((layout.children ?? []).map(child => [child.id, child])),
        routes: layout.edges ?? [],
    }
}
