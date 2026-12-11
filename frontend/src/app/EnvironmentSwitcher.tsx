import { useEffect } from 'react'
import { AlertTriangle, ChevronsUpDown, Laptop, Loader2, RefreshCw, Server } from 'lucide-react'
import { Dialog as DialogPrimitive } from 'radix-ui'
import { DisclosureSummary } from '@/components/app/disclosure-summary'
import { Button } from '@/components/ui/button'
import { useLiveThinkingStore } from '@/components/app/transcript/liveThinking'
import { resetModelOptionsCache } from '@/components/model-chooser/useModelOptions'
import { useRunJournalStore } from '@/features/runs/state/runJournalStore'
import {
    describeEnvironmentVersion,
    ENVIRONMENT_LINKS_CHANGED_EVENT,
    machineLabelFor,
    refreshLocalEnvironments,
    registerEnvironmentResetHandler,
    registerLocalRefreshListener,
    retrySelectedEnvironment,
    selectActiveMachineName,
    selectEnvironment,
    useActiveEnvironment,
} from '@/lib/activeEnvironment'
import { cn } from '@/lib/utils'
import { resetStoreForEnvironmentSwitch } from '@/store'
import { resetAttentionState } from './useAttention'

let resetHandlerRegistered = false

function ensureEnvironmentResetHandler() {
    if (resetHandlerRegistered) return
    resetHandlerRegistered = true
    registerEnvironmentResetHandler((targetEnvironmentId) => {
        resetStoreForEnvironmentSwitch(targetEnvironmentId === null)
        useRunJournalStore.setState({ byRunId: {} })
        useLiveThinkingStore.getState().clear()
        resetAttentionState()
        resetModelOptionsCache()
    })
}

export function EnvironmentBootstrap() {
    useEffect(() => {
        ensureEnvironmentResetHandler()
        const refresh = () => {
            void refreshLocalEnvironments()
        }
        refresh()
        window.addEventListener(ENVIRONMENT_LINKS_CHANGED_EVENT, refresh)
        const stopFocus = registerLocalRefreshListener('bootstrap')
        return () => {
            window.removeEventListener(ENVIRONMENT_LINKS_CHANGED_EVENT, refresh)
            stopFocus()
        }
    }, [])
    return null
}

/**
 * Top environment switcher bar. Hidden for single-machine users with no linked environments so
 * there is zero extra chrome until at least one remote Spark environment is linked.
 */
export function EnvironmentSwitcherBar() {
    const env = useActiveEnvironment()
    const {
        activeEnvironmentId,
        selectedEnvironmentId,
        status,
        links,
    } = env

    if (links.length === 0 && selectedEnvironmentId === null) {
        return null
    }

    const localLabel = machineLabelFor(env, null)
    const activeMachine = selectActiveMachineName(env)
    const machines: { id: string | null; label: string }[] = [
        { id: null, label: localLabel },
        ...links.map((link) => ({ id: link.environment_id, label: link.label || link.environment_id })),
    ]
    if (selectedEnvironmentId && !machines.some((machine) => machine.id === selectedEnvironmentId)) {
        machines.push({ id: selectedEnvironmentId, label: machineLabelFor(env, selectedEnvironmentId) })
    }
    const highlighted = status === 'checking' || status === 'ready' ? activeEnvironmentId : selectedEnvironmentId
    const selected = machines.find((machine) => machine.id === selectedEnvironmentId)
    const remote = highlighted !== null
    const highlightedLabel = highlighted === activeEnvironmentId
        ? activeMachine.name
        : machineLabelFor(env, highlighted)
    const current = remote ? `Remote · ${highlightedLabel}` : `Local · ${localLabel}`

    return (
        <div
            data-testid="environment-switcher"
            className={cn(
                'relative flex shrink-0 items-center justify-between gap-3 border-b px-3 py-1.5 text-xs text-foreground [overflow-wrap:anywhere] focus-within:ring-inset focus-within:ring-ring max-md:focus-within:ring-2',
                remote ? 'border-info/30 bg-info/10' : 'border-border bg-ground',
            )}
        >
            <div
                role="tablist"
                aria-label="Spark environments"
                className="hidden max-h-28 min-w-0 flex-wrap items-center gap-1 overflow-y-auto md:flex"
                onKeyDown={(event) => {
                    const tabs = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('button'))
                    const index = tabs.indexOf(event.target as HTMLButtonElement)
                    const next = { ArrowRight: index + 1, ArrowLeft: index - 1, Home: 0, End: tabs.length - 1 }[event.key]
                    if (next === undefined) return
                    event.preventDefault()
                    tabs[(next + tabs.length) % tabs.length].focus()
                }}
            >
                {machines.map(({ id, label }) => {
                    const Icon = id === null ? Laptop : Server
                    const isHighlighted = highlighted === id
                    return (
                        <button
                            key={id ?? 'local'}
                            type="button"
                            role="tab"
                            tabIndex={isHighlighted ? 0 : -1}
                            data-testid={`environment-tab-${id ?? 'local'}`}
                            aria-selected={isHighlighted}
                            onClick={() => void selectEnvironment(id)}
                            className={cn(
                                'inline-flex min-h-7 min-w-0 items-center gap-1.5 rounded-md border px-2.5 py-1 font-medium outline-none transition-colors focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring',
                                isHighlighted
                                    ? 'border-primary/30 bg-primary/10 font-semibold text-foreground'
                                    : 'border-transparent text-muted-foreground hover:bg-background/60 hover:text-foreground',
                            )}
                        >
                            <Icon aria-hidden="true" className="size-3.5 shrink-0" />
                            <span data-testid={isHighlighted && remote ? 'remote-environment-indicator' : undefined}>
                                {isHighlighted ? current : id === null ? `Local · ${label}` : label}
                            </span>
                        </button>
                    )
                })}
            </div>

            {status === 'checking' ? (
                <div role="status" data-testid="environment-checking" className="flex min-w-0 shrink-0 items-center gap-2 md:max-w-[45%]">
                    <Loader2 aria-hidden="true" className="size-4 shrink-0 animate-spin" />
                    <span className="truncate">Connecting to {selected?.label}…</span>
                </div>
            ) : (
                <span className="flex min-w-0 items-center gap-2 font-semibold md:hidden" aria-live="polite">
                    {remote
                        ? <Server aria-hidden="true" className="size-4 shrink-0 text-info" />
                        : <Laptop aria-hidden="true" className="size-4 shrink-0" />}
                    {current}
                </span>
            )}

            <label className="flex min-h-7 shrink-0 items-center gap-1 text-foreground md:hidden">
                Switch <ChevronsUpDown aria-hidden="true" className="size-4 shrink-0" />
                <select
                    aria-label="Switch machine"
                    className="absolute inset-0 size-full cursor-pointer bg-background text-foreground opacity-0 dark:scheme-dark"
                    value={selectedEnvironmentId ?? ''}
                    onChange={(event) => void selectEnvironment(event.target.value || null)}
                >
                    {machines.map(({ id, label }) => (
                        <option className="bg-background text-foreground" key={id ?? 'local'} value={id ?? ''}>
                            {label} ({id ? 'remote' : 'local'})
                        </option>
                    ))}
                </select>
            </label>
        </div>
    )
}

/**
 * Shown, with the workspace hidden but still mounted, when a linked environment fails its check: unreachable, a
 * rejected credential or another identity, or a `ui_api_version` / `protocol_version` this bundle does not speak.
 * A mounted one that failed stays behind it while another is checked or awaits approval, which it shows. It is a modal layer, with the
 * switcher bar, over any dialog the workspace left open, which waits under it; the dialog provider holds the ones asked
 * meanwhile behind it, and brings a question about leaving, such as a switch's confirmation, over it.
 */
export function RemoteEnvironmentGate() {
    const env = useActiveEnvironment()
    const { activeEnvironmentId, selectedEnvironmentId, status, error, localDescriptor, remoteDescriptor } = env
    // The mounted environment failed, and the one chosen is still checked, or passed and awaits approval.
    const switching = status === 'checking' || status === 'ready'
    const nameOf = (environmentId: string) => machineLabelFor(env, environmentId, 'the remote machine')
    const name = selectedEnvironmentId ? nameOf(selectedEnvironmentId) : 'this machine'
    // Back to the workspace still mounted, or to this machine when that is the one failing.
    const returnTo = selectedEnvironmentId === activeEnvironmentId ? null : activeEnvironmentId

    return (
        <DialogPrimitive.Root open>
            <DialogPrimitive.Portal>
                <DialogPrimitive.Content
                    aria-describedby={undefined}
                    // Keys pressed here stay here: shortcuts of the hidden workspace, such as the flow editor's undo, listen on the document.
                    onKeyDown={(event) => event.stopPropagation()}
                    className="fixed inset-0 z-50 flex flex-col bg-ground text-foreground antialiased outline-none"
                >
                    <EnvironmentSwitcherBar />
                    <main
                        data-testid="remote-environment-gate"
                        className="flex flex-1 min-h-0 flex-col items-center justify-center p-6 text-center outline-none"
                    >
                        <div className="max-h-full w-full max-w-md space-y-4 overflow-auto rounded-xl border border-border bg-background p-6 shadow-sm [overflow-wrap:anywhere]">
                            <div className="flex items-center justify-center gap-2 text-sm font-semibold text-foreground">
                                {switching
                                    ? <Loader2 aria-hidden="true" className="size-4 shrink-0 animate-spin" />
                                    : <AlertTriangle aria-hidden="true" className="size-4 shrink-0 text-warning" />}
                                <DialogPrimitive.Title asChild>
                                    <span>
                                        {status === 'checking' ? `Connecting to ${name}…`
                                            : status === 'ready' ? `Switching to ${name}…`
                                            : status === 'incompatible' ? `Version mismatch with ${name}`
                                            : `Couldn’t connect to ${name}`}
                                    </span>
                                </DialogPrimitive.Title>
                            </div>
                            {error ? (
                                <p role="alert" className="text-sm text-muted-foreground">
                                    {status === 'unreachable'
                                        ? 'Check that Spark is open on both machines, sharing is on and both machines are on the same network. Then retry.'
                                        : status === 'incompatible'
                                            ? 'Reload the page. If the versions still differ, update Spark on both machines.'
                                            : error}
                                </p>
                            ) : null}
                            {status === 'incompatible' ? (
                                <details className="space-y-3 text-xs text-muted-foreground">
                                    <DisclosureSummary className="justify-center py-1 text-xs text-muted-foreground">
                                        Version details
                                    </DisclosureSummary>
                                    <p>{error}</p>
                                    {localDescriptor && remoteDescriptor ? (
                                        <dl className="grid grid-cols-2 gap-2 rounded-lg border border-border bg-ground p-3 text-left text-xs">
                                            <div>
                                                <dt className="font-medium text-foreground">This Spark</dt>
                                                <dd className="text-muted-foreground">{describeEnvironmentVersion(localDescriptor)}</dd>
                                            </div>
                                            <div>
                                                <dt className="font-medium text-foreground">{name}</dt>
                                                <dd className="text-muted-foreground">{describeEnvironmentVersion(remoteDescriptor)}</dd>
                                            </div>
                                        </dl>
                                    ) : null}
                                </details>
                            ) : null}
                            <div className="flex flex-wrap justify-center gap-2">
                                {switching ? null : (
                                    <Button type="button" size="sm" variant="outline" onClick={() => void retrySelectedEnvironment()}>
                                        <RefreshCw aria-hidden="true" className="size-3.5 shrink-0" />
                                        Retry
                                    </Button>
                                )}
                                <Button
                                    type="button"
                                    size="sm"
                                    className="h-auto min-h-8 max-w-full whitespace-normal"
                                    onClick={() => void selectEnvironment(returnTo)}
                                >
                                    Return to {returnTo === null ? 'this machine' : nameOf(returnTo)}
                                </Button>
                            </div>
                        </div>
                    </main>
                </DialogPrimitive.Content>
            </DialogPrimitive.Portal>
        </DialogPrimitive.Root>
    )
}
