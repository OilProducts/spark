import { useStore } from '@/store'
import { flowStepModelDefaults } from '@/state/store-helpers'
import { useInheritedModelSettings } from '@/components/model-chooser/useInheritedModelSettings'
import { useEffect, useId, useRef, useState, type ReactNode } from 'react'
import type { Node } from '@xyflow/react'

import { effectiveModelSettings } from '@/components/model-chooser/modelSelection'
import { ModelChooser } from '@/components/model-chooser/ModelChooser'
import { parseSessionConfig, sessionConfigText } from '@/lib/llmSuggestions'
import { Well } from '@/components/app/well'
import type { DiagnosticEntry } from '@/store'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import { DEFAULT_EXIT_RESULT, NODE_CORE_ATTR_KEYS } from '@/lib/canonicalFlowModel'
import { formatDecisionMap, parseDecisionMap } from '@/lib/flowContracts'
import { setInvalidDraft } from '@/lib/flowPersistence'
import { fetchDefinitions, type DefinitionItem } from '@/features/roles/rolesModel'
import type { NodePropertyValue } from '../Sidebar'
import { AdvancedKeyValueEditor } from './AdvancedKeyValueEditor'
import { ContextKeyListEditor } from './ContextKeyListEditor'
import { InspectorEmptyState, InspectorScaffold } from './InspectorScaffold'

type VisibilityConfig = {
    showPrompt: boolean
    showToolCommand: boolean
    showParallelOptions: boolean
    showManagerOptions: boolean
    showMapOptions?: boolean
    showAdvanced: boolean
    showGeneralAdvanced: boolean
    showLlmSettings: boolean
}

type ExtensionEntry = {
    key: string
    value: string
}

/** A route out of the step: its decision (a fork's `branch` or `join`), label and target step's title. */
type StepRoute = { id: string; name: string; label: string; target: string }

interface NodeInspectorPanelProps {
    selectedNodeId: string | null
    selectedNode?: Node
    visibility: VisibilityConfig
    readsContextDraft: string
    readsContextError: string | null
    writesContextDraft: string
    writesContextError: string | null
    showAdvanced: boolean
    nodeFieldDiagnostics: Record<string, DiagnosticEntry[]>
    selectedNodeExtensionEntries: ExtensionEntry[]
    selectedNodeToolHookPreWarning: string | null
    selectedNodeToolHookPostWarning: string | null
    selectedNodeRoutes: StepRoute[]
    /** The steps a new route can go to, by ID and title. */
    routeTargets: { id: string; title: string }[]
    onOpenRoute: (edgeId: string) => void
    onAddRoute: (target: string, decision: string) => void
    onPropertyChange: (key: string, value: NodePropertyValue) => void
    onOpenGraphChildSettings: () => void
    onReadsContextChange: (value: string) => void
    onWritesContextChange: (value: string) => void
    onSetShowAdvanced: (value: boolean | ((current: boolean) => boolean)) => void
    onNodeExtensionValueChange: (key: string, value: string) => void
    onNodeExtensionRemove: (key: string) => void
    onNodeExtensionAdd: (key: string, value: string) => void
    renderFieldDiagnostics: (
        scope: 'node' | 'edge',
        field: string,
        fieldDiagnostics: Record<string, DiagnosticEntry[]>,
        testId: string,
    ) => ReactNode
}

const isDefaultEnabledBoolean = (value: unknown) => value !== false && value !== 'false'
const NODE_KIND_OPTIONS = [
    { value: 'start', label: 'Start' },
    { value: 'exit', label: 'Exit' },
    { value: 'agent_task', label: 'Agent' },
    { value: 'human_gate', label: 'Human gate' },
    { value: 'switch', label: 'Switch' },
    { value: 'parallel', label: 'Parallel' },
    { value: 'fan_in', label: 'Fan in' },
    { value: 'tool', label: 'Tool' },
    { value: 'subflow', label: 'Subflow' },
    { value: 'map', label: 'Map' },
]

export function NodeInspectorPanel({
    selectedNodeId,
    selectedNode,
    visibility,
    readsContextDraft,
    readsContextError,
    writesContextDraft,
    writesContextError,
    showAdvanced,
    nodeFieldDiagnostics,
    selectedNodeExtensionEntries,
    selectedNodeToolHookPreWarning,
    selectedNodeToolHookPostWarning,
    selectedNodeRoutes,
    routeTargets,
    onOpenRoute,
    onAddRoute,
    onPropertyChange,
    onOpenGraphChildSettings,
    onReadsContextChange,
    onWritesContextChange,
    onSetShowAdvanced,
    onNodeExtensionValueChange,
    onNodeExtensionRemove,
    onNodeExtensionAdd,
    renderFieldDiagnostics,
}: NodeInspectorPanelProps) {
    const id = useId()
    const flowMetadata = useStore((state) => state.flowMetadata)
    const inheritedModel = useInheritedModelSettings()
    const graphModel = flowStepModelDefaults(flowMetadata, inheritedModel)
    const kind = (selectedNode?.data?.kind as string) || 'agent_task'
    const project = useStore((state) => state.activeProjectPath)
    const definitions = useStepDefinitions(kind === 'agent_task' && selectedNodeId ? project : null)
    const profileName = (selectedNode?.data?.model_profile as string) || ''
    const profile = definitions?.find((item) => item.kind === 'model_profile' && item.name === profileName)
    const graphDefaults = {
        provider: graphModel.llm_provider || null, model: graphModel.llm_model || null,
        reasoning_effort: graphModel.reasoning_effort || null, reasoning_summary: graphModel.reasoning_summary || null,
        service_tier: graphModel.service_tier || null, session_config: parseSessionConfig(graphModel.session_config),
    }
    const profileDefaults = profile?.settings && effectiveModelSettings(profile.settings, graphDefaults)
    const isolated = selectedNode?.data?.isolated === true
    const config = (selectedNode?.data?.config && typeof selectedNode.data.config === 'object'
        ? selectedNode.data.config
        : {}) as Record<string, unknown>
    const exitResult = (config.result && typeof config.result === 'object'
        ? config.result
        : DEFAULT_EXIT_RESULT) as { name?: string; outcome?: string }
    const toolAdapter = typeof config.decision_field === 'string' ? 'decision_field' : 'exit_codes'
    return (
        <div className="flex-1 overflow-y-auto p-4">
            <InspectorScaffold
                scopeLabel="Node"
                title="Step settings"
                entityLabel="Step ID"
                entityValue={selectedNodeId || undefined}
            >
                {!selectedNodeId ? (
                    <InspectorEmptyState message="Select a step on the canvas to inspect and edit it." />
                ) : (
                    <div data-testid="node-structured-form" className="space-y-4">
                        <div className="space-y-1.5">
                            <Label htmlFor={`${id}-label`}>Label</Label>
                            <Input
                                id={`${id}-label`}
                                value={(selectedNode?.data?.label as string) || ''}
                                onChange={(event) => onPropertyChange('label', event.target.value)}
                            />
                        </div>

                        <div className="space-y-1.5">
                            <Label htmlFor={`${id}-description`}>Description</Label>
                            <Textarea
                                id={`${id}-description`}
                                value={(selectedNode?.data?.description as string) || ''}
                                onChange={(event) => onPropertyChange('description', event.target.value)}
                                rows={2}
                                className="text-sm"
                                placeholder="What this step is for."
                            />
                        </div>

                        <div className="space-y-1.5">
                            <Label htmlFor={`${id}-node-kind`}>Step type</Label>
                            <NativeSelect
                                id={`${id}-node-kind`}
                                value={(selectedNode?.data?.kind as string) || 'agent_task'}
                                onChange={(event) => onPropertyChange('kind', event.target.value)}
                            >
                                {NODE_KIND_OPTIONS.map((option) => (
                                    <option key={option.value} value={option.value}>
                                        {option.label}
                                    </option>
                                ))}
                            </NativeSelect>
                        </div>

                        {kind === 'agent_task' ? (
                            <>
                                <DefinitionField
                                    kind="role" items={definitions}
                                    value={(selectedNode?.data?.role as string) || ''}
                                    onChange={(role) => onPropertyChange('role', role)}
                                />
                                <DefinitionField
                                    kind="model_profile" items={definitions}
                                    value={profileName}
                                    onChange={(name) => onPropertyChange('model_profile', name)}
                                />
                                {definitions === null && <p role="alert" className="text-xs text-destructive">Could not load project definitions.</p>}
                            </>
                        ) : null}

                        {visibility.showPrompt ? (
                            <div className="flex h-48 flex-col space-y-1.5">
                                <Label htmlFor={`${id}-prompt-instruction`}>{kind === 'human_gate' ? 'Question to ask' : 'Prompt instruction'}</Label>
                                <Textarea
                                    id={`${id}-prompt-instruction`}
                                    aria-describedby={nodeFieldDiagnostics.prompt?.length ? `${id}-prompt-diagnostics` : undefined}
                                    aria-invalid={nodeFieldDiagnostics.prompt?.some((diagnostic) => diagnostic.severity === 'error') || undefined}
                                    value={(selectedNode?.data?.prompt as string) || ''}
                                    onChange={(event) => onPropertyChange('prompt', event.target.value)}
                                    className="flex-1 resize-none font-mono text-sm"
                                    placeholder={kind === 'human_gate' ? 'What should the person decide? Each route out of this step is one answer.' : 'Enter system prompt instructions...'}
                                />
                                {nodeFieldDiagnostics.prompt?.length ? (
                                    <div id={`${id}-prompt-diagnostics`}>
                                        {renderFieldDiagnostics('node', 'prompt', nodeFieldDiagnostics, 'node-field-diagnostics-prompt')}
                                    </div>
                                ) : null}
                            </div>
                        ) : null}

                        {(selectedNode?.data?.shape as string) !== 'Mdiamond' && (selectedNode?.data?.shape as string) !== 'Msquare' ? (
                            <div className="space-y-3">
                                <ContextKeyListEditor
                                    testId="node-reads-context-editor"
                                    title="Reads context"
                                    description={<>Declare the <code>context.*</code> keys this step expects to consume from launch state or earlier steps, and what Spark supplies that it needs, such as <code>parallel.results</code>.</>}
                                    value={readsContextDraft}
                                    error={readsContextError}
                                    onChange={onReadsContextChange}
                                />
                                <ContextKeyListEditor
                                    testId="node-writes-context-editor"
                                    title="Writes context"
                                    description={<>Declare the <code>context.*</code> keys this step is expected to produce for later steps.</>}
                                    value={writesContextDraft}
                                    error={writesContextError}
                                    onChange={onWritesContextChange}
                                />
                            </div>
                        ) : null}

                        {visibility.showToolCommand ? (
                            <div className="space-y-1.5">
                                <Label htmlFor={`${id}-tool-command`}>Tool command</Label>
                                {/* A tool command is a shell script: keep its lines. */}
                                <Textarea
                                    id={`${id}-tool-command`}
                                    value={(selectedNode?.data?.['tool.command'] as string) || ''}
                                    onChange={(event) => onPropertyChange('tool.command', event.target.value)}
                                    className="max-h-96 min-h-24 font-mono text-sm"
                                    spellCheck={false}
                                    placeholder="e.g. cargo test -p spark-cli"
                                />
                            </div>
                        ) : null}

                        {visibility.showParallelOptions ? (
                            <>
                                <div className="flex items-center gap-2">
                                    <Checkbox
                                        id={`${id}-tolerate-branch-errors`}
                                        checked={config.tolerate_branch_execution_errors === true}
                                        onCheckedChange={(checked) => onPropertyChange('config.tolerate_branch_execution_errors', checked === true)}
                                    />
                                    <Label htmlFor={`${id}-tolerate-branch-errors`} className="text-sm font-medium">
                                        Tolerate branch execution errors
                                    </Label>
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-max-parallel`}>Max parallel</Label>
                                    <Input
                                        id={`${id}-max-parallel`}
                                        value={(selectedNode?.data?.max_parallel as number | string | undefined) ?? 4}
                                        onChange={(event) => onPropertyChange('max_parallel', event.target.value)}
                                    />
                                </div>
                            </>
                        ) : null}

                        {kind === 'switch' ? (
                            <>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-switch-on`}>Switch on</Label>
                                    <Input
                                        id={`${id}-switch-on`}
                                        value={typeof config.on === 'string' ? config.on : ''}
                                        onChange={(event) => onPropertyChange('config.on', event.target.value)}
                                        className="font-mono text-sm"
                                        placeholder="context.example.key"
                                    />
                                </div>
                                <DecisionMapEditor
                                    key={`${selectedNodeId}-cases`}
                                    label="Cases"
                                    help={'One `value = decision` per line. Values are JSON scalars: 0 is a number, "0" a string.'}
                                    value={config.cases}
                                    onChange={(map) => onPropertyChange('config.cases', map)}
                                />
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-switch-otherwise`}>Otherwise decision</Label>
                                    <Input
                                        id={`${id}-switch-otherwise`}
                                        value={typeof config.otherwise === 'string' ? config.otherwise : ''}
                                        onChange={(event) => onPropertyChange('config.otherwise', event.target.value)}
                                        className="font-mono text-sm"
                                    />
                                </div>
                            </>
                        ) : null}

                        {kind === 'exit' ? (
                            <>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-exit-result-name`}>Result name</Label>
                                    <Input
                                        id={`${id}-exit-result-name`}
                                        value={exitResult.name ?? ''}
                                        onChange={(event) => onPropertyChange('config.result', { ...exitResult, name: event.target.value })}
                                        className="font-mono text-sm"
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-exit-result-outcome`}>Run outcome</Label>
                                    <NativeSelect
                                        id={`${id}-exit-result-outcome`}
                                        value={exitResult.outcome === 'failure' ? 'failure' : 'success'}
                                        onChange={(event) => onPropertyChange('config.result', { ...exitResult, outcome: event.target.value })}
                                    >
                                        <option value="success">Success</option>
                                        <option value="failure">Failure</option>
                                    </NativeSelect>
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-exit-result-summary`}>Result summary</Label>
                                    <NativeSelect
                                        id={`${id}-exit-result-summary`}
                                        aria-describedby={`${id}-exit-result-summary-help`}
                                        value={config.result_summary === true ? 'true' : config.result_summary === false ? 'false' : ''}
                                        onChange={(event) => {
                                            const next = event.target.value
                                            onPropertyChange(
                                                'config.result_summary',
                                                next === 'true' ? true : next === 'false' ? false : undefined,
                                            )
                                        }}
                                    >
                                        <option value="">Default (on for root runs, off for child runs)</option>
                                        <option value="true">Always summarize</option>
                                        <option value="false">Never summarize</option>
                                    </NativeSelect>
                                    <p id={`${id}-exit-result-summary-help`} className="text-xs text-muted-foreground">
                                        When enabled for a run ending at this exit, an agent reads the run&apos;s records and writes its result.
                                    </p>
                                </div>
                                {config.result_summary !== false ? (
                                    <div className="space-y-1.5">
                                        <Label htmlFor={`${id}-exit-result-summary-prompt`}>Summary instructions</Label>
                                        <Textarea
                                            id={`${id}-exit-result-summary-prompt`}
                                            value={typeof config.result_summary_prompt === 'string' ? config.result_summary_prompt : ''}
                                            onChange={(event) => onPropertyChange('config.result_summary_prompt', event.target.value)}
                                            rows={4}
                                            className="min-h-24 text-sm"
                                            placeholder="Leave empty to use Spark's default summary instructions."
                                        />
                                    </div>
                                ) : null}
                            </>
                        ) : null}

                        {kind === 'tool' ? (
                            <>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-tool-adapter`}>Decision adapter</Label>
                                    <NativeSelect
                                        id={`${id}-tool-adapter`}
                                        value={toolAdapter}
                                        onChange={(event) => {
                                            if (event.target.value === 'decision_field') {
                                                onPropertyChange('config.exit_codes', '')
                                                onPropertyChange('config.decision_field', 'decision')
                                            } else {
                                                onPropertyChange('config.decision_field', '')
                                            }
                                        }}
                                    >
                                        <option value="exit_codes">Exit codes</option>
                                        <option value="decision_field">JSON decision field</option>
                                    </NativeSelect>
                                </div>
                                {toolAdapter === 'decision_field' ? (
                                    <div className="space-y-1.5">
                                        <Label htmlFor={`${id}-tool-decision-field`}>Decision field</Label>
                                        <Input
                                            id={`${id}-tool-decision-field`}
                                            value={config.decision_field as string}
                                            onChange={(event) => onPropertyChange('config.decision_field', event.target.value)}
                                            className="font-mono text-sm"
                                        />
                                    </div>
                                ) : (
                                    <DecisionMapEditor
                                        key={`${selectedNodeId}-exit-codes`}
                                        label="Exit codes"
                                        help="One `exit code = decision` per line."
                                        value={config.exit_codes}
                                        onChange={(map) => onPropertyChange('config.exit_codes', map)}
                                    />
                                )}
                            </>
                        ) : null}

                        {nodeFieldDiagnostics.config?.length
                            ? renderFieldDiagnostics('node', 'config', nodeFieldDiagnostics, 'node-field-diagnostics-config')
                            : null}

                        {visibility.showManagerOptions ? (
                            <>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-child-flow-reference`}>Child flow reference</Label>
                                    <Input
                                        id={`${id}-child-flow-reference`}
                                        aria-describedby={`${id}-child-flow-help`}
                                        value={((selectedNode?.data?.flow_ref as string) || (selectedNode?.data?.['stack.child_flow_ref'] as string)) || ''}
                                        onChange={(event) => onPropertyChange('flow_ref', event.target.value)}
                                        placeholder="child"
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-manager-poll-interval`}>Manager poll interval</Label>
                                    <Input
                                        id={`${id}-manager-poll-interval`}
                                        value={(selectedNode?.data?.['manager.poll_interval'] as string) || ''}
                                        onChange={(event) => onPropertyChange('manager.poll_interval', event.target.value)}
                                        placeholder="25ms"
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-manager-max-cycles`}>Manager max cycles</Label>
                                    <Input
                                        id={`${id}-manager-max-cycles`}
                                        value={(selectedNode?.data?.['manager.max_cycles'] as number | string | undefined) ?? ''}
                                        onChange={(event) => onPropertyChange('manager.max_cycles', event.target.value)}
                                        placeholder="3"
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-manager-stop-condition`}>Manager stop condition</Label>
                                    <Input
                                        id={`${id}-manager-stop-condition`}
                                        value={(selectedNode?.data?.['manager.stop_condition'] as string) || ''}
                                        onChange={(event) => onPropertyChange('manager.stop_condition', event.target.value)}
                                        placeholder='child.outcome == "success"'
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-manager-actions`}>Manager actions</Label>
                                    <Input
                                        id={`${id}-manager-actions`}
                                        value={(selectedNode?.data?.['manager.actions'] as string) || ''}
                                        onChange={(event) => onPropertyChange('manager.actions', event.target.value)}
                                        placeholder="observe,steer"
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-manager-steer-cooldown`}>Manager steer cooldown</Label>
                                    <Input
                                        id={`${id}-manager-steer-cooldown`}
                                        data-testid="node-attr-input-manager.steer_cooldown"
                                        value={(selectedNode?.data?.['manager.steer_cooldown'] as string) || ''}
                                        onChange={(event) => onPropertyChange('manager.steer_cooldown', event.target.value)}
                                        placeholder="2s"
                                    />
                                </div>
                                <div className="flex items-center gap-2">
                                    <Checkbox
                                        id={`${id}-stack-child-autostart`}
                                        data-testid="node-attr-checkbox-stack.child_autostart"
                                        checked={isDefaultEnabledBoolean(selectedNode?.data?.['stack.child_autostart'])}
                                        onCheckedChange={(checked) => onPropertyChange('stack.child_autostart', checked === true)}
                                    />
                                    <Label htmlFor={`${id}-stack-child-autostart`} className="text-sm font-medium">
                                        Start child automatically
                                    </Label>
                                </div>
                                <Well data-testid="manager-child-linkage" className="space-y-2 px-3 py-3">
                                    <div>
                                        <p className="text-sm font-semibold text-foreground">
                                            Child flow linkage
                                        </p>
                                        <p id={`${id}-child-flow-help`} className="mt-1 text-xs text-muted-foreground">
                                            Subflow steps use this step's <code>flow_ref</code> config and optional input map.
                                        </p>
                                    </div>
                                    <div className="space-y-1 text-sm text-foreground">
                                        <p className="break-all"><span className="font-mono">flow_ref</span>: {((selectedNode?.data?.flow_ref as string) || '(unset)')}</p>
                                    </div>
                                    <Button
                                        type="button"
                                        data-testid="manager-open-child-settings"
                                        variant="outline"
                                        size="sm"
                                        onClick={onOpenGraphChildSettings}
                                    >
                                        Open flow settings
                                    </Button>
                                </Well>
                            </>
                        ) : null}

                        {kind === 'subflow' ? (
                            <DecisionMapEditor
                                key={`${selectedNodeId}-results`}
                                label="Child results"
                                help="One `child result name = decision` per line."
                                value={config.results}
                                onChange={(map) => onPropertyChange('config.results', map)}
                            />
                        ) : null}

                        {kind === 'map' || visibility.showMapOptions ? (
                            <>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-map-flow-ref`}>Child flow reference</Label>
                                    <Input
                                        id={`${id}-map-flow-ref`}
                                        value={(typeof config.flow_ref === 'string' ? config.flow_ref : (selectedNode?.data?.flow_ref as string)) || ''}
                                        onChange={(event) => onPropertyChange('flow_ref', event.target.value)}
                                        className="font-mono text-sm"
                                        placeholder="workers/item"
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-map-items-from`}>Items from</Label>
                                    <Input
                                        id={`${id}-map-items-from`}
                                        value={(typeof config.items_from === 'string' ? config.items_from : (selectedNode?.data?.items_from as string)) || ''}
                                        onChange={(event) => onPropertyChange('config.items_from', event.target.value)}
                                        className="font-mono text-sm"
                                        placeholder="context.items"
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-map-outputs-to`}>Outputs to</Label>
                                    <Input
                                        id={`${id}-map-outputs-to`}
                                        value={(typeof config.outputs_to === 'string' ? config.outputs_to : (selectedNode?.data?.outputs_to as string)) || ''}
                                        onChange={(event) => onPropertyChange('config.outputs_to', event.target.value)}
                                        className="font-mono text-sm"
                                        placeholder="context.results"
                                    />
                                </div>
                                <div className="grid grid-cols-2 gap-3">
                                    <div className="space-y-1.5">
                                        <Label htmlFor={`${id}-map-max-parallel`}>Max parallel</Label>
                                        <Input
                                            id={`${id}-map-max-parallel`}
                                            value={
                                                config.max_parallel !== undefined && config.max_parallel !== null
                                                    ? String(config.max_parallel)
                                                    : (selectedNode?.data?.max_parallel as number | string | undefined) ?? ''
                                            }
                                            onChange={(event) => onPropertyChange('config.max_parallel', event.target.value)}
                                            placeholder="4"
                                        />
                                    </div>
                                    <div className="space-y-1.5">
                                        <Label htmlFor={`${id}-map-on-item-failure`}>On item failure</Label>
                                        <NativeSelect
                                            id={`${id}-map-on-item-failure`}
                                            value={(config.on_item_failure ?? selectedNode?.data?.on_item_failure) === 'continue' ? 'continue' : 'fail_fast'}
                                            onChange={(event) => onPropertyChange('config.on_item_failure', event.target.value)}
                                        >
                                            <option value="fail_fast">Fail fast</option>
                                            <option value="continue">Continue</option>
                                        </NativeSelect>
                                    </div>
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-map-id-field`}>ID field</Label>
                                    <Input
                                        id={`${id}-map-id-field`}
                                        value={(typeof config.id_field === 'string' ? config.id_field : (selectedNode?.data?.id_field as string)) || ''}
                                        onChange={(event) => onPropertyChange('config.id_field', event.target.value)}
                                        className="font-mono text-sm"
                                        placeholder="id"
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-map-depends-on-field`}>Depends-on field</Label>
                                    <Input
                                        id={`${id}-map-depends-on-field`}
                                        value={(typeof config.depends_on_field === 'string' ? config.depends_on_field : (selectedNode?.data?.depends_on_field as string)) || ''}
                                        onChange={(event) => onPropertyChange('config.depends_on_field', event.target.value)}
                                        className="font-mono text-sm"
                                        placeholder="depends_on"
                                    />
                                </div>
                                <div className="space-y-1.5">
                                    <Label htmlFor={`${id}-map-execution-field`}>Execution field</Label>
                                    <Input
                                        id={`${id}-map-execution-field`}
                                        value={(typeof config.execution_field === 'string' ? config.execution_field : (selectedNode?.data?.execution_field as string)) || ''}
                                        onChange={(event) => onPropertyChange('config.execution_field', event.target.value)}
                                        className="font-mono text-sm"
                                        placeholder="execution"
                                    />
                                </div>
                                <DecisionMapEditor
                                    key={`${selectedNodeId}-input-map`}
                                    label="Input map"
                                    help="One `context.child_key = source` per line (`item`, `item.<path>`, `index`, `dependency_outputs`, or `context.*`)."
                                    syntaxHint="child_key = source"
                                    value={config.input_map ?? selectedNode?.data?.input_map}
                                    onChange={(map) => onPropertyChange('config.input_map', map)}
                                />
                                <DecisionMapEditor
                                    key={`${selectedNodeId}-output-map`}
                                    label="Output map"
                                    help="One `context.child_key = field` per line."
                                    syntaxHint="child_key = field"
                                    value={config.output_map ?? selectedNode?.data?.output_map}
                                    onChange={(map) => onPropertyChange('config.output_map', map)}
                                />
                            </>
                        ) : null}

                        {kind === 'exit' ? null : (
                            <StepRoutes
                                key={selectedNodeId}
                                kind={kind}
                                stepId={selectedNodeId}
                                mapFailurePolicy={
                                    kind === 'map'
                                        ? ((config.on_item_failure ?? selectedNode?.data?.on_item_failure) === 'continue' ? 'continue' : 'fail_fast')
                                        : undefined
                                }
                                routes={selectedNodeRoutes}
                                targets={routeTargets}
                                onOpenRoute={onOpenRoute}
                                onAddRoute={onAddRoute}
                            />
                        )}

                        {visibility.showAdvanced ? (
                            <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                className="w-full text-xs"
                                onClick={() => onSetShowAdvanced((current) => !current)}
                            >
                                {showAdvanced ? 'Hide advanced' : 'Show advanced'}
                            </Button>
                        ) : null}

                        {visibility.showAdvanced && showAdvanced ? (
                            <div className="space-y-4">
                                {visibility.showGeneralAdvanced ? (
                                    <>
                                        <div className="grid grid-cols-2 gap-3">
                                            <div className="space-y-1.5">
                                                <Label htmlFor={`${id}-max-retries`}>Max retries</Label>
                                                <Input
                                                    id={`${id}-max-retries`}
                                                    value={(selectedNode?.data?.max_retries as number | string | undefined) ?? ''}
                                                    onChange={(event) => onPropertyChange('max_retries', event.target.value)}
                                                />
                                            </div>
                                            <div className="space-y-1.5">
                                                <Label htmlFor={`${id}-timeout`}>Timeout</Label>
                                                <Input
                                                    id={`${id}-timeout`}
                                                    value={(selectedNode?.data?.timeout as string) || ''}
                                                    onChange={(event) => onPropertyChange('timeout', event.target.value)}
                                                    placeholder="900s"
                                                />
                                            </div>
                                        </div>
                                        {visibility.showToolCommand ? (
                                            <>
                                                <div className="space-y-1.5">
                                                    <Label htmlFor={`${id}-pre-hook-override`}>Pre-hook override</Label>
                                                    <Input
                                                        id={`${id}-pre-hook-override`}
                                                        aria-describedby={selectedNodeToolHookPreWarning ? `${id}-pre-hook-warning` : undefined}
                                                        data-testid="node-attr-input-tool.hooks.pre"
                                                        value={(selectedNode?.data?.['tool.hooks.pre'] as string) || ''}
                                                        onChange={(event) => onPropertyChange('tool.hooks.pre', event.target.value)}
                                                        className="font-mono text-sm"
                                                        placeholder="e.g. ./hooks/pre.sh"
                                                    />
                                                    {selectedNodeToolHookPreWarning ? (
                                                        <p id={`${id}-pre-hook-warning`} data-testid="node-attr-warning-tool.hooks.pre" className="text-xs text-warning">
                                                            {selectedNodeToolHookPreWarning}
                                                        </p>
                                                    ) : null}
                                                </div>
                                                <div className="space-y-1.5">
                                                    <Label htmlFor={`${id}-post-hook-override`}>Post-hook override</Label>
                                                    <Input
                                                        id={`${id}-post-hook-override`}
                                                        aria-describedby={selectedNodeToolHookPostWarning ? `${id}-post-hook-warning` : undefined}
                                                        data-testid="node-attr-input-tool.hooks.post"
                                                        value={(selectedNode?.data?.['tool.hooks.post'] as string) || ''}
                                                        onChange={(event) => onPropertyChange('tool.hooks.post', event.target.value)}
                                                        className="font-mono text-sm"
                                                        placeholder="e.g. ./hooks/post.sh"
                                                    />
                                                    {selectedNodeToolHookPostWarning ? (
                                                        <p id={`${id}-post-hook-warning`} data-testid="node-attr-warning-tool.hooks.post" className="text-xs text-warning">
                                                            {selectedNodeToolHookPostWarning}
                                                        </p>
                                                    ) : null}
                                                </div>
                                                <div className="space-y-1.5">
                                                    <Label htmlFor={`${id}-artifact-paths`}>Artifact paths</Label>
                                                    <Input
                                                        id={`${id}-artifact-paths`}
                                                        data-testid="node-attr-input-tool.artifacts.paths"
                                                        value={(selectedNode?.data?.['tool.artifacts.paths'] as string) || ''}
                                                        onChange={(event) => onPropertyChange('tool.artifacts.paths', event.target.value)}
                                                        className="font-mono text-sm"
                                                        placeholder="e.g. dist/**,reports/*.json"
                                                    />
                                                </div>
                                                <div className="space-y-1.5">
                                                    <Label htmlFor={`${id}-stdout-artifact`}>Stdout artifact</Label>
                                                    <Input
                                                        id={`${id}-stdout-artifact`}
                                                        data-testid="node-attr-input-tool.artifacts.stdout"
                                                        value={(selectedNode?.data?.['tool.artifacts.stdout'] as string) || ''}
                                                        onChange={(event) => onPropertyChange('tool.artifacts.stdout', event.target.value)}
                                                        className="font-mono text-sm"
                                                        placeholder="e.g. stdout.txt"
                                                    />
                                                </div>
                                                <div className="space-y-1.5">
                                                    <Label htmlFor={`${id}-stderr-artifact`}>Stderr artifact</Label>
                                                    <Input
                                                        id={`${id}-stderr-artifact`}
                                                        data-testid="node-attr-input-tool.artifacts.stderr"
                                                        value={(selectedNode?.data?.['tool.artifacts.stderr'] as string) || ''}
                                                        onChange={(event) => onPropertyChange('tool.artifacts.stderr', event.target.value)}
                                                        className="font-mono text-sm"
                                                        placeholder="e.g. stderr.txt"
                                                    />
                                                </div>
                                            </>
                                        ) : null}
                                        {selectedNode?.data?.kind === 'agent_task' ? (
                                            <div className="space-y-1.5">
                                                <Label htmlFor={`${id}-session`}>Session</Label>
                                                <Input
                                                    id={`${id}-session`}
                                                    disabled={isolated}
                                                    value={(selectedNode?.data?.session as string) || ''}
                                                    onChange={(event) => onPropertyChange('session', event.target.value)}
                                                    placeholder="Leave empty for a fresh session"
                                                />
                                                <div className="flex items-center gap-2">
                                                    <Checkbox
                                                        id={`${id}-isolated`}
                                                        checked={isolated}
                                                        disabled={Boolean(selectedNode.data.session) && !isolated}
                                                        onCheckedChange={(checked) => onPropertyChange('isolated', checked === true)}
                                                    />
                                                    <Label htmlFor={`${id}-isolated`}>Require a fresh session</Label>
                                                </div>
                                            </div>
                                        ) : null}
                                        <div className="space-y-1.5">
                                            <Label htmlFor={`${id}-class`}>Class</Label>
                                            <Input
                                                id={`${id}-class`}
                                                value={(selectedNode?.data?.class as string) || ''}
                                                onChange={(event) => onPropertyChange('class', event.target.value)}
                                            />
                                        </div>
                                    </>
                                ) : null}

                                {visibility.showLlmSettings ? (
                                    <ModelChooser projectPath={null}
                                        inheritLabel={profileName ? `Profile · ${profile?.title || profileName}` : 'Graph default'}
                                        inherited={profileName ? profileDefaults : graphDefaults}
                                        value={{ provider: (selectedNode?.data?.llm_provider as string) || null,
                                            model: (selectedNode?.data?.llm_model as string) || null,
                                            reasoning_effort: (selectedNode?.data?.reasoning_effort as string) || null, reasoning_summary: (selectedNode?.data?.reasoning_summary as string) || null, service_tier: (selectedNode?.data?.service_tier as string) || null, session_config: parseSessionConfig(selectedNode?.data?.session_config) }}
                                        onChange={(value) => {
                                            onPropertyChange('llm_provider', value.provider || '')
                                            onPropertyChange('llm_model', value.model || '')
                                            onPropertyChange('reasoning_effort', value.reasoning_effort || '')
                        onPropertyChange('reasoning_summary', value.reasoning_summary == null ? '' : String(value.reasoning_summary))
                        onPropertyChange('service_tier', value.service_tier == null ? '' : String(value.service_tier))
                        onPropertyChange('session_config', sessionConfigText(value.session_config))

                                        }} />
                                ) : null}

                            </div>
                        ) : null}

                        <AdvancedKeyValueEditor
                            testIdPrefix="node"
                            entries={selectedNodeExtensionEntries}
                            onValueChange={onNodeExtensionValueChange}
                            onRemove={onNodeExtensionRemove}
                            onAdd={onNodeExtensionAdd}
                            reservedKeys={NODE_CORE_ATTR_KEYS}
                        />
                    </div>
                )}
            </InspectorScaffold>
        </div>
    )
}

// Edits a `key = decision` map as text. The draft is local so a line being
// typed is not lost; the node config changes only while the whole draft is
// valid, and an invalid draft blocks saving until it is fixed.
function DecisionMapEditor({
    label,
    help,
    syntaxHint = 'key = decision',
    value,
    onChange,
}: {
    label: string
    help: string
    syntaxHint?: string
    value: unknown
    onChange: (map: Record<string, string>) => void
}) {
    const id = useId()
    const [draft, setDraft] = useState(() => formatDecisionMap(value))
    // Undo can change the map from outside; the draft follows it then.
    const shown = formatDecisionMap(value)
    const [lastShown, setLastShown] = useState(shown)
    if (shown !== lastShown) {
        setLastShown(shown)
        if (shown !== formatDecisionMap(parseDecisionMap(draft, syntaxHint).map)) setDraft(shown)
    }
    const errors = parseDecisionMap(draft, syntaxHint).errors
    const error = errors.length > 0 ? `${label}: ${errors.join(' ')}` : null
    useEffect(() => {
        setInvalidDraft(id, error)
        return () => setInvalidDraft(id, null)
    }, [id, error])
    return (
        <div className="space-y-1.5">
            <Label htmlFor={`${id}-map`}>{label}</Label>
            <Textarea
                id={`${id}-map`}
                aria-describedby={error ? `${id}-help ${id}-error` : `${id}-help`}
                aria-invalid={error ? true : undefined}
                value={draft}
                onChange={(event) => {
                    setDraft(event.target.value)
                    const parsed = parseDecisionMap(event.target.value, syntaxHint)
                    if (parsed.errors.length === 0) onChange(parsed.map)
                }}
                rows={3}
                className="font-mono text-sm"
            />
            <p id={`${id}-help`} className="text-xs text-muted-foreground">{help}</p>
            {error ? (
                <p id={`${id}-error`} role="alert" className="text-xs text-destructive">
                    {errors.join(' ')} Not saved until fixed.
                </p>
            ) : null}
        </div>
    )
}

function useStepDefinitions(projectPath: string | null) {
    const [loaded, setLoaded] = useState<{ projectPath: string; items: DefinitionItem[] | null }>()
    useEffect(() => {
        if (!projectPath) return
        let current = true
        fetchDefinitions(projectPath).then(
            (list) => { if (current) setLoaded({ projectPath, items: list.items }) },
            () => { if (current) setLoaded({ projectPath, items: null }) },
        )
        return () => { current = false }
    }, [projectPath])
    return loaded?.projectPath === projectPath ? loaded.items : undefined
}

// Keep missing references selected so merely opening a step cannot clear them.
function DefinitionField({ kind, items, value, onChange }: {
    kind: 'role' | 'model_profile'
    items: DefinitionItem[] | null | undefined
    value: string
    onChange: (name: string) => void
}) {
    const id = useId()
    const projectPath = useStore((state) => state.activeProjectPath)
    const choices = items?.filter((item) => item.kind === kind)
    const selected = choices?.find((item) => item.name === value)
    const openRole = () => {
        const state = useStore.getState()
        state.setSelectedRole({ projectPath: projectPath!, name: value })
        state.setViewMode('roles')
    }
    return (
        <div className="space-y-1.5">
            <Label htmlFor={id}>{kind === 'role' ? 'Role' : 'Model profile'}</Label>
            <NativeSelect id={id} value={value} onChange={(event) => onChange(event.target.value)}>
                <option value="">None</option>
                {choices?.map((item) => <option key={item.name} value={item.name} disabled={!!item.error}>
                    {item.title || item.name}{item.error ? ' (invalid)' : ''}
                </option>)}
                {value && !selected ? <option value={value}>{choices ? `${value} (not found)` : value}</option> : null}
            </NativeSelect>
            {selected?.error && <p role="alert" className="text-xs text-destructive">{selected.error}</p>}
            {kind === 'model_profile' && selected && !selected.error && (
                <p className="text-xs text-muted-foreground break-words">
                    {selected.layer.split('_')[0]} · {selected.path}
                    {selected.description && <span className="block">{selected.description}</span>}
                </p>
            )}
            {kind === 'role' && value && projectPath && (selected || !choices) ? (
                <Button type="button" variant="link" className="h-auto p-0 text-xs" onClick={openRole}>
                    Open in Roles
                </Button>
            ) : null}
        </div>
    )
}

// The step's routes, each opening its settings, and a keyboard way to add one: the same route
// a drag on the canvas adds. A fork's connections are its branches and its join instead.
function StepRoutes({
    kind,
    stepId,
    mapFailurePolicy,
    routes,
    targets,
    onOpenRoute,
    onAddRoute,
}: {
    kind: string
    stepId: string
    mapFailurePolicy?: 'fail_fast' | 'continue'
    routes: StepRoute[]
    targets: { id: string; title: string }[]
    onOpenRoute: (edgeId: string) => void
    onAddRoute: (target: string, decision: string) => void
}) {
    const id = useId()
    const [target, setTarget] = useState('')
    const [decision, setDecision] = useState('')
    const targetRef = useRef<HTMLSelectElement>(null)
    const isFork = kind === 'parallel'
    const isMap = kind === 'map'
    const mapDecisions: readonly string[] = mapFailurePolicy === 'continue'
        ? ['done', 'empty', 'partial', 'failed']
        : ['done', 'empty', 'failed']
    // Start and fan-in steps have exactly one route, `next`.
    const single = kind === 'start' || kind === 'fan_in'
    const selectedDecision = isMap && decision && !mapDecisions.includes(decision) ? '' : decision
    const key = isFork || single ? '' : selectedDecision.trim()
    const duplicate = key !== '' && routes.some((route) => route.name === key)
    const add = () => {
        onAddRoute(target, key)
        setTarget('')
        setDecision('')
        targetRef.current?.focus()
    }
    return (
        <section aria-labelledby={`${id}-title`} data-testid="node-routes" className="space-y-2 rounded-xl bg-muted p-3">
            <h3 id={`${id}-title`} className="text-sm font-semibold text-foreground">{isFork ? 'Branches' : 'Routes'}</h3>
            {isFork ? <p className="text-xs text-muted-foreground">Open a branch to make it the join.</p> : null}
            {isMap ? (
                <p className="text-xs text-muted-foreground">
                    Allowed decisions: <code>done</code> (required), <code>empty</code>, {mapFailurePolicy === 'continue' ? <><code>partial</code>, </> : null}<code>failed</code>.
                </p>
            ) : null}
            {routes.length === 0 ? (
                <p className="text-xs text-muted-foreground">{isFork ? 'No branches yet.' : 'No routes yet.'}</p>
            ) : (
                <ul className="space-y-1">
                    {routes.map((route) => {
                        // Named as the canvas names it, with its decision ID beside it for the files.
                        const shown = route.label || route.name.replace(/_/g, ' ')
                        return (
                            <li key={route.id}>
                                <Button
                                    type="button"
                                    variant="link"
                                    className="block h-auto whitespace-normal p-0 text-left font-normal"
                                    onClick={() => onOpenRoute(route.id)}
                                >
                                    {shown}
                                    {' '}<span aria-hidden="true">→</span><span className="sr-only">to</span>{' '}
                                    {route.target}
                                    {shown === route.name ? null : <>{' '}<span className="ml-1 font-mono text-xs text-muted-foreground"><span className="sr-only">decision</span>{' '}{route.name}</span></>}
                                </Button>
                            </li>
                        )
                    })}
                </ul>
            )}
            {single && routes.length > 0 ? null : (
                <>
                    <div className="space-y-1.5">
                        <Label htmlFor={`${id}-target`}>{isFork ? 'New branch to' : 'New route to'}</Label>
                        <NativeSelect ref={targetRef} id={`${id}-target`} value={target} onChange={(event) => setTarget(event.target.value)}>
                            <option value="">Choose a step…</option>
                            {targets.map((step) => (
                                <option key={step.id} value={step.id}>
                                    {step.id === stepId ? `${step.title} (this step)` : step.title}
                                </option>
                            ))}
                        </NativeSelect>
                    </div>
                    {isFork || single ? null : isMap ? (
                        <div className="space-y-1.5">
                            <Label htmlFor={`${id}-decision`}>Decision ID</Label>
                            <NativeSelect
                                id={`${id}-decision`}
                                aria-describedby={duplicate ? `${id}-duplicate` : undefined}
                                aria-invalid={duplicate || undefined}
                                value={selectedDecision}
                                onChange={(event) => setDecision(event.target.value)}
                            >
                                <option value="">Auto (first unused)</option>
                                {mapDecisions.map((option) => (
                                    <option key={option} value={option}>
                                        {option}
                                    </option>
                                ))}
                            </NativeSelect>
                            {duplicate ? (
                                <p id={`${id}-duplicate`} className="text-xs text-warning">This step already has a {key} route.</p>
                            ) : null}
                        </div>
                    ) : (
                        <div className="space-y-1.5">
                            <Label htmlFor={`${id}-decision`}>Decision ID (optional)</Label>
                            <Input
                                id={`${id}-decision`}
                                aria-describedby={duplicate ? `${id}-duplicate` : undefined}
                                aria-invalid={duplicate || undefined}
                                value={selectedDecision}
                                onChange={(event) => setDecision(event.target.value)}
                                className="font-mono text-sm"
                                placeholder="next"
                            />
                            {duplicate ? (
                                <p id={`${id}-duplicate`} className="text-xs text-warning">This step already has a {key} route.</p>
                            ) : null}
                        </div>
                    )}
                    <Button type="button" variant="outline" size="sm" disabled={!target || duplicate} onClick={add}>
                        {isFork ? 'Add branch' : 'Add route'}
                    </Button>
                </>
            )}
        </section>
    )
}
