import { fetchFlowListValidated } from '@/lib/api/attractorApi'

export async function loadFlowCatalog(projectPath: string | null): Promise<string[]> {
    return fetchFlowListValidated(projectPath)
}
