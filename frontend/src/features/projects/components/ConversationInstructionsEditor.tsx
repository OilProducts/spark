import { useId, type FormEvent, type KeyboardEvent, type Ref } from 'react'
import { FileText } from 'lucide-react'

import { InlineError } from '@/components/app/inline-error'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Textarea } from '@/components/ui/textarea'
import { cn } from '@/lib/utils'
import type { ConversationInstructionsController } from '../hooks/useConversationInstructions'

function formatBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`
    return `${(bytes / 1024).toFixed(1)} KiB`
}

export function ConversationInstructionsToggle({
    instructions,
    open,
    onToggle,
}: {
    instructions: ConversationInstructionsController
    open: boolean
    onToggle: () => void
}) {
    const hasPinned = instructions.savedInstructions.length > 0
    return (
        <Button
            type="button"
            variant={open ? 'secondary' : 'ghost'}
            size="xs"
            data-testid="chat-instructions-toggle"
            aria-expanded={open}
            onClick={onToggle}
            className="shrink-0 gap-1.5 text-muted-foreground hover:text-foreground"
        >
            <FileText aria-hidden="true" className="size-3.5" />
            <span>Instructions</span>
            {hasPinned || instructions.isDirty ? (
                <span
                    data-testid="chat-instructions-indicator"
                    aria-label={instructions.isDirty ? 'Unsaved instructions' : 'Pinned instructions active'}
                    className={cn(
                        'size-1.5 rounded-full',
                        instructions.error || instructions.isOverLimit
                            ? 'bg-destructive'
                            : instructions.isDirty
                                ? 'bg-warning'
                                : 'bg-primary',
                    )}
                />
            ) : null}
        </Button>
    )
}

export function ConversationInstructionsPanel({
    instructions,
    inputRef,
    onClose,
}: {
    instructions: ConversationInstructionsController
    inputRef: Ref<HTMLTextAreaElement>
    onClose: () => void
}) {
    const inputId = useId()
    const errorMessage = instructions.isOverLimit
        ? 'Conversation instructions cannot exceed 32 KiB.'
        : instructions.error

    const onSubmit = (event: FormEvent<HTMLFormElement>) => {
        event.preventDefault()
        void instructions.save()
    }

    const onKeyDown = (event: KeyboardEvent<HTMLFormElement>) => {
        if (event.defaultPrevented || event.nativeEvent.isComposing || event.keyCode === 229) return
        if (event.key === 'Escape' && !instructions.saving) {
            event.preventDefault()
            onClose()
        } else if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
            event.preventDefault()
            if (!instructions.saving && !instructions.isOverLimit && instructions.isDirty) {
                void instructions.save()
            }
        }
    }

    const willClear = instructions.draft.trim() === '' && instructions.savedInstructions.length > 0

    return (
        <section
            aria-label="Pinned instructions"
            data-escape-pane
            data-testid="chat-instructions-panel"
            className="border-b border-border bg-muted/20 px-6 py-3"
        >
            <form
                data-testid="chat-instructions-form"
                onSubmit={onSubmit}
                onKeyDown={onKeyDown}
                className="mx-auto flex w-full max-w-3xl flex-col gap-2"
            >
                <div className="flex flex-wrap items-baseline justify-between gap-2">
                    <Label htmlFor={inputId} className="text-xs font-medium text-foreground">
                        Pinned instructions
                    </Label>
                    <span className="text-xs text-muted-foreground">
                        Applied on every turn in this chat. Empty clears.
                    </span>
                </div>
                <Textarea
                    id={inputId}
                    ref={inputRef}
                    autoFocus
                    data-testid="chat-instructions-input"
                    rows={3}
                    value={instructions.draft}
                    disabled={instructions.saving}
                    aria-invalid={errorMessage ? true : undefined}
                    placeholder="Add persistent instructions for this chat…"
                    onChange={(event) => instructions.setDraft(event.target.value)}
                    className="max-h-48 min-h-18 resize-y bg-background px-3 py-2 text-sm"
                />
                {errorMessage ? (
                    <InlineError dense data-testid="chat-instructions-error">
                        {errorMessage}
                    </InlineError>
                ) : null}
                <div className="flex flex-wrap items-center justify-between gap-2">
                    <span
                        data-testid="chat-instructions-bytes"
                        className={cn(
                            'text-xs',
                            instructions.isOverLimit ? 'font-medium text-destructive' : 'text-muted-foreground',
                        )}
                    >
                        {formatBytes(instructions.byteLength)} / 32 KiB
                    </span>
                    <div className="flex items-center gap-1.5">
                        {instructions.draft.trim().length > 0 ? (
                            <Button
                                type="button"
                                size="xs"
                                variant="ghost"
                                data-testid="chat-instructions-clear"
                                disabled={instructions.saving}
                                onClick={() => instructions.setDraft('')}
                            >
                                Clear
                            </Button>
                        ) : null}
                        {instructions.isDirty ? (
                            <Button
                                type="button"
                                size="xs"
                                variant="ghost"
                                data-testid="chat-instructions-revert"
                                disabled={instructions.saving}
                                onClick={instructions.revert}
                            >
                                Revert
                            </Button>
                        ) : null}
                        <Button
                            type="button"
                            size="xs"
                            variant="ghost"
                            data-testid="chat-instructions-close"
                            disabled={instructions.saving}
                            onClick={onClose}
                        >
                            Done
                        </Button>
                        <Button
                            type="submit"
                            size="xs"
                            data-testid="chat-instructions-save"
                            disabled={instructions.saving || instructions.isOverLimit || !instructions.isDirty}
                        >
                            {instructions.saving ? 'Saving…' : willClear ? 'Clear & save' : 'Save'}
                        </Button>
                    </div>
                </div>
            </form>
        </section>
    )
}
