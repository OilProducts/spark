import { useRef, useState, type ClipboardEvent, type DragEvent, type MouseEvent, type ReactNode } from 'react'
import { ArrowUp, Paperclip, SquareSlash } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Textarea } from '@/components/ui/textarea'
import { cn } from '@/lib/utils'
import { useDictation } from '../hooks/useDictation'
import { useSlashPicker } from '../hooks/useSlashPicker'
import type { useScrollFollow } from '../hooks/useScrollFollow'
import type { ComposerAttachment } from '../model/types'
import { ComposerAttachments } from './ComposerAttachments'

export interface ChatComposer {
    /** The textarea's accessible name. */
    label?: string
    placeholder: string
    dictationScope?: string
    draft: string
    onDraftChange: (value: string) => void
    onSubmit: () => void
    inputDisabled: boolean
    sendDisabled: boolean
    /** Allows submitting local commands (such as `/model` or `/effort`) even while an attachment upload blocks sending a turn. */
    allowSubmitWhileUploadBlocking?: boolean
    sendLabel: string
    attachments?: {
        items: ComposerAttachment[]
        onAdd: (files: File[]) => void
        onRetry: (localId: string) => void
        onRemove: (localId: string) => void
        isSending: boolean
        /** An upload is pending or failed, so the message cannot go yet. */
        isUploadBlocking: boolean
        disabled: boolean
    }
    /** Below the composer card, right-aligned. */
    footer?: ReactNode
    /** In the wrapping left toolbar zone, after Attach. */
    controls?: ReactNode
    /** Right-side execution control placed directly before Send. */
    action?: ReactNode
    /** Visual tone for the composer card. */
    tone?: 'default' | 'accent'
}

const INTERACTIVE_COMPOSER_DESCENDANT = 'button, input, textarea, select, a, label, [role="button"], [role="menu"], [role="listbox"], [role="combobox"], [role="option"], [role="menuitemradio"]'

/** A conversation's scrolling body, Jump to bottom and composer. */
export function ChatPane({ follow, scrolls, hasContent, children, notice, composer }: {
    follow: ReturnType<typeof useScrollFollow>
    /** Whether this pane's body is the scroller. false: the caller attaches follow.ref/onScroll to its own scroller. */
    scrolls: boolean
    /** Shows Jump to bottom when not pinned. */
    hasContent: boolean
    children: ReactNode
    /** Above the composer. */
    notice?: ReactNode
    /** Omitted: no composer. */
    composer?: ChatComposer
}) {
    const fileInputRef = useRef<HTMLInputElement>(null)
    const textareaRef = useRef<HTMLTextAreaElement>(null)
    const dictation = useDictation(composer, textareaRef)
    const picker = useSlashPicker(composer, textareaRef)
    const [isDraggingFiles, setIsDraggingFiles] = useState(false)
    const attachments = composer?.attachments
    const canAttach = Boolean(attachments) && !attachments?.disabled
    const hasMessage = Boolean(composer?.draft.trim()) || Boolean(attachments?.items.length)
    // Clipboard files are attached; any plain text alongside them still
    // pastes into the message box through the default paste.
    const onComposerPaste = (event: ClipboardEvent<HTMLTextAreaElement>) => {
        const files = Array.from(event.clipboardData.files)
        if (!canAttach || files.length === 0) return
        if (!Array.from(event.clipboardData.types).includes('text/plain')) event.preventDefault()
        attachments?.onAdd(files)
    }
    const dragHasFiles = (event: DragEvent) => Array.from(event.dataTransfer.types).includes('Files')
    const onComposerDragOver = (event: DragEvent<HTMLFormElement>) => {
        if (!canAttach || !dragHasFiles(event)) return
        event.preventDefault()
        event.dataTransfer.dropEffect = 'copy'
        setIsDraggingFiles(true)
    }
    const onComposerDragLeave = (event: DragEvent<HTMLFormElement>) => {
        if (event.currentTarget.contains(event.relatedTarget as Node | null)) return
        setIsDraggingFiles(false)
    }
    const onComposerDrop = (event: DragEvent<HTMLFormElement>) => {
        setIsDraggingFiles(false)
        if (!canAttach || !dragHasFiles(event)) return
        event.preventDefault()
        attachments?.onAdd(Array.from(event.dataTransfer.files))
    }
    const onComposerClick = (event: MouseEvent<HTMLFormElement>) => {
        if (!composer || composer.inputDisabled) return
        const target = event.target
        if (!(target instanceof Node) || !event.currentTarget.contains(target)) return
        if (window.getSelection()?.toString()) return
        const element = target instanceof Element ? target : target.parentElement
        if (element?.closest(INTERACTIVE_COMPOSER_DESCENDANT)) return
        textareaRef.current?.focus()
    }
    return (
        <>
            <div
                {...(scrolls ? { ref: follow.ref, onScroll: follow.onScroll } : {})}
                data-testid="project-ai-conversation-body"
                className={cn('px-6 pb-3 pt-6', scrolls && 'flex min-h-0 flex-1 flex-col overflow-y-auto')}
            >
                {/* Fills the pane, so an empty state centres in it like every other view's. */}
                <div className="mx-auto flex w-full max-w-3xl flex-1 flex-col">{children}</div>
            </div>
            <div className="shrink-0 px-6 pb-5 pt-2">
                <div className="mx-auto flex w-full max-w-3xl flex-col gap-2">
                    {!follow.isPinned && hasContent ? (
                        <div className="flex justify-end">
                            <Button
                                type="button"
                                data-testid="project-ai-conversation-jump-to-bottom"
                                onClick={follow.scrollToBottom}
                                variant="outline"
                                size="xs"
                            >
                                Jump to bottom
                            </Button>
                        </div>
                    ) : null}
                    {notice}
                    {composer ? (
                        <>
                            <form
                                data-testid="project-ai-conversation-composer"
                                onKeyDownCapture={dictation.onKeyDown}
                                onSubmit={(event) => {
                                    event.preventDefault()
                                    if (!dictation.busy) composer.onSubmit()
                                }}
                                onClick={onComposerClick}
                                onDragOver={onComposerDragOver}
                                onDragLeave={onComposerDragLeave}
                                onDrop={onComposerDrop}
                                className={cn(
                                    'relative flex flex-col rounded-xl border bg-muted/35 transition-[color,box-shadow] focus-within:border-ring focus-within:ring-2 focus-within:ring-ring/30',
                                    composer.tone === 'accent' ? 'border-primary/40' : 'border-input',
                                    isDraggingFiles && 'border-ring ring-2 ring-ring/30',
                                )}
                            >
                                {attachments ? (
                                    <ComposerAttachments attachments={attachments.items} onRetry={attachments.onRetry} onRemove={attachments.onRemove} isSending={attachments.isSending} />
                                ) : null}
                                {picker.active && (
                                    <div className="absolute inset-x-0 bottom-full z-20 mb-2 rounded-xl border bg-popover p-1 text-popover-foreground shadow-md"
                                        onMouseDown={event => event.preventDefault()}>
                                        <p id={`${picker.id}-hint`} className="px-2 py-1.5 text-xs text-muted-foreground">
                                            <span className="sm:hidden">Tap a command to insert it, then send.</span>
                                            <span className="hidden sm:inline">{picker.exact ? 'Enter to run' : '↑ ↓ to choose'} · Tab to insert · Esc to close</span>
                                        </p>
                                        <div id={picker.id} role="listbox" aria-label="Slash commands" className="max-h-[min(36dvh,20rem)] overflow-y-auto overscroll-contain">
                                            {picker.options.map(command => (
                                                <button key={command.name} id={`${picker.id}-${command.name}`} role="option" type="button" tabIndex={-1}
                                                    aria-selected={picker.active === command} onClick={() => picker.complete(command)}
                                                    className="block w-full rounded-lg px-2 py-2 text-left text-sm hover:bg-muted aria-selected:bg-accent aria-selected:text-accent-foreground">
                                                    <span className="flex flex-wrap items-baseline justify-between gap-x-2">
                                                        <span className="font-mono font-medium">{command.usage}</span>
                                                        <span className="text-xs text-muted-foreground">{command.group}</span>
                                                    </span>
                                                    <span className="block text-xs text-muted-foreground">{command.description}</span>
                                                </button>
                                            ))}
                                        </div>
                                    </div>
                                )}
                                <Textarea
                                    ref={textareaRef}
                                    id="project-ai-conversation-input"
                                    data-testid="project-ai-conversation-input"
                                    value={composer.draft}
                                    {...picker.input}
                                    onPaste={onComposerPaste}
                                    aria-label={composer.label ?? 'Message'}
                                    placeholder={composer.placeholder}
                                    disabled={composer.inputDisabled}
                                    className="max-h-[40vh] min-h-14 resize-none overflow-y-auto rounded-xl border-0 bg-transparent px-3.5 pb-1 pt-3 focus-visible:border-0 focus-visible:ring-0"
                                    rows={2}
                                />
                                {dictation.notice}
                                <div className="flex items-end gap-2 px-2 py-2">
                                    <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1">
                                        {attachments ? (
                                            <>
                                                <input
                                                    ref={fileInputRef}
                                                    data-testid="project-ai-conversation-file-input"
                                                    type="file"
                                                    multiple
                                                    hidden
                                                    onChange={(event) => {
                                                        attachments.onAdd(Array.from(event.target.files ?? []))
                                                        event.target.value = ''
                                                    }}
                                                />
                                                <Button
                                                    type="button"
                                                    data-testid="project-ai-conversation-attach-button"
                                                    variant="ghost"
                                                    size="icon-sm"
                                                    aria-label="Attach files"
                                                    title="Attach files (up to 10, 20 MB each, 50 MB per message)"
                                                    disabled={!canAttach}
                                                    onClick={() => fileInputRef.current?.click()}
                                                >
                                                    <Paperclip />
                                                </Button>
                                            </>
                                        ) : null}
                                        <Button type="button" variant="ghost" size="icon-sm" aria-label="Slash commands"
                                            title="Slash commands (/)" aria-haspopup="listbox"
                                            onMouseDown={event => event.preventDefault()} {...picker.button}>
                                            <SquareSlash />
                                        </Button>
                                        {dictation.button}
                                        {composer.controls}
                                    </div>
                                    <div className="flex shrink-0 items-center gap-1.5 self-end">
                                        {composer.action}
                                        <Button
                                            data-testid="project-ai-conversation-send-button"
                                            type="submit"
                                            size="icon-sm"
                                            aria-label={composer.sendLabel}
                                            title={composer.sendLabel}
                                            disabled={dictation.busy || !hasMessage || (!composer.allowSubmitWhileUploadBlocking && Boolean(attachments?.isUploadBlocking)) || composer.sendDisabled}
                                        >
                                            <ArrowUp />
                                        </Button>
                                    </div>
                                </div>
                            </form>
                            <div className="flex items-center justify-end gap-2 px-1 empty:hidden">
                                {composer.footer}
                            </div>
                        </>
                    ) : null}
                </div>
            </div>
        </>
    )
}
