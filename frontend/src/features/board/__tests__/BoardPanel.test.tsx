import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { DialogProvider } from '@/components/app/dialog-controller'
import * as environment from '@/lib/activeEnvironment'
import { getBinding, publish } from '@/lib/api/boardApi'
import { useStore } from '@/store'
import { deferred, switchEnvironment } from '@/test/environments'
import BoardPanel from '../BoardPanel'

const project = '/papers & maps'
const topic = {
    id: 2, subject: 'Gallery layout', author: 'curator', created_at: '2026-12-19T19:00:00Z',
    updated_at: '2026-12-19T20:00:00Z', reply_count: 2, last_id: 14,
}
const reply = (id: number, message: string) => ({ id, message, author: 'artist', created_at: topic.updated_at })
const access = { binding: null, board_key: 'local', can_post: true }
const joined = { ...access, binding: { environment_id: 'env-r', project_path: '/studio' }, board_key: 'remote' }
const page = { ...access, topics: [topic], has_more: false }
const thread = { ...access, topic, message: 'Which wall?', replies: [reply(14, 'The east wall')], has_more: false }
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status })
const fetch = vi.fn<typeof globalThis.fetch>()
const bindingFetch = vi.fn<typeof globalThis.fetch>()
const show = () => render(<DialogProvider><BoardPanel /></DialogProvider>)
const button = (name: string | RegExp) => screen.findByRole('button', { name })
const path = '/workspace/api/board'
const params = '?project_path=%2Fpapers+%26+maps'

beforeEach(() => {
    fetch.mockReset()
    bindingFetch.mockReset().mockImplementation(async () => json(access))
    vi.stubGlobal('fetch', (input: RequestInfo | URL, init?: RequestInit) =>
        String(input).includes('/board/binding') ? bindingFetch(input, init) : fetch(input, init))
    useStore.setState(useStore.getInitialState(), true)
    useStore.getState().hydrateProjectRegistry([project, '/music'].map(directoryPath => ({ directoryPath, isFavorite: false, lastAccessedAt: null })))
    useStore.setState({ viewMode: 'board', activeProjectPath: project })
})

afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals() })

it('pages by last activity, then prepends earlier replies in order using the oldest reply ID', async () => {
    fetch.mockResolvedValueOnce(json({ ...page, has_more: true }))
        .mockResolvedValueOnce(json({ ...access, topics: [{ ...topic, id: 1, subject: 'Labels', last_id: 4 }], has_more: false }))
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
    fetch.mockResolvedValueOnce(json(page)).mockReturnValueOnce(late.promise).mockResolvedValueOnce(json({ ...access, topics: [], has_more: false }))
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
    expect(JSON.parse(String(fetch.mock.calls[2][1]?.body))).toEqual({ project_path: project, board_key: access.board_key, client_post_id: expect.any(String), message: 'Yes' })
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(5))
})

it('shows schema failures and lets the reader retry instead of reporting an empty board', async () => {
    fetch.mockResolvedValueOnce(json({ ...page, topics: [{ ...topic, id: 0 }] })).mockResolvedValueOnce(json(page))
    show()
    expect(await screen.findByRole('alert')).toHaveTextContent('Invalid board ID')
    fireEvent.click(await button('Refresh board'))
    expect(await button(/Gallery layout/)).toBeVisible()
})

it.each([400, 404])('keeps older linked boards browsable but read-only when binding returns %i', async status => {
    await switchEnvironment('env-r')
    try {
        bindingFetch.mockImplementation(async () => json({}, status))
        fetch.mockResolvedValueOnce(json({ topics: [topic], has_more: false }))
            .mockResolvedValueOnce(json({ topic, message: thread.message, replies: [], has_more: false }))
        const { unmount } = show()
        fireEvent.click(await button(/Gallery layout/))
        expect(await screen.findByText('Which wall?')).toBeVisible()
        expect(screen.getByText(/Read-only on this older machine/)).toBeVisible()
        expect(screen.queryByRole('button', { name: /New topic|Post reply/ })).toBeNull()
        await expect(publish(await getBinding(project, 'env-r'), 2, 'test', 'id')).rejects.toThrow('read-only')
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
        return json(String(url).includes('/board/2?') ? thread : { ...access, topics: [], has_more: false })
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
    expect(JSON.parse(String(fetch.mock.calls[1][1]?.body))).toEqual({ project_path: project, board_key: access.board_key, client_post_id: expect.any(String), subject: topic.subject, message: thread.message })
    await act(async () => pending.resolve(json({ id: 2 })))
    expect(await screen.findByRole('heading', { name: topic.subject })).toBeVisible()
})

it('joins a linked project, reports an offline host, then leaves without moving local topics', async () => {
    const user = userEvent.setup()
    vi.spyOn(environment, 'useActiveEnvironment').mockReturnValue({
        ...environment.getActiveEnvironmentState(),
        links: [{ environment_id: 'env-r', label: 'Studio', origin: 'https://studio', created_at: topic.created_at }],
    })
    bindingFetch.mockResolvedValueOnce(json(access)).mockResolvedValueOnce(json(joined))
    fetch.mockResolvedValueOnce(json({ ...page, topics: [{ ...topic, author: 'artist@env-r' }] }))
        .mockResolvedValueOnce(json({ detail: 'Host unavailable' }, 503))
        .mockResolvedValueOnce(json(page))
    show()
    expect(await screen.findByTitle('artist@env-r')).toHaveTextContent('artist@Studio')
    await user.click(await button('Join shared board'))
    await user.selectOptions(screen.getByLabelText('Host machine'), 'env-r')
    fireEvent.change(screen.getByLabelText('Host project'), { target: { value: 'Gallery' } })
    await user.click(await button('Join board'))
    expect(await screen.findByRole('alert')).toHaveTextContent('Host unavailable')
    expect(screen.getByTestId('board-host')).toHaveTextContent('Hosted by Studio · /studio')
    expect(screen.queryByText(topic.subject)).toBeNull()
    expect(bindingFetch.mock.calls[1]).toMatchObject([path + '/binding', { method: 'PUT' }])
    expect(JSON.parse(String(bindingFetch.mock.calls[1][1]?.body))).toEqual({ project_path: project, environment: 'env-r', project: 'Gallery' })
    await user.click(await button('Leave shared board'))
    await user.click(await button('Leave board'))
    expect(await button(/Gallery layout/)).toBeVisible()
    expect(bindingFetch.mock.calls[2]).toMatchObject([path + '/binding' + params + '&board_key=remote', { method: 'DELETE' }])
})

it('posts to a directly linked board via the proxy and rejects a stale form after switching back', async () => {
    await switchEnvironment('env-r')
    try {
        const proxy = '/workspace/api/environments/links/env-r/proxy' + path
        const linked = { ...access, board_key: 'hosted' }
        bindingFetch.mockImplementation(async () => json(linked))
        fetch.mockImplementation(async (url, init) => {
            if (init?.method === 'POST') return json({ id: 18, notification_errors: [] })
            return json(String(url).includes('/board/2?') ? { ...thread, ...linked } :
                { ...page, ...linked, topics: [{ ...topic, author: 'curator@env-r' }] })
        })
        const board = await getBinding(project, 'env-r')
        const { unmount } = show()
        fireEvent.click(await button(/Gallery layout/))
        expect(screen.getByTitle('curator@env-r')).toHaveTextContent('curator@env-r')
        fireEvent.change(await screen.findByLabelText('Reply'), { target: { value: 'South wall' } })
        expect(screen.queryByText(/To follow replies|Join shared board/)).toBeNull()
        fireEvent.click(await button('Post reply'))
        await waitFor(() => expect(screen.getByLabelText('Reply')).toHaveValue(''))
        expect(fetch.mock.calls[2][0]).toBe(proxy + '/2/replies')
        expect(JSON.parse(String(fetch.mock.calls[2][1]?.body))).toMatchObject({ board_key: 'hosted', project_path: project })
        unmount()
        await switchEnvironment(null)
        await expect(publish(board, 'Other', 'Hello', 'id')).rejects.toThrow('machine changed')
        expect(fetch.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(1)
    } finally {
        await switchEnvironment(null)
    }
})

it('pins a joined topic to the local project and host, reusing its post ID only for identical retries', async () => {
    bindingFetch.mockImplementation(async () => json(joined))
    fetch.mockResolvedValueOnce(json({ ...page, ...joined })).mockImplementation(async () => json({ detail: 'Lost response' }, 503))
    show()
    fireEvent.click(await button('New topic'))
    fireEvent.change(screen.getByLabelText('Subject'), { target: { value: topic.subject } })
    const input = screen.getByLabelText('Message')
    for (const value of ['One', 'One', 'Two']) {
        fireEvent.change(input, { target: { value } })
        fireEvent.click(await button('Post topic'))
        expect(await screen.findByRole('alert')).toHaveTextContent('Lost response')
        expect(input).toHaveValue(value)
    }
    const ids = fetch.mock.calls.slice(1).map(([url, init]) => {
        expect(url).toBe(path)
        const body = JSON.parse(String(init?.body))
        expect(body).toMatchObject({ board_key: joined.board_key, project_path: project })
        return body.client_post_id
    })
    expect(ids[0]).toMatch(/^[a-zA-Z0-9._-]{1,128}$/)
    expect(ids[1]).toBe(ids[0])
    expect(ids[2]).not.toBe(ids[0])
})

it('keeps a reply draft on permission loss and asks before switching to another board with the same topic ID', async () => {
    const user = userEvent.setup()
    let current: typeof access | typeof joined = access
    bindingFetch.mockImplementation(async () => json(current))
    fetch.mockImplementation(async url => json({ ...(String(url).includes('/board/2?') ? thread : page), ...current }))
    show()
    fireEvent.click(await button(/Gallery layout/))
    fireEvent.change(await screen.findByLabelText('Reply'), { target: { value: 'My idea' } })
    current = { ...access, can_post: false }
    await user.click(await button('Refresh board'))
    await screen.findByText('Read-only.')
    expect(screen.getByLabelText('Reply')).toHaveValue('My idea')
    expect(await button('Post reply')).toBeDisabled()
    current = joined
    await user.click(await button('Refresh board'))
    await user.click(await button('Keep editing'))
    expect(screen.getByLabelText('Reply')).toHaveValue('My idea')
    expect(screen.getByTestId('board-host')).not.toHaveTextContent('/studio')
    await user.click(await button('Refresh board'))
    await user.click(await button('Discard and leave'))
    await button('Leave shared board')
    expect(screen.queryByLabelText('Reply')).toBeNull()
})

it('rejects a page that belongs to a different board and recovers on refresh', async () => {
    fetch.mockResolvedValueOnce(json({ ...page, ...joined })).mockResolvedValueOnce(json(page))
    show()
    expect(await screen.findByRole('alert')).toHaveTextContent('The board changed')
    expect(screen.queryByText(topic.subject)).toBeNull()
    fireEvent.click(await button('Refresh board'))
    expect(await button(/Gallery layout/)).toBeVisible()
})

it('keeps the draft on a removed project without sending it to another registered board', async () => {
    fetch.mockResolvedValueOnce(json(page))
    show()
    fireEvent.click(await button('New topic'))
    fireEvent.change(screen.getByLabelText('Subject'), { target: { value: topic.subject } })
    fireEvent.change(screen.getByLabelText('Message'), { target: { value: 'Unsent' } })
    act(() => useStore.getState().removeProject(project, '/music'))
    expect(screen.getByLabelText('Project')).toHaveValue(project)
    expect(screen.getByLabelText('Message')).toHaveValue('Unsent')
    expect(await button('Post topic')).toBeDisabled()
    expect(bindingFetch).toHaveBeenCalledTimes(1)
})

it('does not relay a linked machine’s joined board', async () => {
    await switchEnvironment('env-b')
    try {
        bindingFetch.mockResolvedValueOnce(json({ ...joined, can_post: false }))
        const { unmount } = show()
        expect(await screen.findByText(/Open the host directly/)).toBeVisible()
        expect(screen.queryByRole('button', { name: /New topic|Leave shared board|Join shared board/ })).toBeNull()
        expect(fetch).not.toHaveBeenCalled()
        unmount()
    } finally {
        await switchEnvironment(null)
    }
})
