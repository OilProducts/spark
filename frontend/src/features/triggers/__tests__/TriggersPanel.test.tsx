import { TriggersSessionController } from '@/app/AppSessionControllers'
import { TriggersPanel } from '@/features/triggers/TriggersPanel'
import { browserTimeZone, createEmptyTriggerForm } from '@/features/triggers/model/triggerForm'
import { refreshLocalEnvironments } from '@/lib/activeEnvironment'
import { triggerKey } from '@/lib/api/workspaceApi'
import { summarySnapshot } from '@/test/conversationWire'
import { switchEnvironment } from '@/test/environments'
import { useStore } from '@/store'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const jsonResponse = (payload: unknown) =>
  new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  })
const TEST_CHAT_ID = 'conv-chat-1'
const isConversationList = (url: string) => url.includes('/projects/conversations')
const defaultChatsFor = (projectPath = '/project') => summarySnapshot([
  { conversation_id: TEST_CHAT_ID, conversation_handle: 'calm-cedar', project_path: projectPath, title: 'Daily notes', updated_at: '2026-03-22T00:00:00Z' },
], { project_path: projectPath })
const projectPathFrom = (url: string) => new URL(url, 'http://local').searchParams.get('project_path') ?? '/project'

const resolveRequestUrl = (input: RequestInfo | URL): string => {
  if (typeof input === 'string') return input
  if (input instanceof URL) return input.toString()
  return input.url
}

const resetTriggerState = () => {
  useStore.setState({
    viewMode: 'triggers',
    activeProjectPath: null,
    projectRegistry: {},
    projectSessionsByPath: {},
    triggersSession: {
      status: 'idle',
      error: null,
      triggers: [],
      selectedTriggerId: null,
      revealedWebhookSecrets: {},
      createFormOpen: false,
      newTriggerDraft: {
        form: createEmptyTriggerForm(null),
      },
      editTriggerDraftsByTriggerId: {},
    },
  })
}

const renderTriggersPanel = () =>
  render(
    <>
      <TriggersSessionController />
      <TriggersPanel />
    </>,
  )

const openCreateTriggerForm = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(screen.getByTestId('trigger-new-button'))
  return getCreateTriggerScope()
}

const getCreateTriggerScope = () => {
  const createCard = screen.getByTestId('trigger-create-button').closest('[data-slot="card"]')
  expect(createCard).not.toBeNull()
  return within(createCard as HTMLElement)
}

const makeTrigger = (overrides: Partial<Record<string, unknown>> = {}) => ({
  id: String(overrides.id ?? 'trigger-default'),
  project_path: String(overrides.project_path ?? '/project'),
  name: String(overrides.name ?? 'Trigger'),
  enabled: overrides.enabled === false ? false : true,
  protected: overrides.protected === true,
  revision: 'revision-1',
  source_type: String(overrides.source_type ?? 'schedule'),
  created_at: '2026-03-22T00:00:00Z',
  updated_at: '2026-03-22T00:00:00Z',
  action: (overrides.action as Record<string, unknown> | undefined) ?? {
    mode: 'conversation',
    conversation_id: String(overrides.conversation_id ?? TEST_CHAT_ID),
    static_context: {},
  },
  source: overrides.source ?? { kind: 'interval', interval_seconds: 300 },
  state: {
    last_fired_at: null,
    last_result: null,
    last_error: null,
    next_run_at: '2026-03-22T00:05:00Z',
    recent_history: [],
  },
  webhook_secret: overrides.webhook_secret ?? null,
})

describe('TriggersPanel', () => {
  beforeEach(() => {
    resetTriggerState()
    vi.stubGlobal('fetch', vi.fn())
  })

  afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('keeps a restored selection while the list loads and falls back once a missing one is known', async () => {
    let respond: (triggers: unknown[]) => void = () => undefined
    vi.mocked(fetch).mockImplementation(() => new Promise((resolve) => { respond = (triggers) => resolve(jsonResponse(triggers)) }))
    act(() => useStore.getState().updateTriggersSession({ selectedTriggerId: triggerKey({ project_path: '/project', id: 'second' }) }))
    renderTriggersPanel()
    await waitFor(() => expect(fetch).toHaveBeenCalled())
    expect(useStore.getState().triggersSession.selectedTriggerId).toBe(triggerKey({ project_path: '/project', id: 'second' }))
    await act(async () => respond([makeTrigger({ id: 'first', name: 'First' }), makeTrigger({ id: 'second', name: 'Second' })]))
    expect(await screen.findByTestId('trigger-row-second')).toHaveAttribute('aria-current', 'true')

    // A restored trigger that no longer exists falls back to the first.
    act(() => useStore.getState().updateTriggersSession({ triggers: [makeTrigger({ id: 'first', name: 'First' })] }))
    await waitFor(() => expect(screen.getByTestId('trigger-row-first')).toHaveAttribute('aria-current', 'true'))
  })

  it('says where people look that the server left a trigger inactive, and why', async () => {
    const failed = makeTrigger({ id: 'failed', enabled: false, conversation_id: 'conv-missing' })
    vi.mocked(fetch).mockImplementation(async (input) => {
      const url = resolveRequestUrl(input)
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      return jsonResponse([{ ...failed, state: { ...failed.state, activation_error: 'Unknown conversation: conv-missing' } }])
    })
    renderTriggersPanel()
    const row = await screen.findByTestId('trigger-row-failed')
    expect(row).toHaveTextContent(/^TriggerNot running · /)
    expect(row).not.toHaveTextContent('Disabled')
    expect(row.querySelector('[data-slot="status-dot"]')).toHaveAttribute('data-tone', 'danger')
    const alert = await screen.findByTestId('trigger-activation-error')
    expect(alert).toHaveTextContent("Not running: Spark couldn't turn this trigger on")
    expect(alert).toHaveTextContent('Unknown conversation: conv-missing')
    // The chat it names is still shown, marked as not found.
    expect(await screen.findByRole('option', { name: 'conv-missing (not found)' })).toBeInTheDocument()
    expect(screen.getByLabelText('Chat')).toHaveValue('conv-missing')
    expect(screen.getByLabelText('Chat')).toHaveAccessibleDescription("This chat isn't available in this project. Choose another.")
  })

  it('lists definitions that cannot run beside the triggers', async () => {
    vi.mocked(fetch).mockImplementation(async (input) => {
      const url = resolveRequestUrl(input)
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      return url.includes('/trigger-issues')
        ? jsonResponse([{ project_path: '/project', trigger_id: 'broken', error: 'Invalid trigger definition' }])
        : jsonResponse([makeTrigger({ id: 'fine' })])
    })
    renderTriggersPanel()
    const issues = await screen.findByTestId('trigger-issues')
    expect(issues).toHaveTextContent("Some triggers can't be loaded")
    expect(issues).toHaveTextContent('broken in /project: Invalid trigger definition')
  })

  it('creates a conversation action from project chats including migrated role-/mission- IDs, hides retired action types and flow inputs, and clears the chat when switching project', async () => {
    useStore.setState({
      projectRegistry: {
        '/project': { directoryPath: '/project', isFavorite: false, lastAccessedAt: '2026-03-22T00:00:00Z' },
        '/other': { directoryPath: '/other', isFavorite: false, lastAccessedAt: '2026-03-21T00:00:00Z' },
      },
    })
    let saved: Record<string, unknown> | null = null
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/projects/conversations?project_path=%2Fproject')) {
        return jsonResponse(summarySnapshot([
          { conversation_id: 'conv-chat-1', conversation_handle: 'calm-cedar', project_path: '/project', title: 'Daily notes', updated_at: '2026-03-22T00:00:00Z' },
          { conversation_id: 'role-chief-of-staff', conversation_handle: 'chief-of-staff', project_path: '/project', title: 'Chief of staff', updated_at: '2026-03-22T01:00:00Z' },
          { conversation_id: 'mission-release-1', conversation_handle: 'release-watch', project_path: '/project', title: 'Release watch', updated_at: '2026-03-22T02:00:00Z' },
          { conversation_id: 'conv-run-1', scope: 'run_node', project_path: '/project', title: 'Run chat', updated_at: '2026-03-22T01:00:00Z' },
          { conversation_id: 'conv-other-1', conversation_handle: 'bright-oak', project_path: '/other', title: 'Other project chat', updated_at: '2026-03-22T01:00:00Z' },
        ], { project_path: '/project' }))
      }
      if (url.includes('/projects/conversations?project_path=%2Fother')) {
        return jsonResponse(summarySnapshot([
          { conversation_id: 'conv-other-1', conversation_handle: 'bright-oak', project_path: '/other', title: 'Other project chat', updated_at: '2026-03-22T01:00:00Z' },
        ], { project_path: '/other' }))
      }
      if (init?.method === 'POST') {
        saved = JSON.parse(String(init.body)) as Record<string, unknown>
        return jsonResponse({
          ...makeTrigger({ id: 'chat-trigger', project_path: String(saved.project_path), name: String(saved.name), source: saved.source as Record<string, unknown> }),
          action: { ...(saved.action as Record<string, unknown>), static_context: {} },
        })
      }
      return jsonResponse(saved ? [{
        ...makeTrigger({ id: 'chat-trigger', project_path: String(saved.project_path), name: String(saved.name), source: saved.source as Record<string, unknown> }),
        action: { ...(saved.action as Record<string, unknown>), static_context: {} },
      }] : [])
    })

    const user = userEvent.setup()
    renderTriggersPanel()
    const form = await openCreateTriggerForm(user)
    expect(form.queryByLabelText('Action')).not.toBeInTheDocument()
    expect(form.queryByLabelText('Flow to start')).not.toBeInTheDocument()
    expect(form.queryByLabelText('Extra data for the run (optional)')).not.toBeInTheDocument()
    expect(within(form.getByLabelText('Starts when')).getAllByRole('option').map((option) => option.textContent)).toEqual([
      'On a schedule',
      'A web address has new items',
      'Another service calls a webhook',
      'A board topic gets a reply',
    ])

    await user.type(form.getByLabelText('Name'), 'Chat reminder')
    const chatSelect = form.getByLabelText('Chat')
    await form.findByRole('option', { name: 'Daily notes (calm-cedar)' })
    expect(form.getByRole('option', { name: 'Chief of staff (chief-of-staff)' })).toHaveValue('role-chief-of-staff')
    expect(form.getByRole('option', { name: 'Release watch (release-watch)' })).toHaveValue('mission-release-1')
    expect(form.queryByRole('option', { name: /Run chat/ })).not.toBeInTheDocument()
    expect(form.queryByRole('option', { name: /Other project chat/ })).not.toBeInTheDocument()

    await user.selectOptions(chatSelect, 'mission-release-1')
    expect(chatSelect).toHaveValue('mission-release-1')

    // Switching project clears the previous project's chat target.
    await user.selectOptions(form.getByLabelText('Project'), '/other')
    expect(chatSelect).toHaveValue('')
    await form.findByRole('option', { name: 'Other project chat (bright-oak)' })
    expect(form.queryByRole('option', { name: 'Daily notes (calm-cedar)' })).not.toBeInTheDocument()

    await user.selectOptions(form.getByLabelText('Project'), '/project')
    await form.findByRole('option', { name: 'Chief of staff (chief-of-staff)' })
    await user.selectOptions(chatSelect, 'role-chief-of-staff')
    await user.selectOptions(form.getByLabelText('Repeats'), 'once')
    fireEvent.change(form.getByLabelText('Run at'), { target: { value: '2030-01-01T10:00' } })
    await user.type(form.getByLabelText('Message (optional)'), 'Check notes')
    await user.click(screen.getByTestId('trigger-create-button'))

    await waitFor(() => expect(saved).toMatchObject({
      project_path: '/project',
      name: 'Chat reminder',
      enabled: true,
      source_type: 'schedule',
      action: { mode: 'conversation', conversation_id: 'role-chief-of-staff', message: 'Check notes' },
      source: { kind: 'once' },
    }))
    expect((saved as unknown as { action: object }).action).not.toHaveProperty('flow_name')
    expect((saved as unknown as { action: object }).action).not.toHaveProperty('static_context')
    expect((saved as unknown as { action: object }).action).not.toHaveProperty('project_path')
  })

  it('identifies legacy flow, mission, role, and flow_event triggers as retired and allows explicit chat rebind or delete', async () => {
    const patches: Array<{ id: string; body: Record<string, unknown> }> = []
    let triggers = [
      {
        ...makeTrigger({ id: 'legacy-flow', name: 'Legacy flow watcher', enabled: false }),
        action: { mode: 'static', flow_name: 'nightly.dot', static_context: {} },
        state: {
          last_fired_at: null,
          last_result: null,
          last_error: null,
          activation_error: 'Flow actions are retired. Rebind to a chat or delete this trigger.',
          next_run_at: null,
          recent_history: [],
        },
      },
      {
        ...makeTrigger({ id: 'legacy-flow-event', name: 'Legacy flow event', enabled: false, source_type: 'flow_event', source: { flow_name: 'nightly.dot', statuses: ['failed'] } }),
        action: { mode: 'role', role: 'chief-of-staff', static_context: {} },
        state: {
          last_fired_at: null,
          last_result: null,
          last_error: null,
          activation_error: 'Flow event triggers are retired. Delete this trigger and create a new one.',
          next_run_at: null,
          recent_history: [],
        },
      },
    ]
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/projects/conversations?project_path=%2Fproject')) {
        return jsonResponse(summarySnapshot([
          { conversation_id: 'role-chief-of-staff', conversation_handle: 'chief-of-staff', project_path: '/project', title: 'Chief of staff', updated_at: '2026-03-22T01:00:00Z' },
        ], { project_path: '/project' }))
      }
      if (init?.method === 'PATCH') {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>
        const id = url.includes('/legacy-flow-event') ? 'legacy-flow-event' : 'legacy-flow'
        patches.push({ id, body })
        triggers = triggers.map((entry) => entry.id === id ? {
          ...entry,
          name: String(body.name ?? entry.name),
          enabled: Boolean(body.enabled),
          revision: `revision-${patches.length + 1}`,
          action: { ...(body.action as Record<string, unknown>), static_context: {} } as typeof entry.action,
          state: { ...entry.state, activation_error: null },
        } : entry)
        return jsonResponse(triggers.find((entry) => entry.id === id))
      }
      return jsonResponse(triggers)
    })

    const user = userEvent.setup()
    renderTriggersPanel()

    expect(await screen.findByTestId('trigger-activation-error')).toHaveTextContent('Flow actions are retired.')
    const actionSelect = screen.getByLabelText('Action')
    expect(actionSelect).toHaveValue('static')
    expect(within(actionSelect).getByRole('option', { name: 'Flow (retired — rebind to a chat)' })).toBeDisabled()
    expect(within(actionSelect).getAllByRole('option').map((option) => option.textContent)).toEqual([
      'Flow (retired — rebind to a chat)',
      'Deliver to a chat',
    ])
    expect(screen.getByTestId('trigger-legacy-action')).toHaveTextContent('Flow "nightly.dot" is retired.')
    expect(screen.queryByLabelText('Chat')).not.toBeInTheDocument()

    // Editing another field without rebinding is refused at Action instead of silently saving a chat target.
    await user.type(screen.getByLabelText('Name'), ' (updated)')
    await user.click(screen.getByTestId('trigger-save-button'))
    expect(patches).toHaveLength(0)
    expect(actionSelect).toHaveAttribute('aria-invalid', 'true')
    expect(actionSelect).toHaveAccessibleDescription(/This action type is retired\./)

    // Explicitly rebind legacy flow trigger to a chat: disabled rebind still requires choosing a chat first.
    await user.selectOptions(actionSelect, 'conversation')
    await screen.findByRole('option', { name: 'Chief of staff (chief-of-staff)' })
    await user.click(screen.getByTestId('trigger-save-button'))
    expect(patches).toHaveLength(0)
    expect(screen.getByLabelText('Chat')).toHaveAttribute('aria-invalid', 'true')
    await user.selectOptions(screen.getByLabelText('Chat'), 'role-chief-of-staff')
    await user.click(screen.getByRole('switch', { name: 'Enabled' }))
    await user.click(screen.getByTestId('trigger-save-button'))
    await waitFor(() => expect(patches).toHaveLength(1))
    expect(patches[0]).toEqual({
      id: 'legacy-flow',
      body: expect.objectContaining({
        expected_revision: 'revision-1',
        enabled: true,
        action: { mode: 'conversation', conversation_id: 'role-chief-of-staff', message: '' },
      }),
    })

    // Legacy flow_event trigger cannot be rebound in place and directs the user to delete and recreate.
    await user.click(screen.getByTestId('trigger-row-legacy-flow-event'))
    expect(await screen.findByTestId('trigger-activation-error')).toHaveTextContent('Flow event triggers are retired.')
    expect(screen.getByTestId('trigger-legacy-source')).toHaveTextContent('Flow event triggers are retired and cannot be edited or activated.')
    expect(screen.getByLabelText('Action')).toBeDisabled()
    expect(screen.getByTestId('trigger-delete-button')).toBeEnabled()
  })

  it('handles unbound imported conversation triggers and unavailable chat targets with activation_error', async () => {
    const patches: Array<Record<string, unknown>> = []
    let triggers = [
      {
        ...makeTrigger({ id: 'imported', name: 'Imported reminder', enabled: false }),
        action: { mode: 'conversation', static_context: {} },
        state: {
          last_fired_at: null,
          last_result: null,
          last_error: null,
          activation_error: 'Conversation target is not bound on this machine.',
          next_run_at: null,
          recent_history: [],
        },
      },
      {
        ...makeTrigger({ id: 'deleted-target', name: 'Stale chat reminder', enabled: false }),
        action: { mode: 'conversation', conversation_id: 'conv-gone', message: 'Old note', static_context: {} },
        state: {
          last_fired_at: null,
          last_result: null,
          last_error: null,
          activation_error: 'Target conversation conv-gone was deleted.',
          next_run_at: null,
          recent_history: [],
        },
      },
    ]
    vi.mocked(fetch).mockImplementation(async (input, init) => {
      const url = resolveRequestUrl(input)
      if (url.includes('/projects/conversations?project_path=%2Fproject')) {
        return jsonResponse(summarySnapshot([
          { conversation_id: 'conv-chat-1', conversation_handle: 'calm-cedar', project_path: '/project', title: 'Daily notes', updated_at: '2026-03-22T00:00:00Z' },
        ], { project_path: '/project' }))
      }
      if (init?.method === 'PATCH') {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>
        patches.push(body)
        const id = url.includes('/deleted-target') ? 'deleted-target' : 'imported'
        const action = (body.action as Record<string, unknown> | undefined) ?? {}
        const conversationId = typeof action.conversation_id === 'string' && action.conversation_id ? action.conversation_id : undefined
        const message = typeof action.message === 'string' && action.message ? action.message : undefined
        triggers = triggers.map((entry) => entry.id === id ? {
          ...entry,
          name: String(body.name ?? entry.name),
          enabled: Boolean(body.enabled),
          revision: `revision-${patches.length + 1}`,
          action: { mode: 'conversation', ...(conversationId ? { conversation_id: conversationId } : {}), ...(message ? { message } : {}), static_context: {} },
          state: { ...entry.state, activation_error: body.enabled ? null : entry.state.activation_error },
        } : entry)
        return jsonResponse(triggers.find((entry) => entry.id === id))
      }
      return jsonResponse(triggers)
    })

    const user = userEvent.setup()
    renderTriggersPanel()

    const importedRow = await screen.findByTestId('trigger-row-imported')
    expect(importedRow).toHaveTextContent(/^Imported reminderNot running · /)
    expect(await screen.findByTestId('trigger-activation-error')).toHaveTextContent('Conversation target is not bound on this machine.')
    const chatSelect = screen.getByLabelText('Chat')
    await screen.findByRole('option', { name: 'Daily notes (calm-cedar)' })
    expect(chatSelect).toHaveValue('')
    expect(chatSelect).toHaveAccessibleDescription('Unbound on this machine. Choose a chat in this project to activate.')

    // Unbound imported definition can still be saved while inactive.
    await user.type(screen.getByLabelText('Name'), ' (draft)')
    await user.click(screen.getByTestId('trigger-save-button'))
    await waitFor(() => expect(patches).toHaveLength(1))
    expect(patches[0]).toMatchObject({
      name: 'Imported reminder (draft)',
      enabled: false,
      action: { mode: 'conversation', conversation_id: '', message: '' },
    })

    // Enabling without choosing a chat is refused at the Chat field.
    await user.click(screen.getByRole('switch', { name: 'Enabled' }))
    await user.click(screen.getByTestId('trigger-save-button'))
    expect(patches).toHaveLength(1)
    expect(chatSelect).toHaveAttribute('aria-invalid', 'true')
    expect(chatSelect).toHaveAccessibleDescription(/Choose a chat to send to\./)

    // Choosing a valid project chat clears the error and saves enabled.
    await user.selectOptions(chatSelect, 'conv-chat-1')
    await user.click(screen.getByTestId('trigger-save-button'))
    await waitFor(() => expect(patches).toHaveLength(2))
    expect(patches[1]).toMatchObject({
      enabled: true,
      action: { mode: 'conversation', conversation_id: 'conv-chat-1', message: '' },
    })

    // Deleted/unavailable target stays visible as not found alongside activation_error, and clearing message sends "".
    await user.click(screen.getByTestId('trigger-row-deleted-target'))
    expect(await screen.findByTestId('trigger-activation-error')).toHaveTextContent('Target conversation conv-gone was deleted.')
    expect(await screen.findByRole('option', { name: 'conv-gone (not found)' })).toBeInTheDocument()
    expect(screen.getByLabelText('Chat')).toHaveValue('conv-gone')
    expect(screen.getByLabelText('Chat')).toHaveAccessibleDescription("This chat isn't available in this project. Choose another.")
    expect(screen.getByLabelText('Message (optional)')).toHaveValue('Old note')

    await user.selectOptions(screen.getByLabelText('Chat'), 'conv-chat-1')
    await user.clear(screen.getByLabelText('Message (optional)'))
    await user.click(screen.getByRole('switch', { name: 'Enabled' }))
    await user.click(screen.getByTestId('trigger-save-button'))
    await waitFor(() => expect(patches).toHaveLength(3))
    expect(patches[2]).toMatchObject({
      enabled: true,
      action: { mode: 'conversation', conversation_id: 'conv-chat-1', message: '' },
    })
  })

  it('creates a schedule trigger and refreshes the list', async () => {
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      if (url.endsWith('/workspace/api/triggers') && method === 'GET') {
        const payload = fetchMock.mock.calls.filter(
          ([request, requestInit]) => resolveRequestUrl(request as RequestInfo | URL).endsWith('/workspace/api/triggers') && (requestInit?.method ?? 'GET') === 'POST',
        ).length > 0
          ? [makeTrigger({ id: 'trigger-created', name: 'Created schedule' })]
          : []
        return jsonResponse(payload)
      }
      if (url.endsWith('/workspace/api/triggers') && method === 'POST') {
        return jsonResponse(makeTrigger({ id: 'trigger-created', name: 'Created schedule' }))
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    useStore.setState({ projectRegistry: { '/project': { directoryPath: '/project', isFavorite: false, lastAccessedAt: '2026-03-22T00:00:00Z' } } })
    const user = userEvent.setup()
    renderTriggersPanel()

    const createScope = await openCreateTriggerForm(user)
    expect(createScope.getByLabelText('Every')).toHaveAccessibleDescription(/^First run in 5 minutes \((Today|Tomorrow) at .+\), then every 5 minutes\.$/)
    expect(within(createScope.getByLabelText('Starts when')).queryByRole('option', { name: 'Workspace Event' })).not.toBeInTheDocument()
    await user.type(createScope.getByLabelText('Name'), 'Created schedule')
    await user.selectOptions(createScope.getByLabelText('Chat'), await createScope.findByRole('option', { name: 'Daily notes (calm-cedar)' }))
    await user.click(screen.getByTestId('trigger-create-button'))

    await waitFor(() => {
      expect(screen.getByTestId('trigger-row-trigger-created')).toHaveTextContent('Created schedule')
    })
    expect(screen.queryByTestId('trigger-create-button')).not.toBeInTheDocument()
    expect(screen.getByDisplayValue('Created schedule')).toBeVisible()
  })

  it('words the status card in plain time and result words, keeping historical run_id history entries inert', async () => {
    const fired = new Date().toISOString()
    const trigger = makeTrigger({ id: 'ran' })
    vi.mocked(fetch).mockImplementation(async (input) => isConversationList(resolveRequestUrl(input))
      ? jsonResponse(defaultChatsFor())
      : jsonResponse([{ ...trigger, state: { ...trigger.state, last_fired_at: fired, last_result: 'success', recent_history: [
        { timestamp: fired, status: 'failed', message: 'Boom' },
        { timestamp: fired, status: 'success', message: 'Historical run delivery', run_id: 'run-legacy' },
      ] } }]))
    renderTriggersPanel()
    expect(await screen.findByText(/^Last triggered: Today at \d{1,2}:\d{2}\s[AP]M$/)).toBeVisible()
    expect(screen.getByText('Last result: Succeeded')).toBeVisible()
    expect(screen.getByText('Failed')).toBeVisible()
    expect(screen.getByText('Historical run delivery')).toBeVisible()
    expect(screen.queryByRole('link')).not.toBeInTheDocument()
    // Editing: the status card shows the next run, so the interval has no first-run hint.
    expect(screen.getByLabelText('Every')).not.toHaveAccessibleDescription()
  })

  it('shows shared webhook ingress details and regenerates webhook secrets', async () => {
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      if (url.endsWith('/workspace/api/triggers') && method === 'GET') {
        return jsonResponse([
          makeTrigger({
            id: 'trigger-webhook',
            name: 'Webhook trigger',
            source_type: 'webhook',
            source: { webhook_key: 'webhook-key-1' },
          }),
        ])
      }
      if (url.endsWith('/workspace/api/triggers/trigger-webhook?project_path=%2Fproject') && method === 'PATCH') {
        return jsonResponse(makeTrigger({
          id: 'trigger-webhook',
          name: 'Webhook trigger',
          source_type: 'webhook',
          source: { webhook_key: 'webhook-key-1' },
          webhook_secret: 'new-webhook-secret',
        }))
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    const user = userEvent.setup()
    renderTriggersPanel()

    await user.click(await screen.findByTestId('trigger-row-trigger-webhook'))
    expect(screen.getAllByTestId('trigger-webhook-destination')[1]).toHaveTextContent(/, with these headers:$/)
    expect(screen.getAllByText(/webhook-key-1/).length).toBeGreaterThan(0)

    await user.click(screen.getByTestId('trigger-regenerate-secret-button'))

    await waitFor(() => {
      expect(screen.getByText(/new-webhook-secret/)).toBeVisible()
    })
  })

  it.each([
    ['this machine', null],
    ['a linked environment', 'env-win'],
  ])('names where a webhook on %s is called alike as it is created, edited and shown, never this Spark\'s proxy to a remote', async (_where, environmentId) => {
    const proxy = '/workspace/api/environments/links/env-win/proxy'
    const direct = 'https://win-box:8000/workspace/api/webhooks'
    let links = [{ environment_id: 'env-win', origin: 'https://win-box:8000', label: 'Windows Workstation', created_at: '' }]
    vi.mocked(fetch).mockImplementation(async (input: RequestInfo | URL) => {
      const url = resolveRequestUrl(input)
      if (url === '/workspace/api/environments/links') return jsonResponse({ links })
      if (url.endsWith('/workspace/api/triggers')) {
        return jsonResponse([makeTrigger({ id: 'trigger-webhook', name: 'Webhook trigger', source_type: 'webhook', source: { webhook_key: 'webhook-key-1' } })])
      }
      if (isConversationList(url.replace(proxy, ''))) return jsonResponse(defaultChatsFor())
      throw new Error(`Unhandled request: ${url}`)
    })
    await refreshLocalEnvironments()
    if (environmentId) await switchEnvironment(environmentId)
    const user = userEvent.setup()
    renderTriggersPanel()
    const expectDestinations = (count: number) => {
      const destinations = screen.getAllByTestId('trigger-webhook-destination')
      expect(destinations).toHaveLength(count)
      for (const destination of destinations) {
        if (environmentId === null) {
          expect(destination).toHaveTextContent('Another service starts this trigger by sending a POST request with a JSON body to /workspace/api/webhooks')
          expect(destination).not.toHaveTextContent('runs on')
        } else {
          expect(destination).toHaveTextContent(`This trigger runs on Windows Workstation. Another service starts it by sending a POST request with a JSON body directly to ${direct}, not through this Spark`)
        }
      }
      // A remote's page names its webhooks only by their direct URL.
      const page = document.body.textContent ?? ''
      if (environmentId) {
        expect(page.replaceAll(direct, '')).not.toContain('/workspace/api/webhooks')
        expect(page).not.toContain(proxy)
        expect(page).not.toContain(window.location.origin)
      }
    }

    // The saved trigger's edit form and its details.
    await user.click(await screen.findByTestId('trigger-row-trigger-webhook'))
    expect(screen.getAllByTestId('trigger-webhook-destination')[1]).toHaveTextContent(/, with these headers:$/)
    expectDestinations(2)

    // The create form.
    const form = await openCreateTriggerForm(user)
    await user.selectOptions(form.getByLabelText('Starts when'), 'webhook')
    expect(form.getByTestId('trigger-webhook-destination')).toHaveTextContent(/, with a key and secret that Spark creates for it\.$/)
    expectDestinations(1)
    if (!environmentId) return

    // Another tab removed the link: where to call it is no longer known, and nothing names a destination.
    await user.click(screen.getByTestId('trigger-row-trigger-webhook'))
    links = []
    await act(() => refreshLocalEnvironments())
    const destinations = screen.getAllByTestId('trigger-webhook-destination')
    expect(destinations).toHaveLength(2)
    for (const destination of destinations) {
      expect(destination).toHaveTextContent('This trigger runs on env-win, which this Spark is no longer linked to, so its webhook address is unavailable.')
    }
    expect(document.body.textContent).not.toContain('/workspace/api/webhooks')
    expect(document.body.textContent).not.toContain('https://win-box:8000')
  })

  it('shows errors at the field in plain words, and saves an interval in a unit as seconds', async () => {
    const posts: Array<Record<string, unknown>> = []
    vi.mocked(global.fetch).mockImplementation(async (input, init) => {
      const url = resolveRequestUrl(input as RequestInfo | URL)
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      if (init?.method === 'POST') {
        posts.push(JSON.parse(String(init.body)))
        return jsonResponse(makeTrigger({ id: 'created' }))
      }
      return jsonResponse(posts.length ? [makeTrigger({ id: 'created' })] : [])
    })
    useStore.setState({ projectRegistry: { '/project': { directoryPath: '/project', isFavorite: false, lastAccessedAt: '2026-03-22T00:00:00Z' } } })
    const user = userEvent.setup()
    renderTriggersPanel()
    const form = await openCreateTriggerForm(user)
    await user.type(form.getByLabelText('Name'), 'Hourly')
    await user.selectOptions(form.getByLabelText('Starts when'), 'poll')
    const headers = form.getByLabelText('Request headers (optional)')
    await user.type(headers, '{{Authorization: token}')
    await user.click(screen.getByTestId('trigger-create-button'))

    // Refused before sending, with each problem beside its field and no parser message.
    expect(posts).toHaveLength(0)
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    const chat = form.getByLabelText('Chat')
    expect(chat).toHaveAttribute('aria-invalid', 'true')
    expect(chat).toHaveFocus()
    expect(chat).toHaveAccessibleDescription(/Choose a chat to send to\./)
    expect(headers).toHaveAttribute('aria-invalid', 'true')
    expect(headers).toHaveAccessibleDescription(/This isn't a valid JSON object\./)
    expect(headers).not.toHaveAccessibleDescription(/Unexpected token|position/)

    // Errors follow the edits once shown.
    await user.selectOptions(chat, await form.findByRole('option', { name: 'Daily notes (calm-cedar)' }))
    expect(chat).not.toHaveAttribute('aria-invalid')
    await user.clear(headers)
    await user.type(headers, '{{"Authorization": "Bearer ok"}')
    expect(headers).not.toHaveAttribute('aria-invalid')
    await user.selectOptions(form.getByLabelText('Starts when'), 'schedule')
    await user.clear(form.getByLabelText('Every'))
    await user.type(form.getByLabelText('Every'), '2')
    await user.selectOptions(form.getByLabelText('Every unit'), 'hours')
    await user.click(screen.getByTestId('trigger-create-button'))
    await waitFor(() => expect(posts).toHaveLength(1))
    expect(posts[0]).toMatchObject({
      action: { mode: 'conversation', conversation_id: TEST_CHAT_ID, message: '' },
      source: { kind: 'interval', interval_seconds: 7200 },
    })
  })

  it('says the triggers couldn’t load instead of offering a first one, and loads them on Try again', async () => {
    let available = false
    vi.mocked(global.fetch).mockImplementation(async (input) => {
      const url = resolveRequestUrl(input as RequestInfo | URL)
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      if (url.startsWith('/workspace/api/triggers')) {
        return available ? jsonResponse([makeTrigger({ id: 'nightly', name: 'Nightly' })]) : new Response('Bad Gateway', { status: 502 })
      }
      return jsonResponse([])
    })
    const user = userEvent.setup()
    renderTriggersPanel()
    const failed = await screen.findByTestId('triggers-load-failed')
    expect(failed).toHaveTextContent('Triggers couldn’t load')
    expect(screen.queryByText('No triggers yet')).toBeNull()
    available = true
    await user.click(within(failed).getByRole('button', { name: 'Try again' }))
    expect(await screen.findByTestId('trigger-row-nightly')).toBeVisible()
    expect(screen.queryByTestId('triggers-load-failed')).toBeNull()
  })

  it('marks a trigger whose last firing failed in the list, with the reason on hover', async () => {
    const failing = makeTrigger({ id: 'nightly', name: 'Nightly' })
    failing.state = { ...failing.state, last_result: 'failed', last_error: 'Target chat unavailable.' }
    vi.mocked(global.fetch).mockImplementation(async (input) => (
      isConversationList(resolveRequestUrl(input as RequestInfo | URL)) ? jsonResponse(defaultChatsFor()) : jsonResponse([failing, makeTrigger({ id: 'fine', name: 'Fine' })])
    ))
    renderTriggersPanel()
    const problem = await within(await screen.findByTestId('trigger-row-nightly')).findByTestId('trigger-row-problem')
    expect(problem).toHaveTextContent('Last firing failed')
    expect(problem).toHaveAttribute('title', 'Target chat unavailable.')
    expect(within(screen.getByTestId('trigger-row-fine')).queryByTestId('trigger-row-problem')).not.toBeInTheDocument()
  })

  it('saves weekly days from toggles and a time in the browser\'s zone, and refuses a week with no day', async () => {
    const posts: Array<Record<string, unknown>> = []
    vi.mocked(global.fetch).mockImplementation(async (input, init) => {
      const url = resolveRequestUrl(input as RequestInfo | URL)
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      if (init?.method === 'POST') {
        posts.push(JSON.parse(String(init.body)))
        return jsonResponse(makeTrigger({ id: 'created' }))
      }
      return jsonResponse(posts.length ? [makeTrigger({ id: 'created' })] : [])
    })
    useStore.setState({ projectRegistry: { '/project': { directoryPath: '/project', isFavorite: false, lastAccessedAt: '2026-03-22T00:00:00Z' } } })
    const user = userEvent.setup()
    renderTriggersPanel()
    const form = await openCreateTriggerForm(user)
    await user.type(form.getByLabelText('Name'), 'Standup')
    await user.selectOptions(form.getByLabelText('Chat'), await form.findByRole('option', { name: 'Daily notes (calm-cedar)' }))
    await user.selectOptions(form.getByLabelText('Repeats'), 'weekly')
    const days = form.getByRole('group', { name: 'Days' })
    expect(within(days).getAllByRole('button').map((day) => day.textContent)).toEqual(['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'])
    expect(within(days).getByRole('button', { name: 'Monday' })).toHaveAttribute('aria-pressed', 'true')
    expect(within(days).getByRole('button', { name: 'Wednesday' })).toHaveAttribute('aria-pressed', 'false')
    expect(form.getByLabelText('Time')).toHaveAccessibleDescription(`In your time zone, ${browserTimeZone()}.`)
    // Days take several presses, unlike the one-choice controls beside them.
    expect(days).toHaveAccessibleDescription('Pick one or more.')

    // Every day off: refused, and focus moves to the days.
    await user.click(within(days).getByRole('button', { name: 'Monday' }))
    await user.click(within(days).getByRole('button', { name: 'Friday' }))
    await user.click(screen.getByTestId('trigger-create-button'))
    expect(posts).toHaveLength(0)
    expect(days).toHaveFocus()
    expect(days).toHaveAccessibleDescription('Pick one or more. Pick at least one day.')

    await user.click(within(days).getByRole('button', { name: 'Friday' }))
    await user.click(within(days).getByRole('button', { name: 'Wednesday' }))
    fireEvent.change(form.getByLabelText('Time'), { target: { value: '07:30' } })
    expect(days).not.toHaveAttribute('aria-invalid')
    await user.click(screen.getByTestId('trigger-create-button'))
    await waitFor(() => expect(posts).toHaveLength(1))
    expect(posts[0].source).toEqual({ kind: 'weekly', weekdays: ['wed', 'fri'], hour: 7, minute: 30, timezone: browserTimeZone() })
  })

  it('creates and edits a board reply trigger with positive topic ID validation and activation recovery', async () => {
    const requests: Array<{ method: string; body: Record<string, unknown> }> = []
    let triggers: Array<ReturnType<typeof makeTrigger>> = []
    vi.mocked(global.fetch).mockImplementation(async (input, init) => {
      const url = resolveRequestUrl(input as RequestInfo | URL)
      const method = init?.method ?? 'GET'
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      if (method === 'POST') {
        const body = JSON.parse(String(init?.body)) as Record<string, unknown>
        requests.push({ method, body })
        const created = makeTrigger({
          id: 'board-follow',
          name: String(body.name),
          enabled: false,
          source_type: String(body.source_type),
          source: body.source as Record<string, unknown>,
          action: { ...(body.action as Record<string, unknown>), static_context: {} },
        })
        created.state = { ...created.state, activation_error: 'Board topic 42 does not exist in this project.', next_run_at: null }
        triggers = [created]
        return jsonResponse(created)
      }
      if (method === 'PATCH') {
        const body = JSON.parse(String(init?.body)) as Record<string, unknown>
        requests.push({ method, body })
        const updated = {
          ...triggers[0],
          name: String(body.name ?? triggers[0].name),
          enabled: Boolean(body.enabled),
          revision: 'revision-2',
          source: (body.source as Record<string, unknown>) ?? triggers[0].source,
          action: { ...(body.action as Record<string, unknown>), static_context: {} },
          state: { ...triggers[0].state, activation_error: null },
        }
        triggers = [updated]
        return jsonResponse(updated)
      }
      return jsonResponse(triggers)
    })

    useStore.setState({ projectRegistry: { '/project': { directoryPath: '/project', isFavorite: false, lastAccessedAt: '2026-03-22T00:00:00Z' } } })
    const user = userEvent.setup()
    renderTriggersPanel()

    const createScope = await openCreateTriggerForm(user)
    await user.type(createScope.getByLabelText('Name'), 'Follow design thread')
    await user.selectOptions(createScope.getByLabelText('Chat'), await createScope.findByRole('option', { name: 'Daily notes (calm-cedar)' }))
    await user.selectOptions(createScope.getByLabelText('Starts when'), 'board_reply')

    const topicInput = createScope.getByLabelText('Topic ID')
    expect(topicInput).toHaveValue(null)
    await user.type(topicInput, '0')
    await user.click(screen.getByTestId('trigger-create-button'))
    expect(requests).toHaveLength(0)
    expect(topicInput).toHaveAttribute('aria-invalid', 'true')
    expect(topicInput).toHaveFocus()
    expect(topicInput).toHaveAccessibleDescription(/Enter a positive topic ID\./)

    await user.clear(topicInput)
    await user.type(topicInput, '42')
    expect(topicInput).not.toHaveAttribute('aria-invalid')
    await user.click(screen.getByTestId('trigger-create-button'))

    await waitFor(() => expect(requests).toHaveLength(1))
    expect(requests[0]).toEqual({
      method: 'POST',
      body: {
        project_path: '/project',
        name: 'Follow design thread',
        enabled: true,
        source_type: 'board_reply',
        action: { mode: 'conversation', conversation_id: TEST_CHAT_ID, message: '' },
        source: { topic_id: 42 },
      },
    })

    // Row summary shows the topic ID and activation_error from server is surfaced for recovery.
    expect(await screen.findByTestId('trigger-row-board-follow')).toHaveTextContent('Board topic #42')
    expect(await screen.findByTestId('trigger-activation-error')).toHaveTextContent('Board topic 42 does not exist in this project.')
    expect(screen.getByLabelText('Starts when')).toBeDisabled()
    expect(screen.getByLabelText('Topic ID')).toHaveValue(42)

    // Updating topic_id and re-enabling sends PATCH with numeric topic_id and enabled: true.
    await user.clear(screen.getByLabelText('Topic ID'))
    await user.type(screen.getByLabelText('Topic ID'), '99')
    await user.click(screen.getByRole('switch', { name: 'Enabled' }))
    await user.click(screen.getByTestId('trigger-save-button'))

    await waitFor(() => expect(requests).toHaveLength(2))
    expect(requests[1]).toEqual({
      method: 'PATCH',
      body: {
        expected_revision: 'revision-1',
        name: 'Follow design thread',
        enabled: true,
        action: { mode: 'conversation', conversation_id: TEST_CHAT_ID, message: '' },
        source: { topic_id: 99 },
      },
    })
    expect(await screen.findByTestId('trigger-row-board-follow')).toHaveTextContent('Board topic #99')
  })

  it('says which zone a saved weekly trigger runs in when it is not the browser\'s, and lists its days and time', async () => {
    const zone = browserTimeZone() === 'Asia/Tokyo' ? 'Europe/Paris' : 'Asia/Tokyo'
    vi.mocked(fetch).mockImplementation(async (input) => isConversationList(resolveRequestUrl(input))
      ? jsonResponse(defaultChatsFor())
      : jsonResponse([makeTrigger({ id: 'weekly', source: { kind: 'weekly', weekdays: ['mon', 'thu'], hour: 9, minute: 0, timezone: zone } })]))
    renderTriggersPanel()
    expect((await screen.findByTestId('trigger-row-weekly')).textContent?.replace(/\s/g, ' ')).toContain(`Mon, Thu at 9:00 AM (${zone})`)
    const time = await screen.findByLabelText('Time')
    expect(time).toHaveValue('09:00')
    expect(time).toHaveAccessibleDescription(`In ${zone}, not your time zone.`)
  })

  it('opens on the list on a phone; a picked trigger shows its form until All triggers returns to its row', async () => {
    window.innerWidth = 390
    try {
      vi.mocked(fetch).mockImplementation(async (input) => isConversationList(resolveRequestUrl(input))
        ? jsonResponse(defaultChatsFor())
        : jsonResponse([makeTrigger({ id: 'first', name: 'First' }), makeTrigger({ id: 'second', name: 'Second' })]))
      const user = userEvent.setup()
      renderTriggersPanel()
      const second = await screen.findByTestId('trigger-row-second')
      await waitFor(() => expect(useStore.getState().triggersSession.status).toBe('ready'))
      expect(useStore.getState().triggersSession.selectedTriggerId).toBeNull()
      expect(screen.queryByTestId('trigger-save-button')).not.toBeInTheDocument()
      // The list alone shows: no empty detail pane under it.
      expect(screen.queryByTestId('view-main')).not.toBeInTheDocument()
      // No protected triggers, so no System section.
      expect(screen.queryByRole('heading', { name: 'System' })).not.toBeInTheDocument()

      await user.click(second)
      expect(await screen.findByDisplayValue('Second')).toBeVisible()
      await user.click(screen.getByRole('button', { name: 'All triggers' }))
      expect(useStore.getState().triggersSession.selectedTriggerId).toBeNull()
      expect(screen.queryByTestId('view-main')).not.toBeInTheDocument()
      expect(second).toHaveFocus()
    } finally {
      window.innerWidth = 1024
    }
  })

  it('creates triggers in a registered project, defaulting to the active project', async () => {
    const postPayloads: Array<Record<string, unknown>> = []
    const createdTriggers: Array<ReturnType<typeof makeTrigger>> = []
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      if (url.endsWith('/workspace/api/triggers') && method === 'GET') {
        return jsonResponse(createdTriggers)
      }
      if (url.endsWith('/workspace/api/triggers') && method === 'POST') {
        const payload = JSON.parse(String(init?.body)) as Record<string, unknown>
        postPayloads.push(payload)
        const createdTrigger = makeTrigger({
          id: `trigger-created-${postPayloads.length}`,
          name: payload.name,
          revision: 'revision-1',
          source_type: payload.source_type,
          conversation_id: (payload.action as Record<string, unknown>).conversation_id,
          project_path: payload.project_path,
          source: payload.source as Record<string, unknown>,
        })
        createdTriggers.splice(0, createdTriggers.length, createdTrigger)
        return jsonResponse(createdTrigger)
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    useStore.setState({
      activeProjectPath: '/tmp/active-project',
      projectRegistry: {
        '/tmp/last-used-project': { directoryPath: '/tmp/last-used-project', isFavorite: false, lastAccessedAt: '2026-03-22T00:00:00Z' },
        '/tmp/active-project': { directoryPath: '/tmp/active-project', isFavorite: false, lastAccessedAt: '2026-03-01T00:00:00Z' },
        '/tmp/other-project': { directoryPath: '/tmp/other-project', isFavorite: false, lastAccessedAt: '2026-02-01T00:00:00Z' },
      },
    })

    const user = userEvent.setup()
    renderTriggersPanel()

    let createScope = await openCreateTriggerForm(user)
    // No execution target or free-form path: only a registered project.
    expect(createScope.queryByLabelText('Execution target')).not.toBeInTheDocument()
    expect(createScope.queryByLabelText('Project path')).not.toBeInTheDocument()
    expect(createScope.getByLabelText('Project')).toHaveValue('/tmp/active-project')
    await user.type(createScope.getByLabelText('Name'), 'Active project trigger')
    await user.selectOptions(createScope.getByLabelText('Chat'), await createScope.findByRole('option', { name: 'Daily notes (calm-cedar)' }))
    await user.click(screen.getByTestId('trigger-create-button'))
    await waitFor(() => expect(postPayloads).toHaveLength(1))
    expect(postPayloads[0]).toMatchObject({ project_path: '/tmp/active-project' })
    expect(postPayloads[0]?.action).not.toHaveProperty('project_path')

    await waitFor(() => expect(screen.queryByTestId('trigger-create-button')).not.toBeInTheDocument())
    createScope = await openCreateTriggerForm(user)
    await user.selectOptions(createScope.getByLabelText('Project'), '/tmp/other-project')
    await user.type(createScope.getByLabelText('Name'), 'Other project trigger')
    await user.selectOptions(createScope.getByLabelText('Chat'), await createScope.findByRole('option', { name: 'Daily notes (calm-cedar)' }))
    await user.click(screen.getByTestId('trigger-create-button'))
    await waitFor(() => expect(postPayloads).toHaveLength(2))
    expect(postPayloads[1]).toMatchObject({ project_path: '/tmp/other-project' })
  })

  it('cannot create a trigger without a registered project', async () => {
    vi.mocked(global.fetch).mockImplementation(async (input) => isConversationList(resolveRequestUrl(input)) ? jsonResponse(defaultChatsFor()) : jsonResponse([]))
    const user = userEvent.setup()
    renderTriggersPanel()
    await openCreateTriggerForm(user)
    expect(screen.getByTestId('trigger-create-button')).toBeDisabled()
  })

  it('shows each trigger project and keeps it fixed when editing', async () => {
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      if (url.endsWith('/workspace/api/triggers') && method === 'GET') {
        return jsonResponse([
          makeTrigger({
            id: 'trigger-registered-project',
            name: 'Registered project trigger',
            project_path: '/tmp/registered-project',
          }),
          makeTrigger({
            id: 'trigger-other-project',
            name: 'Other project trigger',
            project_path: '/tmp/other-project',
            enabled: false,
          }),
        ])
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    act(() => {
      useStore.getState().registerProject('/tmp/registered-project')
    })

    const user = userEvent.setup()
    renderTriggersPanel()

    const registeredRow = await screen.findByTestId('trigger-row-trigger-registered-project')
    expect(screen.getByTestId('trigger-row-trigger-registered-project').querySelector('[data-testid="trigger-row-project"]')).toHaveTextContent(/^registered-project$/)
    expect(registeredRow).not.toHaveTextContent('Disabled')
    expect(registeredRow).not.toHaveAttribute('data-unregistered-target')
    const otherRow = screen.getByTestId('trigger-row-trigger-other-project')
    // Only the disabled row carries the word; its dot is hollow.
    expect(otherRow).toHaveTextContent('Disabled · Unregistered project · other-project · Every 5 minutes')
    expect(otherRow.querySelector('[data-slot="status-dot"]')).toHaveClass('border')
    expect(otherRow).toHaveAttribute('data-unregistered-target', 'true')

    await user.click(registeredRow)
    const selectedTriggerScope = within(screen.getByTestId('trigger-save-button').closest('[data-slot="card"]') as HTMLElement)
    await waitFor(() => {
      expect(selectedTriggerScope.getByLabelText('Project')).toHaveValue('/tmp/registered-project')
    })
    expect(selectedTriggerScope.getByLabelText('Project')).toBeDisabled()
  })

  it('keeps protected trigger target and source settings locked while saving only allowed edits', async () => {
    const patchPayloads: Array<Record<string, unknown>> = []
    let protectedTrigger = makeTrigger({
      id: 'trigger-protected',
      name: 'Protected reminder',
      protected: true,
      revision: 'revision-1',
      source_type: 'schedule',
      conversation_id: TEST_CHAT_ID,
      project_path: '/tmp/protected-project',
      source: { kind: 'interval', interval_seconds: 300 },
    })
    const fetchMock = vi.mocked(global.fetch)
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = resolveRequestUrl(input)
      const method = init?.method ?? 'GET'
      if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
      if (url.endsWith('/workspace/api/triggers') && method === 'GET') {
        return jsonResponse([protectedTrigger])
      }
      if (url.endsWith('/workspace/api/triggers/trigger-protected?project_path=%2Ftmp%2Fprotected-project') && method === 'PATCH') {
        const payload = JSON.parse(String(init?.body)) as Record<string, unknown>
        patchPayloads.push(payload)
        protectedTrigger = {
          ...protectedTrigger,
          name: String(payload.name ?? protectedTrigger.name),
          enabled: payload.enabled === false ? false : protectedTrigger.enabled,
          updated_at: '2026-03-22T00:01:00Z',
        }
        return jsonResponse(protectedTrigger)
      }
      throw new Error(`Unhandled request: ${method} ${url}`)
    })

    const user = userEvent.setup()
    renderTriggersPanel()

    await user.click(await screen.findByTestId('trigger-row-trigger-protected'))
    expect(screen.getByRole('heading', { name: 'System' })).toBeVisible()
    const selectedTriggerCard = screen.getByTestId('trigger-save-button').closest('[data-slot="card"]')
    expect(selectedTriggerCard).not.toBeNull()
    const selectedTriggerScope = within(selectedTriggerCard as HTMLElement)

    expect(selectedTriggerScope.getByLabelText('Starts when')).toBeDisabled()
    expect(selectedTriggerScope.getByLabelText('Chat')).toBeDisabled()
    expect(selectedTriggerScope.getByLabelText('Message (optional)')).toBeDisabled()
    expect(selectedTriggerScope.getByLabelText('Project')).toBeDisabled()
    expect(selectedTriggerScope.getByLabelText('Repeats')).toBeDisabled()
    expect(selectedTriggerScope.getByLabelText('Every')).toBeDisabled()
    expect(selectedTriggerScope.getByLabelText('Every unit')).toBeDisabled()

    await user.clear(selectedTriggerScope.getByLabelText('Name'))
    await user.type(selectedTriggerScope.getByLabelText('Name'), 'Protected reminder updated')
    await user.click(selectedTriggerScope.getByRole('switch', { name: 'Enabled' }))
    await user.click(selectedTriggerScope.getByTestId('trigger-save-button'))

    await waitFor(() => {
      expect(patchPayloads).toHaveLength(1)
    })

    const patchPayload = patchPayloads[0] ?? {}
    expect(patchPayload).toMatchObject({
      name: 'Protected reminder updated',
      enabled: false,
    })
    expect(patchPayload.action).toBeUndefined()
    expect(patchPayload.source).toBeUndefined()

    await waitFor(() => {
      expect(selectedTriggerScope.getByText('Unregistered project · protected-project')).toBeVisible()
    })
  })
  it('retains the draft revision after a live edit and conflict, blocks duplicate saves, and discards explicitly', async () => {
    let trigger = makeTrigger({ name: 'Original' })
    const patches: Array<Record<string, unknown>> = []
    let finishSave: ((response: Response) => void) | undefined
    vi.mocked(global.fetch).mockImplementation(async (input, init) => {
      if (isConversationList(resolveRequestUrl(input as RequestInfo | URL))) return jsonResponse(defaultChatsFor())
      if (init?.method === 'PATCH') {
        patches.push(JSON.parse(String(init.body)))
        return new Promise<Response>((resolve) => { finishSave = resolve })
      }
      return jsonResponse([trigger])
    })
    renderTriggersPanel()
    const input = await screen.findByDisplayValue('Original')
    const user = userEvent.setup()
    await user.clear(input)
    await user.type(input, 'My draft')
    trigger = { ...trigger, name: 'External', revision: 'revision-2' }
    act(() => {
      useStore.getState().updateTriggersSession({ triggers: [trigger] })
    })
    expect(screen.getByDisplayValue('My draft')).toBeVisible()
    expect(screen.getByText(/changed elsewhere/)).toBeVisible()
    const save = screen.getByTestId('trigger-save-button')
    await user.click(save)
    expect(save).toBeDisabled()
    await user.click(save)
    expect(patches).toHaveLength(1)
    expect(patches[0].expected_revision).toBe('revision-1')
    await act(async () => {
      finishSave?.(new Response(JSON.stringify({ detail: 'Settings changed; reload before saving.' }), {
        status: 409, headers: { 'Content-Type': 'application/json' },
      }))
    })
    expect(screen.getByDisplayValue('My draft')).toBeVisible()
    expect(save).toBeEnabled()
    expect(useStore.getState().triggersSession.editTriggerDraftsByTriggerId[triggerKey(trigger)].expectedRevision).toBe('revision-1')
    await user.click(screen.getByRole('button', { name: /^Discard/ }))
    expect(await screen.findByDisplayValue('External')).toBeVisible()
    expect(useStore.getState().triggersSession.editTriggerDraftsByTriggerId[triggerKey(trigger)]).toBeUndefined()
  })

  it('hides the create form until New trigger and restores the selected trigger on cancel', async () => {
    vi.mocked(global.fetch).mockImplementation(async (input) => isConversationList(resolveRequestUrl(input as RequestInfo | URL)) ? jsonResponse(defaultChatsFor()) : jsonResponse([makeTrigger({ name: 'Existing' })]))
    const user = userEvent.setup()
    renderTriggersPanel()

    expect(await screen.findByDisplayValue('Existing')).toBeVisible()
    expect(screen.queryByTestId('trigger-create-button')).not.toBeInTheDocument()

    const createScope = await openCreateTriggerForm(user)
    expect(screen.getByText('New trigger', { selector: '[data-slot="card-title"]' })).toBeVisible()
    expect(screen.queryByTestId('trigger-save-button')).not.toBeInTheDocument()
    await user.type(createScope.getByLabelText('Name'), 'Draft')
    expect(useStore.getState().triggersSession.createFormOpen).toBe(true)

    await user.click(screen.getByRole('button', { name: 'Close new trigger' }))
    expect(screen.queryByTestId('trigger-create-button')).not.toBeInTheDocument()
    expect(screen.getByDisplayValue('Existing')).toBeVisible()
    expect(useStore.getState().triggersSession.selectedTriggerId).toBe(triggerKey({ project_path: '/project', id: 'trigger-default' }))

    await openCreateTriggerForm(user)
    expect(screen.getByDisplayValue('Draft')).toBeVisible()
  })


  describe('the same id in two projects', () => {
    const projectA = '/tmp/project-a'
    const projectB = '/tmp/project-b'
    const rowFor = (name: string) => screen.getByRole('button', { name: new RegExp(name) })
    const editorScope = () => within(screen.getByTestId('trigger-save-button').closest('[data-slot="card"]') as HTMLElement)
    const twins = () => [
      makeTrigger({ id: 'daily', name: 'Daily A', project_path: projectA, source_type: 'webhook', source: { webhook_key: 'key-a' } }),
      makeTrigger({ id: 'daily', name: 'Daily B', project_path: projectB, source_type: 'webhook', source: { webhook_key: 'key-b' } }),
    ]

    it('selects, edits and deletes each one independently, scoped to its project', async () => {
      let triggers = twins()
      const requests: Array<{ method: string; url: string; body?: Record<string, unknown> }> = []
      vi.mocked(global.fetch).mockImplementation(async (input, init) => {
        const url = resolveRequestUrl(input as RequestInfo | URL)
        const method = init?.method ?? 'GET'
        if (isConversationList(url)) return jsonResponse(defaultChatsFor(projectPathFrom(url)))
        if (method === 'GET') return jsonResponse(triggers)
        const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : undefined
        requests.push({ method, url, body })
        const project = new URL(url, 'http://local').searchParams.get('project_path')
        const target = triggers.find((trigger) => trigger.project_path === project)!
        if (method === 'DELETE') {
          triggers = triggers.filter((trigger) => trigger !== target)
          return jsonResponse({ status: 'deleted', id: 'daily', project_path: project })
        }
        const updated = { ...target, name: String(body?.name ?? target.name), revision: 'revision-2' }
        triggers = triggers.map((trigger) => trigger === target ? updated : trigger)
        return jsonResponse(updated)
      })
      const user = userEvent.setup()
      renderTriggersPanel()

      await waitFor(() => expect(screen.getAllByTestId('trigger-row-daily')).toHaveLength(2))
      await user.click(rowFor('Daily B'))
      expect(rowFor('Daily B')).toHaveAttribute('aria-current', 'true')
      expect(rowFor('Daily A')).not.toHaveAttribute('aria-current', 'true')
      expect(editorScope().getByLabelText('Name')).toHaveValue('Daily B')

      await user.clear(editorScope().getByLabelText('Name'))
      await user.type(editorScope().getByLabelText('Name'), 'Daily B renamed')
      await user.click(screen.getByTestId('trigger-save-button'))
      await waitFor(() => expect(requests).toHaveLength(1))
      expect(requests[0]).toMatchObject({ method: 'PATCH', body: { name: 'Daily B renamed' } })
      expect(requests[0].url).toContain(`project_path=${encodeURIComponent(projectB)}`)
      await waitFor(() => expect(rowFor('Daily B renamed')).toBeVisible())
      expect(rowFor('Daily A')).toBeVisible()

      await user.click(rowFor('Daily A'))
      expect(editorScope().getByLabelText('Name')).toHaveValue('Daily A')
      vi.spyOn(window, 'confirm').mockReturnValue(true)
      await user.click(screen.getByTestId('trigger-delete-button'))
      await waitFor(() => expect(requests.map((request) => request.method)).toEqual(['PATCH', 'DELETE']))
      expect(requests[1].url).toContain(`project_path=${encodeURIComponent(projectA)}`)
      await waitFor(() => expect(screen.getAllByTestId('trigger-row-daily')).toHaveLength(1))
      expect(rowFor('Daily B renamed')).toBeVisible()
    })

    it('keeps separate drafts and secrets, and applies one project\'s live events without touching the other', async () => {
      vi.mocked(global.fetch).mockImplementation(async (input) => isConversationList(resolveRequestUrl(input as RequestInfo | URL)) ? jsonResponse(defaultChatsFor(projectPathFrom(resolveRequestUrl(input as RequestInfo | URL)))) : jsonResponse(twins()))
      const user = userEvent.setup()
      renderTriggersPanel()
      await waitFor(() => expect(screen.getAllByTestId('trigger-row-daily')).toHaveLength(2))
      const [a, b] = twins()
      act(() => useStore.getState().updateTriggersSession({
        revealedWebhookSecrets: { [triggerKey(a)]: 'secret-a', [triggerKey(b)]: 'secret-b' },
      }))

      await user.click(rowFor('Daily A'))
      await user.type(editorScope().getByLabelText('Name'), ' draft')
      await user.click(rowFor('Daily B'))
      expect(editorScope().getByLabelText('Name')).toHaveValue('Daily B')
      expect(screen.getByText(/secret-b/)).toBeVisible()
      expect(screen.queryByText(/secret-a/)).not.toBeInTheDocument()
      await user.click(rowFor('Daily A'))
      expect(editorScope().getByLabelText('Name')).toHaveValue('Daily A draft')
      expect(screen.getByText(/secret-a/)).toBeVisible()
      const drafts = useStore.getState().triggersSession.editTriggerDraftsByTriggerId
      expect(Object.keys(drafts)).toEqual([triggerKey(a)])

      const live = (type: string, trigger: unknown) => act(() => {
        window.dispatchEvent(new CustomEvent('spark:trigger-live-event', { detail: { type, payload: { trigger } } }))
      })
      live('trigger.upsert', { ...b, name: 'Daily B live', revision: 'revision-2' })
      expect(rowFor('Daily B live')).toBeVisible()
      expect(useStore.getState().triggersSession.triggers.find((trigger) => trigger.project_path === projectA)).toMatchObject({ name: 'Daily A', revision: 'revision-1' })
      expect(rowFor('Daily A')).toHaveAttribute('aria-current', 'true')

      live('trigger.delete', { status: 'deleted', id: 'daily', project_path: projectB })
      expect(screen.getAllByTestId('trigger-row-daily')).toHaveLength(1)
      expect(rowFor('Daily A')).toHaveAttribute('aria-current', 'true')
      expect(editorScope().getByLabelText('Name')).toHaveValue('Daily A draft')
    })
  })
})
