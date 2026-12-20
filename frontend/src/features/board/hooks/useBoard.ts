import { useCallback, useEffect, useRef, useState } from 'react'
import { requestNavigation } from '@/lib/activeEnvironment'
import { randomHexId } from '@/lib/utils'
import { changeBinding, getBinding, listTopics, publish, readTopic, type BoardAccess, type Host } from '@/lib/api/boardApi'
import { useSettingsNavigationProtection } from '@/features/settings/hooks/useSettingsNavigationProtection'

export function useBinding(project: string, environmentId: string | null) {
    const [board, setBoard] = useState<BoardAccess>()
    const [error, setError] = useState('')
    const [check, setCheck] = useState<{ key?: string | null }>({})
    const [loading, setLoading] = useState(true)
    const [changing, setChanging] = useState(false)
    useSettingsNavigationProtection(false, changing)

    useEffect(() => {
        let stale = false
        getBinding(project, environmentId).then(next => {
            if (stale) return
            const apply = () => { setError(''); setBoard(next) }
            if (check.key !== undefined && check.key !== next.key) {
                setError('The host changed. Refresh when ready to discard your draft and switch boards.')
                requestNavigation(apply)
            } else apply()
        }).catch(error => {
            if (!stale) setError(error.message)
        }).finally(() => { if (!stale) setLoading(false) })
        return () => { stale = true }
    }, [project, environmentId, check])

    const refresh = () => {
        setLoading(true)
        setCheck({ key: board?.key })
    }
    const change = (host: Host | null) => {
        if (!board || loading || changing) return
        requestNavigation(() => {
            setChanging(true)
            changeBinding(board, host).then(next => {
                setError('')
                setBoard(next)
            }).catch(error => setError(error.message)).finally(() => setChanging(false))
        })
    }
    return { board, busy: loading || changing, changing, error, refresh, change }
}

// The list remounts for each search, the thread for each topic. Ignore late pages
// from the previous selection, including an older page overtaken by Refresh.
function usePages<T>(load: (before?: number) => Promise<T>, board: BoardAccess) {
    const [pages, setPages] = useState<T[]>([])
    const [error, setError] = useState('')
    const [loading, setLoading] = useState(true)
    const [cursor, setCursor] = useState<{ before: number; board: BoardAccess }>()
    useEffect(() => {
        const before = cursor?.board === board ? cursor.before : undefined
        let stale = false
        setLoading(true)
        setError('')
        load(before).then(page => {
            if (!stale) setPages(previous => before ? [...previous, page] : [page])
        }).catch(error => {
            if (!stale) setError(error instanceof Error ? error.message : 'Could not load the board.')
        }).finally(() => { if (!stale) setLoading(false) })
        return () => { stale = true }
    }, [load, board, cursor])
    return { pages, error, loading, older: (before: number) => setCursor({ before, board }) }
}

export function useTopics(board: BoardAccess, query: string) {
    return usePages(useCallback(before => listTopics(board, query, before), [board, query]), board)
}

export function useTopic(board: BoardAccess, id: number) {
    return usePages(useCallback(before => readTopic(board, id, before), [board, id]), board)
}

export function usePost(board: BoardAccess, topicId: number | null, posted: (id: number) => void) {
    const [subject, setSubject] = useState('')
    const [message, setMessage] = useState('')
    const [error, setError] = useState('')
    const [pending, setPending] = useState(false)
    const attempt = useRef<{ subject: string; message: string; id: string } | null>(null)
    const [notice, setNotice] = useState('')
    useSettingsNavigationProtection(Boolean(subject || message), pending, 'board message')
    const submit = async () => {
        if (pending || !message.trim() || (!topicId && !subject.trim())) return
        setNotice('')
        setPending(true)
        setError('')
        try {
            // A lost response may still mean a committed post. Only an edit starts a different post.
            if (!attempt.current || attempt.current.subject !== subject || attempt.current.message !== message) {
                attempt.current = { subject, message, id: randomHexId() }
            }
            const result = await publish(board, topicId ?? subject.trim(), message, attempt.current.id)
            attempt.current = null
            setMessage('')
            setSubject('')
            if (result.errors.length) setNotice('Reply posted. Some notifications failed. ' + result.errors.join(' · '))
            posted(topicId ?? result.id)
        } catch (error) {
            setError(error instanceof Error ? error.message : 'Could not post this message.')
        } finally {
            setPending(false)
        }
    }
    return { subject, setSubject, message, setMessage, error, notice, pending, submit }
}
