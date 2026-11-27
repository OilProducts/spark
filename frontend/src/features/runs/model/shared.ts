import type { FormQuestion } from '@/lib/forms'
export interface TokenUsageBucket {
    input_tokens: number
    cached_input_tokens: number
    output_tokens: number
    total_tokens: number
}

export interface TokenUsageBreakdown extends TokenUsageBucket {
    by_model: Record<string, TokenUsageBucket>
    /** Set when some requests reported no usage, so the totals leave them out. */
    coverage?: 'partial'
    requests_without_usage?: number
}

export interface ModelEstimatedCost {
    currency: string
    amount: number | null
    status: 'estimated' | 'unpriced'
}

export interface EstimatedModelCost {
    currency: string
    amount: number
    status: 'estimated' | 'partial_unpriced' | 'unpriced'
    unpriced_models: string[]
    by_model?: Record<string, ModelEstimatedCost>
}

export interface RunAgentSettings {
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

/** One muted line for an agent node's stored launch settings: harness · model · effort. */
export function formatRunAgentSettingsLine(settings?: RunAgentSettings | null): string | null {
    if (!settings) {
        return null
    }
    const harness = settings.llm_profile?.trim()
        ? settings.llm_profile
        : settings.provider?.trim()
            ? settings.provider
            : null
    const model = settings.model?.trim() ? settings.model : null
    const effort = settings.reasoning_effort?.trim() ? settings.reasoning_effort : null
    const parts = [harness, model, effort].filter((part): part is string => Boolean(part))
    return parts.length > 0 ? parts.join(' · ') : null
}

export interface RunRecord {
    run_id: string
    /** Utility-generated title of a root run, when a utility model is set. */
    title?: string | null
    /** The runs list's stand-in for launch_context: its first input, cut to a line. */
    first_launch_input?: string | null
    flow_name: string
    /** The launched flow's own title, when it has one. */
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
    reasoning_effort?: string | null
    started_at: string
    ended_at?: string | null
    /** Milliseconds it sat stopped before its retries, which its duration leaves out. */
    idle_ms?: number | null
    last_error?: string
    token_usage?: number | null
    token_usage_breakdown?: TokenUsageBreakdown | null
    estimated_model_cost?: EstimatedModelCost | null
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
    agent_settings?: Record<string, RunAgentSettings>
}

export interface CheckpointResponse {
    pipeline_id: string
    checkpoint: Record<string, unknown>
}

export interface ContextResponse {
    pipeline_id: string
    context: Record<string, unknown>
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

export interface CheckpointErrorState {
    message: string
    help: string
}

export interface ContextErrorState {
    message: string
    help: string
}

export interface ArtifactErrorState {
    message: string
    help: string
}

export interface FormattedContextValue {
    renderedValue: string
    valueType: string
    renderKind: 'scalar' | 'structured'
}

export interface ContextExportEntry {
    key: string
    value: unknown
}

export interface RunContextRow extends FormattedContextValue {
    key: string
    rawValue: unknown
}

export type TimelineEventCategory =
    | 'lifecycle'
    | 'stage'
    | 'parallel'
    | 'interview'
    | 'checkpoint'
    | 'log'
    | 'runtime'
    | 'state'
    | 'metadata'
    | 'other'
export type TimelineSeverity = 'info' | 'warning' | 'error'
export type TimelineCorrelationKind = 'retry' | 'interview'
export type TimelineSourceScope = 'root' | 'child'

export interface TimelineEventEntry {
    id: string
    sequence: number
    type: string
    category: TimelineEventCategory
    severity: TimelineSeverity
    nodeId: string | null
    stageIndex: number | null
    summary: string
    receivedAt: string
    sourceScope: TimelineSourceScope
    sourceParentNodeId: string | null
    sourceFlowName: string | null
    questionId?: string | null
    payload: Record<string, unknown>
}

export interface TimelineCorrelationDescriptor {
    key: string
    kind: TimelineCorrelationKind
    label: string
}

export interface GroupedTimelineEntry {
    id: string
    correlation: TimelineCorrelationDescriptor | null
    events: TimelineEventEntry[]
}

export interface PendingQuestionOption {
    label: string
    value: string
    key: string | null
    description: string | null
}

export interface PendingInterviewGate {
    runId?: string
    origin?: string

    eventId: string
    sequence: number
    receivedAt: string
    nodeId: string | null
    stageIndex: number | null
    sourceScope: TimelineSourceScope
    sourceParentNodeId: string | null
    sourceFlowName: string | null
    prompt: string
    details: string | null
    questionId: string | null
    questionType: 'MULTIPLE_CHOICE' | 'YES_NO' | 'CONFIRMATION' | 'FREEFORM' | null
    options: PendingQuestionOption[]
    /** A harness's typed form, answered as one reply instead of an option. */
    form?: FormQuestion | null
}

export interface PendingQuestionSnapshot {
    runId?: string
    origin?: string

    questionId: string
    nodeId: string | null
    prompt: string
    questionType: 'MULTIPLE_CHOICE' | 'YES_NO' | 'CONFIRMATION' | 'FREEFORM' | null
    options: PendingQuestionOption[]
    form?: FormQuestion | null
    /** When the question was asked; empty when the API didn't say. */
    askedAt: string
}

export interface PendingInterviewGateGroup {
    key: string
    heading: string
    gates: PendingInterviewGate[]
}

// Human vocabulary for journal event types; raw runtime names stay available
// in the payload for anyone who needs them.
export const TIMELINE_TYPE_LABELS: Record<string, string> = {
    PipelineStarted: 'Run started',
    PipelineCompleted: 'Run completed',
    PipelineFailed: 'Run failed',
    PipelinePaused: 'Run paused',
    PipelineRetryStarted: 'Retry started',
    PipelineRetryCompleted: 'Retry completed',
    CancelRequested: 'Cancel requested',
    StageStarted: 'Stage started',
    StageCompleted: 'Stage completed',
    StageFailed: 'Stage failed',
    StageTransition: 'Transition',
    StageRetrying: 'Stage retrying',
    CheckpointSaved: 'Checkpoint',
    ChildRunStarted: 'Child run started',
    ChildRunCompleted: 'Child run completed',
    ParallelStarted: 'Fan-out started',
    ParallelCompleted: 'Fan-out completed',
    ParallelBranchStarted: 'Branch started',
    ParallelBranchCompleted: 'Branch completed',
    ParallelBranchNodeStarted: 'Branch node started',
    ParallelBranchNodeCompleted: 'Branch node completed',
    InterviewStarted: 'Gate opened',
    InterviewCompleted: 'Input received',
    human_gate: 'Waiting for input',
    HumanInterventionRequested: 'Steer requested',
    ChildInterventionRequested: 'Child steer requested',
    LLMContent: 'Assistant output',
    CodergenAdapter: 'Agent event',
    runtime: 'Status',
    lifecycle: 'Lifecycle',
    run_meta: 'Run metadata',
    state: 'Node state',
    log: 'Log',
}

export const humanizeTimelineType = (type: string): string => {
    const label = TIMELINE_TYPE_LABELS[type]
    if (label) {
        return label
    }
    // CamelCase / snake_case fallback: "SomeNewEvent" -> "Some new event".
    const spaced = type
        .replace(/_/g, ' ')
        .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
        .toLowerCase()
        .trim()
    return spaced ? spaced.charAt(0).toUpperCase() + spaced.slice(1) : type
}

export type StatusTone = 'info' | 'warning' | 'success' | 'destructive' | 'muted'

// Border color is inert unless the call site adds a `border` width class.
export const TONE_STYLES: Record<StatusTone, string> = {
    info: 'border-border text-info',
    warning: 'border-border text-warning',
    success: 'border-border text-success',
    destructive: 'border-border text-destructive',
    muted: 'border-border text-muted-foreground',
}

export const RUN_JOURNAL_WINDOW_SIZE = 80

// The one place that decides which run/node status reads as which tone; unknown statuses are muted.
const STATUS_TONES: Record<string, StatusTone> = {
    running: 'info',
    waiting: 'warning',
    paused: 'warning',
    pause_requested: 'warning',
    abort_requested: 'warning',
    cancel_requested: 'warning',
    interrupted: 'warning',
    completed: 'success',
    success: 'success',
    failed: 'destructive',
    fail: 'destructive',
    validation_error: 'destructive',
    unreadable: 'destructive',
}

export const runStatusTone = (status: string): StatusTone => STATUS_TONES[status] ?? 'muted'

export const statusToneClassName = (status: string) => TONE_STYLES[runStatusTone(status)]

export const STATUS_LABELS: Record<string, string> = {
    queued: 'Queued',
    running: 'Running',
    waiting: 'Needs input',
    completed: 'Completed',
    failed: 'Failed',
    pause_requested: 'Pausing',
    abort_requested: 'Canceling',
    cancel_requested: 'Canceling',
    aborted: 'Canceled',
    canceled: 'Canceled',
    unreadable: 'Unreadable',
}

// A completed run that reached a failure exit is not a success: it reads as
// the exit's declared result name, and lists count it as failed.
export const isCompletedFailure = (run: Pick<RunRecord, 'status' | 'outcome'>) => run.status === 'completed' && run.outcome === 'failure'

const humanizeResultName = (name: string) => name.replace(/[_-]+/g, ' ').replace(/^\w/, (letter) => letter.toUpperCase())

export const formatRunStatusLabel = (run: Pick<RunRecord, 'status' | 'outcome' | 'outcome_reason_code'>) =>
    isCompletedFailure(run)
        ? humanizeResultName(run.outcome_reason_code?.trim() || 'failed outcome')
        : STATUS_LABELS[run.status] || run.status

export const runRecordTone = (run: Pick<RunRecord, 'status' | 'outcome'>): StatusTone => (
    isCompletedFailure(run) ? 'destructive' : runStatusTone(run.status)
)

export const canCancelRun = (status: string) => status === 'running' || status === 'waiting'

/** A run that can no longer change: it takes no answer, steer or cancel. */
export const runHasEnded = (status: string) => ['completed', 'failed', 'canceled', 'aborted', 'validation_error'].includes(status)

export const canContinueRun = (status: string) => !['queued', 'running', 'waiting', 'cancel_requested', 'abort_requested', 'pause_requested', 'unreadable'].includes(status)
export const canRetryRun = (status: string) => status === 'failed'

export const cancelRunActionLabel = (status: string) => {
    if (status === 'cancel_requested' || status === 'abort_requested') {
        return 'Canceling…'
    }
    if (status === 'canceled' || status === 'aborted') {
        return 'Canceled'
    }
    return 'Cancel'
}

export const cancelRunDisabledReason = (status: string) => {
    if (status === 'cancel_requested' || status === 'abort_requested') {
        return 'Cancel already requested for this run.'
    }
    if (status === 'canceled' || status === 'aborted') {
        return 'This run is already canceled.'
    }
    return 'Cancel is only available while the run is active.'
}

export const formatOutcomeLabel = (value?: string | null) => {
    if (!value) return '—'
    if (value === 'success') return 'Success'
    if (value === 'failure') return 'Failure'
    return value
}

export const formatTimestamp = (value?: string | null) => {
    if (!value) return '—'
    const date = new Date(value)
    if (Number.isNaN(date.getTime())) return '—'
    return date.toLocaleString()
}

/** How long a run ran: from its start to its end, or to now while it runs, less `idleMs` it sat stopped before a retry. */
export const formatDuration = (start?: string, end?: string | null, status?: string, now?: number, idleMs?: number | null) => {
    if (!start) return '—'
    const startMs = Date.parse(start)
    if (!Number.isFinite(startMs)) return '—'
    let endMs: number | null = null
    if (end) {
        const parsed = Date.parse(end)
        if (Number.isFinite(parsed)) endMs = parsed
    } else if (status === 'running' || status === 'waiting' || status === 'pause_requested' || status === 'abort_requested' || status === 'cancel_requested') {
        endMs = now ?? Date.now()
    }
    if (endMs === null) return '—'
    // The same "1m 37s" a step's duration reads, so a run and its last step agree.
    return formatElapsed(endMs - startMs - (idleMs ?? 0))
}

/** "<1s", "45s", "1m 07s", "2h 05m": whole units elapsed, so a ticking clock never runs ahead. */
export const formatElapsed = (durationMs: number): string => {
    const seconds = Math.floor(Math.max(0, durationMs) / 1000)
    if (seconds < 1) return '<1s'
    if (seconds < 60) return `${seconds}s`
    const minutes = Math.floor(seconds / 60)
    if (minutes < 60) return `${minutes}m ${String(seconds % 60).padStart(2, '0')}s`
    return `${Math.floor(minutes / 60)}h ${String(minutes % 60).padStart(2, '0')}m`
}

export const pendingGateSemanticHint = (
    questionType: 'MULTIPLE_CHOICE' | 'YES_NO' | 'CONFIRMATION' | 'FREEFORM' | null,
    optionValue: string,
): string | null => {
    if (questionType !== 'YES_NO' && questionType !== 'CONFIRMATION') {
        return null
    }
    if (optionValue === 'YES' || optionValue === 'NO') {
        return `Sends ${optionValue}`
    }
    return null
}
