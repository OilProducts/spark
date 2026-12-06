import { memo } from 'react'
import { Flag, MessageSquare, Network } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { ProjectConversationMarkdown } from '@/features/projects/components/ProjectConversationMarkdown'
import type { PeerMessageSender } from '@/features/missions/model/missionModel'
import { TranscriptCopyButton } from './TranscriptCopyButton'

function senderKindMeta(kind: string) {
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
 * An incoming peer `thread.message` rendered in group-chat style: clickable sender identity,
 * kind and model badges, timestamp, copy button, and full Markdown body.
 */
export const PeerMessageRow = memo(function PeerMessageRow({
    sender,
    message,
    timestamp,
    formatTimestamp,
    onOpenSender,
    testId = 'peer-message',
}: {
    sender: PeerMessageSender
    message: string
    timestamp: string
    formatTimestamp: (value: string) => string
    onOpenSender?: (sender: PeerMessageSender) => void
    testId?: string
}) {
    const displayName = sender.title || sender.conversationHandle || sender.label || sender.conversationId || 'Peer conversation'
    const handle = sender.conversationHandle
    const showHandle = Boolean(handle && handle !== displayName)
    const { label: kindLabel, variant: kindVariant, Icon: KindIcon } = senderKindMeta(sender.conversationKind)
    const modelPill = formatModelPill(sender.provider, sender.model)
    const canOpen = Boolean(onOpenSender && sender.conversationId && sender.projectPath)
    const formattedTime = timestamp ? (formatTimestamp(timestamp) || timestamp) : ''
    const openTitle = `Open ${displayName}${showHandle ? ` (${handle})` : ''}`

    return (
        <li className="flex min-w-0 justify-start">
            <article
                data-testid={testId}
                aria-label={`Message from ${displayName}`}
                className="group min-w-0 w-full max-w-[72ch] rounded-xl border border-border bg-muted/40 px-3.5 py-2.5 text-foreground"
            >
                <header className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                    <span
                        aria-hidden="true"
                        className="flex size-5.5 shrink-0 items-center justify-center rounded-md border border-border bg-background text-muted-foreground"
                    >
                        <KindIcon className="size-3.5" />
                    </span>
                    {canOpen ? (
                        <button
                            type="button"
                            onClick={() => onOpenSender?.(sender)}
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
                    {modelPill ? (
                        <Badge variant="secondary" className="max-w-full truncate font-mono">
                            {modelPill}
                        </Badge>
                    ) : null}
                    <span className="ml-auto flex shrink-0 items-center gap-1">
                        {message.length > 0 ? (
                            <span className="opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
                                <TranscriptCopyButton label={`Copy message from ${displayName}`} text={message} />
                            </span>
                        ) : null}
                        {formattedTime ? (
                            <time dateTime={timestamp} className="text-xs tabular-nums text-muted-foreground">
                                {formattedTime}
                            </time>
                        ) : null}
                    </span>
                </header>
                <div className="mt-2 min-w-0 text-sm text-foreground">
                    <ProjectConversationMarkdown content={message} enableCodeCopy />
                </div>
            </article>
        </li>
    )
})
