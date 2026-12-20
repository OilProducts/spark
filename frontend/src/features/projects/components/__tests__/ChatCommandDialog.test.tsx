import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { resetActiveEnvironmentForTests } from '@/lib/activeEnvironment'
import type { ConversationTurnResponse } from '@/lib/api/workspaceApi'
import { useStore } from '@/store'
import { switchEnvironment } from '@/test/environments'

import { EMPTY_PROJECT_CONVERSATION_CACHE_STATE, type NormalizedConversationRecord } from '../../model/projectsHomeState'
import { bundledSkills } from '../../model/slashCommands'
import { ChatCommandDialog, readConversationUsage } from '../ChatCommandDialog'

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
})

const makeTurn = (id: string, role: 'user' | 'assistant', overrides: Partial<ConversationTurnResponse> = {}): ConversationTurnResponse => ({
    id, role, kind: 'message', status: 'complete', content: 'text', timestamp: '2026-12-20T12:00:00Z', ...overrides,
})

function makeRecord(conversationId: string, turns: ConversationTurnResponse[], overrides: Partial<NormalizedConversationRecord> = {}): NormalizedConversationRecord {
    return {
        scope: 'workspace', generation: 'g1', projectPath: '/repo/spark', watermark: '10', resetting: false,
        windowEpoch: 1, olderCursor: null, windowStart: null, pinnedTurnIds: [], rows: {}, streamTextBySegmentId: {},
        revision: '10', settingsRevision: '10', latestRevision: '10', deleted: false,
        conversation_id: conversationId, conversation_handle: 'bright-river', instructions: null,
        project_path: '/repo/spark', chat_mode: 'chat', provider: 'codex', model: 'gpt-5.4', reasoning_effort: 'high',
        title: 'Slash review', created_at: '2026-12-20T11:00:00Z', updated_at: '2026-12-20T12:05:00Z',
        orderedTurnIds: turns.map((turn) => turn.id),
        turnsById: Object.fromEntries(turns.map((turn) => [turn.id, turn])),
        orderedSegmentIdsByTurnId: {}, segmentsById: {},
        flowRunRequestIds: [], flowRunRequestsById: {}, flowLaunchIds: [], flowLaunchesById: {}, runRecoveriesById: {},
        timelineEntryIds: [], timelineEntriesById: {}, timelineEntryIdsByTurnId: {},
        ...overrides,
    }
}

beforeEach(() => {
    useStore.setState({ homeConversationCache: EMPTY_PROJECT_CONVERSATION_CACHE_STATE, homeProjectGitMetadataByPath: {}, projectRegistry: {} })
    resetActiveEnvironmentForTests()
})

afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    useStore.setState({ homeConversationCache: EMPTY_PROJECT_CONVERSATION_CACHE_STATE, homeProjectGitMetadataByPath: {}, projectRegistry: {} })
    resetActiveEnvironmentForTests()
})

describe('readConversationUsage', () => {
    it('reads per-turn flat counts and Codex latest/thread counts without summing Codex totals', () => {
        expect(readConversationUsage([makeTurn('a1', 'assistant', { token_usage: { context: { window_tokens: 200_000 } } })]).latest).toBeNull()

        const flat = readConversationUsage([
            makeTurn('a1', 'assistant', { token_usage: { input_tokens: 1_000, output_tokens: 200, total_tokens: 1_200 } }),
            makeTurn('a2', 'assistant', { token_usage: { input_tokens: 2_000, output_tokens: 500, total_tokens: 2_500 } }),
            makeTurn('a3', 'assistant', {}),
        ])
        expect(flat.latest?.counts).toEqual({ input: 2_000, cached: undefined, output: 500, total: 2_500 })
        expect(flat.loadedFlatTotal).toEqual({ total: 3_700, turns: 2 })

        const codex = readConversationUsage([
            makeTurn('a1', 'assistant', { token_usage: { total: { inputTokens: 10_000, outputTokens: 1_000, totalTokens: 11_000 }, last: { inputTokens: 10_000, outputTokens: 1_000, totalTokens: 11_000 } } }),
            makeTurn('a2', 'assistant', { token_usage: { total: { inputTokens: 25_000, outputTokens: 2_500, totalTokens: 27_500 }, last: { inputTokens: 15_000, outputTokens: 1_500, totalTokens: 16_500 } } }),
        ])
        expect(codex.loadedFlatTotal).toBeNull()
        expect(codex.latest?.threadTotal?.input).toBe(25_000)
        expect(codex.latest?.counts.total).toBe(16_500)
        expect(codex.latest?.threadTotal?.total).toBe(27_500)
    })
})

describe('ChatCommandDialog', () => {
    it('shows glanceable /status with partial history, remote machine, and Escape/Done close', async () => {
        const fetchMock = vi.fn(async () => json({ providers: {}, models: [] }))
        vi.stubGlobal('fetch', fetchMock)
        useStore.setState({
            homeConversationCache: {
                conversationsById: {
                    'c1': makeRecord('c1', [makeTurn('a1', 'assistant', { status: 'streaming', token_usage: { context: { used_tokens: 48_000, window_tokens: 200_000 } } })], {
                        olderCursor: 'older', instructions: 'Check tests.',
                    }),
                },
                summariesByProjectPath: {},
            },
            homeProjectGitMetadataByPath: { '/repo/spark': { branch: 'feature/slash-commands', commit: '1234567890' } },
        })

        const onClose = vi.fn()
        const user = userEvent.setup()
        const { rerender } = render(
            <ChatCommandDialog
                command="status" onClose={onClose} activeProjectLabel="Spark" activeProjectPath="/repo/spark"
                hasOpenChat activeConversationId="c1" activeConversationTitle="Slash review" activeConversationHandle="bright-river"
                inboxPaused activeChatMode="plan" modelSettings={{ provider: 'codex', model: 'gpt-5.4', reasoning_effort: 'high' }}
                modelSettingsSource="conversation" chatModelAvailabilityMessage="Codex needs sign-in."
            />,
        )

        const dialog = screen.getByRole('dialog', { name: 'Chat status' })
        expect(dialog).toHaveAttribute('data-testid', 'chat-command-dialog')
        expect(dialog).toHaveAttribute('data-command', 'status')
        expect(within(dialog).getByText('Running turn')).toBeVisible()
        expect(within(dialog).getByText('Inbox paused')).toBeVisible()
        expect(within(dialog).getByText('Plan mode')).toBeVisible()
        expect(within(dialog).getByText('bright-river')).toBeVisible()
        expect(within(dialog).getByText('Pinned')).toBeVisible()
        expect(within(dialog).getByText('feature/slash-commands · 1234567')).toBeVisible()
        expect(within(dialog).getByTestId('chat-command-history-scope')).toHaveAttribute('data-scope', 'partial')
        expect(fetchMock.mock.calls.some(([url]) => String(url).endsWith('/usage'))).toBe(false)

        await user.click(within(dialog).getByRole('button', { name: 'Done' }))
        await user.keyboard('{Escape}')
        expect(onClose).toHaveBeenCalledTimes(2)

        await switchEnvironment('Laptop')
        rerender(<ChatCommandDialog command="status" onClose={onClose} activeProjectLabel="Spark" activeProjectPath="/repo/spark" hasOpenChat={false} />)
        expect(screen.getByText('Laptop (linked)')).toBeVisible()
    })

    it('shows /context occupancy bar, window-only fallback, and partial history scope', () => {
        useStore.setState({
            homeConversationCache: {
                conversationsById: {
                    'c2': makeRecord('c2', [makeTurn('a1', 'assistant', { token_usage: { context: { used_tokens: 24_000, window_tokens: 1_000_000 } } })], { olderCursor: 'p2' }),
                },
                summariesByProjectPath: {},
            },
        })
        const { rerender } = render(<ChatCommandDialog command="context" onClose={vi.fn()} hasOpenChat activeConversationId="c2" />)
        const dialog = screen.getByRole('dialog', { name: 'Context' })
        expect(within(dialog).getByText('24k / 1M tokens')).toBeVisible()
        expect(within(dialog).getByRole('progressbar', { name: 'Context window usage' })).toHaveAttribute('aria-valuenow', '2')
        expect(within(dialog).getByTestId('chat-command-history-scope')).toHaveAttribute('data-scope', 'partial')

        rerender(<ChatCommandDialog command="context" onClose={vi.fn()} hasOpenChat contextUsage={{ window_tokens: 200_000 }} />)
        expect(screen.getByTestId('chat-context-summary')).toHaveTextContent('200k')
    })

    it('shows /usage loaded token totals and live provider plan limits', async () => {
        const resetsAt = new Date(Date.now() + 2 * 3_600_000).toISOString()
        const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
            const url = String(input)
            if (url.endsWith('/claude/usage')) return json({ windows: [{ label: 'Weekly', used_percent: 42, resets_at: resetsAt }] })
            if (url.endsWith('/codex/usage')) return json({ detail: 'Sign in to Codex.' }, 503)
            if (url.endsWith('/antigravity/usage')) return json({ registered: false, windows: [] })
            return json({})
        })
        vi.stubGlobal('fetch', fetchMock)
        useStore.setState({
            homeConversationCache: {
                conversationsById: {
                    'c3': makeRecord('c3', [
                        makeTurn('a1', 'assistant', { token_usage: { input_tokens: 15_000, output_tokens: 2_500, total_tokens: 17_500 } }),
                        makeTurn('a2', 'assistant', {}),
                    ]),
                },
                summariesByProjectPath: {},
            },
        })

        render(<ChatCommandDialog command="usage" onClose={vi.fn()} hasOpenChat activeConversationId="c3" />)
        const dialog = screen.getByRole('dialog', { name: 'Usage' })
        expect(within(dialog).getByTestId('chat-command-history-scope')).toHaveTextContent('Full loaded history (2 messages).')
        expect(within(dialog).getByTestId('chat-usage-tokens')).toHaveTextContent('Reported assistant turns (1)')
        expect(within(dialog).getByTestId('chat-usage-tokens')).toHaveTextContent(/17\.5k/)
        await vi.waitFor(() => expect(within(dialog).getByTestId('chat-usage-quotas')).toHaveTextContent('Weekly'))
        expect(within(dialog).getByRole('alert')).toHaveTextContent('Sign in to Codex.')
    })

    it('hides pre-reset occupancy after /compact in /context and /status while keeping /usage token records', async () => {
        vi.stubGlobal('fetch', vi.fn(async () => json({ providers: {}, models: [], windows: [] })))
        useStore.setState({
            homeConversationCache: {
                conversationsById: {
                    'c-compact': makeRecord('c-compact', [
                        makeTurn('u1', 'user', { content: '/compact' }),
                        makeTurn('a1', 'assistant', {
                            checkpoint: true,
                            token_usage: {
                                input_tokens: 180_000,
                                output_tokens: 1_200,
                                total_tokens: 181_200,
                                context: { used_tokens: 180_000, window_tokens: 200_000 },
                            },
                        }),
                    ]),
                },
                summariesByProjectPath: {},
            },
        })

        const { rerender } = render(
            <ChatCommandDialog
                command="context"
                onClose={vi.fn()}
                hasOpenChat
                activeConversationId="c-compact"
                contextUsage={{ used_tokens: 180_000, window_tokens: 200_000 }}
            />,
        )
        const contextDialog = screen.getByRole('dialog', { name: 'Context' })
        expect(within(contextDialog).getByText(/Compacted into a checkpoint\. The next turn will start with fresh context/)).toBeVisible()
        expect(within(contextDialog).queryByRole('progressbar')).toBeNull()
        expect(within(contextDialog).queryByText(/180k/)).toBeNull()
        expect(within(contextDialog).queryByText(/\/compact/)).toBeNull()

        rerender(
            <ChatCommandDialog
                command="status"
                onClose={vi.fn()}
                hasOpenChat
                activeConversationId="c-compact"
                contextUsage={{ used_tokens: 180_000, window_tokens: 200_000 }}
            />,
        )
        const statusDialog = screen.getByRole('dialog', { name: 'Chat status' })
        expect(within(statusDialog).getByText('Fresh on next turn (compacted)')).toBeVisible()
        expect(within(statusDialog).queryByText(/180k/)).toBeNull()

        rerender(<ChatCommandDialog command="usage" onClose={vi.fn()} hasOpenChat activeConversationId="c-compact" />)
        const usageDialog = screen.getByRole('dialog', { name: 'Usage' })
        expect(within(usageDialog).getByTestId('chat-command-history-scope')).toHaveTextContent('Full loaded history (2 messages).')
        expect(within(usageDialog).getByTestId('chat-usage-tokens')).toHaveTextContent('Reported assistant turns (1)')
        expect(within(usageDialog).getByTestId('chat-usage-tokens')).toHaveTextContent('181.2k')
    })

    it('lists all bundled skills without leading slashes for /skills', () => {
        render(<ChatCommandDialog command="skills" onClose={vi.fn()} />)
        const dialog = screen.getByRole('dialog', { name: 'Bundled skills' })
        const items = within(within(dialog).getByTestId('chat-skills-list')).getAllByTestId('chat-skill-item')
        expect(items).toHaveLength(bundledSkills.length)
        expect(items.some((el) => el.getAttribute('data-skill') === 'verify')).toBe(true)
    })

    it('opens existing AgentGraph for /agents on solo and new chats and calls onClose on Escape', async () => {
        vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
            const url = String(input)
            if (url.includes('/conversations/peer-links')) return json({ links: [] })
            if (url.includes('/conversation-requests')) return json({ requests: [] })
            if (url.includes('/conversations')) return json({ conversations: [{ conversation_id: 'solo', project_path: '/repo/spark', title: 'Solo chat', revision: '1', created_at: '', updated_at: '' }] })
            return json({})
        }))
        const onClose = vi.fn()
        const { rerender } = render(<ChatCommandDialog command="agents" onClose={onClose} hasOpenChat activeConversationId="solo" />)
        const dialog = screen.getByRole('dialog', { name: 'Agent graph' })
        expect(screen.queryByRole('button', { name: /Agent graph/ })).toBeNull()
        await vi.waitFor(() => expect(within(dialog).getByLabelText('Focus conversation')).toHaveValue('solo'))
        await userEvent.keyboard('{Escape}')
        expect(onClose).toHaveBeenCalledTimes(1)

        rerender(<ChatCommandDialog command="agents" onClose={onClose} hasOpenChat={false} activeConversationId={null} />)
        expect(screen.getByRole('dialog', { name: 'Agent graph' })).toBeVisible()
    })
})
