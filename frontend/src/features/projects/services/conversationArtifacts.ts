import type { ToolOutputSource } from '@/components/app/transcript/Transcript'
import { fetchPipelineResultValidated } from '@/lib/api/attractorApi'
import { fetchConversationSegmentToolOutputValidated, retryConversationTurnValidated, submitConversationRequestUserInputValidated } from '@/lib/api/workspaceApi'

export const loadConversationSegmentToolOutput = fetchConversationSegmentToolOutputValidated
export const loadPipelineResult = fetchPipelineResultValidated
export const retryConversationTurn = retryConversationTurnValidated
export const submitConversationRequestUserInput = submitConversationRequestUserInputValidated

/** A conversation's truncated tool outputs, loaded in full from its tool-output endpoint. */
export const conversationToolOutput = (conversationId: string, projectPath: string): ToolOutputSource => ({
    scope: conversationId,
    load: (entry) => loadConversationSegmentToolOutput(conversationId, entry.id, projectPath).then((payload) => payload.output),
})
