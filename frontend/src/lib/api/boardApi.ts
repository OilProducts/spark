import { getActiveEnvironmentId } from '../activeEnvironment'
import { fetchWorkspaceJsonValidated } from './apiClient'
import { ApiHttpError, ApiSchemaError, expectObjectRecord, expectString } from './shared'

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

export type Host = { environment_id: string; project_path: string }
export type BoardAccess = {
    project: string
    environmentId: string | null
    binding: Host | null
    key: string | null
    canPost: boolean
}

function access(value: unknown, project: string, environmentId: string | null): BoardAccess {
    const row = expectObjectRecord(value, endpoint)
    const host = row.binding === null ? null : expectObjectRecord(row.binding, endpoint)
    const binding = host && {
        environment_id: expectString(host.environment_id, endpoint, 'environment_id'),
        project_path: expectString(host.project_path, endpoint, 'project_path'),
    }
    const key = expectString(row.board_key, endpoint, 'board_key')
    if (!key || typeof row.can_post !== 'boolean' || (binding && (!binding.environment_id || !binding.project_path))) {
        throw new ApiSchemaError(endpoint, 'Invalid board binding.')
    }
    return { project, environmentId, key, binding, canPost: row.can_post && !(environmentId && binding) }
}

export async function getBinding(project: string, environmentId: string | null) {
    try {
        return await fetchWorkspaceJsonValidated(`/board/binding?${query(project)}`, { cache: 'no-store' }, endpoint,
            value => access(value, project, environmentId), environmentId)
    } catch (error) {
        // A pre-binding peer can parse "binding" as an invalid numeric topic ID.
        if (environmentId && error instanceof ApiHttpError && [400, 404].includes(error.status)) {
            return { project, environmentId, binding: null, key: null, canPost: false }
        }
        throw error
    }
}

export async function changeBinding(board: BoardAccess, host: Host | null) {
    if (board.environmentId !== null || getActiveEnvironmentId() !== null || !board.key) {
        throw new Error('Only the local owner can join or leave a board.')
    }
    if (Boolean(board.binding) === Boolean(host)) throw new Error('Refresh to check the current board.')
    const params = query(board.project)
    params.set('board_key', board.key)
    return fetchWorkspaceJsonValidated(host ? '/board/binding' : `/board/binding?${params}`, host ? {
        method: 'PUT', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ project_path: board.project, environment: host.environment_id, project: host.project_path }),
    } : { method: 'DELETE' }, endpoint, value => access(value, board.project, null), null)
}

function checkPage(page: Record<string, unknown>, board: BoardAccess) {
    if (board.key === null && board.environmentId && page.board_key === undefined) return
    const current = access(page, board.project, board.environmentId)
    if (current.key !== board.key || current.canPost !== board.canPost ||
        current.binding?.environment_id !== board.binding?.environment_id || current.binding?.project_path !== board.binding?.project_path) {
        throw new Error('The board changed. Refresh before continuing.')
    }
}

export function listTopics(board: BoardAccess, search: string, before?: number) {
    const params = query(board.project, before)
    if (search) params.set('q', search)
    return fetchWorkspaceJsonValidated(`/board?${params}`, { cache: 'no-store' }, endpoint, value => {
        const page = expectObjectRecord(value, endpoint)
        checkPage(page, board)
        if (!Array.isArray(page.topics) || typeof page.has_more !== 'boolean') throw new ApiSchemaError(endpoint, 'Invalid topic list.')
        return { topics: page.topics.map(topic), more: page.has_more }
    }, board.environmentId)
}

export function readTopic(board: BoardAccess, id: number, before?: number) {
    return fetchWorkspaceJsonValidated(`/board/${integer(id)}?${query(board.project, before)}`, { cache: 'no-store' }, endpoint, value => {
        const page = expectObjectRecord(value, endpoint)
        checkPage(page, board)
        const summary = topic(page.topic)
        if (summary.id !== id || !Array.isArray(page.replies) || typeof page.has_more !== 'boolean') {
            throw new ApiSchemaError(endpoint, 'Invalid board topic.')
        }
        const replies = page.replies.map(item => {
            const row = expectObjectRecord(item, endpoint)
            return { ...post(row), message: expectString(row.message, endpoint, 'message') }
        })
        return { topic: summary, message: expectString(page.message, endpoint, 'message'), replies, more: page.has_more }
    }, board.environmentId)
}

export async function publish(board: BoardAccess, target: number | string, message: string, clientPostId: string) {
    if (!board.canPost || !board.key || board.environmentId !== getActiveEnvironmentId()) {
        throw new Error('This board is read-only or the machine changed. Refresh before posting.')
    }
    const reply = typeof target === 'number'
    return fetchWorkspaceJsonValidated(reply ? `/board/${integer(target)}/replies` : '/board', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ project_path: board.project, board_key: board.key, client_post_id: clientPostId, subject: reply ? undefined : target, message }),
    }, endpoint, value => {
        const result = expectObjectRecord(value, endpoint)
        const errors = reply ? result.notification_errors : []
        if (!Array.isArray(errors) || !errors.every(item => typeof item === 'string')) {
            throw new ApiSchemaError(endpoint, 'Could not confirm notifications. Refresh to check your reply.')
        }
        return { id: integer(result.id), errors: errors as string[] }
    }, board.environmentId)
}
