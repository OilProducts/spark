import { useEffect, useRef, useState, type FormEvent } from 'react'
import { flushSync } from 'react-dom'
import { Server } from 'lucide-react'
import { useDialogController } from '@/components/app/dialog-controller'
import { SectionHeading } from '@/components/app/section-heading'
import { Button } from '@/components/ui/button'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import {
    friendlyMachineError,
    isTransientConnectError,
    parseInvitePreview,
    revealElement,
    type InvitePreview,
} from '../services/machinesService'
import { EMPTY_FEEDBACK, SectionFeedback, type FeedbackState } from './SectionFeedback'

type StagedInvite = {
    invite: string
    preview: InvitePreview
}

type ConnectMachineSectionProps = {
    isLocalEnvironment: boolean
    machineName: string
    busy: boolean
    resetKey: number
    onBusyChange: (busy: boolean) => void
    onConnect: (invite: string) => Promise<string>
}

export function ConnectMachineSection({
    isLocalEnvironment,
    machineName,
    busy,
    resetKey,
    onBusyChange,
    onConnect,
}: ConnectMachineSectionProps) {
    const { confirm } = useDialogController()
    const [rawInput, setRawInput] = useState('')
    const [staged, setStaged] = useState<StagedInvite | null>(null)
    const [feedback, setFeedback] = useState<FeedbackState>(EMPTY_FEEDBACK)
    const inputRef = useRef<HTMLInputElement | null>(null)
    const connectButtonRef = useRef<HTMLButtonElement | null>(null)
    const mountedRef = useRef(true)

    useEffect(() => {
        mountedRef.current = true
        return () => {
            mountedRef.current = false
        }
    }, [])

    useEffect(() => {
        setFeedback((prev) => (prev.status ? { ...prev, status: null } : prev))
    }, [resetKey])

    const handleInputChange = (value: string) => {
        setFeedback(EMPTY_FEEDBACK)
        try {
            const preview = parseInvitePreview(value)
            flushSync(() => {
                setStaged({ invite: value.trim(), preview })
                setRawInput('')
            })
            connectButtonRef.current?.focus()
        } catch {
            setRawInput(value)
        }
    }

    const confirmAndConnect = async (candidate: StagedInvite, trigger: HTMLElement | null) => {
        const confirmed = await confirm({
            title: isLocalEnvironment
                ? `Connect to ${candidate.preview.display_name}?`
                : `Connect ${machineName} to ${candidate.preview.display_name}?`,
            description: isLocalEnvironment
                ? `You will be able to open projects and run tasks on ${candidate.preview.display_name} from here. ${candidate.preview.display_name} will not get access to this machine.`
                : `You will be able to open projects and run tasks on ${candidate.preview.display_name} from ${machineName}. ${candidate.preview.display_name} will not get access to ${machineName}.`,
            confirmLabel: 'Connect',
            focusConfirm: true,
            cancelLabel: 'Cancel',
        })
        if (!confirmed) {
            if (trigger?.isConnected) window.setTimeout(() => { if (trigger.isConnected) trigger.focus() }, 0)
            return
        }
        onBusyChange(true)
        setFeedback({ progress: `Connecting to ${candidate.preview.display_name}…` })
        let focusTarget: 'input' | 'connect' | null = null
        try {
            const connectedName = await onConnect(candidate.invite)
            if (!mountedRef.current) return
            flushSync(() => {
                setStaged(null)
                setRawInput('')
                setFeedback({ status: `Connected to ${connectedName}.` })
            })
            focusTarget = 'input'
        } catch (err) {
            if (!mountedRef.current) return
            const message = friendlyMachineError(err, 'connect-invite')
            if (isTransientConnectError(err)) {
                // Keep the parsed invite in React state for retry without rendering the secret in the DOM.
                flushSync(() => {
                    setFeedback({ error: message })
                })
                focusTarget = 'connect'
            } else {
                // Clear expired, used, or rejected invite secrets immediately.
                flushSync(() => {
                    setStaged(null)
                    setRawInput('')
                    setFeedback({ error: message })
                })
                focusTarget = 'input'
            }
        } finally {
            flushSync(() => onBusyChange(false))
            if (mountedRef.current && (!document.activeElement || document.activeElement === document.body)) {
                if (focusTarget === 'connect') connectButtonRef.current?.focus()
                else if (focusTarget === 'input') inputRef.current?.focus()
            }
        }
    }

    const handleFormSubmit = (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        if (busy) return
        let preview: InvitePreview
        try {
            preview = parseInvitePreview(rawInput)
        } catch (err) {
            setFeedback({ error: err instanceof Error ? err.message : 'That invite is invalid.' })
            inputRef.current?.focus()
            return
        }
        const candidate: StagedInvite = { invite: rawInput.trim(), preview }
        flushSync(() => {
            setStaged(candidate)
            setRawInput('')
        })
        void confirmAndConnect(candidate, connectButtonRef.current)
    }

    const handleClear = () => {
        flushSync(() => {
            setStaged(null)
            setRawInput('')
            setFeedback(EMPTY_FEEDBACK)
        })
        inputRef.current?.focus()
    }

    return (
        <section className="space-y-2">
            <SectionHeading as="h3">
                {isLocalEnvironment ? 'Connect to another machine' : `Connect ${machineName} to another machine`}
            </SectionHeading>
            <p className="text-xs text-muted-foreground">
                Create an invite on the other machine in Settings → System → Machines.
            </p>

            {staged ? (
                <div
                    ref={revealElement}
                    aria-live="polite"
                    className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-info/30 bg-info/10 p-3"
                >
                    <div className="flex min-w-0 items-center gap-2">
                        <Server aria-hidden="true" className="size-4 shrink-0 text-info" />
                        <span className="text-sm text-foreground">
                            Invite from <strong>{staged.preview.display_name}</strong>
                        </span>
                    </div>
                    <div className="flex shrink-0 flex-wrap items-center gap-2">
                        <Button
                            ref={connectButtonRef}
                            type="button"
                            size="sm"
                            disabled={busy}
                            onClick={(event) => void confirmAndConnect(staged, event.currentTarget)}
                        >
                            Connect
                        </Button>
                        <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            disabled={busy}
                            onClick={handleClear}
                        >
                            Clear
                        </Button>
                    </div>
                </div>
            ) : (
                <form className="flex items-end gap-2" aria-label="Connect to a machine" onSubmit={handleFormSubmit}>
                    <Field className="min-w-0 flex-1">
                        <FieldLabel className="sr-only" htmlFor="connect-invite">Paste an invite</FieldLabel>
                        <Input
                            ref={inputRef}
                            id="connect-invite"
                            name="invite"
                            type="text"
                            value={rawInput}
                            spellCheck={false}
                            autoCapitalize="none"
                            autoComplete="off"
                            placeholder="Paste an invite"
                            disabled={busy}
                            aria-invalid={Boolean(feedback.error)}
                            aria-describedby={feedback.error ? 'connect-invite-error' : undefined}
                            onChange={(event) => handleInputChange(event.target.value)}
                        />
                    </Field>
                    <Button type="submit" disabled={busy}>Connect</Button>
                </form>
            )}

            <SectionFeedback feedback={feedback} errorId="connect-invite-error" />
        </section>
    )
}
