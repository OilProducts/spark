import type { ReactNode } from 'react'
import { openPeerConversation, openRun } from '@/app/useAttention'
import { selectEnvironment, useActiveEnvironment } from '@/lib/activeEnvironment'
import type { RemoteWork } from '@/lib/api/conversationsApi'
import { peerEnvironment } from '@/lib/peerEnvironment'
import { cn } from '@/lib/utils'
import { EventDetail, EventLine } from './SegmentRows'

/** Run and chat IDs are meaningful only on the machine that issued them. */
export function RemoteWorkLink({ work, className }: { work: RemoteWork; className?: string }) {
    const state = useActiveEnvironment()
    const peer = peerEnvironment({ environmentId: work.environment_id, environmentLabel: work.environment_label }, state)
    const label = peer?.label || work.environment_label || work.environment_id
    const unavailable = (peer && !peer.reachable) || (work.kind === 'chat' && !work.project_path)
    const open = () => {
        if (work.kind === 'chat') {
            if (work.project_path) openPeerConversation({ environmentId: work.environment_id, projectPath: work.project_path, conversationId: work.target_id })
            return
        }
        const show = () => openRun(work.target_id)
        if (peer) void selectEnvironment(peer.target, { onActivated: show })
        else show()
    }
    return <button type="button" disabled={Boolean(unavailable)} onClick={open}
        title={work.target_id + ' · ' + work.environment_id}
        className={cn('max-w-full text-left text-primary enabled:hover:underline disabled:text-muted-foreground', className)}>
        {work.summary || work.target_id} · {label}{unavailable ? ' (unavailable)' : ''}
    </button>
}

export function RemoteWorkRow({ work, at, status, detail }: { work: RemoteWork; at: ReactNode; status: string; detail?: string }) {
    return <li>
        <EventLine at={at}><RemoteWorkLink work={work} /> · {status}</EventLine>
        {detail && <EventDetail>{detail}</EventDetail>}
    </li>
}
