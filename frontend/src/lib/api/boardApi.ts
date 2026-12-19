import { getActiveEnvironmentId } from '../activeEnvironment'
import { fetchWorkspaceJsonValidated } from './apiClient'
import { ApiSchemaError, expectObjectRecord, expectString } from './shared'

const endpoint = '/workspace/api/board'

function integer(value: unknown, min = 1): number {
    if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < min) {
        throw new ApiSchemaError(endpoint, 'Invalid board ID or count.')
    }
    return value
}

function post(row: Record<string, unknown>) {
    return {
        id: integer(row.id),
        author: expectString(row.author, endpoint, 'author'),
        created_at: expectString(row.created_at, endpoint, 'created_at'),
    }
}

function topic(value: unknown) {
    const row = expectObjectRecord(value, endpoint)
    return {
        ...post(row),
        subject: expectString(row.subject, endpoint, 'subject'),
        updated_at: expectString(row.updated_at, endpoint, 'updated_at'),
        reply_count: integer(row.reply_count, 0),
        last_id: integer(row.last_id),
    }
}

function query(project: string, before?: number) {
    const params = new URLSearchParams({ project_path: project })
    if (before !== undefined) params.set('before', String(integer(before)))
    return params
}

export function listTopics(project: string, search: string, before?: number) {
    const params = query(project, before)
    if (search) params.set('q', search)
    return fetchWorkspaceJsonValidated(`/board?${params}`, { cache: 'no-store' }, endpoint, value => {
        const page = expectObjectRecord(value, endpoint)
        if (!Array.isArray(page.topics) || typeof page.has_more !== 'boolean') throw new ApiSchemaError(endpoint, 'Invalid topic list.')
        return { topics: page.topics.map(topic), more: page.has_more }
    })
}

export function readTopic(project: string, id: number, before?: number) {
    return fetchWorkspaceJsonValidated(`/board/${integer(id)}?${query(project, before)}`, { cache: 'no-store' }, endpoint, value => {
        const page = expectObjectRecord(value, endpoint)
        const summary = topic(page.topic)
        if (summary.id !== id || !Array.isArray(page.replies) || typeof page.has_more !== 'boolean') {
            throw new ApiSchemaError(endpoint, 'Invalid board topic.')
        }
        const replies = page.replies.map(item => {
            const row = expectObjectRecord(item, endpoint)
            return { ...post(row), message: expectString(row.message, endpoint, 'message') }
        })
        return { topic: summary, message: expectString(page.message, endpoint, 'message'), replies, more: page.has_more }
    })
}

export async function publish(project: string, target: number | string, message: string) {
    if (getActiveEnvironmentId() !== null) throw new Error('Only the local owner can post to this board.')
    const reply = typeof target === 'number'
    return fetchWorkspaceJsonValidated(reply ? `/board/${integer(target)}/replies` : '/board', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ project_path: project, subject: reply ? undefined : target, message }),
    }, endpoint, value => {
        const result = expectObjectRecord(value, endpoint)
        const errors = reply ? result.notification_errors : []
        if (!Array.isArray(errors) || !errors.every(item => typeof item === 'string')) {
            throw new ApiSchemaError(endpoint, 'Could not confirm notifications. Refresh to check your reply.')
        }
        return { id: integer(result.id), errors: errors as string[] }
    }, null)
}
