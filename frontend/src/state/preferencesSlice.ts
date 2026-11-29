import { completePreferenceInteraction } from '@/features/settings/services/clientPreferences'
import { type StateCreator } from 'zustand'
import type { AppState, PreferencesSlice } from './store-types'

/** The app-wide preferences in a fresh environment: their defaults until its preferences load. */
export const initialPreferencesState = () => ({
    clientPreferencesLoaded: false,
    chatProjectOrder: [],
    clientRunPresentation: {},
    preferredShowThinking: true,
    preferredHomeSidebarPrimarySplitRatio: null,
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
})
