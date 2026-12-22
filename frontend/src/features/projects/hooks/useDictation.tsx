import { useCallback, useLayoutEffect, useRef, useState, type KeyboardEvent, type RefObject } from 'react'
import { Mic, MicOff } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { InlineError } from '@/components/app/inline-error'
import { getActiveEnvironmentState, isWorkspaceBlocked, subscribeActiveEnvironment } from '@/lib/activeEnvironment'
import { getTauriInvoke } from '@/lib/tauri'
import { randomHexId } from '@/lib/utils'
import type { ChatComposer } from '../components/ChatPane'

const messages = {
    idle: '',
    offer: 'Download NVIDIA Parakeet TDT v3 once (466 MiB) to dictate offline on this device.',
    installing: 'Downloading the dictation model…',
    installed: 'Ready to dictate offline. Select the microphone to start.',
    starting: 'Starting dictation…',
    recording: 'Recording on this device · Stops after 60 seconds',
    transcribing: 'Transcribing on this device…',
}
type Attempt = { session: string, cancelNative?: () => void, timer?: number }

function visible(field: HTMLTextAreaElement | null): field is HTMLTextAreaElement {
    const environment = getActiveEnvironmentState()
    return !!field && !document.hidden && environment.status === 'ready'
        && !isWorkspaceBlocked(environment) && field.getClientRects().length > 0
}

export function useDictation(composer: ChatComposer | undefined, input: RefObject<HTMLTextAreaElement | null>) {
    const invoke = getTauriInvoke()
    const scope = composer?.inputDisabled ? undefined : composer?.dictationScope
    const attempt = useRef<Attempt | null>(null)
    const [phase, setPhase] = useState<keyof typeof messages>('idle')
    const [error, setError] = useState('')
    const recording = phase === 'recording'
    const busy = recording || phase === 'starting' || phase === 'transcribing'

    const cancel = useCallback(() => {
        const current = attempt.current
        attempt.current = null
        setPhase('idle')
        setError('')
        if (!current) return
        window.clearTimeout(current.timer)
        current.cancelNative?.()
    }, [])

    useLayoutEffect(() => {
        const field = input.current
        if (!invoke || !scope || !field) return
        // Other views and subagent tabs can hide the composer without unmounting it.
        const check = () => {
            if (!visible(field)) cancel()
        }
        const observer = new ResizeObserver(check)
        observer.observe(field)
        const unsubscribe = subscribeActiveEnvironment(check)
        document.addEventListener('visibilitychange', check)
        window.addEventListener('pagehide', cancel)
        return () => {
            observer.disconnect()
            unsubscribe()
            document.removeEventListener('visibilitychange', check)
            window.removeEventListener('pagehide', cancel)
            cancel()
        }
    }, [cancel, input, invoke, scope])

    if (!invoke || !scope || !composer) return {}

    const fail = (current: Attempt, reason: unknown) => {
        if (attempt.current !== current) return
        attempt.current = null
        setPhase('idle')
        setError(String(reason))
    }

    const stop = async (current: Attempt) => {
        if (attempt.current !== current || current.timer === undefined) return
        window.clearTimeout(current.timer)
        current.timer = undefined
        setPhase('transcribing')
        input.current?.focus()
        try {
            const text = (await invoke<string>('desktop_dictation_stop', { session: current.session })).trim()
            if (attempt.current !== current) return
            const field = input.current
            if (!visible(field)) return cancel()
            if (!text) return fail(current, 'No speech detected. Try again.')
            // Read the current draft and selection, including edits made during recognition.
            const left = field.value.slice(0, field.selectionStart)
            const right = field.value.slice(field.selectionEnd)
            const prefix = /\S$/.test(left) && !/^[.,!?]/.test(text) ? ' ' : ''
            const suffix = /^[\p{L}\p{N}]/u.test(right) ? ' ' : ''
            field.setRangeText(prefix + text + suffix, field.selectionStart, field.selectionEnd, 'end')
            composer.onDraftChange(field.value)
            field.focus()
            attempt.current = null
            setPhase('idle')
        } catch (reason) {
            fail(current, reason)
        }
    }

    const start = async (install = false) => {
        if (attempt.current || !visible(input.current)) return
        const current: Attempt = { session: randomHexId() }
        attempt.current = current
        setError('')
        input.current?.focus()
        try {
            if (install) {
                setPhase('installing')
                await invoke('desktop_dictation_install')
                if (attempt.current === current) {
                    attempt.current = null
                    setPhase('installed')
                }
                return
            }
            setPhase('starting')
            const ready = await invoke<boolean>('desktop_dictation_ready')
            if (attempt.current !== current) return
            if (!visible(input.current)) return cancel()
            if (!ready) {
                attempt.current = null
                setPhase('offer')
                return
            }
            current.cancelNative = () => {
                void invoke('desktop_dictation_cancel', { session: current.session })
                    .catch(reason => console.error('Failed to cancel dictation', reason))
            }
            await invoke('desktop_dictation_start', { session: current.session })
            // Cancellation can reach the native side before start takes ownership.
            if (attempt.current !== current) return current.cancelNative()
            if (!visible(input.current)) return cancel()
            setPhase('recording')
            current.timer = window.setTimeout(() => void stop(current), 60_000)
        } catch (reason) {
            fail(current, reason)
        }
    }

    const toggle = () => {
        if (recording && attempt.current) void stop(attempt.current)
        else if (phase !== 'offer') void start()
    }
    const onKeyDown = (event: KeyboardEvent<HTMLFormElement>) => {
        if (event.nativeEvent.isComposing || event.keyCode === 229 || !event.currentTarget.contains(event.target as Node)) return
        if (event.key === 'Escape' && phase !== 'installing' && (phase !== 'idle' || error)) {
            event.preventDefault()
            event.stopPropagation()
            cancel()
        } else if ((event.ctrlKey || event.metaKey) && event.shiftKey && !event.altKey && event.key.toLowerCase() === 'm') {
            event.preventDefault()
            if (!event.repeat) toggle()
        }
    }
    const label = recording ? 'Stop dictation' : 'Start dictation'
    return {
        busy, onKeyDown,
        button: (
            <Button type="button" variant={recording ? 'destructive' : 'ghost'} size="icon-sm"
                aria-label={label} aria-keyshortcuts="Control+Shift+M Meta+Shift+M"
                title={label + ' (Ctrl+Shift+M or ⌘⇧M)'} disabled={phase === 'offer' || phase === 'installing' || (busy && !recording)}
                onClick={toggle}>
                {recording ? <MicOff /> : <Mic />}
            </Button>
        ),
        notice: error ? <InlineError dense className="mx-2 w-auto">{error}</InlineError> : phase !== 'idle' && (
            <div className="mx-2 mt-1 flex flex-wrap items-center gap-2 rounded-lg bg-background px-2 py-1 text-xs">
                {recording && <span className="size-2 rounded-full bg-destructive" />}
                <span role="status" className="min-w-32 flex-1">{messages[phase]}</span>
                {phase === 'offer' && <Button type="button" size="xs" onClick={() => void start(true)}>Download</Button>}
                {phase !== 'installing' && <Button type="button" size="xs" variant="ghost" onClick={cancel}>
                    {busy ? 'Cancel (Esc)' : phase === 'offer' ? 'Not now' : 'Dismiss'}
                </Button>}
            </div>
        ),
    }
}
