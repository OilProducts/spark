import {
    fetchPipelineJournalValidated,
    fetchPipelineStatusValidated,
} from '@/lib/api/attractorApi'

export { ApiHttpError } from '@/lib/api/shared'

export const loadSelectedRunStatus = fetchPipelineStatusValidated
export const loadSelectedRunJournal = fetchPipelineJournalValidated

export { fetchRunActivityValidated as loadRunTranscript } from './runActivity'
export { parseRunTranscriptSegment as parseLiveRunTranscriptSegment } from '@/lib/api/attractorApi'
