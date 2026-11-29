import type { LlmProfileMetadata } from '@/lib/llmSuggestions'
import { attractorUrl } from './attractorApi'
import { ApiSchemaError, asUnknownRecord, expectObjectRecord, fetchJsonWithValidation } from './shared'

export function fetchLlmProfiles(): Promise<LlmProfileMetadata[]> {
    return fetchJsonWithValidation(attractorUrl('/api/llm-profiles'), undefined, '/attractor/api/llm-profiles', parseLlmProfilesResponse)
}

function parseLlmProfilesResponse(payload: unknown, endpoint: string): LlmProfileMetadata[] {
    const profiles = expectObjectRecord(payload, endpoint).profiles
    if (!Array.isArray(profiles)) throw new ApiSchemaError(endpoint, 'Expected "profiles" to be an array.')
    return profiles
        .map(asUnknownRecord)
        .filter((entry): entry is Record<string, unknown> => entry !== null)
        .map((entry): LlmProfileMetadata => ({
            id: typeof entry.id === 'string' ? entry.id : '',
            label: typeof entry.label === 'string' ? entry.label : null,
            provider: typeof entry.provider === 'string' ? entry.provider : '',
            reasoning_efforts: Array.isArray(entry.reasoning_efforts) ? entry.reasoning_efforts.filter((effort: unknown): effort is string => typeof effort === 'string') : [],
            models: Array.isArray(entry.models) ? entry.models.filter((model: unknown): model is string => typeof model === 'string') : [],
            default_model: typeof entry.default_model === 'string' ? entry.default_model : null,
            configured: entry.configured === true,
        }))
        .filter((profile) => profile.id && profile.provider && profile.models.length > 0)
}
