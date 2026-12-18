import { completePreferenceInteraction } from '@/features/settings/services/clientPreferences'
import { type StateCreator } from 'zustand'
import { DEFAULT_UI_DEFAULTS } from './store-helpers'
import type { AppState, PreferencesSlice } from './store-types'

/** The app-wide preferences in a fresh environment: their defaults until its preferences load. */
export const initialPreferencesState = () => ({
    clientPreferencesLoaded: false,
    chatProjectOrder: [],
    preferredShowThinking: true,
    preferredHomeSidebarPrimarySplitRatio: null,
    uiDefaults: { ...DEFAULT_UI_DEFAULTS },
}) satisfies Partial<PreferencesSlice>

export const createPreferencesSlice: StateCreator<AppState, [], [], PreferencesSlice> = (set) => ({
    ...initialPreferencesState(),
    setPreferredShowThinking: (show) => {
        set({ preferredShowThinking: show })
        completePreferenceInteraction({ show_thinking: show })
    },
    setUiDefaults: (values) => set((state) => ({ uiDefaults: { ...state.uiDefaults, ...values } })),
})
