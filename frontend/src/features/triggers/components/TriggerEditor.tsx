import { useEffect, useRef, type ReactNode } from 'react'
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
import { useProjectConversations, type ProjectConversations } from '../hooks/useTriggerEditor'
import {
    INTERVAL_UNITS,
    SHARED_WEBHOOK_ENDPOINT,
    WEEKDAYS,
    browserTimeZone,
    firstIntervalRunHint,
    intervalSeconds,
    isLegacyActionMode,
    isLegacySourceType,
    type TriggerFieldErrors,
    type TriggerFormState,
    type TriggerSourceType,
} from '../model/triggerForm'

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

function legacyActionOptionLabel(mode: string): string {
    if (mode === 'static') return 'Flow (retired — rebind to a chat)'
    if (mode === 'mission') return 'Mission (retired — rebind to a chat)'
    if (mode === 'role') return 'Standing role (retired — rebind to a chat)'
    return `${mode} (retired — rebind to a chat)`
}

function legacyActionSummary(mode: string, target: string, protectedTrigger: boolean): string {
    const retired = mode === 'static'
        ? target ? `Flow "${target}" is retired.` : 'Flow actions are retired.'
        : mode === 'mission'
            ? target ? `Mission "${target}" is retired.` : 'Mission actions are retired.'
            : mode === 'role'
                ? target ? `Standing role "${target}" is retired.` : 'Standing role actions are retired.'
                : `Action type "${mode}" is retired.`
    return protectedTrigger
        ? `${retired} This system trigger cannot be rebound here.`
        : `${retired} Choose "Deliver to a chat" under Action, pick a chat, turn on Enabled, and save to rebind — or delete this trigger.`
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
}: {
    form: TriggerFormState
    onChange: (value: TriggerFormState) => void
    mode: 'create' | 'edit'
    protectedTrigger: boolean
    errors: TriggerFieldErrors
}) {
    const projectRegistry = useStore((state) => state.projectRegistry)
    const conversations = useProjectConversations(form.actionMode === 'conversation', form.projectPath)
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
    const boardTopicHint = "Topic ID from this project's board. Fires on each new reply."
    // Editing: the status card shows the next run instead.
    const scheduleSeconds = intervalSeconds(form.scheduleInterval, form.scheduleIntervalUnit)
    const intervalHint = mode === 'create' && scheduleSeconds ? firstIntervalRunHint(scheduleSeconds) : undefined
    const conversationMessageHint = 'Optional note delivered when this trigger fires; stored locally on this machine.'
    const legacyAction = isLegacyActionMode(form.actionMode)
    const legacySource = isLegacySourceType(form.sourceType)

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
                {legacyAction ? (
                    <>
                        <TriggerField {...field('actionMode', 'Action')} className="text-sm">
                            <NativeSelect
                                id={fieldId('actionMode')}
                                value={form.actionMode}
                                disabled={protectedTrigger || legacySource}
                                onChange={(event) => onChange({ ...form, actionMode: event.target.value })}
                                className="text-sm"
                                {...describedBy(fieldId('actionMode'), errors.actionMode)}
                            >
                                <option value={form.actionMode} disabled>{legacyActionOptionLabel(form.actionMode)}</option>
                                <option value="conversation">Deliver to a chat</option>
                            </NativeSelect>
                        </TriggerField>
                        <TriggerField label="Target" htmlFor={fieldId('actionMode')} className="text-sm">
                            <Well data-testid="trigger-legacy-action" className="p-2.5 text-xs text-muted-foreground">
                                {legacyActionSummary(form.actionMode, form.legacyTarget, protectedTrigger)}
                            </Well>
                        </TriggerField>
                    </>
                ) : (
                    <ConversationSelect
                        id={fieldId('conversationId')}
                        value={form.conversationId}
                        onChange={(conversationId) => onChange({ ...form, conversationId })}
                        conversations={conversations}
                        unboundEdit={mode === 'edit'}
                        error={errors.conversationId}
                        disabled={protectedTrigger}
                    />
                )}
                <TriggerField {...field('sourceType', 'Starts when')} className="text-sm">
                    <NativeSelect
                        id={fieldId('sourceType')}
                        value={form.sourceType}
                        onChange={(event) => onChange({ ...form, sourceType: event.target.value as TriggerSourceType })}
                        disabled={sourceTypeDisabled}
                        className="text-sm"
                        {...describedBy(fieldId('sourceType'), errors.sourceType)}
                    >
                        {legacySource ? (
                            <option value="flow_event" disabled>Flow event (retired — delete and recreate)</option>
                        ) : null}
                        <option value="schedule">On a schedule</option>
                        <option value="poll">A web address has new items</option>
                        <option value="webhook">Another service calls a webhook</option>
                        <option value="board_reply">A board topic gets a reply</option>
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

            {legacySource ? (
                <Well data-testid="trigger-legacy-source" className="p-3 text-xs text-muted-foreground sm:col-span-2">
                    Flow event triggers are retired and cannot be edited or activated. Delete this trigger and create a schedule, poll, webhook, or board reply trigger instead.
                </Well>
            ) : null}

            {form.sourceType === 'board_reply' ? (
                <TriggerField {...field('boardTopicId', 'Topic ID', boardTopicHint)} className="text-sm">
                    <Input
                        {...text('boardTopicId', boardTopicHint)}
                        type="number"
                        min={1}
                        step={1}
                        inputMode="numeric"
                        disabled={sourceConfigurationDisabled}
                        className="text-sm font-mono"
                    />
                </TriggerField>
            ) : null}

            {form.sourceType === 'webhook' ? (
                <Well className="p-3 text-sm text-muted-foreground sm:col-span-2">
                    <WebhookDestination then=", with a key and secret that Spark creates for it." />
                </Well>
            ) : null}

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
