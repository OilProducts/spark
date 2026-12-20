import { useMemo, type ReactNode } from 'react'
import { RefreshCw } from 'lucide-react'

import { UsageLimits, usageTone } from '@/app/UsageLimits'
import { useUsage } from '@/app/useUsage'
import { InlineError } from '@/components/app/inline-error'
import { StatusPill } from '@/components/app/status'
import { EMPTY_MODEL_SETTINGS, effortLabel, effectiveModelSettings, resolveModelSettings } from '@/components/model-chooser/modelSelection'
import { useModelOptions } from '@/components/model-chooser/useModelOptions'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { AgentGraph } from '@/features/overview/AgentGraph'
import { selectActiveMachineName, useActiveEnvironment } from '@/lib/activeEnvironment'
import type { ModelSettings } from '@/lib/api/settingsApi'
import type { ConversationChatMode, ConversationTurnResponse } from '@/lib/api/workspaceApi'
import { formatCompactCount } from '@/lib/format'
import { cn } from '@/lib/utils'
import { useStore } from '@/store'

import type { ConversationInstructionsController } from '../hooks/useConversationInstructions'
import { formatConversationAgeShort, formatConversationTimestamp, type NormalizedConversationRecord } from '../model/projectsHomeState'
import { bundledSkills } from '../model/slashCommands'
import { latestAssistantTurn, latestContextUsage, type ContextUsage } from './ContextMeter'

export type ChatCommandDialogKind = 'agents' | 'usage' | 'context' | 'status' | 'skills'

export interface ChatCommandDialogProps {
    command: ChatCommandDialogKind | null
    onClose: () => void
    activeProjectLabel?: string | null
    activeProjectPath?: string | null
    hasOpenChat?: boolean
    activeConversationId?: string | null
    activeConversationTitle?: string | null
    activeConversationHandle?: string | null
    activeConversationUpdatedAt?: string | null
    inboxPaused?: boolean
    conversationInstructions?: ConversationInstructionsController | null
    activeChatMode?: ConversationChatMode
    contextUsage?: ContextUsage | null
    modelSettings?: ModelSettings
    inheritedModelSettings?: ModelSettings
    modelSettingsSource?: 'workspace' | 'conversation'
    chatModelAvailabilityMessage?: string | null
}

type TokenCounts = { input?: number; cached?: number; output?: number; total: number }

const num = (value: unknown) => (typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : undefined)
const obj = (value: unknown) => (value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : null)

function readCounts(raw: Record<string, unknown> | null, camel: boolean): TokenCounts | null {
    if (!raw) return null
    const input = num(raw[camel ? 'inputTokens' : 'input_tokens'])
    const output = num(raw[camel ? 'outputTokens' : 'output_tokens'])
    const cached = num(raw[camel ? 'cachedInputTokens' : 'cached_input_tokens'])
    const total = num(raw[camel ? 'totalTokens' : 'total_tokens']) ?? (input !== undefined || output !== undefined ? (input ?? 0) + (output ?? 0) : undefined)
    return total === undefined ? null : { input, cached, output, total }
}

/** Reads recent defensible token counts from loaded assistant turns without estimating billing or guessing thread boundaries. */
export function readConversationUsage(turns: Array<ConversationTurnResponse | undefined>) {
    const assistantTurns = turns.filter((turn): turn is ConversationTurnResponse => turn?.role === 'assistant')
    let flatTotal = 0
    let flatTurns = 0
    let hasCodex = false
    let latest: { label: string; counts: TokenCounts; threadTotal?: TokenCounts } | null = null

    for (const turn of assistantTurns) {
        const usage = obj(turn.token_usage)
        if (!usage) continue
        const codexTotal = readCounts(obj(usage.total), true)
        const codexLast = readCounts(obj(usage.last), true)
        if (codexTotal || codexLast) {
            hasCodex = true
            latest = codexLast
                ? { label: 'Latest reported request', counts: codexLast, threadTotal: codexTotal ?? undefined }
                : { label: 'Latest reported thread total', counts: codexTotal! }
            continue
        }
        const flat = readCounts(usage, false)
        if (!flat) continue
        flatTotal += flat.total
        flatTurns += 1
        latest = { label: 'Latest reported turn', counts: flat }
    }

    return {
        latest,
        loadedFlatTotal: !hasCodex && flatTurns > 0 ? { total: flatTotal, turns: flatTurns } : null,
    }
}

const formatCounts = ({ input, cached, output, total }: TokenCounts) => [
    `${formatCompactCount(total)} total`,
    input !== undefined ? `${formatCompactCount(input)} in` : null,
    output !== undefined ? `${formatCompactCount(output)} out` : null,
    cached ? `${formatCompactCount(cached)} cached` : null,
].filter(Boolean).join(' · ')

function Row({ label, children, mono = false }: { label: string; children: ReactNode; mono?: boolean }) {
    return (
        <div className="flex flex-col gap-0.5 border-b border-border/60 py-1.5 last:border-b-0 sm:flex-row sm:items-baseline sm:justify-between sm:gap-4">
            <dt className="shrink-0 text-xs text-muted-foreground">{label}</dt>
            <dd className={cn('min-w-0 break-words text-sm text-foreground sm:text-right', mono && 'font-mono text-xs break-all')}>{children}</dd>
        </div>
    )
}

function ScopeNote({ hasOpenChat, hasOlderMessages, loadedMessages }: { hasOpenChat: boolean; hasOlderMessages: boolean; loadedMessages: number }) {
    if (!hasOpenChat) return <p data-testid="chat-command-history-scope" data-scope="new" className="text-xs text-muted-foreground">New chat — no messages sent yet.</p>
    if (hasOlderMessages) {
        return (
            <div data-testid="chat-command-history-scope" data-scope="partial" className="flex flex-wrap items-center gap-2 rounded-md border border-warning/30 bg-warning/5 px-2.5 py-1.5 text-xs">
                <StatusPill tone="warning">Partial history</StatusPill>
                <span>Only the latest {loadedMessages} loaded {loadedMessages === 1 ? 'message is' : 'messages are'} shown. Older messages are not loaded.</span>
            </div>
        )
    }
    return (
        <p data-testid="chat-command-history-scope" data-scope="full" className="text-xs text-muted-foreground">
            Full loaded history ({loadedMessages} {loadedMessages === 1 ? 'message' : 'messages'}).
        </p>
    )
}

function UsageQuotas() {
    const { accounts, check } = useUsage()
    return (
        <section data-testid="chat-usage-quotas" className="space-y-2 border-t border-border/70 pt-3">
            <div className="flex items-center justify-between gap-2">
                <h3 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">Account plan limits</h3>
                <Button type="button" variant="ghost" size="xs" onClick={check}>
                    <RefreshCw aria-hidden="true" className="size-3" />Refresh
                </Button>
            </div>
            <UsageLimits accounts={accounts} />
        </section>
    )
}

function StatusBody(props: Omit<ChatCommandDialogProps, 'command' | 'onClose'> & {
    record: NormalizedConversationRecord | null
    isUnavailable: boolean
    orderedTurns: ConversationTurnResponse[]
    effectiveContext: ContextUsage | null
    postCompact: boolean
}) {
    const machine = selectActiveMachineName(useActiveEnvironment())
    const discovery = useModelOptions(props.activeProjectPath ?? null)
    const git = useStore((state) => (props.activeProjectPath ? state.homeProjectGitMetadataByPath[props.activeProjectPath] ?? null : null))
    const base = props.modelSettings ?? EMPTY_MODEL_SETTINGS
    const fallback: ModelSettings = { provider: props.record?.provider ?? null, model: props.record?.model ?? null, reasoning_effort: props.record?.reasoning_effort ?? null }
    const resolved = resolveModelSettings(effectiveModelSettings(base, props.inheritedModelSettings ?? (base.provider ? undefined : fallback)), discovery)
    const running = props.orderedTurns.some((turn) => turn.role === 'assistant' && (turn.status === 'pending' || turn.status === 'streaming'))
    const handle = props.activeConversationHandle || props.record?.conversation_handle || null
    const updatedAt = props.activeConversationUpdatedAt || props.record?.updated_at || null
    const instructions = props.conversationInstructions?.savedInstructions ?? props.record?.instructions ?? ''
    const source = (props.modelSettingsSource ?? (base.provider ? 'conversation' : 'workspace')) === 'conversation' ? 'this chat' : 'workspace default'
    const gitText = [git?.branch, git?.commit?.slice(0, 7)].filter(Boolean).join(' · ')
    const modelText = [
        resolved.providerDisplay || resolved.provider,
        resolved.provider ? (resolved.model || 'Provider default') : null,
        resolved.effort ? effortLabel(resolved.effort) : null,
    ].filter(Boolean).join(' · ') || 'Not selected'

    return (
        <div data-testid="chat-status-summary" className="space-y-3">
            <div className="flex flex-wrap items-center gap-2">
                <StatusPill tone={props.isUnavailable ? 'destructive' : !props.hasOpenChat ? 'muted' : running ? 'info' : 'success'}>
                    {props.isUnavailable ? 'Unavailable' : !props.hasOpenChat ? 'New chat' : running ? 'Running turn' : 'Ready'}
                </StatusPill>
                <StatusPill tone={props.activeChatMode === 'plan' ? 'info' : 'muted'}>
                    {props.activeChatMode === 'plan' ? 'Plan mode' : 'Chat mode'}
                </StatusPill>
                {props.inboxPaused ? <StatusPill tone="warning">Inbox paused</StatusPill> : null}
            </div>
            {props.chatModelAvailabilityMessage ? <InlineError dense>{props.chatModelAvailabilityMessage}</InlineError> : null}
            <dl>
                <Row label="Chat">{props.activeConversationTitle || props.record?.title || (props.hasOpenChat ? 'Untitled chat' : 'New chat')}</Row>
                <Row label="Chat ID" mono={Boolean(handle)}>{handle ?? (props.hasOpenChat ? 'Pending' : 'Assigned on first message')}</Row>
                <Row label="Model">{modelText} ({source})</Row>
                <Row label="Instructions">{instructions.trim() ? `Pinned${props.conversationInstructions?.isDirty ? ' (unsaved edits)' : ''}` : machine.isRemote ? 'Local chats only' : 'None'}</Row>
                <Row label="Project">{props.activeProjectLabel || 'No project selected'}</Row>
                {props.activeProjectPath ? <Row label="Path" mono>{props.activeProjectPath}</Row> : null}
                {gitText ? <Row label="Git" mono>{gitText}</Row> : null}
                <Row label="Machine">{machine.isRemote ? `${machine.name} (linked)` : `${machine.name} (this machine)`}</Row>
                <Row label="Context">{props.postCompact ? 'Fresh on next turn (compacted)' : props.effectiveContext ? (props.effectiveContext.used_tokens !== undefined ? `${formatCompactCount(props.effectiveContext.used_tokens)} / ${formatCompactCount(props.effectiveContext.window_tokens)} (${Math.round((props.effectiveContext.used_tokens / props.effectiveContext.window_tokens) * 100)}%)` : `Window ${formatCompactCount(props.effectiveContext.window_tokens)}`) : 'Not reported yet'}</Row>
                {updatedAt ? <Row label="Updated">{formatConversationTimestamp(updatedAt)}{formatConversationAgeShort(updatedAt) ? ` (${formatConversationAgeShort(updatedAt)})` : ''}</Row> : null}
            </dl>
            <ScopeNote hasOpenChat={Boolean(props.hasOpenChat)} hasOlderMessages={Boolean(props.record?.olderCursor)} loadedMessages={props.orderedTurns.length} />
        </div>
    )
}

const META: Record<Exclude<ChatCommandDialogKind, 'agents'>, { title: string; description: string }> = {
    status: { title: 'Chat status', description: 'Current chat, model, project, machine and loaded history.' },
    context: { title: 'Context', description: 'Latest reported context window and loaded conversation scope.' },
    usage: { title: 'Usage', description: 'Recent reported token usage and provider plan limits.' },
    skills: { title: 'Bundled skills', description: 'Reusable Spark skills you can ask the agent to use by name.' },
}

export function ChatCommandDialog(props: ChatCommandDialogProps) {
    const { command, onClose, activeConversationId = null, hasOpenChat = false } = props
    const record = useStore((state) => (activeConversationId ? state.homeConversationCache.conversationsById[activeConversationId] ?? null : null))
    const isUnavailable = useStore((state) => (activeConversationId ? Boolean(state.homeConversationCache.unavailableConversationIds?.[activeConversationId]) : false))
    const orderedTurns = useMemo(
        () => (record?.orderedTurnIds ?? []).map((id) => record?.turnsById[id]).filter((turn): turn is ConversationTurnResponse => Boolean(turn)),
        [record],
    )

    if (!command) return null

    if (command === 'agents') {
        const graphConversationId = hasOpenChat && activeConversationId && !isUnavailable && record?.revision !== '0' ? activeConversationId : undefined
        return <AgentGraph conversationId={graphConversationId} open onOpenChange={(next) => { if (!next) onClose() }} showTrigger={false} />
    }

    const meta = META[command]
    const postCompact = latestAssistantTurn(orderedTurns)?.checkpoint === true
    const effectiveContext = postCompact ? null : (props.contextUsage ?? latestContextUsage(orderedTurns))
    const hasOlderMessages = Boolean(record?.olderCursor)
    const pct = effectiveContext?.used_tokens !== undefined ? Math.min(100, Math.round((effectiveContext.used_tokens / effectiveContext.window_tokens) * 100)) : null
    const usage = command === 'usage' ? readConversationUsage(orderedTurns) : null

    return (
        <Dialog open onOpenChange={(next) => { if (!next) onClose() }}>
            <DialogContent data-testid="chat-command-dialog" data-command={command} className="flex max-h-[85dvh] flex-col gap-0 overflow-hidden p-0 sm:max-w-lg">
                <DialogHeader className="shrink-0 border-b border-border/70 px-5 py-4 pr-12 text-left">
                    <DialogTitle>{meta.title}</DialogTitle>
                    <DialogDescription>{meta.description}</DialogDescription>
                </DialogHeader>

                <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-5 py-4">
                    {command === 'status' ? (
                        <StatusBody {...props} record={record} isUnavailable={isUnavailable} orderedTurns={orderedTurns} effectiveContext={effectiveContext} postCompact={postCompact} />
                    ) : command === 'context' ? (
                        <div data-testid="chat-context-summary" className="space-y-3">
                            <div className="rounded-md border border-border bg-muted/20 p-3">
                                {postCompact ? (
                                    <p className="text-sm">Compacted into a checkpoint. The next turn will start with fresh context from this summary.</p>
                                ) : effectiveContext ? (
                                    effectiveContext.used_tokens !== undefined && pct !== null ? (
                                        <div className="space-y-2">
                                            <div className="flex flex-wrap items-baseline justify-between gap-2 text-sm">
                                                <strong className="tabular-nums">{formatCompactCount(effectiveContext.used_tokens)} / {formatCompactCount(effectiveContext.window_tokens)} tokens</strong>
                                                <span className="tabular-nums text-muted-foreground">{pct}% used</span>
                                            </div>
                                            <div role="progressbar" aria-label="Context window usage" aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct} className="h-2 overflow-hidden rounded-full bg-muted">
                                                <div className={cn('h-full', usageTone(pct))} style={{ width: `${pct}%` }} />
                                            </div>
                                        </div>
                                    ) : (
                                        <p className="text-sm">Window size <strong className="tabular-nums">{formatCompactCount(effectiveContext.window_tokens)} tokens</strong>. Current occupancy was not reported by the latest turn.</p>
                                    )
                                ) : (
                                    <p className="text-sm text-muted-foreground">{hasOpenChat ? 'No context window data reported by an assistant turn yet.' : 'No context data yet. Send a message to start this chat.'}</p>
                                )}
                            </div>
                            <ScopeNote hasOpenChat={hasOpenChat} hasOlderMessages={hasOlderMessages} loadedMessages={orderedTurns.length} />
                            {!postCompact ? (
                                <p className="text-xs text-muted-foreground">Use <code className="rounded bg-muted px-1 py-0.5 font-mono">/compact</code> to summarize context for future turns while keeping the visible transcript.</p>
                            ) : null}
                        </div>
                    ) : command === 'usage' ? (
                        <div className="space-y-4">
                            <section data-testid="chat-usage-tokens" className="space-y-2">
                                <h3 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">This chat</h3>
                                <ScopeNote hasOpenChat={hasOpenChat} hasOlderMessages={hasOlderMessages} loadedMessages={orderedTurns.length} />
                                {usage?.latest ? (
                                    <dl>
                                        <Row label={usage.latest.label}><span className="tabular-nums">{formatCounts(usage.latest.counts)}</span></Row>
                                        {usage.latest.threadTotal ? <Row label="Reported thread total"><span className="tabular-nums">{formatCounts(usage.latest.threadTotal)}</span></Row> : null}
                                        {usage.loadedFlatTotal ? (
                                            <Row label={`Reported assistant turns (${usage.loadedFlatTotal.turns})`}>
                                                <span className="tabular-nums">{formatCompactCount(usage.loadedFlatTotal.total)} tokens</span>
                                            </Row>
                                        ) : null}
                                    </dl>
                                ) : (
                                    <p className="text-sm text-muted-foreground">{hasOpenChat ? 'No token usage reported for loaded assistant turns yet.' : 'No token usage yet.'}</p>
                                )}
                            </section>
                            <UsageQuotas />
                        </div>
                    ) : (
                        <div className="space-y-3">
                            <p className="text-xs text-muted-foreground">Ask the agent to use a skill by name in a normal message (for example, “Use the verify skill to check this change”).</p>
                            <ul data-testid="chat-skills-list" className="divide-y divide-border/70 rounded-md border border-border/70">
                                {bundledSkills.map((skill) => (
                                    <li key={skill.name} data-testid="chat-skill-item" data-skill={skill.name} className="flex flex-col gap-0.5 px-3 py-2">
                                        <span className="font-mono text-xs font-semibold text-foreground">{skill.name}</span>
                                        <span className="text-sm text-muted-foreground">{skill.description}</span>
                                    </li>
                                ))}
                            </ul>
                        </div>
                    )}
                </div>

                <DialogFooter className="shrink-0 border-t border-border/70 px-5 py-3">
                    <Button type="button" variant="outline" onClick={onClose} className="max-sm:min-h-10">Done</Button>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    )
}
