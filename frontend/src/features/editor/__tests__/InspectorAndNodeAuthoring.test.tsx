import type { ComponentProps } from 'react'
import userEvent from '@testing-library/user-event'
import { ContextKeyListEditor } from '@/features/editor/components/ContextKeyListEditor'
import {
  resolveEdgeFieldDiagnostics,
  resolveNodeFieldDiagnostics,
} from '@/lib/inspectorFieldDiagnostics'
import { getHandlerType, getNodeFieldVisibility } from '@/lib/nodeVisibility'
import { EdgeInspectorPanel } from '@/features/editor/components/EdgeInspectorPanel'
import { NodeInspectorPanel } from '@/features/editor/components/NodeInspectorPanel'
import { applyNodePropertyChangeToData } from '@/features/editor/Sidebar'
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { resetFlowSaveBaselines, saveFlowContent } from '@/lib/flowPersistence'
import { useStore } from '@/store'
import { NODE_CORE_ATTR_KEYS } from '@/lib/canonicalFlowModel'
import { toExtensionAttrEntries } from '@/lib/extensionAttrs'

vi.mock('@/features/roles/rolesModel', async (importOriginal) => ({
  ...await importOriginal<typeof import('@/features/roles/rolesModel')>(),
  fetchDefinitions: vi.fn(async () => ({ items: [
    { kind: 'flow', name: 'review', layer: 'bundled', path: 'flows/review' },
    { kind: 'model_profile', name: 'review', layer: 'user_copy', path: 'model-profiles/review.md', title: 'Review', settings: { provider: 'openai', model: 'gpt-5.5', reasoning_effort: 'high' } },
    { kind: 'role', name: 'author', layer: 'bundled', path: 'roles/author.md', title: 'Author' },
    { kind: 'role', name: 'adversarial-reviewer', layer: 'project', path: 'roles/adversarial-reviewer.md', title: 'Adversarial reviewer' },
  ] })),
}))

vi.mock('@/components/model-chooser/useModelOptions', () => ({
    refreshModelOptions: () => {},
    useModelOptions: () => ({ projectPath: null, payload: { models: [{ provider: 'openai', id: 'gpt-5.5', display: 'gpt-5.5', is_default: false, supported_reasoning_efforts: ['high'] }, { provider: 'codex', id: 'gpt-5.4', display: 'gpt-5.4', is_default: true, supported_service_tiers: ['fast'] }, { provider: 'acp:fake', id: 'deep', display: 'Deep', is_default: true }], providers: { codex: { status: 'available', error: null }, 'acp:fake': { status: 'available', error: null, label: 'Fake ACP', setup_status: 'ready', config_options: ['Approval', 'Sandbox'].map((id) => ({ id, name: id, type: 'select', currentValue: 'ask', options: [{ value: 'ask', name: 'ask' }, { value: 'auto', name: 'auto' }] })) } } } }),
}))

afterEach(() => {
  cleanup()
})

describe('Inspector and node authoring behavior', () => {
  it('resolves handler types and field visibility for manager-loop authoring', () => {
    expect(getHandlerType('subflow')).toBe('stack.manager_loop')
    expect(getHandlerType('map')).toBe('map')
    expect(getHandlerType('human_gate')).toBe('wait.human')

    const mapVisibility = getNodeFieldVisibility('map')
    expect(mapVisibility.showMapOptions).toBe(true)
    expect(mapVisibility.showManagerOptions).toBe(false)
    expect(mapVisibility.showParallelOptions).toBe(false)
    expect(mapVisibility.showPrompt).toBe(false)
    expect(mapVisibility.showLlmSettings).toBe(false)
    expect(mapVisibility.showAdvanced).toBe(true)

    const managerVisibility = getNodeFieldVisibility('stack.manager_loop')
    expect(managerVisibility.showManagerOptions).toBe(true)
    expect(managerVisibility.showPrompt).toBe(false)
    expect(managerVisibility.showLlmSettings).toBe(false)

    const codergenVisibility = getNodeFieldVisibility('codergen')
    expect(codergenVisibility.showPrompt).toBe(true)
    expect(codergenVisibility.showLlmSettings).toBe(true)
    expect(codergenVisibility.showAdvanced).toBe(true)

    // A human gate's question is its prompt.
    expect(getNodeFieldVisibility('wait.human').showPrompt).toBe(true)
  })

  it('maps node diagnostics to actionable inspector fields', () => {
    const nodeDiagnostics = resolveNodeFieldDiagnostics(
      [
        {
          rule_id: 'switch_writer',
          severity: 'error',
          message: 'context.count has no upstream writer.',
          node_id: 'node_a',
        },
        {
          rule_id: 'fork_structure',
          severity: 'error',
          message: 'join must be a fan_in node.',
          node_id: 'node_a',
        },
        {
          rule_id: 'prompt_on_llm_nodes',
          severity: 'warning',
          message: 'Prompt is recommended for llm nodes.',
          node_id: 'node_a',
        },
      ],
      'node_a',
    )

    expect(nodeDiagnostics.config).toHaveLength(2)
    expect(nodeDiagnostics.prompt).toHaveLength(1)
    expect(nodeDiagnostics.label).toHaveLength(1)
  })

  it('maps route diagnostics to the decision fields of the edge they name', () => {
    const diagnostics = [
      {
        rule_id: 'route_description',
        severity: 'error' as const,
        message: 'Route approve needs a description.',
        edge: ['review', 'done'] as [string, string],
        decision: 'approve',
      },
      {
        rule_id: 'decision_id',
        severity: 'error' as const,
        message: 'Decision Waive is not a valid decision ID.',
        edge: ['review', 'done'] as [string, string],
        decision: 'Waive',
      },
    ]

    const approve = resolveEdgeFieldDiagnostics(diagnostics, 'review', 'done', 'approve')
    expect(approve.description).toHaveLength(1)
    expect(approve.decision).toBeUndefined()
    const waive = resolveEdgeFieldDiagnostics(diagnostics, 'review', 'done', 'Waive')
    expect(waive.decision).toHaveLength(1)
    expect(waive.description).toBeUndefined()
  })

  it('renders fork structure and branch-error tolerance in the node inspector', () => {
    const props = panelProps('parallel')
    render(
      <NodeInspectorPanel
        {...props}
        selectedNodeRoutes={[
          { id: 'e1', name: 'branch', label: '', target: 'Lens A' },
          { id: 'e2', name: 'join', label: '', target: 'Merge' },
        ]}
      />,
    )

    const branches = screen.getByRole('region', { name: 'Branches' })
    expect(within(branches).getByRole('button', { name: 'branch to Lens A' })).toBeVisible()
    fireEvent.click(within(branches).getByRole('button', { name: 'join to Merge' }))
    expect(props.onOpenRoute).toHaveBeenCalledWith('e2')
    // A fork's connections take no decision ID.
    expect(within(branches).queryByRole('textbox')).not.toBeInTheDocument()
    expect(within(branches).getByRole('button', { name: 'Add branch' })).toBeDisabled()
    for (const legacy of ['Join Policy', 'K Threshold', 'Quorum Threshold', 'Error Policy']) {
      expect(screen.queryByText(legacy)).not.toBeInTheDocument()
    }
    fireEvent.click(screen.getByRole('checkbox', { name: 'Tolerate branch execution errors' }))
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.tolerate_branch_execution_errors', true)
  })

  it('edits switch, exit, tool and subflow config through typed config fields', () => {
    const switchProps = panelProps('switch', { config: { kind: 'switch', on: 'context.count', cases: { '0': 'zero', '"0"': 'text_zero' }, otherwise: 'other' } })
    const view = render(<NodeInspectorPanel {...switchProps} />)
    expect(screen.getByRole('textbox', { name: 'Switch on' })).toHaveValue('context.count')
    const cases = screen.getByRole('textbox', { name: 'Cases' })
    expect(cases).toHaveValue('0 = zero\n"0" = text_zero')
    fireEvent.change(cases, { target: { value: '0 = zero\n"0" = text_zero\ntrue = zero' } })
    expect(switchProps.onPropertyChange).toHaveBeenLastCalledWith('config.cases', { '0': 'zero', '"0"': 'text_zero', 'true': 'zero' })
    fireEvent.change(screen.getByRole('textbox', { name: 'Otherwise decision' }), { target: { value: 'fallback' } })
    expect(switchProps.onPropertyChange).toHaveBeenLastCalledWith('config.otherwise', 'fallback')
    expectLabelsAndReferences()

    const exitProps = panelProps('exit', { config: { kind: 'exit', result: { name: 'blocked', outcome: 'failure' } } })
    view.rerender(<NodeInspectorPanel {...exitProps} />)
    expect(screen.getByRole('textbox', { name: 'Result name' })).toHaveValue('blocked')
    expect(screen.getByRole('combobox', { name: 'Run outcome' })).toHaveValue('failure')
    fireEvent.change(screen.getByRole('combobox', { name: 'Run outcome' }), { target: { value: 'success' } })
    expect(exitProps.onPropertyChange).toHaveBeenLastCalledWith('config.result', { name: 'blocked', outcome: 'success' })

    const toolProps = panelProps('tool', { config: { kind: 'tool', command: 'make', exit_codes: { '0': 'passed', '1': 'rejected' } } })
    view.rerender(<NodeInspectorPanel {...toolProps} />)
    expect(screen.getByRole('textbox', { name: 'Exit codes' })).toHaveValue('0 = passed\n1 = rejected')
    fireEvent.change(screen.getByRole('combobox', { name: 'Decision adapter' }), { target: { value: 'decision_field' } })
    expect(toolProps.onPropertyChange).toHaveBeenCalledWith('config.exit_codes', '')
    expect(toolProps.onPropertyChange).toHaveBeenCalledWith('config.decision_field', 'decision')

    const subflowProps = panelProps('subflow', { config: { kind: 'subflow', flow_ref: 'child', results: { completed: 'child_completed' } } })
    view.rerender(<NodeInspectorPanel {...subflowProps} />)
    fireEvent.change(screen.getByRole('textbox', { name: 'Child results' }), { target: { value: 'completed = child_completed\nblocked = child_blocked' } })
    expect(subflowProps.onPropertyChange).toHaveBeenLastCalledWith('config.results', { completed: 'child_completed', blocked: 'child_blocked' })
    expectLabelsAndReferences()
  })

  it('keeps invalid map drafts out of the node config and blocks saving until fixed', async () => {
    // The flow whose node it edits is the one open, whose save state shows.
    useStore.setState({ activeFlow: 'demo' })
    const cases = [
      // Each reduced map would itself pass backend validation.
      ['switch', { kind: 'switch', on: 'context.count', cases: { '0': 'clean' }, otherwise: 'conflicts' }, 'Cases', '0 = clean\n0 = conflicts'],
      ['switch', { kind: 'switch', on: 'context.count', cases: { '0': 'clean' }, otherwise: 'conflicts' }, 'Cases', '0 = clean\n"ready" ='],
      ['tool', { kind: 'tool', command: 'make', exit_codes: { '0': 'passed', '1': 'rejected' } }, 'Exit codes', '0 = passed\n0 = rejected'],
      ['subflow', { kind: 'subflow', flow_ref: 'child', results: { completed: 'done' } }, 'Child results', 'completed = done\nblocked'],
    ] as const
    for (const [kind, config, label, text] of cases) {
      const props = panelProps(kind, { config })
      render(<NodeInspectorPanel {...props} />)
      const field = screen.getByRole('textbox', { name: label })
      fireEvent.change(field, { target: { value: text } })
      expect(props.onPropertyChange).not.toHaveBeenCalledWith(`config.${label === 'Cases' ? 'cases' : label === 'Exit codes' ? 'exit_codes' : 'results'}`, expect.anything())
      expect(field).toHaveAttribute('aria-invalid', 'true')
      const alert = screen.getByRole('alert')
      expect(field.getAttribute('aria-describedby')).toContain(alert.id)

      // Saving is refused while the draft is invalid; no request is sent.
      const fetchMock = vi.fn()
      vi.stubGlobal('fetch', fetchMock)
      resetFlowSaveBaselines()
      expect(await saveFlowContent('demo', { flow: { schema_version: '2', id: 'demo', nodes: {} } })).toBe(false)
      expect(fetchMock).not.toHaveBeenCalled()
      expect(useStore.getState().saveErrorMessage).toContain(label)

      // Fixing the draft applies it and unblocks saving.
      fireEvent.change(field, { target: { value: text.split('\n')[0] } })
      expect(screen.queryByRole('alert')).toBeNull()
      cleanup()
      vi.unstubAllGlobals()
    }
    // Once the invalid drafts are gone, saving proceeds.
    const fetchMock = vi.fn(async () => Response.json({ status: 'saved' }))
    vi.stubGlobal('fetch', fetchMock)
    resetFlowSaveBaselines()
    expect(await saveFlowContent('demo', { flow: { schema_version: '2', id: 'demo', nodes: {} } })).toBe(true)
    expect(fetchMock.mock.calls.filter(([url]: unknown[]) => String(url).endsWith('/api/flows'))).toHaveLength(1)
    vi.unstubAllGlobals()
  })

  it('writes config fields into the typed config and resets it when the kind changes', () => {
    expect(
      applyNodePropertyChangeToData({ kind: 'switch', config: { kind: 'switch', on: 'context.a' } }, 'config.otherwise', 'other'),
    ).toEqual({ kind: 'switch', config: { kind: 'switch', on: 'context.a', otherwise: 'other' } })
    expect(
      applyNodePropertyChangeToData({ kind: 'parallel', config: { kind: 'parallel', tolerate_branch_execution_errors: true } }, 'config.tolerate_branch_execution_errors', false),
    ).toEqual({ kind: 'parallel', config: { kind: 'parallel' } })
    expect(
      applyNodePropertyChangeToData({ kind: 'exit', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } } }, 'config.result_summary', false),
    ).toEqual({ kind: 'exit', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' }, result_summary: false } })
    expect(
      applyNodePropertyChangeToData({ kind: 'exit', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' }, result_summary: false } }, 'config.result_summary', true),
    ).toEqual({ kind: 'exit', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' }, result_summary: true } })
    expect(
      applyNodePropertyChangeToData({ kind: 'exit', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' }, result_summary: true } }, 'config.result_summary', undefined),
    ).toEqual({ kind: 'exit', config: { kind: 'exit', result: { name: 'completed', outcome: 'success' } } })
    expect(
      applyNodePropertyChangeToData({ kind: 'agent_task', config: { kind: 'agent_task', prompt: 'Do it' } }, 'kind', 'switch'),
    ).toMatchObject({ kind: 'switch', shape: 'diamond', config: { kind: 'switch' } })
  })

  it('maps node kind edits to typed config and visual shape data', () => {
    const subflowData = applyNodePropertyChangeToData(
      { label: 'Task', kind: 'agent_task', config: { kind: 'agent_task', prompt: 'Do it' } },
      'kind',
      'subflow',
    )
    expect(subflowData).toMatchObject({
      label: 'Task',
      kind: 'subflow',
      shape: 'house',
      config: { kind: 'subflow' },
      flow_ref: 'child',
    })
    expect(subflowData).not.toHaveProperty('type')

    expect(
      applyNodePropertyChangeToData(
        { kind: 'subflow', config: { kind: 'subflow' } },
        'flow_ref',
        'nested/child.yaml',
      ),
    ).toMatchObject({
      flow_ref: 'nested/child.yaml',
      config: { kind: 'subflow', flow_ref: 'nested/child.yaml' },
    })

    const mapData = applyNodePropertyChangeToData(
      { label: 'Task', kind: 'agent_task', config: { kind: 'agent_task', prompt: 'Do it' } },
      'kind',
      'map',
    )
    expect(mapData).toMatchObject({
      label: 'Task',
      kind: 'map',
      shape: 'layers',
      flow_ref: '',
      items_from: '',
      outputs_to: '',
      on_item_failure: 'fail_fast',
      config: {
        kind: 'map',
        flow_ref: '',
        items_from: '',
        outputs_to: '',
        on_item_failure: 'fail_fast',
      },
    })

    const withRef = applyNodePropertyChangeToData(mapData, 'flow_ref', 'workers/item')
    expect(withRef).toMatchObject({
      flow_ref: 'workers/item',
      config: { kind: 'map', flow_ref: 'workers/item' },
    })
    const withItems = applyNodePropertyChangeToData(withRef, 'config.items_from', 'context.tasks')
    expect(withItems).toMatchObject({
      items_from: 'context.tasks',
      config: { kind: 'map', items_from: 'context.tasks' },
    })
    const clearedIdField = applyNodePropertyChangeToData(
      { ...withItems, id_field: 'id', config: { ...(withItems.config as object), id_field: 'id' } },
      'config.id_field',
      '',
    )
    expect(clearedIdField).not.toHaveProperty('id_field')
    expect(clearedIdField.config).not.toHaveProperty('id_field')
  })

  it('renders and edits map node fields, key-value maps, diagnostics, and allowed routes in the node inspector', async () => {
    const user = userEvent.setup()
    const props = panelProps('map', {
      config: {
        kind: 'map',
        flow_ref: 'workers/item',
        items_from: 'context.items',
        outputs_to: 'context.results',
        max_parallel: 2,
        on_item_failure: 'continue',
        id_field: 'id',
        depends_on_field: 'depends_on',
        execution_field: 'exec',
        input_map: { 'context.item': 'item', 'context.deps': 'dependency_outputs' },
        output_map: { 'context.summary': 'summary' },
      },
    })
    props.routeTargets = [{ id: 'done', title: 'Done' }, { id: 'failed', title: 'Failed' }]
    props.nodeFieldDiagnostics = resolveNodeFieldDiagnostics(
      [{ rule_id: 'map_outputs_to', severity: 'error', message: 'outputs_to must be listed in writes_context', node_id: 'node' }],
      'node',
    )

    const { rerender } = render(<NodeInspectorPanel {...props} />)
    expect(screen.getByTestId('node-field-diagnostics-config')).toHaveTextContent('outputs_to must be listed in writes_context')

    expect(screen.getByRole('textbox', { name: 'Child flow reference' })).toHaveValue('workers/item')
    expect(screen.getByRole('textbox', { name: 'Items from' })).toHaveValue('context.items')
    expect(screen.getByRole('textbox', { name: 'Outputs to' })).toHaveValue('context.results')
    expect(screen.getByRole('textbox', { name: 'Max parallel' })).toHaveValue('2')
    expect(screen.getByRole('combobox', { name: 'On item failure' })).toHaveValue('continue')
    expect(screen.getByRole('textbox', { name: 'ID field' })).toHaveValue('id')
    expect(screen.getByRole('textbox', { name: 'Depends-on field' })).toHaveValue('depends_on')
    expect(screen.getByRole('textbox', { name: 'Execution field' })).toHaveValue('exec')
    expect(screen.getByRole('textbox', { name: 'Input map' })).toHaveValue('context.item = item\ncontext.deps = dependency_outputs')
    expect(screen.getByRole('textbox', { name: 'Output map' })).toHaveValue('context.summary = summary')

    fireEvent.change(screen.getByRole('textbox', { name: 'Child flow reference' }), { target: { value: 'workers/v2' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('flow_ref', 'workers/v2')
    fireEvent.change(screen.getByRole('textbox', { name: 'Items from' }), { target: { value: 'context.tasks' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.items_from', 'context.tasks')
    fireEvent.change(screen.getByRole('textbox', { name: 'Outputs to' }), { target: { value: 'context.task_results' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.outputs_to', 'context.task_results')
    fireEvent.change(screen.getByRole('textbox', { name: 'Max parallel' }), { target: { value: '1' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.max_parallel', '1')
    fireEvent.change(screen.getByRole('combobox', { name: 'On item failure' }), { target: { value: 'fail_fast' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.on_item_failure', 'fail_fast')
    fireEvent.change(screen.getByRole('textbox', { name: 'ID field' }), { target: { value: 'task_id' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.id_field', 'task_id')
    fireEvent.change(screen.getByRole('textbox', { name: 'Depends-on field' }), { target: { value: 'deps' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.depends_on_field', 'deps')
    fireEvent.change(screen.getByRole('textbox', { name: 'Execution field' }), { target: { value: 'execution' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.execution_field', 'execution')
    fireEvent.change(screen.getByRole('textbox', { name: 'Input map' }), { target: { value: 'context.title = item.title\ncontext.idx = index' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.input_map', { 'context.title': 'item.title', 'context.idx': 'index' })
    fireEvent.change(screen.getByRole('textbox', { name: 'Output map' }), { target: { value: 'context.out = out' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('config.output_map', { 'context.out': 'out' })

    // Map routes offer done / empty / partial / failed when on_item_failure is continue.
    const routes = screen.getByRole('region', { name: 'Routes' })
    const decisionSelect = within(routes).getByRole('combobox', { name: 'Decision ID' })
    expect(within(decisionSelect).getAllByRole('option').map((option) => option.textContent))
      .toEqual(['Auto (first unused)', 'done', 'empty', 'partial', 'failed'])
    await user.selectOptions(within(routes).getByRole('combobox', { name: 'New route to' }), 'done')
    await user.selectOptions(decisionSelect, 'partial')
    await user.click(within(routes).getByRole('button', { name: 'Add route' }))
    expect(props.onAddRoute).toHaveBeenCalledWith('done', 'partial')
    expectLabelsAndReferences()

    // Under fail_fast, partial is omitted from allowed map decisions.
    rerender(<NodeInspectorPanel {...panelProps('map', { config: { kind: 'map', on_item_failure: 'fail_fast' } })} routeTargets={props.routeTargets} />)
    const failFastDecisionSelect = within(screen.getByRole('region', { name: 'Routes' })).getByRole('combobox', { name: 'Decision ID' })
    expect(within(failFastDecisionSelect).getAllByRole('option').map((option) => option.textContent))
      .toEqual(['Auto (first unused)', 'done', 'empty', 'failed'])

    // Map config keys never leak into extension attributes.
    expect(toExtensionAttrEntries({
      kind: 'map',
      flow_ref: 'workers/item',
      items_from: 'context.items',
      outputs_to: 'context.results',
      on_item_failure: 'continue',
      id_field: 'id',
      depends_on_field: 'depends_on',
      execution_field: 'exec',
      input_map: { 'context.item': 'item' },
      output_map: { 'context.out': 'out' },
      x_custom: 'kept',
    }, NODE_CORE_ATTR_KEYS)).toEqual([{ key: 'x_custom', value: 'kept' }])
  })

  it('renders and edits full manager-loop authoring fields in the node inspector', () => {
    const onPropertyChange = vi.fn()
    render(
      <NodeInspectorPanel
        selectedNodeId="manager"
        selectedNode={{
          id: 'manager',
          position: { x: 0, y: 0 },
          data: {
            label: 'Manager',
            shape: 'house',
            flow_ref: 'child.yaml',
            'manager.poll_interval': '25ms',
            'manager.max_cycles': '4',
            'manager.stop_condition': 'stack.child.outcome=success',
            'manager.actions': 'observe,steer',
            'manager.steer_cooldown': '2s',
            'stack.child_autostart': false,
          },
        }}
        visibility={getNodeFieldVisibility('stack.manager_loop')}
        readsContextDraft=""
        readsContextError={null}
        writesContextDraft=""
        writesContextError={null}
        showAdvanced={false}
        nodeFieldDiagnostics={{}}
        selectedNodeExtensionEntries={[]}
        selectedNodeToolHookPreWarning={null}
        selectedNodeToolHookPostWarning={null}
        selectedNodeRoutes={[]}
        routeTargets={[]}
        onOpenRoute={vi.fn()}
        onAddRoute={vi.fn()}
        onPropertyChange={onPropertyChange}
        onOpenGraphChildSettings={vi.fn()}
        onReadsContextChange={vi.fn()}
        onWritesContextChange={vi.fn()}
        onSetShowAdvanced={vi.fn()}
        onNodeExtensionValueChange={vi.fn()}
        onNodeExtensionRemove={vi.fn()}
        onNodeExtensionAdd={vi.fn()}
        renderFieldDiagnostics={vi.fn(() => null)}
      />,
    )

    fireEvent.change(screen.getByRole('textbox', { name: 'Manager steer cooldown' }), { target: { value: '5s' } })
    expect(onPropertyChange).toHaveBeenCalledWith('manager.steer_cooldown', '5s')

    fireEvent.click(screen.getByTestId('node-attr-checkbox-stack.child_autostart'))
    expect(onPropertyChange).toHaveBeenCalledWith('stack.child_autostart', true)
  })
})

function panelProps(kind = 'agent_task', data: Record<string, unknown> = {}): ComponentProps<typeof NodeInspectorPanel> {
  return {
    selectedNodeId: 'node',
    selectedNode: { id: 'node', position: { x: 0, y: 0 }, data: { kind, label: 'Implement', ...data } },
    visibility: getNodeFieldVisibility(getHandlerType(kind)),
    readsContextDraft: '', readsContextError: null,
    writesContextDraft: '', writesContextError: null,
    showAdvanced: true, nodeFieldDiagnostics: {}, selectedNodeExtensionEntries: [],
    selectedNodeToolHookPreWarning: null, selectedNodeToolHookPostWarning: null,
    selectedNodeRoutes: [], routeTargets: [], onOpenRoute: vi.fn(), onAddRoute: vi.fn(),
    onPropertyChange: vi.fn(), onOpenGraphChildSettings: vi.fn(),
    onReadsContextChange: vi.fn(), onWritesContextChange: vi.fn(), onSetShowAdvanced: vi.fn(),
    onNodeExtensionValueChange: vi.fn(), onNodeExtensionRemove: vi.fn(), onNodeExtensionAdd: vi.fn(),
    renderFieldDiagnostics: vi.fn((_scope, field, diagnostics, testId) => (
      <div data-testid={testId}>{diagnostics[field]?.map((entry, index) => <p key={index}>{entry.message}</p>)}</div>
    )),
  }
}

function expectLabelsAndReferences() {
  for (const label of document.querySelectorAll('label')) {
    expect(label.htmlFor).not.toBe('')
    expect(document.getElementById(label.htmlFor)).toBeInTheDocument()
  }
  for (const control of document.querySelectorAll('[aria-describedby]')) {
    for (const id of control.getAttribute('aria-describedby')!.split(' ')) {
      expect(document.getElementById(id)).toBeInTheDocument()
    }
  }
  const ids = Array.from(document.querySelectorAll('[id]'), element => element.id)
  expect(new Set(ids).size).toBe(ids.length)
}

describe('Accessible node inspector fields', () => {
  it.each([
    ['agent_task', [['Prompt instruction', 'prompt'], ['Max retries', 'max_retries'], ['Timeout', 'timeout'],
      ['Session', 'session'],
      ['Class', 'class']]],
    ['tool', [['Tool command', 'tool.command'], ['Pre-hook override', 'tool.hooks.pre'],
      ['Post-hook override', 'tool.hooks.post'], ['Artifact paths', 'tool.artifacts.paths'],
      ['Stdout artifact', 'tool.artifacts.stdout'], ['Stderr artifact', 'tool.artifacts.stderr']]],
    ['parallel', [['Max parallel', 'max_parallel']]],
    ['subflow', [['Child flow reference', 'flow_ref'], ['Manager poll interval', 'manager.poll_interval'],
      ['Manager max cycles', 'manager.max_cycles'], ['Manager stop condition', 'manager.stop_condition'],
      ['Manager actions', 'manager.actions'], ['Manager steer cooldown', 'manager.steer_cooldown']]],
  ])('edits named %s fields, including advanced settings', (kind, fields) => {
    const props = panelProps(kind)
    const view = render(<NodeInspectorPanel {...props} />)
    for (const [name, key] of [['Label', 'label'], ['Description', 'description'], ...fields]) {
      fireEvent.change(screen.getByRole('textbox', { name, exact: true }), { target: { value: 'edited' } })
      expect(props.onPropertyChange).toHaveBeenCalledWith(key, 'edited')
    }
    fireEvent.change(screen.getByRole('combobox', { name: 'Step type' }), { target: { value: 'tool' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('kind', 'tool')
    if (kind === 'agent_task') {
      fireEvent.click(screen.getByRole('button', { name: /^Model:/ }))
      fireEvent.click(within(screen.getByRole('group', { name: 'openai', exact: true })).getByRole('option', { name: 'gpt-5.5' }))
      expect(props.onPropertyChange).toHaveBeenCalledWith('llm_provider', 'openai')
      expect(props.onPropertyChange).toHaveBeenCalledWith('llm_model', 'gpt-5.5')
      // Effort has its own adjacent control and applies to the selected model.
      view.rerender(<NodeInspectorPanel {...props} selectedNode={{ ...props.selectedNode!, data: { ...props.selectedNode!.data, llm_provider: 'openai', llm_model: 'gpt-5.5' } }} />)
      fireEvent.keyDown(screen.getByRole('button', { name: /^Reasoning effort:/ }), { key: 'Enter' })
      fireEvent.click(screen.getByRole('menuitemradio', { name: 'High', exact: true }))
      expect(props.onPropertyChange).toHaveBeenCalledWith('reasoning_effort', 'high')
      for (const name of ['Goal Gate', 'Auto Status', 'Allow Partial', 'Retry Target', 'Fallback Retry Target']) {
        expect(screen.queryByLabelText(name)).not.toBeInTheDocument()
      }
    }
    expectLabelsAndReferences()
  })

  it('shows the workspace Fast tier inherited through an unset step and clears it when pinning to Standard, while a provider-only step owns its harness', async () => {
    const user = userEvent.setup()
    const saved = useStore.getState()
    vi.stubGlobal('fetch', vi.fn(async () => Response.json({
      models: { scope: 'workspace', source: 'workspace', revision: '1', stored: {}, effective: { provider: 'codex', model: 'gpt-5.4', service_tier: 'fast' } },
    })))
    useStore.setState({ activeProjectPath: '/project', flowMetadata: {} })
    try {
      const props = panelProps()
      const view = render(<NodeInspectorPanel {...props} />)
      await user.click(await screen.findByRole('button', { name: 'Model: gpt-5.4, codex, Default, Tier: Fast' }))
      await user.click(screen.getByRole('button', { name: /More options/ }))
      await user.click(within(screen.getByRole('group', { name: 'Service tier' })).getByRole('button', { name: 'Standard' }))
      expect(props.onPropertyChange).toHaveBeenCalledWith('llm_provider', 'codex')
      expect(props.onPropertyChange).toHaveBeenCalledWith('llm_model', 'gpt-5.4')
      expect(props.onPropertyChange).toHaveBeenCalledWith('service_tier', '')
      view.unmount()

      // A provider-only node naming the same Codex harness owns it: it takes neither the workspace's
      // gpt-5.4 nor its tier, and shows that it runs no model.
      render(<NodeInspectorPanel {...props} selectedNode={{ ...props.selectedNode!, data: { ...props.selectedNode!.data, llm_provider: 'codex' } }} />)
      expect(await screen.findByRole('button', { name: 'Model: No model, codex' })).toHaveAttribute('aria-invalid', 'true')
      expect(screen.queryByRole('button', { name: /Tier: Fast/ })).toBeNull()
    } finally {
      vi.unstubAllGlobals()
      useStore.setState({ activeProjectPath: saved.activeProjectPath, flowMetadata: saved.flowMetadata })
    }
  })

  it('shows a step inheriting a provider-only flow as running no model, so a control edit pins no catalog model', async () => {
    const user = userEvent.setup()
    const saved = useStore.getState()
    vi.stubGlobal('fetch', vi.fn(async () => Response.json({
      models: { scope: 'workspace', source: 'workspace', revision: '1', stored: {}, effective: { provider: 'openai', model: 'gpt-5.5' } },
    })))
    useStore.setState({ activeProjectPath: '/project', flowMetadata: { llm_provider: 'codex' } })
    try {
      const props = panelProps()
      render(<NodeInspectorPanel {...props} />)
      // The flow owns Codex with no model: neither the workspace's gpt-5.5 nor Codex's catalog default gpt-5.4.
      const trigger = await screen.findByRole('button', { name: 'Model: No model, codex, Default' })
      expect(trigger).toHaveAttribute('aria-invalid', 'true')
      // Effort and tier stay locked, so no control edit can pin gpt-5.4 on the step.
      expect(screen.getByRole('button', { name: 'Reasoning effort: unavailable' })).toBeDisabled()
      await user.click(trigger)
      expect(screen.queryByRole('button', { name: /More options/ })).toBeNull()
      expect(screen.queryByRole('group', { name: 'Service tier' })).toBeNull()
      expect(props.onPropertyChange).not.toHaveBeenCalled()
    } finally {
      vi.unstubAllGlobals()
      useStore.setState({ activeProjectPath: saved.activeProjectPath, flowMetadata: saved.flowMetadata })
    }
  })

  it('pinning an inherited ACP harness keeps its inherited session controls', async () => {
    const user = userEvent.setup()
    const saved = useStore.getState()
    vi.stubGlobal('fetch', vi.fn(async () => Response.json({
      models: { scope: 'workspace', source: 'workspace', revision: '1', stored: {}, effective: { provider: 'acp:fake', model: 'deep', session_config: { Approval: 'auto' } } },
    })))
    useStore.setState({ activeProjectPath: '/project', flowMetadata: {} })
    try {
      const props = panelProps()
      render(<NodeInspectorPanel {...props} />)
      await user.click(await screen.findByRole('button', { name: /^Model: Deep/ }))
      await user.click(screen.getByRole('button', { name: /More options/ }))
      await user.selectOptions(within(screen.getByRole('group', { name: 'Session controls' })).getByRole('combobox', { name: 'Sandbox' }), 'auto')
      expect(props.onPropertyChange).toHaveBeenCalledWith('llm_provider', 'acp:fake')
      expect(props.onPropertyChange).toHaveBeenCalledWith('session_config', '{"Approval":"auto","Sandbox":"auto"}')
    } finally {
      vi.unstubAllGlobals()
      useStore.setState({ activeProjectPath: saved.activeProjectPath, flowMetadata: saved.flowMetadata })
    }
  })

  it('shows the stored session only on agent_task nodes', () => {
    const props = panelProps()
    const { rerender } = render(<NodeInspectorPanel {...props} selectedNode={{ ...props.selectedNode!, data: { ...props.selectedNode!.data, session: 'work' } }} />)
    expect(screen.getByRole('textbox', { name: 'Session' })).toHaveValue('work')
    for (const kind of ['tool', 'parallel', 'subflow', 'fan_in']) {
      rerender(<NodeInspectorPanel {...panelProps(kind)} />)
      expect(screen.queryByRole('textbox', { name: 'Session' })).not.toBeInTheDocument()
    }
  })

  it('keeps advanced field associations when expanded and panel IDs unique', () => {
    const props = panelProps()
    const { rerender } = render(<NodeInspectorPanel {...props} showAdvanced={false} />)
    expect(screen.queryByRole('textbox', { name: 'Timeout' })).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Show advanced' }))
    expect(props.onSetShowAdvanced).toHaveBeenCalledWith(expect.any(Function))
    rerender(<><NodeInspectorPanel {...props} /><NodeInspectorPanel {...props} /></>)
    expect(screen.getAllByRole('textbox', { name: 'Timeout' })).toHaveLength(2)
    expectLabelsAndReferences()
  })

  it('associates diagnostics and clears errors and references after selection changes', () => {
    const props = panelProps()
    const error = { rule_id: 'response_contract', severity: 'error' as const, message: 'contracts.response must be decision_envelope.' }
    const warning = { rule_id: 'test', severity: 'warning' as const, message: 'Prompt is recommended.' }
    props.nodeFieldDiagnostics = { prompt: [warning], config: [error] }
    const { rerender } = render(<NodeInspectorPanel {...props} />)
    const prompt = screen.getByRole('textbox', { name: 'Prompt instruction' })
    expect(prompt).toHaveAccessibleDescription(warning.message)
    expect(prompt).not.toHaveAttribute('aria-invalid')
    expect(screen.getByTestId('node-field-diagnostics-config')).toHaveTextContent(error.message)
    expect(props.renderFieldDiagnostics).toHaveBeenCalledWith('node', 'config', props.nodeFieldDiagnostics, 'node-field-diagnostics-config')
    expectLabelsAndReferences()
    rerender(<NodeInspectorPanel {...props} nodeFieldDiagnostics={{}} />)
    expect(prompt).not.toHaveAttribute('aria-describedby')
    expect(screen.queryByText(error.message)).not.toBeInTheDocument()
    rerender(<NodeInspectorPanel {...panelProps('subflow')} selectedNodeId="implement" />)
    expect(screen.queryByRole('textbox', { name: 'Prompt instruction' })).not.toBeInTheDocument()
    expect(screen.getByRole('textbox', { name: 'Child flow reference' })).toHaveAccessibleDescription(/Subflow steps use/)
    expectLabelsAndReferences()
  })

  it('associates tool warnings without marking errors and removes obsolete references', () => {
    const props = panelProps('tool')
    const { rerender } = render(<NodeInspectorPanel {...props} selectedNodeToolHookPreWarning="Pre hook warning" selectedNodeToolHookPostWarning="Post hook warning" />)
    for (const name of ['Pre', 'Post']) {
      const input = screen.getByRole('textbox', { name: `${name}-hook override` })
      expect(input).toHaveAccessibleDescription(`${name} hook warning`)
      expect(input).not.toHaveAttribute('aria-invalid')
    }
    rerender(<NodeInspectorPanel {...props} />)
    for (const name of ['Pre', 'Post']) {
      expect(screen.getByRole('textbox', { name: `${name}-hook override` })).not.toHaveAttribute('aria-describedby')
    }
    expectLabelsAndReferences()
  })

  it('keeps context names and callbacks distinct, describes drafts and clears errors', () => {
    const props = panelProps('subflow')
    const { rerender } = render(<NodeInspectorPanel {...props} readsContextError="Invalid context key" readsContextDraft="bad" />)
    const reads = screen.getByRole('textbox', { name: 'Reads context' })
    const writes = screen.getByRole('textbox', { name: 'Writes context' })
    expect(reads).toHaveValue('bad')
    expect(reads).toHaveAccessibleDescription(/expects to consume.*Invalid context key/)
    expect(reads).toHaveAttribute('aria-invalid', 'true')
    expect(writes).toHaveAccessibleDescription(/expected to produce.*One key per line/)
    expect(writes).not.toHaveAttribute('aria-invalid')
    fireEvent.change(reads, { target: { value: 'context.read' } })
    fireEvent.change(writes, { target: { value: 'context.write' } })
    expect(props.onReadsContextChange).toHaveBeenCalledExactlyOnceWith('context.read')
    expect(props.onWritesContextChange).toHaveBeenCalledExactlyOnceWith('context.write')
    const oldErrorId = screen.getByTestId('node-reads-context-editor-error').id
    rerender(<NodeInspectorPanel {...props} readsContextDraft="context.read" writesContextError="Write error" />)
    expect(reads).not.toHaveAttribute('aria-invalid')
    expect(reads).toHaveAccessibleDescription(/One key per line/)
    expect(reads.getAttribute('aria-describedby')).not.toContain(oldErrorId)
    expect(document.getElementById(oldErrorId)).toBeNull()
    expect(writes).toHaveAccessibleDescription(/Write error/)
    expect(writes).toHaveAttribute('aria-invalid', 'true')
    expectLabelsAndReferences()
  })

  it('uses unique stable IDs for repeated context editors with the same test ID', () => {
    const props = { title: 'Reads context', description: 'Read keys', value: '', error: null, testId: 'keys', onChange: vi.fn() }
    const { rerender } = render(<><ContextKeyListEditor {...props} /><ContextKeyListEditor {...props} /></>)
    const ids = screen.getAllByRole('textbox', { name: 'Reads context' }).map(input => input.id)
    expectLabelsAndReferences()
    rerender(<><ContextKeyListEditor {...props} value="context.a" /><ContextKeyListEditor {...props} /></>)
    expect(screen.getAllByRole('textbox', { name: 'Reads context' }).map(input => input.id)).toEqual(ids)
  })

  it('supports keyboard navigation and label-click focus on Implement subflow fields', async () => {
    const user = userEvent.setup()
    render(<NodeInspectorPanel {...panelProps('subflow')} />)
    await user.tab()
    expect(screen.getByRole('textbox', { name: 'Label', exact: true })).toHaveFocus()
    await user.tab()
    expect(screen.getByRole('textbox', { name: 'Description' })).toHaveFocus()
    await user.tab()
    expect(screen.getByRole('combobox', { name: 'Step type' })).toHaveFocus()
    await user.tab()
    expect(screen.getByRole('textbox', { name: 'Reads context' })).toHaveFocus()
    await user.tab()
    expect(screen.getByRole('textbox', { name: 'Writes context' })).toHaveFocus()
    await user.tab()
    expect(screen.getByRole('textbox', { name: 'Child flow reference' })).toHaveFocus()
    for (const name of ['Label', 'Reads context', 'Writes context', 'Child flow reference', 'Manager poll interval', 'Manager max cycles', 'Manager stop condition', 'Manager actions', 'Manager steer cooldown']) {
      await user.click(screen.getByText(name, { selector: 'label', exact: true }))
      expect(screen.getByRole('textbox', { name, exact: true })).toHaveFocus()
    }
  })

  it('retains extension edits and associates extension warnings', () => {
    const props = panelProps()
    props.selectedNodeExtensionEntries = [{ key: 'custom', value: 'old' }]
    render(<NodeInspectorPanel {...props} />)
    fireEvent.change(screen.getByRole('textbox', { name: 'Value', exact: true }), { target: { value: 'new' } })
    expect(props.onNodeExtensionValueChange).toHaveBeenCalledWith('custom', 'new')
    const key = screen.getByRole('textbox', { name: 'New key' })
    fireEvent.change(key, { target: { value: 'custom' } })
    expect(key).toHaveAccessibleDescription('Key already exists.')
    expect(key).not.toHaveAttribute('aria-invalid')
    fireEvent.change(key, { target: { value: 'prompt' } })
    expect(key).toHaveAccessibleDescription('Core attributes belong in dedicated controls.')
    fireEvent.change(key, { target: { value: 'another' } })
    expect(key).not.toHaveAttribute('aria-describedby')
    fireEvent.change(screen.getByRole('textbox', { name: 'New value' }), { target: { value: 'added' } })
    fireEvent.click(screen.getByRole('button', { name: 'Add attribute' }))
    expect(props.onNodeExtensionAdd).toHaveBeenCalledWith('another', 'added')
    fireEvent.click(screen.getByRole('button', { name: 'Remove' }))
    expect(props.onNodeExtensionRemove).toHaveBeenCalledWith('custom')
    expectLabelsAndReferences()
  })

  it('keeps attributes with their own fields out of the extension rows', () => {
    expect(toExtensionAttrEntries({
      model_profile: 'review', isolated: true, role: 'adversarial-reviewer', description: '', reasoning_summary: '', 'tool.hooks.pre': './pre.sh', status: 'idle', shape: 'box', x_custom: 'kept',
    }, NODE_CORE_ATTR_KEYS)).toEqual([{ key: 'x_custom', value: 'kept' }])
  })

  it('selects a model profile separately from the role and prevents shared isolated sessions', async () => {
    useStore.setState({ activeProjectPath: '/project' })
    const props = panelProps('agent_task', { model_profile: 'review', isolated: true })
    const { rerender } = render(<NodeInspectorPanel {...props} />)
    const profile = screen.getByRole('combobox', { name: 'Model profile' })
    await within(profile).findByRole('option', { name: 'Review' })
    expect(profile).toHaveValue('review')
    expect(screen.getByText('user · model-profiles/review.md')).toBeVisible()
    expect(screen.getByText('gpt-5.5')).toBeVisible()
    fireEvent.change(profile, { target: { value: '' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('model_profile', '')
    expect(screen.getByRole('textbox', { name: 'Session' })).toBeDisabled()
    fireEvent.click(screen.getByRole('checkbox', { name: 'Require a fresh session' }))
    expect(props.onPropertyChange).toHaveBeenCalledWith('isolated', false)
    rerender(<NodeInspectorPanel {...panelProps('agent_task', { model_profile: 'retired', session: 'shared' })} />)
    expect(profile).toHaveValue('retired')
    expect(screen.getByRole('checkbox', { name: 'Require a fresh session' })).toBeDisabled()
    rerender(<NodeInspectorPanel {...panelProps('tool')} />)
    expect(screen.queryByRole('combobox', { name: 'Model profile' })).not.toBeInTheDocument()
    useStore.setState({ activeProjectPath: null })
  })

  it('picks an agent step\'s role from the project\'s roles and opens it in Roles', async () => {
    useStore.setState({ activeProjectPath: '/project', selectedRole: null, viewMode: 'editor' })
    const props = panelProps('agent_task', { role: 'adversarial-reviewer' })
    const { rerender } = render(<NodeInspectorPanel {...props} />)
    const role = screen.getByRole('combobox', { name: 'Role' })
    await waitFor(() => expect(within(role).getAllByRole('option').map((option) => option.textContent))
      .toEqual(['None', 'Author', 'Adversarial reviewer']))
    expect(role).toHaveValue('adversarial-reviewer')
    fireEvent.change(role, { target: { value: 'author' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('role', 'author')
    fireEvent.change(role, { target: { value: '' } })
    expect(props.onPropertyChange).toHaveBeenCalledWith('role', '')

    fireEvent.click(screen.getByRole('button', { name: 'Open in Roles' }))
    expect(useStore.getState().selectedRole).toEqual({ projectPath: '/project', name: 'adversarial-reviewer' })
    expect(useStore.getState().viewMode).toBe('roles')

    // A role the project lacks stays chosen; other kinds have no role.
    rerender(<NodeInspectorPanel {...panelProps('agent_task', { role: 'retired' })} />)
    expect(screen.getByRole('combobox', { name: 'Role' })).toHaveValue('retired')
    expect(screen.getByRole('option', { name: 'retired (not found)' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Open in Roles' })).not.toBeInTheDocument()
    rerender(<NodeInspectorPanel {...panelProps('tool', { role: 'author' })} />)
    expect(screen.queryByRole('combobox', { name: 'Role' })).not.toBeInTheDocument()
    expectLabelsAndReferences()
    useStore.setState({ activeProjectPath: null, viewMode: 'editor' })
  })

  it('lists a step\'s routes and adds one from the keyboard', async () => {
    const user = userEvent.setup()
    const props = panelProps()
    props.selectedNodeRoutes = [{ id: 'e1', name: 'done', label: 'Done', target: 'Ship' }, { id: 'e2', name: 'ready_for_review', label: '', target: 'Review' }]
    props.routeTargets = [{ id: 'node', title: 'Implement' }, { id: 'ship', title: 'Ship' }]
    const { rerender } = render(<NodeInspectorPanel {...props} />)
    const routes = screen.getByRole('region', { name: 'Routes' })
    // Named as the canvas names them, with the decision ID the files use beside the name.
    expect(within(routes).getByRole('button', { name: 'ready for review to Review decision ready_for_review' })).toBeVisible()
    await user.click(within(routes).getByRole('button', { name: 'Done to Ship decision done' }))
    expect(props.onOpenRoute).toHaveBeenCalledWith('e1')

    const target = within(routes).getByRole('combobox', { name: 'New route to' })
    expect(within(target).getAllByRole('option').map((option) => option.textContent))
      .toEqual(['Choose a step…', 'Implement (this step)', 'Ship'])
    const add = within(routes).getByRole('button', { name: 'Add route' })
    expect(add).toBeDisabled()
    await user.selectOptions(target, 'Ship')
    const decision = within(routes).getByRole('textbox', { name: 'Decision ID (optional)' })
    await user.type(decision, 'done')
    expect(decision).toHaveAccessibleDescription('This step already has a done route.')
    expect(add).toBeDisabled()
    await user.clear(decision)
    await user.type(decision, 'retry')
    await user.click(add)
    expect(props.onAddRoute).toHaveBeenCalledWith('ship', 'retry')
    expect(target).toHaveValue('')
    expect(target).toHaveFocus()
    expect(decision).toHaveValue('')
    expectLabelsAndReferences()

    // A start step has its one `next` route; an exit step has none.
    rerender(<NodeInspectorPanel {...panelProps('start')} selectedNodeRoutes={props.selectedNodeRoutes} routeTargets={props.routeTargets} />)
    expect(screen.getByRole('region', { name: 'Routes' })).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Add route' })).not.toBeInTheDocument()
    rerender(<NodeInspectorPanel {...panelProps('exit')} />)
    expect(screen.queryByRole('region', { name: 'Routes' })).not.toBeInTheDocument()
  })

  it('marks route description required only for agent_task and human_gate sources and still shows diagnostics', () => {
    const baseProps: ComponentProps<typeof EdgeInspectorPanel> = {
      selectedEdge: {
        id: 'e-route',
        source: 'step_1',
        target: 'done',
        data: { kind: 'route', decision: 'next', description: '', label: '' },
      },
      selectedEdgeExtensionEntries: [],
      edgeFieldDiagnostics: {},
      isForkEdge: false,
      requiresDescription: false,
      stepTitle: (nodeId) => nodeId,
      targets: [{ id: 'done', title: 'Done' }],
      onOpenStep: vi.fn(),
      onTargetChange: vi.fn(),
      onDelete: vi.fn(),
      onPropertyChange: vi.fn(),
      onExtensionValueChange: vi.fn(),
      onExtensionRemove: vi.fn(),
      onExtensionAdd: vi.fn(),
      renderFieldDiagnostics: vi.fn((_scope, field, diagnostics, testId) => (
        diagnostics[field]?.length ? <div data-testid={testId}>{diagnostics[field].map((entry, index) => <p key={index}>{entry.message}</p>)}</div> : null
      )),
    }
    const { rerender } = render(<EdgeInspectorPanel {...baseProps} />)
    const optionalDesc = screen.getByRole('textbox', { name: 'Description' })
    expect(optionalDesc).not.toHaveAttribute('aria-required')
    expect(optionalDesc.labels?.[0]?.textContent).toBe('Description')

    rerender(
      <EdgeInspectorPanel
        {...baseProps}
        requiresDescription
        edgeFieldDiagnostics={{
          description: [{ rule_id: 'route_description', severity: 'error', message: 'step_1.md: decision \'next\' needs a nonempty description' }],
        }}
      />,
    )
    const requiredDesc = screen.getByRole('textbox', { name: 'Description' })
    expect(requiredDesc).toHaveAttribute('aria-required', 'true')
    expect(requiredDesc.labels?.[0]?.textContent).toBe('Description*')
    expect(screen.getByTestId('edge-field-diagnostics-description')).toHaveTextContent("decision 'next' needs a nonempty description")
  })
})
