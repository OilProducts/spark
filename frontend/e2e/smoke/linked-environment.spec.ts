import { ownerSession } from '../fixtures/owner'
import { spawn, type ChildProcess } from 'node:child_process'
import { once } from 'node:events'
import { mkdirSync, mkdtempSync, realpathSync, rmSync } from 'node:fs'
import { createServer } from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, request, test, type APIRequestContext } from '@playwright/test'

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '..')
const targetDir = process.env.CARGO_TARGET_DIR ? path.resolve(repoRoot, process.env.CARGO_TARGET_DIR) : path.join(repoRoot, 'target')

// ponytail: the port is released before the peer binds it, as in playwright.config.ts; a lost race fails loudly.
const freePort = () => new Promise<number>((resolve, reject) => {
    const server = createServer()
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
        const address = server.address()
        server.close(() => (address && typeof address === 'object' ? resolve(address.port) : reject(new Error('no port'))))
    })
})

type LiveEvent = { url: string; type: string }

test('a linked Spark’s workspace loads and updates live through this Spark’s proxy', async ({ page }) => {
    // A second Spark, B, with its own home, beside the smoke server, A; the smoke server built its binary.
    const peerRoot = realpathSync(mkdtempSync(path.join(os.tmpdir(), 'spark-linked-peer-')))
    let peer: ChildProcess | undefined
    let peerApi: APIRequestContext | undefined
    let peerId = ''
    // Only links, local chats or projects made here are removed, so an earlier failure reports itself.
    let paired = false
    let localChat: { id: string; projectPath: string } | undefined
    let localBoardProject: string | undefined
    let localBoardBound = false
    try {
        const port = await freePort()
        const origin = `http://127.0.0.1:${port}`
        const env: NodeJS.ProcessEnv = {
            ...process.env,
            HOME: path.join(peerRoot, 'home'),
            SPARK_HOME: path.join(peerRoot, 'spark-home'),
            GIT_AUTHOR_NAME: 'Spark Smoke',
            GIT_AUTHOR_EMAIL: 'smoke@spark.invalid',
            GIT_COMMITTER_NAME: 'Spark Smoke',
            GIT_COMMITTER_EMAIL: 'smoke@spark.invalid',
            // B needs no agents: a probe of a real CLI runs in its own process group, outlives B and writes into its home.
            SPARK_CLAUDE_CODE_BIN: path.join(peerRoot, 'no-claude'),
            SPARK_CODEX_APP_SERVER_BIN: path.join(peerRoot, 'no-codex'),
        }
        delete env.SPARK_API_BASE_URL
        mkdirSync(env.HOME!, { recursive: true })
        let spawnError: Error | undefined
        peer = spawn(
            path.join(targetDir, 'debug', 'spark-server'),
            ['serve', '--host', '127.0.0.1', '--port', String(port), '--data-dir', env.SPARK_HOME!],
            { cwd: repoRoot, env, stdio: ['ignore', 'ignore', 'inherit'] },
        )
        peer.once('error', (error) => { spawnError = error })
        await expect.poll(async () => {
            if (spawnError || peer?.exitCode !== null) return `B is not running: ${spawnError?.message ?? `exit ${peer?.exitCode}`}`
            return (await fetch(`${origin}/environment`).catch(() => null))?.status
        }, { timeout: 60_000 }).toBe(200)
        peerApi = await request.newContext({ baseURL: origin, storageState: await ownerSession(origin, env.SPARK_HOME!) })
        peerId = (await (await peerApi.get('/environment')).json()).environment_id
        const local = await (await page.request.get('/environment')).json()
        expect(peerId).not.toBe(local.environment_id)

        // Pair A with B, and give B a project A does not have.
        const pairing = await peerApi.post('/workspace/api/environment/pairing-codes', { data: { label: 'Smoke A' } })
        expect(pairing.ok()).toBe(true)
        const linked = await page.request.post('/workspace/api/environments/links', {
            data: { origin, expected_id: peerId, code: (await pairing.json()).code, label: 'Peer B' },
        })
        expect(linked.ok(), await linked.text()).toBe(true)
        paired = true
        const projectPath = path.join(peerRoot, 'peer-project')
        mkdirSync(projectPath)
        expect((await peerApi.post('/workspace/api/projects/register', { data: { project_path: projectPath } })).ok()).toBe(true)

        // The page records each live event it receives, with the stream it came on.
        await page.addInitScript(() => {
            const received: Array<{ url: string; type: string }> = []
            Object.assign(window, { sparkLiveEvents: received })
            const Native = window.EventSource
            window.EventSource = class extends Native {
                constructor(url: string | URL, init?: EventSourceInit) {
                    super(url, init)
                    this.addEventListener('message', (event) => {
                        try {
                            received.push({ url: this.url, type: JSON.parse(event.data).type })
                        } catch {
                            // Not an envelope.
                        }
                    })
                }
            }
        })
        const liveEvents = () => page.evaluate(() => (window as unknown as { sparkLiveEvents: LiveEvent[] }).sparkLiveEvents)
        await page.goto('/')
        await page.getByTestId('activity-chats').click()
        const peerProject = page.locator(`[data-testid="chats-project-group"][data-project-path="${projectPath}"]`)
        await expect(page.getByTestId('chats-project-group').first()).toBeVisible()
        await expect(peerProject).toHaveCount(0)

        // B's tab opens B's workspace, its requests and live events relayed by A.
        const proxy = `/workspace/api/environments/links/${peerId}/proxy`
        const liveStream = `${proxy}/workspace/api/live/events`
        const isTriggerList = (url: string) => new URL(url).pathname === `${proxy}/workspace/api/triggers`
        const triggerLists = { sent: 0, settled: 0 }
        page.on('request', (sent) => { if (sent.method() === 'GET' && isTriggerList(sent.url())) triggerLists.sent += 1 })
        const settled = (done: { url: () => string; method: () => string }) => {
            if (done.method() === 'GET' && isTriggerList(done.url())) triggerLists.settled += 1
        }
        page.on('requestfinished', settled)
        page.on('requestfailed', settled)
        const projectsLoaded = page.waitForResponse((response) => new URL(response.url()).pathname === `${proxy}/workspace/api/projects` && response.ok())
        await page.getByTestId(`environment-tab-${peerId}`).click()
        await expect(page.getByTestId('remote-environment-indicator')).toHaveText('Remote · Peer B')
        await projectsLoaded
        // B's workspace opens on its own default view.
        await page.getByTestId('activity-chats').click()
        await expect(peerProject).toBeVisible()

        // B's triggers have loaded, from its live snapshot and any list request, before B changes them.
        await page.getByTestId('activity-triggers').click()
        await expect(page.getByTestId('triggers-panel')).toBeVisible()
        await expect.poll(async () => (await liveEvents()).some((event) => new URL(event.url).pathname === liveStream && event.type === 'trigger.snapshot')).toBe(true)
        await expect.poll(() => triggerLists.settled === triggerLists.sent).toBe(true)
        const listedBefore = triggerLists.sent

        // A trigger made on B shows in A's Triggers view as B's live event, relayed by A, with no list request.
        const peerChat = await peerApi.post('/workspace/api/conversations', { data: { project_path: projectPath } })
        expect(peerChat.ok(), await peerChat.text()).toBe(true)
        const { conversation_id, conversation_handle: peerHandle } = await peerChat.json()
        const created = await peerApi.post('/workspace/api/triggers', {
            data: {
                project_path: projectPath,
                name: 'Peer live trigger',
                enabled: true,
                source_type: 'webhook',
                action: { mode: 'conversation', conversation_id, message: 'Ping from webhook' },
                source: {},
            },
        })
        expect(created.ok(), await created.text()).toBe(true)
        await expect(page.getByTestId(`trigger-row-${(await created.json()).id}`)).toContainText('Peer live trigger')
        expect((await liveEvents()).filter((event) => event.type === 'trigger.upsert').map((event) => new URL(event.url).pathname)).toEqual([liveStream])
        expect(triggerLists.sent).toBe(listedBefore)

        // Real peer delivery from a local chat on A to B's chat links them in A's Overview agent graph.
        // Pause B's inbox first so delivery records the peer link without invoking B's disabled agent CLIs.
        expect((await peerApi.put(`/workspace/api/conversations/${encodeURIComponent(conversation_id)}/inbox`, { data: { paused: true } })).ok()).toBe(true)
        const createdLocal = await page.request.post('/workspace/api/conversations', { data: {} })
        expect(createdLocal.ok(), await createdLocal.text()).toBe(true)
        const { conversation_id: localChatId, conversation_handle: localHandle, project_path: localProjectPath } = await createdLocal.json()
        localChat = { id: localChatId, projectPath: localProjectPath }
        const delivered = await page.request.post(
            `/workspace/api/conversations/by-handle/${encodeURIComponent(`${peerHandle}@${peerId}`)}/messages`,
            { data: { conversation_handle: localHandle, message: 'Check the linked workspace.' } },
        )
        expect(delivered.status(), await delivered.text()).toBe(202)

        await page.getByTestId('environment-tab-local').click()
        await expect(page.getByTestId('remote-environment-indicator')).toHaveCount(0)
        await page.getByTestId('activity-overview').click()
        await expect(page.getByTestId('overview-view')).toBeVisible()
        await page.getByRole('button', { name: 'Agent graph', exact: true }).click()

        const graph = page.getByRole('dialog', { name: 'Agent graph' })
        await expect(graph.locator('.react-flow__node')).toHaveCount(2)
        await expect(graph.locator('.react-flow__edge')).toHaveCount(1)
        const remoteCard = graph.locator('.react-flow__node button').filter({ has: page.getByTitle('Peer B') })
        await expect(remoteCard).toHaveCount(1)
        await expect(remoteCard.getByTitle('Peer B')).toHaveText('Peer B')
        await expect(remoteCard).toContainText(peerHandle)
        await expect(graph.getByText('1 message')).toBeVisible()
        await graph.getByRole('button', { name: 'Chat controls' }).click()
        const controls = page.getByRole('dialog', { name: 'Chat controls' })
        await expect(controls.getByRole('checkbox')).toHaveCount(1)
        await expect(controls).toContainText(localHandle)
        await page.keyboard.press('Escape')
        await remoteCard.click()

        await expect(graph).toHaveCount(0)
        await expect(page.getByTestId('remote-environment-indicator')).toHaveText('Remote · Peer B')
        await expect(page.getByTestId('activity-chats')).toHaveAttribute('aria-current', 'page')
        await expect(peerProject).toBeVisible()
        await expect(page.locator(`[data-testid="chats-chat-row"][data-conversation-id="${conversation_id}"]`)).toHaveAttribute('aria-current', 'true')

        // B has no reverse link. The UI served by A can still open its own sender from B's graph.
        await page.getByRole('button', { name: 'Agent graph', exact: true }).click()
        await graph.getByRole('button', { name: 'List', exact: true }).click()
        await expect(graph.getByRole('button', { name: 'Chat controls' })).toHaveCount(0)
        await graph.getByRole('list').getByRole('button').filter({ hasText: localHandle }).click()
        await expect(page.getByTestId('remote-environment-indicator')).toHaveCount(0)
        await expect(page.locator(`[data-testid="chats-chat-row"][data-conversation-id="${localChatId}"]`)).toHaveAttribute('aria-current', 'true')

        // Shared board: register an isolated local project on A with its own local topic, post directly
        // to Peer B's hosted board through Peer B's tab, then join the local project to Peer B's board,
        // read and reply locally, and verify leaving restores the original local board.
        const boardProjectPath = path.join(peerRoot, 'local-board-project')
        mkdirSync(boardProjectPath)
        const registeredLocalBoard = await page.request.post('/workspace/api/projects/register', {
            data: { project_path: boardProjectPath },
        })
        expect(registeredLocalBoard.ok(), await registeredLocalBoard.text()).toBe(true)
        localBoardProject = boardProjectPath

        const localTopic = await page.request.post('/workspace/api/board', {
            data: {
                project_path: boardProjectPath,
                subject: 'Local gallery notes',
                message: 'Original local board content.',
            },
        })
        expect(localTopic.ok(), await localTopic.text()).toBe(true)

        // Remote user posts directly to Peer B's hosted board via Peer B's tab.
        const peerBoardProjectsLoaded = page.waitForResponse(
            (response) => new URL(response.url()).pathname === `${proxy}/workspace/api/projects` && response.ok(),
        )
        await page.getByTestId(`environment-tab-${peerId}`).click()
        await expect(page.getByTestId('remote-environment-indicator')).toHaveText('Remote · Peer B')
        await peerBoardProjectsLoaded

        await page.getByTestId('activity-board').click()
        const board = page.getByTestId('board-view')
        await expect(board).toBeVisible()
        const projectPicker = board.getByLabel('Project', { exact: true })
        await projectPicker.selectOption(projectPath)
        await expect(board.getByTestId('board-host')).toHaveText('Hosted by Peer B')
        await expect(board.getByRole('button', { name: 'Join shared board' })).toHaveCount(0)

        await board.getByRole('button', { name: 'New topic' }).click()
        await board.getByLabel('Subject').fill('Peer hosted launch plan')
        await board.getByLabel('Message').fill('Posted directly from A through Peer B tab.')
        await board.getByRole('button', { name: 'Post topic' }).click()
        await expect(board.getByRole('heading', { name: 'Peer hosted launch plan' })).toBeVisible()
        await expect(board.getByText('Posted directly from A through Peer B tab.')).toBeVisible()
        await expect(board.locator(`[title="user@${local.environment_id}"]`).first()).toBeVisible()
        await expect(board.getByText(/To follow replies/)).toHaveCount(0)

        // Switch back to A, join the isolated local project to Peer B's hosted board, and reply locally.
        const localBoardProjectsLoaded = page.waitForResponse(
            (response) => new URL(response.url()).pathname === '/workspace/api/projects' && response.ok(),
        )
        await page.getByTestId('environment-tab-local').click()
        await expect(page.getByTestId('remote-environment-indicator')).toHaveCount(0)
        await localBoardProjectsLoaded

        await page.getByTestId('activity-board').click()
        await expect(board).toBeVisible()
        await projectPicker.selectOption(boardProjectPath)
        await expect(board.getByRole('button', { name: /Local gallery notes/ })).toBeVisible()

        await board.getByRole('button', { name: 'Join shared board' }).click()
        await board.getByLabel('Host machine').selectOption(peerId)
        await board.getByLabel('Host project').fill(projectPath)
        localBoardBound = true
        await board.getByRole('button', { name: 'Join board' }).click()

        await expect(board.getByTestId('board-host')).toHaveText(`Hosted by Peer B · ${projectPath}`)
        await expect(board.getByRole('button', { name: /Local gallery notes/ })).toHaveCount(0)
        await expect(board.getByRole('button', { name: /Peer hosted launch plan/ })).toBeVisible()

        // Other local projects on A remain isolated on their own local boards.
        const otherBinding = await page.request.get(
            `/workspace/api/board/binding?project_path=${encodeURIComponent(localProjectPath)}`,
        )
        expect(otherBinding.ok(), await otherBinding.text()).toBe(true)
        expect((await otherBinding.json()).binding).toBeNull()

        await board.getByRole('button', { name: /Peer hosted launch plan/ }).click()
        await expect(board.getByText('Posted directly from A through Peer B tab.')).toBeVisible()
        await expect(board.getByText(/To follow replies/)).toContainText(/topic ID \d+/)
        await board.getByLabel('Reply', { exact: true }).fill('Replying locally through the joined project.')
        await board.getByRole('button', { name: 'Post reply' }).click()
        await expect(board.getByText('Replying locally through the joined project.')).toBeVisible()
        await expect(board.getByRole('heading', { name: 'Replies (1)', exact: true })).toBeVisible()

        // Confirm Peer B stores the reply with A's qualified author.
        const peerTopics = await peerApi.get(`/workspace/api/board?project_path=${encodeURIComponent(projectPath)}`)
        expect(peerTopics.ok(), await peerTopics.text()).toBe(true)
        const hostedTopic = (await peerTopics.json()).topics.find(
            (item: { subject: string }) => item.subject === 'Peer hosted launch plan',
        )
        expect(hostedTopic).toBeDefined()
        expect(hostedTopic.reply_count).toBe(1)
        const peerThread = await peerApi.get(
            `/workspace/api/board/${hostedTopic.id}?project_path=${encodeURIComponent(projectPath)}`,
        )
        expect(peerThread.ok(), await peerThread.text()).toBe(true)
        expect((await peerThread.json()).replies).toEqual([
            expect.objectContaining({
                author: `user@${local.environment_id}`,
                message: 'Replying locally through the joined project.',
            }),
        ])

        // Leaving restores the original local board without moving hosted topics or replies.
        await board.getByRole('button', { name: 'Leave shared board' }).click()
        await page.getByRole('alertdialog').getByRole('button', { name: 'Leave board' }).click()
        await expect(board.getByRole('button', { name: 'Join shared board' })).toBeVisible()
        const leftBinding = await page.request.get(
            `/workspace/api/board/binding?project_path=${encodeURIComponent(boardProjectPath)}`,
        )
        expect(leftBinding.ok(), await leftBinding.text()).toBe(true)
        expect((await leftBinding.json()).binding).toBeNull()
        localBoardBound = false
        await expect(board.getByTestId('board-host')).not.toContainText('Peer B')
        await expect(board.getByRole('button', { name: /Peer hosted launch plan/ })).toHaveCount(0)
        await expect(board.getByRole('button', { name: /Local gallery notes/ })).toBeVisible()
        await board.getByRole('button', { name: /Local gallery notes/ }).click()
        await expect(board.getByText('Original local board content.')).toBeVisible()

        await test.step('verify the linked desktop version after a restart drops the install response', async () => {
            // B is headless. Keep the real pairing and simulate only its Desktop capability and installer.
            const descriptor = await (await page.request.get(`${proxy}/workspace/api/environment`)).json()
            expect(descriptor.desktop_updates).not.toBe(true)
            const version = '99.0.0'
            const installs: unknown[] = []
            let downtimeChecks = 0
            await page.route(`**${proxy}/workspace/api/environment`, async route => {
                if (installs.length && ++downtimeChecks === 1) {
                    return route.fulfill({ status: 503, json: { detail: 'Restarting' } })
                }
                await route.fulfill({ json: {
                    ...descriptor, desktop_updates: true,
                    spark_version: installs.length ? version : descriptor.spark_version,
                } })
            })
            await page.route(`**${proxy}/environment/desktop-update`, async route => {
                const body = route.request().postDataJSON()
                if (body.action === 'install') {
                    installs.push(body)
                    return route.abort()
                }
                await route.fulfill({ json: {
                    current_version: descriptor.spark_version,
                    state: body.action === 'check' ? { kind: 'available', version } : { kind: 'idle' },
                } })
            })
            await page.getByTestId(`environment-tab-${peerId}`).click()
            await expect(page.getByTestId('remote-environment-indicator')).toHaveText('Remote · Peer B')
            await page.getByTestId('activity-settings').click()
            await page.getByRole('tab', { name: 'System', exact: true }).click()
            const card = page.getByTestId('desktop-updates-card')
            await card.getByRole('button', { name: 'Check for updates' }).click()
            await card.getByRole('button', { name: 'Restart to update' }).click()
            const confirm = page.getByRole('alertdialog', { name: `Update Peer B to v${version}?` })
            await confirm.getByRole('button', { name: 'Restart to update' }).click()
            await expect(card).toContainText('Install unconfirmed')
            await expect(card).toContainText(`Peer B is running v${version}.`)
            expect(downtimeChecks).toBeGreaterThan(1)
            expect(installs).toEqual([{ environment_id: peerId, action: 'install', expected_version: version, force_with_active_work: false }])
            await page.getByTestId('environment-tab-local').click()
            await expect(page.getByTestId('remote-environment-indicator')).toHaveCount(0)
            await expect(card).toHaveCount(0)
        })
    } finally {
        try {
            // Later specs share A, so the local board binding/project, local chat and link go first;
            // B and its home go whatever happens here.
            try {
                if (localBoardProject) {
                    try {
                        if (localBoardBound) {
                            const unbound = await page.request.delete(
                                `/workspace/api/board/binding?project_path=${encodeURIComponent(localBoardProject)}`,
                            )
                            expect(unbound.ok(), await unbound.text()).toBe(true)
                        }
                    } finally {
                        const deletedProject = await page.request.delete(
                            `/workspace/api/projects?project_path=${encodeURIComponent(localBoardProject)}`,
                        )
                        expect(deletedProject.ok(), await deletedProject.text()).toBe(true)
                    }
                }
            } finally {
                try {
                    if (localChat) {
                        const deleted = await page.request.delete(
                            `/workspace/api/conversations/${encodeURIComponent(localChat.id)}?project_path=${encodeURIComponent(localChat.projectPath)}`,
                        )
                        expect(deleted.ok(), await deleted.text()).toBe(true)
                    }
                } finally {
                    if (paired) {
                        const unlinked = await page.request.delete(`/workspace/api/environments/links/${encodeURIComponent(peerId)}`)
                        expect(unlinked.ok(), await unlinked.text()).toBe(true)
                    }
                }
            }
        } finally {
            await peerApi?.dispose().catch(() => {})
            if (peer?.pid !== undefined && peer.exitCode === null && peer.signalCode === null) {
                const exited = once(peer, 'exit')
                peer.kill('SIGKILL')
                await exited
            }
            rmSync(peerRoot, { recursive: true, force: true, maxRetries: 5 })
        }
    }
})
