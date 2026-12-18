import { useEffect, useRef, useState, type ReactNode } from 'react'
import { orderProjects, projectLabel } from '@/features/projects/model/projectChoices'
import { useStore } from '@/store'
import { useActiveEnvironment } from '@/lib/activeEnvironment'
import { cn } from '@/lib/utils'

import { SegmentedControl } from '@/components/app/segmented-control'
import { Well } from '@/components/app/well'
import { Field, FieldDescription, FieldError, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import { LaunchInputsForm, groupFlows, useFlowSummaries, useOwnFlows } from '@/features/launch'
import type { WorkspaceFlowResponse } from '@/lib/api/flowsApi'
import type { LaunchInputDefinition } from '@/lib/flowContracts'
import { useProjectConversations, type ProjectConversations } from '../hooks/useTriggerEditor'
import {
    INTERVAL_UNITS,
    SHARED_WEBHOOK_ENDPOINT,
    WEEKDAYS,
    browserTimeZone,
    firstIntervalRunHint,
    intervalSeconds,
    isLegacyActionMode,
    triggerLaunchInputErrors,
    type TriggerFieldErrors,
    type TriggerFormState,
    type TriggerSourceType,
} from '../model/triggerForm'

/** A project's flows, and which of them are its own rather than bundled with Spark (null while unknown). */
type ProjectFlows = { status: 'loading' | 'ready' | 'error'; flows: WorkspaceFlowResponse[]; own: ReadonlySet<string> | null; name: string }

/** A label, the control, then its hint and error, which the control names with `describedBy`. */
function TriggerField({
    label,
    htmlFor,
    hint,
    error,
    className,
    children,
}: {
    label: string
    htmlFor: string
    hint?: ReactNode
    error?: string
    className?: string
    children: ReactNode
}) {
    return (
        // content-start: a hint or error in one cell must not shift labels in the next.
        <Field className={cn('content-start', className)}>
            <FieldLabel htmlFor={htmlFor}>{label}</FieldLabel>
            {children}
            {hint ? <FieldDescription id={`${htmlFor}-hint`} className="text-xs">{hint}</FieldDescription> : null}
            {error ? <FieldError id={`${htmlFor}-error`}>{error}</FieldError> : null}
        </Field>
    )
}

const describedBy = (id: string, error?: string, hint?: ReactNode) => ({
    'aria-invalid': error ? true : undefined,
    'aria-describedby': [hint ? `${id}-hint` : '', error ? `${id}-error` : ''].join(' ').trim() || undefined,
})

/**
 * The project's flows by title, keeping a saved flow that is not among them.
 * If the list cannot load, the flow is typed by name instead.
 */
function FlowSelect({
    id,
    label,
    value,
    onChange,
    project,
    emptyLabel,
    hint,
    error,
    disabled,
}: {
    id: string
    label: string
    value: string
    onChange: (value: string) => void
    project: ProjectFlows
    emptyLabel: string
    hint: string
    error?: string
    disabled?: boolean
}) {
    const flow = project.flows.find((entry) => entry.name === value)
    // As in Run a flow: the project's own flows first, then Spark's bundled flows by folder.
    const { own, folders } = groupFlows(project.flows, '', project.own)
    const option = (entry: WorkspaceFlowResponse) => (
        <option key={entry.name} value={entry.name} title={entry.description || undefined}>{entry.title}</option>
    )
    const missing = Boolean(value) && project.status === 'ready' && !flow
    const note = missing
        ? <span className="text-destructive">This flow isn't in the project. Choose another.</span>
        : value ? <span className="font-mono">{value}</span> : hint
    return (
        <TriggerField label={label} htmlFor={id} hint={note} error={error} className="text-sm">
            {project.status === 'error' ? (
                <Input id={id} value={value} disabled={disabled} onChange={(event) => onChange(event.target.value)} className="font-mono text-sm" {...describedBy(id, error, note)} />
            ) : (
                <NativeSelect id={id} value={value} disabled={disabled} onChange={(event) => onChange(event.target.value)} className="text-sm" {...describedBy(id, error, note)}>
                    <option value="">{project.status === 'loading' ? 'Loading flows…' : emptyLabel}</option>
                    {value && !flow ? <option value={value}>{missing ? `${value} (not found)` : value}</option> : null}
                    {own.length > 0 ? <optgroup label={`${project.name}'s flows`}>{own.map(option)}</optgroup> : null}
                    {folders.map((group) => (
                        <optgroup key={group.label} label={project.own ? `Bundled with Spark: ${group.label}` : group.label}>{group.items.map(option)}</optgroup>
                    ))}
                </NativeSelect>
            )}
        </TriggerField>
    )
}

function legacyActionOptionLabel(mode: string): string {
    if (mode === 'mission') return 'Mission (retired — choose a new target)'
    if (mode === 'role') return 'Standing role (retired — choose a new target)'
    return `${mode} (retired — choose a new target)`
}

function legacyActionSummary(mode: string, target: string, protectedTrigger: boolean): string {
    const retired = mode === 'mission'
        ? target ? `Mission "${target}" is retired.` : 'Mission actions are retired.'
        : mode === 'role'
            ? target ? `Standing role "${target}" is retired.` : 'Standing role actions are retired.'
            : `Action type "${mode}" is retired.`
    return protectedTrigger
        ? `${retired} Update this system trigger's shared definition to rebind it to a flow or chat.`
        : `${retired} Choose "Start a flow" or "Deliver to a chat" under Action, pick a target, turn on Enabled, and save to rebind.`
}

/** Ordinary chats in the trigger's project, keeping a saved binding that isn't among them. */
function ConversationSelect({
    id,
    value,
    onChange,
    conversations,
    unboundEdit,
    error,
    disabled,
}: {
    id: string
    value: string
    onChange: (value: string) => void
    conversations: ProjectConversations
    unboundEdit: boolean
    error?: string
    disabled?: boolean
}) {
    const selected = conversations.chats.find((chat) => chat.conversation_id === value)
    const missing = Boolean(value) && conversations.status === 'ready' && !selected
    const note = missing
        ? <span className="text-destructive">This chat isn't available in this project. Choose another.</span>
        : unboundEdit && !value
            ? 'Unbound on this machine. Choose a chat in this project to activate.'
            : 'Ordinary chats in this project; stored locally on this machine.'
    const emptyLabel = conversations.status === 'loading'
        ? 'Loading chats…'
        : conversations.status === 'error'
            ? 'Unable to load chats'
            : conversations.chats.length
                ? 'Choose a chat'
                : 'No chats in this project'
    return (
        <TriggerField label="Chat" htmlFor={id} hint={note} error={error} className="text-sm">
            <NativeSelect id={id} value={value} disabled={disabled} onChange={(event) => onChange(event.target.value)} className="text-sm" {...describedBy(id, error, note)}>
                <option value="">{emptyLabel}</option>
                {value && !selected ? <option value={value}>{missing ? `${value} (not found)` : value}</option> : null}
                {conversations.chats.map((chat) => (
                    <option key={chat.conversation_id} value={chat.conversation_id}>
                        {chat.conversation_handle ? `${chat.title} (${chat.conversation_handle})` : chat.title}
                    </option>
                ))}
            </NativeSelect>
            {conversations.error ? <p role="alert" className="text-xs text-destructive">{conversations.error}</p> : null}
        </TriggerField>
    )
}

/** A count and a unit, kept in the form as entered; saved as seconds. */
function IntervalField({
    id,
    label,
    value,
    unit,
    onChange,
    error,
    hint,
    disabled,
}: {
    id: string
    label: string
    value: string
    unit: number
    onChange: (value: string, unit: number) => void
    error?: string
    hint?: string
    disabled: boolean
}) {
    return (
        <TriggerField label={label} htmlFor={id} hint={hint} error={error} className="text-sm">
            <div className="flex gap-2">
                <Input
                    id={id}
                    type="number"
                    min={1}
                    step="any"
                    inputMode="decimal"
                    value={value}
                    onChange={(event) => onChange(event.target.value, unit)}
                    disabled={disabled}
                    className="w-24 shrink-0 text-sm"
                    {...describedBy(id, error, hint)}
                />
                <NativeSelect aria-label={`${label} unit`} value={unit} onChange={(event) => onChange(value, Number(event.target.value))} disabled={disabled} className="text-sm">
                    {INTERVAL_UNITS.map((entry) => <option key={entry.seconds} value={entry.seconds}>{entry.label}</option>)}
                </NativeSelect>
            </div>
        </TriggerField>
    )
}

/**
 * Where another service sends a webhook trigger's POST request, then `then`: a linked environment's own webhook
 * endpoint, called directly, since this Spark's proxy to it serves only this machine. Once its link is gone, as when
 * another tab removed it, where that is isn't known here.
 */
export function WebhookDestination({ then }: { then: string }) {
    const { activeEnvironmentId, links } = useActiveEnvironment()
    const link = links.find((entry) => entry.environment_id === activeEnvironmentId)
    return (
        <span data-testid="trigger-webhook-destination">
            {activeEnvironmentId === null ? (
                <>Another service starts this trigger by sending a POST request with a JSON body to <code>{SHARED_WEBHOOK_ENDPOINT}</code>{then}</>
            ) : link ? (
                <>
                    This trigger runs on {link.label || activeEnvironmentId}. Another service starts it by sending a POST request with a
                    JSON body directly to <code>{`${link.origin}${SHARED_WEBHOOK_ENDPOINT}`}</code>, not through this Spark{then}
                </>
            ) : (
                <>This trigger runs on {activeEnvironmentId}, which this Spark is no longer linked to, so its webhook address is unavailable.</>
            )}
        </span>
    )
}

export function TriggerEditor({
    form,
    onChange,
    mode,
    protectedTrigger,
    errors,
    flowInputs = null,
}: {
    form: TriggerFormState
    onChange: (value: TriggerFormState) => void
    mode: 'create' | 'edit'
    protectedTrigger: boolean
    errors: TriggerFieldErrors
    /** The chosen flow's launch inputs; null while unknown. */
    flowInputs?: LaunchInputDefinition[] | null
}) {
    const [launchInputsCollapsed, setLaunchInputsCollapsed] = useState(false)
    const projectRegistry = useStore((state) => state.projectRegistry)
    const conversations = useProjectConversations(form.actionMode === 'conversation', form.projectPath)
    const summaries = useFlowSummaries(form.projectPath || null)
    const ownFlows = useOwnFlows(form.projectPath || null)
    const projectName = projectLabel(projectRegistry, form.projectPath)
    const projectFlows: ProjectFlows = !summaries ? { status: 'loading', flows: [], own: null, name: projectName }
        : summaries.error ? { status: 'error', flows: [], own: null, name: projectName }
        : { status: 'ready', flows: summaries.flows, own: ownFlows, name: projectName }
    // When a refused save first shows errors, move to the first field to fix.
    const rootRef = useRef<HTMLDivElement>(null)
    const hasErrors = Object.keys(errors).length > 0
    useEffect(() => {
        if (hasErrors) rootRef.current?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus()
    }, [hasErrors])
    const sourceTypeDisabled = protectedTrigger || mode === 'edit'
    const sourceConfigurationDisabled = protectedTrigger
    const fieldId = (key: keyof TriggerFormState) => `${mode}-trigger-${key}`
    const text = (key: keyof TriggerFormState, hint?: ReactNode) => ({
        id: fieldId(key),
        value: String(form[key]),
        onChange: (event: { target: { value: string } }) => onChange({ ...form, [key]: event.target.value }),
        ...describedBy(fieldId(key), errors[key], hint),
    })
    const field = (key: keyof TriggerFormState, label: string, hint?: ReactNode) => ({
        label,
        htmlFor: fieldId(key),
        hint,
        error: errors[key],
    })

    const daysId = fieldId('scheduleWeekdays')
    // Said, not converted: a saved trigger keeps the zone its time was set in.
    const yourZone = `In your time zone, ${browserTimeZone()}.`
    const timeHint = form.scheduleTimezone === browserTimeZone() ? yourZone : `In ${form.scheduleTimezone}, not your time zone.`
    const itemsHint = 'Where the list is in the response, such as items or data.results.'
    const itemIdHint = 'What identifies each item, such as id. Each new one starts the action.'
    const headersHint = <>A JSON object, such as <code>{'{"Authorization": "Bearer …"}'}</code>.</>
    const statusesHint = 'completed, failed or validation_error, separated by commas. Leave empty for any.'
    // Editing: the status card shows the next run instead.
    const scheduleSeconds = intervalSeconds(form.scheduleInterval, form.scheduleIntervalUnit)
    const intervalHint = mode === 'create' && scheduleSeconds ? firstIntervalRunHint(scheduleSeconds) : undefined
    const contextHint = <>Values the flow can read when this trigger starts it, written as JSON, such as <code>{'{"branch": "main"}'}</code>.</>
    const conversationMessageHint = 'Optional note delivered when this trigger fires; stored locally on this machine.'
    const legacyAction = isLegacyActionMode(form.actionMode)

    return (
        // One two-column grid for every field; selects fill their cell like inputs.
        <div ref={rootRef} className="grid gap-4 sm:grid-cols-2 [&_[data-slot=native-select-wrapper]]:w-full">
                <TriggerField {...field('name', 'Name')} className="text-sm">
                    <Input {...text('name')} className="text-sm" />
                </TriggerField>
                {/* A trigger belongs to a project: chosen on create, fixed after. */}
                <TriggerField label="Project" htmlFor={fieldId('projectPath')} className="text-sm">
                    <NativeSelect
                        id={fieldId('projectPath')}
                        value={form.projectPath}
                        onChange={(event) => onChange({ ...form, projectPath: event.target.value, conversationId: '' })}
                        disabled={mode === 'edit'}
                        className="text-sm"
                    >
                        {mode === 'edit' && !projectRegistry[form.projectPath] ? (
                            <option value={form.projectPath}>{form.projectPath}</option>
                        ) : null}
                        {orderProjects(projectRegistry).map((project) => (
                            <option key={project.directoryPath} value={project.directoryPath}>
                                {projectLabel(projectRegistry, project.directoryPath)}
                            </option>
                        ))}
                    </NativeSelect>
                </TriggerField>
                <TriggerField {...field('actionMode', 'Action')} className="text-sm">
                    <NativeSelect
                        id={fieldId('actionMode')}
                        value={form.actionMode}
                        disabled={protectedTrigger}
                        onChange={(event) => onChange({ ...form, actionMode: event.target.value })}
                        className="text-sm"
                        {...describedBy(fieldId('actionMode'), errors.actionMode)}
                    >
                        {legacyAction ? (
                            <option value={form.actionMode} disabled>{legacyActionOptionLabel(form.actionMode)}</option>
                        ) : null}
                        <option value="static">Start a flow</option>
                        <option value="conversation">Deliver to a chat</option>
                    </NativeSelect>
                </TriggerField>
                {legacyAction ? (
                    <TriggerField label="Target" htmlFor={fieldId('actionMode')} className="text-sm">
                        <Well data-testid="trigger-legacy-action" className="p-2.5 text-xs text-muted-foreground">
                            {legacyActionSummary(form.actionMode, form.legacyTarget, protectedTrigger)}
                        </Well>
                    </TriggerField>
                ) : form.actionMode === 'conversation' ? (
                    <ConversationSelect
                        id={fieldId('conversationId')}
                        value={form.conversationId}
                        onChange={(conversationId) => onChange({ ...form, conversationId })}
                        conversations={conversations}
                        unboundEdit={mode === 'edit'}
                        error={errors.conversationId}
                        disabled={protectedTrigger}
                    />
                ) : (
                    <FlowSelect
                        id={fieldId('flowName')}
                        label="Flow to start"
                        value={form.flowName}
                        onChange={(flowName) => onChange({ ...form, flowName })}
                        project={projectFlows}
                        emptyLabel="Choose a flow"
                        hint="Flows this project can run."
                        error={errors.flowName}
                    />
                )}
                <TriggerField label="Starts when" htmlFor={fieldId('sourceType')} className="text-sm">
                    <NativeSelect
                        id={fieldId('sourceType')}
                        value={form.sourceType}
                        onChange={(event) => onChange({ ...form, sourceType: event.target.value as TriggerSourceType })}
                        disabled={sourceTypeDisabled}
                        className="text-sm"
                    >
                        <option value="schedule">On a schedule</option>
                        <option value="poll">A web address has new items</option>
                        <option value="webhook">Another service calls a webhook</option>
                        <option value="flow_event">A flow run finishes</option>
                    </NativeSelect>
                </TriggerField>

            {form.sourceType === 'schedule' ? (
                <>
                    <TriggerField label="Repeats" htmlFor={fieldId('scheduleKind')} className="text-sm">
                        <NativeSelect
                            id={fieldId('scheduleKind')}
                            value={form.scheduleKind}
                            onChange={(event) => onChange({ ...form, scheduleKind: event.target.value as 'once' | 'interval' | 'weekly' })}
                            disabled={sourceConfigurationDisabled}
                            className="text-sm"
                        >
                            <option value="interval">At a set interval</option>
                            <option value="once">Once</option>
                            <option value="weekly">Weekly</option>
                        </NativeSelect>
                    </TriggerField>
                    {form.scheduleKind === 'interval' ? (
                        <IntervalField
                            id={fieldId('scheduleInterval')}
                            label="Every"
                            value={form.scheduleInterval}
                            unit={form.scheduleIntervalUnit}
                            onChange={(scheduleInterval, scheduleIntervalUnit) => onChange({ ...form, scheduleInterval, scheduleIntervalUnit })}
                            error={errors.scheduleInterval}
                            hint={intervalHint}
                            disabled={sourceConfigurationDisabled}
                        />
                    ) : null}
                    {form.scheduleKind === 'once' ? (
                        <TriggerField {...field('scheduleRunAt', 'Run at', yourZone)} className="text-sm">
                            <Input {...text('scheduleRunAt', yourZone)} type="datetime-local" disabled={sourceConfigurationDisabled} className="text-sm" />
                        </TriggerField>
                    ) : null}
                    {form.scheduleKind === 'weekly' ? (
                        <>
                            <Field className="content-start text-sm">
                                <FieldLabel id={`${daysId}-label`}>Days</FieldLabel>
                                {/* Focusable, so a refused save can move to it. */}
                                <SegmentedControl
                                    id={daysId}
                                    tabIndex={-1}
                                    aria-labelledby={`${daysId}-label`}
                                    {...describedBy(daysId, errors.scheduleWeekdays, true)}
                                    options={WEEKDAYS.map((day) => {
                                        const pressed = form.scheduleWeekdays.includes(day.key)
                                        // Kept in week order, as the server stores them.
                                        const next = WEEKDAYS.map((entry) => entry.key).filter((key) => (key === day.key ? !pressed : form.scheduleWeekdays.includes(key)))
                                        return {
                                            key: day.key,
                                            label: day.label,
                                            'aria-label': day.name,
                                            pressed,
                                            disabled: sourceConfigurationDisabled,
                                            onPress: () => onChange({ ...form, scheduleWeekdays: next }),
                                        }
                                    })}
                                />
                                <FieldDescription id={`${daysId}-hint`} className="text-xs">Pick one or more.</FieldDescription>
                                {errors.scheduleWeekdays ? <FieldError id={`${daysId}-error`}>{errors.scheduleWeekdays}</FieldError> : null}
                            </Field>
                            <TriggerField {...field('scheduleTime', 'Time', timeHint)} className="text-sm">
                                <Input {...text('scheduleTime', timeHint)} type="time" disabled={sourceConfigurationDisabled} className="text-sm" />
                            </TriggerField>
                        </>
                    ) : null}
                </>
            ) : null}

            {form.sourceType === 'poll' ? (
                <>
                    <TriggerField {...field('pollUrl', 'Web address to check')} className="text-sm">
                        <Input {...text('pollUrl')} type="url" disabled={sourceConfigurationDisabled} className="text-sm font-mono" />
                    </TriggerField>
                    <IntervalField
                        id={fieldId('pollInterval')}
                        label="Check every"
                        value={form.pollInterval}
                        unit={form.pollIntervalUnit}
                        onChange={(pollInterval, pollIntervalUnit) => onChange({ ...form, pollInterval, pollIntervalUnit })}
                        error={errors.pollInterval}
                        disabled={sourceConfigurationDisabled}
                    />
                    <TriggerField {...field('pollItemsPath', 'List of items', itemsHint)} className="text-sm">
                        <Input {...text('pollItemsPath', itemsHint)} disabled={sourceConfigurationDisabled} className="text-sm font-mono" />
                    </TriggerField>
                    <TriggerField {...field('pollItemIdPath', 'Item ID', itemIdHint)} className="text-sm">
                        <Input {...text('pollItemIdPath', itemIdHint)} disabled={sourceConfigurationDisabled} className="text-sm font-mono" />
                    </TriggerField>
                    <TriggerField {...field('pollHeadersText', 'Request headers (optional)', headersHint)} className="text-sm sm:col-span-2">
                        <Textarea {...text('pollHeadersText', headersHint)} disabled={sourceConfigurationDisabled} className="min-h-20 font-mono text-sm" />
                    </TriggerField>
                </>
            ) : null}

            {form.sourceType === 'flow_event' ? (
                <>
                    <FlowSelect
                        id={fieldId('flowEventFlowName')}
                        label="Watched flow"
                        value={form.flowEventFlowName}
                        onChange={(flowEventFlowName) => onChange({ ...form, flowEventFlowName })}
                        project={projectFlows}
                        emptyLabel="Any flow"
                        hint="Runs of any flow in this project."
                        disabled={sourceConfigurationDisabled}
                    />
                    <TriggerField {...field('flowEventStatuses', 'When the run ends as', statusesHint)} className="text-sm">
                        <Input {...text('flowEventStatuses', statusesHint)} disabled={sourceConfigurationDisabled} className="text-sm" placeholder="completed,failed" />
                    </TriggerField>
                </>
            ) : null}

            {form.sourceType === 'webhook' ? (
                <Well className="p-3 text-sm text-muted-foreground sm:col-span-2">
                    <WebhookDestination then=", with a key and secret that Spark creates for it." />
                </Well>
            ) : null}

            {form.actionMode === 'static' && !protectedTrigger && flowInputs?.length ? (
                <div className="sm:col-span-2">
                    <LaunchInputsForm
                        title="What each run needs"
                        flowName={`${mode}-trigger-${form.flowName}`}
                        parsedLaunchInputs={{ entries: flowInputs, error: null }}
                        launchInputValues={form.launchInputValues}
                        errors={errors.launchInputValues ? triggerLaunchInputErrors(form, flowInputs) : {}}
                        launchInputsCollapsed={launchInputsCollapsed}
                        onToggleCollapsed={() => setLaunchInputsCollapsed((collapsed) => !collapsed)}
                        onInputChange={(entry, value) => onChange({ ...form, launchInputValues: { ...form.launchInputValues, [entry.key]: value } })}
                    />
                </div>
            ) : null}

            {form.actionMode === 'static' && <TriggerField {...field('staticContextText', 'Extra data for the run (optional)', contextHint)} className="text-sm sm:col-span-2">
                <Textarea {...text('staticContextText', contextHint)} disabled={protectedTrigger} className="min-h-20 font-mono text-sm" />
            </TriggerField>}

            {form.actionMode === 'conversation' ? (
                <TriggerField {...field('conversationMessage', 'Message (optional)', conversationMessageHint)} className="text-sm sm:col-span-2">
                    <Textarea {...text('conversationMessage', conversationMessageHint)} disabled={protectedTrigger} className="min-h-16 text-sm" />
                </TriggerField>
            ) : null}

            <div className="flex items-center gap-2 sm:col-span-2">
                <Switch
                    id={fieldId('enabled')}
                    checked={form.enabled}
                    onCheckedChange={(checked) => onChange({ ...form, enabled: checked })}
                />
                <Label htmlFor={fieldId('enabled')}>Enabled</Label>
            </div>
        </div>
    )
}
