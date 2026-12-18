import { useSyncExternalStore } from 'react'

import { useStore } from '@/store'
import type { AttentionItem } from '@/lib/api/attentionApi'
import { hasUnread, readAttentionWatermark, subscribeWatermarks } from '../model/overviewModel'

export function useOverviewUnread(attention: AttentionItem[]) {
    const viewMode = useStore((state) => state.viewMode)
    const attentionWatermark = useSyncExternalStore(subscribeWatermarks, readAttentionWatermark)
    return viewMode !== 'overview' && hasUnread(attention, attentionWatermark)
}
