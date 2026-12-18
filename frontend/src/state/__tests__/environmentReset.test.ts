import { beforeEach, expect, it } from 'vitest'
import { applyTheme, cachedAppearance } from '@/lib/theme'
import { resetStoreForEnvironmentSwitch, useStore } from '@/store'
import { switchEnvironment } from '@/test/environments'
import { initialHomeSessionState } from '../homeSessionSlice'
import { initialPreferencesState } from '../preferencesSlice'
import { initialTriggersSessionState } from '../triggersSessionSlice'
import { initialWorkspaceState } from '../workspaceSlice'

const freshEnvironmentState = () => ({
    ...initialWorkspaceState(),
    ...initialHomeSessionState(),
    ...initialTriggersSessionState(),
    ...initialPreferencesState(),
})

beforeEach(() => {
    useStore.setState(useStore.getInitialState(), true)
})

it('starts a switched-to environment from fresh state, its preferences included, keeping the appearance', async () => {
    const store = useStore.getState()
    applyTheme('dark')
    useStore.setState({
        viewMode: 'triggers',
        activeProjectPath: '/local/project',
        projectPagePath: '/local/project',
        settingsCategory: 'execution',
        clientPreferencesLoaded: true,
        chatProjectOrder: ['/local/project'],
        preferredShowThinking: false,
        model: 'local-model',
    })
    store.updateHomeProjectSession('/local/project', { chatDraft: 'Local draft' })
    store.setSendingChat('conversation-1', true)
    store.updateTriggersSession({ selectedTriggerId: 'trigger-1' })
    store.setUiDefaults({ llm_model: 'local-default' })
    store.setUiDefaults({ llm_provider: 'local-provider' })
    expect(useStore.getState().uiDefaults).toMatchObject({ llm_model: 'local-default', llm_provider: 'local-provider' })

    await switchEnvironment('env-r')
    resetStoreForEnvironmentSwitch(false)

    const state = useStore.getState()
    const fresh = freshEnvironmentState()
    expect(Object.fromEntries(Object.keys(fresh).map((key) => [key, state[key as keyof typeof state]]))).toEqual(fresh)
    expect(state).toMatchObject({ preferredShowThinking: true })
    expect(cachedAppearance()).toBe('dark')

    // The remote environment's preferences load.
    useStore.setState({ clientPreferencesLoaded: true, preferredShowThinking: false })

    // Back on this machine, its own route and view come back, and its preferences start from the
    // defaults until its own load, not from the remote environment's.
    await switchEnvironment(null)
    resetStoreForEnvironmentSwitch(true)
    expect(useStore.getState()).toMatchObject({
        viewMode: 'triggers',
        activeProjectPath: '/local/project',
        settingsCategory: 'execution',
        triggersSession: { selectedTriggerId: 'trigger-1' },
        clientPreferencesLoaded: false, preferredShowThinking: true,
    })
    expect(cachedAppearance()).toBe('dark')
})
