import { useId, useMemo, useRef, useState } from 'react'
import { InlineError } from '@/components/app/inline-error'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect, NativeSelectOption } from '@/components/ui/native-select'
import {
    REPLY_ACTION_LABELS,
    answerFields,
    canLeaveUnset,
    declaredOther,
    draftReply,
    formFields,
    initialDraft,
    replyLines,
    type FormDraft,
    type FormField,
    type FormQuestion,
    type FormReply,
} from '@/lib/forms'

// Unsent forms outlive the view, so leaving and coming back keeps what was entered.
// ponytail: module-level like the other unsent answers; lost on reload.
const draftsByKey = new Map<string, FormDraft>()

const INPUT_TYPES: Record<string, string> = { email: 'email', uri: 'url', date: 'date' }

/** Whether a choice or multi-select's draft value picks `choice`. */
const selects = (value: string | string[] | null, choice: string) => (Array.isArray(value) ? value.includes(choice) : value === choice)

interface FormQuestionFieldsProps {
    actionError: string | null
    disabled?: boolean
    draftKey: string
    form: FormQuestion
    isSubmitting: boolean
    /** A returned promise keeps the stored draft until it resolves true, so a refused reply comes back as entered. */
    onReply: (reply: FormReply) => void | Promise<boolean>
    testId: string
}

/** A harness's form for the person to fill in, review, and then submit, decline or cancel. */
export function FormQuestionFields({ actionError, disabled, draftKey, form, isSubmitting, onReply, testId }: FormQuestionFieldsProps) {
    const controlsDisabled = isSubmitting || Boolean(disabled)
    const idPrefix = useId()
    const fields = useMemo(() => formFields(form.schema), [form.schema])
    const [draft, setDraftState] = useState<FormDraft>(() => draftsByKey.get(draftKey) ?? initialDraft(fields))
    const [invalid, setInvalid] = useState<{ field: string; error: string } | null>(null)
    const formRef = useRef<HTMLFormElement>(null)
    // Element IDs go by each field's position, so no field's name can make another's ID.
    const positions = useMemo(() => new Map(answerFields(fields).map((field, index) => [field.name, index])), [fields])
    const fieldId = (name: string, part = 'control') => `${idPrefix}-${positions.get(name)}-${part}`
    const setDraft = (values: FormDraft) => {
        setInvalid(null)
        setDraftState((current) => {
            const next = { ...current, ...values }
            draftsByKey.set(draftKey, next)
            return next
        })
    }
    const reply = (value: FormReply) => {
        setInvalid(null)
        const accepted = onReply(value)
        if (!accepted) draftsByKey.delete(draftKey)
        else void accepted.then((ok) => { if (ok) draftsByKey.delete(draftKey) })
    }
    const submit = () => {
        const result = draftReply(fields, draft)
        if ('error' in result) {
            setInvalid(result)
            formRef.current?.querySelector<HTMLElement>(`[data-form-field="${CSS.escape(result.field)}"]`)?.focus()
            return
        }
        reply(result.reply)
    }

    const renderControl = (field: FormField, describedBy: string | undefined) => {
        const value = draft[field.name] ?? null
        // Unpicking a question's own "Other" choice drops its "Other" text.
        const other = field.other
        const declared = declaredOther(field)
        const pick = (picked: string | string[] | null) => setDraft({
            [field.name]: picked,
            ...(other && declared && !selects(picked, declared.value) && { [other.name]: null }),
        })
        const common = {
            id: fieldId(field.name),
            'data-form-field': field.name,
            'data-testid': `${testId}-field-${field.name}`,
            'aria-describedby': describedBy,
            'aria-invalid': invalid?.field === field.name || undefined,
            'aria-required': field.required || undefined,
            disabled: controlsDisabled,
        }
        if (field.kind === 'multi') {
            const picks = (value ?? []) as string[]
            return (
                <div className="flex flex-wrap gap-x-4 gap-y-2">
                    {field.choices.map((choice, index) => {
                        const choiceId = fieldId(field.name, `choice-${index}`)
                        return (
                            <div key={choice.value} className="flex items-center gap-2">
                                <Checkbox
                                    id={choiceId}
                                    data-form-field={index === 0 ? field.name : undefined}
                                    checked={picks.includes(choice.value)}
                                    disabled={controlsDisabled}
                                    onCheckedChange={(checked) => pick(field.choices
                                        .map((option) => option.value)
                                        .filter((option) => (option === choice.value ? checked === true : picks.includes(option))))}
                                />
                                <Label htmlFor={choiceId} className="font-normal">{choice.label}</Label>
                            </div>
                        )
                    })}
                </div>
            )
        }
        if (field.kind === 'boolean' || field.kind === 'choice') {
            const choices = field.kind === 'boolean'
                ? [{ value: 'true', label: 'Yes' }, { value: 'false', label: 'No' }]
                : field.choices
            // Options are keyed by position, so a choice whose value is '' stays apart from unset.
            const selected = value === null ? -1 : choices.findIndex((choice) => choice.value === value)
            return (
                <NativeSelect
                    {...common}
                    size="sm"
                    value={selected < 0 ? '' : String(selected)}
                    onChange={(event) => pick(event.target.value === '' ? null : choices[Number(event.target.value)].value)}
                    className="bg-background"
                >
                    <NativeSelectOption value="">{field.required ? 'Choose…' : 'Not set'}</NativeSelectOption>
                    {choices.map((choice, index) => (
                        <NativeSelectOption key={choice.value} value={String(index)}>{choice.label}</NativeSelectOption>
                    ))}
                </NativeSelect>
            )
        }
        // Numbers are typed as text: a number input's stepping and reading round past f64's
        // exact integers, and the reply keeps every digit typed.
        return (
            <Input
                {...common}
                type={INPUT_TYPES[field.format ?? ''] ?? 'text'}
                inputMode={field.kind === 'integer' ? 'numeric' : field.kind === 'number' ? 'decimal' : undefined}
                placeholder={value === null ? 'Not set' : field.format === 'date-time' ? '2026-01-31T09:00:00Z' : undefined}
                autoComplete="off"
                value={(value ?? '') as string}
                onChange={(event) => setDraft({ [field.name]: event.target.value })}
                className="h-8 bg-background text-sm"
            />
        )
    }

    /**
     * A question's folded "Other" text, sent only while it holds a value (even ''). With its own
     * "Other" choice, the text opens with that choice and may be left unset; without one, an
     * "Other" tick beside the question's answer sets it.
     */
    const renderOther = (field: FormField) => {
        const other = field.other
        if (!other) return null
        const text = draft[other.name] ?? null
        const declared = declaredOther(field)
        const toggleId = fieldId(other.name, declared ? 'unset' : 'toggle')
        const descriptionId = other.description ? fieldId(other.name, 'description') : null
        const errorId = invalid?.field === other.name ? fieldId(other.name, 'error') : null
        const open = text !== null || (declared !== undefined && selects(draft[field.name] ?? null, declared.value))
        return (
            <>
                {declared ? null : (
                    <div className="flex items-center gap-2">
                        <Checkbox
                            id={toggleId}
                            checked={text !== null}
                            disabled={controlsDisabled}
                            onCheckedChange={(checked) => setDraft({ [other.name]: checked === true ? '' : null })}
                        />
                        <Label htmlFor={toggleId} className="font-normal">Other</Label>
                    </div>
                )}
                {open ? (
                    <div className="space-y-1">
                        <Label htmlFor={fieldId(other.name)} className="sr-only">{other.label}</Label>
                        {renderControl(other, [descriptionId, errorId].filter(Boolean).join(' ') || undefined)}
                        {declared ? (
                            <div className="flex items-center gap-2">
                                <Checkbox
                                    id={toggleId}
                                    checked={text === null}
                                    disabled={controlsDisabled}
                                    onCheckedChange={(checked) => setDraft({ [other.name]: checked === true ? null : '' })}
                                />
                                <Label htmlFor={toggleId} className="text-xs font-normal text-muted-foreground">Leave {other.label} unset</Label>
                            </div>
                        ) : null}
                        {descriptionId ? <p id={descriptionId} className="text-xs text-muted-foreground">{other.description}</p> : null}
                        {errorId ? <p id={errorId} role="alert" className="text-xs text-destructive">{invalid?.error}</p> : null}
                    </div>
                ) : null}
            </>
        )
    }

    return (
        <form
            ref={formRef}
            noValidate
            data-testid={testId}
            aria-labelledby={`${idPrefix}-message`}
            className="space-y-3"
            onSubmit={(event) => {
                event.preventDefault()
                submit()
            }}
        >
            <div className="space-y-0.5">
                <p className="text-xs text-muted-foreground">Asked by {form.harnessLabel}</p>
                {form.requestId ? <p className="text-xs text-muted-foreground">Request ID: <span className="font-mono">{form.requestId}</span></p> : null}
                <p id={`${idPrefix}-message`} className="text-sm text-foreground">{form.message || 'Fill in the form.'}</p>
                <p className="text-xs text-muted-foreground">Don't enter passwords, keys or other secrets.</p>
            </div>
            {actionError && !invalid ? <InlineError className="mt-2" dense>{actionError}</InlineError> : null}
            {fields.map((field) => {
                const descriptionId = field.description ? fieldId(field.name, 'description') : null
                const described = field.choices.filter((choice) => choice.description)
                const choicesId = described.length > 0 ? fieldId(field.name, 'choices') : null
                const errorId = invalid?.field === field.name ? fieldId(field.name, 'error') : null
                const describedBy = [descriptionId, choicesId, errorId].filter(Boolean).join(' ') || undefined
                const label = (
                    <>
                        {field.label}
                        {field.required ? null : <>{' '}<span className="font-normal text-muted-foreground">(optional)</span></>}
                    </>
                )
                // An optional field whose empty control is a value ('' or []) says whether it is sent.
                const leaveUnsetId = fieldId(field.name, 'unset')
                const details = (
                    <>
                        {canLeaveUnset(field) ? (
                            <div className="flex items-center gap-2">
                                <Checkbox
                                    id={leaveUnsetId}
                                    checked={(draft[field.name] ?? null) === null && (!field.other || (draft[field.other.name] ?? null) === null)}
                                    disabled={controlsDisabled}
                                    onCheckedChange={(checked) => setDraft({
                                        [field.name]: checked === true ? null : field.kind === 'multi' ? [] : '',
                                        // Leaving the question unset leaves its "Other" text unset too.
                                        ...(field.other && checked === true && { [field.other.name]: null }),
                                    })}
                                />
                                <Label htmlFor={leaveUnsetId} className="text-xs font-normal text-muted-foreground">Leave {field.label} unset</Label>
                            </div>
                        ) : null}
                        {descriptionId ? <p id={descriptionId} className="text-xs text-muted-foreground">{field.description}</p> : null}
                        {choicesId ? (
                            <ul id={choicesId} className="space-y-0.5 text-xs text-muted-foreground">
                                {described.map((choice) => (
                                    <li key={choice.value}>
                                        <span className="font-medium text-foreground">{choice.label}:</span> {choice.description}
                                    </li>
                                ))}
                            </ul>
                        ) : null}
                        {errorId ? <p id={errorId} role="alert" className="text-xs text-destructive">{invalid?.error}</p> : null}
                    </>
                )
                return field.kind === 'multi' ? (
                    <fieldset
                        key={field.name}
                        className="space-y-1.5"
                        aria-describedby={describedBy}
                        aria-invalid={errorId ? true : undefined}
                        data-testid={`${testId}-field-${field.name}`}
                    >
                        <legend className="text-sm font-medium">{label}</legend>
                        {renderControl(field, undefined)}
                        {renderOther(field)}
                        {details}
                    </fieldset>
                ) : (
                    <div key={field.name} className="space-y-1.5">
                        <Label htmlFor={fieldId(field.name)} className="block">{label}</Label>
                        {renderControl(field, describedBy)}
                        {renderOther(field)}
                        {details}
                    </div>
                )
            })}
            <div className="flex flex-wrap justify-end gap-2">
                <Button type="button" variant="ghost" size="xs" className="h-7" disabled={controlsDisabled} onClick={() => reply({ action: 'cancel' })}>
                    Cancel
                </Button>
                <Button type="button" variant="outline" size="xs" className="h-7" disabled={controlsDisabled} onClick={() => reply({ action: 'decline' })}>
                    Decline
                </Button>
                <Button type="submit" variant="outline" size="xs" className="h-7" disabled={controlsDisabled} data-testid={`${testId}-submit`}>
                    {isSubmitting ? 'Submitting...' : 'Submit'}
                </Button>
            </div>
        </form>
    )
}

/** A sent form's reply: the action taken and, when accepted, each value given. */
export function FormReplySummary({ form, reply }: { form: FormQuestion; reply: FormReply }) {
    const lines = replyLines(formFields(form.schema), reply)
    return (
        <div className="space-y-2">
            <p className="text-sm text-foreground">{form.message || 'Form'}</p>
            <p className="text-xs text-muted-foreground">Asked by {form.harnessLabel} · {REPLY_ACTION_LABELS[reply.action]}</p>
            {form.requestId ? <p className="text-xs text-muted-foreground">Request ID: <span className="font-mono">{form.requestId}</span></p> : null}
            {reply.action === 'accept' && lines.length === 0 ? <p className="text-sm text-muted-foreground">No values given.</p> : null}
            {lines.length > 0 ? (
                <dl className="space-y-1">
                    {lines.map((line) => (
                        <div key={line.label} className="space-y-0.5">
                            <dt className="text-sm font-medium text-foreground">{line.label}</dt>
                            <dd className="text-sm text-muted-foreground">{line.value}</dd>
                        </div>
                    ))}
                </dl>
            ) : null}
        </div>
    )
}
