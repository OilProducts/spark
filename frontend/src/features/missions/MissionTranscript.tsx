import { RemoteWorkLink, RemoteWorkRow } from '@/components/app/transcript/RemoteWorkLink'
import { useState, type ReactNode } from 'react'
import { Check, CircleHelp, Flag, Pencil, Play, X, Zap } from 'lucide-react'
import { useStore } from '@/store'
import { placeHash } from '@/app/runsRouting'
import { getActiveEnvironmentId } from '@/lib/activeEnvironment'
import { InlineError } from '@/components/app/inline-error'
import { SectionHeading } from '@/components/app/section-heading'
import { statusTextClassName } from '@/components/app/status'
import { EventDetail, EventLine, messageDelivery, MessageRow, RunCard, ShowThinkingToggle } from '@/components/app/transcript/SegmentRows'
import { PeerMessageRow } from '@/components/app/transcript/PeerMessageRow'
import { Transcript } from '@/components/app/transcript/Transcript'
import { OlderMessagesControl } from '@/features/projects/components/ProjectConversationHistory'
import { ProjectConversationRequestUserInputCard } from '@/features/projects/components/ProjectConversationRequestUserInputCard'
import {
    getConversationFlowLaunches,
    getConversationTimelineEntries,
    type NormalizedConversationRecord,
} from '@/features/projects/model/projectsHomeState'
import type { ConversationTimelineEntry } from '@/features/projects/model/types'
import { describeRunRecovery, getRunRecoveryStatusPresentation } from '@/features/projects/model/presentation'
import { describeFailure, flowTitle, formatRunDate, isCancelReason, runStatusKind } from '@/features/runs/model/runOverviewModel'
import { STATUS_LABELS } from '@/features/runs/model/shared'
import { conversationToolOutput, retryConversationTurn, submitConversationRequestUserInput } from '@/features/projects/services/conversationArtifacts'
import type { FormReply } from '@/lib/forms'
import { cn } from '@/lib/utils'
import { parseTurn, runKinds, runStatusLabel, type MissionRun, type PeerMessageSender } from './model/missionModel'

export function openRun(runId: string) {
    const state = useStore.getState()
    state.setRunsSelectedRunId(runId)
    state.setViewMode('runs')
}

export const formatTime = (value: string) => formatRunDate(value, Date.now())

/** A run's title linking to it on the Runs page, in the environment it is in. */
export function RunLink({ runId, environmentId, environmentLabel, className, children }: { runId: string; environmentId?: string; environmentLabel?: string; className?: string; children: string }) {
    if (environmentId) return <RemoteWorkLink className={className} work={{ kind: 'run', target_id: runId, environment_id: environmentId, environment_label: environmentLabel, summary: children }} />
    return <a href={placeHash({ envId: getActiveEnvironmentId(), view: 'runs', runId })} className={cn('text-primary hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring', className)} onClick={e => {
        if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return
        e.preventDefault(); openRun(runId)
    }}>{children}</a>
}

type Entry = ConversationTimelineEntry

type Conversation = {
    conversationId: string; record: NormalizedConversationRecord | null; loading: boolean; error: string; reload: () => void
    hasOlderMessages?: boolean; isLoadingOlderMessages?: boolean; olderMessagesError?: string | null; loadOlderMessages?: () => Promise<void>
}

/** The mission's log in the shared transcript grammar: turn headers, folded commands, run cards and quiet event lines. */
export function MissionTranscript({
    conversation,
    project,
    runs,
    closed = false,
    onOpenPeerConversation,
}: {
    conversation: Conversation
    project: string
    runs: Map<string, MissionRun>
    closed?: boolean
    onOpenPeerConversation?: (sender: PeerMessageSender) => void
}) {
    const { conversationId, record, loading, error, reload } = conversation
    const [submitting, setSubmitting] = useState<Record<string, boolean>>({})
    const [inputError, setInputError] = useState<string | null>(null)
    // The agent can ask through its own question tool mid-turn; the answer resumes that turn.
    async function submitInput(requestId: string, answers: Record<string, string>, form?: FormReply) {
        setInputError(null)
        setSubmitting(current => ({ ...current, [requestId]: true }))
        try {
            await submitConversationRequestUserInput(conversationId, requestId, { project_path: project, answers, form })
            reload()
        } catch (e) { setInputError(e instanceof Error ? e.message : String(e)) } finally {
            setSubmitting(current => { const next = { ...current }; delete next[requestId]; return next })
        }
    }
    // A failed turn resends its delivered prompt as a new turn of the mission's conversation.
    const [retryError, setRetryError] = useState<string | null>(null)
    // A closed mission's agent stays stopped, so its failed turns offer no Retry.
    function retryTurn(turnId: string) {
        setRetryError(null)
        void retryConversationTurn(conversationId, turnId, project).then(reload)
            .catch((e: unknown) => setRetryError(e instanceof Error ? e.message : String(e)))
    }
    const showThinking = useStore((state) => state.preferredShowThinking)
    const setShowThinking = useStore((state) => state.setPreferredShowThinking)
    const entries = getConversationTimelineEntries(record)
    const launchesById = new Map(getConversationFlowLaunches(record).map(launch => [launch.id, launch]))
    const firstTurnId = entries.find(entry => entry.kind === 'message' && entry.role === 'user')?.id
    const title = (runId: string | null, fallback: string) => (runId && runs.get(runId)?.title) || fallback || runId || 'Run'
    // A run's flow by its declared title, as the Runs page names it; the file name until the run is known.
    const flowOf = (runId: string | null, flowName: string | null | undefined) => (runId && runs.get(runId)?.flowTitle) || flowTitle(flowName)
    const when = (at: string) => <time dateTime={at}>{formatTime(at)}</time>

    /** The mission's own rows: user turns carry its events, launches and recoveries are run cards, and the agent's questions are answered here. */
    function renderEntry(entry: Entry): ReactNode | undefined {
        switch (entry.kind) {
            case 'message': return entry.role === 'user' ? userTurn(entry) : undefined
            case 'final_separator':
                if (entry.remoteWork) return <RemoteWorkRow work={entry.remoteWork} at={when(entry.timestamp)} status={entry.remoteWork.kind === 'mission' ? 'Draft created' : 'Launched'} />
                // The outcome closes the thread instead; a notice the runtime appended on its own, such as a turn that could not start, stays visible.
                if (/^Worked(?: for .+)?$/.test(entry.label)) return undefined
                if (entry.label.startsWith('Closed as ')) return null
                return <li><EventLine data-testid="mission-event" icon={<X className={statusTextClassName('destructive')} />} at={when(entry.timestamp)} title={entry.label}>{entry.label.split('\n')[0]}</EventLine></li>
            case 'flow_launch': {
                const launch = launchesById.get(entry.artifactId)
                if (!launch) return <li><EventLine at={when(entry.timestamp)}>Flow launch unavailable</EventLine></li>
                // A launch that never became a run keeps its error as an event line.
                if (!launch.run_id) {
                    return <li><EventLine icon={launch.status === 'launch_failed' ? <X className="text-destructive" /> : <Play className="text-info" />} at={when(entry.timestamp)} title={launch.launch_error ?? undefined}>
                        {launch.status === 'launch_failed' ? <><b>{launch.summary}</b> failed to launch{launch.launch_error && `: ${launch.launch_error}`}</> : <>Launching <b>{launch.summary}</b>…</>}
                    </EventLine></li>
                }
                const run = runs.get(launch.run_id)
                return <li><RunCard data-testid="mission-run-card" kicker={`Launched run · ${flowOf(launch.run_id, launch.flow_name)}`}
                    title={<RunLink runId={launch.run_id}>{title(launch.run_id, launch.summary)}</RunLink>}
                    tone={run ? runKinds[run.kind].tone : 'neutral'} status={run ? runStatusLabel(run) : 'Launched'} duration={run?.duration || undefined} /></li>
            }
            case 'run_recovery': {
                const recovery = record?.runRecoveriesById[entry.artifactId]
                if (!recovery) return <li><EventLine at={when(entry.timestamp)}>Run recovery unavailable</EventLine></li>
                const label = describeRunRecovery(recovery)
                const resultRunId = recovery.result_run_id
                // A recovery that failed, or has no run yet, is an event line; a failed one keeps its error.
                if (recovery.status === 'failed' || !resultRunId) {
                    const failed = recovery.status === 'failed'
                    return <li><EventLine icon={failed ? <X className="text-destructive" /> : <Play className="text-info" />} at={when(entry.timestamp)} title={recovery.recovery_error ?? undefined}>
                        <b>{resultRunId ? <RunLink runId={resultRunId}>{label}</RunLink> : label}</b>{failed ? <> failed{recovery.recovery_error && `: ${recovery.recovery_error}`}</> : '…'}
                    </EventLine></li>
                }
                // A pending retry already names its source run; that run's status is not the recovery's.
                const run = recovery.status === 'pending' ? undefined : runs.get(resultRunId)
                const presentation = getRunRecoveryStatusPresentation(recovery.status)
                return <li><RunCard data-testid="mission-run-recovery-card" kicker={`Run recovery · ${label}`}
                    title={<RunLink runId={resultRunId}>{title(resultRunId, resultRunId)}</RunLink>}
                    tone={run ? runKinds[run.kind].tone : presentation.tone} status={run ? runStatusLabel(run) : presentation.label} duration={run?.duration || undefined} /></li>
            }
            case 'request_user_input': return <li className="flex min-w-0 justify-start">
                <ProjectConversationRequestUserInputCard actionError={inputError} entry={entry} formatConversationTimestamp={formatTime} isSubmitting={submitting[entry.requestUserInput.requestId] === true} onSubmitRequestUserInput={submitInput} />
            </li>
            case 'peer_message': return (
                <PeerMessageRow
                    direction="outgoing"
                    peer={entry.recipient}
                    request={entry.request}
                    message={entry.content}
                    timestamp={entry.timestamp}
                    formatTimestamp={formatTime}
                    onOpenPeer={onOpenPeerConversation}
                    testId="mission-outgoing-peer-message"
                />
            )
            default: return undefined
        }
    }

    function userTurn(entry: Extract<Entry, { kind: 'message' }>) {
        const events = parseTurn(entry.content, entry.id === firstTurnId, entry.inboxEvents)
        const delivery = events.some(event => event.kind === 'peer_message') && messageDelivery(entry)
        return <>{events.map((event, index) => {
            const key = `${entry.id}:${index}`
            const at = when(entry.timestamp)
            switch (event.kind) {
                case 'remote_work': return <RemoteWorkRow key={key} {...event} at={at} />
                case 'start': return <li key={key}><EventLine data-testid="mission-event" icon={<Flag />} at={at}><b>Mission started</b></EventLine></li>
                case 'result': {
                    const kind = runStatusKind(event.status, false)
                    const Icon = kind === 'completed' ? Check : kind === 'waiting' ? CircleHelp : X
                    // Why it ended, in plain words and in full under the line; a cancel says so already.
                    const reason = event.error && !isCancelReason(event.error) ? describeFailure(event.error).summary : ''
                    return <li key={key}><EventLine data-testid="mission-event" icon={<Icon className={statusTextClassName(runKinds[kind].tone)} />} at={at}>
                        <RunLink runId={event.runId}>{title(event.runId, event.summary || flowOf(event.runId, event.flowName))}</RunLink> {event.status === 'waiting' ? 'is waiting on a recovery decision' : `ended · ${STATUS_LABELS[event.status] || event.status}`}
                    </EventLine>{reason ? <EventDetail>{reason}</EventDetail> : null}</li>
                }
                case 'question': return <li key={key}><EventLine data-testid="mission-event" icon={<CircleHelp className={statusTextClassName('warning')} />} at={at}>
                    {event.runId ? <RunLink runId={event.runId}>{title(event.runId, flowOf(event.runId, event.flowName))}</RunLink> : flowTitle(event.flowName)} asked
                </EventLine><EventDetail>{event.prompt}</EventDetail></li>
                case 'peer_message': return (
                    <PeerMessageRow
                        key={key}
                        peer={event.sender}
                        request={event.request}
                        message={event.message}
                        timestamp={event.at || entry.timestamp}
                        formatTimestamp={formatTime}
                        onOpenPeer={onOpenPeerConversation}
                        testId="mission-peer-message"
                    />
                )
                // What the runtime told the agent (a trigger fired, the mission was edited) is an event, not prose; the full text is the tooltip.
                case 'event': return <li key={key}><EventLine data-testid="mission-event" icon={event.text.startsWith('Trigger fired') ? <Zap /> : <Pencil />} at={at} title={event.text}>{event.text.split('\n')[0]}</EventLine></li>
                default: return <MessageRow key={key} entry={{ ...entry, id: key, content: event.text }} enableCopy formatConversationTimestamp={formatTime} />
            }
        })}{delivery && (
            <li className={entry.status === 'failed' ? 'text-xs text-destructive' : 'text-xs text-muted-foreground'}>{delivery}</li>
        )}</>
    }

    return <>
        {error && <InlineError>{error}</InlineError>}
        {retryError && <InlineError>{retryError}</InlineError>}
        <SectionHeading as="h3" action={<ShowThinkingToggle pressed={showThinking} onPressedChange={setShowThinking} />}>Log</SectionHeading>
        <OlderMessagesControl testId="mission-load-older-messages" hasOlderMessages={conversation.hasOlderMessages ?? false}
            isLoading={conversation.isLoadingOlderMessages ?? false} error={conversation.olderMessagesError ?? null} onLoad={conversation.loadOlderMessages} />
        <Transcript testIdPrefix="mission" entries={entries} showThinking={showThinking} formatTimestamp={formatTime} loading={loading}
            toolOutput={conversationToolOutput(conversationId, project)} onRetryTurn={closed ? undefined : retryTurn} renderEntry={renderEntry} />
    </>
}
