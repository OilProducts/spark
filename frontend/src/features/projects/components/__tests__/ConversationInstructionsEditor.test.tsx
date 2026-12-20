import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ProjectConversationSurface } from '../ProjectConversationSurface'
import {
    resetConversationInstructionsStateForTests,
    useConversationInstructions,
} from '../../hooks/useConversationInstructions'
import {
    applyConversationBatch,
    applyConversationPage,
    type NormalizedConversationRecord,
} from '../../model/projectsHomeState'
import {
    MAX_CONVERSATION_INSTRUCTIONS_BYTES,
    parseConversationBatchResponse,
    parseConversationPageResponse,
} from '@/lib/api/conversationsApi'
import { resetActiveEnvironmentForTests } from '@/lib/activeEnvironment'
import { useStore } from '@/store'
import { deferred, switchEnvironment } from '@/test/environments'

const json = (payload: unknown, status = 200) =>
    new Response(JSON.stringify(payload), { status, headers: { 'Content-Type': 'application/json' } })

function seedConversation(options: {
    id: string
    revision?: string
    scope?: 'workspace' | 'run_node'
    instructions?: string | null
    deleted?: boolean
}): NormalizedConversationRecord {
    const page = parseConversationPageResponse({
        generation: 'g1',
        watermark: options.revision ?? '3',
        conversation_id: options.id,
        rows: [{
            kind: 'conversation',
            conversation_id: options.id,
            id: options.id,
            revision: options.revision ?? '3',
            deleted: options.deleted ?? false,
            payload: options.deleted ? null : {
                scope: options.scope ?? 'workspace',
                handle: `${options.id}-handle`,
                project_path: '/work/app',
                title: `Chat ${options.id}`,
                created_at: '2026-12-18T10:00:00Z',
                updated_at: '2026-12-18T10:01:00Z',
                preview: null,
                preview_role: null,
                running: false,
                needs_attention: false,
                metadata: {
                    chat_mode: 'chat',
                    ...(options.instructions !== undefined ? { instructions: options.instructions } : {}),
                },
            },
        }],
        turn_ids: [],
        pinned_turn_ids: [],
        pinned_artifact_ids: [],
        older_cursor: null,
    })
    const record = applyConversationPage(undefined, page, 'window', '/work/app', options.scope ?? 'workspace')!
    useStore.getState().commitHomeConversationCache((current) => ({
        ...current,
        conversationsById: {
            ...current.conversationsById,
            [options.id]: record,
        },
    }))
    return record
}

const dummyFollow = {
    ref: { current: null },
    isPinned: true,
    onScroll: () => undefined,
    scrollToBottom: () => undefined,
}

function Harness({ conversationId, unavailable = false }: { conversationId: string | null; unavailable?: boolean }) {
    const record = useStore((state) => (conversationId ? state.homeConversationCache.conversationsById[conversationId] ?? null : null))
    const conversationInstructions = useConversationInstructions(record, unavailable)
    return (
        <ProjectConversationSurface
            activeProjectLabel="app"
            activeProjectPath="/work/app"
            hasOpenChat={Boolean(conversationId)}
            activeConversationId={conversationId}
            activeConversationTitle={record?.title ?? null}
            activeConversationHandle={record?.conversation_handle ?? null}
            activeConversationUpdatedAt={record?.updated_at ?? null}
            conversationInstructions={conversationInstructions}
            activeChatMode="chat"
            hasThinking={false}
            showThinking={false}
            onShowThinkingChange={() => undefined}
            modelSettings={{ provider: null, model: null, reasoning_effort: null }}
            modelDefaultLabel="Workspace default"
            onModelSettingsChange={() => undefined}
            chatModelAvailabilityMessage={null}
            hasRenderableConversationHistory={false}
            follow={dummyFollow}
            isNarrowViewport={false}
            chatDraft=""
            chatSendButtonLabel="Send"
            isChatInputDisabled={false}
            isChatSendDisabled={false}
            panelError={null}
            historyContent={<div />}
            onChatComposerSubmit={() => undefined}
            onChatDraftChange={() => undefined}
        />
    )
}

beforeEach(() => {
    resetActiveEnvironmentForTests()
    resetConversationInstructionsStateForTests()
    useStore.setState(useStore.getInitialState(), true)
})

afterEach(() => {
    resetConversationInstructionsStateForTests()
    resetActiveEnvironmentForTests()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
})

describe('ConversationInstructionsEditor on ordinary local chats', () => {
    it('loads initial instructions from metadata, saves trimmed updates, clears on empty, and updates from live batches', async () => {
        const user = userEvent.setup()
        seedConversation({ id: 'chat-a', instructions: 'Initial rule.' })
        const puts: Array<{ url: string; body: unknown }> = []
        vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
            if (init?.method === 'PUT' && String(input).includes('/instructions')) {
                puts.push({ url: String(input), body: JSON.parse(String(init.body)) })
                return json({ ok: true })
            }
            return json({})
        }))

        render(<Harness conversationId="chat-a" />)
        expect(screen.getByTestId('chat-instructions-indicator')).toBeVisible()

        await user.click(screen.getByTestId('chat-instructions-toggle'))
        const input = screen.getByTestId('chat-instructions-input')
        expect(input).toHaveFocus()
        fireEvent.keyDown(input, { key: 'Escape', isComposing: true })
        expect(input).toHaveFocus()
        expect(input).toHaveValue('Initial rule.')
        expect(screen.getByTestId('chat-instructions-save')).toBeDisabled()

        // Edit with surrounding whitespace; Save trims and persists.
        await user.clear(input)
        await user.type(input, '  Always cite sources.  ')
        expect(screen.getByTestId('chat-instructions-save')).toBeEnabled()
        await user.click(screen.getByTestId('chat-instructions-save'))

        await waitFor(() => expect(puts).toHaveLength(1))
        expect(puts[0]).toEqual({
            url: '/workspace/api/conversations/chat-a/instructions',
            body: { instructions: 'Always cite sources.' },
        })
        await waitFor(() => expect(screen.getByTestId('chat-instructions-input')).toHaveValue('Always cite sources.'))
        expect(screen.getByTestId('chat-instructions-save')).toBeDisabled()

        // Live batch updates instructions when no unsaved draft exists.
        const liveBatch = parseConversationBatchResponse({
            generation: 'g1',
            from_revision: '3',
            watermark: '4',
            rows: [{
                kind: 'conversation',
                conversation_id: 'chat-a',
                id: 'chat-a',
                revision: '4',
                deleted: false,
                payload: {
                    scope: 'workspace',
                    handle: 'chat-a-handle',
                    project_path: '/work/app',
                    title: 'Chat chat-a',
                    created_at: '2026-12-18T10:00:00Z',
                    updated_at: '2026-12-18T10:02:00Z',
                    preview: null,
                    preview_role: null,
                    running: false,
                    needs_attention: false,
                    metadata: { chat_mode: 'chat', instructions: 'Updated from live stream.' },
                },
            }],
        })
        act(() => {
            useStore.getState().commitHomeConversationCache((current) => ({
                ...current,
                conversationsById: {
                    ...current.conversationsById,
                    'chat-a': applyConversationBatch(current.conversationsById['chat-a'], 'chat-a', liveBatch, 'live')!,
                },
            }))
        })
        expect(screen.getByTestId('chat-instructions-input')).toHaveValue('Updated from live stream.')

        // Clear + Save sends empty string to clear pinned instructions.
        await user.click(screen.getByTestId('chat-instructions-clear'))
        expect(screen.getByTestId('chat-instructions-save')).toHaveTextContent('Clear & save')
        await user.click(screen.getByTestId('chat-instructions-save'))
        await waitFor(() => expect(puts).toHaveLength(2))
        expect(puts[1]).toEqual({
            url: '/workspace/api/conversations/chat-a/instructions',
            body: { instructions: '' },
        })
        await waitFor(() => expect(screen.queryByTestId('chat-instructions-indicator')).toBeNull())
    })

    it('preserves draft on error, enforces 32 KiB limit, and avoids cross-chat writes when switching chats', async () => {
        const user = userEvent.setup()
        seedConversation({ id: 'chat-a', instructions: 'Rule A' })
        seedConversation({ id: 'chat-b', instructions: 'Rule B' })

        const puts: Array<{ url: string; body: unknown }> = []
        let nextResponse: () => Promise<Response> | Response = () => json({ error: 'Disk full' }, 500)
        vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
            if (init?.method === 'PUT' && String(input).includes('/instructions')) {
                puts.push({ url: String(input), body: JSON.parse(String(init.body)) })
                return nextResponse()
            }
            return json({})
        }))

        const { rerender } = render(<Harness conversationId="chat-a" />)
        await user.click(screen.getByTestId('chat-instructions-toggle'))
        const inputA = screen.getByTestId('chat-instructions-input')
        await user.clear(inputA)
        await user.type(inputA, 'Draft for A')
        await user.click(screen.getByTestId('chat-instructions-save'))

        // Error preserves draft for chat A.
        expect(await screen.findByTestId('chat-instructions-error')).toHaveTextContent('Disk full')
        expect(screen.getByTestId('chat-instructions-input')).toHaveValue('Draft for A')

        // Switching to chat B collapses panel and shows chat B's own instructions, never chat A's draft/error.
        rerender(<Harness conversationId="chat-b" />)
        expect(screen.queryByTestId('chat-instructions-panel')).toBeNull()
        await user.click(screen.getByTestId('chat-instructions-toggle'))
        expect(screen.getByTestId('chat-instructions-input')).toHaveValue('Rule B')
        expect(screen.queryByTestId('chat-instructions-error')).toBeNull()

        // Switching back to chat A restores chat A's preserved draft and error.
        rerender(<Harness conversationId="chat-a" />)
        await user.click(screen.getByTestId('chat-instructions-toggle'))
        expect(screen.getByTestId('chat-instructions-input')).toHaveValue('Draft for A')
        expect(screen.getByTestId('chat-instructions-error')).toHaveTextContent('Disk full')

        // Starting a save on chat A then switching to chat B writes only to chat A and never touches chat B.
        const inFlight = deferred<Response>()
        nextResponse = () => inFlight.promise
        await user.click(screen.getByTestId('chat-instructions-save'))
        await waitFor(() => expect(puts).toHaveLength(2))
        expect(puts[1].url).toBe('/workspace/api/conversations/chat-a/instructions')

        rerender(<Harness conversationId="chat-b" />)
        await act(async () => {
            inFlight.resolve(json({ ok: true }))
            await Promise.resolve()
        })
        expect(useStore.getState().homeConversationCache.conversationsById['chat-a']?.instructions).toBe('Draft for A')
        expect(useStore.getState().homeConversationCache.conversationsById['chat-b']?.instructions).toBe('Rule B')

        // Over 32 KiB disables Save and shows limit error without sending a request.
        await user.click(screen.getByTestId('chat-instructions-toggle'))
        const inputB = screen.getByTestId('chat-instructions-input')
        const oversized = 'x'.repeat(MAX_CONVERSATION_INSTRUCTIONS_BYTES + 1)
        await user.click(inputB)
        await user.paste(oversized)
        expect(screen.getByTestId('chat-instructions-error')).toHaveTextContent('32 KiB')
        expect(screen.getByTestId('chat-instructions-save')).toBeDisabled()
        expect(puts).toHaveLength(2)
    })

    it('is hidden on linked environments, unsent chats, run nodes, and deleted/unavailable chats', async () => {
        seedConversation({ id: 'chat-ok', revision: '3', scope: 'workspace' })
        seedConversation({ id: 'chat-draft', revision: '0', scope: 'workspace' })
        seedConversation({ id: 'exec:run-1:node:1:0', revision: '2', scope: 'run_node' })
        seedConversation({ id: 'chat-deleted', revision: '4', scope: 'workspace', deleted: true })

        const { rerender } = render(<Harness conversationId="chat-ok" />)
        expect(screen.getByTestId('chat-instructions-toggle')).toBeVisible()

        // Linked environment hides it.
        await switchEnvironment('env-remote')
        expect(screen.queryByTestId('chat-instructions-toggle')).toBeNull()
        await switchEnvironment(null)
        expect(screen.getByTestId('chat-instructions-toggle')).toBeVisible()

        // Unsent new chat (null id or revision 0) hides it.
        rerender(<Harness conversationId={null} />)
        expect(screen.queryByTestId('chat-instructions-toggle')).toBeNull()
        rerender(<Harness conversationId="chat-draft" />)
        expect(screen.queryByTestId('chat-instructions-toggle')).toBeNull()

        // Run node hides it.
        rerender(<Harness conversationId="exec:run-1:node:1:0" />)
        expect(screen.queryByTestId('chat-instructions-toggle')).toBeNull()

        // Deleted or unavailable chat hides it.
        rerender(<Harness conversationId="chat-deleted" />)
        expect(screen.queryByTestId('chat-instructions-toggle')).toBeNull()
        rerender(<Harness conversationId="chat-ok" unavailable />)
        expect(screen.queryByTestId('chat-instructions-toggle')).toBeNull()
    })
})
