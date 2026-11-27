import type { CanonicalPreviewGraphPayload } from '@/lib/canonicalFlowModel'
import { parseConversationSegmentResponse } from './conversationsApi'
import type { ConversationSegmentResponse } from './conversationsApi'
import { encodeFlowPath } from '@/lib/flowPaths'
import type { PipelineContinuePayload, PipelineStartPayload } from '@/lib/pipelineStartPayload'
import type { FormReply } from '@/lib/forms'
import {
    ApiHttpError,
    ApiSchemaError,
    asOptionalNullableString,
    asOptionalString,
    asOptionalStringArray,
    asUnknownRecord,
    expectObjectRecord,
    expectString,
    fetchJsonWithValidation,
    fetchSpark,
    fetchTextWithValidation,
    parseDiagnosticList,
} from './shared'
import { notifyAttentionChanged } from './attentionApi'
import { environmentProxyPrefix, getActiveEnvironmentId } from '../activeEnvironment'

const ATTRACTOR_BASE = '/attractor'

/** An attractor URL in `environmentId` (`null`: this machine), by default the active environment. */
export function attractorUrl(path: string, environmentId: string | null = getActiveEnvironmentId()): string {
    return `${environmentProxyPrefix(environmentId)}${ATTRACTOR_BASE}${path}`
}

function projectQuery(projectPath: string | null): string {
    return projectPath ? `?project_path=${encodeURIComponent(projectPath)}` : ''
}

export function pipelineJournalUrl(
    pipelineId: string,
    options?: {
        limit?: number
        beforeSequence?: number | null
    },
): string {
    const params = new URLSearchParams()
    if (typeof options?.limit === 'number' && Number.isFinite(options.limit)) {
        params.set('limit', String(options.limit))
    }
    if (typeof options?.beforeSequence === 'number' && Number.isFinite(options.beforeSequence)) {
        params.set('before_sequence', String(options.beforeSequence))
    }
    const query = params.toString()
    return `${attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/journal`)}${query ? `?${query}` : ''}`
}

export interface FlowFile {
    name: string
    content: string
}

export type FlowDefinitionPayload = Record<string, unknown>

export interface FlowPayloadResponse {
    name: string
    layer?: 'org' | 'bundled'
    /** The flow's files in directory order, `flow.md` first. */
    files: FlowFile[]
    flow: FlowDefinitionPayload
}

/** A save sends exactly one: the structured editor's flow, or edited files from the file view. */
// A file view save sends edited and new files, and the node files it deletes.
export type FlowSaveContent = { flow: FlowDefinitionPayload } | { files: FlowFile[]; deleted_files?: string[] }

export interface SaveFlowApiResponse {
    ok: boolean
    statusCode: number
    payload: unknown
}

export interface PreviewResponsePayload {
    status: string
    flow?: Record<string, unknown>
    graph?: CanonicalPreviewGraphPayload
    diagnostics?: import('@/state/store-types').DiagnosticEntry[]
    errors?: import('@/state/store-types').DiagnosticEntry[]
    error?: string
}

export interface PipelineStartResponse {
    status: string
    pipeline_id?: string
    run_id?: string
    working_directory?: string
    model?: string
    provider?: string | null
    llm_provider?: string | null
    llm_profile?: string | null
    reasoning_effort?: string | null
    execution_mode?: string
    execution_profile_id?: string
    execution_container_image?: string | null
    execution_lock?: {
        scope: string
        key: string
        conflict_policy: string
        identity: string
        state: string
        queue_position?: number | null
    } | null
    diagnostics?: import('@/state/store-types').DiagnosticEntry[]
    errors?: import('@/state/store-types').DiagnosticEntry[]
    error?: string
}

export interface TokenUsageBucketResponse {
    input_tokens: number
    cached_input_tokens: number
    output_tokens: number
    total_tokens: number
}

export interface TokenUsageBreakdownResponse extends TokenUsageBucketResponse {
    by_model: Record<string, TokenUsageBucketResponse>
    /** Set when some requests reported no usage, so the totals leave them out. */
    coverage?: 'partial'
    requests_without_usage?: number
}

export interface ModelEstimatedCostResponse {
    currency: string
    amount: number | null
    status: 'estimated' | 'unpriced'
}

export interface EstimatedModelCostResponse {
    currency: string
    amount: number
    status: 'estimated' | 'partial_unpriced' | 'unpriced'
    unpriced_models: string[]
    by_model?: Record<string, ModelEstimatedCostResponse>
}

export interface PipelineStatusResponse {
    pipeline_id: string
    run_id: string
    title?: string | null
    first_launch_input?: string | null
    status: string
    outcome?: 'success' | 'failure' | null
    outcome_reason_code?: string | null
    outcome_reason_message?: string | null
    flow_name?: string
    flow_title?: string | null
    working_directory?: string
    project_path?: string
    git_branch?: string | null
    git_commit?: string | null
    spec_id?: string | null
    plan_id?: string | null
    model?: string
    provider?: string | null
    llm_provider?: string | null
    llm_profile?: string | null
    reasoning_effort?: string | null
    last_error?: string | null
    token_usage?: number | null
    token_usage_breakdown?: TokenUsageBreakdownResponse | null
    estimated_model_cost?: EstimatedModelCostResponse | null
    current_node?: string | null
    completed_nodes?: string[]
    progress?: {
        current_node?: string | null
        completed_nodes?: string[]
        completed_count?: number
    }
    started_at?: string
    ended_at?: string | null
    idle_ms?: number
    continued_from_run_id?: string | null
    continued_from_node?: string | null
    continued_from_flow_mode?: string | null
    continued_from_flow_name?: string | null
    parent_run_id?: string | null
    parent_node_id?: string | null
    root_run_id?: string | null
    child_invocation_index?: number | null
    execution_mode?: string
    execution_profile_id?: string
    execution_container_image?: string | null
    execution_profile_capabilities?: unknown
    execution_lock?: {
        scope: string
        key: string
        conflict_policy: string
        identity: string
        state: string
        queue_position?: number | null
    } | null
    cleanup_error?: string
    launch_context?: Record<string, unknown> | null
    agent_settings?: Record<string, RunAgentSettingsResponse>
    executions?: NodeExecutionResponse[]
    child_runs?: ChildRunActivityResponse[]
}

export interface NodeExecutionResponse {
    run_id: string
    node_id: string
    stage_index: number
    attempt: number
    status: Record<string, unknown> | null
}

export interface ChildRunActivityResponse {
    run_id: string
    executions: NodeExecutionResponse[]
}

export interface PipelineCancelResponse {
    status: string
    pipeline_id: string
}

export interface PipelineSteerResponse {
    /** delivered | rejected, or validation_error with `error`. */
    status: string
    reason: string | null
    message: string | null
    error: string | null
}

export interface PipelineCheckpointResponse {
    pipeline_id: string
    checkpoint: Record<string, unknown>
}

export interface PipelineContextResponse {
    pipeline_id: string
    context: Record<string, unknown>
}

export interface PipelineResultResponse {
    run_id: string
    status: string
    state: 'pending' | 'ready' | 'unavailable' | 'error'
    source_node_id?: string | null
    source_artifact_path?: string | null
    display_mode?: 'raw' | 'summary' | null
    body_markdown: string
    summary_enabled: boolean
    summary_prompt?: string | null
    summary_error?: string | null
    error?: string | null
}

export interface PipelineQuestionsResponse {
    questions: Array<Record<string, unknown>>
}

export interface RunJournalEntryResponse {
    id: string
    sequence: number
    emitted_at: string
    kind: string
    raw_type: string
    severity: string
    summary: string
    node_id?: string | null
    stage_index?: number | null
    source_scope?: string | null
    source_parent_node_id?: string | null
    source_flow_name?: string | null
    question_id?: string | null
    payload: Record<string, unknown>
}

export interface RunJournalPageResponse {
    pipeline_id: string
    entries: RunJournalEntryResponse[]
    oldest_sequence?: number | null
    newest_sequence?: number | null
    has_older: boolean
}

export interface PipelineAnswerResponse {
    status: string
    pipeline_id: string
    question_id: string
}

export type PipelineGraphResponse = string
export type PipelineGraphPreviewResponse = PreviewResponsePayload

export interface RunRecordResponse {
    run_id: string
    title?: string | null
    first_launch_input?: string | null
    flow_name: string
    flow_title?: string | null
    status: string
    outcome?: 'success' | 'failure' | null
    outcome_reason_code?: string | null
    outcome_reason_message?: string | null
    working_directory: string
    project_path?: string
    git_branch?: string | null
    git_commit?: string | null
    spec_id?: string | null
    plan_id?: string | null
    model: string
    provider?: string | null
    llm_provider?: string | null
    llm_profile?: string | null
    reasoning_effort?: string | null
    started_at: string
    ended_at?: string | null
    /** Milliseconds it sat stopped before its retries, which its duration leaves out. */
    idle_ms?: number
    last_error?: string
    token_usage?: number | null
    token_usage_breakdown?: TokenUsageBreakdownResponse | null
    estimated_model_cost?: EstimatedModelCostResponse | null
    current_node?: string | null
    continued_from_run_id?: string | null
    continued_from_node?: string | null
    continued_from_flow_mode?: string | null
    continued_from_flow_name?: string | null
    parent_run_id?: string | null
    parent_node_id?: string | null
    root_run_id?: string | null
    child_invocation_index?: number | null
    execution_mode?: string
    execution_profile_id?: string
    execution_container_image?: string | null
    execution_profile_capabilities?: unknown
    execution_lock?: {
        scope: string
        key: string
        conflict_policy: string
        identity: string
        state: string
        queue_position?: number | null
    } | null
    cleanup_error?: string
    launch_context?: Record<string, unknown> | null
    agent_settings?: Record<string, RunAgentSettingsResponse>
}

interface PreviewRequestOptions {
    flowName?: string | null
    projectPath?: string | null
    expandChildren?: boolean
    /** The environment to preview in, when not the active one. */
    environmentId?: string | null
}

export interface RunAgentSettingsResponse {
    provider: string
    llm_profile?: string | null
    model?: string | null
    reasoning_effort?: string | null
    thinking?: string | null
    thinking_budget_tokens?: number | null
    reasoning_mode?: string | null
    reasoning_summary?: string | null
    session_config?: Record<string, string>
}

export interface RunsListResponse {
    runs: RunRecordResponse[]
}

export interface RuntimeStatusResponse {
    status: string
    outcome?: 'success' | 'failure' | null
    outcome_reason_code?: string | null
    outcome_reason_message?: string | null
    last_error?: string | null
    last_working_directory?: string | null
    last_model?: string | null
    last_completed_nodes?: string[] | null
    last_flow_name?: string | null
}

function parseRunJournalEntryResponse(
    payload: unknown,
    endpoint = '/attractor/pipelines/{id}/journal',
): RunJournalEntryResponse | null {
    const record = asUnknownRecord(payload)
    if (!record) {
        return null
    }
    const sequence = record.sequence
    if (
        typeof record.id !== 'string'
        || typeof sequence !== 'number'
        || !Number.isFinite(sequence)
        || typeof record.emitted_at !== 'string'
        || typeof record.kind !== 'string'
        || typeof record.raw_type !== 'string'
        || typeof record.severity !== 'string'
        || typeof record.summary !== 'string'
    ) {
        return null
    }
    return {
        id: record.id,
        sequence,
        emitted_at: record.emitted_at,
        kind: record.kind,
        raw_type: record.raw_type,
        severity: record.severity,
        summary: record.summary,
        node_id: asOptionalNullableString(record.node_id),
        stage_index: typeof record.stage_index === 'number'
            ? record.stage_index
            : record.stage_index === null
                ? null
                : undefined,
        source_scope: asOptionalNullableString(record.source_scope),
        source_parent_node_id: asOptionalNullableString(record.source_parent_node_id),
        source_flow_name: asOptionalNullableString(record.source_flow_name),
        question_id: asOptionalNullableString(record.question_id),
        payload: expectObjectRecord(record.payload, endpoint),
    }
}

export function parseFlowListResponse(payload: unknown, endpoint = '/attractor/api/flows'): string[] {
    if (!Array.isArray(payload)) {
        throw new ApiSchemaError(endpoint, 'Expected an array of flow names.')
    }
    if (!payload.every((entry) => typeof entry === 'string')) {
        throw new ApiSchemaError(endpoint, 'Expected every flow name to be a string.')
    }
    return [...payload]
}

export function expectFlowFiles(value: unknown, endpoint: string): FlowFile[] {
    if (!Array.isArray(value)) {
        throw new ApiSchemaError(endpoint, 'Expected files to be an array.')
    }
    return value.map((entry) => {
        const file = expectObjectRecord(entry, endpoint)
        return {
            name: expectString(file.name, endpoint, 'files.name'),
            content: expectString(file.content, endpoint, 'files.content'),
        }
    })
}

export function parseFlowPayloadResponse(payload: unknown, endpoint = '/attractor/api/flows/{name}'): FlowPayloadResponse {
    const record = expectObjectRecord(payload, endpoint)
    return {
        name: typeof record.name === 'string' ? record.name : '',
        layer: record.layer === 'org' || record.layer === 'bundled' ? record.layer : undefined,
        files: expectFlowFiles(record.files, endpoint),
        flow: inRouteOrder(expectObjectRecord(record.flow, endpoint), asUnknownRecord(record.route_order)),
    }
}

// The flow's route maps arrive with their keys sorted, and `order` lists each step's routes as
// written. Put back in that order, the editor shows, saves and previews them as the author wrote them.
function inRouteOrder(flow: FlowDefinitionPayload, order: Record<string, unknown> | null): FlowDefinitionPayload {
    const nodes = asUnknownRecord(flow.nodes)
    if (!nodes || !order) return flow
    return {
        ...flow,
        nodes: Object.fromEntries(Object.entries(nodes).map(([nodeId, value]) => {
            const node = asUnknownRecord(value)
            const routes = asUnknownRecord(node?.routes)
            const keys = order[nodeId]
            if (!node || !routes || !Array.isArray(keys)) return [nodeId, value]
            const rank = (key: string) => (keys.includes(key) ? keys.indexOf(key) : keys.length)
            const sorted = Object.entries(routes).sort(([left], [right]) => rank(left) - rank(right))
            return [nodeId, { ...node, routes: Object.fromEntries(sorted) }]
        })),
    }
}

export function parsePreviewResponse(payload: unknown, endpoint = '/attractor/preview'): PreviewResponsePayload {
    const record = expectObjectRecord(payload, endpoint)
    const status = typeof record.status === 'string' ? record.status : 'ok'
    const graphRecord = asUnknownRecord(record.graph)
    let graph: CanonicalPreviewGraphPayload | undefined
    if (graphRecord) {
        const nodes = graphRecord.nodes
        const edges = graphRecord.edges
        if (!Array.isArray(nodes) || !Array.isArray(edges)) {
            throw new ApiSchemaError(endpoint, 'Expected "graph.nodes" and "graph.edges" to be arrays.')
        }
        const normalizedNodes = nodes
            .map((node) => asUnknownRecord(node))
            .filter((node): node is Record<string, unknown> => node !== null)
        const normalizedEdges = edges
            .map((edge) => asUnknownRecord(edge))
            .filter((edge): edge is Record<string, unknown> => edge !== null)
        graph = {
            nodes: normalizedNodes,
            edges: normalizedEdges,
            metadata: asUnknownRecord(graphRecord.metadata),
            child_previews: asUnknownRecord(graphRecord.child_previews),
        }
    }
    return {
        status,
        flow: asUnknownRecord(record.flow) ?? undefined,
        graph,
        diagnostics: parseDiagnosticList(record.diagnostics, endpoint, 'diagnostics'),
        errors: parseDiagnosticList(record.errors, endpoint, 'errors'),
        error: asOptionalString(record.error),
    }
}

export function parsePipelineStartResponse(payload: unknown, endpoint = '/attractor/pipelines'): PipelineStartResponse {
    const record = expectObjectRecord(payload, endpoint)
    const executionLockRecord = asUnknownRecord(record.execution_lock)
    return {
        status: expectString(record.status, endpoint, 'status'),
        pipeline_id: asOptionalString(record.pipeline_id),
        run_id: asOptionalString(record.run_id),
        working_directory: asOptionalString(record.working_directory),
        model: asOptionalString(record.model),
        provider: asOptionalNullableString(record.provider),
        llm_provider: asOptionalNullableString(record.llm_provider),
        llm_profile: asOptionalNullableString(record.llm_profile),
        reasoning_effort: asOptionalNullableString(record.reasoning_effort),
        execution_mode: asOptionalString(record.execution_mode),
        execution_profile_id: asOptionalString(record.execution_profile_id),
        execution_container_image: asOptionalNullableString(record.execution_container_image),
        execution_lock: executionLockRecord
            ? {
                scope: expectString(executionLockRecord.scope, endpoint, 'execution_lock.scope'),
                key: expectString(executionLockRecord.key, endpoint, 'execution_lock.key'),
                conflict_policy: expectString(executionLockRecord.conflict_policy, endpoint, 'execution_lock.conflict_policy'),
                identity: expectString(executionLockRecord.identity, endpoint, 'execution_lock.identity'),
                state: expectString(executionLockRecord.state, endpoint, 'execution_lock.state'),
                queue_position: typeof executionLockRecord.queue_position === 'number'
                    ? executionLockRecord.queue_position
                    : executionLockRecord.queue_position === null
                        ? null
                        : undefined,
            }
            : null,
        diagnostics: parseDiagnosticList(record.diagnostics, endpoint, 'diagnostics'),
        errors: parseDiagnosticList(record.errors, endpoint, 'errors'),
        error: asOptionalString(record.error),
    }
}

export function parsePipelineStatusResponse(payload: unknown, endpoint = '/attractor/pipelines/{id}'): PipelineStatusResponse {
    const record = expectObjectRecord(payload, endpoint)
    const pipelineId = expectString(record.pipeline_id, endpoint, 'pipeline_id')
    const progressRecord = asUnknownRecord(record.progress)
    const progressCurrentNode = asOptionalNullableString(progressRecord?.current_node) ?? null
    const resolvedCurrentNode = progressCurrentNode ?? asOptionalNullableString(record.current_node) ?? null
    const progressCompletedNodes = asOptionalStringArray(progressRecord?.completed_nodes)
    const rawProgressCompletedCount = progressRecord?.completed_count
    const progressCompletedCount = typeof rawProgressCompletedCount === 'number' && Number.isFinite(rawProgressCompletedCount)
        ? rawProgressCompletedCount
        : undefined
    const runRecord = parseRunRecord({
        ...record,
        run_id: typeof record.run_id === 'string' ? record.run_id : pipelineId,
    }, { currentNode: resolvedCurrentNode })
    if (!runRecord) {
        throw new ApiSchemaError(endpoint, 'Expected a valid run detail payload.')
    }
    const completedNodes = asOptionalStringArray(record.completed_nodes) ?? progressCompletedNodes
    return {
        pipeline_id: pipelineId,
        ...runRecord,
        current_node: resolvedCurrentNode,
        completed_nodes: completedNodes,
        progress: progressRecord
            ? {
                current_node: progressCurrentNode,
                completed_nodes: progressCompletedNodes ?? [],
                completed_count: progressCompletedCount,
            }
            : undefined,
        executions: parseNodeExecutions(record.executions),
        child_runs: Array.isArray(record.child_runs) ? record.child_runs.map((value) => {
            const child = asUnknownRecord(value)
            return child && typeof child.run_id === 'string'
                ? { run_id: child.run_id, executions: parseNodeExecutions(child.executions) }
                : null
        }).filter((value): value is ChildRunActivityResponse => value !== null) : [],
    }
}

function parseNodeExecutions(value: unknown): NodeExecutionResponse[] {
    if (!Array.isArray(value)) return []
    return value.map((item) => {
        const record = asUnknownRecord(item)
        if (!record || typeof record.run_id !== 'string' || typeof record.node_id !== 'string'
            || typeof record.stage_index !== 'number' || typeof record.attempt !== 'number') return null
        return { run_id: record.run_id, node_id: record.node_id, stage_index: record.stage_index,
            attempt: record.attempt, status: asUnknownRecord(record.status) }
    }).filter((item): item is NodeExecutionResponse => item !== null)
}

export function parsePipelineCancelResponse(payload: unknown, endpoint = '/attractor/pipelines/{id}/cancel'): PipelineCancelResponse {
    const record = expectObjectRecord(payload, endpoint)
    return {
        status: expectString(record.status, endpoint, 'status'),
        pipeline_id: expectString(record.pipeline_id, endpoint, 'pipeline_id'),
    }
}

function parsePipelineSteerResponse(payload: unknown, endpoint = '/attractor/pipelines/{id}/steer'): PipelineSteerResponse {
    const record = expectObjectRecord(payload, endpoint)
    return {
        status: expectString(record.status, endpoint, 'status'),
        reason: asOptionalNullableString(record.reason) ?? null,
        message: asOptionalNullableString(record.message) ?? null,
        error: asOptionalNullableString(record.error) ?? null,
    }
}

export function parsePipelineCheckpointResponse(
    payload: unknown,
    endpoint = '/attractor/pipelines/{id}/checkpoint',
): PipelineCheckpointResponse {
    const record = expectObjectRecord(payload, endpoint)
    return {
        pipeline_id: expectString(record.pipeline_id, endpoint, 'pipeline_id'),
        checkpoint: expectObjectRecord(record.checkpoint, endpoint),
    }
}

export function parsePipelineContextResponse(payload: unknown, endpoint = '/attractor/pipelines/{id}/context'): PipelineContextResponse {
    const record = expectObjectRecord(payload, endpoint)
    return {
        pipeline_id: expectString(record.pipeline_id, endpoint, 'pipeline_id'),
        context: expectObjectRecord(record.context, endpoint),
    }
}

export function parsePipelineResultResponse(
    payload: unknown,
    endpoint = '/attractor/pipelines/{id}/result',
): PipelineResultResponse {
    const record = expectObjectRecord(payload, endpoint)
    const rawState = expectString(record.state, endpoint, 'state')
    const state: PipelineResultResponse['state'] =
        rawState === 'pending' || rawState === 'ready' || rawState === 'unavailable' || rawState === 'error'
            ? rawState
            : 'error'
    const rawDisplayMode = asOptionalNullableString(record.display_mode)
    const displayMode: PipelineResultResponse['display_mode'] =
        rawDisplayMode === 'raw' || rawDisplayMode === 'summary' ? rawDisplayMode : null
    return {
        run_id: expectString(record.run_id, endpoint, 'run_id'),
        status: expectString(record.status, endpoint, 'status'),
        state,
        source_node_id: asOptionalNullableString(record.source_node_id),
        source_artifact_path: asOptionalNullableString(record.source_artifact_path),
        display_mode: displayMode,
        body_markdown: typeof record.body_markdown === 'string' ? record.body_markdown : '',
        summary_enabled: record.summary_enabled === true,
        summary_prompt: asOptionalNullableString(record.summary_prompt),
        summary_error: asOptionalNullableString(record.summary_error),
        error: asOptionalNullableString(record.error),
    }
}

export function parsePipelineQuestionsResponse(
    payload: unknown,
    endpoint = '/attractor/pipelines/{id}/questions',
): PipelineQuestionsResponse {
    const record = expectObjectRecord(payload, endpoint)
    const rawQuestions = record.questions
    if (!Array.isArray(rawQuestions)) {
        throw new ApiSchemaError(endpoint, 'Expected "questions" to be an array.')
    }
    return {
        questions: rawQuestions
            .map((question) => asUnknownRecord(question))
            .filter((question): question is Record<string, unknown> => question !== null),
    }
}

export function parseRunJournalPageResponse(
    payload: unknown,
    endpoint = '/attractor/pipelines/{id}/journal',
): RunJournalPageResponse {
    const record = expectObjectRecord(payload, endpoint)
    const rawEntries = record.entries
    if (!Array.isArray(rawEntries)) {
        throw new ApiSchemaError(endpoint, 'Expected "entries" to be an array.')
    }
    return {
        pipeline_id: expectString(record.pipeline_id, endpoint, 'pipeline_id'),
        entries: rawEntries
            .map((entry) => parseRunJournalEntryResponse(entry, endpoint))
            .filter((entry): entry is RunJournalEntryResponse => entry !== null),
        oldest_sequence: typeof record.oldest_sequence === 'number'
            ? record.oldest_sequence
            : record.oldest_sequence === null
                ? null
                : undefined,
        newest_sequence: typeof record.newest_sequence === 'number'
            ? record.newest_sequence
            : record.newest_sequence === null
                ? null
                : undefined,
        has_older: record.has_older === true,
    }
}

export function parsePipelineAnswerResponse(
    payload: unknown,
    endpoint = '/attractor/pipelines/{id}/questions/{qid}/answer',
): PipelineAnswerResponse {
    const record = expectObjectRecord(payload, endpoint)
    // A refused answer leaves the question waiting; say why.
    if (record.status === 'validation_error') {
        throw new ApiHttpError(endpoint, 422, typeof record.error === 'string' ? record.error : null, payload)
    }
    return {
        status: expectString(record.status, endpoint, 'status'),
        pipeline_id: expectString(record.pipeline_id, endpoint, 'pipeline_id'),
        question_id: expectString(record.question_id, endpoint, 'question_id'),
    }
}

export function parsePipelineGraphResponse(payload: unknown, endpoint = '/attractor/pipelines/{id}/graph'): PipelineGraphResponse {
    if (typeof payload !== 'string') {
        throw new ApiSchemaError(endpoint, 'Expected SVG/text response body.')
    }
    if (payload.trim().length === 0) {
        throw new ApiSchemaError(endpoint, 'Expected non-empty SVG/text response body.')
    }
    return payload
}

export function parsePipelineGraphPreviewResponse(
    payload: unknown,
    endpoint = '/attractor/pipelines/{id}/graph-preview',
): PipelineGraphPreviewResponse {
    return parsePreviewResponse(payload, endpoint)
}

function parseTokenUsageBucket(value: unknown): TokenUsageBucketResponse | undefined {
    const record = asUnknownRecord(value)
    if (!record) {
        return undefined
    }
    const inputTokens = typeof record.input_tokens === 'number'
        ? record.input_tokens
        : typeof record.inputTokens === 'number'
            ? record.inputTokens
            : 0
    const cachedInputTokens = typeof record.cached_input_tokens === 'number'
        ? record.cached_input_tokens
        : typeof record.cachedInputTokens === 'number'
            ? record.cachedInputTokens
            : 0
    const outputTokens = typeof record.output_tokens === 'number'
        ? record.output_tokens
        : typeof record.outputTokens === 'number'
            ? record.outputTokens
            : 0
    const totalTokens = typeof record.total_tokens === 'number'
        ? record.total_tokens
        : typeof record.totalTokens === 'number'
            ? record.totalTokens
            : inputTokens + outputTokens
    return {
        input_tokens: inputTokens,
        cached_input_tokens: cachedInputTokens,
        output_tokens: outputTokens,
        total_tokens: totalTokens,
    }
}

function parseTokenUsageBreakdown(value: unknown): TokenUsageBreakdownResponse | null | undefined {
    if (value === null) {
        return null
    }
    const aggregate = parseTokenUsageBucket(value)
    const record = asUnknownRecord(value)
    if (!aggregate || !record) {
        return undefined
    }
    const byModelRecord = asUnknownRecord(record.by_model)
    const byModel: Record<string, TokenUsageBucketResponse> = {}
    if (byModelRecord) {
        Object.entries(byModelRecord).forEach(([modelId, usageValue]) => {
            const parsedUsage = parseTokenUsageBucket(usageValue)
            if (parsedUsage) {
                byModel[modelId] = parsedUsage
            }
        })
    }
    return {
        ...aggregate,
        by_model: byModel,
        ...(record.coverage === 'partial' ? {
            coverage: 'partial' as const,
            requests_without_usage: typeof record.requests_without_usage === 'number' ? record.requests_without_usage : 0,
        } : {}),
    }
}

function parseEstimatedModelCost(value: unknown): EstimatedModelCostResponse | null | undefined {
    if (value === null) {
        return null
    }
    const record = asUnknownRecord(value)
    if (!record) {
        return undefined
    }
    const rawStatus = typeof record.status === 'string' ? record.status : 'unpriced'
    const status: EstimatedModelCostResponse['status'] =
        rawStatus === 'estimated' || rawStatus === 'partial_unpriced' || rawStatus === 'unpriced'
            ? rawStatus
            : 'unpriced'
    const byModelRecord = asUnknownRecord(record.by_model)
    const byModel: Record<string, ModelEstimatedCostResponse> = {}
    if (byModelRecord) {
        Object.entries(byModelRecord).forEach(([modelId, modelValue]) => {
            const parsedModel = asUnknownRecord(modelValue)
            if (!parsedModel) {
                return
            }
            const modelStatus = parsedModel.status === 'estimated' ? 'estimated' : 'unpriced'
            const rawAmount = parsedModel.amount
            byModel[modelId] = {
                currency: typeof parsedModel.currency === 'string' ? parsedModel.currency : 'USD',
                amount: typeof rawAmount === 'number' ? rawAmount : rawAmount === null ? null : null,
                status: modelStatus,
            }
        })
    }
    return {
        currency: typeof record.currency === 'string' ? record.currency : 'USD',
        amount: typeof record.amount === 'number' ? record.amount : 0,
        status,
        unpriced_models: Array.isArray(record.unpriced_models)
            ? record.unpriced_models.filter((modelId): modelId is string => typeof modelId === 'string')
            : [],
        by_model: Object.keys(byModel).length > 0 ? byModel : undefined,
    }
}

function parseRunAgentSettings(value: unknown): Record<string, RunAgentSettingsResponse> | undefined {
    const record = asUnknownRecord(value)
    if (!record) {
        return undefined
    }
    const entries: Record<string, RunAgentSettingsResponse> = {}
    for (const [nodeId, raw] of Object.entries(record)) {
        const entry = asUnknownRecord(raw)
        if (!entry || typeof entry.provider !== 'string') {
            continue
        }
        const sessionConfigRecord = asUnknownRecord(entry.session_config)
        const sessionConfig = sessionConfigRecord
            ? Object.fromEntries(
                Object.entries(sessionConfigRecord)
                    .filter((pair): pair is [string, string] => typeof pair[1] === 'string'),
            )
            : undefined
        entries[nodeId] = {
            provider: entry.provider,
            llm_profile: asOptionalNullableString(entry.llm_profile),
            model: asOptionalNullableString(entry.model),
            reasoning_effort: asOptionalNullableString(entry.reasoning_effort),
            thinking: asOptionalNullableString(entry.thinking),
            thinking_budget_tokens: typeof entry.thinking_budget_tokens === 'number'
                ? entry.thinking_budget_tokens
                : entry.thinking_budget_tokens === null
                    ? null
                    : undefined,
            reasoning_mode: asOptionalNullableString(entry.reasoning_mode),
            reasoning_summary: asOptionalNullableString(entry.reasoning_summary),
            ...(sessionConfig && Object.keys(sessionConfig).length > 0 ? { session_config: sessionConfig } : {}),
        }
    }
    return Object.keys(entries).length > 0 ? entries : undefined
}

function parseRunRecord(
    payload: unknown,
    options: { currentNode?: string | null } = {},
): RunRecordResponse | null {
    const record = asUnknownRecord(payload)
    if (!record) {
        return null
    }
    if (typeof record.run_id !== 'string' || typeof record.status !== 'string') {
        return null
    }
    return {
        run_id: record.run_id,
        title: asOptionalNullableString(record.title),
        first_launch_input: asOptionalNullableString(record.first_launch_input),
        flow_name: typeof record.flow_name === 'string' ? record.flow_name : '',
        flow_title: asOptionalNullableString(record.flow_title),
        status: record.status,
        outcome: asOptionalNullableString(record.outcome) as RunRecordResponse['outcome'],
        outcome_reason_code: asOptionalNullableString(record.outcome_reason_code),
        outcome_reason_message: asOptionalNullableString(record.outcome_reason_message),
        working_directory: typeof record.working_directory === 'string' ? record.working_directory : '',
        project_path: asOptionalString(record.project_path),
        git_branch: asOptionalNullableString(record.git_branch),
        git_commit: asOptionalNullableString(record.git_commit),
        spec_id: asOptionalNullableString(record.spec_id),
        plan_id: asOptionalNullableString(record.plan_id),
        model: typeof record.model === 'string' ? record.model : '',
        provider: asOptionalNullableString(record.provider),
        llm_provider: asOptionalNullableString(record.llm_provider),
        llm_profile: asOptionalNullableString(record.llm_profile),
        reasoning_effort: asOptionalNullableString(record.reasoning_effort),
        started_at: typeof record.started_at === 'string' ? record.started_at : '',
        ended_at: asOptionalNullableString(record.ended_at),
        idle_ms: typeof record.idle_ms === 'number' ? record.idle_ms : undefined,
        last_error: asOptionalString(record.last_error),
        token_usage: typeof record.token_usage === 'number'
            ? record.token_usage
            : record.token_usage === null
                ? null
                : undefined,
        token_usage_breakdown: parseTokenUsageBreakdown(record.token_usage_breakdown),
        estimated_model_cost: parseEstimatedModelCost(record.estimated_model_cost),
        current_node: options.currentNode,
        continued_from_run_id: asOptionalNullableString(record.continued_from_run_id),
        continued_from_node: asOptionalNullableString(record.continued_from_node),
        continued_from_flow_mode: asOptionalNullableString(record.continued_from_flow_mode),
        continued_from_flow_name: asOptionalNullableString(record.continued_from_flow_name),
        parent_run_id: asOptionalNullableString(record.parent_run_id),
        parent_node_id: asOptionalNullableString(record.parent_node_id),
        root_run_id: asOptionalNullableString(record.root_run_id),
        child_invocation_index: typeof record.child_invocation_index === 'number'
            ? record.child_invocation_index
            : record.child_invocation_index === null
                ? null
                : undefined,
        execution_mode: asOptionalString(record.execution_mode),
        execution_profile_id: asOptionalString(record.execution_profile_id),
        execution_container_image: asOptionalNullableString(record.execution_container_image),
        execution_profile_capabilities: record.execution_profile_capabilities,
        execution_lock: asUnknownRecord(record.execution_lock)
            ? {
                scope: asOptionalString(asUnknownRecord(record.execution_lock)?.scope) || '',
                key: asOptionalString(asUnknownRecord(record.execution_lock)?.key) || '',
                conflict_policy: asOptionalString(asUnknownRecord(record.execution_lock)?.conflict_policy) || '',
                identity: asOptionalString(asUnknownRecord(record.execution_lock)?.identity) || '',
                state: asOptionalString(asUnknownRecord(record.execution_lock)?.state) || '',
                queue_position: typeof asUnknownRecord(record.execution_lock)?.queue_position === 'number'
                    ? asUnknownRecord(record.execution_lock)?.queue_position as number
                    : asUnknownRecord(record.execution_lock)?.queue_position === null
                        ? null
                        : undefined,
            }
            : null,
        cleanup_error: asOptionalString(record.cleanup_error),
        launch_context: asUnknownRecord(record.launch_context) ?? (record.launch_context === null ? null : undefined),
        agent_settings: parseRunAgentSettings(record.agent_settings),
    }
}

export function parseRunRecordPayload(payload: unknown): RunRecordResponse | null {
    return parseRunRecord(payload)
}

export function parseRunsListResponse(payload: unknown, endpoint = '/attractor/runs'): RunsListResponse {
    const record = expectObjectRecord(payload, endpoint)
    if (!Array.isArray(record.runs)) {
        throw new ApiSchemaError(endpoint, 'Expected "runs" to be an array.')
    }
    return {
        runs: record.runs
            .map((run) => parseRunRecordPayload(run))
            .filter((run): run is RunRecordResponse => run !== null),
    }
}

export function parseRuntimeStatusResponse(payload: unknown, endpoint = '/attractor/status'): RuntimeStatusResponse {
    const record = expectObjectRecord(payload, endpoint)
    return {
        status: expectString(record.status, endpoint, 'status'),
        outcome: asOptionalNullableString(record.outcome) as RuntimeStatusResponse['outcome'],
        outcome_reason_code: asOptionalNullableString(record.outcome_reason_code),
        outcome_reason_message: asOptionalNullableString(record.outcome_reason_message),
        last_error: asOptionalNullableString(record.last_error),
        last_working_directory: asOptionalNullableString(record.last_working_directory),
        last_model: asOptionalNullableString(record.last_model),
        last_completed_nodes: asOptionalStringArray(record.last_completed_nodes) ?? null,
        last_flow_name: asOptionalNullableString(record.last_flow_name),
    }
}

export async function fetchFlowListValidated(projectPath: string | null): Promise<string[]> {
    return fetchJsonWithValidation(
        attractorUrl(`/api/flows${projectQuery(projectPath)}`),
        undefined,
        '/attractor/api/flows',
        parseFlowListResponse,
    )
}

export async function fetchFlowPayloadValidated(
    flowName: string,
    projectPath: string | null,
    init?: RequestInit,
): Promise<FlowPayloadResponse> {
    const url = attractorUrl(`/api/flows/${encodeFlowPath(flowName)}${projectQuery(projectPath)}`)
    return fetchJsonWithValidation(url, init, '/attractor/api/flows/{name}', parseFlowPayloadResponse)
}

export async function saveFlowValidated(
    name: string,
    content: FlowSaveContent,
    projectPath: string | null,
    environmentId: string | null = getActiveEnvironmentId(),
): Promise<SaveFlowApiResponse> {
    const response = await fetchSpark(attractorUrl('/api/flows', environmentId), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
            name,
            project_path: projectPath,
            ...content,
        }),
    })
    let payload: unknown = null
    try {
        payload = await response.json()
    } catch {
        payload = null
    }
    return {
        ok: response.ok,
        statusCode: response.status,
        payload,
    }
}

export async function deleteFlowValidated(flowName: string, projectPath: string | null): Promise<void> {
    const url = attractorUrl(`/api/flows/${encodeFlowPath(flowName)}${projectQuery(projectPath)}`)
    await fetchJsonWithValidation(url, { method: 'DELETE' }, '/attractor/api/flows/{name}', () => undefined)
}

/** Previews `flow`, or with `null` the saved flow named by `options.flowName`. */
export async function fetchPreviewValidated(
    flow: FlowDefinitionPayload | null,
    init?: RequestInit,
    options?: PreviewRequestOptions,
): Promise<PreviewResponsePayload> {
    const headers = init?.headers
        ? {
            ...Object.fromEntries(new Headers(init.headers).entries()),
            'Content-Type': 'application/json',
        }
        : { 'Content-Type': 'application/json' }
    const payload: Record<string, unknown> = flow ? { flow } : {}
    if (typeof options?.flowName === 'string' && options.flowName.trim()) {
        payload.flow_name = options.flowName
    }
    if (options?.projectPath) {
        payload.project_path = options.projectPath
    }
    if (options?.expandChildren) {
        payload.expand_children = true
    }
    return fetchJsonWithValidation(
        attractorUrl('/preview', options?.environmentId),
        {
            ...init,
            method: 'POST',
            headers,
            body: JSON.stringify(payload),
        },
        '/attractor/preview',
        parsePreviewResponse,
    )
}

export async function fetchPipelineStartValidated(
    payload: PipelineStartPayload,
    environmentId: string | null = getActiveEnvironmentId(),
): Promise<PipelineStartResponse> {
    return fetchJsonWithValidation(
        attractorUrl('/pipelines', environmentId),
        {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        },
        '/attractor/pipelines',
        parsePipelineStartResponse,
    )
}

export async function fetchPipelineContinueValidated(
    pipelineId: string,
    payload: PipelineContinuePayload,
    environmentId: string | null = getActiveEnvironmentId(),
): Promise<PipelineStartResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/continue`, environmentId)
    return fetchJsonWithValidation(
        url,
        {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        },
        '/attractor/pipelines/{id}/continue',
        parsePipelineStartResponse,
    )
}

export async function fetchPipelineRetryValidated(pipelineId: string): Promise<PipelineStartResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/retry`)
    return fetchJsonWithValidation(
        url,
        { method: 'POST' },
        '/attractor/pipelines/{id}/retry',
        parsePipelineStartResponse,
    )
}

export async function fetchPipelineStatusValidated(pipelineId: string, init?: RequestInit): Promise<PipelineStatusResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}`)
    return fetchJsonWithValidation(url, init, '/attractor/pipelines/{id}', parsePipelineStatusResponse)
}

export async function fetchPipelineCancelValidated(pipelineId: string): Promise<PipelineCancelResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/cancel`)
    return fetchJsonWithValidation(
        url,
        { method: 'POST' },
        '/attractor/pipelines/{id}/cancel',
        parsePipelineCancelResponse,
    )
}

export async function fetchPipelineSteerValidated(
    pipelineId: string,
    body: { message: string; target_run_id?: string; target_node_id?: string },
): Promise<PipelineSteerResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/steer`)
    return fetchJsonWithValidation(
        url,
        { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) },
        '/attractor/pipelines/{id}/steer',
        parsePipelineSteerResponse,
    )
}

export async function fetchPipelineCheckpointValidated(pipelineId: string): Promise<PipelineCheckpointResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/checkpoint`)
    return fetchJsonWithValidation(url, undefined, '/attractor/pipelines/{id}/checkpoint', parsePipelineCheckpointResponse)
}

export async function fetchPipelineContextValidated(pipelineId: string): Promise<PipelineContextResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/context`)
    return fetchJsonWithValidation(url, undefined, '/attractor/pipelines/{id}/context', parsePipelineContextResponse)
}

export async function fetchPipelineResultValidated(pipelineId: string): Promise<PipelineResultResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/result`)
    return fetchJsonWithValidation(url, undefined, '/attractor/pipelines/{id}/result', parsePipelineResultResponse)
}

export async function fetchPipelineQuestionsValidated(pipelineId: string): Promise<PipelineQuestionsResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/questions`)
    return fetchJsonWithValidation(url, undefined, '/attractor/pipelines/{id}/questions', parsePipelineQuestionsResponse)
}

export async function fetchPipelineJournalValidated(
    pipelineId: string,
    options?: {
        limit?: number
        beforeSequence?: number | null
    },
): Promise<RunJournalPageResponse> {
    return fetchJsonWithValidation(
        pipelineJournalUrl(pipelineId, options),
        undefined,
        '/attractor/pipelines/{id}/journal',
        parseRunJournalPageResponse,
    )
}

export async function fetchPipelineAnswerValidated(
    pipelineId: string,
    questionId: string,
    selectedValue: string,
    note?: string,
    form?: FormReply,
    environmentId: string | null = getActiveEnvironmentId(),
): Promise<PipelineAnswerResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/questions/${encodeURIComponent(questionId)}/answer`, environmentId)
    const trimmedNote = note?.trim() ?? ''
    return fetchJsonWithValidation(
        url,
        {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                question_id: questionId,
                selected_value: selectedValue,
                ...(trimmedNote ? { note: trimmedNote } : {}),
                ...(form ? { form } : {}),
            }),
        },
        '/attractor/pipelines/{id}/questions/{qid}/answer',
        parsePipelineAnswerResponse,
    ).then(notifyAttentionChanged(environmentId))
}

export async function fetchPipelineGraphValidated(pipelineId: string): Promise<PipelineGraphResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/graph`)
    return fetchTextWithValidation(url, undefined, '/attractor/pipelines/{id}/graph', parsePipelineGraphResponse)
}

export async function fetchPipelineGraphPreviewValidated(
    pipelineId: string,
    init?: RequestInit,
    options?: PreviewRequestOptions,
): Promise<PipelineGraphPreviewResponse> {
    const params = new URLSearchParams()
    if (options?.expandChildren) {
        params.set('expand_children', 'true')
    }
    const query = params.toString()
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/graph-preview${query ? `?${query}` : ''}`)
    return fetchJsonWithValidation(
        url,
        init,
        '/attractor/pipelines/{id}/graph-preview',
        parsePipelineGraphPreviewResponse,
    )
}

export async function fetchRunsListValidated(projectPath?: string | null, signal?: AbortSignal): Promise<RunsListResponse> {
    const url = projectPath
        ? `${attractorUrl('/runs')}?project_path=${encodeURIComponent(projectPath)}`
        : attractorUrl('/runs')
    return fetchJsonWithValidation(url, { signal }, '/attractor/runs', parseRunsListResponse)
}

export async function fetchRuntimeStatusValidated(): Promise<RuntimeStatusResponse> {
    return fetchJsonWithValidation(attractorUrl('/status'), undefined, '/attractor/status', parseRuntimeStatusResponse)
}

export interface ArtifactListEntry {
    path: string
    size_bytes: number
    media_type: string
    viewable: boolean
    context_capture_kind?: 'assembled_messages' | 'codex_turn_input'
}

export interface ArtifactListResponse {
    pipeline_id: string
    artifacts: ArtifactListEntry[]
}

function parseArtifactListResponse(
    payload: unknown,
    endpoint = '/attractor/pipelines/{id}/artifacts',
): ArtifactListResponse {
    const record = expectObjectRecord(payload, endpoint)
    return {
        pipeline_id: expectString(record.pipeline_id, endpoint, 'pipeline_id'),
        artifacts: Array.isArray(record.artifacts)
            ? record.artifacts
                .map((entry) => expectObjectRecord(entry, endpoint))
                .map((entry) => ({
                    path: expectString(entry.path, endpoint, 'path'),
                    size_bytes: typeof entry.size_bytes === 'number' ? entry.size_bytes : 0,
                    media_type: expectString(entry.media_type, endpoint, 'media_type'),
                    viewable: entry.viewable === true,
                    context_capture_kind: entry.context_capture_kind === 'assembled_messages' || entry.context_capture_kind === 'codex_turn_input'
                        ? entry.context_capture_kind
                        : undefined,
                }))
            : [],
    }
}

export async function fetchPipelineArtifactsValidated(pipelineId: string): Promise<ArtifactListResponse> {
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/artifacts`)
    return fetchJsonWithValidation(url, undefined, '/attractor/pipelines/{id}/artifacts', parseArtifactListResponse)
}

function encodeArtifactPathSegments(artifactPath: string): string {
    return artifactPath
        .replace(/\\/g, '/')
        .split('/')
        .map((segment) => encodeURIComponent(segment))
        .join('/')
}

export async function fetchPipelineArtifactPreviewValidated(pipelineId: string, artifactPath: string): Promise<string> {
    const encodedPath = encodeArtifactPathSegments(artifactPath)
    const url = attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/artifacts/${encodedPath}`)
    // A file may be empty; the viewer says so.
    return fetchTextWithValidation(url, undefined, '/pipelines/{id}/artifacts/{artifact_path}', (payload, endpoint) => {
        if (typeof payload !== 'string') throw new ApiSchemaError(endpoint, 'Expected a text response body.')
        return payload
    })
}

export function pipelineArtifactHref(pipelineId: string, artifactPath: string, download = false): string {
    const encodedPath = encodeArtifactPathSegments(artifactPath)
    const query = download ? '?download=1' : ''
    return attractorUrl(`/pipelines/${encodeURIComponent(pipelineId)}/artifacts/${encodedPath}${query}`)
}

export interface RunTranscriptSegment extends ConversationSegmentResponse {
    node_id: string | null
    stage_index: number
    attempt: number
    latest_sequence: number
    source_scope: 'root' | 'child'
    source_flow_name: string | null
    source_parent_node_id: string | null
    source_run_id: string | null
}

export interface RunExecutionPrompt {
    run_id: string
    node_id: string
    stage_index: number
    attempt: number
    content: string
}

interface RunSegmentsResponse {
    run_id: string
    segments: RunTranscriptSegment[]
    newest_sequence: number
    executions?: NodeExecutionResponse[]
    child_runs?: ChildRunActivityResponse[]
    /** Each execution's prompt, the user turn that opens its transcript. */
    prompts?: RunExecutionPrompt[]
}

export function parseRunTranscriptSegment(value: unknown): RunTranscriptSegment | null {
    const base = parseConversationSegmentResponse(value)
    const record = asUnknownRecord(value)
    if (!base || !record) {
        return null
    }
    return {
        ...base,
        node_id: asOptionalNullableString(record.node_id) ?? null,
        stage_index: typeof record.stage_index === 'number' ? record.stage_index : 0,
        attempt: typeof record.attempt === 'number' ? record.attempt : 0,
        latest_sequence: typeof record.latest_sequence === 'number' ? record.latest_sequence : 0,
        source_scope: record.source_scope === 'child' ? 'child' : 'root',
        source_flow_name: asOptionalNullableString(record.source_flow_name) ?? null,
        source_parent_node_id: asOptionalNullableString(record.source_parent_node_id) ?? null,
        source_run_id: asOptionalNullableString(record.source_run_id) ?? null,
    }
}

async function fetchExecutionActivity(execution: NodeExecutionResponse, sourceScope: 'root' | 'child'): Promise<{ segments: RunTranscriptSegment[]; prompt: RunExecutionPrompt | null }> {
    const endpoint = `/attractor/pipelines/{id}/executions/{node}/{identity}/transcript`
    const url = attractorUrl(`/pipelines/${encodeURIComponent(execution.run_id)}/executions/${encodeURIComponent(execution.node_id)}/${execution.stage_index}-${execution.attempt}/transcript`)
    const response = await fetchJsonWithValidation(url, undefined, endpoint, (payload) => {
        const record = expectObjectRecord(payload, endpoint)
        return Array.isArray(record.records) ? record.records : []
    })
    let prompt: RunExecutionPrompt | null = null
    const segments = response.flatMap((value): RunTranscriptSegment[] => {
        const record = asUnknownRecord(value)
        const turn = asUnknownRecord(record?.turn)
        if (record?.type === 'turn_upsert' && turn?.id === 'prompt' && typeof turn.content === 'string') {
            prompt = {
                run_id: execution.run_id,
                node_id: execution.node_id,
                stage_index: execution.stage_index,
                attempt: execution.attempt,
                content: turn.content,
            }
            return []
        }
        if (record?.type !== 'segment_upsert') return []
        const segment = parseConversationSegmentResponse(record.segment)
        if (!segment) return []
        return [{
            ...segment,
            node_id: execution.node_id,
            stage_index: execution.stage_index,
            attempt: execution.attempt,
            latest_sequence: typeof record.source_event_sequence === 'number' ? record.source_event_sequence : 0,
            source_scope: sourceScope,
            source_flow_name: null,
            source_parent_node_id: null,
            source_run_id: execution.run_id,
        }]
    })
    return { segments, prompt }
}

const executionKey = (item: { run_id?: string; source_run_id?: string | null; node_id: string | null; stage_index: number; attempt: number }) => (
    JSON.stringify([item.source_run_id ?? item.run_id, item.node_id, item.stage_index, item.attempt])
)

/**
 * Loads each execution's transcript and prompt. With `previous`, only executions
 * that are new or whose status changed are fetched again; the rest keep their
 * loaded segments (including live upserts) and prompt.
 */
export async function fetchRunActivityValidated(runId: string, previous?: RunSegmentsResponse): Promise<RunSegmentsResponse> {
    const detail = await fetchPipelineStatusValidated(runId)
    const executions = detail.executions ?? []
    const childRuns = detail.child_runs ?? []
    const resources = [
        ...executions.map((execution) => ({ execution, scope: 'root' as const })),
        ...childRuns.flatMap((child) => child.executions.map((execution) => ({ execution, scope: 'child' as const }))),
    ]
    const previousStatus = new Map(
        [...(previous?.executions ?? []), ...(previous?.child_runs ?? []).flatMap((child) => child.executions)]
            .map((execution) => [executionKey(execution), JSON.stringify(execution.status)]),
    )
    const unchanged = (execution: NodeExecutionResponse) => (
        previousStatus.get(executionKey(execution)) === JSON.stringify(execution.status)
    )
    const activity = await Promise.all(resources.map(({ execution, scope }) => {
        if (previous && unchanged(execution)) {
            const key = executionKey(execution)
            return {
                segments: previous.segments.filter((segment) => executionKey(segment) === key),
                prompt: previous.prompts?.find((prompt) => executionKey(prompt) === key) ?? null,
            }
        }
        return fetchExecutionActivity(execution, scope)
    }))
    return {
        run_id: runId,
        segments: activity.flatMap((entry) => entry.segments),
        newest_sequence: 0,
        executions,
        child_runs: childRuns,
        prompts: activity.flatMap((entry) => (entry.prompt ? [entry.prompt] : [])),
    }
}
