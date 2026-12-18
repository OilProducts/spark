import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import {
    MAX_CONVERSATION_INSTRUCTIONS_BYTES,
    parseConversationBatchResponse,
    parseConversationPageResponse,
    updateConversationInstructionsValidated,
} from '../conversationsApi'
import { ApiHttpError } from '../shared'
import { resetActiveEnvironmentForTests } from '@/lib/activeEnvironment'
import { switchEnvironment } from '@/test/environments'

const json = (payload: unknown, status = 200) =>
    new Response(JSON.stringify(payload), { status, headers: { 'Content-Type': 'application/json' } })

const conversationWireRow = (instructions?: string | null, revision = '5') => ({
    kind: 'conversation',
    conversation_id: 'conv-1',
    id: 'conv-1',
    revision,
    deleted: false,
    payload: {
        scope: 'workspace',
        handle: 'calm-river',
        project_path: '/work/app',
        title: 'Pinned chat',
        created_at: '2026-12-18T10:00:00Z',
        updated_at: '2026-12-18T10:01:00Z',
        preview: null,
        preview_role: null,
        running: false,
        needs_attention: false,
        launched_run_ids: [],
        metadata: {
            chat_mode: 'chat',
            ...(instructions !== undefined ? { instructions } : {}),
        },
    },
})

beforeEach(() => {
    resetActiveEnvironmentForTests()
})

afterEach(() => {
    resetActiveEnvironmentForTests()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
})

describe('conversation instructions wire contract', () => {
    it('reads optional metadata.instructions from detail pages and live batches', () => {
        const page = parseConversationPageResponse({
            generation: 'g1',
            watermark: '5',
            conversation_id: 'conv-1',
            rows: [conversationWireRow('Always reply concisely.')],
            turn_ids: [],
            pinned_turn_ids: [],
            pinned_artifact_ids: [],
            older_cursor: null,
        })
        expect(page.rows[0]?.kind === 'conversation' && page.rows[0].payload?.instructions).toBe('Always reply concisely.')

        const clearedBatch = parseConversationBatchResponse({
            generation: 'g1',
            from_revision: '5',
            watermark: '6',
            rows: [conversationWireRow(undefined, '6')],
        })
        expect(clearedBatch.rows[0]?.kind === 'conversation' && clearedBatch.rows[0].payload?.instructions).toBeNull()
    })

    it('PUTs trimmed instructions (empty clears) for LocalOwner and validates {ok:true}', async () => {
        const fetchMock = vi.fn(async () => json({ ok: true }))
        vi.stubGlobal('fetch', fetchMock)

        await expect(updateConversationInstructionsValidated('conv 1', '  Keep answers brief. \n ')).resolves.toEqual({ ok: true })
        expect(fetchMock).toHaveBeenLastCalledWith(
            '/workspace/api/conversations/conv%201/instructions',
            expect.objectContaining({
                method: 'PUT',
                body: JSON.stringify({ instructions: 'Keep answers brief.' }),
            }),
        )

        await expect(updateConversationInstructionsValidated('conv-1', '   \n\t  ')).resolves.toEqual({ ok: true })
        expect(fetchMock).toHaveBeenLastCalledWith(
            '/workspace/api/conversations/conv-1/instructions',
            expect.objectContaining({
                method: 'PUT',
                body: JSON.stringify({ instructions: '' }),
            }),
        )

        vi.stubGlobal('fetch', vi.fn(async () => json({ ok: false })))
        await expect(updateConversationInstructionsValidated('conv-1', 'hello')).rejects.toMatchObject({ name: 'ApiSchemaError' })
    })

    it('rejects instructions over 32 KiB UTF-8 bytes without sending a request', async () => {
        const fetchMock = vi.fn(async () => json({ ok: true }))
        vi.stubGlobal('fetch', fetchMock)

        // Exact 32 KiB ASCII succeeds.
        const exactAscii = 'a'.repeat(MAX_CONVERSATION_INSTRUCTIONS_BYTES)
        await expect(updateConversationInstructionsValidated('conv-1', `  ${exactAscii}  `)).resolves.toEqual({ ok: true })
        expect(fetchMock).toHaveBeenCalledTimes(1)

        // Over 32 KiB via multibyte UTF-8 characters fails client-side before fetch.
        fetchMock.mockClear()
        const overUtf8 = 'é'.repeat(MAX_CONVERSATION_INSTRUCTIONS_BYTES / 2 + 1)
        await expect(updateConversationInstructionsValidated('conv-1', overUtf8)).rejects.toThrow(/32 KiB/i)
        expect(fetchMock).not.toHaveBeenCalled()
    })

    it('refuses remote environments (LocalOwner only) and surfaces HTTP errors', async () => {
        const fetchMock = vi.fn(async () => json({ error: 'The chat has not started yet.' }, 409))
        vi.stubGlobal('fetch', fetchMock)

        const err = await updateConversationInstructionsValidated('conv-1', 'Stay focused').catch((e: unknown) => e)
        expect(err).toBeInstanceOf(ApiHttpError)
        expect((err as ApiHttpError).status).toBe(409)
        expect((err as ApiHttpError).message).toBe('The chat has not started yet.')

        await switchEnvironment('env-remote')
        fetchMock.mockClear()
        await expect(updateConversationInstructionsValidated('conv-1', 'Stay focused')).rejects.toThrow(/local owner/i)
        await expect(updateConversationInstructionsValidated('conv-1', 'Stay focused', 'env-remote')).rejects.toThrow(/local owner/i)
        expect(fetchMock).not.toHaveBeenCalled()
    })
})
