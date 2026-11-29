import { deleteFlowValidated, fetchFlowListValidated } from '@/lib/api/attractorApi'

export const deleteFlowCatalogEntry = deleteFlowValidated
export const loadFlowCatalog = fetchFlowListValidated

export { fetchWorkspaceFlowListValidated as loadFlowSummaries } from '@/lib/api/flowsApi'
