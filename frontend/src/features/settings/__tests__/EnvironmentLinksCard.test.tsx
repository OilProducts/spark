import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { EnvironmentBootstrap, EnvironmentSwitcherBar } from '@/app/EnvironmentSwitcher'
import { DialogProvider } from '@/components/app/dialog-controller'
import { getActiveEnvironmentId, resetActiveEnvironmentForTests, useActiveEnvironment } from '@/lib/activeEnvironment'
import { parseInvitePreview, type LanSharingStatus } from '@/lib/api/environmentsApi'
import { EnvironmentLinksCard } from '../EnvironmentLinksCard'

const TOKENS = '/workspace/api/environment/tokens'
const LINKS = '/workspace/api/environments/links'
const SHARING = '/environment/sharing'
const INVITES = '/environment/invites'
const descriptor = {
    environment_id: 'env-local-1',
    display_name: 'mac-studio',
    protocol_version: 1,
    ui_api_version: 3,
    spark_version: '0.1.0',
}
type Link = { environment_id: string; origin: string; label: string; cert_sha256?: string; created_at: string }
type Token = { token_id: string; label: string; created_at: string; revoked_at: string | null; is_current: boolean }
const link = (environment_id: string, label: string, cert_sha256?: string): Link => ({
    environment_id,
    origin: `https://${environment_id}.example:8000`,
    label,
    ...(cert_sha256 ? { cert_sha256 } : {}),
    created_at: '2026-11-23T00:00:00Z',
})
const token = (token_id: string, label: string, is_current = false): Token =>
    ({ token_id, label, created_at: '2026-11-23T00:00:00Z', revoked_at: null, is_current })
const defaultSharing = (overrides: Partial<LanSharingStatus> = {}): LanSharingStatus => ({
    enabled: false,
    active: false,
    port: null,
    display_name: descriptor.display_name,
    cert_sha256: null,
    origins: [],
    error: null,
    ...overrides,
})
const encodeInvite = (payload: Record<string, unknown>) => {
    const bytes = new TextEncoder().encode(JSON.stringify(payload))
    const binary = Array.from(bytes, (byte) => String.fromCharCode(byte)).join('')
    return `spark-invite-v1:${btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')}`
}
const makeInvite = (overrides: Record<string, unknown> = {}) => encodeInvite({
    v: 1,
    environment_id: 'env-laptop',
    display_name: 'Chris Laptop',
    cert_sha256: 'a'.repeat(64),
    code: 'secret-pairing-code-999',
    origins: ['https://192.168.1.42:42123'],
    ...overrides,
})
/** env-build as another tab relinks it, at a new origin. */
const relinked = { ...link('env-build', 'Build box'), origin: 'https://new-build.example:8000', created_at: '2026-11-24T00:05:00Z' }
const json = (body: unknown, status = 200) =>
    new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })

/** A Spark backend behind the real environments client: mutations change what later listings return. */
function stubBackend(seed: { tokens?: Token[]; links?: Link[]; sharing?: Partial<LanSharingStatus>; replies?: Record<string, unknown> } = {}) {
    const backend = {
        tokens: seed.tokens ?? [],
        links: seed.links ?? [],
        sharing: defaultSharing(seed.sharing),
        /** Overrides keyed by URL for a GET, else by "METHOD url": a JSON body, or a function returning the response (or undefined to pass). */
        replies: seed.replies ?? {},
        /** Every non-GET request, as "METHOD url". */
        mutations: [] as string[],
        bodies: [] as unknown[],
    }
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
        const method = init?.method ?? 'GET'
        if (method !== 'GET') {
            backend.mutations.push(`${method} ${url}`)
            backend.bodies.push(init?.body ? JSON.parse(String(init.body)) : null)
        }
        const reply = backend.replies[method === 'GET' ? url : `${method} ${url}`]
        const answer = typeof reply === 'function' ? await reply() : reply === undefined ? undefined : json(reply)
        if (answer) return answer
        const revoked = method === 'POST' && url.match(/^\/workspace\/api\/environment\/tokens\/([^/]+)\/revoke$/)
        if (revoked) {
            backend.tokens = backend.tokens.map((row) => row.token_id === revoked[1] ? { ...row, revoked_at: '2026-11-24T00:00:00Z' } : row)
            return json({ ok: true })
        }
        const unlinked = method === 'DELETE' && url.match(/^\/workspace\/api\/environments\/links\/([^/]+)$/)
        if (unlinked) {
            backend.links = backend.links.filter((row) => row.environment_id !== unlinked[1])
            return json({ ok: true })
        }
        if (method === 'POST' && url === LINKS) {
            const body = JSON.parse(String(init?.body)) as { invite?: string; expected_id?: string; label?: string; cert_sha256?: string }
            const created = body.invite
                ? (() => {
                    const preview = parseInvitePreview(body.invite)
                    return {
                        environment_id: preview.environment_id,
                        origin: preview.origins[0],
                        label: body.label?.trim() || preview.display_name,
                        cert_sha256: 'a'.repeat(64),
                        created_at: '2026-11-23T00:00:00Z',
                    }
                })()
                : link(body.expected_id ?? '', body.label ?? '', body.cert_sha256)
            backend.links = [...backend.links.filter((row) => row.environment_id !== created.environment_id), created]
            return json(created)
        }
        if (method === 'PUT' && url === SHARING) {
            const body = JSON.parse(String(init?.body)) as { enabled: boolean; confirmed?: boolean; port?: number }
            if (body.enabled && !body.confirmed) {
                return json({ detail: 'Enabling LAN sharing requires explicit confirmation.' }, 400)
            }
            backend.sharing = body.enabled
                ? defaultSharing({
                    enabled: true,
                    active: true,
                    port: body.port ?? 42123,
                    cert_sha256: 'a'.repeat(64),
                    origins: [`https://192.168.1.10:${body.port ?? 42123}`],
                })
                : defaultSharing({ enabled: false, active: false })
            return json(backend.sharing)
        }
        if (method === 'POST' && url === INVITES) {
            if (!backend.sharing.active) {
                return json({ detail: 'LAN sharing is not active.' }, 400)
            }
            const body = init?.body ? JSON.parse(String(init.body)) as { label?: string } : {}
            const invite = makeInvite({
                environment_id: descriptor.environment_id,
                display_name: descriptor.display_name,
                code: `invite-code-${backend.mutations.length}`,
                origins: backend.sharing.origins,
                cert_sha256: backend.sharing.cert_sha256 ?? 'a'.repeat(64),
            })
            return json({
                invite,
                environment_id: descriptor.environment_id,
                display_name: descriptor.display_name,
                label: body.label ?? '',
                expires_at: new Date(Date.now() + 10 * 60_000).toISOString(),
                origins: backend.sharing.origins,
            })
        }
        if (method === 'POST' && url === '/workspace/api/environment/pairing-codes') {
            return json({ environment_id: descriptor.environment_id, code: `code-${backend.mutations.length}`, expires_at: new Date(Date.now() + 10 * 60_000).toISOString() })
        }
        if (url === '/environment') return json(descriptor)
        if (url === SHARING) return json(backend.sharing)
        if (url === TOKENS) return json({ tokens: backend.tokens })
        if (url === LINKS) return json({ links: backend.links })
        return json({ detail: `No route for ${method} ${url}` }, 404)
    }))
    return backend
}

type User = ReturnType<typeof userEvent.setup>
const card = (active = true) => <DialogProvider><EnvironmentLinksCard active={active} /></DialogProvider>
const stubClipboard = (clipboard: Partial<Clipboard> | undefined) =>
    vi.spyOn(navigator, 'clipboard', 'get').mockReturnValue(clipboard as Clipboard)
const statusText = () => screen.queryAllByRole('status').map((el) => el.textContent?.trim() ?? '').filter(Boolean).join(' ')
const openAdvanced = async (user: User) => {
    const summary = screen.getByText('Advanced pairing & machine IDs')
    const details = summary.closest('details')
    if (details && !details.open) await user.click(summary)
}
const confirmDialogButton = async (user: User, name: string) => {
    const dialog = await screen.findByRole('alertdialog')
    await user.click(within(dialog).getByRole('button', { name }))
}

afterEach(() => {
    cleanup()
    vi.useRealTimers()
    vi.unstubAllGlobals()
    vi.restoreAllMocks()
    delete window.__TAURI__
    resetActiveEnvironmentForTests()
})

it('lists the projects a linked peer relays as a JSON array and rejects any other shape', async () => {
    const user = userEvent.setup()
    stubBackend({
        links: [link('env-build', 'Build box'), link('env-old', 'Old box')],
        replies: {
            [`${LINKS}/env-build/projects`]: [{ project_path: '/srv/app' }, { project_path: '/srv/worker' }],
            [`${LINKS}/env-old/projects`]: { projects: [{ project_path: '/srv/legacy' }] },
        },
    })
    render(card())

    await user.click(await screen.findByRole('button', { name: 'Projects on Build box' }))
    expect(await screen.findByText('/srv/app')).toBeInTheDocument()
    expect(screen.getByText('/srv/worker')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Projects on Old box' }))
    expect(await screen.findByText(/Could not load projects/)).toBeInTheDocument()
    expect(screen.queryByText('/srv/legacy')).not.toBeInTheDocument()
})

it('keeps the token authenticating this connection from being revoked', async () => {
    stubBackend({ tokens: [token('tok-self', 'This laptop', true), token('tok-ci', 'CI runner')] })
    render(card())

    expect(await screen.findByText('This laptop')).toBeVisible()
    expect(screen.getByText('Current connection')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Revoke This laptop' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Revoke CI runner' })).toBeEnabled()
})

/** Each performs a mutation and returns a check that its result is on screen. */
const mutations = [
    ['revoke', async (user: User) => {
        await user.click(screen.getByRole('button', { name: 'Revoke CI runner' }))
        await confirmDialogButton(user, 'Revoke access')
        return () => {
            expect(screen.getByText('Revoked')).toBeInTheDocument()
            expect(screen.queryByRole('button', { name: 'Revoke CI runner' })).not.toBeInTheDocument()
        }
    }],
    ['add', async (user: User) => {
        await openAdvanced(user)
        await user.type(screen.getByLabelText('Remote origin'), 'https://env-gpu.example:8000')
        await user.type(screen.getByLabelText('Remote environment ID'), 'env-gpu')
        await user.type(screen.getByLabelText('Pairing code'), 'code-xyz')
        await user.type(screen.getByLabelText('Link label (optional)'), 'GPU')
        await user.click(screen.getByRole('button', { name: 'Add link' }))
        return () => expect(screen.getByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    }],
    ['remove', async (user: User) => {
        await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
        await confirmDialogButton(user, 'Remove')
        return () => {
            expect(screen.queryByRole('button', { name: 'Remove Build box' })).not.toBeInTheDocument()
            expect(screen.queryByRole('button', { name: 'Projects on Build box' })).not.toBeInTheDocument()
        }
    }],
] as const

it.each(mutations)('keeps the rows after a %s when a refresh started before it resolves last', async (_name, mutate) => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('tok-ci', 'CI runner')], links: [link('env-build', 'Build box')] })
    render(card())
    await screen.findByRole('button', { name: 'Revoke CI runner' })

    // The next listings answer with the rows as they are before the mutation, but only once released.
    const releases: Array<() => void> = []
    for (const url of [TOKENS, LINKS]) {
        const stale = json({ tokens: backend.tokens, links: backend.links })
        backend.replies[url] = () => {
            delete backend.replies[url]
            return new Promise<Response>((resolve) => releases.push(() => resolve(stale)))
        }
    }
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    const postMutationRows = await mutate(user)
    await waitFor(postMutationRows)
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())

    await act(async () => releases.forEach((release) => release()))
    postMutationRows()
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled()
})

it.each(mutations)('shows a successful %s even when the follow-up listing fails', async (_name, mutate) => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('tok-ci', 'CI runner')], links: [link('env-build', 'Build box')] })
    render(card())
    await screen.findByRole('button', { name: 'Revoke CI runner' })

    // Listings fail once the mutation has been sent.
    backend.replies[TOKENS] = () => backend.mutations.length ? json({ detail: 'token listing failed' }, 500) : undefined
    backend.replies[LINKS] = () => backend.mutations.length ? json({ detail: 'link listing failed' }, 500) : undefined
    const postMutationRows = await mutate(user)
    expect(await screen.findByText(/Could not check which machines have access/)).toBeVisible()
    expect(await screen.findByText(/Could not load connected machines/)).toBeVisible()
    postMutationRows()
    expect(screen.queryByText(/· revoked/)).not.toBeInTheDocument()
    expect(backend.mutations).toHaveLength(1)
})

it.each(mutations.flatMap(([name, mutate]) => (['succeeds', 'fails'] as const).map((listing) => [name, listing, mutate] as const)))(
    'updates a card reopened during a pending %s once it succeeds, when its follow-up listing %s', async (name, listing, mutate) => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('tok-ci', 'CI runner')], links: [link('env-build', 'Build box')] })
    const request = { revoke: `POST ${TOKENS}/tok-ci/revoke`, add: `POST ${LINKS}`, remove: `DELETE ${LINKS}/env-build` }[name]
    let finishRequest = () => {}
    backend.replies[request] = () => new Promise<undefined>((resolve) => { finishRequest = () => resolve(undefined) })
    const settings = render(card())
    await screen.findByRole('button', { name: 'Revoke CI runner' })
    const postMutationRows = await mutate(user)
    await waitFor(() => expect(backend.mutations).toContain(request))

    // Leaving Settings unmounts the card; reopening System mounts one that lists the rows as they were before the request.
    settings.unmount()
    render(card())
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(screen.getByText('CI runner')).toBeInTheDocument()
    expect(screen.getByText('Build box')).toBeInTheDocument()

    if (listing === 'fails') {
        backend.replies[TOKENS] = () => json({ detail: 'token listing failed' }, 500)
        backend.replies[LINKS] = () => json({ detail: 'link listing failed' }, 500)
    }
    await act(async () => finishRequest())
    await waitFor(postMutationRows)
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    postMutationRows()
    if (listing === 'fails') {
        expect(await screen.findByText(/Could not check which machines have access/)).toBeVisible()
        expect(await screen.findByText(/Could not load connected machines/)).toBeVisible()
    } else {
        expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    }
})

it('shows a revoke that succeeds before a reopened card first lists its tokens, beside a failed follow-up listing', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('tok-ci', 'CI runner')] })
    let finishRevoke = () => {}
    backend.replies[`POST ${TOKENS}/tok-ci/revoke`] = () => new Promise<undefined>((resolve) => { finishRevoke = () => resolve(undefined) })
    const settings = render(card())
    await user.click(await screen.findByRole('button', { name: 'Revoke CI runner' }))
    await confirmDialogButton(user, 'Revoke access')
    await waitFor(() => expect(backend.mutations).toEqual([`POST ${TOKENS}/tok-ci/revoke`]))

    // The reopened card's first token listing is held; token listings after it fail.
    settings.unmount()
    const held: Array<() => void> = []
    backend.replies[TOKENS] = () => {
        const stale = json({ tokens: backend.tokens })
        backend.replies[TOKENS] = () => json({ detail: 'token listing failed' }, 500)
        return new Promise<Response>((resolve) => held.push(() => resolve(stale)))
    }
    render(card())
    await waitFor(() => expect(held).toHaveLength(1))

    await act(async () => finishRevoke())
    expect(await screen.findByText('Revoked')).toBeInTheDocument()
    expect(screen.getByText(/tok-ci · CI runner/)).toBeInTheDocument()
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not check which machines have access.')

    await act(async () => held[0]())
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(screen.getByText('Revoked')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Revoke CI runner' })).not.toBeInTheDocument()
    expect(screen.getByRole('alert')).toHaveTextContent('Could not check which machines have access.')
})

it('keeps a replacement a reopened card listed when the removal of the old link succeeds late, beside a failed follow-up listing', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    let finishDelete = () => {}
    backend.replies[`DELETE ${LINKS}/env-build`] = () => new Promise<Response>((resolve) => { finishDelete = () => resolve(json({ ok: true })) })
    const settings = render(card())
    await user.click(await screen.findByRole('button', { name: 'Remove Build box' }))
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(backend.mutations).toEqual([`DELETE ${LINKS}/env-build`]))

    // The server removes the old link and another tab relinks env-build; the reopened card lists the replacement before
    // the removal's response arrives.
    settings.unmount()
    backend.links = [relinked]
    render(card())
    expect(await screen.findByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())

    backend.replies[LINKS] = () => json({ detail: 'link listing failed' }, 500)
    await act(async () => finishDelete())
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load connected machines')
    expect(screen.getByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Remove Build box' })).toBeInTheDocument()
})

async function addGpu(user: User, label: string, code: string) {
    await openAdvanced(user)
    await user.type(screen.getByLabelText('Remote origin'), 'https://env-gpu.example:8000')
    await user.type(screen.getByLabelText('Remote environment ID'), 'env-gpu')
    await user.type(screen.getByLabelText('Pairing code'), code)
    await user.type(screen.getByLabelText('Link label (optional)'), label)
    await user.click(screen.getByRole('button', { name: 'Add link' }))
}

/** Holds the next link add until the returned function answers it: saved then, or with the given response. */
function holdAdd(backend: ReturnType<typeof stubBackend>) {
    let finish: (answer?: Response) => void = () => {}
    backend.replies[`POST ${LINKS}`] = () => {
        delete backend.replies[`POST ${LINKS}`]
        return new Promise<Response | undefined>((resolve) => { finish = resolve })
    }
    return (answer?: Response) => finish(answer)
}

/** Adds env-gpu as GPU through the form, held as holdAdd holds it. */
async function addGpuHeld(user: User, backend: ReturnType<typeof stubBackend>) {
    const finishAdd = holdAdd(backend)
    await addGpu(user, 'GPU', 'code-a')
    await waitFor(() => expect(backend.mutations).toEqual([`POST ${LINKS}`]))
    return finishAdd
}

it('shows a late add in a reopened card in place of the link it replaced, even one stamped later, beside a failed follow-up listing', async () => {
    const user = userEvent.setup()
    // The link the add replaces carries a later created_at, as after the server's clock was set back.
    const replaced = { ...link('env-gpu', 'Old GPU'), origin: 'https://old-gpu.example:8000', created_at: '2026-11-25T00:00:00Z' }
    const backend = stubBackend({ links: [replaced] })
    const settings = render(card())
    await screen.findByRole('button', { name: 'Remove Old GPU' })
    const finishAdd = await addGpuHeld(user, backend)

    // The reopened card lists the old link before the add is saved.
    settings.unmount()
    render(card())
    expect(await screen.findByRole('button', { name: 'Remove Old GPU' })).toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())

    backend.replies[LINKS] = () => json({ detail: 'link listing failed' }, 500)
    await act(async () => finishAdd())
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load connected machines')
    expect(screen.getByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Remove Old GPU' })).not.toBeInTheDocument()
})

it('keeps a link a reopened card listed and then removed absent when its add succeeds late, beside a failed follow-up listing', async () => {
    const user = userEvent.setup()
    const backend = stubBackend()
    const settings = render(card())
    await screen.findByText('No machines connected yet.')
    const finishAdd = await addGpuHeld(user, backend)

    // The server saves GPU, and the reopened card lists it and removes it while the add's response is on its way.
    settings.unmount()
    backend.links = [link('env-gpu', 'GPU')]
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Remove GPU' }))
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(statusText()).toBe('Removed GPU.'))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(backend.mutations).toEqual([`POST ${LINKS}`, `DELETE ${LINKS}/env-gpu`])

    backend.replies[LINKS] = () => json({ detail: 'link listing failed' }, 500)
    await act(async () => finishAdd(json(link('env-gpu', 'GPU'))))
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load connected machines')
    expect(screen.queryByRole('button', { name: 'Remove GPU' })).not.toBeInTheDocument()
    expect(backend.links).toEqual([])
})

it.each([
    ['first', 'GPU', 'GPU 2'],
    ['second', 'GPU 2', 'GPU'],
])('shows in a reopened card the add of an environment that saved last, here the one submitted %s, beside a failed follow-up listing', async (order, saved, replaced) => {
    const user = userEvent.setup()
    const backend = stubBackend()
    const settings = render(card())
    await screen.findByText('No machines connected yet.')
    const finishFirst = await addGpuHeld(user, backend)

    // The reopened card links env-gpu again with another pairing code, as GPU 2, while the first add is pending, and
    // link listings fail from here on. The first add is saved after the second, or before it.
    settings.unmount()
    render(card())
    await screen.findByText('No machines connected yet.')
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    backend.replies[LINKS] = () => json({ detail: 'link listing failed' }, 500)
    const finishSecond = order === 'second' ? holdAdd(backend) : () => {}
    await addGpu(user, 'GPU 2', 'code-b')
    await waitFor(() => expect(backend.mutations).toEqual([`POST ${LINKS}`, `POST ${LINKS}`]))
    if (order === 'first') expect(await screen.findByRole('button', { name: 'Remove GPU 2' })).toBeInTheDocument()
    await act(async () => finishFirst())
    await act(async () => finishSecond())

    expect(backend.bodies.map((body) => (body as { code: string }).code)).toEqual(['code-a', 'code-b'])
    expect(backend.links).toEqual([link('env-gpu', saved)])
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(screen.getByRole('alert')).toHaveTextContent('Could not load connected machines')
    expect(screen.getByRole('button', { name: `Remove ${saved}` })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: `Remove ${replaced}` })).not.toBeInTheDocument()
})

it.each([
    ['confirms', 'before', true, true],
    ['confirms', 'after', true, false],
    ['lists', 'before', false, true],
    ['lists', 'after', false, false],
])('in a reopened card that %s a relink of an environment, shows a late add response for it only if the add saved after the relink: saved %s it', async (_how, _order, relinkHere, addSavedFirst) => {
    const user = userEvent.setup()
    const backend = stubBackend()
    // Saves happen apart from responses, and the server stamps each link as it saves it.
    const gpu = { ...link('env-gpu', 'GPU'), created_at: addSavedFirst ? '2026-11-24T00:00:01Z' : '2026-11-24T00:00:02Z' }
    const gpu2 = { ...link('env-gpu', 'GPU 2'), created_at: addSavedFirst ? '2026-11-24T00:00:02Z' : '2026-11-24T00:00:01Z' }
    const save = (row: Link) => { backend.links = [...backend.links.filter((other) => other.environment_id !== row.environment_id), row] }
    const settings = render(card())
    await screen.findByText('No machines connected yet.')
    const finishAdd = await addGpuHeld(user, backend)

    // Another tab relinks env-gpu as GPU 2 and the reopened card lists it, or the reopened card relinks it itself with
    // another pairing code. The first add is saved before or after that relink; link listings fail from then on.
    settings.unmount()
    if (!relinkHere) {
        if (addSavedFirst) save(gpu)
        save(gpu2)
    }
    render(card())
    await (relinkHere ? screen.findByText('No machines connected yet.') : screen.findByRole('button', { name: 'Remove GPU 2' }))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    backend.replies[LINKS] = () => json({ detail: 'link listing failed' }, 500)
    if (relinkHere) {
        if (addSavedFirst) save(gpu)
        const finishRelink = holdAdd(backend)
        await addGpu(user, 'GPU 2', 'code-b')
        await waitFor(() => expect(backend.mutations).toEqual([`POST ${LINKS}`, `POST ${LINKS}`]))
        save(gpu2)
        await act(async () => finishRelink(json(gpu2)))
        expect(await screen.findByRole('button', { name: 'Remove GPU 2' })).toBeInTheDocument()
    }
    if (!addSavedFirst) save(gpu)
    await act(async () => finishAdd(json(gpu)))

    const [saved, replaced] = addSavedFirst ? ['GPU 2', 'GPU'] : ['GPU', 'GPU 2']
    expect(backend.links).toEqual([addSavedFirst ? gpu2 : gpu])
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(screen.getByRole('alert')).toHaveTextContent('Could not load connected machines')
    expect(screen.getByRole('button', { name: `Remove ${saved}` })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: `Remove ${replaced}` })).not.toBeInTheDocument()
})

it.each([
    ['before', true],
    ['after', false],
])('keeps a removal confirmed in Settings reopened twice when a late add response arrives for the link it deleted, showing the add only if it saved after the deletion: saved %s it', async (_order, addSavedFirst) => {
    const user = userEvent.setup()
    const backend = stubBackend()
    // The server stamps each link as it saves it. The link removed is the add's own, or one another tab linked first.
    const first = { ...link('env-gpu', 'GPU'), created_at: '2026-11-24T00:00:01Z' }
    const later = { ...first, created_at: '2026-11-24T00:00:02Z' }
    const settings = render(card())
    await screen.findByText('No machines connected yet.')
    const finishAdd = await addGpuHeld(user, backend)

    // The add is saved, or another tab links env-gpu, before Settings reopens; the reopened card lists that link and
    // removes it, with the DELETE held.
    settings.unmount()
    backend.links = [first]
    const reopened = render(card())
    let finishDelete = () => {}
    backend.replies[`DELETE ${LINKS}/env-gpu`] = () => new Promise<undefined>((resolve) => { finishDelete = () => resolve(undefined) })
    await user.click(await screen.findByRole('button', { name: 'Remove GPU' }))
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(backend.mutations).toEqual([`POST ${LINKS}`, `DELETE ${LINKS}/env-gpu`]))

    // Settings reopens again and link listings fail from then on. The deletion is confirmed; then the add, unless it was
    // saved before, is saved, and its response arrives.
    reopened.unmount()
    backend.replies[LINKS] = () => json({ detail: 'link listing failed' }, 500)
    render(card())
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load connected machines')
    await act(async () => finishDelete())
    expect(backend.links).toEqual([])
    if (!addSavedFirst) backend.links = [later]
    await act(async () => finishAdd(json(addSavedFirst ? first : later)))

    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(screen.getByRole('alert')).toHaveTextContent('Could not load connected machines')
    if (addSavedFirst) expect(screen.queryByRole('button', { name: 'Remove GPU' })).not.toBeInTheDocument()
    else expect(screen.getByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    expect(backend.links).toEqual(addSavedFirst ? [] : [later])
})

it.each([
    ['here', true],
    ['in another tab', false],
])('shows a pending relink confirmed in a reopened card after an earlier pairing with the same public fields is removed %s, beside a failed follow-up listing', async (_where, removeHere) => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-gpu', 'GPU')] })
    const settings = render(card())
    await screen.findByRole('button', { name: 'Remove GPU' })
    // The user pairs env-gpu again with a new code at the same origin and label; the server saves it within the same
    // second as the earlier pairing, so both have the same public fields. The add is held.
    const finishAdd = await addGpuHeld(user, backend)

    // The reopened card lists the earlier pairing, which is then removed: here, or from another tab and seen on Refresh.
    settings.unmount()
    render(card())
    await screen.findByRole('button', { name: 'Remove GPU' })
    if (removeHere) {
        await user.click(screen.getByRole('button', { name: 'Remove GPU' }))
        await confirmDialogButton(user, 'Remove')
    } else {
        await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
        backend.links = []
        await user.click(screen.getByRole('button', { name: 'Refresh' }))
    }
    expect(await screen.findByText('No machines connected yet.')).toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())

    backend.replies[LINKS] = () => json({ detail: 'link listing failed' }, 500)
    await act(async () => finishAdd())
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load connected machines')
    expect(screen.getByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    expect(backend.links).toEqual([link('env-gpu', 'GPU')])
    expect(backend.mutations).toEqual(removeHere ? [`POST ${LINKS}`, `DELETE ${LINKS}/env-gpu`] : [`POST ${LINKS}`])
})

it('drops a Projects result from the previous pairing once a relink with the same public fields is confirmed', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-gpu', 'GPU')] })
    backend.replies[`${LINKS}/env-gpu/projects`] = () => json({ detail: 'peer rejected token' }, 502)
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Projects on GPU' }))
    expect(await screen.findByText(/Could not load projects/)).toBeInTheDocument()

    // The user pairs env-gpu again with a new code; the server saves it within the same second as the earlier pairing.
    await addGpu(user, 'GPU', 'code-b')
    await waitFor(() => expect(statusText()).toBe('Linked GPU.'))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(backend.links).toEqual([link('env-gpu', 'GPU')])
    expect(screen.getByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    expect(screen.queryByText(/Could not load projects/)).not.toBeInTheDocument()
})

it.each(['add', 'removal'] as const)('keeps a pending %s confirmed in a reopened card when its removal check started earlier finds another link replaced, beside a failed follow-up listing', async (change) => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box'), ...(change === 'removal' ? [link('env-gpu', 'GPU')] : [])] })
    const settings = render(card())
    let finishChange = () => {}
    if (change === 'add') {
        await screen.findByRole('button', { name: 'Remove Build box' })
        finishChange = await addGpuHeld(user, backend)
    } else {
        backend.replies[`DELETE ${LINKS}/env-gpu`] = () => new Promise<undefined>((resolve) => { finishChange = () => resolve(undefined) })
        await user.click(await screen.findByRole('button', { name: 'Remove GPU' }))
        await confirmDialogButton(user, 'Remove')
        await waitFor(() => expect(backend.mutations).toEqual([`DELETE ${LINKS}/env-gpu`]))
    }

    // In the reopened card the user removes Build box, which another tab has relinked. Its check reads the server before
    // the pending change is saved and is held; link listings fail from then on.
    settings.unmount()
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Remove Build box' }))
    backend.links = backend.links.map((row) => row.environment_id === 'env-build' ? relinked : row)
    const held: Array<() => void> = []
    backend.replies[LINKS] = () => {
        const answer = json({ links: backend.links })
        backend.replies[LINKS] = () => json({ detail: 'link listing failed' }, 500)
        return new Promise<Response>((resolve) => held.push(() => resolve(answer)))
    }
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(held).toHaveLength(1))

    // The pending change is saved and confirmed, and its follow-up listing fails; then the check returns.
    await act(async () => finishChange())
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load connected machines')
    await act(async () => held[0]())

    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('The link to Build box changed since you chose to remove it, so nothing was removed.'))
    expect(screen.getByRole('alert')).toHaveTextContent('Could not load connected machines')
    expect(screen.getByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()
    expect(screen.queryByText(/https:\/\/env-build\.example:8000/)).not.toBeInTheDocument()
    if (change === 'add') expect(screen.getByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    else expect(screen.queryByRole('button', { name: 'Remove GPU' })).not.toBeInTheDocument()
    expect(backend.mutations).toEqual([change === 'add' ? `POST ${LINKS}` : `DELETE ${LINKS}/env-gpu`])
})

it('shows a failure that lands while Settings is closed in the next card to open', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    let failDelete = () => {}
    backend.replies[`DELETE ${LINKS}/env-build`] = () => new Promise<Response>((resolve) => {
        failDelete = () => resolve(json({ detail: 'database is locked' }, 500))
    })
    const settings = render(card())
    await user.click(await screen.findByRole('button', { name: 'Remove Build box' }))
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(backend.mutations).toEqual([`DELETE ${LINKS}/env-build`]))

    settings.unmount()
    await act(async () => failDelete())
    render(card())
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not remove machine.')
    // The undelivered failure shows on mount, before the card's own listing returns.
    expect(await screen.findByText('Build box')).toBeInTheDocument()
})

it('waits for a listing before saying no links remain after removing the last visible one', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Remove Build box' }))

    // The listing after the DELETE is slow and finds a link added elsewhere meanwhile.
    let release!: () => void
    backend.replies[LINKS] = () => backend.mutations.length
        ? new Promise<Response>((resolve) => { release = () => resolve(json({ links: [link('env-gpu', 'GPU')] })) })
        : undefined
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Remove Build box' })).not.toBeInTheDocument())
    expect(screen.queryByText('No machines connected yet.')).not.toBeInTheDocument()

    await act(async () => release())
    expect(await screen.findByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    expect(screen.queryByText('No machines connected yet.')).not.toBeInTheDocument()
})

it('confirms revoking a token and removing a link, naming each, and sends nothing on cancel', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('tok-ci', 'CI runner')], links: [link('env-build', 'Build box')] })
    render(card())

    await user.click(await screen.findByRole('button', { name: 'Revoke CI runner' }))
    const revokeDialog = await screen.findByRole('alertdialog')
    expect(revokeDialog).toHaveTextContent('Revoke access?')
    expect(revokeDialog).toHaveTextContent('CI runner')
    await user.click(within(revokeDialog).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument())
    expect(backend.mutations).toEqual([])
    expect(screen.queryByText('Revoked')).not.toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Revoke CI runner' })).toHaveFocus())

    await user.click(screen.getByRole('button', { name: 'Revoke CI runner' }))
    await confirmDialogButton(user, 'Revoke access')
    expect(await screen.findByText('Revoked')).toBeInTheDocument()
    expect(await screen.findByText(/· revoked /)).toBeInTheDocument()
    expect(backend.mutations).toEqual([`POST ${TOKENS}/tok-ci/revoke`])

    backend.mutations.length = 0
    await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
    const removeDialog = await screen.findByRole('alertdialog')
    expect(removeDialog).toHaveTextContent('Remove Build box?')
    expect(removeDialog).not.toHaveTextContent('https://')
    expect(removeDialog).toHaveTextContent('forgets the connection on this machine')
    expect(removeDialog).toHaveTextContent('To revoke access too, open Machines on Build box')
    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument())
    expect(backend.mutations).toEqual([])
    await waitFor(() => expect(screen.getByRole('button', { name: 'Remove Build box' })).toHaveFocus())

    await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
    await confirmDialogButton(user, 'Remove')
    expect(await screen.findByText('No machines connected yet.')).toBeInTheDocument()
    expect(backend.mutations).toEqual([`DELETE ${LINKS}/env-build`])
})

it.each([
    ['refreshes', true],
    ['never refreshes', false],
])('sends no DELETE when another tab relinks the environment and this card %s while its removal is being confirmed', async (_name, refreshes) => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    render(card())
    await screen.findByRole('button', { name: 'Remove Build box' })

    // Optionally, a slow Refresh is in flight while Remove waits for confirmation.
    let finishRefresh = () => {}
    if (refreshes) {
        backend.replies[LINKS] = () => {
            delete backend.replies[LINKS]
            return new Promise<Response>((resolve) => { finishRefresh = () => resolve(json({ links: backend.links })) })
        }
        await user.click(screen.getByRole('button', { name: 'Refresh' }))
    }
    await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
    const staleDialog = await screen.findByRole('alertdialog')
    expect(staleDialog).not.toHaveTextContent('https://')
    // Another tab relinks env-build at a new origin.
    backend.links = [relinked]
    await act(async () => finishRefresh())
    expect(screen.queryByText(/https:\/\/new-build\.example:8000/) !== null).toBe(refreshes)

    await user.click(within(staleDialog).getByRole('button', { name: 'Remove' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('The link to Build box changed since you chose to remove it, so nothing was removed.')
    expect(backend.mutations).toEqual([])
    expect(backend.links).toHaveLength(1)
    expect(screen.getByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()

    // The current link can be reviewed and removed.
    await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
    const currentDialog = await screen.findByRole('alertdialog')
    expect(currentDialog).not.toHaveTextContent('https://')
    await user.click(within(currentDialog).getByRole('button', { name: 'Remove' }))
    expect(await screen.findByText('No machines connected yet.')).toBeInTheDocument()
    expect(backend.mutations).toEqual([`DELETE ${LINKS}/env-build`])
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
})

it.each([
    ['before', true],
    ['after', false],
])('keeps the relinked row and re-enables Refresh when a pending refresh finishes %s the removal check', async (_name, refreshFirst) => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    render(card())
    await screen.findByRole('button', { name: 'Remove Build box' })

    // Link listings are held, each answering with the links the server had when it was asked.
    const held: Array<() => void> = []
    backend.replies[LINKS] = () => {
        const answer = json({ links: backend.links })
        return new Promise<Response>((resolve) => held.push(() => resolve(answer)))
    }
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
    // Another tab relinks env-build at a new origin before this one confirms.
    backend.links = [relinked]
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(held).toHaveLength(2))
    delete backend.replies[LINKS]
    const [finishRefresh, finishCheck] = held
    await act(async () => (refreshFirst ? finishRefresh : finishCheck)())
    await act(async () => (refreshFirst ? finishCheck : finishRefresh)())

    expect(await screen.findByRole('alert')).toHaveTextContent('The link to Build box changed since you chose to remove it, so nothing was removed.')
    expect(screen.getByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()
    expect(screen.queryByText(/https:\/\/env-build\.example:8000/)).not.toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(backend.mutations).toEqual([])
})

/** App's workspace lifecycle (App.tsx): the card unmounts while a switch verifies and remounts for the new environment. */
function WorkspaceLikeApp() {
    const { activeEnvironmentId, selectedEnvironmentId, status } = useActiveEnvironment()
    const workspaceReady = selectedEnvironmentId === null || (status === 'ready' && activeEnvironmentId === selectedEnvironmentId)
    return (
        <DialogProvider>
            <EnvironmentBootstrap />
            <EnvironmentSwitcherBar />
            {workspaceReady ? <EnvironmentLinksCard key={activeEnvironmentId ?? 'local'} /> : null}
        </DialogProvider>
    )
}

it.each([
    ['completes', true],
    ['is still verifying', false],
])('removes a link only from the environment where it was confirmed when a switch %s as its check returns', async (_name, switchFirst) => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box'), link('env-gpu', 'GPU')] })
    // Switching to GPU waits on its authenticated descriptor, relayed through its proxy.
    const gpuDescriptor = `${LINKS}/env-gpu/proxy/workspace/api/environment`
    const gpu = { ...descriptor, environment_id: 'env-gpu', display_name: 'gpu-box' }
    let finishSwitch = () => {}
    backend.replies[gpuDescriptor] = () => {
        backend.replies[gpuDescriptor] = gpu
        return new Promise<Response>((resolve) => { finishSwitch = () => resolve(json(gpu)) })
    }
    backend.replies[`${LINKS}/env-gpu/proxy${TOKENS}`] = { tokens: [token('tok-gpu', 'GPU runner')] }
    backend.replies[`${LINKS}/env-gpu/proxy${LINKS}`] = { links: [] }
    render(<WorkspaceLikeApp />)
    const gpuTab = await screen.findByTestId('environment-tab-env-gpu')
    // The card names its environment, as in the notice below, once its descriptor loads.
    await screen.findByRole('switch', { name: 'Share this machine on my network' })
    await user.click(await screen.findByRole('button', { name: 'Remove Build box' }))

    // The removal's link check is held while the user switches to GPU, which unmounts this card.
    let finishCheck = () => {}
    backend.replies[LINKS] = () => {
        delete backend.replies[LINKS]
        const answer = json({ links: backend.links })
        return new Promise<Response>((resolve) => { finishCheck = () => resolve(answer) })
    }
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument())
    await user.click(gpuTab)
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Refresh' })).not.toBeInTheDocument())
    if (switchFirst) {
        await act(async () => finishSwitch())
        await waitFor(() => expect(getActiveEnvironmentId()).toBe('env-gpu'))
        // On GPU's card, the user opens a new confirmation before the old check returns.
        await user.click(await screen.findByRole('button', { name: 'Revoke GPU runner' }))
        const dialog = await screen.findByRole('alertdialog')
        await act(async () => finishCheck())
        expect(await screen.findByText('You switched machines before the link to Build box on mac-studio was removed, so nothing was removed.')).toBeInTheDocument()
        expect(dialog).toHaveTextContent('Revoke access?')
        expect(backend.mutations).toEqual([])
        await user.click(within(dialog).getByRole('button', { name: 'Revoke access' }))
        await waitFor(() => expect(backend.mutations).toEqual([`POST ${LINKS}/env-gpu/proxy${TOKENS}/tok-gpu/revoke`]))
    } else {
        await act(async () => finishCheck())
        await waitFor(() => expect(backend.mutations).toEqual([`DELETE ${LINKS}/env-build`]))
        await act(async () => finishSwitch())
        await waitFor(() => expect(getActiveEnvironmentId()).toBe('env-gpu'))
        expect(backend.mutations).toEqual([`DELETE ${LINKS}/env-build`])
        expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
    }
})

it('refreshes only cards for the environment a mutation changed once it succeeds after a switch', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box'), link('env-gpu', 'GPU')] })
    backend.replies[`${LINKS}/env-gpu/proxy/environment`] = { ...descriptor, environment_id: 'env-gpu', display_name: 'gpu-box' }
    backend.replies[`${LINKS}/env-gpu/proxy/workspace/api/environment`] = backend.replies[`${LINKS}/env-gpu/proxy/environment`]
    backend.replies[`${LINKS}/env-gpu/proxy${TOKENS}`] = { tokens: [token('tok-gpu', 'GPU runner')] }
    backend.replies[`${LINKS}/env-gpu/proxy${LINKS}`] = { links: [] }
    let finishDelete = () => {}
    backend.replies[`DELETE ${LINKS}/env-build`] = () => new Promise<undefined>((resolve) => { finishDelete = () => resolve(undefined) })
    render(<WorkspaceLikeApp />)
    await screen.findByRole('switch', { name: 'Share this machine on my network' })

    // The local removal is sent, then the user switches to GPU before it completes.
    await user.click(await screen.findByRole('button', { name: 'Remove Build box' }))
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(backend.mutations).toEqual([`DELETE ${LINKS}/env-build`]))
    await user.click(screen.getByTestId('environment-tab-env-gpu'))
    expect(await screen.findByRole('button', { name: 'Revoke GPU runner' })).toBeInTheDocument()
    const requests = vi.mocked(fetch).mock.calls.length

    await act(async () => finishDelete())
    await waitFor(() => expect(screen.queryByTestId('environment-tab-env-build')).not.toBeInTheDocument())
    // Only the switcher reloads this machine's links; GPU's card and the removed card send nothing.
    expect(vi.mocked(fetch).mock.calls.slice(requests).map(([url]) => url)).toEqual(['/environment', LINKS])
    expect(screen.getByRole('button', { name: 'Revoke GPU runner' })).toBeInTheDocument()
})

it.each([
    ['after', 'a revoked token', true, false],
    ['after', 'a failed token listing, not its superseded link listing error', true, true],
    ['just before', 'a revoked token', false, false],
    ['just before', 'a failed token listing, not its superseded link listing error', false, true],
])('shows a replacement a removal check finds during a refresh that finishes %s the check, beside that refresh\'s descriptor error and %s', async (_order, _tokens, checkFirst, listingsFail) => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('tok-ci', 'CI runner')], links: [link('env-build', 'Build box')] })
    render(card())
    await screen.findByRole('button', { name: 'Revoke CI runner' })

    // A slow Refresh finds the descriptor failing, and either CI runner revoked from another tab and env-build as it was,
    // or the token and link listings failing. Each held request answers with what the server had when it was asked.
    const held: Array<() => void> = []
    const hold = (url: string, answer: () => Response) => {
        backend.replies[url] = () => {
            delete backend.replies[url]
            const response = answer()
            return new Promise<Response>((resolve) => held.push(() => resolve(response)))
        }
    }
    hold('/environment', () => json({ detail: 'server restarting' }, 503))
    hold(TOKENS, () => listingsFail
        ? json({ detail: 'token listing failed' }, 500)
        : json({ tokens: [{ ...token('tok-ci', 'CI runner'), revoked_at: '2026-11-24T00:00:00Z' }] }))
    hold(LINKS, () => listingsFail ? json({ detail: 'link listing failed' }, 500) : json({ links: backend.links }))
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    await waitFor(() => expect(held).toHaveLength(3))
    const refreshReplies = held.splice(0)
    const finishRefresh = () => refreshReplies.forEach((release) => release())

    // Another tab relinks env-build, and removing it here checks the server while the refresh is still in flight.
    backend.links = [relinked]
    hold(LINKS, () => json({ links: backend.links }))
    await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(held).toHaveLength(1))
    const [finishCheck] = held

    if (checkFirst) {
        await act(async () => finishCheck())
        expect(await screen.findByRole('alert')).toHaveTextContent('The link to Build box changed since you chose to remove it, so nothing was removed.')
        expect(screen.getByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()
        expect(screen.getByRole('button', { name: 'Refresh' })).toBeDisabled()
        await act(async () => finishRefresh())
    } else {
        await act(async () => finishRefresh())
        expect(await screen.findByText(/Could not load the machine name/)).toBeVisible()
        if (listingsFail) expect(screen.getByText(/Could not load connected machines/)).toBeVisible()
        await act(async () => finishCheck())
    }
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(screen.getByText(/The link to Build box changed since you chose to remove it/)).toBeVisible()
    expect(screen.getByText(/Could not load the machine name/)).toBeVisible()
    if (listingsFail) {
        expect(screen.getByText(/Could not check which machines have access/)).toBeVisible()
        expect(screen.queryByText(/Could not load connected machines/)).toBeNull()
    } else {
        expect(screen.getByText(/· revoked /)).toBeInTheDocument()
        expect(screen.queryByRole('button', { name: 'Revoke CI runner' })).not.toBeInTheDocument()
    }
    expect(screen.getByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()
    expect(screen.queryByText(/https:\/\/env-build\.example:8000/)).not.toBeInTheDocument()
    expect(backend.mutations).toEqual([])
})

it('keeps a replacement saved at the same origin in the same second under another label, and shows it for review', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Remove Build box' }))

    // Another tab relinks env-build at the same origin, within the same second, as Build box 2.
    backend.links = [link('env-build', 'Build box 2')]
    await confirmDialogButton(user, 'Remove')
    expect(await screen.findByRole('alert')).toHaveTextContent('The link to Build box changed since you chose to remove it, so nothing was removed.')
    expect(backend.mutations).toEqual([])
    await waitFor(() => expect(screen.getByRole('button', { name: 'Remove Build box 2' })).toHaveFocus())
})

it('focuses the success message after revoking the last token that can be revoked', async () => {
    const user = userEvent.setup()
    stubBackend({ tokens: [token('tok-self', 'This laptop', true), token('tok-ci', 'CI runner')] })
    render(card())

    await user.click(await screen.findByRole('button', { name: 'Revoke CI runner' }))
    await confirmDialogButton(user, 'Revoke access')
    await waitFor(() => expect(statusText()).toBe('Revoked one permission for CI runner.'))
    await waitFor(() => expect(screen.getByRole('status')).toHaveFocus())
})

it('keeps focus on the control behind a failed revoke or removal, or in its section once that control is gone', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('tok-ci', 'CI runner')], links: [link('env-build', 'Build box'), link('env-gpu', 'GPU')] })
    backend.replies[`POST ${TOKENS}/tok-ci/revoke`] = () => json({ detail: 'database is locked' }, 500)
    backend.replies[`DELETE ${LINKS}/env-gpu`] = () => json({ detail: 'database is locked' }, 500)
    render(card())

    await user.click(await screen.findByRole('button', { name: 'Revoke CI runner' }))
    await confirmDialogButton(user, 'Revoke access')
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not revoke access.')
    await waitFor(() => expect(screen.getByRole('button', { name: 'Revoke CI runner' })).toHaveFocus())

    await user.click(screen.getByRole('button', { name: 'Remove GPU' }))
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(backend.mutations).toContain(`DELETE ${LINKS}/env-gpu`))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Remove GPU' })).toHaveFocus())

    // Another tab removes Build box while its removal is confirmed here, so its row and Remove button go.
    await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
    backend.links = backend.links.filter((row) => row.environment_id !== 'env-build')
    await confirmDialogButton(user, 'Remove')
    expect(await screen.findByText(/The link to Build box changed since you chose to remove it/)).toBeVisible()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Switch to GPU' })).toHaveFocus())
    expect(backend.mutations).toEqual([`POST ${TOKENS}/tok-ci/revoke`, `DELETE ${LINKS}/env-gpu`])
})

it.each([
    ['succeeds', null],
    ['fails', 'Could not check which machines have access.'],
])('keeps a copy failure visible when a refresh started before the copy %s', async (_name, listingError) => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('tok-ci', 'CI runner')] })
    stubClipboard({ writeText: vi.fn().mockRejectedValue(new DOMException('Denied', 'NotAllowedError')) })
    render(card())
    await screen.findByRole('button', { name: 'Revoke CI runner' })
    await openAdvanced(user)

    let finishRefresh = () => {}
    backend.replies[TOKENS] = () => {
        delete backend.replies[TOKENS]
        const answer = listingError ? json({ detail: 'tokens table missing' }, 500) : json({ tokens: backend.tokens })
        return new Promise<Response>((resolve) => { finishRefresh = () => resolve(answer) })
    }
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    await user.click(screen.getByRole('button', { name: 'Copy ID' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not copy environment ID.')

    await act(async () => finishRefresh())
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expect(screen.getByText('Could not copy environment ID.')).toBeVisible()
    if (listingError) expect(screen.getByText(/Could not check which machines have access/)).toBeVisible()
})

it('keeps a listing alert in its section when a copy succeeds', async () => {
    const user = userEvent.setup()
    stubBackend({ replies: { [TOKENS]: () => json({ detail: 'tokens table missing' }, 500) } })
    stubClipboard({ writeText: vi.fn().mockResolvedValue(undefined) })
    render(card())

    expect(await screen.findByRole('alert')).toHaveTextContent('Could not check which machines have access.')
    await openAdvanced(user)
    await user.click(screen.getByRole('button', { name: 'Copy ID' }))
    await waitFor(() => expect(statusText()).toBe('Copied environment ID.'))
    expect(screen.getByRole('alert')).toHaveTextContent('Could not check which machines have access.')
})

it.each([
    ['shown', false],
    ['still loading', true],
])('drops Projects results %s for a link a refresh shows was replaced', async (_name, inFlight) => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    const url = `${LINKS}/env-build/projects`
    let finishLookup = () => {}
    backend.replies[url] = () => inFlight
        ? new Promise<Response>((resolve) => { finishLookup = () => resolve(json([{ project_path: '/srv/old' }])) })
        : json([{ project_path: '/srv/old' }])
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Projects on Build box' }))
    if (!inFlight) expect(await screen.findByText('/srv/old')).toBeInTheDocument()

    // Another tab relinks env-build, and a refresh here lists the replacement.
    backend.links = [relinked]
    backend.replies[url] = [{ project_path: '/srv/current' }]
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    expect(await screen.findByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()
    await act(async () => finishLookup())
    expect(screen.queryByText('/srv/old')).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: 'Projects on Build box' }))
    expect(await screen.findByText('/srv/current')).toBeInTheDocument()
    expect(screen.queryByText('/srv/old')).not.toBeInTheDocument()
})

it('keeps the rows of a listing that finished during a removal check that then finds the link changed', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    const view = render(card())
    await user.click(await screen.findByRole('button', { name: 'Remove Build box' }))

    // Another tab relinks env-build before this one confirms; the removal's check is held.
    backend.links = [relinked]
    let finishCheck = () => {}
    backend.replies[LINKS] = () => {
        delete backend.replies[LINKS]
        const answer = json({ links: backend.links })
        return new Promise<Response>((resolve) => { finishCheck = () => resolve(answer) })
    }
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(backend.replies[LINKS]).toBeUndefined())

    // Meanwhile another tab links GPU, and returning to this tab lists it.
    backend.links = [...backend.links, link('env-gpu', 'GPU')]
    view.rerender(card(false))
    view.rerender(card(true))
    expect(await screen.findByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()

    await act(async () => finishCheck())
    expect(await screen.findByRole('alert')).toHaveTextContent('The link to Build box changed since you chose to remove it')
    expect(screen.getByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    expect(screen.getByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()
    expect(backend.mutations).toEqual([])
})

it.each([
    ['fails to list links', 'before', true],
    ['fails to list links', 'after', false],
    ['lists newer links', 'before', true],
    ['lists newer links', 'after', false],
    ['read the old link', 'before', true],
    ['read the old link', 'after', false],
] as const)('shows the replacement a removal check finds beside the results of a refresh from returning to System that %s, finishing %s the check', async (outcome, _order, refreshFirst) => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('tok-ci', 'CI runner')], links: [link('env-build', 'Build box')] })
    const view = render(card())
    await user.click(await screen.findByRole('button', { name: 'Remove Build box' }))

    // Another tab relinks env-build before this one confirms. The removal's check finds the replacement; the refresh from
    // returning to System loads a renamed descriptor and a revoked token, and either fails to list links, lists GPU,
    // linked meanwhile from another tab, beside the replacement, or lists env-build as it was, having read before the
    // check did. Both link listings are held.
    backend.links = [relinked]
    const held: Array<() => void> = []
    const hold = (answer: Response) => new Promise<Response>((resolve) => held.push(() => resolve(answer)))
    const refreshLinks = {
        'fails to list links': () => json({ detail: 'link listing failed' }, 500),
        'lists newer links': () => json({ links: [relinked, link('env-gpu', 'GPU')] }),
        'read the old link': () => json({ links: [link('env-build', 'Build box')] }),
    }[outcome]
    backend.replies[LINKS] = () => {
        backend.replies[LINKS] = () => {
            delete backend.replies[LINKS]
            return hold(refreshLinks())
        }
        return hold(json({ links: backend.links }))
    }
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(held).toHaveLength(1))
    backend.replies['/environment'] = { ...descriptor, display_name: 'mac-studio-renamed' }
    backend.tokens = [{ ...token('tok-ci', 'CI runner'), revoked_at: '2026-11-24T00:00:00Z' }]
    view.rerender(card(false))
    view.rerender(card(true))
    await waitFor(() => expect(held).toHaveLength(2))

    const [finishCheck, finishRefresh] = held
    for (const finish of refreshFirst ? [finishRefresh, finishCheck] : [finishCheck, finishRefresh]) {
        await act(async () => finish())
    }
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('The link to Build box changed since you chose to remove it, so nothing was removed.')
    if (outcome === 'fails to list links') {
        expect(alert).toHaveTextContent('Could not load connected machines')
    } else {
        expect(alert).not.toHaveTextContent('Could not load connected machines')
    }
    if (outcome === 'lists newer links') expect(screen.getByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    expect(screen.getByText(/https:\/\/new-build\.example:8000/)).toBeInTheDocument()
    expect(screen.queryByText(/https:\/\/env-build\.example:8000/)).not.toBeInTheDocument()
    expect(screen.getByText('mac-studio-renamed')).toBeInTheDocument()
    expect(screen.getByText(/· revoked /)).toBeInTheDocument()
    expect(backend.mutations).toEqual([])
})

it('updates the environment switcher without a reload when links are added and removed', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    render(<DialogProvider><EnvironmentBootstrap /><EnvironmentSwitcherBar /><EnvironmentLinksCard /></DialogProvider>)
    const tabs = () => within(screen.getByRole('tablist', { name: 'Spark environments' })).getAllByRole('tab').map((tab) => tab.textContent)
    await waitFor(() => expect(tabs()).toEqual(['Local · mac-studio', 'Build box']))

    await openAdvanced(user)
    await user.type(await screen.findByLabelText('Remote origin'), '  https://env-gpu.example:8000 ')
    await user.type(screen.getByLabelText('Remote environment ID'), 'env-gpu')
    await user.type(screen.getByLabelText('Pairing code'), 'code-xyz')
    await user.type(screen.getByLabelText('Link label (optional)'), 'GPU')
    await user.click(screen.getByRole('button', { name: 'Add link' }))
    expect(await screen.findByRole('button', { name: 'Remove GPU' })).toBeInTheDocument()
    expect(backend.bodies).toEqual([{ origin: 'https://env-gpu.example:8000', expected_id: 'env-gpu', code: 'code-xyz', label: 'GPU' }])
    await waitFor(() => expect(tabs()).toEqual(['Local · mac-studio', 'Build box', 'GPU']))

    await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Remove Build box' })).not.toBeInTheDocument())
    await waitFor(() => expect(tabs()).toEqual(['Local · mac-studio', 'GPU']))

    backend.links = []
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    await screen.findByText('No machines connected yet.')
    expect(screen.queryByRole('tablist')).toBeNull()
})

it.each([
    ['an HTML page', () => new Response('<!doctype html><title>Spark</title>', { status: 200, headers: { 'Content-Type': 'text/html' } }), 'Could not load the machine name.'],
    ['a server error', () => json({ detail: 'database is locked' }, 500), 'Could not load the machine name.'],
])('keeps the token and link rows when the descriptor load returns %s', async (_name, reply, message) => {
    stubBackend({ tokens: [token('tok-ci', 'CI runner')], links: [link('env-build', 'Build box')], replies: { '/environment': reply } })
    render(card())

    expect(await screen.findByRole('alert')).toHaveTextContent(message)
    expect(screen.getByText('CI runner')).toBeInTheDocument()
    expect(screen.getByText('Build box')).toBeInTheDocument()
    expect(screen.queryByText('env-local-1')).not.toBeInTheDocument()
})

it('shows empty states only after a section loads, and errors instead when it fails', async () => {
    stubBackend()
    const view = render(card())
    expect(screen.queryByText('No machines have been granted access.')).not.toBeInTheDocument()
    expect(screen.queryByText('No machines connected yet.')).not.toBeInTheDocument()
    expect(await screen.findByText('No machines have been granted access.')).toBeInTheDocument()
    expect(screen.getByText('No machines connected yet.')).toBeInTheDocument()
    view.unmount()

    stubBackend({ replies: { [TOKENS]: () => json({ detail: 'tokens table missing' }, 500), [LINKS]: () => json({ detail: 'links table missing' }, 500) } })
    render(card())
    expect(await screen.findByText(/Could not check which machines have access/)).toBeVisible()
    expect(await screen.findByText(/Could not load connected machines/)).toBeVisible()
    expect(screen.getByText('mac-studio')).toBeInTheDocument()
    expect(screen.queryByText('No machines have been granted access.')).not.toBeInTheDocument()
    expect(screen.queryByText('No machines connected yet.')).not.toBeInTheDocument()
})

it('clears an earlier success status when Projects discovery fails', async () => {
    const user = userEvent.setup()
    stubBackend({ links: [link('env-build', 'Build box')], replies: { [`${LINKS}/env-build/projects`]: () => json({ detail: 'peer unreachable' }, 502) } })
    render(card())

    await openAdvanced(user)
    await user.click(await screen.findByRole('button', { name: 'Create pairing code' }))
    await waitFor(() => expect(statusText()).toBe('Created a single-use pairing code.'))
    await user.click(screen.getByRole('button', { name: 'Projects on Build box' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load projects')
    expect(statusText()).toBe('')
})

/** Holds the first Projects lookup on env-build until released with a failure; later lookups list /srv/current. */
function holdFirstProjectsLookup(backend: ReturnType<typeof stubBackend>) {
    const url = `${LINKS}/env-build/projects`
    const held = { fail: () => {} }
    backend.replies[url] = () => {
        backend.replies[url] = [{ project_path: '/srv/current' }]
        return new Promise<Response>((resolve) => { held.fail = () => resolve(json({ detail: 'peer unreachable' }, 502)) })
    }
    return held
}

async function removeBuildBox(user: User) {
    await user.click(screen.getByRole('button', { name: 'Remove Build box' }))
    await confirmDialogButton(user, 'Remove')
    await waitFor(() => expect(statusText()).toBe('Removed Build box.'))
}

it('ignores a Projects lookup that finishes after its link was removed and linked again', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    const obsolete = holdFirstProjectsLookup(backend)
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Projects on Build box' }))
    await removeBuildBox(user)

    await openAdvanced(user)
    await user.type(screen.getByLabelText('Remote origin'), 'https://env-build.example:8000')
    await user.type(screen.getByLabelText('Remote environment ID'), 'env-build')
    await user.type(screen.getByLabelText('Pairing code'), 'code-xyz')
    await user.type(screen.getByLabelText('Link label (optional)'), 'Build box')
    await user.click(screen.getByRole('button', { name: 'Add link' }))
    await waitFor(() => expect(statusText()).toContain('Linked Build box.'))
    await user.click(await screen.findByRole('button', { name: 'Projects on Build box' }))
    expect(await screen.findByText('/srv/current')).toBeInTheDocument()

    await act(async () => obsolete.fail())
    expect(screen.getByText('/srv/current')).toBeInTheDocument()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(statusText()).toContain('Linked Build box.')
})

it('ignores a Projects lookup that finishes after its link was removed', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    const obsolete = holdFirstProjectsLookup(backend)
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Projects on Build box' }))
    await removeBuildBox(user)

    await act(async () => obsolete.fail())
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(statusText()).toBe('Removed Build box.')
})

it('clears an earlier success status when a later refresh fails', async () => {
    const user = userEvent.setup()
    const backend = stubBackend()
    stubClipboard({ writeText: vi.fn().mockResolvedValue(undefined) })
    render(card())

    await screen.findByText('mac-studio')
    await openAdvanced(user)
    await user.click(await screen.findByRole('button', { name: 'Copy ID' }))
    await waitFor(() => expect(statusText()).toBe('Copied environment ID.'))

    backend.replies['/environment'] = () => json({ detail: 'server restarting' }, 503)
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load the machine name.')
    expect(statusText()).toBe('')
})

it.each([
    ['unavailable', () => undefined, (label: string) => `Clipboard is unavailable; could not copy ${label}.`],
    ['rejecting writes', () => ({ writeText: vi.fn().mockRejectedValue(new DOMException('Denied', 'NotAllowedError')) }), (label: string) => `Could not copy ${label}.`],
])('reports a failed copy when the clipboard is %s', async (_name, clipboard, message) => {
    const user = userEvent.setup()
    stubBackend()
    stubClipboard(clipboard())
    render(card())

    await screen.findByText('mac-studio')
    await openAdvanced(user)
    await user.click(await screen.findByRole('button', { name: 'Copy ID' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(message('environment ID'))
    expect(statusText()).toBe('')

    await user.click(screen.getByRole('button', { name: 'Create pairing code' }))
    await waitFor(() => expect(statusText()).toBe('Created a single-use pairing code.'))
    await user.click(screen.getByRole('button', { name: 'Copy code' }))
    expect(await screen.findByText(message('pairing code'))).toBeVisible()
    expect(statusText()).toBe('')
})

it('copies the environment ID and pairing code and announces it only once written', async () => {
    const user = userEvent.setup()
    const backend = stubBackend()
    const writeText = vi.fn().mockResolvedValue(undefined)
    stubClipboard({ writeText })
    render(card())

    await screen.findByText('mac-studio')
    await openAdvanced(user)
    await user.click(await screen.findByRole('button', { name: 'Copy ID' }))
    await waitFor(() => expect(statusText()).toContain('Copied environment ID.'))
    expect(writeText).toHaveBeenLastCalledWith('env-local-1')

    await user.type(screen.getByLabelText('Token label (optional)'), ' CI runner ')
    await user.click(screen.getByRole('button', { name: 'Create pairing code' }))
    expect(backend.bodies).toEqual([{ label: 'CI runner' }])
    const code = (await screen.findByTestId('pairing-code-value')).textContent
    await user.click(screen.getByRole('button', { name: 'Copy code' }))
    await waitFor(() => expect(statusText()).toContain('Copied pairing code.'))
    expect(writeText).toHaveBeenLastCalledWith(code)
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
})

it('stops offering an expired pairing code: on time, at copy time, on returning to the tab, and on refresh', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    vi.setSystemTime(new Date('2026-11-24T00:00:00Z'))
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    stubBackend()
    const writeText = vi.fn().mockResolvedValue(undefined)
    stubClipboard({ writeText })
    const view = render(card())
    await screen.findByText('mac-studio')
    await openAdvanced(user)

    const createCode = async () => {
        await user.click(screen.getByRole('button', { name: 'Create pairing code' }))
        await screen.findByTestId('pairing-code-value')
    }
    // setSystemTime moves the clock without firing the expiry timer, as when a sleeping laptop wakes.
    const skipPastExpiry = () => vi.setSystemTime(Date.now() + 11 * 60_000)
    const expectExpired = () => {
        expect(screen.queryByRole('button', { name: 'Copy code' })).not.toBeInTheDocument()
        expect(screen.queryByTestId('pairing-code-value')).not.toBeInTheDocument()
        expect(statusText()).toBe('')
        expect(screen.getByText(/The pairing code expired at/)).toBeInTheDocument()
    }
    const leaveAndReturn = async () => {
        view.rerender(card(false))
        await act(async () => {
            view.rerender(card(true))
        })
        await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    }

    // A live code copies; its timer expires it, and neither returning to the tab nor refreshing brings it back.
    await createCode()
    await user.click(screen.getByRole('button', { name: 'Copy code' }))
    expect(writeText).toHaveBeenCalledTimes(1)
    act(() => vi.advanceTimersByTime(10 * 60_000))
    expectExpired()
    await leaveAndReturn()
    expectExpired()
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expectExpired()

    // A clock set back after the timer was armed makes it fire early; it re-arms rather than leaving the code live.
    await createCode()
    vi.setSystemTime(Date.now() - 5 * 60_000)
    act(() => vi.advanceTimersByTime(10 * 60_000))
    expect(screen.getByRole('button', { name: 'Copy code' })).toBeInTheDocument()
    act(() => vi.advanceTimersByTime(5 * 60_000))
    expectExpired()

    // Copying re-checks the expiry first.
    await createCode()
    skipPastExpiry()
    await user.click(screen.getByRole('button', { name: 'Copy code' }))
    expectExpired()
    expect(writeText).toHaveBeenCalledTimes(1)

    // Returning to the System tab re-checks it.
    await createCode()
    skipPastExpiry()
    await leaveAndReturn()
    expectExpired()

    // So does Refresh.
    await createCode()
    skipPastExpiry()
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    expectExpired()
    expect(writeText).toHaveBeenCalledTimes(1)
})

it('keeps a local action failure off a remote card after switching and shows it on return', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ links: [link('env-gpu', 'GPU')] })
    let failCode = () => {}
    backend.replies['POST /workspace/api/environment/pairing-codes'] = () => new Promise<Response>((resolve) => {
        failCode = () => resolve(json({ detail: 'local pairing store locked' }, 500))
    })
    const gpuDescriptor = {
        environment_id: 'env-gpu',
        display_name: 'GPU box',
        protocol_version: 1,
        ui_api_version: descriptor.ui_api_version,
    }
    backend.replies[`${LINKS}/env-gpu/proxy/environment`] = gpuDescriptor
    backend.replies[`${LINKS}/env-gpu/proxy/workspace/api/environment`] = gpuDescriptor
    backend.replies[`${LINKS}/env-gpu/proxy${TOKENS}`] = { tokens: [] }
    backend.replies[`${LINKS}/env-gpu/proxy${LINKS}`] = { links: [] }
    render(<WorkspaceLikeApp />)
    await screen.findByRole('switch', { name: 'Share this machine on my network' })
    await openAdvanced(user)

    await user.click(screen.getByRole('button', { name: 'Create pairing code' }))
    await user.click(await screen.findByTestId('environment-tab-env-gpu'))
    await waitFor(() => expect(getActiveEnvironmentId()).toBe('env-gpu'))
    await screen.findByText(/GPU box/)

    await act(async () => failCode())
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()

    await user.click(screen.getByTestId('environment-tab-local'))
    await waitFor(() => expect(getActiveEnvironmentId()).toBeNull())
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not create pairing code.')
})

it('loads sharing status, shows inline sharing errors, confirms enabling live, and disables live', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({
        sharing: { enabled: false, active: false, error: 'Previous bind failed on port 42123.' },
    })
    render(card())

    const toggle = await screen.findByRole('switch', { name: 'Share this machine on my network' })
    await waitFor(() => expect(toggle).toBeEnabled())
    expect(toggle).not.toBeChecked()
    expect(screen.getByText('Sharing off')).toBeInTheDocument()
    expect(screen.queryByText(/Only this machine can access Spark/i)).not.toBeInTheDocument()
    expect(screen.getByText('Sharing failed to start last time.')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Create invite' })).not.toBeInTheDocument()

    // Cancelling confirmation leaves sharing off and sends nothing.
    await user.click(toggle)
    const confirmDialog = await screen.findByRole('alertdialog')
    expect(confirmDialog).toHaveTextContent('Share this machine on your network?')
    expect(confirmDialog).toHaveTextContent('open projects and run tasks on this machine')
    await user.click(within(confirmDialog).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument())
    expect(backend.mutations).toEqual([])
    expect(toggle).not.toBeChecked()

    // Confirming enables sharing live with confirmed: true and reveals Create invite.
    await user.click(toggle)
    await confirmDialogButton(user, 'Turn on sharing')
    await waitFor(() => expect(toggle).toBeChecked())
    expect(backend.mutations).toEqual([`PUT ${SHARING}`])
    expect(backend.bodies).toEqual([{ enabled: true, confirmed: true }])
    expect(screen.getByText('Sharing on')).toBeVisible()
    expect(screen.getByText('Port 42123')).toBeVisible()
    expect(screen.getByRole('button', { name: 'Create invite' })).toBeInTheDocument()
    expect(screen.queryByText('Sharing failed to start last time.')).not.toBeInTheDocument()

    // Turning off also confirms and explains what happens to paired machines.
    await user.click(toggle)
    await confirmDialogButton(user, 'Turn off sharing')
    await waitFor(() => expect(toggle).not.toBeChecked())
    expect(backend.mutations).toEqual([`PUT ${SHARING}`, `PUT ${SHARING}`])
    expect(backend.bodies[1]).toEqual({ enabled: false })
    expect(screen.getByText('Sharing off')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Create invite' })).not.toBeInTheDocument()
})

it('creates, copies, and expires a single-use invite on timer, copy, tab return, and refresh', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    vi.setSystemTime(new Date('2026-11-24T00:00:00Z'))
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    const backend = stubBackend({
        sharing: { enabled: true, active: true, port: 42123, cert_sha256: 'a'.repeat(64), origins: ['https://192.168.1.10:42123'] },
    })
    const writeText = vi.fn().mockResolvedValue(undefined)
    stubClipboard({ writeText })
    const view = render(card())
    await screen.findByRole('button', { name: 'Create invite' })

    const createInvite = async (label?: string) => {
        if (label) await user.type(screen.getByLabelText('Invited machine’s name (optional)'), label)
        await user.click(screen.getByRole('button', { name: 'Create invite' }))
        return (await screen.findByTestId('lan-invite-value')).textContent!
    }
    const skipPastExpiry = () => vi.setSystemTime(Date.now() + 11 * 60_000)
    const expectExpired = () => {
        expect(screen.queryByRole('button', { name: 'Copy invite' })).not.toBeInTheDocument()
        expect(screen.queryByTestId('lan-invite-value')).not.toBeInTheDocument()
        expect(screen.getByText(/The invite expired at/)).toBeInTheDocument()
    }

    const firstInvite = await createInvite('Laptop')
    expect(screen.getByText('Single-use invite for Laptop')).toBeVisible()
    expect(firstInvite).toMatch(/^spark-invite-v1:/)
    expect(backend.bodies).toEqual([{ label: 'Laptop' }])
    await user.click(screen.getByRole('button', { name: 'Copy invite' }))
    await waitFor(() => expect(statusText()).toContain('Copied invite.'))
    expect(writeText).toHaveBeenLastCalledWith(firstInvite)
    act(() => vi.advanceTimersByTime(3000))
    expect(screen.getByRole('button', { name: 'Copy invite' })).toBeVisible()

    // Timer expires the invite and clears it.
    act(() => vi.advanceTimersByTime(10 * 60_000))
    expectExpired()

    // Copy re-checks expiry first.
    await createInvite()
    skipPastExpiry()
    await user.click(screen.getByRole('button', { name: 'Copy invite' }))
    expectExpired()
    expect(writeText).toHaveBeenCalledTimes(1)

    // Returning to System tab re-checks expiry.
    await createInvite()
    skipPastExpiry()
    view.rerender(card(false))
    await act(async () => { view.rerender(card(true)) })
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
    expectExpired()

    // Refresh re-checks expiry.
    await createInvite()
    skipPastExpiry()
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    expectExpired()
})

it('previews a pasted invite, confirms one-way connection, redeems { invite }, updates switcher, and rejects malformed invites without echoing secrets', async () => {
    const user = userEvent.setup()
    const backend = stubBackend()
    render(<DialogProvider><EnvironmentBootstrap /><EnvironmentSwitcherBar /><EnvironmentLinksCard /></DialogProvider>)
    const tabs = () => within(screen.getByRole('tablist', { name: 'Spark environments' })).getAllByRole('tab').map((tab) => tab.textContent)
    await screen.findByText('No machines connected yet.')
    expect(screen.queryByRole('tablist', { name: 'Spark environments' })).not.toBeInTheDocument()

    const inviteInput = screen.getByLabelText('Paste an invite')
    expect(inviteInput).toHaveAttribute('type', 'text')
    const malformedSecret = 'spark-invite-v1:SUPER_SECRET_RAW_INVITE_VALUE!!!'
    await user.type(inviteInput, malformedSecret)
    await user.click(screen.getByRole('button', { name: 'Connect' }))
    const alert = await screen.findByRole('alert')
    expect(alert.textContent).not.toContain('SUPER_SECRET_RAW_INVITE_VALUE')
    expect(alert.textContent).not.toContain(malformedSecret)
    expect(inviteInput).toHaveValue(malformedSecret)
    expect(backend.mutations).toEqual([])

    const validInvite = makeInvite({
        environment_id: 'env-laptop',
        display_name: 'Chris’s Laptop',
        code: 'very-secret-code-123',
        origins: ['https://192.168.1.42:42123'],
    })
    await user.clear(inviteInput)
    await user.type(inviteInput, validInvite)
    // Valid invite replaces the input with the staged preview card and keeps the secret out of the DOM.
    expect(screen.getByText('Chris’s Laptop')).toBeVisible()
    expect(screen.queryByLabelText('Paste an invite')).not.toBeInTheDocument()
    expect(document.body.textContent).not.toContain(validInvite)
    await user.click(screen.getByRole('button', { name: 'Connect' }))

    const dialog = await screen.findByRole('alertdialog')
    expect(dialog).toHaveTextContent('Connect to Chris’s Laptop?')
    expect(within(dialog).getByRole('button', { name: 'Connect' })).toHaveFocus()
    expect(dialog).toHaveTextContent('open projects and run tasks on Chris’s Laptop')
    expect(dialog).toHaveTextContent('will not get access to this machine')
    expect(dialog.textContent).not.toContain('very-secret-code-123')

    // Cancel sends nothing and preserves the staged preview.
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument())
    expect(backend.mutations).toEqual([])
    expect(screen.getByText('Chris’s Laptop')).toBeVisible()

    // Confirm sends { invite } and updates both the list and the top-level switcher.
    await user.click(screen.getByRole('button', { name: 'Connect' }))
    await confirmDialogButton(user, 'Connect')
    expect(await screen.findByRole('button', { name: 'Remove Chris’s Laptop' })).toBeInTheDocument()
    expect(backend.mutations).toEqual([`POST ${LINKS}`])
    expect(backend.bodies).toEqual([{ invite: validInvite }])
    await waitFor(() => expect(tabs()).toEqual(['Local · mac-studio', 'Chris’s Laptop']))
})

it('parses valid invites client-side and rejects malformed invites without echoing secrets', () => {
    const invite = makeInvite({
        environment_id: 'env-mbp',
        display_name: 'MācBook Pro',
        code: 'top-secret-42',
        origins: ['https://192.168.1.5:42000', 'https://192.168.1.5:42000/', 'https://mbp.local:42000'],
    })
    expect(parseInvitePreview(`  ${invite}  `)).toEqual({
        display_name: 'MācBook Pro',
        environment_id: 'env-mbp',
        origins: ['https://192.168.1.5:42000', 'https://mbp.local:42000'],
    })

    const badInputs = [
        '',
        'raw-secret-string',
        'spark-invite-v1:',
        'spark-invite-v1:not!valid!base64',
        encodeInvite({ v: 2, environment_id: 'e', display_name: 'X', cert_sha256: 'a'.repeat(64), code: 'SECRET_V2', origins: ['https://a:1'] }),
        encodeInvite({ v: 1, environment_id: 'e', display_name: 'X', cert_sha256: 'a'.repeat(64), code: '', origins: ['https://a:1'] }),
        encodeInvite({ v: 1, environment_id: 'e', display_name: 'X', cert_sha256: 'a'.repeat(64), code: 'SECRET_HTTP', origins: ['http://192.168.1.5:8000'] }),
    ]
    for (const raw of badInputs) {
        let message = ''
        try {
            parseInvitePreview(raw)
        } catch (err) {
            message = err instanceof Error ? err.message : String(err)
        }
        expect(message).not.toBe('')
        if (raw) expect(message).not.toContain(raw)
        expect(message).not.toContain('SECRET_')
    }
})

it('tucks power-user controls inside the collapsed Advanced disclosure and supports manual cert_sha256 links', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({
        tokens: [
            token('tok-active', 'Active laptop'),
            { ...token('tok-old', 'Old laptop'), revoked_at: '2026-11-24T00:00:00Z' },
        ],
    })
    render(card())
    await screen.findByText('mac-studio')

    const details = screen.getByText('Advanced pairing & machine IDs').closest('details')!
    expect(details.open).toBe(false)
    // Default view shows active token cleanly and hides revoked token from Section 2.
    expect(screen.getByRole('button', { name: 'Revoke Active laptop' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Revoke Old laptop' })).not.toBeInTheDocument()

    // Open Advanced and verify environment ID, manual pairing code, manual link (with cert_sha256), and raw token IDs.
    await openAdvanced(user)
    expect(details.open).toBe(true)
    expect(screen.getByText('env-local-1')).toBeVisible()
    expect(screen.getByText('tok-active · Active laptop')).toBeVisible()
    expect(screen.getByText('tok-old · Old laptop')).toBeVisible()

    const sha = 'b'.repeat(64)
    await user.type(screen.getByLabelText('Remote origin'), 'https://headless.example:8443')
    await user.type(screen.getByLabelText('Remote environment ID'), 'env-headless')
    await user.type(screen.getByLabelText('Pairing code'), 'code-manual')
    await user.type(screen.getByLabelText('Certificate SHA-256 (optional)'), sha)
    await user.type(screen.getByLabelText('Link label (optional)'), 'Headless')
    await user.click(screen.getByRole('button', { name: 'Add link' }))
    expect(await screen.findByRole('button', { name: 'Remove Headless' })).toBeInTheDocument()
    expect(backend.bodies).toEqual([{
        origin: 'https://headless.example:8443',
        expected_id: 'env-headless',
        code: 'code-manual',
        label: 'Headless',
        cert_sha256: sha,
    }])
})

it('hides local-owner-only sharing and invite controls when switched to a remote environment', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({
        sharing: { enabled: true, active: true, port: 42123, cert_sha256: 'a'.repeat(64), origins: ['https://192.168.1.10:42123'] },
        links: [link('env-gpu', 'GPU')],
    })
    const gpuDescriptor = {
        environment_id: 'env-gpu',
        display_name: 'GPU box',
        protocol_version: 1,
        ui_api_version: descriptor.ui_api_version,
        spark_version: '0.1.0',
    }
    backend.replies[`${LINKS}/env-gpu/proxy/environment`] = gpuDescriptor
    backend.replies[`${LINKS}/env-gpu/proxy/workspace/api/environment`] = gpuDescriptor
    backend.replies[`${LINKS}/env-gpu/proxy${TOKENS}`] = { tokens: [] }
    backend.replies[`${LINKS}/env-gpu/proxy${LINKS}`] = { links: [] }
    render(<WorkspaceLikeApp />)

    expect(await screen.findByRole('switch', { name: 'Share this machine on my network' })).toBeChecked()
    expect(screen.getByRole('button', { name: 'Create invite' })).toBeInTheDocument()

    const fetchBeforeSwitch = vi.mocked(fetch).mock.calls.length
    await user.click(await screen.findByTestId('environment-tab-env-gpu'))
    await waitFor(() => expect(getActiveEnvironmentId()).toBe('env-gpu'))
    await screen.findByText(/GPU box/)

    expect(screen.queryByRole('switch', { name: 'Share this machine on my network' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Create invite' })).not.toBeInTheDocument()
    expect(screen.getByText('Managing a remote machine')).toBeVisible()
    await openAdvanced(user)
    expect(screen.queryByRole('button', { name: 'Create pairing code' })).toBeNull()
    const urlsAfterSwitch = vi.mocked(fetch).mock.calls.slice(fetchBeforeSwitch).map(([url]) => String(url))
    expect(urlsAfterSwitch.some((url) => url.includes('/environment/sharing') || url.includes('/environment/invites'))).toBe(false)
})

it('invokes set_desktop_lan_sharing_enabled via Tauri instead of PUT /environment/sharing in Desktop mode', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ sharing: { enabled: false, active: false } })
    const invoke = vi.fn(async (_command: string, args?: Record<string, unknown>) => {
        if (args?.enabled) {
            return defaultSharing({
                enabled: true,
                active: true,
                port: 42123,
                cert_sha256: 'a'.repeat(64),
                origins: ['https://192.168.1.10:42123'],
            })
        }
        return defaultSharing({ enabled: false, active: false })
    })
    window.__TAURI__ = { core: { invoke: invoke as NonNullable<NonNullable<Window['__TAURI__']>['core']>['invoke'] } }
    render(card())

    const toggle = await screen.findByRole('switch', { name: 'Share this machine on my network' })
    await waitFor(() => expect(toggle).toBeEnabled())
    expect(screen.getByText('Sharing off')).toBeInTheDocument()

    await user.click(toggle)
    await confirmDialogButton(user, 'Turn on sharing')
    await waitFor(() => expect(toggle).toBeChecked())
    expect(invoke).toHaveBeenCalledWith('set_desktop_lan_sharing_enabled', {
        enabled: true,
        confirmedWarning: true,
        port: null,
    })
    expect(backend.mutations).toEqual([])
    expect(screen.getByText('Sharing on')).toBeVisible()
    expect(screen.getByText('Port 42123')).toBeVisible()
    expect(screen.getByRole('button', { name: 'Create invite' })).toBeInTheDocument()

    await user.click(toggle)
    await confirmDialogButton(user, 'Turn off sharing')
    await waitFor(() => expect(toggle).not.toBeChecked())
    expect(invoke).toHaveBeenLastCalledWith('set_desktop_lan_sharing_enabled', {
        enabled: false,
        confirmedWarning: false,
        port: null,
    })
    expect(backend.mutations).toEqual([])
    expect(screen.getByText('Sharing off')).toBeInTheDocument()

    // A Tauri rejection leaves the switch off and maps busy-port errors to plain language.
    invoke.mockRejectedValueOnce('Port 42123 is already in use.')
    await user.click(toggle)
    await confirmDialogButton(user, 'Turn on sharing')
    expect(await screen.findByRole('alert')).toHaveTextContent('Another app is using the sharing port.')
    expect(backend.mutations).toEqual([])
})

it('reports accurate LAN sharing status when enabled-but-inactive and when GET /environment/sharing fails', async () => {
    stubBackend({
        sharing: { enabled: true, active: false, error: 'Bind failed on port 42123.' },
    })
    const activeView = render(card())
    const enabledToggle = await screen.findByRole('switch', { name: 'Share this machine on my network' })
    await waitFor(() => expect(enabledToggle).toBeEnabled())
    expect(enabledToggle).toBeChecked()
    expect(screen.getByText('Not active')).toBeInTheDocument()
    expect(screen.getByText(/Sharing is enabled but could not start/)).toBeInTheDocument()
    expect(screen.queryByText(/Only this machine can access Spark/i)).not.toBeInTheDocument()
    activeView.unmount()

    stubBackend({
        replies: {
            [SHARING]: () => json({ detail: 'Sharing state unreadable.' }, 500),
        },
    })
    render(card())
    const unavailableToggle = await screen.findByRole('switch', { name: 'Share this machine on my network' })
    expect(await screen.findByText('Unavailable')).toBeInTheDocument()
    expect(unavailableToggle).toBeDisabled()
    expect(screen.queryByText(/Only this machine can access Spark/i)).not.toBeInTheDocument()
})

it('agrees with EnvironmentSwitcher on the active remote machine name and shows self-reported name as secondary context', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({
        links: [link('env-gpu', 'GPU')],
    })
    const gpuDescriptor = {
        environment_id: 'env-gpu',
        display_name: 'GPU box',
        protocol_version: 1,
        ui_api_version: descriptor.ui_api_version,
        spark_version: '0.1.0',
    }
    backend.replies[`${LINKS}/env-gpu/proxy/environment`] = gpuDescriptor
    backend.replies[`${LINKS}/env-gpu/proxy/workspace/api/environment`] = gpuDescriptor
    backend.replies[`${LINKS}/env-gpu/proxy${TOKENS}`] = { tokens: [] }
    backend.replies[`${LINKS}/env-gpu/proxy${LINKS}`] = { links: [] }
    render(<WorkspaceLikeApp />)

    await user.click(await screen.findByTestId('environment-tab-env-gpu'))
    await waitFor(() => expect(getActiveEnvironmentId()).toBe('env-gpu'))
    expect(await screen.findByTestId('remote-environment-indicator')).toHaveTextContent('Remote · GPU')
    expect(await screen.findByText('Reported name: GPU box')).toBeVisible()
    expect(screen.getByRole('heading', { name: 'GPU', level: 3 })).toBeVisible()

    const validInvite = makeInvite({
        environment_id: 'env-laptop',
        display_name: 'Chris’s Laptop',
        code: 'remote-secret-code',
        origins: ['https://192.168.1.42:42123'],
    })
    await user.type(screen.getByLabelText('Paste an invite'), validInvite)
    await user.click(screen.getByRole('button', { name: 'Connect' }))

    const dialog = await screen.findByRole('alertdialog')
    expect(dialog).toHaveTextContent('Connect GPU to Chris’s Laptop?')
    expect(dialog).toHaveTextContent('open projects and run tasks on Chris’s Laptop from GPU')
    expect(dialog).toHaveTextContent('Chris’s Laptop will not get access to GPU')
    expect(dialog.textContent).not.toContain('this machine')
})

it('clears rejected secrets and never displays server echoes, while allowing retry on transient unreachable errors', async () => {
    const user = userEvent.setup()
    const invite = makeInvite()
    const code = 'rejected-code'
    let attempt = 0
    const backend = stubBackend({
        replies: {
            [`POST ${LINKS}`]: () => {
                attempt += 1
                if (attempt === 1) return json({ detail: `Could not reach peer for ${invite}` }, 503)
                if (attempt === 2) return json({ detail: `Expired ${invite} ${code}` }, 400)
                return json({ detail: `Rejected ${code}` }, 400)
            },
        },
    })
    render(card())
    const input = await screen.findByLabelText('Paste an invite')
    await user.click(input)
    await user.paste(invite)
    expect(screen.getByText('Chris Laptop')).toBeVisible()
    expect(document.body.textContent).not.toContain(invite)

    // Clear returns to an empty text input.
    await user.click(screen.getByRole('button', { name: 'Clear' }))
    const clearedInput = screen.getByLabelText('Paste an invite')
    expect(clearedInput).toHaveValue('')
    await user.click(clearedInput)
    await user.paste(invite)

    // Transient unreachable failure keeps the staged preview card ready to retry without leaking the secret.
    await user.click(screen.getByRole('button', { name: 'Connect' }))
    await confirmDialogButton(user, 'Connect')
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not reach the other machine.')
    expect(screen.getByText('Chris Laptop')).toBeVisible()
    expect(document.body.textContent).not.toContain(invite)

    // Rejected/expired error clears the staged secret and returns to an empty input.
    await user.click(screen.getByRole('button', { name: 'Connect' }))
    await confirmDialogButton(user, 'Connect')
    expect(await screen.findByRole('alert')).toHaveTextContent('This invite expired or has already been used.')
    const resetInput = screen.getByLabelText('Paste an invite')
    expect(resetInput).toHaveValue('')
    expect(document.body.textContent).not.toContain(invite)

    // Manual link pairing code is also cleared and never echoed on rejection.
    await openAdvanced(user)
    await user.type(screen.getByLabelText('Remote origin'), 'https://build.example')
    await user.type(screen.getByLabelText('Remote environment ID'), 'env-build')
    const codeInput = screen.getByLabelText('Pairing code')
    await user.type(codeInput, code)
    await user.click(screen.getByRole('button', { name: 'Add link' }))
    expect(await screen.findByText(/try a new pairing code/)).toBeVisible()
    expect(codeInput).toHaveValue('')
    expect(document.body.textContent).not.toContain(code)
    expect(backend.mutations).toHaveLength(3)
})

it('withdraws invite controls and receipt when a refresh cannot confirm sharing', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ sharing: { enabled: true, active: true } })
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Create invite' }))
    await screen.findByRole('button', { name: 'Copy invite' })
    backend.replies[SHARING] = () => json({ detail: 'Unavailable' }, 503)
    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    expect(await screen.findByText('Unavailable')).toBeVisible()
    expect(screen.queryByRole('button', { name: /^(Create|Copy) invite$/ })).toBeNull()
    expect(screen.queryByTestId('lan-invite-value')).toBeNull()
})

it('refreshes access on window focus and after stopping sharing without losing saved permissions', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ sharing: { active: true, enabled: true } })
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Create invite' }))
    backend.tokens.push(token('t1', 'Study'))
    await act(async () => { window.dispatchEvent(new Event('focus')) })
    expect(await screen.findByRole('button', { name: 'Revoke Study' })).toBeVisible()
    await user.click(screen.getByRole('switch'))
    expect(backend.sharing.active).toBe(true)
    backend.tokens.push(token('t2', 'Phone'))
    await confirmDialogButton(user, 'Turn off sharing')
    expect(await screen.findByRole('button', { name: 'Revoke Phone' })).toBeVisible()
    expect(screen.getByText(/Network sharing is inactive/)).toBeVisible()
    expect(screen.queryByTestId('lan-invite-value')).toBeNull()
})

it('persists sharing enable completed while unmounted into the unified local store', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ sharing: { enabled: false, active: false } })
    let finishEnable = () => {}
    backend.replies[`PUT ${SHARING}`] = () => new Promise<Response>((resolve) => {
        finishEnable = () => {
            backend.sharing = defaultSharing({ enabled: true, active: true, port: 42123, origins: ['https://192.168.1.10:42123'] })
            resolve(json(backend.sharing))
        }
    })
    const view = render(card())
    const toggle = await screen.findByRole('switch', { name: 'Share this machine on my network' })
    await waitFor(() => expect(toggle).toBeEnabled())
    await user.click(toggle)
    await confirmDialogButton(user, 'Turn on sharing')
    await waitFor(() => expect(backend.mutations).toEqual([`PUT ${SHARING}`]))

    // Unmount Settings before the enable resolves, then resolve and reopen with GET held.
    view.unmount()
    await act(async () => finishEnable())
    backend.replies[SHARING] = () => new Promise<Response>(() => {})
    await act(async () => { render(card()) })
    expect(screen.getByText('Sharing on')).toBeVisible()
    expect(screen.getByText('Port 42123')).toBeVisible()
})

it('shows matching section counts and honest loading status without falsely reporting sharing errors', async () => {
    let finishSharing = () => {}
    const backend = stubBackend({
        links: [link('env-build', 'Build box')],
        tokens: [token('t1', 'Laptop'), token('t2', 'Workstation')],
        replies: {
            [SHARING]: () => new Promise<Response>((resolve) => {
                finishSharing = () => resolve(json(defaultSharing({ enabled: false, active: false })))
            }),
        },
    })
    render(card())

    const checkingPill = await screen.findByText('Checking…')
    expect(checkingPill).toHaveClass('bg-background')
    expect(await screen.findByRole('heading', { name: /Machines I can use\s*1/ })).toBeVisible()
    expect(screen.getByRole('heading', { name: /Machines with access to this machine\s*2/ })).toBeVisible()
    // While sharing is still loading, must NOT falsely claim Spark could not check sharing.
    expect(screen.queryByText(/could not check whether sharing is active/i)).not.toBeInTheDocument()

    await act(async () => finishSharing())
    expect(await screen.findByText('Sharing off')).toBeVisible()
    expect(screen.getByText(/Network sharing is inactive/)).toBeVisible()
    expect(backend.links).toHaveLength(1)
})

it('retries inactive sharing with a single confirmed enable', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ sharing: { enabled: true, active: false, port: 41123, error: 'Address already in use' } })
    render(card())
    await user.click(await screen.findByRole('button', { name: 'Retry sharing' }))
    expect(backend.mutations).toEqual([])
    await confirmDialogButton(user, 'Start sharing')
    expect(await screen.findByText('Sharing on')).toBeVisible()
    expect(backend.bodies).toEqual([{ enabled: true, confirmed: true }])
})

it('revokes only the selected permission when a machine name appears twice', async () => {
    const user = userEvent.setup()
    const backend = stubBackend({ tokens: [token('first', 'Home laptop'), token('second', 'Home laptop')] })
    render(card())
    await user.click((await screen.findAllByRole('button', { name: 'Revoke Home laptop' }))[1])
    expect(await screen.findByRole('alertdialog')).toHaveTextContent('Other permissions still work')
    await confirmDialogButton(user, 'Revoke access')
    expect(await screen.findByText('Revoked one permission for Home laptop.')).toBeVisible()
    expect(screen.getAllByRole('button', { name: 'Revoke Home laptop' })).toHaveLength(1)
    expect(backend.mutations).toEqual([`POST ${TOKENS}/second/revoke`])
})

it('shows Checking… while idle before the first sharing fetch starts instead of flashing Unavailable', () => {
    render(card(false))
    expect(screen.getByText('Checking…')).toBeVisible()
    expect(screen.queryByText('Unavailable')).not.toBeInTheDocument()
})

it('does not double-fetch local links when removing a link with EnvironmentBootstrap mounted', async () => {
    const user = userEvent.setup()
    let linksGets = 0
    const backend = stubBackend({ links: [link('env-build', 'Build box')] })
    backend.replies[LINKS] = () => {
        linksGets += 1
        return undefined
    }
    render(<DialogProvider><EnvironmentBootstrap /><EnvironmentSwitcherBar /><EnvironmentLinksCard /></DialogProvider>)
    const removeButton = await screen.findByRole('button', { name: 'Remove Build box' })
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())

    const beforeRemoveGets = linksGets
    await user.click(removeButton)
    await confirmDialogButton(user, 'Remove')
    await screen.findByText('Removed Build box.')
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())

    // One pre-delete freshness check + one post-delete refreshLocalMachines (no duplicate bootstrap reload).
    expect(linksGets - beforeRemoveGets).toBe(2)
})

it('keeps Refresh disabled while an in-flight refresh finishes after toggling sharing', async () => {
    const user = userEvent.setup()
    let finishLinksRefresh: (() => void) | null = null
    let linksCalls = 0
    const backend = stubBackend({ sharing: { enabled: false, active: false } })
    backend.replies[LINKS] = () => {
        linksCalls += 1
        if (linksCalls === 2) {
            return new Promise<Response>((resolve) => {
                finishLinksRefresh = () => resolve(json({ links: backend.links }))
            })
        }
        return undefined
    }
    render(card())
    const toggle = await screen.findByRole('switch', { name: 'Share this machine on my network' })
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())

    await user.click(screen.getByRole('button', { name: 'Refresh' }))
    await waitFor(() => expect(finishLinksRefresh).not.toBeNull())
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeDisabled()

    await user.click(toggle)
    await confirmDialogButton(user, 'Turn on sharing')
    await screen.findByText('Sharing on')
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeDisabled()

    await act(async () => finishLinksRefresh?.())
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toBeEnabled())
})
