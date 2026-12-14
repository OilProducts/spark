import type { Edge, Node } from '@xyflow/react'
import { asUnknownRecord } from '@/lib/utils'

import type { FlowDefinitionMetadata } from '@/store'
import { EDGE_RENDER_ROUTE_KEY } from './flowLayoutConstants.js'
import { parseSessionConfig, sessionConfigText } from './llmSuggestions'

export type NodeKind =
    | 'start'
    | 'exit'
    | 'agent_task'
    | 'human_gate'
    | 'switch'
    | 'parallel'
    | 'fan_in'
    | 'tool'
    | 'subflow'
    | 'map'

export type MapFailurePolicy = 'fail_fast' | 'continue'

export type CanonicalMapNodeConfig = {
    kind: 'map'
    flow_ref: string
    items_from: string
    outputs_to: string
    max_parallel?: number
    id_field?: string
    depends_on_field?: string
    execution_field?: string
    on_item_failure?: MapFailurePolicy
    input_map?: Record<string, string>
    output_map?: Record<string, string>
}

export type CanonicalNodeConfig =
    | CanonicalMapNodeConfig
    | { kind: Exclude<NodeKind, 'map'>; [key: string]: unknown }

export type CanonicalAttrValue =
    | string
    | number
    | boolean
    | null
    | CanonicalAttrValue[]
    | { [key: string]: CanonicalAttrValue }
export type CanonicalAttrMap = Record<string, CanonicalAttrValue>
export type CanonicalFlowDefinition = Record<string, unknown>

export interface CanonicalFlowNode {
    id: string
    attrs: CanonicalAttrMap
}

export interface CanonicalFlowEdge {
    source: string
    target: string
    attrs: CanonicalAttrMap
}

export interface CanonicalFlowModel {
    graphId: string
    flowMetadata: CanonicalAttrMap
    nodes: CanonicalFlowNode[]
    edges: CanonicalFlowEdge[]
    flow: CanonicalFlowDefinition | null
}

export interface CanonicalPreviewGraphPayload {
    nodes: Array<Record<string, unknown>>
    edges: Array<Record<string, unknown>>
    metadata?: Record<string, unknown> | null
    child_previews?: Record<string, unknown> | null
}

export interface CanonicalModelBuildOptions {
    flow?: CanonicalFlowDefinition | null
}

export interface CanonicalEditorStateInput extends CanonicalModelBuildOptions {
    nodes: Node[]
    edges: Edge[]
    flowMetadata: FlowDefinitionMetadata
}

const PREVIEW_NODE_META_KEYS = new Set<string>(['id'])
const PREVIEW_EDGE_META_KEYS = new Set<string>(['from', 'to', 'source', 'target'])
const EPHEMERAL_NODE_ATTR_KEYS = new Set<string>(['status'])
const EPHEMERAL_EDGE_ATTR_KEYS = new Set<string>([EDGE_RENDER_ROUTE_KEY])
// Routes are carried by the canvas edges, not by node attrs.
const UNSUPPORTED_NODE_ATTR_KEYS = new Set<string>(['human.default_choice', 'routes'])
const PREVIEW_NODE_EXCLUDED_ATTR_KEYS = new Set<string>([
    ...PREVIEW_NODE_META_KEYS,
    ...UNSUPPORTED_NODE_ATTR_KEYS,
])
const EDITOR_NODE_EXCLUDED_ATTR_KEYS = new Set<string>([
    ...EPHEMERAL_NODE_ATTR_KEYS,
    ...UNSUPPORTED_NODE_ATTR_KEYS,
])
const FLOW_METADATA_CORE_KEYS = new Set([
    'schema_version',
    'id',
    'title',
    'description',
    'execution_lock',
    'goal',
    'inputs',
    'max_retries',
    'llm_model',
    'llm_provider',
    'reasoning_effort',
    'reasoning_summary',
    'service_tier',
    'session_config',
])
const NODE_EXTENSION_CORE_KEYS = new Set([
    'kind',
    'config',
    'contracts',
    'runtime',
    'manager',
    'retry',
    'execution',
    'ui',
    'extensions',
    'label',
    'description',
    'role',
    'model_profile',
    'prompt',
    'options',
    'tool.command',
    'flow_ref',
    'input_map',
    'output_map',
    'items_from',
    'outputs_to',
    'on_item_failure',
    'id_field',
    'depends_on_field',
    'execution_field',
    'routes',
    'stack.child_flow_ref',
    'retry_policy',
    'max_retries',
    'llm_model',
    'llm_provider',
    'reasoning_effort',
    'reasoning_summary',
    'service_tier',
    'session_config',
    // Flattened runtime/manager/contracts/parallel fields, serialized back into their typed sections.
    'session',
    'isolated',
    'class',
    'timeout',
    'spark.reads_context',
    'spark.writes_context',
    'manager.poll_interval',
    'manager.max_cycles',
    'manager.stop_condition',
    'manager.actions',
    'manager.steer_cooldown',
    'stack.child_autostart',
    'max_parallel',
])
const EDGE_EXTENSION_CORE_KEYS = new Set(['kind', 'decision', 'description', 'label', 'clears_context', 'extensions'])
const VALID_NODE_KINDS = new Set<string>([
    'start',
    'exit',
    'agent_task',
    'human_gate',
    'switch',
    'parallel',
    'fan_in',
    'tool',
    'subflow',
    'map',
])
const DEPRECATED_DOT_METADATA_KEYS = new Set([
    'label',
    'spark.title',
    'spark.description',
    'spark.launch_inputs',
    'default_max_retries',
    'ui_default_llm_model',
    'ui_default_llm_provider',
    'ui_default_reasoning_effort',
    'ui_default_session_config',
    'model_stylesheet',
    'stack.child_yamlfile',
    'stack.child_workdir',
])
const DEPRECATED_DOT_NODE_KEYS = new Set([
    'shape',
    'type',
    'stack.child_yamlfile',
])
/** Step attrs with a field of their own in the flow or the step inspector; any other is an extension. */
export const NODE_CORE_ATTR_KEYS = new Set<string>([
    ...NODE_EXTENSION_CORE_KEYS,
    ...DEPRECATED_DOT_NODE_KEYS,
    ...EDITOR_NODE_EXCLUDED_ATTR_KEYS,
    // The inspector's tool fields, saved as extensions.
    'tool.hooks.pre',
    'tool.hooks.post',
    'tool.artifacts.paths',
    'tool.artifacts.stdout',
    'tool.artifacts.stderr',
])
/** Route attrs with a field of their own; any other is an extension. */
export const EDGE_CORE_ATTR_KEYS = new Set<string>([...EDGE_EXTENSION_CORE_KEYS, ...EPHEMERAL_EDGE_ATTR_KEYS])

function isCanonicalAttrValue(value: unknown): value is CanonicalAttrValue {
    if (value === null || typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean') {
        return true
    }
    if (Array.isArray(value)) {
        return value.every(isCanonicalAttrValue)
    }
    if (value && typeof value === 'object') {
        return Object.values(value as Record<string, unknown>).every(isCanonicalAttrValue)
    }
    return false
}

function cloneCanonicalAttrMap(
    attrs: unknown,
    excludedKeys?: Set<string>,
): CanonicalAttrMap {
    const record = asUnknownRecord(attrs)
    if (!record) {
        return {}
    }

    const cloned: CanonicalAttrMap = {}
    Object.entries(record).forEach(([key, value]) => {
        if (excludedKeys?.has(key)) {
            return
        }
        if (isCanonicalAttrValue(value)) {
            cloned[key] = cloneCanonicalAttrValue(value)
        }
    })
    return cloned
}

function cloneCanonicalAttrValue(value: CanonicalAttrValue): CanonicalAttrValue {
    if (Array.isArray(value)) {
        return value.map(cloneCanonicalAttrValue)
    }
    if (value && typeof value === 'object') {
        return Object.fromEntries(
            Object.entries(value).map(([key, item]) => [key, cloneCanonicalAttrValue(item)]),
        )
    }
    return value
}

function cloneFlowDefinition(flow?: CanonicalFlowDefinition | null): CanonicalFlowDefinition | null {
    if (!flow) {
        return null
    }
    return JSON.parse(JSON.stringify(flow)) as CanonicalFlowDefinition
}

function canonicalizeFlowMetadata(attrs: CanonicalAttrMap): CanonicalAttrMap {
    return { ...attrs }
}

function typedFlowNode(flow: CanonicalFlowDefinition | null, nodeId: string): Record<string, unknown> | null {
    return asUnknownRecord(asUnknownRecord(flow?.nodes)?.[nodeId])
}

function typedNodeConfig(node: Record<string, unknown> | null): Record<string, unknown> | null {
    return asUnknownRecord(node?.config)
}

// Canvas edges are a view of each node's `routes` map plus each fork's
// structural branch and join connections. The flow's route maps arrive with
// their keys sorted; the preview's edges keep the author's order, as runs
// offer the decisions, so the routes follow those.
function flowEdgesFromDefinition(flow: CanonicalFlowDefinition, previewEdges: Array<Record<string, unknown>>): CanonicalFlowEdge[] {
    const authored = new Map(previewEdges.map((edge, index) => [`${edge.from ?? edge.source}\n${edge.decision}`, index]))
    const rank = (source: string, decision: string) => authored.get(`${source}\n${decision}`) ?? previewEdges.length
    return Object.entries(asUnknownRecord(flow.nodes) ?? {}).flatMap(([source, nodeValue]) => {
        const node = asUnknownRecord(nodeValue)
        const routes = Object.entries(asUnknownRecord(node?.routes) ?? {}).sort(([left], [right]) => rank(source, left) - rank(source, right))
        const routeEdges: CanonicalFlowEdge[] = routes.flatMap(([decision, routeValue]) => {
            const route = asUnknownRecord(routeValue)
            if (typeof route?.to !== 'string') return []
            const clearsContext = Array.isArray(route.clears_context)
                ? route.clears_context.filter((key): key is string => typeof key === 'string')
                : []
            return [{
                source,
                target: route.to,
                attrs: {
                    ...cloneCanonicalAttrMap(route.extensions),
                    kind: 'route',
                    decision,
                    description: typeof route.description === 'string' ? route.description : '',
                    label: typeof route.label === 'string' ? route.label : '',
                    ...(clearsContext.length > 0 ? { clears_context: clearsContext } : {}),
                },
            }]
        })
        const config = asUnknownRecord(node?.config)
        if (node?.kind !== 'parallel' || !config) return routeEdges
        const branches = Array.isArray(config.branches)
            ? config.branches.filter((branch): branch is string => typeof branch === 'string')
            : []
        return [
            ...routeEdges,
            ...branches.map((target) => ({ source, target, attrs: { kind: 'branch' } })),
            ...(typeof config.join === 'string' && config.join ? [{ source, target: config.join, attrs: { kind: 'join' } }] : []),
        ]
    })
}

function nodeKindFromPayload(payload: Record<string, unknown>, fallbackNode?: Record<string, unknown> | null): string {
    const fallbackConfig = typedNodeConfig(fallbackNode ?? null)
    const kind = typeof payload.kind === 'string'
        ? payload.kind
        : typeof fallbackNode?.kind === 'string'
            ? fallbackNode.kind
            : typeof fallbackConfig?.kind === 'string'
                ? String(fallbackConfig.kind)
                : ''
    return VALID_NODE_KINDS.has(kind) ? kind : ''
}

function enrichNodeAttrsFromTypedPayload(
    nodePayload: Record<string, unknown>,
    fallbackNode: Record<string, unknown> | null,
): CanonicalAttrMap {
    const attrs = cloneCanonicalAttrMap(
        {
            ...(fallbackNode ?? {}),
            ...nodePayload,
        },
        PREVIEW_NODE_EXCLUDED_ATTR_KEYS,
    )
    const kind = nodeKindFromPayload(nodePayload, fallbackNode) || 'agent_task'
    const config = asUnknownRecord(attrs.config) ?? typedNodeConfig(fallbackNode)

    attrs.kind = kind

    if (config) {
        attrs.config = cloneCanonicalAttrMap(config)
        if ((kind === 'agent_task' || kind === 'human_gate') && typeof config.prompt === 'string') {
            attrs.prompt = typeof attrs.prompt === 'string' && attrs.prompt ? attrs.prompt : config.prompt
        }
        if (kind === 'tool' && typeof config.command === 'string') {
            attrs['tool.command'] = typeof attrs['tool.command'] === 'string' && attrs['tool.command']
                ? attrs['tool.command']
                : config.command
        }
        if (kind === 'subflow') {
            if (typeof config.flow_ref === 'string') {
                attrs.flow_ref = config.flow_ref
            }
            if (asUnknownRecord(config.input_map)) {
                attrs.input_map = cloneCanonicalAttrMap(config.input_map)
            }
            if (asUnknownRecord(config.output_map)) {
                attrs.output_map = cloneCanonicalAttrMap(config.output_map)
            }
        }
        if (kind === 'map') {
            if (typeof config.flow_ref === 'string') {
                attrs.flow_ref = config.flow_ref
            }
            if (typeof config.items_from === 'string') {
                attrs.items_from = config.items_from
            }
            if (typeof config.outputs_to === 'string') {
                attrs.outputs_to = config.outputs_to
            }
            if (typeof config.max_parallel === 'number') {
                attrs.max_parallel = config.max_parallel
            }
            if (typeof config.id_field === 'string') {
                attrs.id_field = config.id_field
            }
            if (typeof config.depends_on_field === 'string') {
                attrs.depends_on_field = config.depends_on_field
            }
            if (typeof config.execution_field === 'string') {
                attrs.execution_field = config.execution_field
            }
            if (config.on_item_failure === 'fail_fast' || config.on_item_failure === 'continue') {
                attrs.on_item_failure = config.on_item_failure
            }
            if (asUnknownRecord(config.input_map)) {
                attrs.input_map = cloneCanonicalAttrMap(config.input_map)
            }
            if (asUnknownRecord(config.output_map)) {
                attrs.output_map = cloneCanonicalAttrMap(config.output_map)
            }
        }
        if (kind === 'parallel' && typeof config.max_parallel === 'number') {
            attrs.max_parallel = config.max_parallel
        }
    }

    const execution = asUnknownRecord(attrs.execution)
    if (execution) {
        ;(['llm_model', 'llm_provider', 'reasoning_effort', 'reasoning_summary', 'service_tier'] as const).forEach((key) => {
            if (typeof execution[key] === 'string' || typeof execution[key] === 'number') {
                attrs[key] = execution[key]
            }
        })
        if (asUnknownRecord(execution.session_config)) attrs.session_config = sessionConfigText(execution.session_config as Record<string, string>)
    }
    const retry = asUnknownRecord(attrs.retry)
    if (retry) {
        if (typeof retry.max_retries === 'number' || typeof retry.max_retries === 'string') {
            attrs.max_retries = retry.max_retries
        }
        if (typeof retry.policy === 'string') {
            attrs.retry_policy = retry.policy
        }
    }
    const runtime = asUnknownRecord(attrs.runtime)
    if (runtime) {
        if (typeof runtime.isolated === 'boolean') attrs.isolated = runtime.isolated
        ;(['session', 'class', 'timeout'] as const).forEach((key) => {
            if (typeof runtime[key] === 'string') {
                attrs[key] = runtime[key]
            }
        })
    }
    const contracts = asUnknownRecord(attrs.contracts)
    if (contracts) {
        if (Array.isArray(contracts.reads_context)) {
            attrs['spark.reads_context'] = JSON.stringify(contracts.reads_context)
        }
        if (Array.isArray(contracts.writes_context)) {
            attrs['spark.writes_context'] = JSON.stringify(contracts.writes_context)
        }
    }
    const manager = asUnknownRecord(attrs.manager)
    if (manager) {
        const managerKeys = {
            poll_interval: 'manager.poll_interval',
            max_cycles: 'manager.max_cycles',
            stop_condition: 'manager.stop_condition',
            steer_cooldown: 'manager.steer_cooldown',
            child_autostart: 'stack.child_autostart',
        } as const
        Object.entries(managerKeys).forEach(([sourceKey, attrKey]) => {
            const value = manager[sourceKey]
            if (isCanonicalAttrValue(value)) {
                attrs[attrKey] = cloneCanonicalAttrValue(value)
            }
        })
        if (Array.isArray(manager.actions)) {
            attrs['manager.actions'] = manager.actions.join(',')
        }
    }

    return attrs
}

function flowMetadataFromFlow(flow: CanonicalFlowDefinition | null, graphMetadata: unknown): CanonicalAttrMap {
    const metadata = cloneCanonicalAttrMap(asUnknownRecord(flow?.metadata) ?? graphMetadata)
    const defaults = asUnknownRecord(flow?.defaults)
    if (typeof flow?.schema_version === 'string') metadata.schema_version = flow.schema_version
    if (typeof flow?.id === 'string') metadata.id = flow.id
    if (typeof flow?.title === 'string') metadata.title = flow.title
    if (typeof flow?.description === 'string') metadata.description = flow.description
    const executionLock = asUnknownRecord(flow?.execution_lock)
    if (typeof executionLock?.key === 'string') metadata.execution_lock = executionLock.key
    if (typeof flow?.goal === 'string') metadata.goal = flow.goal
    if (Array.isArray(flow?.inputs)) metadata.inputs = JSON.stringify(flow.inputs)
    if (defaults) {
        if (typeof defaults.max_retries === 'number') metadata.max_retries = defaults.max_retries
        if (typeof defaults.llm_model === 'string') metadata.llm_model = defaults.llm_model
        if (typeof defaults.llm_provider === 'string') metadata.llm_provider = defaults.llm_provider
        if (typeof defaults.reasoning_effort === 'string') metadata.reasoning_effort = defaults.reasoning_effort
        if (defaults.reasoning_summary != null) metadata.reasoning_summary = String(defaults.reasoning_summary)
        if (defaults.service_tier != null) metadata.service_tier = String(defaults.service_tier)
        if (asUnknownRecord(defaults.session_config)) metadata.session_config = sessionConfigText(defaults.session_config as Record<string, string>)

    }
    DEPRECATED_DOT_METADATA_KEYS.forEach((key) => {
        delete metadata[key]
    })
    return metadata
}

export function buildCanonicalFlowModelFromPreviewGraph(
    graphId: string,
    graph: CanonicalPreviewGraphPayload,
    options?: CanonicalModelBuildOptions,
): CanonicalFlowModel {
    const baseFlow = cloneFlowDefinition(options?.flow)
    const nodes: CanonicalFlowNode[] = graph.nodes.flatMap((nodePayload) => {
        const nodeId = typeof nodePayload.id === 'string' ? nodePayload.id : null
        if (!nodeId) {
            return []
        }
        const attrs = enrichNodeAttrsFromTypedPayload(nodePayload, typedFlowNode(baseFlow, nodeId))
        return [{
            id: nodeId,
            attrs,
        }]
    })

    const edges: CanonicalFlowEdge[] = baseFlow && asUnknownRecord(baseFlow.nodes) ? flowEdgesFromDefinition(baseFlow, graph.edges) : graph.edges.flatMap((edgePayload) => {
        const source = typeof edgePayload.from === 'string'
            ? edgePayload.from
            : typeof edgePayload.source === 'string'
                ? edgePayload.source
                : null
        const target = typeof edgePayload.to === 'string'
            ? edgePayload.to
            : typeof edgePayload.target === 'string'
                ? edgePayload.target
                : null
        if (!source || !target) {
            return []
        }
        return [{
            source,
            target,
            attrs: cloneCanonicalAttrMap(edgePayload, PREVIEW_EDGE_META_KEYS),
        }]
    })

    return {
        graphId,
        flowMetadata: canonicalizeFlowMetadata(flowMetadataFromFlow(baseFlow, graph.metadata)),
        nodes,
        edges,
        flow: baseFlow,
    }
}

export function buildCanonicalFlowModelFromEditorState(
    graphId: string,
    input: CanonicalEditorStateInput,
): CanonicalFlowModel {
    const nodes: CanonicalFlowNode[] = input.nodes.map((node) => {
        return {
            id: node.id,
            attrs: cloneCanonicalAttrMap(asUnknownRecord(node.data), EDITOR_NODE_EXCLUDED_ATTR_KEYS),
        }
    })

    const edges: CanonicalFlowEdge[] = input.edges.map((edge) => {
        return {
            source: edge.source,
            target: edge.target,
            attrs: cloneCanonicalAttrMap(asUnknownRecord(edge.data), EPHEMERAL_EDGE_ATTR_KEYS),
        }
    })

    return {
        graphId,
        flowMetadata: canonicalizeFlowMetadata(cloneCanonicalAttrMap(input.flowMetadata)),
        nodes,
        edges,
        flow: cloneFlowDefinition(input.flow),
    }
}

function readStringAttr(attrs: CanonicalAttrMap, key: string): string {
    const value = attrs[key]
    return typeof value === 'string' ? value : ''
}

function readNumberValue(value: unknown): number | undefined {
    if (typeof value === 'number' && Number.isFinite(value)) {
        return value
    }
    if (typeof value === 'string' && value.trim()) {
        const parsed = Number(value)
        return Number.isFinite(parsed) ? parsed : undefined
    }
    return undefined
}

function readNumberAttr(attrs: CanonicalAttrMap, key: string): number | undefined {
    return readNumberValue(attrs[key])
}

// A field the editor holds wins, even when cleared; only a field it never
// held keeps the stored value.
function editedText(attrs: CanonicalAttrMap, key: string, stored: unknown): unknown {
    return key in attrs ? readStringAttr(attrs, key) || undefined : stored
}

function editedNumber(attrs: CanonicalAttrMap, key: string, stored: unknown): unknown {
    return key in attrs ? readNumberAttr(attrs, key) : stored
}

function readBooleanAttr(attrs: CanonicalAttrMap, key: string): boolean | undefined {
    const value = attrs[key]
    if (typeof value === 'boolean') {
        return value
    }
    if (value === 'true') {
        return true
    }
    if (value === 'false') {
        return false
    }
    return undefined
}

export function sanitizeFlowId(flowName: string): string {
    const raw = flowName.replace(/\.(ya?ml|json)$/i, '')
    const replaced = raw.replace(/[^A-Za-z0-9_]/g, '_')
    const normalized = replaced.length > 0 ? replaced : 'flow'
    if (/^[A-Za-z_]/.test(normalized)) {
        return normalized
    }
    return `_${normalized}`
}

function nodeKindFromAttrs(attrs: CanonicalAttrMap, baseNode?: Record<string, unknown> | null): string {
    const explicitKind = readStringAttr(attrs, 'kind')
    if (VALID_NODE_KINDS.has(explicitKind)) return explicitKind
    const configKind = readStringAttr(cloneCanonicalAttrMap(attrs.config), 'kind')
    if (VALID_NODE_KINDS.has(configKind)) return configKind
    const baseKind = typeof baseNode?.kind === 'string' ? baseNode.kind : ''
    if (VALID_NODE_KINDS.has(baseKind)) return baseKind
    const baseConfigKind = readStringAttr(cloneCanonicalAttrMap(asUnknownRecord(baseNode?.config)), 'kind')
    if (VALID_NODE_KINDS.has(baseConfigKind)) return baseConfigKind
    return 'agent_task'
}

function compactObject<T extends Record<string, unknown>>(value: T): T {
    Object.keys(value).forEach((key) => {
        const item = value[key]
        if (
            item === undefined
            || (Array.isArray(item) && item.length === 0)
            || (item && typeof item === 'object' && !Array.isArray(item) && Object.keys(item).length === 0)
        ) {
            delete value[key]
        }
    })
    return value
}

function parseStringArrayJson(value: unknown): string[] {
    if (!value) return []
    if (Array.isArray(value)) return value.filter((item): item is string => typeof item === 'string')
    if (typeof value !== 'string' || !value.trim()) return []
    try {
        const parsed = JSON.parse(value)
        return Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === 'string') : []
    } catch {
        return []
    }
}

export const DEFAULT_EXIT_RESULT = { name: 'completed', outcome: 'success' }

// The node's config: its editor config (`attrs.config`, else the stored one)
// with the flattened editor fields applied. Fields the server requires stay
// present even when empty, so an incomplete node reaches validation.
function nodeConfigFromAttrs(
    kind: string,
    attrs: CanonicalAttrMap,
    baseConfig: Record<string, unknown> | null | undefined,
    fork: { branches: string[]; join: string | undefined },
): Record<string, unknown> {
    const base = { ...(asUnknownRecord(attrs.config) ?? baseConfig ?? {}) }
    if (kind === 'agent_task' || kind === 'human_gate') {
        return compactObject({ ...base, kind, prompt: readStringAttr(attrs, 'prompt') })
    }
    if (kind === 'tool') return compactObject({ ...base, kind, command: readStringAttr(attrs, 'tool.command') })
    if (kind === 'subflow') {
        return {
            ...compactObject({
                ...base,
                kind,
                input_map: asUnknownRecord(attrs.input_map) ?? asUnknownRecord(base.input_map) ?? undefined,
                output_map: asUnknownRecord(attrs.output_map) ?? asUnknownRecord(base.output_map) ?? undefined,
            }),
            flow_ref: readStringAttr(attrs, 'flow_ref') || String(base.flow_ref ?? 'child'),
            results: asUnknownRecord(base.results) ?? {},
        }
    }
    if (kind === 'map') {
        const onItemFailure = editedText(attrs, 'on_item_failure', base.on_item_failure)
        const inputMap = 'input_map' in attrs ? asUnknownRecord(attrs.input_map) : asUnknownRecord(base.input_map)
        const outputMap = 'output_map' in attrs ? asUnknownRecord(attrs.output_map) : asUnknownRecord(base.output_map)
        return {
            ...compactObject({
                ...base,
                kind,
                max_parallel: 'max_parallel' in attrs ? readNumberAttr(attrs, 'max_parallel') : readNumberValue(base.max_parallel),
                id_field: editedText(attrs, 'id_field', base.id_field),
                depends_on_field: editedText(attrs, 'depends_on_field', base.depends_on_field),
                execution_field: editedText(attrs, 'execution_field', base.execution_field),
                on_item_failure: onItemFailure === 'fail_fast' || onItemFailure === 'continue' ? onItemFailure : undefined,
                input_map: inputMap ?? undefined,
                output_map: outputMap ?? undefined,
            }),
            flow_ref: 'flow_ref' in attrs ? readStringAttr(attrs, 'flow_ref') : (typeof base.flow_ref === 'string' ? base.flow_ref : ''),
            items_from: 'items_from' in attrs ? readStringAttr(attrs, 'items_from') : (typeof base.items_from === 'string' ? base.items_from : ''),
            outputs_to: 'outputs_to' in attrs ? readStringAttr(attrs, 'outputs_to') : (typeof base.outputs_to === 'string' ? base.outputs_to : ''),
        }
    }
    if (kind === 'parallel') {
        return {
            ...compactObject({
                ...base,
                kind,
                max_parallel: readNumberAttr(attrs, 'max_parallel') ?? base.max_parallel,
            }),
            branches: fork.branches,
            join: fork.join ?? (typeof base.join === 'string' ? base.join : ''),
        }
    }
    if (kind === 'switch') {
        return {
            ...base,
            kind,
            on: typeof base.on === 'string' ? base.on : '',
            cases: asUnknownRecord(base.cases) ?? {},
            otherwise: typeof base.otherwise === 'string' ? base.otherwise : '',
        }
    }
    if (kind === 'exit') {
        return { ...compactObject({ ...base, kind }), result: asUnknownRecord(base.result) ?? { ...DEFAULT_EXIT_RESULT } }
    }
    return compactObject({ ...base, kind })
}

const DUPLICATE_DECISION_MARKER = ' (duplicate '

function duplicateDecisionKey(decision: string, count: number): string {
    return `${decision}${DUPLICATE_DECISION_MARKER}${count})`
}

/** Decision IDs a flow declares more than once on one node, as "node.decision". */
export function duplicateDecisionsInFlow(flow: unknown): string[] {
    const nodes = asUnknownRecord(asUnknownRecord(flow)?.nodes) ?? {}
    return Object.entries(nodes).flatMap(([nodeId, node]) => (
        Object.keys(asUnknownRecord(asUnknownRecord(node)?.routes) ?? {})
            .filter((key) => key.includes(DUPLICATE_DECISION_MARKER))
            .map((key) => `${nodeId}.${key.slice(0, key.indexOf(DUPLICATE_DECISION_MARKER))}`)
    ))
}

// Edges leaving a node, serialized back into that node's own `routes` map
// (or, for a fork, its branches and join). A drawn edge without a decision ID
// gets a free `next`-style ID.
function nodeRoutingFromEdges(kind: string, edges: CanonicalFlowEdge[]) {
    if (kind === 'parallel') {
        const joinEdge = edges.find((edge) => edge.attrs.kind === 'join')
        return {
            routes: undefined,
            fork: {
                branches: edges.filter((edge) => edge !== joinEdge).map((edge) => edge.target),
                join: joinEdge?.target,
            },
        }
    }
    // A Map, so decision IDs such as `constructor` are never confused with
    // inherited object properties.
    const routes = new Map<string, Record<string, unknown>>()
    const taken = new Set(edges.map((edge) => readStringAttr(edge.attrs, 'decision')).filter(Boolean))
    const seen = new Map<string, number>()
    edges.forEach((edge) => {
        let decision = readStringAttr(edge.attrs, 'decision')
        if (decision && routes.has(decision)) {
            // Two edges declaring one decision are an authoring error: keep
            // both under an ID that can never validate, so preview reports
            // it and save refuses it, instead of renaming either.
            const count = (seen.get(decision) ?? 1) + 1
            seen.set(decision, count)
            decision = duplicateDecisionKey(decision, count)
        } else if (!decision) {
            let suffix = 1
            do {
                decision = suffix === 1 ? 'next' : `next_${suffix}`
                suffix += 1
            } while (taken.has(decision) || routes.has(decision))
        }
        const clearsContext = parseStringArrayJson(edge.attrs.clears_context)
        routes.set(decision, compactObject({
            to: edge.target,
            description: readStringAttr(edge.attrs, 'description').trim() || undefined,
            label: readStringAttr(edge.attrs, 'label') || undefined,
            clears_context: clearsContext.length > 0 ? clearsContext : undefined,
            extensions: extensionAttrs(edge.attrs, EDGE_EXTENSION_CORE_KEYS),
        }))
    })
    return {
        routes: routes.size > 0 ? Object.fromEntries(routes) : undefined,
        fork: { branches: [], join: undefined },
    }
}

function extensionAttrs(attrs: CanonicalAttrMap, coreKeys: Set<string>): CanonicalAttrMap {
    return Object.fromEntries(
        Object.entries(attrs).filter(([key, value]) => (
            !coreKeys.has(key)
            // Editor form fields default to '' when unset; they are not extensions.
            && value !== ''
            && !DEPRECATED_DOT_METADATA_KEYS.has(key)
            && !DEPRECATED_DOT_NODE_KEYS.has(key)
            && isCanonicalAttrValue(value)
        )),
    )
}

function flowInputsFromAttrs(attrs: CanonicalAttrMap): unknown[] {
    const rawInputs = readStringAttr(attrs, 'inputs')
    if (!rawInputs) return []
    try {
        const parsed = JSON.parse(rawInputs)
        return Array.isArray(parsed) ? parsed : []
    } catch {
        return []
    }
}

function flowDefaultsFromAttrs(attrs: CanonicalAttrMap, baseDefaults?: Record<string, unknown> | null): Record<string, unknown> {
    return compactObject({
        ...(baseDefaults ?? {}),
        max_retries: editedNumber(attrs, 'max_retries', baseDefaults?.max_retries),
        llm_model: editedText(attrs, 'llm_model', baseDefaults?.llm_model),
        llm_provider: editedText(attrs, 'llm_provider', baseDefaults?.llm_provider),
        reasoning_effort: editedText(attrs, 'reasoning_effort', baseDefaults?.reasoning_effort),
        reasoning_summary: 'reasoning_summary' in attrs ? readStringAttr(attrs, 'reasoning_summary') || undefined : baseDefaults?.reasoning_summary,
        service_tier: 'service_tier' in attrs ? readStringAttr(attrs, 'service_tier') || undefined : baseDefaults?.service_tier,
        session_config: 'session_config' in attrs ? parseSessionConfig(attrs.session_config) : baseDefaults?.session_config,

    })
}

function retryFromAttrs(attrs: CanonicalAttrMap, baseRetry?: Record<string, unknown> | null): Record<string, unknown> | undefined {
    return compactObject({
        ...(baseRetry ?? {}),
        policy: editedText(attrs, 'retry_policy', baseRetry?.policy),
        max_retries: editedNumber(attrs, 'max_retries', baseRetry?.max_retries),
    })
}

function executionFromAttrs(attrs: CanonicalAttrMap, baseExecution?: Record<string, unknown> | null): Record<string, unknown> | undefined {
    return compactObject({
        ...(baseExecution ?? {}),
        llm_model: editedText(attrs, 'llm_model', baseExecution?.llm_model),
        llm_provider: editedText(attrs, 'llm_provider', baseExecution?.llm_provider),
        reasoning_effort: editedText(attrs, 'reasoning_effort', baseExecution?.reasoning_effort),
        reasoning_summary: 'reasoning_summary' in attrs ? readStringAttr(attrs, 'reasoning_summary') || undefined : baseExecution?.reasoning_summary,
        service_tier: 'service_tier' in attrs ? readStringAttr(attrs, 'service_tier') || undefined : baseExecution?.service_tier,
        session_config: 'session_config' in attrs ? parseSessionConfig(attrs.session_config) : baseExecution?.session_config,

    })
}

function runtimeFromAttrs(attrs: CanonicalAttrMap, kind: string, baseRuntime?: Record<string, unknown> | null): Record<string, unknown> | undefined {
    return compactObject({
        ...(baseRuntime ?? {}),
        session: kind === 'agent_task' ? editedText(attrs, 'session', baseRuntime?.session) : undefined,
        isolated: kind === 'agent_task' && (attrs.isolated ?? baseRuntime?.isolated) === true ? true : undefined,
        class: editedText(attrs, 'class', baseRuntime?.class),
        timeout: editedText(attrs, 'timeout', baseRuntime?.timeout),
    })
}

function contractsFromAttrs(attrs: CanonicalAttrMap, kind: string, baseContracts?: Record<string, unknown> | null): Record<string, unknown> | undefined {
    return compactObject({
        ...(baseContracts ?? {}),
        // Agent tasks answer with the one response contract there is; no other kind takes one.
        response: kind === 'agent_task' ? 'decision_envelope' : undefined,
        reads_context: 'spark.reads_context' in attrs
            ? parseStringArrayJson(attrs['spark.reads_context'])
            : baseContracts?.reads_context,
        writes_context: 'spark.writes_context' in attrs
            ? parseStringArrayJson(attrs['spark.writes_context'])
            : baseContracts?.writes_context,
    })
}

function managerFromAttrs(attrs: CanonicalAttrMap, baseManager?: Record<string, unknown> | null): Record<string, unknown> | undefined {
    const actions = readStringAttr(attrs, 'manager.actions')
    return compactObject({
        ...(baseManager ?? {}),
        poll_interval: editedText(attrs, 'manager.poll_interval', baseManager?.poll_interval),
        max_cycles: editedNumber(attrs, 'manager.max_cycles', baseManager?.max_cycles),
        stop_condition: editedText(attrs, 'manager.stop_condition', baseManager?.stop_condition),
        actions: 'manager.actions' in attrs
            ? actions.split(',').map((entry) => entry.trim()).filter(Boolean)
            : baseManager?.actions,
        steer_cooldown: editedText(attrs, 'manager.steer_cooldown', baseManager?.steer_cooldown),
        child_autostart: 'stack.child_autostart' in attrs ? readBooleanAttr(attrs, 'stack.child_autostart') : baseManager?.child_autostart,
    })
}

function mergeExtensions(
    baseExtensions: Record<string, unknown> | null,
    attrs: CanonicalAttrMap,
    coreKeys: Set<string>,
): Record<string, unknown> | undefined {
    return compactObject({
        ...(baseExtensions ?? {}),
        ...extensionAttrs(attrs, coreKeys),
    })
}

function nodeFromCanonicalAttrs(
    nodeId: string,
    attrs: CanonicalAttrMap,
    baseNode: Record<string, unknown> | null | undefined,
    outgoingEdges: CanonicalFlowEdge[],
): Record<string, unknown> {
    const kind = nodeKindFromAttrs(attrs, baseNode)
    const { routes, fork } = nodeRoutingFromEdges(kind, outgoingEdges)
    const nextNode = compactObject({
        ...(baseNode ?? {}),
        kind,
        label: readStringAttr(attrs, 'label') || String(baseNode?.label ?? nodeId),
        description: editedText(attrs, 'description', baseNode?.description),
        role: kind === 'agent_task' ? editedText(attrs, 'role', baseNode?.role) : undefined,
        model_profile: kind === 'agent_task' ? editedText(attrs, 'model_profile', baseNode?.model_profile) : undefined,
        config: nodeConfigFromAttrs(kind, attrs, asUnknownRecord(baseNode?.config), fork),
        contracts: contractsFromAttrs(attrs, kind, asUnknownRecord(baseNode?.contracts)),
        runtime: runtimeFromAttrs(attrs, kind, asUnknownRecord(baseNode?.runtime)),
        manager: managerFromAttrs(attrs, asUnknownRecord(baseNode?.manager)),
        retry: retryFromAttrs(attrs, asUnknownRecord(baseNode?.retry)),
        execution: executionFromAttrs(attrs, asUnknownRecord(baseNode?.execution)),
        ui: asUnknownRecord(attrs.ui) ?? asUnknownRecord(baseNode?.ui) ?? undefined,
        extensions: mergeExtensions(asUnknownRecord(baseNode?.extensions), attrs, NODE_EXTENSION_CORE_KEYS),
        routes,
    })
    return nextNode
}

// The editor edits only the lock key; scope and conflict policy have one allowed value each.
function executionLockFromAttrs(attrs: CanonicalAttrMap, baseLock: unknown): unknown {
    if (!('execution_lock' in attrs)) return baseLock ?? undefined
    const key = readStringAttr(attrs, 'execution_lock').trim()
    return key ? { scope: 'project', key, conflict_policy: 'queue' } : undefined
}

export function buildFlowDefinitionFromCanonicalFlowModel(flowName: string, model: CanonicalFlowModel): CanonicalFlowDefinition {
    const flowMetadata = model.flowMetadata
    const baseFlow = cloneFlowDefinition(model.flow) ?? {}
    const baseNodes = asUnknownRecord(baseFlow.nodes)
    delete baseFlow.edges
    const nodes = Object.fromEntries(model.nodes.map((node) => {
        const outgoingEdges = model.edges.filter((edge) => edge.source === node.id)
        return [node.id, nodeFromCanonicalAttrs(node.id, node.attrs, asUnknownRecord(baseNodes?.[node.id]), outgoingEdges)]
    }))
    const inputs = flowInputsFromAttrs(flowMetadata)
    return {
        ...baseFlow,
        schema_version: '2',
        id: readStringAttr(flowMetadata, 'id') || String(baseFlow.id ?? sanitizeFlowId(flowName)),
        title: readStringAttr(flowMetadata, 'title').trim() || flowName,
        // A cleared field stays cleared; only a field the settings never held keeps the flow's own.
        description: 'description' in flowMetadata ? readStringAttr(flowMetadata, 'description').trim() : String(baseFlow.description ?? ''),
        goal: 'goal' in flowMetadata ? readStringAttr(flowMetadata, 'goal').trim() : String(baseFlow.goal ?? ''),
        execution_lock: executionLockFromAttrs(flowMetadata, baseFlow.execution_lock),
        inputs: 'inputs' in flowMetadata ? inputs : (Array.isArray(baseFlow.inputs) ? baseFlow.inputs : []),
        defaults: flowDefaultsFromAttrs(flowMetadata, asUnknownRecord(baseFlow.defaults)),
        nodes,
        // The editor holds every metadata key, so one it no longer holds was removed.
        metadata: compactObject(extensionAttrs(flowMetadata, FLOW_METADATA_CORE_KEYS)),
    }
}
