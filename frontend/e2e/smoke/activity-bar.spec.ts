import { mkdirSync, rmSync } from 'node:fs'
import { expect, test, type Page, type TestInfo } from '@playwright/test'
import { ensureScreenshotDir, screenshotPath } from '../fixtures/smoke-helpers'

const group = (page: Page, projectPath: string) => page.locator(`[data-testid="chats-project-group"][data-project-path="${projectPath}"]`)

async function seedProjects(page: Page, testInfo: TestInfo) {
    const alpha = testInfo.outputPath('alpha-project')
    const beta = testInfo.outputPath('beta-project')
    for (const project of [alpha, beta]) {
        mkdirSync(project, { recursive: true })
        expect((await page.request.post('/workspace/api/projects/register', { data: { project_path: project } })).ok()).toBeTruthy()
    }
    const home = (await (await page.request.get('/workspace/api/projects')).json()).find((entry: { is_default: boolean }) => entry.is_default)
    return { alpha, beta, home: home.project_path as string }
}

const createChat = async (page: Page, projectPath: string, id: string) => {
    expect((await page.request.put(`/workspace/api/conversations/${id}/settings`, { data: { project_path: projectPath, expected_revision: '0' } })).ok()).toBeTruthy()
}

test.beforeAll(() => {
    ensureScreenshotDir()
})

test('every activity-bar view opens its panel with items from more than one project, and no top tabs or project selector remain', async ({ page }, testInfo) => {
    const { alpha, beta, home } = await seedProjects(page, testInfo)
    const stamp = Date.now()
    const alphaChat = `conversation-alpha-${stamp}`
    const betaChat = `conversation-beta-${stamp}`
    await createChat(page, home, `conversation-home-${stamp}`)
    await createChat(page, alpha, alphaChat)
    await createChat(page, beta, betaChat)
    const createTrigger = async (projectPath: string, name: string, conversationId: string) => {
        const response = await page.request.post('/workspace/api/triggers', { data: {
            project_path: projectPath, name, enabled: false, source_type: 'schedule',
            action: { mode: 'conversation', conversation_id: conversationId, message: '' },
            source: { kind: 'interval', interval_seconds: 3600 },
        } })
        expect(response.ok(), await response.text()).toBeTruthy()
        return response
    }
    const alphaTrigger = await createTrigger(alpha, `Alpha target ${stamp}`, alphaChat)
    const betaTrigger = await createTrigger(beta, `Beta target ${stamp}`, betaChat)

    try {
        await page.goto('/')
        await page.getByTestId('activity-chats').click()
        await expect(page.getByTestId('activity-bar')).toBeVisible()
        await expect(page.getByTestId('activity-runs')).toHaveCount(0)
        await expect(page.getByTestId('activity-flows')).toHaveCount(0)
        await expect(page.getByTestId('view-mode-tabs')).toHaveCount(0)
        await expect(page.getByTestId('top-nav-project-switcher')).toHaveCount(0)
        await expect(page.getByTestId('top-nav-project-settings-button')).toHaveCount(0)

        // Chats: grouped by project, Home first.
        await expect(page.getByTestId('chats-project-group').first()).toHaveAttribute('data-project-path', home)
        await expect(group(page, home).locator('[data-testid="chats-chat-row"]')).not.toHaveCount(0)
        await group(page, alpha).getByTestId('chats-project-toggle').click()
        await expect(group(page, alpha).locator('[data-testid="chats-chat-row"]')).toHaveCount(1)
        await page.screenshot({ path: screenshotPath('20a-activity-chats.png'), fullPage: true })

        // Triggers: every project's triggers, each naming the project that holds it.
        await page.getByTestId('activity-triggers').click()
        const triggers = page.getByTestId('triggers-view').getByTestId('side-panel')
        const alphaRow = triggers.getByRole('button', { name: new RegExp(`Alpha target ${stamp}`) })
        const betaRow = triggers.getByRole('button', { name: new RegExp(`Beta target ${stamp}`) })
        await expect(alphaRow).toContainText('alpha-project')
        await expect(betaRow).toContainText('beta-project')
        // The selected trigger survives a reload, whichever row it is.
        for (const row of [betaRow, alphaRow]) {
            await row.click()
            await expect(row).toHaveAttribute('aria-current', 'true')
            await page.reload()
            await page.getByTestId('activity-triggers').click()
            await expect(row).toHaveAttribute('aria-current', 'true')
        }
        await page.screenshot({ path: screenshotPath('20b-activity-triggers.png'), fullPage: true })

        // Settings and Overview remain reachable from the activity bar.
        await page.getByTestId('activity-settings').click()
        await expect(page.getByTestId('settings-panel')).toBeVisible()
        await page.getByTestId('activity-overview').click()
        await expect(page.getByTestId('overview-view')).toBeVisible()
    } finally {
        for (const created of [alphaTrigger, betaTrigger]) {
            const { id, revision, project_path: projectPath } = await created.json()
            await page.request.delete(`/workspace/api/triggers/${id}?project_path=${encodeURIComponent(projectPath)}&expected_revision=${encodeURIComponent(revision)}`).catch(() => undefined)
        }
    }
})

test('a new chat in a project opens empty there and its header names it', async ({ page }, testInfo) => {
    const { alpha } = await seedProjects(page, testInfo)
    await page.goto('/')
    await page.getByTestId('activity-chats').click()
    const alphaGroup = group(page, alpha)
    await alphaGroup.hover()
    await alphaGroup.getByTestId('chats-project-new-chat').click()
    // It opens empty, as a chat in an empty project does; nothing is saved until its first message.
    await expect(page.getByText('New chat in alpha-project')).toBeVisible()
    await expect(alphaGroup.getByTestId('chats-chat-row')).toHaveCount(0)
    await expect(page.getByTestId('chat-project')).toContainText('alpha-project')
    await expect(page.getByTestId('new-chat-project-button')).toHaveText(/^in\s*alpha-project$/)

    // "+ New" asks which project, Home first then recent projects.
    await page.getByTestId('project-thread-new-button').click()
    const picker = page.getByTestId('new-chat-project-picker')
    await expect(picker).toBeVisible()
    await expect(picker.getByTestId('project-picker-item').first()).toContainText('Home')
    await page.keyboard.press('Escape')
})

test('a project prompt scrolls on a short narrow viewport, so the last project can be picked', async ({ page }, testInfo) => {
    await seedProjects(page, testInfo)
    const extras = Array.from({ length: 16 }, (_, index) => testInfo.outputPath(`extra-project-${String(index).padStart(2, '0')}`))
    for (const project of extras) {
        mkdirSync(project, { recursive: true })
        expect((await page.request.post('/workspace/api/projects/register', { data: { project_path: project } })).ok()).toBeTruthy()
    }
    try {
        await page.setViewportSize({ width: 390, height: 600 })
        await page.goto('/')
        await page.getByTestId('activity-chats').click()
        await page.getByTestId('project-thread-new-button').click()
        const picker = page.getByTestId('new-chat-project-picker')
        const box = await picker.boundingBox()
        expect(box!.y + box!.height).toBeLessThanOrEqual(600)
        const last = picker.locator('[data-testid="project-picker-item"]:not([data-disabled])').last()
        const lastPath = await last.getAttribute('data-project-path')
        await last.click()
        await expect(page.getByTestId('chat-project')).toContainText(lastPath!.split('/').pop()!)
    } finally {
        for (const project of extras) {
            await page.request.delete(`/workspace/api/projects?project_path=${encodeURIComponent(project)}`).catch(() => undefined)
        }
    }
})

test('each chat keeps its unsent draft across chats in other projects, and a new chat starts empty', async ({ page }, testInfo) => {
    const { alpha, beta } = await seedProjects(page, testInfo)
    const stamp = Date.now()
    await createChat(page, alpha, `conversation-alpha-${stamp}`)
    await createChat(page, beta, `conversation-beta-${stamp}`)
    await page.goto('/')
    await page.getByTestId('activity-chats').click()
    const composer = page.getByTestId('project-ai-conversation-input')
    const openChat = async (projectPath: string, id: string) => {
        const rows = group(page, projectPath).locator('[data-testid="chats-chat-row"]')
        if (await rows.count() === 0) await group(page, projectPath).getByTestId('chats-project-toggle').click()
        await group(page, projectPath).locator(`button[data-conversation-id="${id}"]`).click()
    }

    await openChat(alpha, `conversation-alpha-${stamp}`)
    await composer.fill('alpha draft')
    await openChat(beta, `conversation-beta-${stamp}`)
    await expect(composer).toHaveValue('')
    await composer.fill('beta draft')
    await openChat(alpha, `conversation-alpha-${stamp}`)
    await expect(composer).toHaveValue('alpha draft')

    // A new chat in another project starts empty; the shown chat's draft is untouched.
    await group(page, beta).hover()
    await group(page, beta).getByTestId('chats-project-new-chat').click()
    await expect(page.getByTestId('new-chat-project-button')).toHaveText(/^in\s*beta-project$/)
    await expect(composer).toHaveValue('')
    await openChat(alpha, `conversation-alpha-${stamp}`)
    await expect(composer).toHaveValue('alpha draft')
})

test('a chat keeps its unsent draft across its project page', async ({ page }, testInfo) => {
    const { alpha } = await seedProjects(page, testInfo)
    const stamp = Date.now()
    const alphaChat = `conversation-alpha-${stamp}`
    await createChat(page, alpha, alphaChat)
    await page.goto('/')
    await page.getByTestId('activity-chats').click()
    const composer = page.getByTestId('project-ai-conversation-input')
    const chatButton = (projectPath: string, id: string) => group(page, projectPath).locator(`button[data-conversation-id="${id}"]`)
    const openChat = async (projectPath: string, id: string) => {
        if (await chatButton(projectPath, id).count() === 0) await group(page, projectPath).getByTestId('chats-project-toggle').click()
        await chatButton(projectPath, id).click()
    }

    // Visiting the chat's project page and reopening the same chat keeps the draft.
    await openChat(alpha, alphaChat)
    await composer.fill('alpha draft')
    await page.getByTestId('chat-project-link').click()
    await expect(page.getByTestId('project-page-path')).toHaveText(alpha)
    await openChat(alpha, alphaChat)
    await expect(composer).toHaveValue('alpha draft')
})

test('the project page shows its chats and settings, marks a missing folder, and refuses to remove Home', async ({ page }, testInfo) => {
    const { alpha, beta, home } = await seedProjects(page, testInfo)
    await createChat(page, alpha, `conversation-page-${Date.now()}`)
    rmSync(beta, { recursive: true, force: true })
    await page.goto('/')
    await page.getByTestId('activity-chats').click()

    await expect(group(page, beta)).toHaveAttribute('data-folder-missing', 'true')
    await expect(group(page, beta).getByTestId('chats-project-missing')).toHaveText('folder missing')

    await group(page, alpha).getByTestId('chats-project-settings').click()
    const projectPage = page.getByTestId('project-page')
    await expect(projectPage.getByTestId('project-page-path')).toHaveText(alpha)
    await expect(projectPage.locator('[data-testid="project-page-chat"]')).toHaveCount(1)
    await expect(projectPage.getByRole('heading', { name: 'Project model defaults' })).toHaveCount(0)
    await expect(projectPage.getByTestId('project-page-remove')).toBeEnabled()

    await page.getByTestId('activity-chats').click()
    await group(page, home).getByTestId('chats-project-settings').click()
    await expect(projectPage.getByTestId('project-page-title')).toHaveText('Home')
    await expect(projectPage.getByTestId('project-page-remove')).toBeDisabled()
    await expect(projectPage.getByTestId('project-page-remove-refused')).toHaveText("Home is Spark's default project and can't be removed.")
    // The server refuses too.
    expect((await page.request.delete(`/workspace/api/projects?project_path=${encodeURIComponent(home)}`)).ok()).toBe(false)
    await page.screenshot({ path: screenshotPath('20d-home-project-page.png'), fullPage: true })

    // Removing an ordinary project works from its page.
    await page.getByTestId('activity-chats').click()
    await group(page, beta).getByTestId('chats-project-settings').click()
    await projectPage.getByTestId('project-page-remove').click()
    await page.getByTestId('shared-dialog-confirm').click()
    await expect(group(page, beta)).toHaveCount(0)
})

test('Settings reopens the category you left it on, across views and reloads', async ({ page }) => {
    await page.goto('/')
    await page.getByTestId('activity-settings').click()
    await page.getByRole('tab', { name: 'Execution' }).click()
    await expect(page.getByRole('tab', { name: 'Execution' })).toHaveAttribute('aria-selected', 'true')
    await page.getByTestId('activity-triggers').click()
    await page.getByTestId('activity-settings').click()
    await expect(page.getByRole('tab', { name: 'Execution' })).toHaveAttribute('aria-selected', 'true')
    await page.reload()
    await expect(page.getByRole('tab', { name: 'Execution' })).toHaveAttribute('aria-selected', 'true')
    await page.getByRole('tab', { name: 'Models & accounts' }).click()
})

test('chats beyond the recent five can be deleted from the project page', async ({ page }, testInfo) => {
    const { alpha } = await seedProjects(page, testInfo)
    const ids = Array.from({ length: 6 }, (_, index) => `conversation-older-${Date.now()}-${index}`)
    for (const id of ids) await createChat(page, alpha, id)
    await page.goto('/')
    await page.getByTestId('activity-chats').click()
    await group(page, alpha).getByRole('button', { name: 'Expand alpha-project' }).click()
    await expect(group(page, alpha).locator('[data-testid="chats-chat-row"]')).toHaveCount(5)
    const shown = await group(page, alpha).locator('[data-testid="chats-chat-row"]').evaluateAll((rows) => rows.map((row) => row.getAttribute('data-conversation-id')))
    const hidden = ids.find((id) => !shown.includes(id))!

    await group(page, alpha).getByTestId('chats-project-more').click()
    await expect(group(page, alpha).getByTestId('chats-chat-row')).toHaveCount(6)
    await expect(page.getByTestId('project-page')).toHaveCount(0)
    await group(page, alpha).getByRole('button', { name: 'Project settings for alpha-project' }).click()
    const projectPage = page.getByTestId('project-page')
    await expect(projectPage.locator('[data-testid="project-page-chat"]')).toHaveCount(6)
    await projectPage.getByTestId(`project-page-chat-delete-${hidden}`).click()
    await page.getByTestId('shared-dialog-confirm').click()
    await expect(projectPage.locator('[data-testid="project-page-chat"]')).toHaveCount(5)
    await expect.poll(async () => (await (await page.request.get(`/workspace/api/projects/conversations?project_path=${encodeURIComponent(alpha)}`)).json())
        .rows.filter((row: { deleted: boolean }) => !row.deleted).map((row: { id: string }) => row.id)).not.toContain(hidden)
})
