import { useEffect, useState } from 'react'
import { Check, Copy, Loader2 } from 'lucide-react'
import { InlineError } from '@/components/app/inline-error'
import { Button } from '@/components/ui/button'
import { revealElement } from '../services/machinesService'

export type FeedbackState = {
    progress?: string | null
    status?: string | null
    srOnlyStatus?: boolean
    error?: string | null
}

export const EMPTY_FEEDBACK: FeedbackState = {}

export function SectionFeedback({
    feedback,
    listingError,
    errorId,
    scroll = true,
}: {
    feedback?: FeedbackState
    listingError?: string | null
    errorId?: string
    scroll?: boolean
}) {
    const progress = feedback?.progress ?? null
    const status = feedback?.status ?? null
    const srOnlyStatus = feedback?.srOnlyStatus === true
    const error = feedback?.error ?? null
    return (
        <>
            {progress && !status && !error ? (
                <p
                    role="status"
                    ref={scroll ? revealElement : undefined}
                    className="flex items-center gap-2 text-xs text-muted-foreground"
                >
                    <Loader2 aria-hidden="true" className="size-4 shrink-0 animate-spin" />
                    {progress}
                </p>
            ) : null}
            {status ? (
                <p
                    tabIndex={-1}
                    role="status"
                    ref={scroll && !srOnlyStatus ? revealElement : undefined}
                    className={srOnlyStatus ? 'sr-only' : 'text-xs font-medium text-success'}
                >
                    {status}
                </p>
            ) : null}
            {error || listingError ? (
                <InlineError
                    dense
                    id={errorId}
                    ref={scroll && error ? revealElement : undefined}
                >
                    {error ? <p className="whitespace-pre-line">{error}</p> : null}
                    {listingError ? <p>{listingError}</p> : null}
                </InlineError>
            ) : null}
        </>
    )
}

/**
 * Self-resetting copy button that switches to a brief "Copied" confirmation for 2.5s, announces
 * the copy to assistive technology, and reports clipboard failures to the owning section.
 */
export function CopyButton({
    label,
    copiedLabel = 'Copied',
    subject,
    value,
    getValue,
    errorHint,
    onError,
    onCopied,
    disabled,
    resetKey,
    showIcon = false,
}: {
    label: string
    copiedLabel?: string
    subject: string
    value?: string
    getValue?: () => string | null
    errorHint?: string
    onError?: (message: string) => void
    onCopied?: () => void
    disabled?: boolean
    resetKey?: number
    showIcon?: boolean
}) {
    const [copied, setCopied] = useState(false)

    useEffect(() => {
        setCopied(false)
    }, [resetKey])

    useEffect(() => {
        if (!copied) return
        const timer = window.setTimeout(() => setCopied(false), 2500)
        return () => window.clearTimeout(timer)
    }, [copied])

    const handleClick = async () => {
        const text = getValue ? getValue() : value
        if (!text) return
        const suffix = errorHint ? ` ${errorHint}` : ''
        if (!navigator.clipboard?.writeText) {
            setCopied(false)
            onError?.(`Clipboard is unavailable; could not copy ${subject}.${suffix}`)
            return
        }
        try {
            await navigator.clipboard.writeText(text)
            setCopied(true)
            onCopied?.()
        } catch {
            setCopied(false)
            onError?.(`Could not copy ${subject}.${suffix}`)
        }
    }

    return (
        <>
            <Button type="button" size="sm" variant="outline" disabled={disabled} onClick={() => void handleClick()}>
                {copied ? (
                    <>
                        {showIcon ? <Check aria-hidden="true" className="size-3.5" /> : null}
                        {copiedLabel}
                    </>
                ) : (
                    <>
                        {showIcon ? <Copy aria-hidden="true" className="size-3.5" /> : null}
                        {label}
                    </>
                )}
            </Button>
            {copied ? <span role="status" className="sr-only">Copied {subject}.</span> : null}
        </>
    )
}
