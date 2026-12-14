import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { expect, test } from '@playwright/test'
import { flowRow, gotoWithRegisteredProject, stubProjectMetadata } from '../fixtures/smoke-helpers'

// A project's flows and model profiles live in its definitions.
const orgDir = (projectPath: string) => path.join(projectPath, '.spark', 'definitions')

const flowFiles = (projectPath: string, flowName: string) => {
  const flowDir = path.join(orgDir(projectPath), 'flows', flowName)
  return Object.fromEntries(readdirSync(flowDir).map((name) => [name, readFileSync(path.join(flowDir, name), 'utf-8')]))
}

test.beforeEach(async ({ page }) => {
  await stubProjectMetadata(page)
})

test("editing a step with a model profile rewrites only that node's file", async ({ page }) => {
  const projectPath = mkdtempSync(path.join(os.tmpdir(), 'ui-smoke-project-profiles-'))
  const flowName = `ui-smoke-profiles-${Date.now()}`
  const profilesDir = path.join(orgDir(projectPath), 'model-profiles')
  mkdirSync(profilesDir, { recursive: true })
  writeFileSync(path.join(profilesDir, "reviewer.md"), "---\ntype: ModelProfile\n---\n")
  const created = await page.request.post("/attractor/api/flows", {
    data: {
      project_path: projectPath,
      name: flowName,
      flow: {
        schema_version: "2",
        id: "profiles",
        title: "Profiles",
        nodes: {
          start: { kind: "start", label: "Start", routes: { next: { to: "first", description: "Enter the first workflow step." } } },
          first: {
            kind: "agent_task", label: "First", model_profile: "reviewer", config: { kind: "agent_task", prompt: "Review A." },
            contracts: { response: "decision_envelope" },
            routes: { done: { to: "second", description: "Review A is complete." } },
          },
          second: {
            kind: "agent_task", label: "Second", model_profile: "reviewer", config: { kind: "agent_task", prompt: "Review B." },
            contracts: { response: "decision_envelope" },
            routes: { done: { to: "done", description: "Review B is complete." } },
          },
          done: { kind: "exit", label: "Done", config: { kind: "exit", result: { name: "completed", outcome: "success" } } },
        },
      },
    },
  })
  expect(created.ok(), await created.text()).toBe(true)
  const before = flowFiles(projectPath, flowName)
  expect(before["second.md"]).toContain("model_profile: reviewer")

  try {
    await gotoWithRegisteredProject(page, projectPath)
    await page.getByTestId("activity-flows").click()
    await flowRow(page, flowName).click()
    await page.locator('.react-flow__node[data-id="first"]').click()
    const promptField = page.getByPlaceholder("Enter system prompt instructions...")
    await expect(promptField).toHaveValue("Review A.")
    const saved = page.waitForResponse((response) => (
      response.url().endsWith("/attractor/api/flows")
      && response.request().method() === "POST"
      && (response.request().postData() ?? "").includes("Review A twice.")
    ))
    await promptField.fill("Review A twice.")
    expect((await saved).ok()).toBe(true)

    const after = flowFiles(projectPath, flowName)
    expect(Object.keys(after).sort()).toEqual(Object.keys(before).sort())
    expect(after["first.md"]).toContain("Review A twice.")
    expect(after["first.md"]).toContain("model_profile: reviewer")
    for (const name of Object.keys(before).filter((file) => file !== "first.md")) {
      expect(after[name], `${name} must stay byte-identical`).toBe(before[name])
    }
  } finally {
    rmSync(projectPath, { recursive: true, force: true })
  }
})
