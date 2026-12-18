import { expect, test } from '@playwright/test'
import { conversationPage, ensureScreenshotDir, screenshotPath, summarySnapshot } from '../fixtures/smoke-helpers'

test('the agent graph follows creators and messages and opens the selected conversation', async ({ page }) => {
    const project = '/tmp/field-notes'
    const now = new Date().toISOString()
    const chats = [
        ['editor', 'Plan the exhibition', 'Comparing the research and photo selections.'],
        ['research', 'Verify dates', 'The archive confirms the opening date.'],
        ['photos', 'Select photographs', 'Which collection should we feature?'],
        ['rights', 'Confirm image rights', 'Checking the license for the harbor photograph.'],
        ['other', 'Unrelated conversation', ''],
    ].map(([id, title, preview]) => ({
        project_path: project, conversation_id: id, conversation_handle: id, title,
        last_message_preview: preview, updated_at: now, created_at: now, running: id === 'editor' || id === 'rights',
    }))
    const snapshot = summarySnapshot(chats)
    for (const row of snapshot.rows) {
        if (['research', 'photos'].includes(row.id)) row.payload.metadata.created_by_conversation_id = 'editor'
        if (row.id === 'photos') row.payload.needs_attention = true
    }
    await page.route('**/workspace/api/projects', route => route.fulfill({ json: [{
        project_id: 'notes', project_path: project, display_name: 'Field notes', created_at: now,
        last_opened_at: now, last_accessed_at: now, is_favorite: false, active_conversation_id: null,
    }] }))
    await page.route('**/workspace/api/projects/conversations**', route => route.fulfill({ json: {
        ...snapshot, project_path: new URL(route.request().url()).searchParams.get('project_path'),
    } }))
    await page.route('**/workspace/api/live/events**', route => route.fulfill({ contentType: 'text/event-stream', body: ': smoke\n\n' }))
    await page.route('**/workspace/api/conversations/research?**', route => route.fulfill({ json: conversationPage(chats[1]) }))
    await page.route('**/workspace/api/conversations/rights?**', route => route.fulfill({ json: conversationPage(chats[3]) }))
    const message = 'Clear the harbor photograph for display.'
    await page.route('**/workspace/api/conversation-requests', route => route.fulfill({ json: { requests: [{
        id: 'permission', requester: 'photos', assignee: 'rights', message,
        status: 'open', update: null, updated_at: now, version: 1,
    }, {
        id: 'size', requester: 'rights', assignee: 'photos', message: 'Confirm the print dimensions.',
        status: 'open', update: null, updated_at: now, version: 1,
    }] } }))
    await page.route('**/workspace/api/conversation-peer-links', route => route.fulfill({ json: { links: [
        { source: 'editor', target: 'research', count: 2, last_at: now },
        { source: 'research', target: 'editor', count: 1, last_at: now },
        { source: 'photos', target: 'rights', count: 1, last_at: now },
    ] } }))
    await page.goto('/')
    await page.getByTestId('activity-overview').click()
    const groups = page.getByTestId('overview-collaborations')
    const exhibition = groups.getByRole('button', { name: /Plan the exhibition.*4 conversations/ })
    await expect(exhibition).toContainText('4 conversations')
    await expect(exhibition).toContainText('2 working')
    await expect(exhibition).toContainText('2 open requests')
    await expect(exhibition).toContainText('1 needs you')
    await page.setViewportSize({ width: 375, height: 812 })
    const running = page.getByRole('button', { name: '2 running' })
    await expect(running).toBeInViewport()
    await running.press('Enter')
    const heading = page.getByRole('heading', { name: /Running now/ })
    await expect(heading).toBeFocused()
    await expect(heading).toBeInViewport()
    await page.keyboard.press('Tab')
    await expect(page.getByTestId('overview-running-item').first().getByRole('button')).toBeFocused()
    await exhibition.click()
    await expect(groups.getByText('Unrelated conversation')).toHaveCount(0)
    await expect(groups.getByText(message)).toBeVisible()
    expect(await groups.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true)
    const graph = page.getByRole('dialog', { name: 'Agent graph' })
    await groups.getByRole('button', { name: 'Agent graph for Verify dates' }).click()
    await expect(graph.getByLabel('Focus conversation')).toHaveValue('research')
    await page.keyboard.press('Escape')
    await expect(graph).toHaveCount(0)
    await exhibition.click()
    await page.setViewportSize({ width: 1440, height: 900 })
    await page.getByRole('button', { name: 'Agent graph', exact: true }).click()
    await expect(graph.locator('.react-flow__node')).toHaveCount(4)
    await expect(graph.locator('.react-flow__edge')).toHaveCount(3)
    await expect(graph.getByText('2 messages')).toBeVisible()
    await expect(graph.getByTitle('Select photographs')).toContainText('Needs you')
    await expect(graph.getByTitle('Confirm image rights')).toContainText('1 request to handle')
    await expect(graph.getByTitle('Confirm image rights')).not.toContainText(message)
    const requests = graph.getByRole('region', { name: 'Open requests' })
    await expect(requests).toContainText('photos asked rights')
    await expect(requests).toContainText(message)
    await graph.getByLabel('Focus conversation').selectOption('editor')
    ensureScreenshotDir()
    await page.screenshot({ path: screenshotPath('agent-graph.png') })
    const filter = graph.getByRole('checkbox', { name: 'Open requests only' })
    await filter.check()
    await expect(graph.locator('.react-flow__node')).toHaveCount(2)
    await expect(graph.locator('.react-flow__edge')).toHaveCount(2)
    for (const direction of ['photos to rights', 'rights to photos']) {
        const edge = graph.locator(`[aria-label="Edge from ${direction}"] .react-flow__edge-path`)
        await expect(edge).toHaveAttribute('marker-end', /url/)
        // Both arrows must fit in the gap. A backwards curve runs behind both cards.
        const card = await graph.locator('.react-flow__node').first().boundingBox()
        expect((await edge.boundingBox())!.height).toBeLessThan(card!.height)
    }
    await expect(graph.getByText('Peer messages')).toHaveCount(0)
    await expect(graph.getByLabel('Focus conversation')).toHaveValue('editor')
    await page.setViewportSize({ width: 375, height: 812 })
    await expect(graph.getByRole('button', { name: 'List', exact: true })).toHaveAttribute('aria-pressed', 'true')
    await expect(requests.getByText('photos asked rights')).toBeVisible()
    await expect(graph.getByText('Idle · research · Created by editor')).toHaveCount(0)
    await filter.uncheck()
    await expect(graph.getByLabel('Focus conversation')).toHaveValue('editor')
    await expect(graph.getByText('Idle · research · Created by editor')).toBeVisible()
    await expect(graph.getByText('1 request to handle')).toHaveCount(2)
    await expect(requests.getByText(message)).toBeVisible()
    await graph.getByRole('button', { name: 'Graph', exact: true }).click()
    await graph.getByTitle('Verify dates').click()
    await page.setViewportSize({ width: 1440, height: 900 })
    await expect(page.getByTestId('chat-title')).toHaveText('Verify dates')
    await page.getByTestId('chat-project').getByRole('button', { name: 'Agent graph' }).click()
    await expect(graph.getByLabel('Focus conversation')).toHaveValue('research')
    await graph.getByLabel('Focus conversation').selectOption('other')
    await expect(graph.locator('.react-flow__node')).toHaveCount(1)
    await expect(graph.getByText('No messages between these agents yet.')).toBeVisible()
    await expect(requests).toHaveCount(0)
    await filter.check()
    await expect(graph.getByText('No open requests in this group.')).toBeVisible()
    await expect(graph.getByLabel('Focus conversation')).toHaveValue('other')
    await graph.getByLabel('Focus conversation').selectOption('photos')
    await requests.getByRole('button', { name: /Open rights/ }).click()
    await expect(page.getByTestId('chat-title')).toHaveText('Confirm image rights')

    await page.route('**/workspace/api/conversation-requests', route => route.fulfill({ status: 404 }))
    await page.getByTestId('chat-project').getByRole('button', { name: 'Agent graph' }).click()
    await expect(graph.getByText('Open requests are unavailable.')).toBeVisible()
    await expect(graph.getByText('2 messages')).toBeVisible()
    await expect(graph.locator('.react-flow__node')).toHaveCount(4)
    await filter.check()
    await expect(graph.getByText('Open requests are unavailable.')).toBeVisible()
    await expect(graph.getByText('No open requests in this group.')).toHaveCount(0)
})
