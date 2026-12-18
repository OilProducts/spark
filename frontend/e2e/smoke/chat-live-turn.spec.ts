import { mkdirSync, rmSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from '@playwright/test'
import { conversationBatch, conversationRow, conversationRowOf, liveFrame, summarySnapshot } from '../fixtures/smoke-helpers'

// The smoke server runs chat turns on the fake Codex app-server in gated mode
// (see scripts/run-rust-smoke-server.mjs); this test opens its gates.
const tmpRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..', `.tmp-ui-smoke-${process.env.SPARK_UI_SMOKE_PORT}`)
const openGate = (name: string) => {
    mkdirSync(path.join(tmpRoot, 'gates'), { recursive: true })
    writeFileSync(path.join(tmpRoot, 'gates', name), '')
}
const closeGates = () => rmSync(path.join(tmpRoot, 'gates'), { recursive: true, force: true })
const smokeFlow = {
    schema_version: '2',
    id: 'live-turn-smoke',
    title: 'Live turn smoke',
    nodes: {
        start: {
            kind: 'start',
            label: 'Start',
            config: { kind: 'start' },
            routes: { next: { to: 'done', description: 'Enter the first workflow step.' } },
        },
        done: { kind: 'exit', label: 'Done', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } } },
    },
}

test('a long chat turn keeps rendering live updates after it launches a flow partway through', async ({ page }) => {
    test.setTimeout(180_000)
    const projectPath = path.join(tmpRoot, 'projects', 'live-turn')
    mkdirSync(projectPath, { recursive: true })
    expect((await page.request.post('/workspace/api/projects/register', { data: { project_path: projectPath } })).ok()).toBe(true)
    // A second project, to leave the chat for mid-turn.
    const otherProject = path.join(tmpRoot, 'projects', 'live-turn-other')
    mkdirSync(otherProject, { recursive: true })
    expect((await page.request.post('/workspace/api/projects/register', { data: { project_path: otherProject } })).ok()).toBe(true)
    expect((await page.request.post('/attractor/api/flows', { data: { name: 'live-turn-smoke', flow: smokeFlow, project_path: projectPath } })).ok()).toBe(true)
    await page.addInitScript(({ projectPath }) => {
        localStorage.setItem('spark.ui_route_state', JSON.stringify({ viewMode: 'projects', activeProjectPath: projectPath, activeFlow: null }))
    }, { projectPath })
    await page.goto('/')
    await page.getByTestId('activity-chats').click()

    const turnPosted = page.waitForRequest((request) => request.method() === 'POST' && /\/workspace\/api\/conversations\/[^/]+\/turns$/.test(request.url()))
    await page.getByTestId('project-ai-conversation-input').fill('Take your time and launch the flow.')
    await page.getByTestId('project-ai-conversation-send-button').click()
    const conversationId = (await turnPosted).url().split('/').at(-2)!
    const history = page.getByTestId('project-ai-conversation-history-list')
    await expect(history).toContainText('Planning the work.')
    await expect(history).toContainText('Half done.')
    // The Chats icon shows the turn running, and clears when it ends.
    await expect(page.getByTestId('activity-chats-dot')).toHaveAttribute('data-dot', 'running')

    // From here on, content must arrive over the live stream, not by refetching the conversation page.
    let snapshotFetches = 0
    page.on('request', (request) => {
        if (request.method() === 'GET' && request.url().includes(`/workspace/api/conversations/${conversationId}?`)) {
            snapshotFetches += 1
        }
    })

    // The agent launches a flow mid-turn, as the spark CLI does: a real artifact commit published as live row changes.
    const opened = await (await page.request.get(`/workspace/api/conversations/${conversationId}?project_path=${encodeURIComponent(projectPath)}`)).json()
    const launched = await page.request.post('/workspace/api/runs/launch', {
        data: { flow_name: 'live-turn-smoke', summary: 'Launch the live turn smoke flow.', conversation_handle: conversationRowOf(opened)!.payload.handle },
    })
    expect(launched.ok()).toBe(true)
    await expect(history).toContainText('live-turn-smoke')
    await expect(history).toContainText('Planning the work.')
    await expect(history).toContainText('Half done.')

    openGate('continue')
    await expect(history).toContainText('Half done. Still going.')
    await expect(history).toContainText('Planning the work.')
    await expect(history).toContainText('live-turn-smoke')
    expect(snapshotFetches).toBe(0)

    // Leaving the chat for one in another project keeps the dot until the turn ends there.
    const otherGroup = page.locator(`[data-testid="chats-project-group"][data-project-path="${otherProject}"]`)
    await otherGroup.hover()
    await otherGroup.getByTestId('chats-project-new-chat').click()
    await expect(page.getByTestId('chat-project')).toContainText('live-turn-other')
    await page.waitForTimeout(3_000)
    await expect(page.getByTestId('activity-chats-dot')).toHaveAttribute('data-dot', 'running')
    await page.getByTestId('activity-runs').click()
    await expect(page.getByTestId('activity-chats-dot')).toHaveAttribute('data-dot', 'running')

    openGate('finish')
    await expect(page.getByTestId('activity-chats-dot')).toHaveCount(0)
    await page.getByTestId('activity-chats').click()
    const liveGroup = page.locator(`[data-testid="chats-project-group"][data-project-path="${projectPath}"]`)
    await liveGroup.locator('[data-testid="chats-chat-row"]:not([data-standing-role])').first().click()
    // The finished run's report was sent into the running turn, so it sits before the output that followed it.
    await expect(history).toContainText(/Half done\. Still going\.[\s\S]*Launch the live turn smoke flow\. ended · Completed[^\n]*Sent into the running turn[\s\S]*All done\./)
    await expect(page.getByTestId('project-chat-stop')).toHaveCount(0)
    await expect(page.getByTestId('activity-chats-dot')).toHaveCount(0)
})

test('the Chats dot follows a turn started in another tab, across a reload, until it ends while another view is open', async ({ page }) => {
    test.setTimeout(180_000)
    closeGates()
    try {
        const projectPath = path.join(tmpRoot, 'projects', 'other-tab-turn')
        mkdirSync(projectPath, { recursive: true })
        expect((await page.request.post('/workspace/api/projects/register', { data: { project_path: projectPath } })).ok()).toBe(true)
        await page.addInitScript(() => {
            localStorage.setItem('spark.ui_route_state', JSON.stringify({ viewMode: 'runs', activeProjectPath: null, activeFlow: null }))
        })
        await page.goto('/')
        await expect(page.getByTestId('activity-chats')).toBeVisible()
        await expect(page.getByTestId('activity-chats-dot')).toHaveCount(0)

        // Another tab starts a long turn.
        const other = await page.context().newPage()
        await other.addInitScript(({ projectPath }) => {
            localStorage.setItem('spark.ui_route_state', JSON.stringify({ viewMode: 'projects', activeProjectPath: projectPath, activeFlow: null }))
        }, { projectPath })
        await other.goto('/')
        await other.getByTestId('activity-chats').click()
        await other.getByTestId('project-ai-conversation-input').fill('Take your time.')
        await other.getByTestId('project-ai-conversation-send-button').click()
        await expect(other.getByTestId('project-ai-conversation-history-list')).toContainText('Half done.')
        await other.close()

        await expect(page.getByTestId('activity-chats-dot')).toHaveAttribute('data-dot', 'running', { timeout: 15_000 })
        await page.reload()
        await expect(page.getByTestId('activity-chats-dot')).toHaveAttribute('data-dot', 'running', { timeout: 15_000 })

        openGate('continue')
        openGate('finish')
        await expect(page.getByTestId('activity-chats-dot')).toHaveCount(0, { timeout: 15_000 })
    } finally {
        openGate('continue')
        openGate('finish')
    }
})

test('a rejected chat send leaves the Chats dot clear', async ({ page }) => {
    const projectPath = path.join(tmpRoot, 'projects', 'rejected-send')
    mkdirSync(projectPath, { recursive: true })
    expect((await page.request.post('/workspace/api/projects/register', { data: { project_path: projectPath } })).ok()).toBe(true)
    await page.route(/\/workspace\/api\/conversations\/[^/]+\/turns$/, (route) => route.request().method() === 'POST'
        ? route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ detail: 'Turn rejected.' }) })
        : route.continue())
    await page.addInitScript(({ projectPath }) => {
        localStorage.setItem('spark.ui_route_state', JSON.stringify({ viewMode: 'projects', activeProjectPath: projectPath, activeFlow: null }))
    }, { projectPath })
    // Hold the project registry until the text is typed: the restored chat must keep it once the registry loads.
    let releaseRegistry = () => {}
    const registryHeld = new Promise<void>((resolve) => { releaseRegistry = resolve })
    await page.route('**/workspace/api/projects', async (route) => {
        if (route.request().method() === 'GET') await registryHeld
        await route.continue()
    })
    await page.goto('/')
    await page.getByTestId('activity-chats').click()
    const input = page.getByTestId('project-ai-conversation-input')
    await input.fill('This send fails.')
    const registryLoaded = page.waitForResponse((response) => response.request().method() === 'GET' && response.url().endsWith('/workspace/api/projects'))
    releaseRegistry()
    await registryLoaded
    await expect(page.getByTestId('chat-project')).toContainText('rejected-send')
    await expect(input).toHaveValue('This send fails.')
    await page.getByTestId('project-ai-conversation-send-button').click()
    await expect(page.getByTestId('project-panel-error')).toBeVisible()
    await expect(page.getByTestId('activity-chats-dot')).toHaveCount(0)
})

test('reopening on Runs shows a running chat behind three newer finished ones, and clears it once the live stream reports it finished', async ({ page }) => {
    const projectPath = '/tmp/older-running-chat'
    const timestamp = '2026-09-10T00:00:00Z'
    let finished = () => {}
    const chatFinished = new Promise<void>((resolve) => { finished = resolve })
    let done = false
    // Only the oldest chat runs; the server reports it on the summary.
    const chat = (index: number) => ({
        conversation_id: `older-running-${index}`, project_path: projectPath, title: `Chat ${index}`,
        created_at: timestamp, updated_at: `2026-09-10T0${9 - index}:00:00Z`,
        revision: index === 4 && done ? 3 : 2, running: index === 4 && !done,
    })
    await page.route('**/workspace/api/projects', (route) => route.request().method() === 'GET' ? route.fulfill({ json: [{
        project_id: 'older-running', project_path: projectPath, display_name: 'Older running', created_at: timestamp,
        last_opened_at: timestamp, last_accessed_at: timestamp, is_favorite: false, active_conversation_id: null,
    }] }) : route.continue())
    await page.route('**/workspace/api/projects/metadata**', (route) => route.fulfill({ json: { name: 'Older running', directory: projectPath, branch: 'main', commit: 'smoke' } }))
    await page.route('**/workspace/api/projects/conversations**', (route) => route.fulfill({
        json: summarySnapshot([1, 2, 3, 4].map(chat), new URL(route.request().url()).searchParams.get('project_path')),
    }))
    // The live stream stays silent until the chat ends, then publishes its summary at a higher revision.
    // A cursorless connection opens with the summary snapshot it catches up from; a reconnect resumes after its cursor.
    await page.route('**/workspace/api/live/events**', async (route) => {
        await chatFinished
        const cursor = new URL(route.request().url()).searchParams.get('conversations_revision')
        const opening = cursor ? '' : liveFrame('conversations.snapshot', summarySnapshot([1, 2, 3].map(chat).concat({ ...chat(4), revision: 2, running: true })))
        const caughtUp = cursor !== null && BigInt(cursor) >= 3n
        await route.fulfill({ contentType: 'text/event-stream', body: caughtUp ? '' : opening + liveFrame('conversations.changes', conversationBatch([conversationRow(chat(4))], cursor ?? '2')) })
    })
    const snapshotRequests: string[] = []
    page.on('request', (request) => {
        if (request.url().includes('/workspace/api/conversations/older-running-')) snapshotRequests.push(request.url())
    })
    await page.addInitScript(() => {
        localStorage.setItem('spark.ui_route_state', JSON.stringify({ viewMode: 'runs', activeProjectPath: null, activeFlow: null }))
    })
    await page.goto('/')
    await expect(page.getByTestId('activity-chats')).toBeVisible()
    await expect(page.getByTestId('activity-chats-dot')).toHaveAttribute('data-dot', 'running')

    done = true
    finished()
    await expect(page.getByTestId('activity-chats-dot')).toHaveCount(0)
    expect(snapshotRequests).toEqual([])
})

test('an opened standing role keeps its row, and its state chip follows stop and start live', async ({ page }) => {
    const projectPath = path.join(tmpRoot, 'projects', 'standing-role-row')
    mkdirSync(projectPath, { recursive: true })
    expect((await page.request.post('/workspace/api/projects/register', { data: { project_path: projectPath } })).ok()).toBe(true)
    const control = (action: string) => page.request.post(`/workspace/api/roles/coordinator/${action}?project_path=${encodeURIComponent(projectPath)}`)
    // A role has a row once started; its first turn runs through the gates.
    openGate('continue')
    openGate('finish')
    expect((await control('start')).ok()).toBe(true)
    await page.addInitScript(({ projectPath }) => {
        localStorage.setItem('spark.ui_route_state', JSON.stringify({ viewMode: 'projects', activeProjectPath: projectPath, activeFlow: null }))
    }, { projectPath })
    await page.goto('/')
    await page.getByTestId('activity-chats').click()
    const group = page.locator(`[data-testid="chats-project-group"][data-project-path="${projectPath}"]`)
    const row = group.locator('[data-testid="chats-chat-row"][data-standing-role="coordinator"]')
    await row.click()
    await expect(page.getByTestId('project-ai-conversation-input')).toBeVisible()
    await expect(row).toContainText('Coordinator')
    await expect(row.getByTestId('standing-role-state')).toHaveText('idle')
    const conversationId = await row.getAttribute('data-conversation-id')
    await expect(page.getByTestId(`project-thread-delete-${conversationId}`)).toHaveCount(0)

    expect((await control('stop')).ok()).toBe(true)
    await expect(row.getByTestId('standing-role-state')).toHaveText('stopped')
    expect((await control('start')).ok()).toBe(true)
    await expect(row.getByTestId('standing-role-state')).toHaveText('idle')
    await expect(row).toContainText('Coordinator')
})

test('an Inbox answer reaches the asking chat once, after the owner resumes delivery', async ({ page }) => {
    const project_path = path.join(tmpRoot, 'projects', 'museum')
    mkdirSync(project_path, { recursive: true })
    const post = async (route: string, data: unknown) => {
        const response = await page.request.post('/workspace/api/' + route, { data })
        expect(response.ok(), await response.text()).toBe(true)
        return response.json()
    }
    await post('projects/register', { project_path })
    try {
        const { conversation_id, conversation_handle } = await post('conversations', { project_path })
        const inbox = `/workspace/api/conversations/${conversation_id}/inbox`
        expect((await page.request.put(inbox, { data: { paused: true } })).ok()).toBe(true)
        await page.goto('/')
        await page.getByTestId('activity-overview').click()
        const question = 'Which date should appear on the invitation?'
        const request = await post('conversation-requests', { conversation_handle, to: 'user', message: question })
        const item = page.getByTestId('overview-needs-you-item').filter({ hasText: question })
        await item.click()
        const reply = page.getByTestId('user-request-reply-input')
        await expect(reply).toBeFocused()
        await reply.fill('August 11')
        await page.getByTestId('user-request-reply-submit').click()
        await expect(item).toHaveCount(0)
        const transcript = async () => (await page.request.get(`/workspace/api/conversations/by-handle/${conversation_handle}`)).text()
        expect(await transcript()).not.toContain('August 11')

        openGate('continue')
        openGate('finish')
        await page.keyboard.press('Escape')
        await page.getByRole('button', { name: 'Agent graph', exact: true }).click()
        await page.getByLabel('Focus conversation').selectOption(conversation_id)
        await page.getByRole('button', { name: 'Chat controls' }).click()
        const controls = page.getByRole('dialog', { name: 'Chat controls' })
        await controls.getByRole('checkbox', { name: new RegExp(conversation_handle) }).check()
        await controls.getByRole('button', { name: 'Resume (1)' }).click()
        await expect(controls.getByRole('status')).toContainText('Resumed delivery for 1 of 1')
        await expect.poll(transcript).toContain('August 11')
        expect((await transcript()).split(`User reply to ${request.id}`)).toHaveLength(2)
    } finally {
        await page.request.delete(`/workspace/api/projects?project_path=${encodeURIComponent(project_path)}`)
    }
})
