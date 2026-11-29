import { useState, type ReactNode } from "react"
import { ChevronRight } from "lucide-react"
import { Button } from "@/components/ui/button"
import { RunCard } from "@/components/app/transcript/SegmentRows"
import type { StatusTone } from "@/components/app/status"
import { Well } from "@/components/app/well"
import { flowTitle, runFlowTitle } from "@/features/runs/model/runOverviewModel"
import { formatDuration, formatRunStatusLabel, runHasEnded, runRecordTone } from "@/features/runs/model/shared"
import type { PipelineResultResponse } from "@/lib/api/attractorApi"
import { useStore } from "@/store"
import { loadPipelineResult } from "../services/conversationArtifacts"
import { describeRunRecovery, getRunRecoveryStatusPresentation } from "../model/presentation"
import type {
    ProjectFlowLaunch,
    ProjectFlowRunRequest,
    ProjectRunRecovery,
} from "../model/types"
import { ProjectConversationMarkdown } from "./ProjectConversationMarkdown"

type ProjectFlowRunRequestEntryProps = {
    flowRunRequest: ProjectFlowRunRequest | null
    isLatestFlowRunRequest: boolean
    pendingFlowRunRequestId: string | null
    onReviewFlowRunRequest: (request: ProjectFlowRunRequest, disposition: "approved" | "rejected") => void | Promise<void>
    onOpenFlowRun: (request: { run_id?: string | null; flow_name: string }) => void
    formatConversationTimestamp: (value: string) => string
    getFlowRunRequestStatusPresentation: (status: ProjectFlowRunRequest["status"]) => { label: string; tone: StatusTone }
}

function ProjectFlowResultPreview({ runId }: { runId: string }) {
    const [result, setResult] = useState<PipelineResultResponse | null>(null)
    const [isLoading, setIsLoading] = useState(false)
    const [error, setError] = useState<string | null>(null)

    const viewResult = async () => {
        setIsLoading(true)
        setError(null)
        try {
            setResult(await loadPipelineResult(runId))
        } catch (err) {
            console.error(err)
            setResult(null)
            setError("Unable to load result.")
        } finally {
            setIsLoading(false)
        }
    }

    return (
        <div className="space-y-2">
            <Button
                type="button"
                data-testid="project-flow-launch-view-result-button"
                onClick={() => {
                    void viewResult()
                }}
                variant="ghost"
                size="xs"
            >
                {isLoading ? "Loading result..." : "View result"}
            </Button>
            {error ? <p className="text-destructive">{error}</p> : null}
            {result?.state === "pending" ? (
                <p className="text-muted-foreground">Result pending.</p>
            ) : null}
            {result?.state === "unavailable" ? (
                <p className="text-muted-foreground">Result unavailable.</p>
            ) : null}
            {result?.state === "error" ? (
                <p className="text-destructive">{result.error || "Result resolution failed."}</p>
            ) : null}
            {result?.state === "ready" ? (
                <div data-testid="project-flow-launch-result-body" className="rounded-lg bg-muted px-3 py-2">
                    <ProjectConversationMarkdown content={result.body_markdown} keepLineBreaks />
                </div>
            ) : null}
        </div>
    )
}

type FlowArtifact = Pick<
    ProjectFlowLaunch,
    "id" | "flow_name" | "summary" | "updated_at" | "goal" | "launch_context" | "model" | "llm_provider" | "reasoning_effort" | "run_id" | "launch_error"
>


/**
 * A flow run request or launch as a bordered card: the shared RunCard header (kicker,
 * title linking to the run, live status) over the artifact's details and actions.
 */
function FlowArtifactCard({
    artifact,
    kicker,
    presentation,
    testId,
    openRunTestId,
    onOpenFlowRun,
    formatConversationTimestamp,
    inputsOpen = false,
    children,
}: {
    artifact: FlowArtifact
    kicker: string
    /** Show the launch inputs unfolded, as for a request still to review. */
    inputsOpen?: boolean
    presentation: { label: string; tone: StatusTone }
    testId?: string
    openRunTestId?: string
    onOpenFlowRun: (request: { run_id?: string | null; flow_name: string }) => void
    formatConversationTimestamp: (value: string) => string
    children?: ReactNode
}) {
    // The run's own record, when the runs list has it, gives the card its live status.
    const run = useStore((state) => artifact.run_id ? state.runsListSession.runs.find((entry) => entry.run_id === artifact.run_id) : undefined)
    const inputs = Object.entries(artifact.launch_context ?? {})
    return (
        <div data-testid={testId} className="w-full max-w-[72ch] rounded-xl border border-border">
            <RunCard
                className="rounded-none border-0 p-3"
                kicker={`${kicker} · ${run ? runFlowTitle(run) : flowTitle(artifact.flow_name)}`}
                title={artifact.run_id ? (
                    <button
                        type="button"
                        data-testid={openRunTestId}
                        onClick={() => onOpenFlowRun(artifact)}
                        className="max-w-full truncate text-left outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring"
                    >
                        {artifact.summary}
                    </button>
                ) : artifact.summary}
                tone={run ? runRecordTone(run) : presentation.tone}
                status={run ? formatRunStatusLabel(run) : presentation.label}
                duration={run ? formatDuration(run.started_at, run.ended_at, run.status, undefined, run.idle_ms) : undefined}
            />
            <div className="space-y-2 px-3 pb-3 text-xs text-muted-foreground">
                <p>
                    Flow: <span className="font-mono text-foreground">{artifact.flow_name}</span>
                    {" · "}Updated {formatConversationTimestamp(artifact.updated_at)}
                </p>
                {artifact.goal ? (
                    <p className="whitespace-pre-wrap rounded-lg bg-muted px-3 py-2 text-sm text-foreground">{artifact.goal}</p>
                ) : null}
                {inputs.length > 0 ? (
                    <details data-testid="flow-artifact-inputs" open={inputsOpen} className="group">
                        <summary className="flex cursor-pointer list-none items-center gap-1 [&::-webkit-details-marker]:hidden">
                            <ChevronRight aria-hidden="true" className="size-3.5 transition-transform group-open:rotate-90" />
                            Launch inputs ({inputs.length})
                        </summary>
                        <dl className="mt-1.5 space-y-2 rounded-lg bg-muted px-3 py-2">
                            {inputs.map(([key, value]) => (
                                <div key={key} data-testid="flow-artifact-input" data-key={key}>
                                    <dt className="font-mono text-muted-foreground" title={key}>{key.replace(/^context\./, "")}</dt>
                                    <dd className="whitespace-pre-wrap break-words text-sm text-foreground">
                                        {typeof value === "string" ? value : JSON.stringify(value, null, 2)}
                                    </dd>
                                </div>
                            ))}
                        </dl>
                    </details>
                ) : null}
                {artifact.model ? <p>Model override: <span className="font-mono text-foreground">{artifact.model}</span></p> : null}
                {artifact.llm_provider ? <p>Provider override: <span className="font-mono text-foreground">{artifact.llm_provider}</span></p> : null}
                {artifact.reasoning_effort ? <p>Reasoning effort: <span className="font-mono text-foreground">{artifact.reasoning_effort}</span></p> : null}
                {children}
                {artifact.launch_error ? <p className="text-destructive">Launch error: {artifact.launch_error}</p> : null}
                {artifact.run_id ? (
                    <div className="flex flex-wrap items-center gap-2">
                        <span>Run: <span className="font-mono text-foreground">{artifact.run_id}</span></span>
                        {/* A run still going has no result yet. */}
                        {run && !runHasEnded(run.status) ? null : <ProjectFlowResultPreview runId={artifact.run_id} />}
                    </div>
                ) : null}
            </div>
        </div>
    )
}

export function ProjectFlowRunRequestEntry({
    flowRunRequest,
    isLatestFlowRunRequest,
    pendingFlowRunRequestId,
    onReviewFlowRunRequest,
    onOpenFlowRun,
    formatConversationTimestamp,
    getFlowRunRequestStatusPresentation,
}: ProjectFlowRunRequestEntryProps) {
    if (!flowRunRequest) {
        return (
            <Well className="w-full px-4 py-3 text-xs text-muted-foreground">
                Flow run request artifact unavailable. Refresh the project chat to reload it.
            </Well>
        )
    }

    const canReview = flowRunRequest.status === "pending" || flowRunRequest.status === "launch_failed"

    return (
        <FlowArtifactCard
            artifact={flowRunRequest}
            kicker="Run request"
            inputsOpen={canReview}
            presentation={getFlowRunRequestStatusPresentation(flowRunRequest.status)}
            testId={isLatestFlowRunRequest ? "project-flow-run-request-surface" : undefined}
            openRunTestId={isLatestFlowRunRequest ? "project-flow-run-request-open-run-button" : undefined}
            onOpenFlowRun={onOpenFlowRun}
            formatConversationTimestamp={formatConversationTimestamp}
        >
            {flowRunRequest.review_message ? (
                <p>Review note: <span className="text-foreground">{flowRunRequest.review_message}</span></p>
            ) : null}
            {canReview ? (
                <div className="flex flex-wrap items-center gap-2 pt-1">
                    <Button
                        data-testid={isLatestFlowRunRequest ? "project-flow-run-request-approve-button" : undefined}
                        type="button"
                        onClick={() => {
                            void onReviewFlowRunRequest(flowRunRequest, "approved")
                        }}
                        disabled={pendingFlowRunRequestId === flowRunRequest.id}
                        variant="outline"
                        size="xs"
                    >
                        Approve run
                    </Button>
                    <Button
                        data-testid={isLatestFlowRunRequest ? "project-flow-run-request-reject-button" : undefined}
                        type="button"
                        onClick={() => {
                            void onReviewFlowRunRequest(flowRunRequest, "rejected")
                        }}
                        disabled={pendingFlowRunRequestId === flowRunRequest.id}
                        variant="ghost"
                        size="xs"
                    >
                        Reject run
                    </Button>
                </div>
            ) : null}
        </FlowArtifactCard>
    )
}

type ProjectFlowLaunchEntryProps = {
    flowLaunch: ProjectFlowLaunch | null
    isLatestFlowLaunch: boolean
    onOpenFlowRun: (request: { run_id?: string | null; flow_name: string }) => void
    formatConversationTimestamp: (value: string) => string
    getFlowLaunchStatusPresentation: (status: ProjectFlowLaunch["status"]) => { label: string; tone: StatusTone }
}

export function ProjectFlowLaunchEntry({
    flowLaunch,
    isLatestFlowLaunch,
    onOpenFlowRun,
    formatConversationTimestamp,
    getFlowLaunchStatusPresentation,
}: ProjectFlowLaunchEntryProps) {
    if (!flowLaunch) {
        return (
            <Well className="w-full px-4 py-3 text-xs text-muted-foreground">
                Flow launch artifact unavailable. Refresh the project chat to reload it.
            </Well>
        )
    }

    return (
        <FlowArtifactCard
            artifact={flowLaunch}
            kicker="Launched run"
            presentation={getFlowLaunchStatusPresentation(flowLaunch.status)}
            testId={isLatestFlowLaunch ? "project-flow-launch-surface" : undefined}
            openRunTestId={isLatestFlowLaunch ? "project-flow-launch-open-run-button" : undefined}
            onOpenFlowRun={onOpenFlowRun}
            formatConversationTimestamp={formatConversationTimestamp}
        />
    )
}

/**
 * A `spark run continue` or `retry` as a card like a launch's: its operation and source run,
 * linking to the run it started or resumed once there is one, with that run's live status.
 */
export function ProjectRunRecoveryEntry({
    runRecovery,
    onOpenFlowRun,
    formatConversationTimestamp,
}: {
    runRecovery: ProjectRunRecovery | null
    onOpenFlowRun: (request: { run_id?: string | null; flow_name: string }) => void
    formatConversationTimestamp: (value: string) => string
}) {
    const resultRunId = runRecovery?.result_run_id ?? null
    const run = useStore((state) => resultRunId ? state.runsListSession.runs.find((entry) => entry.run_id === resultRunId) : undefined)
    if (!runRecovery) {
        return (
            <Well className="w-full px-4 py-3 text-xs text-muted-foreground">
                Run recovery artifact unavailable. Refresh the project chat to reload it.
            </Well>
        )
    }
    const label = describeRunRecovery(runRecovery)
    const presentation = getRunRecoveryStatusPresentation(runRecovery.status)
    // A pending or failed recovery keeps its own status: the run it names may predate it, as a
    // retry names its source run from the start.
    const liveRun = runRecovery.status === "pending" || runRecovery.status === "failed" ? undefined : run
    return (
        <div data-testid="project-run-recovery-surface" className="w-full max-w-[72ch] rounded-xl border border-border">
            <RunCard
                className="rounded-none border-0 p-3"
                kicker={runRecovery.flow_name ? `Run recovery · ${flowTitle(runRecovery.flow_name)}` : "Run recovery"}
                title={resultRunId ? (
                    <button
                        type="button"
                        data-testid="project-run-recovery-open-run-button"
                        onClick={() => onOpenFlowRun({ run_id: resultRunId, flow_name: runRecovery.flow_name ?? "" })}
                        className="max-w-full truncate text-left outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring"
                    >
                        {label}
                    </button>
                ) : label}
                tone={liveRun ? runRecordTone(liveRun) : presentation.tone}
                status={liveRun ? formatRunStatusLabel(liveRun) : presentation.label}
                duration={liveRun ? formatDuration(liveRun.started_at, liveRun.ended_at, liveRun.status, undefined, liveRun.idle_ms) : undefined}
            />
            <div className="space-y-2 px-3 pb-3 text-xs text-muted-foreground">
                <p>
                    Source run: <span className="font-mono text-foreground">{runRecovery.source_run_id}</span>
                    {" · "}<span className="font-mono">{runRecovery.id}</span>
                    {" · "}Updated {formatConversationTimestamp(runRecovery.updated_at)}
                </p>
                {runRecovery.flow_name ? <p>Flow: <span className="font-mono text-foreground">{runRecovery.flow_name}</span></p> : null}
                {runRecovery.model ? <p>Model override: <span className="font-mono text-foreground">{runRecovery.model}</span></p> : null}
                {runRecovery.llm_provider ? <p>Provider override: <span className="font-mono text-foreground">{runRecovery.llm_provider}</span></p> : null}
                {runRecovery.reasoning_effort ? <p>Reasoning effort: <span className="font-mono text-foreground">{runRecovery.reasoning_effort}</span></p> : null}
                {runRecovery.recovery_error ? <p className="text-destructive">Recovery error: {runRecovery.recovery_error}</p> : null}
                {resultRunId ? (
                    <div className="flex flex-wrap items-center gap-2">
                        <span>Run: <span className="font-mono text-foreground">{resultRunId}</span></span>
                        {run && !runHasEnded(run.status) ? null : <ProjectFlowResultPreview runId={resultRunId} />}
                    </div>
                ) : null}
            </div>
        </div>
    )
}
