import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { DialogProvider } from '@/components/app/dialog-controller'
import { publish } from '@/lib/api/boardApi'
import { useStore } from '@/store'
import { deferred, switchEnvironment } from '@/test/environments'
import BoardPanel from '../BoardPanel'

const project = '/papers & maps'
const topic = {
    id: 2, subject: 'Gallery layout', author: 'curator', created_at: '2026-12-19T19:00:00Z',
    updated_at: '2026-12-19T20:00:00Z', reply_count: 2, last_id: 14,
}
const reply = (id: number, message: string) => ({ id, message, author: 'artist', created_at: topic.updated_at })
const page = { topics: [topic], has_more: false }
const thread = { topic, message: 'Which wall?', replies: [reply(14, 'The east wall')], has_more: false }
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status })
const fetch = vi.fn<typeof globalThis.fetch>()
const show = () => render(<DialogProvider><BoardPanel /></DialogProvider>)
const button = (name: string | RegExp) => screen.findByRole('button', { name })
const path = '/workspace/api/board'
const params = '?project_path=%2Fpapers+%26+maps'

beforeEach(() => {
    fetch.mockReset()
    vi.stubGlobal('fetch', fetch)
    useStore.setState(useStore.getInitialState(), true)
    useStore.getState().hydrateProjectRegistry([project, '/music'].map(directoryPath => ({ directoryPath, isFavorite: false, lastAccessedAt: null })))
    useStore.setState({ viewMode: 'board', activeProjectPath: project })
})

afterEach(() => { vi.unstubAllGlobals() })

it('pages by last activity, then prepends earlier replies in order using the oldest reply ID', async () => {
    fetch.mockResolvedValueOnce(json({ ...page, has_more: true }))
        .mockResolvedValueOnce(json({ topics: [{ ...topic, id: 1, subject: 'Labels', last_id: 4 }], has_more: false }))
        .mockResolvedValueOnce(json({ ...thread, has_more: true }))
        .mockResolvedValueOnce(json({ ...thread, replies: [reply(7, 'Try the north wall')] }))
    show()
    fireEvent.click(await button('Older topics'))
    expect(await button(/Labels/)).toBeVisible()
    expect(fetch.mock.calls[1][0]).toBe(path + params + '&before=14')
    fireEvent.click(await button(/Gallery layout/))
    fireEvent.click(await button('Earlier replies'))
    await screen.findByText('Try the north wall')
    expect(screen.getAllByRole('article').map(article => within(article).getByRole('paragraph').textContent))
        .toEqual(['Which wall?', 'Try the north wall', 'The east wall'])
    expect(fetch.mock.calls[3][0]).toBe(path + '/2' + params + '&before=14')
})

it('searches literally and ignores a late search response after choosing another project', async () => {
    const late = deferred<Response>()
    fetch.mockResolvedValueOnce(json(page)).mockReturnValueOnce(late.promise).mockResolvedValueOnce(json({ topics: [], has_more: false }))
    show()
    await button(/Gallery layout/)
    fireEvent.change(screen.getByRole('searchbox'), { target: { value: '50% & _' } })
    fireEvent.click(await button('Search'))
    expect(fetch.mock.calls[1][0]).toBe(path + params + '&q=50%25+%26+_')
    fireEvent.change(screen.getByLabelText('Project'), { target: { value: '/music' } })
    await screen.findByText('No topics yet.')
    await act(async () => late.resolve(json(page)))
    expect(screen.queryByText(topic.subject)).toBeNull()
    expect(fetch.mock.calls[2][0]).toBe(path + '?project_path=%2Fmusic')
    expect(useStore.getState().activeProjectPath).toBe(project)
})

it('keeps failed drafts, checks UTF-8 limits and asks before losing a draft', async () => {
    const user = userEvent.setup()
    fetch.mockResolvedValueOnce(json(page)).mockResolvedValueOnce(json({ detail: 'Posting unavailable' }, 403))
    show()
    await user.click(await button('New topic'))
    const input = screen.getByLabelText('Message')
    const subject = screen.getByLabelText('Subject')
    fireEvent.change(subject, { target: { value: '🌻'.repeat(160) } })
    fireEvent.change(input, { target: { value: '🌻'.repeat(4097) } })
    expect(await button('Post topic')).toBeDisabled()
    fireEvent.change(input, { target: { value: 'Pick a colour' } })
    await user.click(await button('Post topic'))
    expect(await screen.findByRole('alert')).toHaveTextContent('Posting unavailable')
    expect(input).toHaveValue('Pick a colour')
    act(() => useStore.getState().setViewMode('home'))
    await user.click(await button('Keep editing'))
    expect(useStore.getState().viewMode).toBe('board')
    await user.click(await button(/Gallery layout/))
    expect(await screen.findByRole('alertdialog')).toHaveTextContent('Discard unsaved board message?')
})

it('treats a notification error as a saved reply and refreshes the thread', async () => {
    fetch.mockImplementation(async (input, init) => {
        if (init?.method === 'POST') return json({ id: 16, notification_errors: ['Gallery closed'] })
        return json(String(input).includes('/board/2?') ? thread : page)
    })
    show()
    fireEvent.click(await button(/Gallery layout/))
    const input = await screen.findByLabelText('Reply')
    fireEvent.change(input, { target: { value: 'Yes' } })
    fireEvent.click(await button('Post reply'))
    expect(await screen.findByRole('alert')).toHaveTextContent('Reply posted. Some notifications failed. Gallery closed')
    expect(input).toHaveValue('')
    expect(fetch.mock.calls[2][0]).toBe(path + '/2/replies')
    expect(JSON.parse(String(fetch.mock.calls[2][1]?.body))).toEqual({ project_path: project, message: 'Yes' })
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(5))
})

it('shows schema failures and lets the reader retry instead of reporting an empty board', async () => {
    fetch.mockResolvedValueOnce(json({ ...page, topics: [{ ...topic, id: 0 }] })).mockResolvedValueOnce(json(page))
    show()
    expect(await screen.findByRole('alert')).toHaveTextContent('Invalid board ID')
    fireEvent.click(await button('Refresh board'))
    expect(await button(/Gallery layout/)).toBeVisible()
})

it('routes linked board reads through the proxy and blocks writes in both UI and API', async () => {
    await switchEnvironment('env-r')
    try {
        fetch.mockResolvedValueOnce(json(page)).mockResolvedValueOnce(json(thread))
        const { unmount } = show()
        fireEvent.click(await button(/Gallery layout/))
        expect(await screen.findByText('Which wall?')).toBeVisible()
        expect(screen.getByText(/Read-only on linked machines/)).toBeVisible()
        expect(screen.queryByRole('button', { name: /New topic|Post reply/ })).toBeNull()
        await expect(publish(project, 2, 'test')).rejects.toThrow('local owner')
        expect(fetch.mock.calls.map(([url]) => url)).toEqual([path + params, path + '/2' + params].map(url => '/workspace/api/environments/links/env-r/proxy' + url))
        unmount()
    } finally {
        await switchEnvironment(null)
    }
})

it('posts to the chosen project, prevents a second submission and opens the saved topic', async () => {
    const pending = deferred<Response>()
    fetch.mockImplementation(async (url, init) => {
        if (init?.method === 'POST') return pending.promise
        return json(String(url).includes('/board/2?') ? thread : { topics: [], has_more: false })
    })
    show()
    fireEvent.click(await button('New topic'))
    fireEvent.change(screen.getByLabelText('Subject'), { target: { value: topic.subject } })
    fireEvent.change(screen.getByLabelText('Message'), { target: { value: thread.message } })
    act(() => useStore.getState().setActiveProjectPath('/music'))
    const post = await button('Post topic')
    fireEvent.click(post)
    expect(post).toBeDisabled()
    act(() => useStore.getState().setViewMode('settings'))
    expect(useStore.getState().viewMode).toBe('board')
    expect(fetch.mock.calls[1][0]).toBe(path)
    expect(JSON.parse(String(fetch.mock.calls[1][1]?.body))).toEqual({ project_path: project, subject: topic.subject, message: thread.message })
    await act(async () => pending.resolve(json({ id: 2 })))
    expect(await screen.findByRole('heading', { name: topic.subject })).toBeVisible()
})
