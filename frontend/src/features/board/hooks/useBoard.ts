import { useCallback, useEffect, useState } from 'react'
import { listTopics, publish, readTopic } from '@/lib/api/boardApi'
import { useSettingsNavigationProtection } from '@/features/settings/hooks/useSettingsNavigationProtection'

// The list remounts for each search, the thread for each topic. Ignore late pages
// from the previous selection, including an older page overtaken by Refresh.
function usePages<T>(load: (before?: number) => Promise<T>, revision: number) {
    const [pages, setPages] = useState<T[]>([])
    const [error, setError] = useState('')
    const [loading, setLoading] = useState(true)
    const [cursor, setCursor] = useState<{ before: number; revision: number }>()
    useEffect(() => {
        const before = cursor?.revision === revision ? cursor.before : undefined
        let stale = false
        setLoading(true)
        setError('')
        load(before).then(page => {
            if (!stale) setPages(previous => before ? [...previous, page] : [page])
        }).catch(error => {
            if (!stale) setError(error instanceof Error ? error.message : 'Could not load the board.')
        }).finally(() => { if (!stale) setLoading(false) })
        return () => { stale = true }
    }, [load, revision, cursor])
    return { pages, error, loading, older: (before: number) => setCursor({ before, revision }) }
}

export function useTopics(project: string, query: string, revision: number) {
    return usePages(useCallback(before => listTopics(project, query, before), [project, query]), revision)
}

export function useTopic(project: string, id: number, revision: number) {
    return usePages(useCallback(before => readTopic(project, id, before), [project, id]), revision)
}

export function usePost(project: string, topicId: number | null, posted: (id: number) => void) {
    const [subject, setSubject] = useState('')
    const [message, setMessage] = useState('')
    const [error, setError] = useState('')
    const [pending, setPending] = useState(false)
    const [notice, setNotice] = useState('')
    useSettingsNavigationProtection(Boolean(subject || message), pending, 'board message')
    const submit = async () => {
        if (pending || !message.trim() || (!topicId && !subject.trim())) return
        setNotice('')
        setPending(true)
        setError('')
        try {
            const result = await publish(project, topicId ?? subject.trim(), message)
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
