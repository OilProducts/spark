import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import {
    ATTENTION_CHANGED_EVENT,
    answerUserRequest,
    fetchPendingAttention,
} from '../attentionApi'
import { ApiHttpError } from '../shared'
import { resetActiveEnvironmentForTests } from '@/lib/activeEnvironment'
import { deferred, switchEnvironment } from '@/test/environments'

const json = (payload: unknown, status = 200) =>
    new Response(JSON.stringify(payload), { status, headers: { 'Content-Type': 'application/json' } })

beforeEach(() => {
    resetActiveEnvironmentForTests()
})

afterEach(() => {
    resetActiveEnvironmentForTests()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
})

describe('fetchPendingAttention', () => {
    it('does not treat an incomplete response as an empty Inbox', async () => {
        vi.stubGlobal('fetch', async () => json({}))
        await expect(fetchPendingAttention()).rejects.toThrow(/attention/i)
    })

    it('parses user_request items including optional mission_id and conversation_kind and skips unknown kinds', async () => {
        vi.stubGlobal('fetch', vi.fn(async () => json({
            items: [
                {
                    kind: 'user_request',
                    id: 'request-1',
                    title: 'final-echo',
                    question: 'Should we ship this?',
                    project_path: '/work/app',
                    conversation_id: 'conv-1',
                    conversation_handle: 'final-echo',
                    mission_id: 'mission-1',
                    conversation_kind: 'mission',
                    updated_at: '2026-12-18T10:00:00Z',
                },
                {
                    kind: 'user_request',
                    id: 'request-2',
                    title: 'reviewer',
                    question: 'Check the copy',
                    project_path: '/work/app',
                    conversation_id: 'conv-role',
                    conversation_handle: 'reviewer',
                    conversation_kind: 'role',
                    updated_at: '2026-12-18T10:01:00Z',
                },
                {
                    kind: 'future_unknown_kind',
                    id: 'ignored-1',
                    title: 'Ignored',
                    project_path: '/work/app',
                    updated_at: '2026-12-18T10:02:00Z',
                },
            ],
        })))

        const items = await fetchPendingAttention()
        expect(items).toEqual([
            {
                kind: 'user_request',
                id: 'request-1',
                title: 'final-echo',
                question: 'Should we ship this?',
                flow_name: undefined,
                project_path: '/work/app',
                run_id: undefined,
                mission_id: 'mission-1',
                conversation_id: 'conv-1',
                conversation_handle: 'final-echo',
                conversation_kind: 'mission',
                updated_at: '2026-12-18T10:00:00Z',
            },
            {
                kind: 'user_request',
                id: 'request-2',
                title: 'reviewer',
                question: 'Check the copy',
                flow_name: undefined,
                project_path: '/work/app',
                run_id: undefined,
                mission_id: undefined,
                conversation_id: 'conv-role',
                conversation_handle: 'reviewer',
                conversation_kind: 'role',
                updated_at: '2026-12-18T10:01:00Z',
            },
        ])
    })
})

describe('answerUserRequest', () => {
    it('requires confirmation for this request before clearing the reply', async () => {
        vi.stubGlobal('fetch', async () => json({ id: 'other', status: 'resolved' }))
        await expect(answerUserRequest('request-123', 'Yes')).rejects.toThrow(/confirm/)
    })

    it('posts resolved user payload to conversation-requests/{id} and notifies attention changed in local environment', async () => {
        const fetchMock = vi.fn(async () => json({ id: 'request-123', status: 'resolved', version: 2 }))
        vi.stubGlobal('fetch', fetchMock)
        const changed = vi.fn()
        window.addEventListener(ATTENTION_CHANGED_EVENT, changed)
        try {
            const response = await answerUserRequest('request-123', '  Yes, proceed.  ')
            expect(response).toEqual({ id: 'request-123', status: 'resolved' })
            expect(fetchMock).toHaveBeenCalledTimes(1)
            const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit]
            expect(url).toBe('/workspace/api/conversation-requests/request-123')
            expect(init.method).toBe('POST')
            expect(JSON.parse(String(init.body))).toEqual({
                conversation_handle: 'user',
                status: 'resolved',
                message: 'Yes, proceed.',
            })
            expect(changed).toHaveBeenCalledTimes(1)
        } finally {
            window.removeEventListener(ATTENTION_CHANGED_EVENT, changed)
        }
    })

    it('refuses to answer from a remote environment without sending a request', async () => {
        const fetchMock = vi.fn(async () => json({}))
        vi.stubGlobal('fetch', fetchMock)
        await switchEnvironment('env-remote')
        fetchMock.mockClear()

        await expect(answerUserRequest('request-123', 'Yes')).rejects.toThrow(/local owner/i)
        await expect(answerUserRequest('request-123', 'Yes', 'env-remote')).rejects.toThrow(/local owner/i)
        expect(fetchMock).not.toHaveBeenCalled()
    })

    it('rejects blank answers without sending a request', async () => {
        const fetchMock = vi.fn(async () => json({}))
        vi.stubGlobal('fetch', fetchMock)

        await expect(answerUserRequest('request-123', '   \n  ')).rejects.toThrow(/answer/i)
        expect(fetchMock).not.toHaveBeenCalled()
    })

    it('surfaces ApiHttpError detail on server errors without notifying attention changed', async () => {
        vi.stubGlobal('fetch', vi.fn(async () => json({ error: 'This request is already closed.' }, 409)))
        const changed = vi.fn()
        window.addEventListener(ATTENTION_CHANGED_EVENT, changed)
        try {
            const err = await answerUserRequest('request-123', 'Answer').catch((e: unknown) => e)
            expect(err).toBeInstanceOf(ApiHttpError)
            expect((err as ApiHttpError).status).toBe(409)
            expect((err as ApiHttpError).message).toBe('This request is already closed.')
            expect(changed).not.toHaveBeenCalled()
        } finally {
            window.removeEventListener(ATTENTION_CHANGED_EVENT, changed)
        }
    })

    it('does not notify the active remote environment when a local answer finishes after switching away', async () => {
        const pending = deferred<Response>()
        vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
            if (String(input).includes('/conversation-requests/')) return pending.promise
            return json({
                environment_id: 'env-remote',
                display_name: 'Remote',
                protocol_version: 2,
                ui_api_version: 4,
            })
        }))
        const changed = vi.fn()
        window.addEventListener(ATTENTION_CHANGED_EVENT, changed)
        try {
            const inFlight = answerUserRequest('request-123', 'Still local', null)
            await switchEnvironment('env-remote')
            pending.resolve(json({ id: 'request-123', status: 'resolved' }))
            await expect(inFlight).resolves.toEqual({ id: 'request-123', status: 'resolved' })
            expect(changed).not.toHaveBeenCalled()
        } finally {
            window.removeEventListener(ATTENTION_CHANGED_EVENT, changed)
        }
    })
})
