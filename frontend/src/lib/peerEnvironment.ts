import type { ConversationPeerIdentity } from '@/features/projects/model/types'
import type { getActiveEnvironmentState } from './activeEnvironment'

/** A peer outside the mounted workspace must be reachable from the browser host. */
export function peerEnvironment(
    { environmentId, environmentLabel }: Pick<ConversationPeerIdentity, 'environmentId' | 'environmentLabel'>,
    { activeEnvironmentId, localDescriptor, links }: ReturnType<typeof getActiveEnvironmentState>,
) {
    const localId = localDescriptor?.environment_id
    if (!environmentId || environmentId === (activeEnvironmentId ?? localId)) return null
    const local = environmentId === localId
    const link = links.find(entry => entry.environment_id === environmentId)
    return {
        target: local ? null : environmentId,
        reachable: local || Boolean(link),
        label: environmentLabel || (local ? localDescriptor?.display_name : link?.label?.trim()) || environmentId.slice(0, 8),
    }
}
