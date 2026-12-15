import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, expect, it, onTestFinished, vi } from 'vitest'
import { HistoryRoutingController, TriggersSessionController } from '@/app/AppSessionControllers'
import { missionKey, placeHash } from '@/app/runsRouting'
import { openAttentionItem } from '@/app/useAttention'
import { TriggersPanel } from '@/features/triggers/TriggersPanel'
import { createEmptyTriggerForm } from '@/features/triggers/model/triggerForm'
import { MissionsPanel } from '../MissionsPanel'
import { useStore } from '@/store'
import { conversationBatch, conversationMutationAck, conversationPage, conversationRows } from '@/test/conversationWire'

const fields = { title: 'Deliver search', description: '', archived: false }
type Task = { id: string; revision: number; fields: typeof fields; activity: unknown[]; status?: string; updated_at?: string; [key: string]: unknown }
let task: Task
let calls: { url: string; body: Record<string, unknown> }[]
let projectUses: { project_path: string; last_accessed_at?: string }[]
let snapshot: Record<string, unknown>
beforeEach(() => {
    window.innerWidth = 1440
    task = { id: 'task-1', project_path: '/project', revision: 1, fields: { ...fields }, activity: [], status: 'draft', updated_at: '2026-09-20 10:00:00.0 +00:00:00' }
    calls = []
    projectUses = []
    snapshot = conversation([])
    useStore.setState({ activeProjectPath: '/project', viewMode: 'missions', missionBoard: [], selectedMission: null, projectRegistry: {
        '/project': { directoryPath: '/project', isFavorite: false, lastAccessedAt: '2026-09-20T10:00:00Z' },
        '/other': { directoryPath: '/other', isFavorite: false, lastAccessedAt: null },
    } })
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
        if (url.startsWith('/workspace/api/triggers')) return { ok: true, json: async () => [] }
        if (url.includes('/chat-models')) return { ok: true, json: async () => ({ models: [{ provider: 'claude-code', id: 'opus', display: 'Opus', is_default: true, supported_reasoning_efforts: ['high'] }], providers: { codex: { status: 'unavailable', error: null } } }) }
        if (url.endsWith('/projects/state')) {
            const body = JSON.parse(String(init!.body)); projectUses.push(body)
            return { ok: true, status: 200, json: async () => ({ project_id: body.project_path, project_path: body.project_path, display_name: body.project_path.slice(1), created_at: '2026-09-01T00:00:00Z', last_opened_at: null, last_accessed_at: body.last_accessed_at, is_favorite: false, active_conversation_id: null }) }
        }
        if (init?.body) {
            const body = JSON.parse(String(init.body)); calls.push({ url, body })
            if (url.includes('/conversations/')) return { ok: true, json: async () => conversationMutationAck(positioned(snapshot)) }
            if (init.method === 'PATCH' && body.revision !== task.revision) return { ok: false, status: 409, json: async () => ({ detail: 'Conflict' }) }
            if (init.method === 'POST' && !url.includes('/missions/')) task = { ...task, id: 'task-new', revision: 1, fields: { ...task.fields, ...body.fields } }
            else if (body.fields) task = { ...task, revision: task.revision + 1, fields: { ...task.fields, ...body.fields } }
            return { ok: true, json: async () => task }
        }
        // A reload catches up from the window's watermark: the fixture's rows as one change batch.
        if (url.includes('/conversations/') && url.includes('/changes?')) return { ok: true, json: async () => conversationBatch(conversationRows(positioned(snapshot))) }
        if (url.includes('/conversations/')) return { ok: true, json: async () => page(snapshot) }
        if (url === `/workspace/api/playbooks/bug-report?project_path=${encodeURIComponent('/project')}`) return { ok: true, json: async () => ({ name: 'bug-report', title: 'Bug report', description: 'Fix a bug.', text: 'Reproduce the draft first.' }) }
        if (url === `/workspace/api/playbooks?project_path=${encodeURIComponent('/project')}`) return { ok: true, json: async () => [{ name: 'bug-report', title: 'Bug report', description: 'Fix a bug.' }] }
        return { ok: true, json: async () => ({ missions: [task] }) }
    }))
})
afterEach(() => { vi.unstubAllGlobals(); vi.useRealTimers() })

function conversation(turns: unknown[], revision = turns.length) {
    return { schema_version: 5, revision, conversation_id: 'task-1', project_path: '/project', turns, segments: [], event_log: [], flow_run_requests: [], flow_launches: [] }
}
/** Turns share a timestamp, so each carries its transcript position. */
const positioned = (fixture: Record<string, unknown>) => ({ ...fixture, turns: (fixture.turns as Record<string, unknown>[]).map((entry, index) => ({ ...entry, position: entry.position ?? index + 1 })) })
/** The conversation GET response: the fixture's newest page, under the requested conversation id. */
const page = (fixture: unknown, conversationId?: string) => {
    const record = fixture as Record<string, unknown>
    return conversationPage(positioned({ ...record, conversation_id: conversationId ?? record.conversation_id }))
}
const turn = (id: string, role: string, content: string, kind = 'message') => ({ id, role, content, kind, status: 'complete', timestamp: '2026-09-20T10:00:00Z' })
const detail = () => within(screen.getByRole('region', { name: 'Mission details' }))
const editor = detail
/** Opens the header menu and picks an action. */
function menu(action: string) {
    fireEvent.keyDown(detail().getByRole('button', { name: 'Mission actions' }), { key: 'Enter' })
    fireEvent.click(screen.getByRole('menuitem', { name: action }))
}
const editMission = () => menu('Edit')
/** Starts a new mission, picking its project. */
async function newMission(project = '/project') {
    fireEvent.keyDown(screen.getByRole('button', { name: 'New mission' }), { key: 'Enter' })
    fireEvent.click(screen.getAllByTestId('project-picker-item').find(item => item.dataset.projectPath === project)!)
    await screen.findByLabelText('Title')
}
const mission = (overrides: Partial<Task>) => ({ ...task, ...overrides, fields: { ...task.fields, ...(overrides.fields ?? {}) } })

it('groups missions by derived status, newest update first, hiding empty groups', async () => {
    const board = [
        mission({ id: 'a', status: 'running', updated_at: '2026-09-20 09:00:00.0 +00:00:00', fields: { ...fields, title: 'Older running' }, runs: [{ run_id: 'r1', flow_name: 'work/build.yaml', summary: 'Build', launched_at: 't', status: 'running' }] }),
        mission({ id: 'b', status: 'running', updated_at: '2026-09-21 09:00:00.0 +00:00:00', fields: { ...fields, title: 'Newer running' } }),
        mission({ id: 'c', status: 'needs_you', fields: { ...fields, title: 'Gated' }, runs: [{ run_id: 'r2', flow_name: 'work/review.yaml', summary: 'Review it', launched_at: 't', status: 'waiting' }], question: { prompt: 'Ship the review?', options: [{ label: 'Ship it', value: 'ship' }], root_run_id: 'r2' } }),
        mission({ id: 'd', status: 'closed', fields: { ...fields, title: 'Finished' }, closed: { status: 'done', reason: 'Shipped', at: '2026-09-20 10:00:00.0 +00:00:00' } }),
    ]
    vi.mocked(fetch).mockImplementation(async () => ({ ok: true, json: async () => ({ missions: board }) }) as Response)
    render(<MissionsPanel active />)
    await screen.findByRole('button', { name: 'Gated' })
    expect(screen.getAllByRole('heading', { level: 3 }).map(heading => heading.firstChild?.textContent)).toEqual(['Needs you', 'Running', 'Closed'])
    const running = within(screen.getByRole('region', { name: 'Running' }))
    expect(running.getAllByRole('button').map(button => button.getAttribute('aria-label'))).toEqual(['Newer running', 'Older running'])
    expect(running.getByText(/^Build · /)).toBeInTheDocument()
    expect(running.getByText('Agent is working')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Gated' })).toHaveAccessibleDescription('Ship the review?')
    // A closed row says how and when it closed, never why.
    expect(screen.getByRole('button', { name: 'Finished' }).getAttribute('aria-describedby')).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Finished' })).toHaveAccessibleDescription(/^Done · Sep 20/)
    expect(screen.queryByText(/Shipped/)).not.toBeInTheDocument()
    expect(screen.queryByRole('region', { name: 'Drafts' })).not.toBeInTheDocument()
    // Archive and Restore live in the mission's actions, not on the rows.
    expect(screen.queryAllByRole('button', { name: /^(Archive|Restore)/ })).toEqual([])
})

it('archives closed rows and shows them again with Show archived', async () => {
    task = mission({ status: 'closed', closed: { status: 'done', reason: 'Shipped', at: 't' } })
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    fireEvent.click(detail().getByRole('button', { name: 'Archive' }))
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Deliver search' })).not.toBeInTheDocument())
    expect(calls[0].body).toEqual({ revision: 1, fields: { archived: true }, actor: 'human' })
    fireEvent.click(screen.getByRole('button', { name: 'Show archived' }))
    expect(screen.getByRole('button', { name: 'Deliver search' })).toHaveAccessibleDescription(/ · Archived$/)
    fireEvent.click(detail().getByRole('button', { name: 'Restore' }))
    await waitFor(() => expect(task.fields.archived).toBe(false))
    fireEvent.click(screen.getByRole('button', { name: 'Hide archived' }))
    expect(screen.getByRole('button', { name: 'Deliver search' })).toBeInTheDocument()
})

it('shows a draft with its objective in the rail, Start and Edit, and the reply box disabled', async () => {
    task.fields.description = 'Search should return matching documents.'
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    expect(within(detail().getByRole('complementary', { name: 'Mission overview' })).getByRole('region', { name: 'Objective' })).toHaveTextContent(task.fields.description)
    expect(detail().getByText(/No conversation yet/)).toBeInTheDocument()
    expect(detail().getByLabelText('Reply')).toBeDisabled()
    expect(detail().getByRole('button', { name: 'Edit' })).toBeInTheDocument()
    expect(detail().queryByRole('button', { name: 'Mark mission done' })).not.toBeInTheDocument()
    vi.mocked(fetch).mockImplementationOnce(async (url, init) => {
        calls.push({ url: String(url), body: JSON.parse(String(init?.body)) })
        task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
        return { ok: true, json: async () => task } as Response
    })
    fireEvent.click(detail().getByRole('button', { name: 'Start' }))
    await waitFor(() => expect(detail().getByLabelText('Reply')).toBeEnabled())
    // Start goes away once the mission runs, so focus moves to the mission's heading, not the page.
    expect(detail().getByRole('heading', { level: 1, name: 'Deliver search' })).toHaveFocus()
    expect(calls[0].url).toBe('/workspace/api/missions/task-1/start?project_path=%2Fproject')
    expect(detail().getByRole('status')).toHaveTextContent('Running Agent is working')
    expect(within(screen.getByRole('region', { name: 'Running' })).getByRole('button', { name: 'Deliver search' })).toBeInTheDocument()
})

it('keeps the launch and the completed remote run visible after unlinking, without opening a local namesake', async () => {
    task = mission({ status: 'needs_you', conversation_id: 'task-1', started_at: 't', runs: [
        { run_id: 'same', flow_name: 'work/local', summary: 'Local build', launched_at: 't', status: 'completed' },
        { run_id: 'same', flow_name: 'work/check', summary: 'Remote check', launched_at: 't', status: 'completed', environment_id: 'env-b' },
    ] })
    snapshot = conversation([
        turn('u1', 'user', 'Begin work on this mission.'),
        { ...turn('s1', 'system', 'Accepted', 'remote_launch'), remote_work: {
            kind: 'run', target_id: 'same', project_path: '/there', environment_id: 'env-b', summary: 'Remote check',
        } },
    ])
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    await waitFor(() => expect(detail().getAllByRole('button', { name: /Remote check · env-b .*unavailable/ })).toHaveLength(2))
    const runs = within(detail().getByRole('region', { name: 'Runs' }))
    expect(runs.getByRole('link', { name: 'Local build' })).toBeInTheDocument()
    expect(runs.getByRole('button', { name: /Remote check/ })).toBeDisabled()
})

it('reads the thread as quiet event lines, ends with the pending question, and replies post messages', async () => {
    const question = { flow_name: 'work/review.yaml', options: [{ key: 'S', label: 'Ship it', value: 'ship' }, { key: 'H', label: 'Hold', value: 'hold' }], prompt: 'Ship the build?', question_id: 'q-1', root_run_id: 'run-build', run_id: 'run-build' }
    task = mission({ status: 'needs_you', conversation_id: 'task-1', started_at: 't', fields: { ...fields, description: 'Ship search' }, question,
        runs: [{ run_id: 'run-build', flow_name: 'work/build.yaml', summary: 'Build', launched_at: 't', status: 'waiting' }] })
    snapshot = conversation([
        turn('u1', 'user', 'Begin work on this mission.'),
        turn('a1', 'assistant', 'Launched the build.'),
        turn('u2', 'user', 'Run run-build (work/build.yaml, "Build") ended completed.\n\nUser: Prefer small diffs'),
        turn('u3', 'user', `Run question in run run-build (work/build.yaml, "Build"): ${JSON.stringify(question)}`),
        turn('a2', 'assistant', 'Should I ship the build?'),
    ])
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    expect(await detail().findByText('Launched the build.')).toBeInTheDocument()
    // The objective shows once, in the rail; the thread opens with a quiet start line.
    expect(detail().getAllByText('Ship search')).toHaveLength(1)
    const events = detail().getAllByTestId('mission-event')
    expect(events.map(event => event.children[1].textContent)).toEqual(['Mission started', 'Build ended · Completed', 'Build asked'])
    // The question reads in full under its line.
    expect(events[2].nextElementSibling).toHaveTextContent('Ship the build?')
    expect(detail().getByText('Prefer small diffs')).toBeInTheDocument()
    const ask = within(detail().getByRole('region', { name: 'Waiting on you' }))
    expect(ask.getByText('Ship the build?')).toBeInTheDocument()
    fireEvent.click(ask.getByRole('button', { name: 'Ship it' }))
    await waitFor(() => expect(calls.at(-1)).toEqual({ url: '/workspace/api/missions/task-1/events?project_path=%2Fproject', body: { kind: 'human.message', payload: { message: 'Ship it' } } }))
    fireEvent.change(detail().getByLabelText('Reply'), { target: { value: 'Hold for now' } })
    fireEvent.click(detail().getByRole('button', { name: 'Send' }))
    await waitFor(() => expect(calls.at(-1)?.body).toEqual({ kind: 'human.message', payload: { message: 'Hold for now' } }))
    await waitFor(() => expect(detail().getByLabelText('Reply')).toHaveValue(''))
    // The rail lists the run with a link to it on the Runs page.
    const runs = within(detail().getByRole('region', { name: 'Runs' }))
    expect(runs.getByText('Needs input')).toBeInTheDocument()
    expect(runs.getByRole('link', { name: 'Build' })).toHaveAttribute('href', '#/runs/run-build')
    fireEvent.click(within(events[1]).getByRole('link', { name: 'Build' }))
    expect(useStore.getState().viewMode).toBe('runs')
})

it('opens with the start line when the first turn repeats the objective', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't', fields: { ...fields, description: 'Ship search' } })
    snapshot = conversation([
        turn('u1', 'user', 'Objective:\nShip search\n\nBegin work on this mission.'),
        turn('a1', 'assistant', 'On it.'),
    ])
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    expect(await detail().findByText('On it.')).toBeInTheDocument()
    expect(detail().getAllByText('Ship search')).toHaveLength(1)
    expect(detail().getAllByTestId('mission-event').map(event => event.children[1].textContent)).toEqual(['Mission started'])
})

it('drives close, cancel and archive from the header, and budget in the rail', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't', fields: { ...fields, budget: { concurrent_runs: 4, total_runs: 25 } } })
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    menu('Budget')
    const budget = within(detail().getByRole('form', { name: 'Budget' }))
    expect(budget.getByLabelText('Total runs')).toHaveValue(25)
    fireEvent.change(budget.getByLabelText('Total runs'), { target: { value: '40' } })
    fireEvent.click(budget.getByRole('button', { name: 'Save budget' }))
    await waitFor(() => expect(detail().queryByRole('form', { name: 'Budget' })).not.toBeInTheDocument())
    expect(calls.at(-1)?.body).toEqual({ revision: 1, fields: { budget: { concurrent_runs: 4, total_runs: 40 } }, actor: 'human' })
    expect(detail().getByRole('region', { name: 'Budget' })).toHaveTextContent('0 of 40 runs · up to 4 at once')
    fireEvent.click(detail().getByRole('button', { name: 'Mark mission done' }))
    await waitFor(() => expect(calls.at(-1)).toEqual({ url: '/workspace/api/missions/task-1/close?project_path=%2Fproject', body: { status: 'done' } }))
    fireEvent.click(detail().getByRole('button', { name: 'Cancel mission' }))
    await waitFor(() => expect(calls.at(-1)?.url).toBe('/workspace/api/missions/task-1/cancel?project_path=%2Fproject'))
    menu('Archive')
    await waitFor(() => expect(task.fields.archived).toBe(true))
    await waitFor(() => expect(detail().getByRole('status')).toHaveTextContent('· Archived'))
})

it('closes the open mission when the selection clears, as Back does, and says when a linked mission is gone', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    expect(detail().getByRole('heading', { name: 'Deliver search' })).toBeInTheDocument()
    act(() => useStore.getState().setSelectedMission(null))
    await waitFor(() => expect(screen.queryByRole('region', { name: 'Mission details' })).not.toBeInTheDocument())
    expect(screen.getByText('No mission selected')).toBeInTheDocument()
    act(() => useStore.getState().setSelectedMission({ projectPath: '/project', id: 'gone' }))
    expect(await screen.findByText('Mission not found')).toBeInTheDocument()
})

it('replaces the open mission with not found when a link names a mission that is gone', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    expect(detail().getByRole('heading', { name: 'Deliver search' })).toBeInTheDocument()
    act(() => useStore.getState().setSelectedMission({ projectPath: '/project', id: 'gone' }))
    expect(await screen.findByText('Mission not found')).toBeInTheDocument()
    expect(screen.queryByRole('region', { name: 'Mission details' })).not.toBeInTheDocument()
})

it('restores and removes a mission recorded with a native Windows path by its normalized project', async () => {
    task = mission({ project_path: 'C:\\Users\\alice\\repo', status: 'running', conversation_id: 'task-1', started_at: 't' })
    useStore.setState({
        projectRegistry: { ...useStore.getState().projectRegistry, 'C:/Users/alice/repo': { directoryPath: 'C:/Users/alice/repo', isFavorite: false, lastAccessedAt: null } },
        // A selection restored from storage holds the normalized path.
        selectedMission: { id: 'task-1', projectPath: 'C:/Users/alice/repo' },
    })
    render(<MissionsPanel active />)
    const region = await screen.findByRole('region', { name: 'Mission details' })
    expect(within(region).getByRole('heading', { name: 'Deliver search' })).toBeInTheDocument()
    expect(screen.queryByText('Mission not found')).not.toBeInTheDocument()

    act(() => useStore.getState().removeProject('C:/Users/alice/repo', '/project'))
    await waitFor(() => expect(screen.queryByRole('region', { name: 'Mission details' })).not.toBeInTheDocument())
    expect(useStore.getState().selectedMission).toBeNull()
    expect(useStore.getState().missionBoard).toEqual([])
})

it('keeps the route and history when an open mission recorded with a native Windows path is clicked again', async () => {
    task = mission({ project_path: 'C:\\work\\repo' })
    useStore.setState({ projectRegistry: { ...useStore.getState().projectRegistry, 'C:/work/repo': { directoryPath: 'C:/work/repo', isFavorite: false, lastAccessedAt: null } } })
    // A link names the project normalized, or, from an earlier version, with native backslashes.
    for (const projectPath of ['C:/work/repo', 'C:\\work\\repo']) {
        useStore.setState({ selectedMission: null })
        window.history.pushState(null, '', placeHash({ view: 'missions', missionId: missionKey({ projectPath, id: 'task-1' }) }))
        const view = render(<><HistoryRoutingController /><MissionsPanel active /></>)
        await screen.findByRole('region', { name: 'Mission details' })
        const hash = window.location.hash
        const start = window.history.length

        await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Deliver search' })) })
        expect(window.location.hash).toBe(hash)
        expect(window.history.length).toBe(start)
        view.unmount()
    }
})

it('keeps the route and history when the Inbox opens a Windows mission already open from the board', async () => {
    task = mission({ project_path: 'C:\\work\\repo', status: 'needs_you', conversation_id: 'task-1', started_at: 't' })
    useStore.setState({ projectRegistry: { ...useStore.getState().projectRegistry, 'C:/work/repo': { directoryPath: 'C:/work/repo', isFavorite: false, lastAccessedAt: null } } })
    window.history.pushState(null, '', '#/missions')
    render(<><HistoryRoutingController /><MissionsPanel active /></>)
    await act(async () => { fireEvent.click(within(await screen.findByRole('region', { name: 'Needs you' })).getByRole('button', { name: 'Deliver search' })) })
    await screen.findByRole('region', { name: 'Mission details' })
    const hash = window.location.hash
    const start = window.history.length

    // The Inbox's item carries the mission's native path.
    await act(async () => { openAttentionItem({ kind: 'mission', id: 'task-1', title: 'Deliver search', project_path: 'C:\\work\\repo', updated_at: 't' }) })
    expect(window.location.hash).toBe(hash)
    expect(window.history.length).toBe(start)
    // One Back returns to the board.
    act(() => window.history.back())
    await waitFor(() => expect(window.location.hash).toBe('#/missions'))
    expect(useStore.getState().selectedMission).toBeNull()
})

it('asks before closing or canceling a mission, and does nothing when kept open', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    vi.mocked(window.confirm).mockReturnValue(false)
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    fireEvent.click(detail().getByRole('button', { name: 'Mark mission done' }))
    fireEvent.click(detail().getByRole('button', { name: 'Cancel mission' }))
    await waitFor(() => expect(window.confirm).toHaveBeenCalledTimes(2))
    expect(vi.mocked(window.confirm).mock.calls.map(([text]) => text)).toEqual([
        'Its agent stops; runs already going finish on their own. A closed mission can’t be reopened.',
        'Its agent stops and its unfinished runs are canceled. A closed mission can’t be reopened.',
    ])
    expect(calls.filter(call => /\/(close|cancel)\?/.test(call.url))).toEqual([])
})

it('sets a draft mission\'s model on its conversation before Start', async () => {
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    menu('Model')
    const form = within(await detail().findByRole('form', { name: 'Model' }))
    fireEvent.click(form.getByRole('button', { name: /^Model:/ }))
    fireEvent.click(await screen.findByRole('option', { name: 'Opus' }))
    fireEvent.keyDown(form.getByRole('button', { name: /^Reasoning effort:/ }), { key: 'Enter' })
    fireEvent.click(screen.getByRole('menuitemradio', { name: 'High', exact: true }))
    fireEvent.click(form.getByRole('button', { name: 'Save model' }))
    await waitFor(() => expect(detail().queryByRole('form', { name: 'Model' })).not.toBeInTheDocument())
    expect(calls.at(-1)).toEqual({ url: '/workspace/api/conversations/task-1/settings', body: { project_path: '/project', expected_revision: '0', model_settings: { provider: 'claude-code', model: 'opus', reasoning_effort: 'high' } } })
})

it('starts a clean pane with its own transcript when another mission is selected, keeping each one\'s drafts', async () => {
    const a = mission({ id: 'a', status: 'running', conversation_id: 'conv-a', started_at: 't', fields: { ...fields, title: 'Mission A', budget: { concurrent_runs: 2, total_runs: 9 } } })
    const b = mission({ id: 'b', status: 'running', conversation_id: 'conv-b', started_at: 't', fields: { ...fields, title: 'Mission B' } })
    const snapshots: Record<string, unknown> = { 'conv-a': conversation([turn('a1', 'assistant', 'Working on A.')]), 'conv-b': conversation([turn('b1', 'assistant', 'Working on B.')]) }
    let releaseB = () => {}
    vi.mocked(fetch).mockImplementation(async url => {
        const id = /conversations\/([^/?]+)/.exec(String(url))?.[1]
        if (!id) return { ok: true, json: async () => ({ missions: [a, b] }) } as Response
        if (id === 'conv-b') await new Promise<void>(resolve => { releaseB = resolve })
        return { ok: true, json: async () => page(snapshots[id], id) } as Response
    })
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Mission A' }))
    expect(await detail().findByText('Working on A.')).toBeInTheDocument()
    menu('Budget')
    fireEvent.change(detail().getByLabelText('Reply'), { target: { value: 'For A only' } })
    fireEvent.click(screen.getByRole('button', { name: 'Mission B' }))
    await waitFor(() => expect(detail().getByRole('heading', { name: 'Mission B' })).toBeInTheDocument())
    expect(detail().queryByRole('form', { name: 'Budget' })).not.toBeInTheDocument()
    expect(detail().getByLabelText('Reply')).toHaveValue('')
    expect(detail().queryByText('Working on A.')).not.toBeInTheDocument()
    await act(async () => { releaseB() })
    expect(await detail().findByText('Working on B.')).toBeInTheDocument()
    // Coming back to A finds its unsent reply and open budget edit as left.
    fireEvent.click(screen.getByRole('button', { name: 'Mission A' }))
    await waitFor(() => expect(detail().getByRole('heading', { name: 'Mission A' })).toBeInTheDocument())
    expect(detail().getByLabelText('Reply')).toHaveValue('For A only')
    expect(within(detail().getByRole('form', { name: 'Budget' })).getByLabelText('Total runs')).toHaveValue(9)
})

it('shows the server reason when a control action is refused', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    vi.mocked(fetch).mockResolvedValueOnce({ ok: false, status: 409, json: async () => ({ detail: 'Mission is closed' }) } as Response)
    fireEvent.click(detail().getByRole('button', { name: 'Mark mission done' }))
    expect(await detail().findByText('Mission is closed')).toBeInTheDocument()
})

it('renders inline flow launches in the transcript with a link to the run', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    const at = '2026-09-20T10:00:00Z'
    snapshot = { ...conversation([turn('a1', 'assistant', 'Launching the build.')]),
        segments: [{ id: 'seg-launch', turn_id: 'a1', order: 1, kind: 'flow_launch', role: 'system', status: 'complete', timestamp: at, updated_at: at, revision: 1, completed_at: at, content: '', artifact_id: 'launch-1', error: null, tool_call: null, source: null }],
        flow_launches: [{ id: 'launch-1', created_at: at, updated_at: at, revision: 1, flow_name: 'work/build.yaml', summary: 'Build the search index', project_path: '/project', conversation_id: 'task-1', source_turn_id: 'a1', source_segment_id: 'seg-launch', status: 'launched', goal: null, launch_context: null, model: null, run_id: 'run-launch', launch_error: null }] }
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    const launch = await detail().findByTestId('mission-run-card')
    expect(launch).toHaveTextContent(/^Launched run · Build/)
    fireEvent.click(within(launch).getByRole('link', { name: 'Build the search index' }))
    expect(useStore.getState().viewMode).toBe('runs')
})

it('opens assistant turns with the worked meta, folds commands, shows thinking by default and keeps notices', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    const at = (seconds: number) => `2026-09-20T10:00:${String(seconds).padStart(2, '0')}Z`
    const segment = (id: string, order: number, kind: string, extra: Record<string, unknown>) => ({ id, turn_id: 'a1', order, kind, role: 'assistant', status: 'complete', timestamp: at(order), updated_at: at(order), completed_at: at(order), content: '', error: null, tool_call: null, source: null, ...extra })
    const call = (id: string, command: string, extra: Record<string, unknown> = {}) => ({ id, kind: 'command_execution', status: 'completed', title: 'Shell', command, output: `${id} output`, output_size: null, output_truncated: false, file_paths: [], completion_reason: null, ...extra })
    const notice = 'Could not start a turn: harness offline\n\nBegin work on this mission.'
    snapshot = { ...conversation([turn('u1', 'user', 'Begin work on this mission.'), turn('a1', 'assistant', 'Done.'), turn('n1', 'system', notice, 'mission_notice')]), segments: [
        segment('s1', 1, 'tool_call', { role: 'system', tool_call: call('c1', "/bin/zsh -lc 'git status'") }),
        segment('s2', 2, 'reasoning', { content: '**Planning the fix**\n\nCheck the index first.' }),
        segment('s3', 3, 'tool_call', { role: 'system', tool_call: call('c2', "/bin/zsh -lc 'cargo test'", { output: 'preview', output_size: 4096, output_truncated: true }) }),
        // Sixteen seconds after the turn began, so the timeline inserts "Worked for 16s" before the answer.
        segment('s4', 16, 'assistant_message', { content: 'Done.' }),
    ] }
    const base = vi.mocked(fetch).getMockImplementation()!
    vi.mocked(fetch).mockImplementation(async (url, init) => String(url).includes('/tool-output/') ? { ok: true, json: async () => ({ output: 'full cargo output', output_size: 4096 }) } as Response : base(url, init))
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    expect(await detail().findByText('Done.')).toBeInTheDocument()
    // The turn opens with a header carrying how long it worked, not a centered rule.
    expect(detail().getByText(/worked 16s$/)).toBeInTheDocument()
    expect(detail().queryByText(/Worked for/)).not.toBeInTheDocument()
    // The thought between the commands shows unless turned off, leaving each a plain row that drops the shell wrapper but keeps the full command as a tooltip.
    const thinking = detail().getByRole('button', { name: 'Hide thinking' })
    expect(detail().getByText('Planning the fix')).toBeInTheDocument()
    expect(detail().queryByRole('button', { name: 'Ran 2 commands' })).not.toBeInTheDocument()
    expect(detail().getByText('git status')).toBeInTheDocument()
    expect(detail().getByTestId('mission-tool-call-toggle-c1')).toHaveAttribute('title', "/bin/zsh -lc 'git status'")
    // With thinking off, both commands fold into one group.
    fireEvent.click(thinking)
    expect(thinking).toHaveAccessibleName('Show thinking')
    expect(detail().queryByText('Planning the fix')).not.toBeInTheDocument()
    const group = detail().getByRole('button', { name: 'Ran 2 commands' })
    expect(detail().queryByText('git status')).not.toBeInTheDocument()
    fireEvent.click(group)
    expect(group).toHaveAttribute('aria-expanded', 'true')
    expect(detail().getByText('git status')).toBeInTheDocument()
    fireEvent.click(thinking)
    expect(detail().getByText('Planning the fix')).toBeInTheDocument()
    // Opening a call with a truncated preview fetches its full output once.
    fireEvent.click(detail().getByTestId('mission-tool-call-toggle-c2'))
    expect(await detail().findByText('full cargo output')).toBeInTheDocument()
    expect(vi.mocked(fetch).mock.calls.map(([url]) => String(url)).filter(url => url.includes('/tool-output/'))).toEqual(['/workspace/api/conversations/task-1/tool-output/s3?project_path=%2Fproject'])
    // A notice the runtime appended on its own stays in the log as an event line, with the whole text as its tooltip.
    const events = detail().getAllByTestId('mission-event')
    expect(events.map(event => event.children[1].textContent)).toEqual(['Mission started', 'Could not start a turn: harness offline'])
    expect(events[1]).toHaveAttribute('title', notice)
})

it('answers a question the agent asks through its own tool mid-turn', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    const at = '2026-09-20T10:00:00Z'
    snapshot = { ...conversation([{ ...turn('a1', 'assistant', ''), status: 'streaming' }]),
        segments: [{ id: 'seg-ask', turn_id: 'a1', order: 1, kind: 'request_user_input', role: 'system', status: 'pending', timestamp: at, updated_at: at, completed_at: null, content: '', error: null, tool_call: null, source: null,
            request_user_input: { request_id: 'req-1', status: 'pending', questions: [{ id: 'q1', header: 'Publish?', question: 'Publish the report?', question_type: 'MULTIPLE_CHOICE', options: [{ label: 'Publish', description: null }, { label: 'Hold', description: null }], allow_other: true, is_secret: false }], answers: {}, submitted_at: null } }] }
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    fireEvent.click(await detail().findByRole('button', { name: 'Publish', exact: true }))
    fireEvent.click(detail().getByRole('button', { name: 'Submit' }))
    await waitFor(() => expect(calls.at(-1)).toEqual({ url: '/workspace/api/conversations/task-1/request-user-input/req-1/answer', body: { project_path: '/project', answers: { q1: 'Publish' } } }))
})

it('ends a closed mission with its outcome once, without cancel, close or the reply box', async () => {
    task = mission({ status: 'closed', conversation_id: 'task-1', started_at: 't', closed: { status: 'canceled', reason: 'Canceled by human', at: '2026-09-20 10:00:00.0 +00:00:00' } })
    snapshot = conversation([turn('a1', 'assistant', 'Stopping.'), turn('n1', 'system', 'Closed as canceled: Canceled by human', 'mission_notice')])
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    expect(await detail().findByText('Stopping.')).toBeInTheDocument()
    expect(detail().queryByLabelText('Reply')).not.toBeInTheDocument()
    expect(detail().getByRole('region', { name: 'Outcome' })).toHaveTextContent(/^Closed as canceled · Sep 20.*Canceled by human$/)
    expect(detail().getAllByText(/Canceled by human/)).toHaveLength(1)
    expect(detail().getByRole('status')).toHaveTextContent(/^Canceled Sep 20/)
    expect(detail().queryByRole('button', { name: 'Mark mission done' })).not.toBeInTheDocument()
    expect(detail().queryByRole('button', { name: 'Cancel mission' })).not.toBeInTheDocument()
    fireEvent.keyDown(detail().getByRole('button', { name: 'Mission actions' }), { key: 'Enter' })
    expect(screen.getAllByRole('menuitem').map(item => item.textContent)).toEqual(['Edit', 'Model', 'Budget', 'Archive'])
    expect(screen.getByRole('menuitem', { name: 'Model' })).toHaveAttribute('aria-disabled', 'true')
})

it('preserves drafts across refresh and tab activation, and reconciles concurrent changes', async () => {
    const view = render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: /Deliver search/ }))
    editMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'My draft' } })
    task = { ...task, revision: 2, fields: { ...task.fields, description: 'Server objective' } }
    fireEvent.click(screen.getByRole('button', { name: /^Save/ }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Your edits are preserved')
    view.rerender(<MissionsPanel active={false} />)
    view.rerender(<MissionsPanel active />)
    expect(await screen.findByRole('status')).toHaveTextContent('newer version')
    expect(screen.getByLabelText('Title')).toHaveValue('My draft')
    expect(screen.getByRole('button', { name: /^Save/ })).toBeDisabled()
    fireEvent.click(screen.getByRole('button', { name: 'Reconcile with latest revision' }))
    expect(screen.getByLabelText('Objective')).toHaveValue('Server objective')
    expect(screen.getByLabelText('Title')).toHaveValue('My draft')
    fireEvent.click(screen.getByRole('button', { name: /^Save/ }))
    await waitFor(() => expect(task.revision).toBe(3))
    expect(task.fields.description).toBe('Server objective')
})

it('says the board couldn’t load, in words, instead of offering a first mission', async () => {
    // A proxy's plain-text gateway error while Spark is down.
    vi.mocked(fetch).mockResolvedValueOnce(new Response('Error: connect ECONNREFUSED 127.0.0.1:8000', { status: 502 }))
    render(<MissionsPanel active />)
    const state = await screen.findByTestId('missions-load-state')
    expect(state).toHaveTextContent('Missions couldn’t load')
    expect(state).toHaveTextContent('Couldn’t reach Spark')
    expect(screen.queryByText('No missions yet')).toBeNull()
    expect(screen.queryByText(/not valid JSON|ECONNREFUSED/)).toBeNull()
    fireEvent.click(within(state).getByRole('button', { name: 'Try again' }))
    expect(await screen.findByRole('button', { name: /Deliver search/ })).toBeInTheDocument()
    expect(screen.queryByTestId('missions-load-state')).toBeNull()
})

it('loads once without polling and preserves drafts when opening other missions', async () => {
    const view = render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: /Deliver search/ }))
    editMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Unfinished edit' } })
    fireEvent.change(screen.getByLabelText('Objective'), { target: { value: 'Unfinished note' } })
    await newMission()
    fireEvent.click(screen.getByRole('button', { name: /Deliver search/ }))
    expect(screen.getByLabelText('Title')).toHaveValue('Unfinished edit')
    expect(screen.getByLabelText('Objective')).toHaveValue('Unfinished note')
    view.rerender(<MissionsPanel active={false} />)
    vi.useFakeTimers()
    const count = vi.mocked(fetch).mock.calls.length
    view.rerender(<MissionsPanel active />)
    await act(async () => { vi.advanceTimersByTime(60000) })
    expect(vi.mocked(fetch).mock.calls.length).toBe(count)
})

it('switches to a mission selected elsewhere while editing or drafting, keeping the draft', async () => {
    const other = mission({ id: 'task-2', fields: { ...fields, title: 'Other mission' } })
    vi.mocked(fetch).mockImplementation(async () => ({ ok: true, json: async () => ({ missions: [task, other] }) }) as Response)
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: /Deliver search/ }))
    editMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Unfinished edit' } })
    await act(async () => { useStore.getState().setSelectedMission({ id: 'task-2', projectPath: '/project' }) })
    expect(screen.queryByLabelText('Title')).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Other mission' })).toHaveAttribute('aria-current', 'true')
    fireEvent.click(screen.getByRole('button', { name: /Deliver search/ }))
    expect(screen.getByLabelText('Title')).toHaveValue('Unfinished edit')

    await newMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'New draft' } })
    await act(async () => { useStore.getState().setSelectedMission({ id: 'task-2', projectPath: '/project' }) })
    expect(screen.queryByLabelText('Title')).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Other mission' })).toHaveAttribute('aria-current', 'true')
    await newMission()
    expect(screen.getByLabelText('Title')).toHaveValue('New draft')
})

it('keeps unsaved edits while another view is open', async () => {
    const view = render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: /Deliver search/ }))
    editMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Project A draft' } })
    fireEvent.change(screen.getByLabelText('Objective'), { target: { value: 'Project A note' } })
    await act(async () => { useStore.setState({ activeProjectPath: '/other', viewMode: 'runs' }) })
    view.rerender(<MissionsPanel active={false} />)
    view.rerender(<MissionsPanel active />)
    expect(screen.getByLabelText('Title')).toHaveValue('Project A draft')
    expect(screen.getByLabelText('Objective')).toHaveValue('Project A note')
})

it('lists every project\'s missions with the project on each row, and asks which project a new one goes to', async () => {
    const board = [mission({ id: 'here', fields: { ...fields, title: 'Here' } }), mission({ id: 'there', project_path: '/other', fields: { ...fields, title: 'There' } })]
    const base = vi.mocked(fetch).getMockImplementation()!
    vi.mocked(fetch).mockImplementation(async (url, init) => {
        if (String(url).endsWith('/projects/state')) return base(url, init)
        if (init?.body) { calls.push({ url: String(url), body: JSON.parse(String(init.body)) }); return { ok: true, json: async () => ({ ...board[1], id: 'created', fields: { ...fields, title: 'New there' } }) } as Response }
        return { ok: true, json: async () => ({ missions: board }) } as Response
    })
    render(<MissionsPanel active />)
    await screen.findByRole('button', { name: 'There' })
    expect(vi.mocked(fetch).mock.calls[0][0]).toBe('/workspace/api/missions')
    expect(screen.getAllByTestId('mission-project').map(row => row.textContent)).toEqual(['project ·', 'other ·'])
    fireEvent.keyDown(screen.getByRole('button', { name: 'New mission' }), { key: 'Enter' })
    // The last-used project is suggested first.
    expect(screen.getAllByTestId('project-picker-item').map(item => item.dataset.projectPath)).toEqual(['/project', '/other'])
    fireEvent.click(screen.getAllByTestId('project-picker-item')[1])
    expect(await screen.findByTestId('new-mission-project')).toHaveTextContent('New mission in other')
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'New there' } })
    fireEvent.click(editor().getByRole('button', { name: 'Create mission' }))
    await waitFor(() => expect(calls.at(-1)?.url).toBe('/workspace/api/missions?project_path=%2Fother'))
    // Creating it records the project as last used, so the next new mission suggests it first.
    await waitFor(() => expect(projectUses).toEqual([expect.objectContaining({ project_path: '/other', last_accessed_at: expect.any(String) })]))
    fireEvent.keyDown(screen.getByRole('button', { name: 'New mission' }), { key: 'Enter' })
    expect(screen.getAllByTestId('project-picker-item').map(item => item.dataset.projectPath)).toEqual(['/other', '/project'])
})

it('creates with only a title, keeps the saved mission open and resets its baseline', async () => {
    render(<MissionsPanel active />)
    await newMission()
    expect(screen.getByLabelText('Title')).toHaveFocus()
    expect(screen.getByLabelText('Title')).toHaveAttribute('data-slot', 'input')
    expect(screen.getByLabelText('Objective')).toHaveAttribute('data-slot', 'textarea')
    expect(screen.queryByLabelText('Stage')).not.toBeInTheDocument()
    expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument()
    expect(screen.queryByText('Activity')).not.toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Quick capture' } })
    expect(screen.getByText('Unsaved changes')).toBeInTheDocument()
    fireEvent.click(editor().getByRole('button', { name: 'Create mission' }))
    await waitFor(() => expect(editor().getByRole('heading', { name: 'Quick capture' })).toHaveFocus())
    expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument()
    expect(task.fields.title).toBe('Quick capture')
    expect(calls).toHaveLength(1)
    expect(calls[0].body.revision).toBeUndefined()
})

it('creates with a picked playbook and shows it in the rail with its text expandable', async () => {
    render(<MissionsPanel active />)
    await newMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Fix parser' } })
    expect(screen.getByLabelText('Playbook')).toHaveValue('')
    await screen.findByRole('option', { name: 'Bug report' })
    fireEvent.change(screen.getByLabelText('Playbook'), { target: { value: 'bug-report' } })
    fireEvent.click(editor().getByRole('button', { name: 'Create mission' }))
    await waitFor(() => expect(calls).toHaveLength(1))
    expect(calls[0].body.fields).toMatchObject({ title: 'Fix parser', playbook: 'bug-report' })
    // Before Start the rail loads the named playbook's current text.
    const draftPlaybook = within(detail().getByRole('region', { name: 'Playbook' }))
    const draftText = await draftPlaybook.findByText('Reproduce the draft first.')
    expect(draftText).not.toBeVisible()
    fireEvent.click(draftPlaybook.getByText('bug-report'))
    expect(draftText).toBeVisible()

    task = mission({ status: 'running', conversation_id: 'task-new', started_at: 't', playbook: { name: 'bug-report', title: 'Bug report', description: 'Fix a bug.', text: 'Reproduce first.' } })
    act(() => { window.dispatchEvent(new CustomEvent('spark:mission-live-event', { detail: { projectPath: '/project', mission: task } })) })
    const playbook = within(detail().getByRole('region', { name: 'Playbook' }))
    // After Start the rail shows the frozen text, still expanded.
    const text = await playbook.findByText('Reproduce first.')
    expect(text).toBeVisible()
    fireEvent.click(playbook.getByText('bug-report'))
    expect(text).not.toBeVisible()
})

it('says why playbooks could not load instead of offering none', async () => {
    const answer = vi.mocked(fetch).getMockImplementation()!
    const failing = (status: number, detail: string) => new Response(JSON.stringify({ detail }), { status })
    let listFails = true
    vi.mocked(fetch).mockImplementation(async (input, init) => {
        const url = String(input)
        if (listFails && url.startsWith('/workspace/api/playbooks?')) return failing(500, 'playbooks unreadable')
        if (url.startsWith('/workspace/api/playbooks/')) return failing(404, 'unknown playbook')
        return answer(input, init)
    })
    render(<MissionsPanel active />)
    await newMission()
    expect(await editor().findByText('Playbooks unreadable')).toBeInTheDocument()
    fireEvent.click(editor().getByRole('button', { name: 'Discard draft' }))

    listFails = false
    await newMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Fix parser' } })
    await screen.findByRole('option', { name: 'Bug report' })
    expect(editor().queryByText('Playbooks unreadable')).not.toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Playbook'), { target: { value: 'bug-report' } })
    fireEvent.click(editor().getByRole('button', { name: 'Create mission' }))
    await waitFor(() => expect(calls).toHaveLength(1))
    // The rail names the draft's playbook and says why its text is missing.
    const playbook = within(detail().getByRole('region', { name: 'Playbook' }))
    expect(await playbook.findByText('Unknown playbook')).toBeInTheDocument()
    expect(playbook.getByText('bug-report')).toBeInTheDocument()
})

it('preserves a new draft on Close', async () => {
    render(<MissionsPanel active />)
    await newMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Draft title' } })
    fireEvent.click(editor().getByRole('button', { name: 'Close' }))
    await newMission()
    expect(screen.getByLabelText('Title')).toHaveValue('Draft title')
})

it('tracks reverted fields and discards to the latest revision', async () => {
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: /Deliver search/ }))
    editMission()
    expect(screen.getByLabelText('Title')).toHaveFocus()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Changed' } })
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Deliver search' } })
    expect(screen.queryByText('Unsaved changes')).not.toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Objective'), { target: { value: 'Note only' } })
    expect(screen.getByText('Unsaved changes')).toBeInTheDocument()
    fireEvent.keyDown(screen.getByLabelText('Title'), { key: 'Escape' })
    fireEvent.click(screen.getByRole('button', { name: /Deliver search/ }))
    expect(screen.getByLabelText('Objective')).toHaveValue('Note only')
    task = { ...task, revision: 2, fields: { ...task.fields, title: 'Server title' } }
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
    await screen.findByRole('status')
    fireEvent.click(editor().getByRole('button', { name: /^Discard/ }))
    expect(editor().getByRole('heading', { name: 'Server title' })).toHaveFocus()
    expect(screen.queryByLabelText('Title')).not.toBeInTheDocument()
})

it('locks editing and dismissal during saving and preserves input after failure', async () => {
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: /Deliver search/ }))
    editMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Keep this' } })
    let reject!: (error: Error) => void
    vi.mocked(fetch).mockImplementationOnce(() => new Promise((_, fail) => { reject = fail }))
    fireEvent.click(editor().getByRole('button', { name: /^Save/ }))
    expect(screen.getByLabelText('Title')).toBeDisabled()
    expect(editor().getByRole('button', { name: 'Close' })).toBeDisabled()
    fireEvent.keyDown(screen.getByLabelText('Title'), { key: 'Escape' })
    expect(screen.getByLabelText('Title')).toBeInTheDocument()
    await act(async () => { reject(new Error('Save unavailable')) })
    expect(await screen.findByRole('alert')).toHaveTextContent('Save unavailable')
    expect(screen.getByLabelText('Title')).toHaveValue('Keep this')
})

it('stacks the list above the mission at the narrow breakpoint and dismisses on Escape', async () => {
    window.innerWidth = 1023
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: /Deliver search/ }))
    expect(screen.getByTestId('missions-view')).toHaveAttribute('data-responsive-layout', 'stacked')
    expect(screen.getByRole('region', { name: 'Drafts' })).toBeInTheDocument()
    fireEvent.keyDown(detail().getByRole('heading', { level: 1 }), { key: 'Escape' })
    expect(screen.queryByRole('region', { name: 'Mission details' })).not.toBeInTheDocument()
    // The list alone shows: no "No mission selected" pane under it.
    expect(screen.queryByTestId('view-main')).not.toBeInTheDocument()
    // jsdom lays nothing out, so focus falls back to the list's search.
    await waitFor(() => expect(screen.getByLabelText('Search titles')).toHaveFocus())
})

it('keeps conflicts blocked after dismissal when the latest revision cannot be loaded', async () => {
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: /Deliver search/ }))
    editMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Conflicting edit' } })
    vi.mocked(fetch).mockResolvedValueOnce({ ok: false, status: 409, json: async () => ({}) } as Response)
    vi.mocked(fetch).mockRejectedValueOnce(new Error('Refresh unavailable'))
    fireEvent.click(editor().getByRole('button', { name: /^Save/ }))
    await waitFor(() => expect(editor().getByRole('button', { name: 'Close' })).toBeEnabled())
    fireEvent.click(editor().getByRole('button', { name: 'Close' }))
    fireEvent.click(screen.getByRole('button', { name: /Deliver search/ }))
    expect(screen.getByLabelText('Title')).toHaveValue('Conflicting edit')
    expect(screen.getByRole('status')).toHaveTextContent('This mission changed')
    expect(editor().getByRole('button', { name: /^Save/ })).toBeDisabled()
    fireEvent.click(editor().getByRole('button', { name: /^Discard/ }))
    expect(detail().getByRole('button', { name: 'Mission actions' })).toBeEnabled()
    expect(screen.queryByLabelText('Title')).not.toBeInTheDocument()
})

const live = (projectPath: string, update: unknown) => act(async () => {
    window.dispatchEvent(new CustomEvent('spark:mission-live-event', { detail: { projectPath, mission: update } }))
})
it('applies live upserts from every project without polling', async () => {
    render(<MissionsPanel active />)
    await screen.findByRole('button', { name: /Deliver search/ })
    vi.useFakeTimers()
    vi.mocked(fetch).mockClear()
    await act(async () => { vi.advanceTimersByTime(30000) })
    expect(fetch).not.toHaveBeenCalled()
    await live('/other', { ...task, id: 'task-live', project_path: '/other', status: 'needs_you', fields: { ...task.fields, title: 'Arrived live' } })
    expect(within(screen.getByRole('region', { name: 'Needs you' })).getByRole('button', { name: 'Arrived live' })).toBeInTheDocument()
    await live('/other', null)
    expect(vi.mocked(fetch).mock.calls.map(([url]) => url)).toEqual(['/workspace/api/missions'])
})

it('archives from the editor separately without saving or losing edited fields', async () => {
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    editMission()
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Unsaved title' } })
    fireEvent.click(screen.getByRole('button', { name: 'Archive mission' }))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Restore mission' })).toBeEnabled())
    expect(calls[0].body.fields).toEqual({ archived: true })
    expect(task.fields.title).toBe('Deliver search')
    expect(screen.getByLabelText('Title')).toHaveValue('Unsaved title')
    fireEvent.click(screen.getByRole('button', { name: /^Save/ }))
    await waitFor(() => expect(task.fields.title).toBe('Unsaved title'))
})

it('filters titles locally with matching counts and keeps the selected read view', async () => {
    task.fields.description = 'Paragraph one.\n\nParagraph two.'
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    expect(detail().getByRole('heading', { level: 1 })).toHaveFocus()
    expect(detail().getByText(task.fields.description, { normalizer: value => value })).toHaveClass('whitespace-pre-wrap')
    const count = vi.mocked(fetch).mock.calls.length
    fireEvent.change(screen.getByLabelText('Search titles'), { target: { value: 'DELIVER' } })
    expect(within(screen.getByRole('region', { name: 'Drafts' })).getByLabelText('1 matching missions')).toBeInTheDocument()
    fireEvent.change(screen.getByLabelText('Search titles'), { target: { value: 'missing' } })
    expect(screen.queryByRole('button', { name: 'Deliver search' })).not.toBeInTheDocument()
    expect(screen.getByText('No matches')).toBeInTheDocument()
    expect(detail().getByRole('heading', { level: 1 })).toHaveTextContent('Deliver search')
    fireEvent.click(screen.getByRole('button', { name: 'Clear search' }))
    expect(screen.getByRole('button', { name: 'Deliver search' })).toHaveAttribute('aria-current', 'true')
    expect(fetch).toHaveBeenCalledTimes(count)
})

it('shows waiting in Running and links targeting triggers from mission detail', async () => {
    task = { ...task, status: 'running', waiting: true, wait_reason: 'Review pending' }
    const original = vi.mocked(fetch).getMockImplementation()!
    vi.mocked(fetch).mockImplementation(async (url, init) => {
        if (String(url).startsWith('/workspace/api/triggers')) return { ok: true, json: async () => [{ id: 'watcher', project_path: '/project', revision: '1', name: 'Review watcher', source_type: 'webhook', enabled: true, created_at: '', updated_at: '', action: { mode: 'mission', mission_id: task.id }, source: {}, state: {} }] } as Response
        return original(url, init)
    })
    render(<MissionsPanel active />)
    const running = await screen.findByRole('region', { name: 'Running' })
    expect(within(running).getByText('Waiting: Review pending')).toBeVisible()
    expect(screen.queryByRole('region', { name: 'Needs you' })).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: task.fields.title }))
    fireEvent.click(await screen.findByRole('button', { name: 'Review watcher · webhook · Enabled' }))
    expect(useStore.getState().viewMode).toBe('triggers')
    expect(useStore.getState().triggersSession.selectedTriggerId).toBe(JSON.stringify(['/project', 'watcher']))
})


it.each(['Mark mission done', 'Cancel mission', 'agent close'])('%s updates mission detail and the cached Triggers view from live events', async (action) => {
    task = mission({ status: 'needs_you', started_at: 't' })
    let trigger = { id: 'watcher', project_path: '/project', revision: '1', name: 'Review watcher', source_type: 'schedule', enabled: true, created_at: '', updated_at: '', action: { mode: 'mission', mission_id: task.id }, source: { kind: 'interval', interval_seconds: 60 }, state: { recent_history: [], next_run_at: null } }
    useStore.setState({ viewMode: 'triggers', triggersSession: {
        status: 'idle', error: null, triggers: [], selectedTriggerId: null, revealedWebhookSecrets: {}, createFormOpen: false,
        newTriggerDraft: { form: createEmptyTriggerForm(null) }, editTriggerDraftsByTriggerId: {},
    } })
    const original = vi.mocked(fetch).getMockImplementation()!
    const close = () => {
        task = mission({ status: 'closed', closed: { status: action === 'Cancel mission' ? 'canceled' : 'done', actor: action === 'agent close' ? 'assistant' : 'human', reason: 'Finished', at: 't' } })
        // Closing disables through runtime state: the definition keeps its revision.
        trigger = { ...trigger, enabled: false }
        window.dispatchEvent(new CustomEvent('spark:trigger-live-event', { detail: { type: 'trigger.upsert', payload: { type: 'trigger_upsert', trigger } } }))
        window.dispatchEvent(new CustomEvent('spark:mission-live-event', { detail: { projectPath: '/project', mission: task } }))
    }
    vi.mocked(fetch).mockImplementation(async (url, init) => {
        if (String(url).startsWith('/workspace/api/triggers')) return { ok: true, json: async () => [trigger] } as Response
        if (init?.method === 'POST' && /\/(close|cancel)\?/.test(String(url))) {
            close()
            return { ok: true, json: async () => task } as Response
        }
        return original(url, init)
    })
    // Keep both views mounted while switching, as the app does for cached panels.
    function Panels() {
        const view = useStore(state => state.viewMode)
        return <><TriggersSessionController /><div hidden={view !== 'triggers'}><TriggersPanel /></div><div hidden={view !== 'missions'}><MissionsPanel active={view === 'missions'} /></div></>
    }
    render(<Panels />)
    const row = await screen.findByTestId('trigger-row-watcher')
    // The trigger row names only the exception: an enabled trigger carries no state word.
    expect(row).not.toHaveTextContent('Disabled')
    act(() => useStore.setState({ viewMode: 'missions' }))
    fireEvent.click(await screen.findByRole('button', { name: task.fields.title }))
    const heading = detail().getByRole('heading', { level: 1 })
    expect(await detail().findByRole('button', { name: 'Review watcher · schedule · Enabled' })).toBeVisible()
    if (action === 'agent close') act(close)
    else fireEvent.click(detail().getByRole('button', { name: action }))
    const link = await detail().findByRole('button', { name: 'Review watcher · schedule · Disabled' })
    expect(detail().getByRole('heading', { level: 1 })).toBe(heading)
    expect(useStore.getState().triggersSession.triggers[0]).toMatchObject({ enabled: false, revision: '1' })
    fireEvent.click(link)
    expect(screen.getByTestId('trigger-row-watcher')).toBe(row)
    expect(row).toHaveTextContent('Disabled')
})

/** Gives every element the same scroll geometry, with a clamped scrollTop of its own; jsdom lays nothing out. */
function scrollGeometry(clientHeight: number, scrollHeight: number) {
    const tops = new WeakMap<Element, number>()
    const geometry = { scrollHeight }
    Object.defineProperties(HTMLElement.prototype, {
        clientHeight: { configurable: true, get: () => clientHeight },
        scrollHeight: { configurable: true, get: () => geometry.scrollHeight },
        scrollTop: { configurable: true, get() { return tops.get(this) ?? 0 }, set(value: number) { tops.set(this, Math.max(0, Math.min(value, geometry.scrollHeight - clientHeight))) } },
    })
    onTestFinished(() => { for (const key of ['clientHeight', 'scrollHeight', 'scrollTop']) delete (HTMLElement.prototype as unknown as Record<string, unknown>)[key] })
    return geometry
}
/** The conversation's scrolling element: its own pane when wide, the whole body when narrow. */
const conversationScroller = () => window.innerWidth > 1023 ? detail().getByTestId('project-ai-conversation-body') : detail().getByTestId('mission-body')
/** Grows the conversation with a longer assistant reply, at a newer revision, announced by a live event. */
async function grow(geometry: { scrollHeight: number }, scrollHeight: number, reply: string) {
    geometry.scrollHeight = scrollHeight
    snapshot = conversation([turn('a1', 'assistant', 'Working on it.'), turn('u1', 'user', 'Keep going'), turn('a2', 'assistant', reply)], scrollHeight)
    await act(async () => { window.dispatchEvent(new CustomEvent('spark:conversation-live-event', { detail: { conversationId: 'task-1' } })) })
    expect(await detail().findByText(reply)).toBeInTheDocument()
}

it('follows the reply to the bottom after the operator sends a message', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    snapshot = conversation([turn('a1', 'assistant', 'Working on it.')])
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    await detail().findByText('Working on it.')
    const geometry = scrollGeometry(200, 400)
    const scroller = conversationScroller()
    scroller.scrollTop = 200
    fireEvent.change(detail().getByLabelText('Reply'), { target: { value: 'Keep going' } })
    fireEvent.click(detail().getByRole('button', { name: 'Send' }))
    await waitFor(() => expect(calls.at(-1)?.body).toEqual({ kind: 'human.message', payload: { message: 'Keep going' } }))
    await grow(geometry, 600, 'First part of the answer.')
    expect(scroller.scrollTop).toBe(400)
    await grow(geometry, 800, 'First part of the answer, and the rest of it.')
    expect(scroller.scrollTop).toBe(600)
})

it.each([['wide', 1440], ['narrow', 1023]])('keeps a scrolled-away position on the %s layout until the operator returns to the bottom', async (_, width) => {
    window.innerWidth = width
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    snapshot = conversation([turn('a1', 'assistant', 'Working on it.')])
    const geometry = scrollGeometry(200, 400)
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    await detail().findByText('Working on it.')
    const scroller = conversationScroller()
    expect(scroller.scrollTop).toBe(200)
    scroller.scrollTop = 50
    fireEvent.scroll(scroller)
    await grow(geometry, 600, 'More output.')
    expect(scroller.scrollTop).toBe(50)
    scroller.scrollTop = 400
    fireEvent.scroll(scroller)
    await grow(geometry, 800, 'Even more output.')
    expect(scroller.scrollTop).toBe(600)
})

it('starts an opened or switched mission at the bottom', async () => {
    const a = mission({ id: 'a', status: 'running', conversation_id: 'conv-a', started_at: 't', fields: { ...fields, title: 'Mission A' } })
    const b = mission({ id: 'b', status: 'running', conversation_id: 'conv-b', started_at: 't', fields: { ...fields, title: 'Mission B' } })
    const snapshots: Record<string, unknown> = { 'conv-a': conversation([turn('a1', 'assistant', 'Working on A.')]), 'conv-b': conversation([turn('b1', 'assistant', 'Working on B.')]) }
    vi.mocked(fetch).mockImplementation(async url => {
        const id = /conversations\/([^/?]+)/.exec(String(url))?.[1]
        return { ok: true, json: async () => id ? page(snapshots[id], id) : { missions: [a, b] } } as Response
    })
    scrollGeometry(200, 400)
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Mission A' }))
    await detail().findByText('Working on A.')
    const scroller = conversationScroller()
    expect(scroller.scrollTop).toBe(200)
    scroller.scrollTop = 0
    fireEvent.scroll(scroller)
    fireEvent.click(screen.getByRole('button', { name: 'Mission B' }))
    await detail().findByText('Working on B.')
    expect(conversationScroller().scrollTop).toBe(200)
})

it('returns a mission to where the operator left it once its history loads', async () => {
    const a = mission({ id: 'a', status: 'running', conversation_id: 'conv-restore-a', started_at: 't', fields: { ...fields, title: 'Mission A' } })
    const b = mission({ id: 'b', status: 'running', conversation_id: 'conv-restore-b', started_at: 't', fields: { ...fields, title: 'Mission B' } })
    const snapshots: Record<string, unknown> = { 'conv-restore-a': conversation([turn('a1', 'assistant', 'Working on A.')]), 'conv-restore-b': conversation([turn('b1', 'assistant', 'Working on B.')]) }
    let held: (() => void) | null = null
    let returning = false
    vi.mocked(fetch).mockImplementation(async url => {
        const id = /conversations\/([^/?]+)/.exec(String(url))?.[1]
        if (id && held === null && returning) await new Promise<void>(resolve => { held = resolve })
        return { ok: true, json: async () => id ? page(snapshots[id], id) : { missions: [a, b] } } as Response
    })
    const geometry = scrollGeometry(200, 400)
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Mission A' }))
    await detail().findByText('Working on A.')
    conversationScroller().scrollTop = 50
    fireEvent.scroll(conversationScroller())
    fireEvent.click(screen.getByRole('button', { name: 'Mission B' }))
    await detail().findByText('Working on B.')
    // A's history loads after its detail mounts; the placeholder cannot scroll.
    geometry.scrollHeight = 200
    returning = true
    fireEvent.click(screen.getByRole('button', { name: 'Mission A' }))
    await waitFor(() => expect(held).not.toBeNull())
    expect(conversationScroller().scrollTop).toBe(0)
    geometry.scrollHeight = 400
    await act(async () => { held!() })
    await detail().findByText('Working on A.')
    expect(conversationScroller().scrollTop).toBe(50)
})

it('pins the subagent bar above the mission body and opens a subagent over it, Reply included, the overview stepping aside in a split', async () => {
    task = mission({ status: 'running', conversation_id: 'task-1', started_at: 't' })
    const at = '2026-09-20T10:00:01Z'
    const segment = (id: string, order: number, kind: string, extra: Record<string, unknown>) => ({ id, turn_id: 'a1', order, kind, role: 'assistant', status: 'complete', timestamp: at, updated_at: at, completed_at: at, content: '', error: null, tool_call: null, source: null, ...extra })
    snapshot = { ...conversation([turn('u1', 'user', 'Begin work on this mission.'), turn('a1', 'assistant', 'Done.')]), segments: [
        segment('s1', 1, 'tool_call', { role: 'system', tool_call: { id: 'agent', kind: 'subagent', status: 'completed', title: 'Scout the index', command: null, file_paths: [], subagent_type: 'Explore', prompt: 'Look.', output: 'Found it.' } }),
        segment('s2', 2, 'reasoning', { content: '**Weighing the index**', parent_call_id: 'agent' }),
        segment('s3', 3, 'assistant_message', { content: 'Scouting *now*.', parent_call_id: 'agent' }),
        segment('s4', 4, 'assistant_message', { content: 'Done.' }),
    ] }
    render(<MissionsPanel active />)
    fireEvent.click(await screen.findByRole('button', { name: 'Deliver search' }))
    const bar = await detail().findByTestId('mission-subagent-bar')
    const main = detail().getByTestId('mission-main-thread')
    const overview = detail().getByRole('complementary', { name: 'Mission overview' })
    // The bar sits above whichever element scrolls; Main is the whole body, Reply and overview included.
    expect(detail().getByTestId('mission-body')).not.toContainElement(bar)
    expect(main).toContainElement(detail().getByTestId('mission-body'))
    expect(main).toContainElement(detail().getByRole('textbox', { name: 'Reply' }))
    expect(main).toContainElement(overview)

    fireEvent.click(detail().getByTestId('mission-subagent-tab-agent'))
    expect(main).toHaveClass('hidden')
    const view = detail().getByTestId('mission-subagent-view')
    expect(within(view).getByText('now', { selector: 'em' })).toBeVisible()
    // Its own "Show thinking" reaches the same preference while Main is out of view.
    const thinking = within(view).getByTestId('mission-subagent-thinking')
    expect(within(view).getByText('Weighing the index')).toBeVisible()
    fireEvent.click(thinking)
    expect(within(view).queryByText('Weighing the index')).toBeNull()
    expect(thinking).toHaveAccessibleName('Show thinking')
    expect(within(main).getByRole('button', { name: 'Show thinking', hidden: true })).toBeInTheDocument()
    fireEvent.click(thinking)
    fireEvent.click(detail().getByTestId('mission-subagent-split-toggle'))
    expect(main).toHaveClass('@max-3xl/threads:hidden')
    expect(main).not.toHaveClass('hidden')
    // Side by side, the overview gives its column to the conversation.
    expect(main.closest('[data-split="true"]')).not.toBeNull()
    expect(overview).toHaveClass('group-data-[split=true]/threads:hidden')
})
