import { useEffect, useId, useState, type ChangeEvent, type KeyboardEvent, type RefObject } from 'react'
import { slashCommands, type SlashCommand } from '../model/slashCommands'
import type { ChatComposer } from '../components/ChatPane'

export function useSlashPicker(composer: ChatComposer | undefined, input: RefObject<HTMLTextAreaElement | null>) {
    const id = useId()
    const [focused, setFocused] = useState(false)
    const [composing, setComposing] = useState(false)
    const [dismissed, setDismissed] = useState<string>()
    const [index, setIndex] = useState(0)
    const draft = composer?.draft ?? ''
    // Only a leading, unfinished command name. Paths and arguments are ordinary input.
    const matches = draft.startsWith('/') ? slashCommands.filter(command => ('/' + command.name).startsWith(draft)) : []
    const options = focused && !composing && !composer?.inputDisabled && draft !== dismissed ? matches : []
    const active = options[index] ?? options[0]
    const exact = Boolean(active && draft === '/' + active.name && !('required' in active))
    const activeId = active && `${id}-${active.name}`

    useEffect(() => {
        if (activeId) document.getElementById(activeId)?.scrollIntoView({ block: 'nearest' })
    }, [activeId, draft])

    const complete = (command: SlashCommand) => {
        const value = '/' + command.name + (command.acceptsArgument ? ' ' : '')
        input.current?.focus()
        setIndex(0)
        setDismissed(value)
        composer?.onDraftChange(value)
    }
    const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
        if (composing || event.nativeEvent.isComposing || event.keyCode === 229 || event.shiftKey) return
        if (active && event.key === 'Escape') {
            event.preventDefault()
            setDismissed(draft)
        } else if (active && (event.key === 'ArrowDown' || event.key === 'ArrowUp')) {
            event.preventDefault()
            setIndex((options.indexOf(active) + (event.key === 'ArrowDown' ? 1 : -1) + options.length) % options.length)
        } else if (active && (event.key === 'Tab' || (event.key === 'Enter' && !exact))) {
            event.preventDefault()
            complete(active)
        } else if (event.key === 'Enter') {
            event.preventDefault()
            // Holding Enter to complete a command must never run it.
            if (event.repeat) return
            // Submitting a dismissed "/" runs help without changing the draft.
            if (draft === '/') setDismissed(undefined)
            event.currentTarget.form?.requestSubmit()
        }
    }

    return {
        id, active, exact, options, complete,
        button: {
            disabled: composer?.inputDisabled || composing || Boolean(draft && !matches.length),
            'aria-expanded': Boolean(active),
            'aria-controls': active ? id : undefined,
            onClick: () => {
                input.current?.focus()
                if (!draft) composer?.onDraftChange('/')
                setDismissed(active ? draft : undefined)
                setIndex(0)
            },
        },
        input: {
            'aria-autocomplete': 'list' as const,
            'aria-controls': active ? id : undefined,
            'aria-activedescendant': activeId,
            'aria-describedby': active ? `${id}-hint` : undefined,
            onFocus: () => { setFocused(true); setDismissed(undefined); setIndex(0) },
            onBlur: () => { setFocused(false); setComposing(false) },
            onCompositionStart: () => setComposing(true),
            onCompositionEnd: () => setComposing(false),
            onChange: (event: ChangeEvent<HTMLTextAreaElement>) => {
                setIndex(0)
                setDismissed(undefined)
                composer?.onDraftChange(event.target.value)
            },
            onKeyDown,
        },
    }
}
