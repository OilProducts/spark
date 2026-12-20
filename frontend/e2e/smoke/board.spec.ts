import { mkdirSync } from 'node:fs'
import { expect, test } from '@playwright/test'
import { openActivity } from '../fixtures/smoke-helpers'

test('a project board keeps topics and replies across desktop and phone visits', async ({ page }, testInfo) => {
    const project = testInfo.outputPath('gallery')
    mkdirSync(project, { recursive: true })
    const registration = await page.request.post('/workspace/api/projects/register', { data: { project_path: project } })
    expect(registration.ok()).toBeTruthy()

    try {
        await page.setViewportSize({ width: 1280, height: 800 })
        await page.goto('/')
        await openActivity(page, 'activity-board')
        await expect(page).toHaveURL(/#\/board$/)
        const board = page.getByTestId('board-view')
        const picker = board.getByLabel('Project', { exact: true })
        await picker.selectOption(project)
        await expect(board.getByTestId('board-host')).toContainText('Hosted by ')
        await board.getByRole('button', { name: 'New topic' }).click()
        await board.getByLabel('Subject').fill('Lighting for the gallery')
        await board.getByLabel('Message').fill('Where should the new lamps go?')
        await board.getByRole('button', { name: 'Post topic' }).click()
        await expect(board.getByText('Where should the new lamps go?')).toBeVisible()
        await expect(board.getByText(/To follow replies/)).toContainText(/topic ID \d+/)

        await page.setViewportSize({ width: 390, height: 844 })
        await page.reload()
        await expect(board).toHaveAttribute('data-responsive-layout', 'stacked')
        await openActivity(page, 'activity-chats')
        await openActivity(page, 'activity-board')
        await picker.selectOption(project)
        await board.getByRole('button', { name: /Lighting for the gallery/ }).click()
        await board.getByLabel('Reply', { exact: true }).fill('By the 50% scale model.')
        await board.getByRole('button', { name: 'Post reply' }).click()
        await expect(board.getByText('By the 50% scale model.')).toBeVisible()
        await expect(board.getByRole('heading', { name: 'Replies (1)', exact: true })).toBeVisible()
        await board.getByRole('button', { name: 'All topics' }).click()
        await board.getByRole('searchbox').fill('50% scale')
        await board.getByRole('button', { name: 'Search', exact: true }).click()
        await expect(board.getByRole('button', { name: /Lighting for the gallery/ })).toContainText('1 reply')
        expect(await board.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true)
    } finally {
        const deleted = await page.request.delete(`/workspace/api/projects?project_path=${encodeURIComponent(project)}`)
        expect(deleted.ok(), await deleted.text()).toBe(true)
    }
})
