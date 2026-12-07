import { createElement } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { act, render } from '@testing-library/react'

import { useStore } from '@/store'
import { HomeSessionController } from '@/app/AppSessionControllers'
import {
    applyConversationPageToCache,
    applySummaryBatchToCache,
    applySummarySnapshotToCache,
} from '@/features/projects/model/projectsHomeState'
import {
    parseConversationBatchResponse,
    parseConversationPageResponse,
    parseConversationSummarySnapshotResponse,
} from '@/lib/api/workspaceApi'
import { conversationBatch, conversationPage, conversationRow, summarySnapshot } from '@/test/conversationWire'

const summary = (id: string, title: string, revision: number, project_path = '/tmp/project') => ({
    conversation_id: id,
    conversation_handle: null,
    project_path,
    title,
    created_at: '2026-09-28T10:00:00Z',
    updated_at: '2026-09-28T10:00:00Z',
    revision,
    last_message_preview: null,
})

// A live summary change for one conversation, as `conversations.changes` carries it.
const upsertSummary = (entry: ReturnType<typeof summary>) => useStore.getState().commitHomeConversationCache((cache) => (
    applySummaryBatchToCache(cache, parseConversationBatchResponse(conversationBatch([conversationRow(entry)])))
))

describe('summary changes in the home conversation cache', () => {
    beforeEach(() => {
        useStore.setState({ homeConversationCache: { conversationsById: {}, summariesByProjectPath: {} } })
        useStore.getState().commitHomeConversationCache((cache) => applySummarySnapshotToCache(
            cache,
            parseConversationSummarySnapshotResponse(summarySnapshot([
                summary('a', 'first message snippet', 2),
                summary('b', 'other thread', 5),
            ], { project_path: '/tmp/project' })),
            'http',
        ))
    })

    const titles = () => useStore.getState().homeConversationCache.summariesByProjectPath['/tmp/project']
        .map((entry) => [entry.conversation_id, entry.title])

    it('updates a loaded thread list, including threads not being viewed', () => {
        upsertSummary(summary('a', 'Generated title', 3))
        expect(titles()).toContainEqual(['a', 'Generated title'])
        expect(titles()).toContainEqual(['b', 'other thread'])
    })

    it('ignores older revisions', () => {
        upsertSummary(summary('b', 'stale', 4))
        expect(titles()).toContainEqual(['b', 'other thread'])
    })

    it('starts a list for a project whose list is not loaded yet', () => {
        upsertSummary(summary('c', 'elsewhere', 1, '/tmp/other'))
        const list = useStore.getState().homeConversationCache.summariesByProjectPath['/tmp/other']
        expect(list).toHaveLength(1)
        expect(list[0]).toMatchObject({ ...summary('c', 'elsewhere', 1, '/tmp/other'), revision: '1', last_message_preview: undefined })
    })

    it('keeps run_node conversations for unregistered directories intact across HomeSessionController pruning and removeHomeProjectSession', () => {
        vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ branch: null, commit: null }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
        })))
        try {
            const unregisteredPath = '/tmp/unregistered-run-workdir'
            const runNodeId = 'exec:run-1:implement:1:0'
            useStore.setState(useStore.getInitialState(), true)
            useStore.getState().registerProject('/tmp/registered')
            useStore.getState().setHomeThreadSummariesStatus('/tmp/registered', 'ready')
            useStore.getState().commitHomeConversationCache((cache) => {
                const withRunNode = applyConversationPageToCache(
                    cache,
                    parseConversationPageResponse(conversationPage({
                        conversation_id: runNodeId,
                        project_path: unregisteredPath,
                        scope: 'run_node',
                        revision: 2,
                        turns: [],
                        segments: [],
                    })),
                    'window',
                    unregisteredPath,
                    'run_node',
                )
                return applyConversationPageToCache(
                    withRunNode,
                    parseConversationPageResponse(conversationPage({
                        conversation_id: 'stale-workspace-chat',
                        project_path: unregisteredPath,
                        scope: 'workspace',
                        revision: 2,
                        turns: [],
                        segments: [],
                    })),
                    'window',
                    unregisteredPath,
                )
            })

            // HomeSessionController prunes unregistered workspace chats without pruning run_node records.
            const view = render(createElement(HomeSessionController))
            act(() => {
                useStore.getState().removeHomeProjectSession(unregisteredPath)
            })
            view.unmount()

            const cache = useStore.getState().homeConversationCache
            expect(cache.conversationsById['stale-workspace-chat']).toBeUndefined()
            expect(cache.conversationsById[runNodeId]).toBeDefined()
            expect(cache.conversationsById[runNodeId]?.scope).toBe('run_node')
            expect(cache.summariesByProjectPath[unregisteredPath]).toBeUndefined()
        } finally {
            vi.unstubAllGlobals()
        }
    })
})
