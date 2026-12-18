import { type FormEvent, type KeyboardEvent, useEffect, useId, useRef, useState } from 'react'

import { InlineError } from '@/components/app/inline-error'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Textarea } from '@/components/ui/textarea'
import { getActiveEnvironmentId, useActiveEnvironment } from '@/lib/activeEnvironment'
import { answerUserRequest, clearUserRequestDraft, type AttentionItem, useCanAnswerUserRequest, useUserRequestDraft } from './useAttention'

export interface UserRequestReplyProps {
    item: AttentionItem
    autoFocus?: boolean
    onCancel?: () => void
    onAnswered?: () => void
}

/**
 * Inline freeform answer form for a human-assigned request (`kind === 'user_request'`).
 * LocalOwner-only, preserves drafts on error, and guards against accidental or wrong-environment submits.
 */
export function UserRequestReply({ item, autoFocus = false, onCancel, onAnswered }: UserRequestReplyProps) {
    const { activeEnvironmentId } = useActiveEnvironment()
    const canAnswer = useCanAnswerUserRequest()
    const [draft, setDraft] = useUserRequestDraft(item.id)
    const [submitting, setSubmitting] = useState(false)
    const [error, setError] = useState<string | null>(null)
    const submittingRef = useRef(false)
    const mountedRef = useRef(true)
    const textareaRef = useRef<HTMLTextAreaElement | null>(null)
    const inputId = useId()

    useEffect(() => {
        mountedRef.current = true
        return () => {
            mountedRef.current = false
        }
    }, [])

    useEffect(() => {
        if (!autoFocus || !canAnswer) return
        const input = textareaRef.current
        if (!input) return
        input.focus({ preventScroll: true })
        const end = input.value.length
        input.setSelectionRange(end, end)
    }, [autoFocus, canAnswer, item.id])

    if (!canAnswer) {
        return (
            <p data-testid="user-request-reply-readonly" className="px-2 pb-1.5 text-xs text-muted-foreground">
                Only the local owner can answer this request. Open Spark on that machine to reply.
            </p>
        )
    }

    const submit = async () => {
        if (submittingRef.current) return
        const environmentId = getActiveEnvironmentId()
        if (environmentId !== null || environmentId !== activeEnvironmentId) {
            setError('Only the local owner can answer this request.')
            return
        }
        const trimmed = draft.trim()
        if (!trimmed) return

        submittingRef.current = true
        setSubmitting(true)
        setError(null)
        try {
            await answerUserRequest(item.id, trimmed, null)
            clearUserRequestDraft(item.id, null)
            if (mountedRef.current && getActiveEnvironmentId() === null) {
                onAnswered?.()
            }
        } catch (caught) {
            if (mountedRef.current && getActiveEnvironmentId() === null) {
                setError(caught instanceof Error ? caught.message : String(caught))
            }
        } finally {
            submittingRef.current = false
            if (mountedRef.current) {
                setSubmitting(false)
            }
        }
    }

    const onSubmit = (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        void submit()
    }

    const onFormKeyDown = (event: KeyboardEvent<HTMLFormElement>) => {
        if (event.key === 'Escape' && onCancel) {
            event.preventDefault()
            onCancel()
        }
    }

    const onTextareaKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
        if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
            event.preventDefault()
            void submit()
        }
    }

    const label = item.title || item.conversation_handle || item.id

    return (
        <form
            data-testid="user-request-reply-form"
            onSubmit={onSubmit}
            onKeyDown={onFormKeyDown}
            className="flex flex-col gap-1.5 border-t border-border/60 px-2 pb-2 pt-1.5"
        >
            <Label htmlFor={inputId} className="sr-only">
                Answer {label}
            </Label>
            <Textarea
                id={inputId}
                ref={textareaRef}
                data-testid="user-request-reply-input"
                rows={2}
                value={draft}
                disabled={submitting}
                placeholder="Write an answer…"
                aria-invalid={error ? true : undefined}
                onChange={(event) => {
                    setDraft(event.target.value)
                    if (error) setError(null)
                }}
                onKeyDown={onTextareaKeyDown}
                className="min-h-14 resize-y bg-background px-2.5 py-1.5 text-xs"
            />
            {error ? (
                <InlineError dense data-testid="user-request-reply-error">
                    {error}
                </InlineError>
            ) : null}
            <div className="flex items-center justify-between gap-2">
                <span className="text-[11px] text-muted-foreground">Ctrl/⌘+Enter to send</span>
                <div className="flex items-center gap-1">
                    {onCancel ? (
                        <Button
                            type="button"
                            size="xs"
                            variant="ghost"
                            data-testid="user-request-reply-cancel"
                            disabled={submitting}
                            onClick={onCancel}
                        >
                            Cancel
                        </Button>
                    ) : null}
                    <Button
                        type="submit"
                        size="xs"
                        data-testid="user-request-reply-submit"
                        disabled={submitting || !draft.trim()}
                    >
                        {submitting ? 'Sending…' : 'Send answer'}
                    </Button>
                </div>
            </div>
        </form>
    )
}
