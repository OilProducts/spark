import { mkdirSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from '@playwright/test'
import { chatsProjectGroup } from '../fixtures/smoke-helpers'

// The smoke server runs chat turns on the fake Codex app-server in gated mode
// (see scripts/run-rust-smoke-server.mjs); opening both gates lets real turns finish.
const tmpRoot = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '..',
    '..',
    `.tmp-ui-smoke-${process.env.SPARK_UI_SMOKE_PORT}`,
)
const openGate = (name: string) => {
    mkdirSync(path.join(tmpRoot, 'gates'), { recursive: true })
    writeFileSync(path.join(tmpRoot, 'gates', name), '')
}

test.use({ hasTouch: true })

test('slash commands are discoverable on desktop and mobile and run existing and new chat actions', async ({ page }, testInfo) => {
    const project = testInfo.outputPath('slash-commands')
    mkdirSync(project, { recursive: true })
    const registration = await page.request.post('/workspace/api/projects/register', { data: { project_path: project } })
    expect(registration.ok(), await registration.text()).toBe(true)

    openGate('continue')
    openGate('finish')

    try {
        await page.setViewportSize({ width: 1280, height: 800 })
        await page.addInitScript(({ projectPath }) => {
            localStorage.setItem('spark.ui_route_state', JSON.stringify({ viewMode: 'home', activeProjectPath: projectPath }))
        }, { projectPath: project })
        await page.goto('/')
        await page.getByTestId('activity-chats').click()
        await expect(page.getByTestId('chat-project')).toContainText('slash-commands')

        const input = page.getByTestId('project-ai-conversation-input')
        const slashButton = page.getByRole('button', { name: 'Slash commands' })
        const picker = page.getByRole('listbox', { name: 'Slash commands' })
        const history = page.getByTestId('project-ai-conversation-history-list')

        const runCommand = async (command: string) => {
            await input.click()
            await input.fill(command)
            await input.press('Enter')
        }

        // Desktop keyboard discovery, prefix filtering, arrow navigation, Escape and /help reopen.
        await input.click()
        await input.fill('/')
        await expect(picker).toBeVisible()
        await expect(picker.getByRole('option')).toHaveCount(24)

        await input.fill('/re')
        const filtered = picker.getByRole('option')
        await expect(filtered).toHaveCount(4)
        await expect(filtered.first()).toHaveAttribute('aria-selected', 'true')
        await input.press('ArrowDown')
        await expect(filtered.nth(1)).toHaveAttribute('aria-selected', 'true')
        await input.press('ArrowUp')
        await expect(filtered.first()).toHaveAttribute('aria-selected', 'true')
        await input.press('Escape')
        await expect(picker).toHaveCount(0)
        await expect(input).toHaveValue('/re')

        await slashButton.click()
        await expect(picker).toBeVisible()
        await expect(input).toBeFocused()

        await input.fill('/he')
        await expect(picker.getByRole('option', { name: /\/help\b/ })).toBeVisible()
        await input.press('Tab')
        await expect(input).toHaveValue('/help')
        await expect(picker).toHaveCount(0)
        await input.press('Enter')
        await expect(input).toHaveValue('/')
        await expect(picker).toBeVisible()
        await expect(picker.getByRole('option')).toHaveCount(24)

        // Complete a task-scoped slash command with Enter (inserts without sending), then run a real turn.
        await input.fill('/so')
        await expect(picker.getByRole('option', { name: /\/solo\b/ })).toBeVisible()
        await input.press('Enter')
        await expect(input).toHaveValue('/solo ')
        await expect(picker).toHaveCount(0)
        await input.pressSequentially('Draft the launch notes.')
        await expect(input).toHaveValue('/solo Draft the launch notes.')
        await input.press('Enter')

        await expect(history).toContainText('/solo Draft the launch notes.')
        await expect(history).toContainText('All done.')
        await expect(page.getByTestId('project-chat-stop')).toHaveCount(0)
        await expect(page.getByTestId('chat-handle')).toBeVisible()
        const originalHandle = await page.getByTestId('chat-handle').getAttribute('data-handle')
        expect(originalHandle).toBeTruthy()

        // Existing commands: /model picker and /plan <-> /chat mode switches.
        await runCommand('/model')
        const modelDialog = page.getByRole('dialog', { name: 'Choose model' })
        await expect(modelDialog).toBeVisible()
        await expect(page.getByRole('combobox', { name: 'Search models' })).toBeFocused()
        await page.keyboard.press('Escape')
        await expect(modelDialog).toHaveCount(0)

        await runCommand('/plan')
        await expect(page.getByTestId('project-active-chat-mode-badge')).toHaveAttribute('data-mode', 'plan')
        await runCommand('/chat')
        await expect(page.getByTestId('project-active-chat-mode-badge')).toHaveAttribute('data-mode', 'chat')

        // Real /rename persists to the server and updates the header and sidebar.
        await runCommand('/rename Launch checklist')
        await expect(page.getByTestId('chat-title')).toHaveText('Launch checklist')
        await expect(input).toHaveValue('')
        await expect(chatsProjectGroup(page, project)).toContainText('Launch checklist')
        const renamedResponse = await page.request.get(`/workspace/api/conversations/by-handle/${encodeURIComponent(originalHandle!)}`)
        expect(renamedResponse.ok(), await renamedResponse.text()).toBe(true)
        expect(await renamedResponse.text()).toContain('Launch checklist')

        // /instructions panel and /agents graph dialog.
        await runCommand('/instructions')
        const instructions = page.getByTestId('chat-instructions-input')
        await expect(instructions).toBeFocused()
        await instructions.fill('Keep this draft.')
        await instructions.press('Escape')
        await expect(page.getByTestId('chat-instructions-panel')).toHaveCount(0)
        await expect(input).toBeFocused()
        await runCommand('/instructions')
        await expect(instructions).toHaveValue('Keep this draft.')
        await page.getByTestId('chat-instructions-revert').click()
        await page.getByTestId('chat-instructions-close').click()

        await runCommand('/agents')
        const agentGraph = page.getByRole('dialog', { name: 'Agent graph' })
        await expect(agentGraph).toBeVisible()
        await page.keyboard.press('Escape')
        await expect(agentGraph).toHaveCount(0)

        // Inspection dialogs: /status, /usage, /context and /skills.
        await runCommand('/status')
        const statusDialog = page.getByRole('dialog', { name: 'Chat status' })
        await expect(statusDialog).toHaveAttribute('data-testid', 'chat-command-dialog')
        await expect(statusDialog).toHaveAttribute('data-command', 'status')
        const statusSummary = statusDialog.getByTestId('chat-status-summary')
        await expect(statusSummary).toContainText('Launch checklist')
        await expect(statusSummary).toContainText(originalHandle!)
        await expect(statusSummary).toContainText('slash-commands')
        await statusDialog.getByRole('button', { name: 'Done' }).click()
        await expect(statusDialog).toHaveCount(0)

        await runCommand('/usage')
        const usageDialog = page.getByRole('dialog', { name: 'Usage' })
        await expect(usageDialog).toHaveAttribute('data-command', 'usage')
        await expect(usageDialog.getByTestId('chat-usage-tokens')).toBeVisible()
        await expect(usageDialog.getByTestId('chat-usage-quotas')).toBeVisible()
        await page.keyboard.press('Escape')
        await expect(usageDialog).toHaveCount(0)

        await runCommand('/context')
        const contextDialog = page.getByRole('dialog', { name: 'Context' })
        await expect(contextDialog).toHaveAttribute('data-command', 'context')
        await expect(contextDialog.getByTestId('chat-context-summary')).toBeVisible()
        await contextDialog.getByRole('button', { name: 'Close' }).click()
        await expect(contextDialog).toHaveCount(0)

        await runCommand('/skills')
        const skillsDialog = page.getByRole('dialog', { name: 'Bundled skills' })
        await expect(skillsDialog).toHaveAttribute('data-command', 'skills')
        const skillsList = skillsDialog.getByTestId('chat-skills-list')
        await expect(skillsList.locator('[data-testid="chat-skill-item"][data-skill="verify"]')).toBeVisible()
        await expect(skillsList.locator('[data-testid="chat-skill-item"][data-skill="council"]')).toBeVisible()
        await page.keyboard.press('Escape')
        await expect(skillsDialog).toHaveCount(0)

        // Real /fork branches into a new conversation with copied completed text and "Fork of …" title.
        await runCommand('/fork')
        await expect(page.getByTestId('chat-handle')).not.toHaveAttribute('data-handle', originalHandle!)
        await expect(page.getByTestId('chat-title')).toHaveText('Fork of Launch checklist')
        await expect(history).toContainText('Draft the launch notes.')
        await expect(history).toContainText('All done.')
        await expect(chatsProjectGroup(page, project).locator('[data-testid="chats-chat-row"]')).toHaveCount(2)

        // The fork can compact and continue without losing the visible earlier exchange.
        await runCommand('/compact')
        await expect(history).toContainText('/compact')
        await expect(history.getByText(/All done\./)).toHaveCount(2)
        await expect(page.getByTestId('project-chat-stop')).toHaveCount(0)
        await runCommand('/context')
        await expect(page.getByTestId('chat-context-summary')).toContainText(/checkpoint/i)
        await page.keyboard.press('Escape')
        await runCommand('Continue from the checkpoint.')
        await expect(history.getByText(/All done\./)).toHaveCount(3)
        await expect(page.getByTestId('project-chat-stop')).toHaveCount(0)
        await expect(history).toContainText('Draft the launch notes.')

        // Mobile touch discovery via the "/" toolbar button, tap-to-insert without auto-send, and /new.
        await page.setViewportSize({ width: 320, height: 844 })
        await expect(page.getByTestId('chats-view')).toHaveAttribute('data-responsive-layout', 'stacked')
        await slashButton.tap()
        await expect(input).toBeFocused()
        await expect(input).toHaveValue('/')
        await expect(picker).toBeVisible()

        const pickerBox = await picker.boundingBox()
        expect(pickerBox).not.toBeNull()
        expect(pickerBox!.x).toBeGreaterThanOrEqual(0)
        expect(pickerBox!.x + pickerBox!.width).toBeLessThanOrEqual(320)
        expect(
            await page.getByTestId('project-ai-conversation-surface').evaluate((node) => node.scrollWidth <= node.clientWidth),
        ).toBe(true)

        await picker.getByRole('option', { name: /\/new\b/ }).tap()
        await expect(input).toHaveValue('/new')
        await expect(picker).toHaveCount(0)
        await expect(page.getByTestId('chat-title')).toHaveText('Fork of Launch checklist')

        await page.getByTestId('project-ai-conversation-send-button').tap()
        await expect(page.getByTestId('chat-title')).toHaveText('New chat')
        await expect(page.getByTestId('chat-handle')).toHaveCount(0)
        await expect(page.getByTestId('chat-project')).toContainText('slash-commands')
        await expect(input).toHaveValue('')
    } finally {
        openGate('continue')
        openGate('finish')
        const deleted = await page.request.delete(`/workspace/api/projects?project_path=${encodeURIComponent(project)}`)
        expect(deleted.ok(), await deleted.text()).toBe(true)
    }
})
