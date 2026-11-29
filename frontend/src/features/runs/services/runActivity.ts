import {
    fetchExecutionTranscriptValidated,
    fetchPipelineStatusValidated,
    type ChildRunActivityResponse,
    type NodeExecutionResponse,
    type RunExecutionPrompt,
    type RunTranscriptSegment,
} from '@/lib/api/attractorApi'

interface RunSegmentsResponse {
    run_id: string
    segments: RunTranscriptSegment[]
    newest_sequence: number
    executions?: NodeExecutionResponse[]
    child_runs?: ChildRunActivityResponse[]
    /** Each execution's prompt, the user turn that opens its transcript. */
    prompts?: RunExecutionPrompt[]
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
        return fetchExecutionTranscriptValidated(execution, scope)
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
