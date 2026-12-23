import { RemoteWorkRow } from '@/components/app/transcript/RemoteWorkLink'
import { conversationThinkingKey, LiveThinkingIndicator } from '@/components/app/transcript/liveThinking'
import { memo, useMemo, type ReactNode } from 'react'
import type {
    ConversationPeerIdentity,
    ConversationTimelineEntry,
} from '../model/types'
import type { HistoricalWorkflowNotice } from '../model/projectsHomeViewModel'
import { ProjectConversationRequestUserInputCard } from './ProjectConversationRequestUserInputCard'
import { Transcript, type TranscriptExpansionState } from '@/components/app/transcript/Transcript'
import { conversationToolOutput } from '../services/conversationArtifacts'
import { SheetEmpty } from '@/components/app/view-layout'
import { Inbox, MessageSquare, Zap } from 'lucide-react'
import { EventDetail, EventLine, MessageRow, messageDelivery } from '@/components/app/transcript/SegmentRows'
import { PeerMessageRow } from '@/components/app/transcript/PeerMessageRow'
import { isInboxBatch, parseTurn } from '@/features/projects/model/inboxEvents'
import { Button } from '@/components/ui/button'
import type { FormReply } from '@/lib/forms'
import { formatDate } from '@/lib/format'
import { ProjectConversationMarkdown } from './ProjectConversationMarkdown'

const formatCardTime = (value: string) => formatDate(value, Date.now()) || value

type RequestUserInputEntry = Extract<ConversationTimelineEntry, { kind: 'request_user_input' }>
type MessageEntry = Extract<ConversationTimelineEntry, { kind: 'message' }>

/**
 * What Spark delivered to the agent between turns: fired triggers, messages from other chats,
 * and historical notices. It reaches the agent as a user turn; here each reads as the event it
 * reports rather than as something you said.
 */
const InboxEventRows = memo(function InboxEventRows({
    entry,
    onOpenPeerConversation,
}: {
    entry: MessageEntry
    onOpenPeerConversation?: (sender: ConversationPeerIdentity) => void
}) {
    const at = formatCardTime(entry.timestamp)
    const delivery = messageDelivery(entry)
    return <>{parseTurn(entry.content, entry.inboxEvents).map((event, index) => {
        const key = `${entry.id}:${index}`
        switch (event.kind) {
        case 'remote_work': return <RemoteWorkRow key={key} {...event} at={at} />
        case 'result': {
            const label = event.summary || event.flowName || event.runId || 'Workflow run'
            const status = event.status === 'waiting' ? 'was waiting on recovery' : `ended · ${event.status}`
            return <li key={key} data-testid="project-inbox-event">
                <EventLine icon={<Inbox />} at={at}>{label} {status}</EventLine>
                {event.error ? <EventDetail>{event.error}</EventDetail> : null}
            </li>
        }
        case 'question':
            return <li key={key} data-testid="project-inbox-event">
                <EventLine icon={<Inbox />} at={at}>{event.flowName || event.runId || 'Workflow run'} asked</EventLine>
                {event.prompt ? <EventDetail>{event.prompt}</EventDetail> : null}
            </li>
        case 'peer_message':
            return (
                <PeerMessageRow
                    key={key}
                    peer={event.sender}
                    request={event.request}
                    message={event.message}
                    timestamp={event.at || entry.timestamp}
                    formatTimestamp={formatCardTime}
                    onOpenPeer={onOpenPeerConversation}
                    testId="project-peer-message"
                />
            )
        case 'reply':
            return <MessageRow key={key} entry={{ ...entry, id: key, content: event.text }} enableCopy formatConversationTimestamp={formatCardTime} />
        default: {
            // A trigger or another chat's message: its first line, the rest under it.
            const [first, ...rest] = event.text.split('\n')
            const body = rest.join('\n').trim()
            return <li key={key} data-testid="project-inbox-event">
                <EventLine icon={event.kind === 'event' && first.startsWith('Trigger fired') ? <Zap /> : <Inbox />} at={at} title={event.text}>{first}</EventLine>
                {body ? <EventDetail>{body}</EventDetail> : null}
            </li>
        }
        }
    })}{delivery ? (
        <li><p data-testid="message-delivery" className={`ml-6.5 text-xs ${entry.status === 'failed' ? 'text-destructive' : 'text-muted-foreground'}`}>{delivery}</p></li>
    ) : null}</>
})
type PlanEntry = Extract<ConversationTimelineEntry, { kind: 'plan' }>

interface ProjectConversationHistoryProps {
    activeConversationId: string | null
    activeProjectPath: string | null
    /** Where a first message starts a chat while none is open. */
    activeProjectLabel?: string | null
    /** Where sent attachments download from. */
    attachmentUrl?: (attachmentId: string) => string
    isConversationHistoryLoading: boolean
    hasRenderableConversationHistory: boolean
    activeConversationHistory: ConversationTimelineEntry[]
    /** Inert summaries for historical workflow artifacts in stored chats. */
    historicalWorkflowNoticesById?: ReadonlyMap<string, HistoricalWorkflowNotice>
    expandedToolCalls: Record<string, boolean>
    expandedThinkingEntries: Record<string, boolean>
    /** Owned by the sheet header's "Show thinking" toggle. */
    showThinking: boolean
    requestUserInputActionError: string | null
    submittingRequestUserInputIds: Record<string, boolean>
    formatConversationTimestamp: (value: string) => string
    onSubmitRequestUserInput: (requestId: string, answers: Record<string, string>, form?: FormReply) => void | Promise<void>
    onToggleToolCallExpanded: (toolCallId: string) => void
    onToggleThinkingEntryExpanded: (entryId: string) => void
    /** Opens the peer conversation for an incoming or outgoing peer message. */
    onOpenPeerConversation?: (peer: ConversationPeerIdentity) => void
    /** Resends a failed turn's message. */
    onRetryTurn?: (turnId: string) => void | Promise<void>
    /** The chat was deleted, or is gone after a reset. */
    isConversationUnavailable?: boolean
    /** An older page exists before the loaded messages. */
    hasOlderMessages?: boolean
    isLoadingOlderMessages?: boolean
    olderMessagesError?: string | null
    onLoadOlderMessages?: () => void | Promise<void>
    /** The chat opens at its latest message, rather than where it was last read. */
    startsAtEnd?: boolean
}

const RequestUserInputRow = memo(function RequestUserInputRow({
    actionError,
    entry,
    formatConversationTimestamp,
    isSubmitting,
    onSubmitRequestUserInput,
}: {
    actionError: string | null
    entry: RequestUserInputEntry
    formatConversationTimestamp: (value: string) => string
    isSubmitting: boolean
    onSubmitRequestUserInput: (requestId: string, answers: Record<string, string>, form?: FormReply) => void | Promise<void>
}) {
    return (
        <li className="flex min-w-0 justify-start">
            <ProjectConversationRequestUserInputCard
                actionError={actionError}
                entry={entry}
                formatConversationTimestamp={formatConversationTimestamp}
                isSubmitting={isSubmitting}
                onSubmitRequestUserInput={onSubmitRequestUserInput}
            />
        </li>
    )
})

const HISTORICAL_WORKFLOW_LABELS = {
    flow_run_request: 'Historical workflow request',
    flow_launch: 'Historical workflow launch',
    run_recovery: 'Historical run recovery',
} as const

const HistoricalWorkflowRow = memo(function HistoricalWorkflowRow({
    kind,
    notice,
    timestamp,
}: {
    kind: keyof typeof HISTORICAL_WORKFLOW_LABELS
    notice?: HistoricalWorkflowNotice
    timestamp: string
}) {
    return (
        <li data-testid="project-historical-workflow-entry">
            <EventLine icon={<Inbox />} at={formatCardTime(timestamp)}>
                {notice?.title ?? HISTORICAL_WORKFLOW_LABELS[kind]}
            </EventLine>
            {notice?.detail ? <EventDetail>{notice.detail}</EventDetail> : null}
        </li>
    )
})

const PlanRow = memo(function PlanRow({
    entry,
    formatConversationTimestamp,
}: {
    entry: PlanEntry
    formatConversationTimestamp: (value: string) => string
}) {
    const content = entry.status === 'failed' && !entry.content.trim()
        ? (entry.error || 'Plan generation failed.')
        : entry.content

    return (
        <li className="flex min-w-0 justify-start">
            <div
                data-testid={`project-plan-card-${entry.id}`}
                className="min-w-0 max-w-[72ch] rounded-xl border border-border px-4 py-3 text-foreground"
            >
                <p className="text-sm font-semibold text-foreground">Plan</p>
                <div className="mt-2">
                    {entry.status === 'failed' ? (
                        <p className="whitespace-pre-wrap break-words text-sm leading-6 [overflow-wrap:anywhere]">{content}</p>
                    ) : (
                        <ProjectConversationMarkdown content={content} enableCodeCopy />
                    )}
                </div>
                <p className="mt-1 text-xs text-muted-foreground">
                    {formatConversationTimestamp(entry.timestamp)}
                </p>
            </div>
        </li>
    )
})

export function ProjectConversationHistory({
    activeConversationId,
    activeProjectPath,
    activeProjectLabel = null,
    attachmentUrl,
    isConversationHistoryLoading,
    activeConversationHistory,
    historicalWorkflowNoticesById,
    expandedToolCalls,
    expandedThinkingEntries,
    showThinking,
    requestUserInputActionError,
    submittingRequestUserInputIds,
    formatConversationTimestamp,
    onSubmitRequestUserInput,
    onToggleToolCallExpanded,
    onToggleThinkingEntryExpanded,
    onOpenPeerConversation,
    onRetryTurn,
    isConversationUnavailable = false,
    hasOlderMessages = false,
    isLoadingOlderMessages = false,
    olderMessagesError = null,
    onLoadOlderMessages,
    startsAtEnd = true,
}: ProjectConversationHistoryProps) {
    const expansion = useMemo<TranscriptExpansionState>(() => ({
        expandedToolCalls,
        expandedThinking: expandedThinkingEntries,
        onToggleToolCall: onToggleToolCallExpanded,
        onToggleThinking: onToggleThinkingEntryExpanded,
    }), [expandedToolCalls, expandedThinkingEntries, onToggleToolCallExpanded, onToggleThinkingEntryExpanded])
    const toolOutput = useMemo(() => (
        activeConversationId && activeProjectPath ? conversationToolOutput(activeConversationId, activeProjectPath) : undefined
    ), [activeConversationId, activeProjectPath])

    // The rows only the chat renders: plans, questions, peer messages, and inert historical workflow notices.
    // Their times read as the messages' do: "3:52 PM" today, a date before.
    const renderEntry = (entry: ConversationTimelineEntry): ReactNode | undefined => {
        switch (entry.kind) {
        case 'final_separator':
            return entry.remoteWork ? <RemoteWorkRow work={entry.remoteWork} at={formatCardTime(entry.timestamp)} status={entry.remoteWork.kind === 'chat' ? 'Created' : 'Launched'} /> : undefined
        case 'message':
            return entry.role === 'user' && isInboxBatch(entry.content, entry.inboxEvents)
                ? <InboxEventRows entry={entry} onOpenPeerConversation={onOpenPeerConversation} />
                : undefined
        case 'request_user_input':
            return (
                <RequestUserInputRow
                    actionError={requestUserInputActionError}
                    entry={entry}
                    formatConversationTimestamp={formatCardTime}
                    isSubmitting={submittingRequestUserInputIds[entry.requestUserInput.requestId] === true}
                    onSubmitRequestUserInput={onSubmitRequestUserInput}
                />
            )
        case 'flow_run_request':
        case 'flow_launch':
        case 'run_recovery':
            return (
                <HistoricalWorkflowRow
                    kind={entry.kind}
                    notice={historicalWorkflowNoticesById?.get(entry.artifactId)}
                    timestamp={entry.timestamp}
                />
            )
        case 'peer_message':
            return (
                <PeerMessageRow
                    direction="outgoing"
                    peer={entry.recipient}
                    request={entry.request}
                    message={entry.content}
                    timestamp={entry.timestamp}
                    formatTimestamp={formatCardTime}
                    onOpenPeer={onOpenPeerConversation}
                    testId="project-outgoing-peer-message"
                />
            )
        case 'plan':
            return <PlanRow entry={entry} formatConversationTimestamp={formatCardTime} />
        default:
            return undefined
        }
    }

    if (!activeConversationId && !isConversationUnavailable && !isConversationHistoryLoading && activeConversationHistory.length === 0) {
        return (
            <div data-testid="project-ai-conversation-history" className="flex min-h-0 flex-1 flex-col">
                <SheetEmpty icon={MessageSquare} title={activeProjectLabel ? `New chat in ${activeProjectLabel}` : 'No chat open'}>
                    Your first message starts a new chat. To continue an earlier one, pick it from the list.
                </SheetEmpty>
            </div>
        )
    }

    return (
        <div data-testid="project-ai-conversation-history" className="flex min-h-0 flex-col gap-3 [font-family:sans-serif] [--font-mono:monospace] [--default-mono-font-family:monospace]">
            <OlderMessagesControl
                hasOlderMessages={hasOlderMessages}
                isLoading={isLoadingOlderMessages}
                error={olderMessagesError}
                onLoad={onLoadOlderMessages}
            />
            <Transcript
                startsAtEnd={startsAtEnd}
                data-testid="project-ai-conversation-history-list"
                testIdPrefix="project"
                entries={activeConversationHistory}
                showThinking={showThinking}
                formatTimestamp={formatConversationTimestamp}
                loading={isConversationHistoryLoading}
                empty={isConversationUnavailable
                    ? 'This chat is no longer available.'
                    : undefined}
                toolOutput={toolOutput}
                expansion={expansion}
                attachmentUrl={attachmentUrl}
                onRetryTurn={onRetryTurn}
                renderEntry={renderEntry}
            />
            {activeConversationId ? (
                <LiveThinkingIndicator thinkingKey={conversationThinkingKey(activeConversationId)} testId="project-live-thinking" />
            ) : null}
        </div>
    )
}

/** Loads the page before the oldest loaded message: a button while there is one, busy while
 * loading, and an alert with Retry when loading failed. */
export function OlderMessagesControl({ hasOlderMessages, isLoading, error, onLoad, testId = 'project-load-older-messages' }: {
    hasOlderMessages: boolean
    isLoading: boolean
    error: string | null
    onLoad?: () => void | Promise<void>
    testId?: string
}) {
    if (error) {
        return (
            <div role="alert" className="flex flex-wrap items-center justify-center gap-2 text-sm text-destructive">
                <span>{error}</span>
                <Button type="button" variant="outline" size="xs" onClick={() => { void onLoad?.() }}>
                    Retry
                </Button>
            </div>
        )
    }
    if (!hasOlderMessages) return null
    return (
        <div className="flex justify-center">
            <Button
                type="button"
                data-testid={testId}
                variant="ghost"
                size="xs"
                disabled={isLoading}
                aria-busy={isLoading}
                onClick={() => { void onLoad?.() }}
            >
                {isLoading ? 'Loading older messages…' : 'Load older messages'}
            </Button>
        </div>
    )
}
