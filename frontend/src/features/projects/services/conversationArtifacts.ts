import { fetchPipelineResultValidated } from '@/lib/api/attractorApi'
import { fetchConversationSegmentToolOutputValidated, retryConversationTurnValidated, submitConversationRequestUserInputValidated } from '@/lib/api/workspaceApi'

export const loadConversationSegmentToolOutput = fetchConversationSegmentToolOutputValidated
export const loadPipelineResult = fetchPipelineResultValidated
export const retryConversationTurn = retryConversationTurnValidated
export const submitConversationRequestUserInput = submitConversationRequestUserInputValidated
