import { mkdirSync, mkdtempSync, realpathSync, rmSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { expect, test } from '@playwright/test'
import { ensureScreenshotDir, screenshotPath } from '../fixtures/smoke-helpers'

test.beforeAll(() => {
  ensureScreenshotDir()
})

test('Rust product shell serves the built SPA and owns core browser routes', async ({ page }) => {
  const rootResponse = await page.goto('/')
  expect(rootResponse?.ok()).toBeTruthy()
  expect(rootResponse?.headers()['content-type']).toContain('text/html')
  await expect(page.getByTestId('app-shell')).toBeVisible()
  await expect(page.getByTestId('activity-bar')).toBeVisible()

  const workspaceSettings = await page.request.get('/workspace/api/settings')
  expect(workspaceSettings.ok()).toBeTruthy()
  expect(workspaceSettings.headers()['content-type']).toContain('application/json')
  await expect(workspaceSettings.json()).resolves.toHaveProperty('runtime')

  const retiredAttractor = await page.request.get('/attractor/status')
  expect(retiredAttractor.status()).toBe(404)

  const missingApi = await page.request.get('/workspace/api/not-a-real-route')
  expect(missingApi.status()).toBe(404)
  expect(missingApi.headers()['content-type']).toContain('application/json')
  await expect(missingApi.json()).resolves.toEqual({ detail: 'Not Found' })

  const projectRoot = realpathSync(mkdtempSync(path.join(os.tmpdir(), 'spark-rust-shell-project-')))
  mkdirSync(projectRoot, { recursive: true })
  let createdTrigger: { id: string; revision: string } | null = null
  try {
    const registerProject = await page.request.post('/workspace/api/projects/register', {
      data: { project_path: projectRoot },
    })
    expect(registerProject.ok()).toBeTruthy()
    await expect(registerProject.json()).resolves.toMatchObject({
      project_path: projectRoot,
      display_name: path.basename(projectRoot),
    })

    const updateProject = await page.request.patch('/workspace/api/projects/state', {
      data: { project_path: projectRoot, is_favorite: true },
    })
    expect(updateProject.ok()).toBeTruthy()
    await expect(updateProject.json()).resolves.toMatchObject({
      project_path: projectRoot,
      is_favorite: true,
    })

    const createdChat = await page.request.post('/workspace/api/conversations', {
      data: { project_path: projectRoot },
    })
    expect(createdChat.ok()).toBeTruthy()
    const { conversation_id } = await createdChat.json()

    const triggerResponse = await page.request.post('/workspace/api/triggers', {
      data: {
        project_path: projectRoot,
        name: `Rust shell chat trigger ${Date.now()}`,
        enabled: false,
        source_type: 'schedule',
        action: { mode: 'conversation', conversation_id, message: 'Check status' },
        source: { kind: 'interval', interval_seconds: 3600 },
      },
    })
    expect(triggerResponse.ok(), await triggerResponse.text()).toBeTruthy()
    createdTrigger = await triggerResponse.json()

    await page.getByTestId('activity-chats').click()
    await expect(page.getByTestId('projects-panel')).toBeVisible()
    await page.getByTestId('activity-triggers').click()
    await expect(page.getByTestId('triggers-panel')).toBeVisible()
    await page.getByTestId('activity-settings').click()
    await expect(page.getByTestId('settings-panel')).toBeVisible()
    await page.screenshot({ path: screenshotPath('00-rust-product-shell.png'), fullPage: true })
  } finally {
    if (createdTrigger) {
      await page.request.delete(
        `/workspace/api/triggers/${encodeURIComponent(createdTrigger.id)}?project_path=${encodeURIComponent(projectRoot)}&expected_revision=${encodeURIComponent(createdTrigger.revision)}`,
      ).catch(() => undefined)
    }
    await page.request.delete(`/workspace/api/projects?project_path=${encodeURIComponent(projectRoot)}`).catch(() => undefined)
    rmSync(projectRoot, { recursive: true, force: true })
  }
})
