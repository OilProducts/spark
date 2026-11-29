import { completePreferenceInteraction } from '@/features/settings/services/clientPreferences'
import { type StateCreator } from 'zustand'
import { DEFAULT_UI_DEFAULTS } from './store-helpers'
import type { AppState, PreferencesSlice } from './store-types'

/** The app-wide preferences in a fresh environment: their defaults until its preferences load. */
export const initialPreferencesState = () => ({
    clientPreferencesLoaded: false,
    chatProjectOrder: [],
    clientRunPresentation: {},
    preferredShowThinking: true,
    preferredHomeSidebarPrimarySplitRatio: null,
    uiDefaults: { ...DEFAULT_UI_DEFAULTS },
}) satisfies Partial<PreferencesSlice>

export const createPreferencesSlice: StateCreator<AppState, [], [], PreferencesSlice> = (set, get) => ({
    ...initialPreferencesState(),
    setClientRunPresentation: (patch) => {
        const run_presentation = { ...get().clientRunPresentation, ...patch }
        set({ clientRunPresentation: run_presentation })
        completePreferenceInteraction({ run_presentation })
    },
    setPreferredShowThinking: (show) => {
        set({ preferredShowThinking: show })
        completePreferenceInteraction({ show_thinking: show })
    },
    setUiDefaults: (values) => set((state) => ({ uiDefaults: { ...state.uiDefaults, ...values } })),
})
