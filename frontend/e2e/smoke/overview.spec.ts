import { mkdirSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from '@playwright/test'
import { ensureScreenshotDir, pageTurns, screenshotPath } from '../fixtures/smoke-helpers'

test.beforeAll(() => {
    ensureScreenshotDir()
})

test('Spark opens on the Overview: last chat, what needs you, failing triggers, and an unread dot', async ({ page }, testInfo) => {
    const stamp = Date.now()
    const project = testInfo.outputPath('overview-project')
    mkdirSync(project, { recursive: true })
    expect((await page.request.post('/workspace/api/projects/register', { data: { project_path: project } })).ok()).toBeTruthy()
    const olderChat = `conversation-overview-older-${stamp}`
    const lastChat = `conversation-overview-last-${stamp}`
    expect((await page.request.put(`/workspace/api/conversations/${olderChat}/settings`, { data: { project_path: project, expected_revision: '0' } })).ok()).toBeTruthy()
    // Chat timestamps are stored to the second.
    await page.waitForTimeout(1_100)
    expect((await page.request.put(`/workspace/api/conversations/${lastChat}/settings`, { data: { project_path: project, expected_revision: '0' } })).ok()).toBeTruthy()

    let attention = [{
        kind: 'chat_question',
        id: `question-${stamp}`,
        title: 'Exhibition schedule',
        question: 'Confirm the opening date?',
        project_path: project,
        conversation_id: olderChat,
        updated_at: new Date(Date.now() - 120_000).toISOString(),
    }]
    await page.route('**/workspace/api/attention', (route) => route.fulfill({ json: { items: attention } }))

    await page.goto('/')
    await expect(page.getByTestId('overview-view')).toBeVisible()
    await expect(page.getByTestId('activity-overview')).toHaveAttribute('aria-current', 'page')

    // Needs you: the pending chat question.
    const needsYou = page.getByTestId('overview-needs-you-item')
    await expect(needsYou).toHaveCount(1)
    await expect(needsYou).toContainText('Confirm the opening date?')

    // You were last in: the most recently updated chat.
    await expect(page.getByTestId('overview-last-chat-title')).toHaveAttribute('data-conversation-id', lastChat)
    await page.screenshot({ path: screenshotPath('30a-overview.png'), fullPage: true })

    // Continue opens that chat in the Chats view.
    await page.getByTestId('overview-continue').click()
    await expect(page.getByTestId('activity-chats')).toHaveAttribute('aria-current', 'page')
    await expect(page.locator(`[data-testid="chats-chat-row"][data-conversation-id="${lastChat}"]`)).toHaveAttribute('aria-current', 'true')

    // Something new needs you while you are away: the Overview icon shows a dot until you look.
    await expect(page.getByTestId('activity-overview-dot')).toHaveCount(0)
    attention = [...attention, {
        kind: 'chat_question',
        id: `question-new-${stamp}`,
        title: 'Another thread',
        question: 'Another question?',
        project_path: project,
        conversation_id: lastChat,
        updated_at: new Date().toISOString(),
    }]
    await page.evaluate(() => window.dispatchEvent(new Event('focus')))
    await expect(page.getByTestId('activity-overview-dot')).toBeVisible()
    await page.getByTestId('activity-overview').click()
    await expect(page.getByTestId('activity-overview-dot')).toHaveCount(0)
    await page.getByTestId('activity-triggers').click()
    await expect(page.getByTestId('activity-overview-dot')).toHaveCount(0)

    // While you are away a seen question is answered, then the same chat asks again later: that is new, so the dot returns.
    const repeated = attention[1]
    attention = [attention[0]]
    await page.evaluate(() => window.dispatchEvent(new Event('focus')))
    await expect(page.getByTestId('activity-overview-dot')).toHaveCount(0)
    attention = [attention[0], { ...repeated, updated_at: new Date(Date.now() + 1_000).toISOString() }]
    await page.evaluate(() => window.dispatchEvent(new Event('focus')))
    await expect(page.getByTestId('activity-overview-dot')).toBeVisible()

    // A pending chat question opens where it can be answered: its chat.
    await page.getByTestId('activity-overview').click()
    await page.getByTestId('overview-needs-you-item').filter({ hasText: 'Confirm the opening date?' }).click()
    await expect(page.getByTestId('activity-chats')).toHaveAttribute('aria-current', 'page')
    await expect(page.locator(`[data-testid="chats-chat-row"][data-conversation-id="${olderChat}"]`)).toHaveAttribute('aria-current', 'true')
    await page.unrouteAll({ behavior: 'wait' })
})

const tmpRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..', `.tmp-ui-smoke-${process.env.SPARK_UI_SMOKE_PORT}`)

test('an open Overview follows a background chat that starts and completes a turn', async ({ page }, testInfo) => {
    const stamp = Date.now()
    const project = testInfo.outputPath('overview-live-project')
    mkdirSync(project, { recursive: true })
    expect((await page.request.post('/workspace/api/projects/register', { data: { project_path: project } })).ok()).toBeTruthy()
    // The smoke server's chat turns finish once their gates are open (see chat-live-turn.spec.ts).
    mkdirSync(path.join(tmpRoot, 'gates'), { recursive: true })
    for (const gate of ['continue', 'finish']) writeFileSync(path.join(tmpRoot, 'gates', gate), '')
    const backgroundChat = `conversation-overview-background-${stamp}`
    const otherChat = `conversation-overview-recent-${stamp}`
    const pageOf = async (id: string) => (await page.request.get(`/workspace/api/conversations/${id}?project_path=${encodeURIComponent(project)}`)).json()
    expect((await page.request.put(`/workspace/api/conversations/${backgroundChat}/settings`, { data: { project_path: project, expected_revision: '0' } })).ok()).toBeTruthy()
    // Chat times are stored to the second.
    await page.waitForTimeout(1_100)
    expect((await page.request.put(`/workspace/api/conversations/${otherChat}/settings`, { data: { project_path: project, expected_revision: '0' } })).ok()).toBeTruthy()

    await page.goto('/')
    await expect(page.getByTestId('overview-view')).toBeVisible()
    const title = page.getByTestId('overview-last-chat-title')
    await expect(title).toHaveAttribute('data-conversation-id', otherChat)

    // The background chat starts a new turn; Overview updates live without leaving.
    await page.waitForTimeout(1_100)
    expect((await page.request.post(`/workspace/api/conversations/${backgroundChat}/turns`, {
        data: { project_path: project, message: 'Prepare the exhibition notes.' },
    })).ok()).toBeTruthy()
    await expect.poll(async () => pageTurns(await pageOf(backgroundChat)).at(-1)?.status, { timeout: 15_000 }).toBe('complete')

    await expect(title).toHaveAttribute('data-conversation-id', backgroundChat)
    await expect(page.getByTestId('activity-overview')).toHaveAttribute('aria-current', 'page')
})
