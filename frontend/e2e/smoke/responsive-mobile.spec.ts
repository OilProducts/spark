import { expect, test, type Page } from '@playwright/test'
import { ensureScreenshotDir, screenshotPath, summarySnapshot } from '../fixtures/smoke-helpers'

const MOBILE_PROJECT_PATH = '/tmp/ui-smoke-mobile-project'
const MOBILE_CHAT_ID = 'conversation-mobile-ops'

const seedRouteState = async (page: Page) => {
  await page.addInitScript(
    ({ projectPath }) => {
      window.localStorage.setItem(
        'spark.ui_route_state',
        JSON.stringify({
          viewMode: 'home',
          activeProjectPath: projectPath,
        }),
      )
      window.localStorage.setItem(
        'spark.project_registry_state',
        JSON.stringify({
          [projectPath]: {
            directoryPath: projectPath,
            isFavorite: true,
            lastAccessedAt: new Date(0).toISOString(),
          },
        }),
      )
    },
    {
      projectPath: MOBILE_PROJECT_PATH,
    },
  )
}

const stubResponsiveSmokeApis = async (page: Page) => {
  await page.route('**/*', async (route) => {
    const requestUrl = route.request().url()
    const requestMethod = route.request().method()
    const url = new URL(requestUrl)
    const pathname = url.pathname

    if (pathname === '/workspace/api/projects' && requestMethod === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify([
          {
            project_id: 'ui-smoke-mobile-project',
            project_path: MOBILE_PROJECT_PATH,
            display_name: 'ui-smoke-mobile-project',
            created_at: '2026-03-11T09:00:00Z',
            last_opened_at: '2026-03-11T09:30:00Z',
            last_accessed_at: '2026-03-11T09:45:00Z',
            is_favorite: true,
            active_conversation_id: null,
          },
        ]),
      })
      return
    }

    if (pathname === '/workspace/api/projects/conversations' && requestMethod === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(summarySnapshot([
          {
            conversation_id: MOBILE_CHAT_ID,
            conversation_handle: 'calm-cedar',
            project_path: MOBILE_PROJECT_PATH,
            title: 'Mobile chat',
            created_at: '2026-03-11T09:00:00Z',
            updated_at: '2026-03-11T09:45:00Z',
          },
        ], url.searchParams.get('project_path'))),
      })
      return
    }

    if (pathname === '/workspace/api/projects/metadata' && requestMethod === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          branch: 'main',
          commit: 'abcdef1234567890abcdef1234567890abcdef12',
        }),
      })
      return
    }

    await route.continue()
  })
}

test.beforeAll(() => {
  ensureScreenshotDir()
})

const VIEWS = [
  { icon: 'activity-chats', view: 'chats-view' },
  { icon: 'activity-triggers', view: 'triggers-view' },
] as const
// A phone's row keeps Triggers and Settings under More.
const PHONE_MORE_VIEWS = new Set<string>(['activity-triggers', 'activity-settings'])
// With nothing picked, these views show their list alone on a phone, not an empty main area under it.
const LIST_ONLY_ON_PHONES = new Set<string>(['triggers-view'])

test('a narrow viewport stacks each view\'s panel above its main area and keeps every view reachable', async ({ page }) => {
  await seedRouteState(page)
  await stubResponsiveSmokeApis(page)

  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/')
  await page.getByTestId('activity-chats').click()

  const activityBar = page.getByTestId('activity-bar')
  await expect(activityBar).toHaveAttribute('data-responsive-layout', 'stacked')
  await expect(page.getByTestId('projects-panel')).toHaveAttribute('data-responsive-layout', 'stacked')
  await expect(page.getByTestId('add-project-button')).toBeVisible()
  // No top tabs or project selector remain.
  await expect(page.getByTestId('view-mode-tabs')).toHaveCount(0)
  await expect(page.getByTestId('top-nav-project-switcher')).toHaveCount(0)
  await page.screenshot({ path: screenshotPath('13a-mobile-projects-operations.png'), fullPage: true })

  // Every name in the row is on screen.
  for (const name of ['Overview', 'Chats', 'Inbox', 'More']) {
    await expect(activityBar.getByText(name, { exact: true })).toBeInViewport()
  }
  // Arrow keys reach every item in the row, the Inbox and More too, and wrap around.
  await page.getByTestId('activity-chats').focus()
  await page.keyboard.press('ArrowRight')
  await expect(page.getByTestId('attention-bell')).toBeFocused()
  await page.keyboard.press('ArrowRight')
  await expect(page.getByTestId('activity-more')).toBeFocused()
  await page.keyboard.press('ArrowRight')
  await expect(page.getByTestId('activity-overview')).toBeFocused()
  await page.keyboard.press('ArrowLeft')
  await expect(page.getByTestId('activity-more')).toBeFocused()
  // Tabbing on past the open list's last item closes it.
  await page.keyboard.press('Enter')
  await expect(page.getByTestId('activity-more-list')).toBeVisible()
  for (let item = 0; item < 4; item += 1) await page.keyboard.press('Tab')
  await expect(page.getByTestId('activity-more-list')).toHaveCount(0)
  for (const { icon, view } of VIEWS) {
    if (PHONE_MORE_VIEWS.has(icon)) {
      await expect(page.getByTestId(icon)).toBeHidden()
      await page.getByTestId('activity-more').click()
      await page.getByTestId(`${icon}-more`).click()
      await expect(page.getByTestId('activity-more')).toHaveAttribute('aria-current', 'page')
    } else {
      await expect(page.getByTestId(icon)).toBeInViewport()
      await page.getByTestId(icon).click()
    }
    const shown = page.getByTestId(view)
    await expect(shown).toHaveAttribute('data-responsive-layout', 'stacked')
    const panel = await shown.getByTestId('side-panel').boundingBox()
    expect(panel!.width).toBeGreaterThan(300)
    if (LIST_ONLY_ON_PHONES.has(view)) {
      await expect(shown.getByTestId('view-main')).toHaveCount(0)
    } else {
      const main = await shown.getByTestId('view-main').boundingBox()
      expect(main!.y).toBeGreaterThanOrEqual(panel!.y + panel!.height - 1)
    }
    await expect(activityBar).toBeInViewport()
  }
  await page.getByTestId('activity-more').click()
  await page.getByTestId('activity-settings-more').click()
  await expect(page.getByTestId('settings-panel')).toBeVisible()
  await expect(activityBar).toBeInViewport()
  await page.screenshot({ path: screenshotPath('13b-mobile-settings-panel.png'), fullPage: true })
})

test('viewport regression baselines capture desktop shell layouts for every view', async ({ page }) => {
  await seedRouteState(page)
  await stubResponsiveSmokeApis(page)

  await page.setViewportSize({ width: 1366, height: 900 })
  await page.goto('/')
  await page.getByTestId('activity-chats').click()

  await expect(page.getByTestId('activity-bar')).toHaveAttribute('data-responsive-layout', 'inline')
  await expect(page.getByTestId('projects-panel')).toHaveAttribute('data-responsive-layout', 'split')
  await expect(page.getByTestId('activity-settings')).toBeVisible()
  await page.screenshot({ path: screenshotPath('13c-desktop-projects-operations.png'), fullPage: true })

  for (const { icon, view } of VIEWS) {
    await page.getByTestId(icon).click()
    const shown = page.getByTestId(view)
    await expect(shown).toHaveAttribute('data-responsive-layout', 'split')
    const panel = await shown.getByTestId('side-panel').boundingBox()
    const main = await shown.getByTestId('view-main').boundingBox()
    expect(main!.x).toBeGreaterThanOrEqual(panel!.x + panel!.width - 1)
  }
  await page.screenshot({ path: screenshotPath('13d-desktop-triggers-panel.png'), fullPage: true })
})

test('narrowing the window with a trigger open keeps its title below the top bar', async ({ page }) => {
  // Triggers are populated by the live snapshot, so use the smoke server's own chat.
  const chat = await page.request.post('/workspace/api/conversations', { data: {} })
  expect(chat.ok(), await chat.text()).toBeTruthy()
  const { project_path, conversation_id } = await chat.json()
  const created = await page.request.post('/workspace/api/triggers', { data: {
    project_path,
    name: 'Mobile reminder',
    enabled: false,
    source_type: 'schedule',
    source: { kind: 'interval', interval_seconds: 300 },
    action: { mode: 'conversation', conversation_id },
  } })
  expect(created.ok(), await created.text()).toBeTruthy()
  const { id, revision } = await created.json()
  try {
    await page.setViewportSize({ width: 1366, height: 900 })
    await page.goto('/')
    await page.getByTestId('activity-triggers').click()
    await page.getByTestId(`trigger-row-${id}`).click()
    const title = page.getByTestId('trigger-detail-heading')
    await expect(title).toHaveText('Mobile reminder')

    await page.setViewportSize({ width: 390, height: 844 })
    await expect(page.getByTestId('triggers-view')).toHaveAttribute('data-responsive-layout', 'stacked')
    await expect(title).toBeInViewport()
    const bar = await page.getByTestId('activity-bar').boundingBox()
    const heading = await title.boundingBox()
    expect(heading!.y).toBeGreaterThanOrEqual(bar!.y + bar!.height)
  } finally {
    await page.request.delete(`/workspace/api/triggers/${id}`, { params: { project_path, expected_revision: revision } })
  }
})
