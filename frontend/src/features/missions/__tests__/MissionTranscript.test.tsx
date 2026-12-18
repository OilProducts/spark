import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { expect, it, vi } from 'vitest'
import { switchEnvironment } from '@/test/environments'
import { openPeerConversation } from '@/app/useAttention'
import { useStore } from '@/store'
import type { ConversationSnapshotResponse } from '@/lib/api/workspaceApi'
import { parseConversationPageResponse } from '@/lib/api/workspaceApi'
import { applyConversationPage } from '@/features/projects/model/projectsHomeState'
import { conversationPage } from '@/test/conversationWire'
import { buildRunsHash } from '@/app/runsRouting'
import { MissionTranscript, RunLink } from '../MissionTranscript'
import type { MissionRun } from '../model/missionModel'

const retry = vi.hoisted(() => vi.fn(async () => ({})))
vi.mock('@/lib/api/conversationsApi', async (importActual) => ({
    ...await importActual<typeof import('@/lib/api/conversationsApi')>(),
    retryConversationTurnValidated: retry,
}))

const at = '2026-03-10T10:00:00Z'
const snapshot = (segmentKind: 'reasoning' | 'plan'): ConversationSnapshotResponse => ({
    schema_version: 5, revision: 0, conversation_id: 'mission-1', conversation_handle: 'mission-1', project_path: '/project',
    chat_mode: 'chat', title: 'Mission', created_at: at, updated_at: at,
    turns: [
        { id: 'turn-user', role: 'user', content: 'Deliver the prompt.', timestamp: at, kind: 'message', status: 'complete', artifact_id: null },
        { id: 'turn-failed', role: 'assistant', content: '', timestamp: at, kind: 'message', status: 'failed', artifact_id: null, error: 'Failed to authenticate: 401' },
    ],
    segments: [{
        id: 'only-segment', turn_id: 'turn-failed', order: 1, kind: segmentKind, role: 'assistant', status: 'failed', timestamp: at,
        updated_at: at, completed_at: at, content: 'Partial work.', artifact_id: null, error: null, source: null, tool_call: null,
    }],
    event_log: [], flow_run_requests: [], flow_launches: [],
})
// Turns share a timestamp, so each carries its transcript position.
const positioned = (fixture: ConversationSnapshotResponse) => ({ ...fixture, turns: fixture.turns.map((turn, index) => ({ ...turn, position: index + 1 })) })
const record = (fixture: ConversationSnapshotResponse) => applyConversationPage(undefined, parseConversationPageResponse(conversationPage(positioned(fixture))), 'window') ?? null

it.each(['reasoning', 'plan'] as const)('offers sign-in and Retry on a failed mission turn with only a %s segment', async (kind) => {
    retry.mockClear()
    const reload = vi.fn()
    render(<MissionTranscript conversation={{ conversationId: 'mission-1', record: record(snapshot(kind)), loading: false, error: '', reload }} project="/project" runs={new Map()} />)

    expect(screen.getByText('Claude Code needs sign-in. Your conversation is saved.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Sign in to Claude' })).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(retry).toHaveBeenCalledWith('mission-1', 'turn-failed', '/project')
    await waitFor(() => expect(reload).toHaveBeenCalled())
})

it('shows a message delivered into the running turn where it was sent, and one queued behind it', () => {
    const segment = (id: string, order: number, kind: 'assistant_message' | 'user_message', content: string) => ({
        id, turn_id: 'turn-running', order, kind, role: kind === 'user_message' ? 'user' as const : 'assistant' as const, status: 'complete' as const,
        timestamp: at, updated_at: at, completed_at: at, content, artifact_id: null, error: null, source: null, tool_call: null,
    })
    const live: ConversationSnapshotResponse = {
        ...snapshot('reasoning'),
        turns: [
            { id: 'turn-user', role: 'user', content: 'Deliver the prompt.', timestamp: at, kind: 'message', status: 'complete', artifact_id: null },
            { id: 'turn-running', role: 'assistant', content: '', timestamp: at, kind: 'message', status: 'streaming', artifact_id: null },
            { id: 'turn-queued', role: 'user', content: 'Then write the summary.', timestamp: at, kind: 'message', status: 'queued', artifact_id: null },
        ],
        segments: [
            segment('working', 1, 'assistant_message', 'Working.'),
            segment('delivered', 2, 'user_message', 'Use the docs.'),
            segment('reply', 3, 'assistant_message', 'Read your note.'),
        ],
    }
    render(<MissionTranscript conversation={{ conversationId: 'mission-1', record: record(live), loading: false, error: '', reload: vi.fn() }} project="/project" runs={new Map()} />)

    expect(screen.getByText('Sent into the running turn')).toBeInTheDocument()
    expect(screen.getByText('Queued · starts when the current turn ends')).toBeInTheDocument()
    const text = document.body.textContent ?? ''
    expect(text.indexOf('Working.')).toBeLessThan(text.indexOf('Use the docs.'))
    expect(text.indexOf('Use the docs.')).toBeLessThan(text.indexOf('Read your note.'))
    expect(text.indexOf('Read your note.')).toBeLessThan(text.indexOf('Then write the summary.'))
})

it('distinguishes a request outcome from failed delivery into the mission', () => {
    const live: ConversationSnapshotResponse = {
        ...snapshot('reasoning'),
        turns: [
            { id: 'start', role: 'user', content: 'Begin work.', timestamp: at, kind: 'message', status: 'complete', artifact_id: null },
            { id: 'running', role: 'assistant', content: '', timestamp: at, kind: 'message', status: 'streaming', artifact_id: null },
        ],
        segments: [{
            id: 'segment-user-message-result', turn_id: 'running', order: 1, kind: 'user_message', role: 'user',
            status: 'failed', timestamp: at, updated_at: at, completed_at: at,
            content: '[event e1 from archive]\nPeer request', error: 'Agent stopped before reading this message.',
            artifact_id: null, source: null, tool_call: null,
            inbox_events: [{ id: 'e1', seq: 1, at, kind: 'thread.message', source: 'archive', payload: {
                message: 'Rights cleared.', request: { id: 'request-f8de461e-6271-4ef4-a1f8-51aa55253430', status: 'completed', version: 2 },
            } }],
        }],
    }
    render(<MissionTranscript conversation={{ conversationId: 'mission-1', record: record(live), loading: false, error: '', reload: vi.fn() }} project="/project" runs={new Map()} />)
    expect(screen.getByText('Request completed')).toBeVisible()
    expect(screen.getByText('Agent stopped before reading this message.')).toBeVisible()
})

it('shows a message whose delivery into the running turn is unresolved as still sending, never as sent', () => {
    const live: ConversationSnapshotResponse = {
        ...snapshot('reasoning'),
        turns: [
            { id: 'turn-user', role: 'user', content: 'Deliver the prompt.', timestamp: at, kind: 'message', status: 'complete', artifact_id: null },
            { id: 'turn-running', role: 'assistant', content: '', timestamp: at, kind: 'message', status: 'streaming', artifact_id: null },
        ],
        segments: [{
            id: 'segment-user-message-sent-1', turn_id: 'turn-running', order: 1, kind: 'user_message', role: 'user',
            status: 'delivery_pending', timestamp: at, updated_at: at, completed_at: null, content: 'Use the docs.',
            artifact_id: null, error: null, source: null, tool_call: null,
        }],
    }
    render(<MissionTranscript conversation={{ conversationId: 'mission-1', record: record(live), loading: false, error: '', reload: vi.fn() }} project="/project" runs={new Map()} />)
    expect(screen.getByText('Sending into the running turn…')).toBeInTheDocument()
    expect(screen.queryByText('Sent into the running turn')).toBeNull()
})

it('shows run recoveries as run cards linking the resulting run, a pending one as pending and a failed one with its error', () => {
    const segment = (id: string, order: number, kind: 'assistant_message' | 'run_recovery', extra: Record<string, unknown> = {}) => ({
        id, turn_id: 'turn-done', order, kind, role: kind === 'run_recovery' ? 'system' as const : 'assistant' as const, status: 'complete' as const,
        timestamp: at, updated_at: at, completed_at: at, content: '', artifact_id: null, error: null, source: null, tool_call: null, ...extra,
    })
    const recovery = (id: string, overrides: Record<string, unknown>) => ({
        id, created_at: at, updated_at: at, status: 'started', source_run_id: 'run-source', result_run_id: 'run-result',
        project_path: '/project', conversation_id: 'mission-1', source_turn_id: 'turn-done', source_segment_id: `segment-artifact-${id}`, ...overrides,
    })
    const fixture = {
        ...snapshot('reasoning'),
        turns: [
            { id: 'turn-user', role: 'user', content: 'Deliver the prompt.', timestamp: at, kind: 'message', status: 'complete', artifact_id: null },
            { id: 'turn-done', role: 'assistant', content: '', timestamp: at, kind: 'message', status: 'complete', artifact_id: null },
        ],
        segments: [
            segment('answer', 1, 'assistant_message', { content: 'Done.' }),
            ...[1, 2, 3, 4].map((n) => segment(`segment-artifact-run-recovery-${n}`, n + 1, 'run_recovery', { artifact_id: `run-recovery-${n}` })),
        ],
        run_recoveries: [
            recovery('run-recovery-1', { operation: 'continue', start_node: 'verify_findings' }),
            recovery('run-recovery-2', { operation: 'continue', status: 'failed', result_run_id: '', start_node: 'missing', recovery_error: 'Unknown node.' }),
            recovery('run-recovery-3', { operation: 'continue', status: 'pending', result_run_id: '', start_node: 'review' }),
            // The backend's pending retry names its source run as the result from the start.
            recovery('run-recovery-4', { operation: 'retry', status: 'pending', result_run_id: 'run-source' }),
        ],
    } as ConversationSnapshotResponse
    const runs = new Map<string, MissionRun>([
        ['run-source', { runId: 'run-source', title: 'Build the index', flowTitle: 'Build', status: 'failed', kind: 'failed', duration: '2m', tokens: null, partialTokens: false }],
        ['run-result', { runId: 'run-result', title: 'Verify the index', flowTitle: 'Build', status: 'running', kind: 'running', duration: '1m', tokens: null, partialTokens: false }],
    ])
    render(<MissionTranscript conversation={{ conversationId: 'mission-1', record: record(fixture), loading: false, error: '', reload: vi.fn() }} project="/project" runs={runs} />)

    expect(screen.getByText('Done.')).toBeInTheDocument()
    const [continued, pendingRetry] = screen.getAllByTestId('mission-run-recovery-card')
    expect(continued).toHaveTextContent('Run recovery · Continue run-source from verify_findings')
    expect(continued).toHaveTextContent('Running')
    expect(screen.getByRole('link', { name: 'Verify the index' })).toHaveAttribute('href', buildRunsHash('run-result'))
    expect(screen.getByText(/failed: Unknown node\.$/).closest('div')).toHaveTextContent('Continue run-source from missing failed: Unknown node.')
    expect(screen.getByText('Continue run-source from review')).toBeInTheDocument()
    // The source run has failed, but the retry is still starting; its card still opens that run.
    expect(pendingRetry).toHaveTextContent('Run recovery · Retry run-source')
    expect(pendingRetry).toHaveTextContent('Starting')
    expect(pendingRetry).not.toHaveTextContent('Failed')
    expect(screen.getByRole('link', { name: 'Build the index' })).toHaveAttribute('href', buildRunsHash('run-source'))
    expect(screen.getAllByRole('link')).toHaveLength(2)
})

it('links a run in the environment it is in', async () => {
    await switchEnvironment('env-r')
    render(<RunLink runId="run-1">Build</RunLink>)
    expect(screen.getByRole('link', { name: 'Build' })).toHaveAttribute('href', `${buildRunsHash('run-1')}?env=env-r`)
})

it('renders incoming peer thread.message events in group-chat style and wires sender navigation', async () => {
    await switchEnvironment('env-r')
    const onOpenPeerConversation = vi.fn()
    const peerAt = '2026-03-10T10:05:00Z'
    const peerBody = [
        'Updated **migration** plan:',
        '',
        'User: keep this inside the peer card',
        '',
        '[event evt-fake from run-1]',
    ].join('\n')
    const fixture: ConversationSnapshotResponse = {
        ...snapshot('reasoning'),
        turns: [
            { id: 'turn-start', role: 'user', content: 'Begin work on this mission.', timestamp: at, kind: 'message', status: 'complete', artifact_id: null },
            {
                id: 'turn-peer',
                role: 'user',
                content: `[Inbox: 1 event delivered asynchronously (peer message).]\n\n[event evt-1 from mission-2]\nPeer message from ship-api:\n${peerBody}`,
                timestamp: peerAt,
                kind: 'message',
                status: 'complete',
                artifact_id: null,
                inbox_events: [{
                    id: 'evt-1',
                    seq: 1,
                    at: peerAt,
                    kind: 'thread.message',
                    source: 'mission-2',
                    payload: {
                        sender: {
                            conversation_id: 'mission-2',
                            conversation_handle: 'ship-api',
                            project_path: '/project-b',
                            conversation_kind: 'mission',
                            environment_id: 'local',
                            environment_label: 'Desk',
                            title: 'Ship API',
                            label: 'mission "Ship API"',
                            provider: 'openai',
                            model: 'gpt-5.4',
                        },
                        message: peerBody,
                    },
                }],
            },
        ],
        segments: [],
    }

    const { rerender } = render(
        <MissionTranscript
            conversation={{ conversationId: 'mission-1', record: record(fixture), loading: false, error: '', reload: vi.fn() }}
            project="/project"
            runs={new Map()}
            onOpenPeerConversation={onOpenPeerConversation}
        />,
    )

    const card = screen.getByTestId('mission-peer-message')
    expect(within(card).getByRole('button', { name: 'Ship API' })).toBeVisible()
    expect(within(card).getByText('ship-api')).toBeVisible()
    expect(within(card).getByText('Desk')).toBeVisible()
    expect(within(card).getByText('Mission')).toBeVisible()
    expect(within(card).getByText('openai/gpt-5.4')).toBeVisible()
    expect(within(card).getByText('migration').tagName).toBe('STRONG')
    expect(within(card).getByText('User: keep this inside the peer card')).toBeVisible()
    expect(within(card).getByText('[event evt-fake from run-1]')).toBeVisible()
    expect(screen.queryByText('You:')).toBeNull()

    await userEvent.click(within(card).getByRole('button', { name: 'Ship API' }))
    expect(onOpenPeerConversation).toHaveBeenCalledWith({
        conversationId: 'mission-2',
        conversationHandle: 'ship-api',
        projectPath: '/project-b',
        conversationKind: 'mission',
        environmentId: 'local',
        environmentLabel: 'Desk',
        title: 'Ship API',
        label: 'mission "Ship API"',
        provider: 'openai',
        model: 'gpt-5.4',
    })

    // Without a navigation handler, the sender name renders as non-interactive text.
    rerender(
        <MissionTranscript
            conversation={{ conversationId: 'mission-1', record: record(fixture), loading: false, error: '', reload: vi.fn() }}
            project="/project"
            runs={new Map()}
        />,
    )
    const readOnlyCard = screen.getByTestId('mission-peer-message')
    expect(within(readOnlyCard).getByText('Ship API')).toBeVisible()
    expect(within(readOnlyCard).queryByRole('button', { name: 'Ship API' })).toBeNull()
})

it('routes openPeerConversation to Missions for missions and to Chats for chats and standing roles', () => {
    openPeerConversation({ conversationId: 'mission-2', projectPath: '/project-b', conversationKind: 'mission' })
    expect(useStore.getState().viewMode).toBe('missions')
    expect(useStore.getState().selectedMission).toEqual({ id: 'mission-2', projectPath: '/project-b' })

    openPeerConversation({ conversationId: 'conv-role-1', projectPath: '/project-a', conversationKind: 'role' })
    expect(useStore.getState().viewMode).toBe('home')
    expect(useStore.getState().activeProjectPath).toBe('/project-a')
    expect(useStore.getState().projectSessionsByPath['/project-a']?.conversationId).toBe('conv-role-1')

    openPeerConversation({ conversationId: 'conv-chat-2', projectPath: '/project-c', conversationKind: 'chat' })
    expect(useStore.getState().viewMode).toBe('home')
    expect(useStore.getState().activeProjectPath).toBe('/project-c')
    expect(useStore.getState().projectSessionsByPath['/project-c']?.conversationId).toBe('conv-chat-2')
})

it('renders outgoing peer_message segments inline in mission transcripts and wires recipient navigation', async () => {
    await switchEnvironment('env-r')
    const onOpenPeerConversation = vi.fn()
    const sentAt = '2026-03-10T10:08:00Z'
    const fixture: ConversationSnapshotResponse = {
        ...snapshot('reasoning'),
        turns: [
            { id: 'turn-start', role: 'user', content: 'Begin work on this mission.', timestamp: at, kind: 'message', status: 'complete', artifact_id: null },
            { id: 'turn-work', role: 'assistant', content: 'Delegated review.', timestamp: sentAt, kind: 'message', status: 'complete', artifact_id: null },
        ],
        segments: [
            {
                id: 'segment-peer-message-out-1',
                turn_id: 'turn-work',
                order: 1,
                kind: 'peer_message',
                role: 'system',
                status: 'complete',
                timestamp: sentAt,
                updated_at: sentAt,
                completed_at: sentAt,
                content: 'Check **release** notes before tagging.',
                artifact_id: null,
                error: null,
                source: null,
                tool_call: null,
                recipient: {
                    conversation_id: 'mission-2',
                    conversation_handle: 'release-prep',
                    project_path: '/project-b',
                    conversation_kind: 'mission',
                    environment_id: 'local',
                    environment_label: 'Desk',
                    title: 'Release Prep',
                    label: 'mission "Release Prep"',
                    provider: 'openai',
                    model: 'gpt-5.4',
                },
            },
            {
                id: 'segment-answer',
                turn_id: 'turn-work',
                order: 2,
                kind: 'assistant_message',
                role: 'assistant',
                status: 'complete',
                timestamp: sentAt,
                updated_at: sentAt,
                completed_at: sentAt,
                content: 'Delegated review.',
                artifact_id: null,
                error: null,
                source: null,
                tool_call: null,
            },
        ],
    }

    const { rerender } = render(
        <MissionTranscript
            conversation={{ conversationId: 'mission-1', record: record(fixture), loading: false, error: '', reload: vi.fn() }}
            project="/project"
            runs={new Map()}
            onOpenPeerConversation={onOpenPeerConversation}
        />,
    )

    const card = screen.getByTestId('mission-outgoing-peer-message')
    expect(card).toHaveAttribute('aria-label', 'Message sent to Release Prep')
    expect(within(card).getByText('Sent to')).toBeVisible()
    expect(within(card).getByRole('button', { name: 'Release Prep' })).toBeVisible()
    expect(within(card).getByText('release-prep')).toBeVisible()
    expect(within(card).getByText('Desk')).toBeVisible()
    expect(within(card).getByText('Mission')).toBeVisible()
    expect(within(card).getByText('openai/gpt-5.4')).toBeVisible()
    expect(within(card).getByText('release').tagName).toBe('STRONG')

    await userEvent.click(within(card).getByRole('button', { name: 'Release Prep' }))
    expect(onOpenPeerConversation).toHaveBeenCalledWith({
        conversationId: 'mission-2',
        conversationHandle: 'release-prep',
        projectPath: '/project-b',
        conversationKind: 'mission',
        environmentId: 'local',
        environmentLabel: 'Desk',
        title: 'Release Prep',
        label: 'mission "Release Prep"',
        provider: 'openai',
        model: 'gpt-5.4',
    })

    // Without onOpenPeerConversation, recipient renders as non-interactive text.
    rerender(
        <MissionTranscript
            conversation={{ conversationId: 'mission-1', record: record(fixture), loading: false, error: '', reload: vi.fn() }}
            project="/project"
            runs={new Map()}
        />,
    )
    const readOnlyCard = screen.getByTestId('mission-outgoing-peer-message')
    expect(within(readOnlyCard).getByText('Release Prep')).toBeVisible()
    expect(within(readOnlyCard).queryByRole('button', { name: 'Release Prep' })).toBeNull()
})
