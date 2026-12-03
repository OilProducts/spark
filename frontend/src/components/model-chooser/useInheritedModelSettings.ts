import { useEffect, useState } from 'react'
import { fetchModelSettings, type ModelSettings, type ModelSettingsView } from '@/lib/api/settingsApi'

export interface InheritedModelSettingsState {
    status: 'loading' | 'loaded' | 'failed'
    view: ModelSettingsView | undefined
    effective: ModelSettings | undefined
    source: ModelSettingsView['source'] | undefined
}

type LoadedState = {
    status: 'loaded' | 'failed'
    view: ModelSettingsView | undefined
    effective: ModelSettings | undefined
    source: ModelSettingsView['source'] | undefined
}

const MODEL_SETTINGS_SECTIONS = new Set(['models', 'llm_profiles', 'providers'])

// Read the global workspace model defaults, never an override that the picker will remove.
export function useInheritedModelSettingsView(): InheritedModelSettingsState {
    const [settings, setSettings] = useState<LoadedState>()
    useEffect(() => {
        let cancelled = false
        let revision = 0
        const refresh = (event?: Event) => {
            if (event?.type === 'spark:settings-live-event') {
                const section = (event as CustomEvent | undefined)?.detail?.payload?.section
                if (typeof section === 'string' && !MODEL_SETTINGS_SECTIONS.has(section)) return
                // Clear stale cached defaults while reloading after a model-settings change.
                if (!section || section === 'models') {
                    setSettings(undefined)
                }
            }
            const request = ++revision
            void fetchModelSettings().then(
                (view) => {
                    if (!cancelled && request === revision) {
                        setSettings({
                            status: 'loaded',
                            view,
                            effective: view.effective ?? undefined,
                            source: view.source,
                        })
                    }
                },
                () => {
                    if (!cancelled && request === revision) {
                        setSettings({
                            status: 'failed',
                            view: undefined,
                            effective: undefined,
                            source: undefined,
                        })
                    }
                },
            )
        }
        refresh()
        window.addEventListener('spark:settings-live-event', refresh)
        window.addEventListener('focus', refresh)
        return () => {
            cancelled = true
            window.removeEventListener('spark:settings-live-event', refresh)
            window.removeEventListener('focus', refresh)
        }
    }, [])

    if (!settings) {
        return { status: 'loading', view: undefined, effective: undefined, source: undefined }
    }
    return {
        status: settings.status,
        view: settings.view,
        effective: settings.effective,
        source: settings.source,
    }
}

export function useInheritedModelSettings(): ModelSettings | undefined {
    return useInheritedModelSettingsView().effective
}
