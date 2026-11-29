import { fetchPipelineGraphPreviewValidated, type PipelineGraphPreviewResponse } from '@/lib/api/attractorApi'

export type RunGraphPreviewResponse = PipelineGraphPreviewResponse

export const loadRunGraphPreview = fetchPipelineGraphPreviewValidated
