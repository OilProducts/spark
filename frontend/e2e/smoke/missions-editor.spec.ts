import { customModel } from '../fixtures/model-picker'
import { expect, test, type Page } from '@playwright/test'
import { conversationPage, gotoWithRegisteredProject, stubProjectMetadata } from '../fixtures/smoke-helpers'

const project = '/tmp/missions-editor-smoke'
const at = (day: number) => `2026-09-${String(day).padStart(2, "0")} 12:00:00.0 +00:00:00`
const longObjective = 'Search should return matching documents across every indexed project, ranked by relevance.\n\nKeep the diff small and cover the ranking with tests. '.repeat(4)
const closingSummary = 'Old index removed.\n- Dropped the legacy tables\n- Rebuilt the search cache\n- Verified every project still indexes\n- Cleaned up the migration scripts\n- Updated the docs'
const question = { flow_name: 'software-development/review-change.yaml', node_id: 'confirm', options: [{ key: 'S', label: 'Ship it', value: 'Ship it' }, { key: 'H', label: 'Hold', value: 'Hold' }], prompt: 'Ship the ranking change?', question_id: 'confirm-1', root_run_id: 'run-review', run_id: 'run-review' }
const mission = (id: string, title: string, status: string, day: number, extra: Record<string, unknown> = {}) => ({
  id, project_path: project, revision: 1, status, created_at: at(day), updated_at: at(day), started_at: status === 'draft' ? null : at(day), conversation_id: status === 'draft' ? null : id,
  fields: { title, description: longObjective, archived: false, budget: { concurrent_runs: 4, total_runs: 25 } },
  activity: [],
  ...extra,
})
const roster = (run_id: string, flow_name: string, summary: string, status: string) => ({ run_id, flow_name, summary, launched_at: at(12), status })
const initialMissions = (draft: Record<string, unknown> = {}, gate: Record<string, unknown> = {}, running: Record<string, unknown> = {}) => [
  mission('mission-draft', 'Draft the importer', 'draft', 10, draft),
  mission('mission-running', 'Ship search ranking with a title long enough to wrap onto a second line', 'running', 12, { runs: [roster('run-build', 'software-development/implement-change.yaml', 'Implement ranking', 'running')], playbook: { name: 'bug-report', title: 'Bug report', description: 'Fix a bug.', text: 'Reproduce the defect first.' }, ...running }),
  mission('mission-gate', 'Review the ranking change', 'needs_you', 11, { runs: [roster('run-build', 'software-development/implement-change.yaml', 'Implement ranking', 'completed'), roster('run-review', 'software-development/review-change.yaml', 'Review ranking', 'waiting')], question, ...gate }),
  mission('mission-closed', 'Retire the old index', 'closed', 9, { closed: { status: 'done', reason: closingSummary, at: '2026-09-09 9:00:00.5 +00:00:00', actor: 'assistant' } }),
  mission('mission-archived', 'Rename the index files', 'closed', 8, { closed: { status: 'failed', reason: 'Gave up', at: at(8), actor: 'assistant' }, fields: { title: 'Rename the index files', description: 'Rename them.', archived: true } }),
]
const run = (run_id: string, title: string, flow_name: string, status: string, token_usage: number) => ({
  run_id, title, flow_name, status, outcome: status === 'completed' ? 'success' : null, working_directory: project, project_path: project, model: 'gpt-5',
  started_at: '2026-09-12T12:00:00Z', ended_at: status === 'completed' ? '2026-09-12T12:14:00Z' : null, last_error: '', token_usage,
})
const turn = (id: string, role: string, content: string, kind = 'message') => ({ id, role, content, kind, status: 'complete', timestamp: '2026-09-12T12:00:00Z' })
const transcript = (id: string) => ({
  revision: 5, conversation_id: id, project_path: project,
  turns: [
    // Older missions opened by repeating the objective; the start line replaces it either way.
    turn('u1', 'user', id === 'mission-gate' ? `Objective:\n${longObjective}\n\nBegin work on this mission.` : 'Begin work on this mission.'),
    turn('a1', 'assistant', 'I launched **implement-change** for the ranking work and will report back when it finishes.'),
    turn('u2', 'user', 'Run run-build (software-development/implement-change.yaml, "Implement ranking") ended completed.\n\nUser: Keep the diff small.'),
    ...(id === 'mission-gate' ? [turn('u3', 'user', `Run question in run run-review (software-development/review-change.yaml, "Review ranking"): ${JSON.stringify(question)}`), turn('a2', 'assistant', 'The review asks whether to ship. That is your call.')] : []),
    ...(id === 'mission-closed' ? [turn('n1', 'system', `Closed as done: ${closingSummary}`, 'mission_notice')] : []),
  ],
})
// The turns share a timestamp, so each takes its listed position.
const transcriptPage = (fixture: ReturnType<typeof transcript>) => conversationPage({ ...fixture, turns: fixture.turns.map((entry, index) => ({ ...entry, position: index + 1 })) })

async function stubMissions(page: Page, draft: Record<string, unknown> = {}, gate: Record<string, unknown> = {}, running: Record<string, unknown> = {}) {
  const missions = initialMissions(draft, gate, running)
  const posts: { url: string; body: unknown }[] = []
  await page.route('**/workspace/api/live/events**', route => route.fulfill({ status: 200, contentType: 'text/event-stream', body: '' }))
  await stubProjectMetadata(page)
  await page.route('**/attractor/runs**', route => route.fulfill({ json: { runs: [run('run-build', 'Rank search results by relevance', 'software-development/implement-change.yaml', 'completed', 193_000), run('run-review', 'Review the ranking diff', 'software-development/review-change.yaml', 'waiting', 12_000)] } }))
  await page.route('**/workspace/api/conversations/mission-*', route => route.request().method() === 'GET'
    ? route.fulfill({ json: transcriptPage(transcript(new URL(route.request().url()).pathname.split('/').pop()!)) })
    : route.fallback())
  await page.route('**/workspace/api/playbooks/bug-report?*', route => route.fulfill({ json: { name: 'bug-report', title: 'Bug report', description: 'Fix a bug.', text: 'Reproduce the defect first.' } }))
  await page.route('**/workspace/api/playbooks?*', route => route.fulfill({ json: [{ name: 'bug-report', title: 'Bug report', description: 'Fix a bug.' }] }))
  await page.route('**/workspace/api/missions**', route => {
    const request = route.request()
    const id = /\/missions\/([^/?]+)/.exec(request.url())?.[1]
    if (!id) return route.fulfill({ json: { missions } })
    const body = request.postDataJSON()
    posts.push({ url: new URL(request.url()).pathname, body })
    const index = missions.findIndex(item => item.id === id)
    if (request.method() === 'PATCH') missions[index] = { ...missions[index], revision: missions[index].revision + 1, fields: { ...missions[index].fields, ...body.fields } }
    return route.fulfill({ json: missions[index] })
  })
  return posts
}

for (const theme of ['light', 'dark']) test(`missions conversation view ${theme}`, async ({ page }) => {
  const posts = await stubMissions(page)
  await gotoWithRegisteredProject(page, project)
  await page.evaluate(theme => document.documentElement.classList.toggle('dark', theme === 'dark'), theme)
  await page.getByTestId('activity-missions').click()

  // One list in the side panel grouped by state, each row naming its project in one short line; archived missions stay hidden.
  const panel = page.getByTestId('missions-view').getByTestId('side-panel')
  await expect(panel.getByRole('heading', { level: 3 })).toHaveText(['Needs you', 'Running', 'Drafts', 'Closed'])
  await expect(panel.getByLabel('1 matching missions')).toHaveCount(4)
  await expect(panel.getByTestId('mission-project').first()).toContainText('missions-editor-smoke')
  await expect(page.getByRole('button', { name: 'Review the ranking change' })).toHaveAccessibleDescription('Ship the ranking change?')
  // The Drafts group already says the state, so the row's line starts with the date.
  await expect(page.getByRole('button', { name: 'Draft the importer' })).toHaveAccessibleDescription(/^created Sep 10/)
  const closedRow = page.getByRole('button', { name: 'Retire the old index', exact: true })
  await expect(closedRow).toHaveAccessibleDescription(/^Done · Sep 9/)
  const closedLine = closedRow.getByTestId('mission-status-line')
  expect((await closedLine.boundingBox())!.height).toBeLessThan(20)
  await expect(page.getByText(/Dropped the legacy tables/)).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Rename the index files' })).toHaveCount(0)
  await expect(page.getByRole('button', { name: /^(Archive|Restore)/ })).toHaveCount(0)
  await page.screenshot({ animations: 'disabled', path: test.info().outputPath('list.png') })

  // A mission that needs you ends its thread with the question; an option posts as your reply.
  await page.getByRole('button', { name: 'Review the ranking change' }).click()
  const detail = page.getByRole('region', { name: 'Mission details' })
  await expect(detail.getByRole('status')).toHaveText(/^Needs you Ship the ranking change\?/)
  await expect(detail.getByRole('button', { name: 'Mark mission done' })).toBeVisible()
  await expect(detail.getByRole('button', { name: 'Cancel mission' })).toBeVisible()
  const events = detail.getByTestId('mission-event')
  await expect(events).toHaveCount(3)
  await expect(events.nth(0)).toContainText('Mission started')
  await expect(events.nth(1)).toContainText('Rank search results by relevance ended · Completed')
  // A question reads "<run> asked", with its prompt in full under the line.
  await expect(events.nth(2)).toHaveText(/Review the ranking diff asked/)
  await expect(events.nth(2).locator('xpath=ancestor::li[1]')).toContainText('Ship the ranking change?')
  await expect(detail.getByText('Keep the diff small.')).toBeVisible()
  const ask = detail.getByRole('region', { name: 'Waiting on you' })
  const thread = detail.getByTestId('mission-conversation')
  expect((await ask.boundingBox())!.y).toBeGreaterThan((await detail.getByText('That is your call.').boundingBox())!.y)
  await expect(ask.getByText('Ship the ranking change?')).toBeVisible()
  await expect(detail.getByLabel('Reply')).toBeVisible()
  // The objective appears once, in the rail.
  const rail = detail.getByRole('complementary', { name: 'Mission overview' })
  await expect(detail.getByText(/^Search should return matching documents/)).toHaveCount(1)
  await expect(rail.getByRole('region', { name: 'Objective' })).toContainText('Search should return matching documents')
  expect(await thread.getByText(/Search should return matching documents/).count()).toBe(0)
  // The rail lists the runs, joined with their facts, and budget, tokens and model.
  const runs = rail.getByRole('region', { name: 'Runs' })
  await expect(runs.getByRole('link')).toHaveText(['Rank search results by relevance', 'Review the ranking diff'])
  await expect(runs.getByRole('link', { name: 'Review the ranking diff' })).toHaveAttribute('href', '#/runs/run-review')
  await expect(runs).toContainText('Implement Change')
  await expect(runs).toContainText('14m')
  await expect(rail.getByRole('region', { name: 'Budget' })).toContainText('2 of 25 runs · up to 4 at once')
  await expect(rail.getByRole('region', { name: 'Spent' })).toContainText('205k tokens across runs')
  await expect(rail.getByRole('region', { name: 'Model' })).toContainText('Project default')
  await page.screenshot({ animations: 'disabled', path: test.info().outputPath('needs-you.png') })
  await ask.getByRole('button', { name: 'Ship it' }).click()
  await expect.poll(() => posts.at(-1)).toEqual({ url: '/workspace/api/missions/mission-gate/events', body: { kind: 'human.message', payload: { message: 'Ship it' } } })

  // Model and budget edit in place in the rail.
  await detail.getByRole('button', { name: 'Mission actions' }).click()
  await expect(page.getByRole('menuitem')).toHaveText(['Edit', 'Model', 'Budget', 'Archive'])
  await page.getByRole('menuitem', { name: 'Model', exact: true }).click()
  const modelForm = rail.getByRole('form', { name: 'Model', exact: true })
  await expect(modelForm.getByRole('button', { name: /^Model:/ })).toContainText('Project default')
  await customModel(page, 'mission-custom-model', modelForm)
  await modelForm.getByRole('button', { name: 'Cancel', exact: true }).click()
  await rail.getByRole('button', { name: 'Edit budget' }).click()
  await expect(rail.getByRole('form', { name: 'Budget' }).getByLabel('Total runs')).toHaveValue('25')
  await rail.getByRole('form', { name: 'Budget' }).getByRole('button', { name: 'Cancel' }).click()

  // Following a run link opens it on the Runs page.
  await runs.getByRole('link', { name: 'Rank search results by relevance' }).click()
  await expect(detail).toBeHidden()
  await page.getByTestId('activity-missions').click()
  await detail.getByRole('button', { name: 'Close details' }).click()

  // A draft shows an empty thread, Start and Edit, and a disabled reply box.
  await page.getByRole('button', { name: 'Draft the importer' }).click()
  await expect(detail.getByText(/No conversation yet/)).toBeVisible()
  await expect(detail.getByRole('button', { name: 'Start' })).toBeVisible()
  await expect(detail.getByRole('button', { name: 'Edit', exact: true })).toBeVisible()
  await expect(detail.getByLabel('Reply')).toBeDisabled()
  await page.screenshot({ animations: 'disabled', path: test.info().outputPath('draft.png') })
  await detail.getByRole('button', { name: 'Edit', exact: true }).click()
  await expect(detail.getByLabel('Title', { exact: true })).toBeFocused()
  await expect(detail.getByLabel('Playbook').getByRole('option', { name: 'Bug report' })).toBeAttached()
  await page.keyboard.press('Escape')
  await expect(detail).toBeHidden()

  // A closed mission ends with its outcome and has no reply box.
  await closedRow.click()
  await expect(detail.getByRole('status')).toHaveText(/^Done Sep 9/)
  const outcome = detail.getByRole('region', { name: 'Outcome' })
  await expect(outcome).toContainText('Closed as done · Sep 9')
  await expect(outcome).toContainText('Dropped the legacy tables')
  await expect(detail.getByText(/Dropped the legacy tables/)).toHaveCount(1)
  await expect(detail.getByLabel('Reply')).toHaveCount(0)
  await page.screenshot({ animations: 'disabled', path: test.info().outputPath('closed.png') })

  // Archive and Restore work from the actions; archived missions show only with Show archived.
  await detail.getByRole('button', { name: 'Archive', exact: true }).click()
  await expect(closedRow).toHaveCount(0)
  await expect(detail.getByRole('status')).toContainText('· Archived')
  await page.getByRole('button', { name: 'Show archived' }).click()
  await expect(closedRow).toHaveAccessibleDescription(/ · Archived$/)
  await expect(page.getByRole('button', { name: 'Rename the index files' })).toBeVisible()
  await detail.getByRole('button', { name: 'Restore', exact: true }).click()
  await expect(closedRow).toHaveAccessibleDescription(/^Done · Sep 9$/)
  await page.getByRole('button', { name: 'Hide archived' }).click()
  await expect(closedRow).toBeVisible()
  await expect(page.getByRole('button', { name: 'Rename the index files' })).toHaveCount(0)
  expect(posts.filter(post => post.url.endsWith('/mission-closed')).map(post => post.body)).toEqual([
    { revision: 1, fields: { archived: true }, actor: 'human' },
    { revision: 2, fields: { archived: false }, actor: 'human' },
  ])
})

test('missions event lines stay one line for long titles, errors and questions', async ({ page }) => {
  const long = 'Rebuild the search index for every project and verify that ranking stays stable across all of them '.repeat(3)
  const longQuestion = { ...question, prompt: `${long}Ship it?`, options: [{ label: `Ship it now ${long}` }, { label: 'Hold' }] }
  await stubMissions(page, {}, { question: longQuestion })
  await page.route('**/workspace/api/conversations/mission-gate?*', route => route.fulfill({ json: transcriptPage({ ...transcript('mission-gate'), turns: [
    turn('u1', 'user', `Run run-build (software-development/implement-change.yaml, "${long}") ended failed: ${long}\n\nstack trace follows.`),
    turn('u2', 'user', `Run question in run run-review (software-development/review-change.yaml, "Review ranking"): ${JSON.stringify(longQuestion)}`),
  ] }) }))
  await page.route('**/attractor/runs**', route => route.fulfill({ json: { runs: [] } }))
  await gotoWithRegisteredProject(page, project)
  await page.getByTestId('activity-missions').click()
  await page.getByRole('button', { name: 'Review the ranking change' }).click()
  const detail = page.getByRole('region', { name: 'Mission details' })
  const events = detail.getByTestId('mission-event')
  await expect(events).toHaveCount(2)
  for (const event of await events.all()) {
    expect((await event.boundingBox())!.height).toBeLessThan(32)
    await expect(event.getByRole('link')).toHaveAttribute('href', /^#\/runs\/run-/)
    await expect(event.locator('time')).toBeVisible()
  }
  await expect(events.nth(1)).not.toContainText('Ship it now')
  // The full question and its options stay in the question section.
  const ask = detail.getByRole('region', { name: 'Waiting on you' })
  await expect(ask).toContainText(`${long}Ship it?`)
  await expect(ask.getByRole('button', { name: /^Ship it now/ })).toBeVisible()
})

test('missions rail stacks above the conversation at a narrow width', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 })
  await stubMissions(page)
  await gotoWithRegisteredProject(page, project)
  await page.getByTestId('activity-missions').click()
  const row = page.getByRole('button', { name: 'Review the ranking change' })
  await row.click()
  const detail = page.getByRole('region', { name: 'Mission details' })
  // The list panel stacks above the mission.
  await expect(page.getByTestId('missions-view')).toHaveAttribute('data-responsive-layout', 'stacked')
  expect((await row.boundingBox())!.y).toBeLessThan((await detail.boundingBox())!.y)
  const conversation = await detail.getByTestId('mission-conversation').boundingBox()
  const rail = await detail.getByRole('complementary', { name: 'Mission overview' }).boundingBox()
  // The overview leads, so the conversation and its reply box end the scroll.
  expect(conversation!.y).toBeGreaterThanOrEqual(rail!.y + rail!.height - 1)
  expect(rail!.width).toBeGreaterThan(300)
  await expect(detail.getByRole('region', { name: 'Waiting on you' })).toBeVisible()
  await page.screenshot({ animations: 'disabled', fullPage: true, path: test.info().outputPath('narrow.png') })
})

test('missions header keeps one short line for long summaries and questions at a narrow width', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 })
  const long = `Rebuild the search index for every project.\n${'Verify that ranking stays stable across all of them and report every regression you find. '.repeat(8)}`
  const longQuestion = { ...question, prompt: `${long}Ship it?` }
  const posts = await stubMissions(page, {}, { question: longQuestion }, { runs: [roster('run-build', 'software-development/implement-change.yaml', long, 'running')] })
  await gotoWithRegisteredProject(page, project)
  await page.getByTestId('activity-missions').click()
  for (const name of ['Ship search ranking with a title long enough to wrap onto a second line', 'Review the ranking change']) {
    await page.getByRole('button', { name }).click()
    const detail = page.getByRole('region', { name: 'Mission details' })
    const status = detail.getByRole('status')
    await expect(status).toContainText('Rebuild the search index')
    expect((await status.boundingBox())!.height).toBeLessThan(32)
    expect((await detail.getByTestId('mission-body').boundingBox())!.height).toBeGreaterThan(300)
    const reply = detail.getByRole('textbox', { name: 'Reply' })
    await reply.scrollIntoViewIfNeeded()
    await expect(reply).toBeInViewport()
    await expect(reply).toBeEditable()
    if (name === 'Review the ranking change') {
      // The thread still carries the whole question and its options.
      const ask = detail.getByRole('region', { name: 'Waiting on you' })
      await expect(ask).toContainText(`${long.replace('\n', ' ').trim().slice(-60)}`)
      await ask.getByRole('button', { name: 'Hold' }).scrollIntoViewIfNeeded()
      await expect(ask.getByRole('button', { name: 'Hold' })).toBeInViewport()
    }
    await detail.getByRole('button', { name: 'Close details' }).click()
  }
  expect(posts).toEqual([])
})

test('missions rail expands a short objective that wraps past four lines and a draft playbook', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  const description = 'Rank search results by relevance across every indexed project so the best matches appear first, and keep the change small with tests covering ties and empty queries too.'
  expect(description.length).toBeLessThan(200)
  await stubMissions(page, { fields: { title: 'Draft the importer', description, archived: false, playbook: 'bug-report' } })
  await gotoWithRegisteredProject(page, project)
  await page.getByTestId('activity-missions').click()
  await page.getByRole('button', { name: 'Draft the importer' }).click()
  const rail = page.getByRole('complementary', { name: 'Mission overview' })
  const objective = rail.getByRole('region', { name: 'Objective' })
  const text = objective.getByText(description)
  expect(await text.evaluate(element => element.scrollHeight > element.clientHeight)).toBe(true)
  await objective.getByRole('button', { name: 'Show full objective' }).click()
  expect(await text.evaluate(element => element.scrollHeight > element.clientHeight)).toBe(false)
  await expect(objective.getByRole('button', { name: 'Show less' })).toHaveAttribute('aria-expanded', 'true')
  // Before Start the playbook's text loads and expands.
  const playbook = rail.getByRole('region', { name: 'Playbook' })
  await expect(playbook.getByText('Reproduce the defect first.')).toBeHidden()
  await playbook.getByText('bug-report').click()
  await expect(playbook.getByText('Reproduce the defect first.')).toBeVisible()
})

const subagentSegment = (id: string, order: number, kind: string, extra: Record<string, unknown>) => ({
  id, turn_id: 'a1', order, kind, role: 'assistant', status: 'complete', timestamp: '2026-09-12T12:00:00Z', updated_at: '2026-09-12T12:00:00Z',
  completed_at: '2026-09-12T12:00:00Z', content: '', error: null, tool_call: null, source: null, ...extra,
})
const subagentCall = (id: string, order: number, status = 'completed') => subagentSegment(`seg-${id}`, order, 'tool_call', { role: 'system', tool_call: {
  id, kind: 'subagent', status, title: `Scout the ${id} index for ranking regressions`, command: null, file_paths: [], subagent_type: 'Explore',
  prompt: 'Look through the index.', output: status === 'running' ? null : 'Found the ranking code.',
} })
async function stubSubagents(page: Page, segments: unknown[]) {
  await page.route('**/workspace/api/conversations/mission-running?*', route => route.request().method() === 'GET'
    ? route.fulfill({ json: transcriptPage({ ...transcript('mission-running'), segments } as ReturnType<typeof transcript>) })
    : route.fallback())
}

test('missions split view keeps the conversation and the subagent readable, the overview stepping aside', async ({ page }) => {
  await stubMissions(page)
  await stubSubagents(page, [
    subagentCall('alpha', 1),
    subagentSegment('seg-note', 2, 'assistant_message', { content: 'Reading the ranking module now.', parent_call_id: 'alpha' }),
    subagentSegment('seg-answer', 3, 'assistant_message', { content: 'The scout found the ranking code.' }),
  ])
  await gotoWithRegisteredProject(page, project)
  await page.getByTestId('activity-missions').click()
  await page.getByRole('button', { name: /^Ship search ranking/ }).click()
  const detail = page.getByRole('region', { name: 'Mission details' })
  const rail = detail.getByRole('complementary', { name: 'Mission overview' })
  await expect(rail).toBeVisible()
  await detail.getByTestId('mission-subagent-split-alpha').click()
  await expect(rail).toBeHidden()
  const conversation = await detail.getByTestId('mission-conversation').boundingBox()
  const view = await detail.getByTestId('mission-subagent-view').boundingBox()
  // Side by side, each half wide enough to read, the conversation keeping its whole half.
  console.log(`widths: conversation ${conversation?.width} view ${view?.width}`)
  expect(conversation!.width).toBeGreaterThan(440)
  expect(view!.width).toBeGreaterThan(440)
  expect(view!.x).toBeGreaterThan(conversation!.x + conversation!.width - 1)
  await expect(detail.getByTestId('mission-conversation')).toContainText('The scout found the ranking code.')
  // Main anchors the subagent; its narration reads only in its own thread.
  await expect(detail.getByTestId('mission-conversation')).not.toContainText('Reading the ranking module now.')
  await expect(detail.getByTestId('mission-subagent-view')).toContainText('Reading the ranking module now.')
  // Closing the split brings the overview back.
  await detail.getByTestId('mission-subagent-split-toggle').click()
  await detail.getByTestId('mission-subagent-tab-main').click()
  await expect(rail).toBeVisible()
  await detail.getByTestId('mission-subagent-split-alpha').click()
  await expect(detail.getByTestId('mission-subagent-view')).toContainText('Reading the ranking module now.')
  await page.screenshot({ animations: 'disabled', path: test.info().outputPath('split.png') })
})

test('missions Escape closes an open subagent first, then the mission, from its view or its header', async ({ page }) => {
  await stubMissions(page)
  await stubSubagents(page, [
    subagentCall('alpha', 1),
    subagentSegment('seg-answer', 2, 'assistant_message', { content: 'The scout found the ranking code.' }),
  ])
  await gotoWithRegisteredProject(page, project)
  await page.getByTestId('activity-missions').click()
  const missionRow = page.getByRole('button', { name: /^Ship search ranking/ })
  const detail = page.getByRole('region', { name: 'Mission details' })
  const view = detail.getByTestId('mission-subagent-view')

  // Opened from its anchor in Main, which goes out of view with Main.
  await missionRow.click()
  await detail.getByTestId('mission-subagent-open-alpha').click()
  await expect(view).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(view).toHaveCount(0)
  await expect(detail).toBeVisible()
  await expect(detail.getByTestId('mission-subagent-tab-main')).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(detail).toHaveCount(0)

  // From the mission's header, outside the threads.
  await missionRow.click()
  await detail.getByTestId('mission-subagent-tab-alpha').click()
  await expect(view).toBeVisible()
  await detail.getByRole('button', { name: 'Mission actions' }).focus()
  await page.keyboard.press('Escape')
  await expect(view).toHaveCount(0)
  await expect(detail).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(detail).toHaveCount(0)
})

test('missions subagent bar keeps its labels readable on a phone, the rest under All', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 })
  await stubMissions(page)
  await stubSubagents(page, ['a', 'b', 'c', 'd'].map((id, index) => subagentCall(id, index + 1, 'running')))
  await gotoWithRegisteredProject(page, project)
  await page.getByTestId('activity-missions').click()
  await page.getByRole('button', { name: /^Ship search ranking/ }).click()
  const bar = page.getByRole('region', { name: 'Mission details' }).getByTestId('mission-subagent-bar')
  // Main and the newest running one; the rest wait under All.
  await expect(bar.locator('[data-testid^="mission-subagent-tab-"]:visible')).toHaveCount(2)
  await expect(bar.getByTestId('mission-subagent-tab-main')).toBeVisible()
  const label = await bar.getByTestId('mission-subagent-tab-d').locator('span').last().boundingBox()
  expect(label!.width).toBeGreaterThan(80)
  const barBox = await bar.boundingBox()
  const all = bar.getByTestId('mission-subagent-all')
  await expect(all).toBeVisible()
  expect((await all.boundingBox())!.x + (await all.boundingBox())!.width).toBeLessThanOrEqual(barBox!.x + barBox!.width + 1)
  await all.click()
  await expect(page.getByRole('menuitem')).toHaveCount(4)
  await page.screenshot({ animations: 'disabled', path: test.info().outputPath('phone-bar.png') })
})
