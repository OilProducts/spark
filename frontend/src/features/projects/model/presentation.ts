// Transcript-facing presentation (tones, tool-call/thinking helpers) lives in
// the shared segment rows module; re-exported here so existing imports hold.
export {
    getToolCallStatusPresentation,
    parseThinkingSummaryContent,
    summarizeToolCallDetail,
} from '@/components/app/transcript/SegmentRows'
export type { SurfaceTone } from '@/components/app/transcript/SegmentRows'

export type ProjectGitMetadata = {
    branch: string | null
    commit: string | null
}

export const PROPOSAL_DIFF_COLLAPSE_LINE_LIMIT = 12
