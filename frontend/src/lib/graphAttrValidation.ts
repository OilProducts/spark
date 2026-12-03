import type { FlowDefinitionMetadata } from '../store'

const GRAPH_ATTR_STRING_KEYS: (keyof FlowDefinitionMetadata)[] = [
    'schema_version',
    'id',
    'title',
    'description',
    'inputs',
    'spark.result_node',
    'goal',
    'llm_model',
    'llm_provider',
    'llm_profile',
    'reasoning_effort',
    'reasoning_summary',
    'service_tier',
    'session_config',
]

export const normalizeGraphAttrValue = (key: keyof FlowDefinitionMetadata, value: string): string => {
    if (key === 'max_retries') {
        const trimmed = value.trim()
        if (!trimmed) return ''
        if (!/^\d+$/.test(trimmed)) return trimmed
        return `${Math.max(0, parseInt(trimmed, 10))}`
    }
    if (GRAPH_ATTR_STRING_KEYS.includes(key)) {
        return value.trim()
    }
    return value
}

export const validateGraphAttrValue = (key: keyof FlowDefinitionMetadata, value: string): string | null => {
    const choices: Partial<Record<keyof FlowDefinitionMetadata, string[]>> = { reasoning_summary: ['auto', 'concise', 'detailed'], service_tier: ['standard', 'fast', 'ultrafast', 'flex'] }
    if (value && choices[key] && !choices[key]!.includes(value)) return `Invalid ${key}.`

    if (key === 'max_retries') {
        if (!value) return null
        if (!/^\d+$/.test(value)) {
            return 'Max retries default must be a non-negative integer.'
        }
        return null
    }
    return null
}

const detectUnmatchedQuotes = (value: string): { single: boolean; double: boolean } => {
    let inSingle = false
    let inDouble = false
    let escaped = false
    for (const char of value) {
        if (escaped) {
            escaped = false
            continue
        }
        if (char === '\\' && inDouble) {
            escaped = true
            continue
        }
        if (char === "'" && !inDouble) {
            inSingle = !inSingle
            continue
        }
        if (char === '"' && !inSingle) {
            inDouble = !inDouble
            continue
        }
    }
    return { single: inSingle, double: inDouble }
}

export const getToolHookCommandWarning = (value: string): string | null => {
    const trimmed = value.trim()
    if (!trimmed) {
        return null
    }
    if (/[\r\n]/.test(trimmed)) {
        return 'Tool hook command should be a single line shell command.'
    }
    const unmatchedQuotes = detectUnmatchedQuotes(trimmed)
    if (unmatchedQuotes.single) {
        return 'Tool hook command appears malformed: unmatched single quote.'
    }
    if (unmatchedQuotes.double) {
        return 'Tool hook command appears malformed: unmatched double quote.'
    }
    return null
}
