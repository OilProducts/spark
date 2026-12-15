import type { ReactNode } from 'react'
import { openMission, openRun } from '@/app/useAttention'
import { selectEnvironment, useActiveEnvironment } from '@/lib/activeEnvironment'
import type { RemoteWork } from '@/lib/api/conversationsApi'
import { peerEnvironment } from '@/lib/peerEnvironment'
import { cn } from '@/lib/utils'
import { EventDetail, EventLine } from './SegmentRows'

/** Run and mission IDs are meaningful only on the machine that issued them. */
export function RemoteWorkLink({ work, className }: { work: RemoteWork; className?: string }) {
    const state = useActiveEnvironment()
    const peer = peerEnvironment({ environmentId: work.environment_id, environmentLabel: work.environment_label }, state)
    const label = peer?.label || work.environment_label || work.environment_id
    const unavailable = (peer && !peer.reachable) || (work.kind === 'mission' && !work.project_path)
    const open = () => {
        const show = () => work.kind === 'run' ? openRun(work.target_id) : openMission(work.target_id, work.project_path!)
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
