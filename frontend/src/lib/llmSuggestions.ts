import type { ProjectChatModelProviderStatusResponse } from '@/lib/api/projectsApi'
import { asUnknownRecord } from '@/lib/utils'

/** A provider's name as discovery reports it, else its selector. */
export function providerLabel(provider: string, statuses?: Record<string, ProjectChatModelProviderStatusResponse>): string {
    return statuses?.[provider]?.label || provider
}

export interface SessionControlValue {
    value: string
    name: string
    group?: string
}

export interface SessionControl {
    id: string
    name: string
    description?: string
    values: SessionControlValue[]
}

type RawOption = Record<string, unknown>
const text = (value: unknown) => typeof value === 'string' ? value : undefined
const selectOf = (options: RawOption[], category: string) => options.find((option) => option.category === category && option.type === 'select')

/** A select option's values in order, with grouped values flattened under their group's name. */
function selectValues(option: RawOption): SessionControlValue[] {
    return (Array.isArray(option.options) ? option.options : []).map(asUnknownRecord).flatMap((entry): SessionControlValue[] => {
        if (!entry) return []
        if (Array.isArray(entry.options)) {
            return entry.options.map(asUnknownRecord).flatMap((value) => value && text(value.value) ? [{ value: text(value.value)!, name: text(value.name) || text(value.value)!, group: text(entry.name) || text(entry.group) }] : [])
        }
        return text(entry.value) ? [{ value: text(entry.value)!, name: text(entry.name) || text(entry.value)! }] : []
    })
}

/**
 * A harness's editable session controls, by exact config ID: its select options
 * other than the model and thought-level selectors, which map to Spark's model
 * and effort. Boolean and unknown option types keep the harness default.
 */
export function sessionControls(status?: ProjectChatModelProviderStatusResponse): SessionControl[] {
    const options = (status?.config_options ?? []).map(asUnknownRecord).filter((option): option is RawOption => !!option)
    const mapped = [selectOf(options, 'model'), selectOf(options, 'thought_level')]
    return options.flatMap((option) => option.type !== 'select' || mapped.includes(option) || !text(option.id) ? [] : [{
        id: text(option.id)!,
        name: text(option.name) || text(option.id)!,
        description: text(option.description),
        values: selectValues(option),
    }])
}

/** The harness's own names for its thought-level value IDs. */
export function effortNames(status?: ProjectChatModelProviderStatusResponse): Record<string, string> {
    const options = (status?.config_options ?? []).map(asUnknownRecord).filter((option): option is RawOption => !!option)
    const option = selectOf(options, 'thought_level')
    return Object.fromEntries((option ? selectValues(option) : []).map((value) => [value.value, value.name]))
}
