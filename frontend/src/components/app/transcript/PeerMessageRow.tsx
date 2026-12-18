import { memo } from 'react'
import { Flag, MessageSquare, Monitor, Network, Send } from 'lucide-react'
import type { PeerRequestStamp } from '@/lib/api/conversationsApi'
import { useActiveEnvironment } from '@/lib/activeEnvironment'
import { peerEnvironment } from '@/lib/peerEnvironment'
import { Badge } from '@/components/ui/badge'
import { ProjectConversationMarkdown } from '@/features/projects/components/ProjectConversationMarkdown'
import type { ConversationPeerIdentity } from '@/features/projects/model/types'
import { TranscriptCopyButton } from './TranscriptCopyButton'

const requestLabels = {
    open: 'Request opened', resolved: 'Request resolved', withdrawn: 'Request withdrawn',
    requested: 'New request', accepted: 'Request accepted', progress: 'Request in progress',
    question: 'Question about request', answer: 'Request question answered', completed: 'Request completed',
    failed: 'Request failed', canceled: 'Request canceled',
}

function peerKindMeta(kind: string) {
    switch (kind) {
        case 'mission':
            return { label: 'Mission', variant: 'default' as const, Icon: Flag }
        case 'role':
            return { label: 'Role', variant: 'default' as const, Icon: Network }
        case 'chat':
            return { label: 'Chat', variant: 'secondary' as const, Icon: MessageSquare }
        default:
            return { label: null, variant: 'secondary' as const, Icon: MessageSquare }
    }
}

function formatModelPill(provider: string | null, model: string | null): string | null {
    if (provider && model) {
        return model.startsWith(`${provider}/`) ? model : `${provider}/${model}`
    }
    return model || provider || null
}

/**
 * A peer conversation message rendered in group-chat style: clickable peer identity,
 * direction indicator (for outgoing), kind and model badges, timestamp, copy button,
 * and full Markdown body.
 */
export const PeerMessageRow = memo(function PeerMessageRow({
    direction = 'incoming',
    peer,
    request,
    message,
    timestamp,
    formatTimestamp,
    onOpenPeer,
    testId = 'peer-message',
}: {
    direction?: 'incoming' | 'outgoing'
    peer: ConversationPeerIdentity
    request?: PeerRequestStamp
    message: string
    timestamp: string
    formatTimestamp: (value: string) => string
    onOpenPeer?: (peer: ConversationPeerIdentity) => void
    testId?: string
}) {
    const outgoing = direction === 'outgoing'
    const displayName = peer.title || peer.conversationHandle || peer.label || peer.conversationId || 'Peer conversation'
    const handle = peer.conversationHandle
    const showHandle = Boolean(handle && handle !== displayName)
    const { label: kindLabel, variant: kindVariant, Icon: KindIcon } = peerKindMeta(peer.conversationKind)
    const modelPill = formatModelPill(peer.provider, peer.model)
    const environment = peerEnvironment(peer, useActiveEnvironment())
    const canOpen = Boolean(onOpenPeer && peer.conversationId && peer.projectPath && (!environment || environment.reachable))
    const formattedTime = timestamp ? (formatTimestamp(timestamp) || timestamp) : ''
    const openTitle = `Open ${displayName}${showHandle ? ` (${handle})` : ''}`
    const ariaLabel = outgoing ? `Message sent to ${displayName}` : `Message from ${displayName}`
    const copyLabel = outgoing ? `Copy message sent to ${displayName}` : `Copy message from ${displayName}`
    const HeaderIcon = outgoing ? Send : KindIcon

    return (
        <li className="flex min-w-0 justify-start">
            <article
                data-testid={testId}
                aria-label={ariaLabel}
                className={outgoing
                    ? 'group min-w-0 w-full max-w-[72ch] rounded-xl border border-primary/20 bg-primary/5 px-3.5 py-2.5 text-foreground'
                    : 'group min-w-0 w-full max-w-[72ch] rounded-xl border border-border bg-muted/40 px-3.5 py-2.5 text-foreground'}
            >
                <header className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                    <span
                        aria-hidden="true"
                        className={outgoing
                            ? 'flex size-5.5 shrink-0 items-center justify-center rounded-md border border-primary/25 bg-primary/10 text-primary'
                            : 'flex size-5.5 shrink-0 items-center justify-center rounded-md border border-border bg-background text-muted-foreground'}
                    >
                        <HeaderIcon className="size-3.5" />
                    </span>
                    {outgoing ? (
                        <span className="shrink-0 text-xs font-medium text-muted-foreground">
                            Sent to
                        </span>
                    ) : null}
                    {canOpen ? (
                        <button
                            type="button"
                            onClick={() => onOpenPeer?.(peer)}
                            title={openTitle}
                            className="min-w-0 max-w-full truncate rounded-sm text-left text-sm font-semibold text-foreground outline-none transition-colors hover:text-primary hover:underline focus-visible:ring-2 focus-visible:ring-ring"
                        >
                            {displayName}
                        </button>
                    ) : (
                        <span className="min-w-0 max-w-full truncate text-sm font-semibold text-foreground">
                            {displayName}
                        </span>
                    )}
                    {showHandle ? (
                        <span className="min-w-0 truncate font-mono text-xs text-muted-foreground">
                            {handle}
                        </span>
                    ) : null}
                    {kindLabel ? (
                        <Badge variant={kindVariant}>{kindLabel}</Badge>
                    ) : null}
                    {environment && (
                        <Badge variant="secondary" className="max-w-full" title={environment.label}>
                            <Monitor aria-hidden="true" />
                            <span className="truncate">{environment.label}</span>
                            {!environment.reachable && ' · Unavailable'}
                        </Badge>
                    )}
                    {modelPill ? (
                        <Badge variant="secondary" className="max-w-full truncate font-mono">
                            {modelPill}
                        </Badge>
                    ) : null}
                    <span className="ml-auto flex shrink-0 items-center gap-1">
                        {message.length > 0 ? (
                            <span className="opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
                                <TranscriptCopyButton label={copyLabel} text={message} />
                            </span>
                        ) : null}
                        {formattedTime ? (
                            <time dateTime={timestamp} className="text-xs tabular-nums text-muted-foreground">
                                {formattedTime}
                            </time>
                        ) : null}
                    </span>
                </header>
                {request && (
                    <details className="mt-1 text-xs text-muted-foreground">
                        <summary className="w-fit cursor-pointer font-medium text-primary">{request.status ? requestLabels[request.status] : 'Related request'}</summary>
                        <code className="select-all break-all">{request.id}</code>{request.version && <> · Version {request.version}</>}
                    </details>
                )}
                <div className="mt-2 min-w-0 text-sm text-foreground">
                    <ProjectConversationMarkdown content={message} enableCodeCopy />
                </div>
            </article>
        </li>
    )
})
