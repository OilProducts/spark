import {
    fetchPipelineJournalValidated,
    fetchPipelineStatusValidated,
} from '@/lib/api/attractorApi'

export { ApiHttpError } from '@/lib/api/shared'

export const loadSelectedRunStatus = fetchPipelineStatusValidated
export const loadSelectedRunJournal = fetchPipelineJournalValidated
