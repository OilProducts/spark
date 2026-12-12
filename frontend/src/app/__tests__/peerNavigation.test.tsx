import { act, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { DialogProvider } from '@/components/app/dialog-controller'
import { PeerMessageRow } from '@/components/app/transcript/PeerMessageRow'
import { MissionsPanel } from '@/features/missions/MissionsPanel'
import { useProjectsHomeController } from '@/features/projects/hooks/useProjectsHomeController'
import { useSettingsNavigationProtection } from '@/features/settings/hooks/useSettingsNavigationProtection'
import { EXPECTED_PROTOCOL_VERSION, EXPECTED_UI_API_VERSION, getActiveEnvironmentState, useActiveEnvironment, type NavigationRequest } from '@/lib/activeEnvironment'
import { useStore } from '@/store'
import { EnvironmentBootstrap } from '../EnvironmentSwitcher'
import { openPeerConversation } from '../useAttention'

const peer = {
    conversationId: 'thread', conversationHandle: 'review', projectPath: '/repo', conversationKind: 'role',
    title: 'Reviewer', label: null, provider: null, model: null, environmentId: 'B',
}
const row = { peer, message: 'Hello', timestamp: '', formatTimestamp: String }

beforeEach(async () => {
    useStore.setState(useStore.getInitialState(), true)
    vi.stubGlobal('fetch', vi.fn(async (url: string) => {
        if (url.endsWith('/environment')) {
            const id = url === '/environment' ? 'A' : 'B'
            return Response.json({
                environment_id: id, display_name: id, protocol_version: EXPECTED_PROTOCOL_VERSION,
                ui_api_version: EXPECTED_UI_API_VERSION, spark_version: '',
            })
        }
        if (url.endsWith('/links')) return Response.json({ links: [{ environment_id: 'B', label: 'Laptop', origin: 'https://b' }] })
        if (url.endsWith('/missions')) return Response.json({ missions: [{
            id: 'mission', conversation_id: 'thread', project_path: '/repo', revision: 1,
            fields: { title: 'Review', description: '', archived: false }, activity: [],
        }] })
        return Response.json({})
    }))
    render(<EnvironmentBootstrap />)
    await waitFor(() => expect(getActiveEnvironmentState().linksLoaded).toBe(true))
})

afterEach(() => { vi.unstubAllGlobals() })

function Chats() {
    const { historyProps } = useProjectsHomeController()
    return <PeerMessageRow {...row} direction="outgoing" onOpenPeer={historyProps.onOpenPeerConversation} />
}

function Workspace() {
    return <Chats key={useActiveEnvironment().activeEnvironmentId} />
}

it('opens a linked role from Chats across a reset and remount, then a chat back on the host', async () => {
    const chats = render(<DialogProvider><Workspace /></DialogProvider>)
    expect(screen.getByText('Laptop')).toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: 'Reviewer' }))
    await waitFor(() => expect(getActiveEnvironmentState().activeEnvironmentId).toBe('B'))
    expect(screen.queryByText('Laptop')).toBeNull()
    expect(useStore.getState()).toMatchObject({
        viewMode: 'home', activeProjectPath: '/repo', projectSessionsByPath: { '/repo': { conversationId: 'thread' } },
    })
    chats.unmount()
    render(<PeerMessageRow {...row} peer={{ ...peer, conversationKind: 'chat', environmentId: 'A', conversationId: 'host' }} onOpenPeer={openPeerConversation} />)
    fireEvent.click(screen.getByRole('button', { name: 'Reviewer' }))
    expect(getActiveEnvironmentState().activeEnvironmentId).toBeNull()
    expect(useStore.getState().projectSessionsByPath['/repo'].conversationId).toBe('host')
})

it.each([
    ['/other', null],
    ['/repo', 'some-flow'],
])('opens a host chat after discarding remote edits with a saved flow in %s', async (activeProjectPath, expectedFlow) => {
    useStore.setState({ activeProjectPath, activeFlow: 'some-flow' })
    openPeerConversation(peer)
    await waitFor(() => expect(getActiveEnvironmentState().activeEnvironmentId).toBe('B'))
    renderHook(() => useSettingsNavigationProtection(true), { wrapper: DialogProvider })
    render(<PeerMessageRow {...row} peer={{ ...peer, conversationKind: 'chat', environmentId: 'A', conversationId: 'host' }} onOpenPeer={openPeerConversation} />)
    fireEvent.click(screen.getByRole('button', { name: 'Reviewer' }))
    expect(getActiveEnvironmentState().activeEnvironmentId).toBe('B')
    fireEvent.click(await screen.findByRole('button', { name: 'Discard and leave' }))
    await waitFor(() => expect(getActiveEnvironmentState().activeEnvironmentId).toBeNull())
    expect(useStore.getState()).toMatchObject({
        viewMode: 'home', activeProjectPath: '/repo', activeFlow: expectedFlow,
        projectSessionsByPath: { '/repo': { conversationId: 'host' } },
    })
})

async function followMission() {
    render(<PeerMessageRow {...row} peer={{ ...peer, conversationKind: 'mission' }} onOpenPeer={openPeerConversation} />)
    fireEvent.click(screen.getByRole('button', { name: 'Reviewer' }))
    await waitFor(() => expect(getActiveEnvironmentState().activeEnvironmentId).toBe('B'))
    expect(useStore.getState()).toMatchObject({ viewMode: 'missions', selectedMission: null })
}

it('resolves the peer conversation using the board loaded after activation', async () => {
    await followMission()
    render(<MissionsPanel active />)
    await waitFor(() => expect(useStore.getState().selectedMission).toEqual({ id: 'mission', projectPath: '/repo' }))
})

it('does not replace a new mission draft started before the board arrives', async () => {
    await followMission()
    render(<MissionsPanel active />)
    fireEvent(window, new CustomEvent('spark:new-mission', { detail: '/repo' }))
    await waitFor(() => expect(useStore.getState().missionBoardLoaded).toBe(true))
    expect(useStore.getState().selectedMission).toBeNull()
})

it('blocks an unlinked third machine in the card and on navigation', async () => {
    await followMission()
    const unlinked = { ...peer, environmentId: 'CCCCCCCC99', title: 'Other' }
    render(<PeerMessageRow {...row} peer={unlinked} onOpenPeer={openPeerConversation} />)
    expect(screen.getByText('CCCCCCCC')).toBeVisible()
    expect(screen.getByText(/Unavailable/)).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Other' })).toBeNull()
    openPeerConversation(unlinked)
    expect(getActiveEnvironmentState().selectedEnvironmentId).toBe('B')
    expect(useStore.getState().viewMode).toBe('missions')
})

it('does not open the peer locally when the destination refuses the switch', async () => {
    vi.stubGlobal('fetch', async () => new Response(null, { status: 401 }))
    openPeerConversation(peer)
    await waitFor(() => expect(getActiveEnvironmentState().status).toBe('refused'))
    expect(useStore.getState().projectSessionsByPath).toEqual({})
})

it('keeps the original workspace when a dirty editor holds and cancels the switch', async () => {
    let leave: NavigationRequest | undefined
    window.addEventListener('spark:before-navigation', event => {
        event.preventDefault()
        leave = (event as CustomEvent<NavigationRequest>).detail
    }, { once: true })
    render(<PeerMessageRow {...row} onOpenPeer={openPeerConversation} />)
    fireEvent.click(screen.getByRole('button', { name: 'Reviewer' }))
    await waitFor(() => expect(leave).toBeDefined())
    expect(useStore.getState().activeProjectPath).toBeNull()
    act(() => leave?.cancel?.())
    expect(getActiveEnvironmentState()).toMatchObject({ activeEnvironmentId: null, selectedEnvironmentId: null })
    expect(useStore.getState().projectSessionsByPath).toEqual({})
})
