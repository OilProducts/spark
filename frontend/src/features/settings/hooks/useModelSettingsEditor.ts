import { useEffect, useState } from 'react'
import { fetchModelSettings, saveModelSettings, type ModelSettings, type ModelSettingsSection, type ModelSettingsView } from '@/lib/api/settingsApi'
import { useSettingsNavigationProtection } from './useSettingsNavigationProtection'

export function useModelSettingsEditor(projectPath?: string, section: ModelSettingsSection = 'models') {
    const [saved, setSaved] = useState<ModelSettingsView | null>(null)
    const [draft, setDraft] = useState<ModelSettings | null>(null)
    const [repairing, setRepairing] = useState(false)
    const [pending, setPending] = useState(false)
    const [error, setError] = useState('')
    const [message, setMessage] = useState('')
    const dirty = !!saved && (repairing || JSON.stringify(saved.stored ?? null) !== JSON.stringify(draft))
    useSettingsNavigationProtection(dirty, pending)
    useEffect(() => {
        let cancelled = false
        const refresh = () => {
            if (pending) return
            void fetchModelSettings(projectPath, section).then((value) => {
                if (cancelled || (value.revision === saved?.revision && JSON.stringify(value.effective) === JSON.stringify(saved?.effective))) return
                if (dirty || pending) setMessage('Settings changed elsewhere. Your draft is retained; Discard reloads the latest values.')
                else {
                    setSaved(value); setDraft(value.stored ?? null); setRepairing(false); setError('')
                }
            }).catch(() => { if (!cancelled) setError('Unable to load model settings.') })
        }
        refresh()
        window.addEventListener('spark:settings-live-event', refresh)
        window.addEventListener('focus', refresh)
        return () => { cancelled = true; window.removeEventListener('spark:settings-live-event', refresh); window.removeEventListener('focus', refresh) }
    }, [projectPath, section, saved?.revision, saved?.effective, dirty, pending])
    const save = async () => {
        if (!saved || pending) return
        setPending(true); setError(''); setMessage('')
        try {
            const value = await saveModelSettings(saved.revision, draft, projectPath, section)
            setSaved(value); setDraft(value.stored ?? null); setRepairing(false); setMessage('Saved. Applies to the next message.')
        } catch (error) { setError(error instanceof Error ? error.message : 'Unable to save model settings.') }
        finally { setPending(false) }
    }
    const discard = async () => {
        if (pending) return
        setPending(true)
        try {
            const value = await fetchModelSettings(projectPath, section)
            setSaved(value); setDraft(value.stored ?? null); setRepairing(false); setMessage(''); setError('')
        } catch (error) { setError(error instanceof Error ? error.message : 'Unable to reload model settings.') }
        finally { setPending(false) }
    }
    const reset = () => {
        if (!saved || saved.repair_defaults === undefined) return
        setDraft(saved.repair_defaults)
        setRepairing(true)
    }
    return { saved, draft, setDraft, repairing, reset, pending, error, message, dirty, save, discard }
}
