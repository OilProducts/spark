import { readFileSync } from 'node:fs'
import { expect, test } from '@playwright/test'

// The form receives a real owner token. Never record its input or request.
test.use({ trace: 'off', storageState: { cookies: [], origins: [] } })

test('local owner sign-in authenticates browser fetch and EventSource', async ({ page }) => {
  await page.goto('/')
  const input = page.getByLabel(/paste the owner token/)
  await input.fill('invalid')
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect(page.getByRole('alert')).toContainText('Sign-in failed')

  const home = `.tmp-ui-smoke-${process.env.SPARK_UI_SMOKE_PORT}/spark-home`
  await input.fill(readFileSync(`${home}/runtime/owner.token`, 'utf8'))
  const live = page.waitForResponse(response =>
    response.url().includes('/workspace/api/live/events') && response.ok())
  await page.getByRole('button', { name: 'Sign in' }).click()
  await live
  await expect(page.getByTestId('app-shell')).toBeVisible()
  expect(await page.evaluate(async () => (await fetch('/workspace/api/projects')).status)).toBe(200)
  expect(await page.evaluate(() => document.cookie.includes('spark_owner_session'))).toBe(false)
})
