import { act, render, renderHook, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { HomeSessionController, WorkspaceLiveEventsController } from '@/app/AppSessionControllers'
import { DialogProvider } from '@/components/app/dialog-controller'
import { ProjectsPanel } from '@/features/projects/ProjectsPanel'
import { useProjectRegistryBootstrap } from '@/features/projects/hooks/useProjectRegistryBootstrap'
import { resetActiveEnvironmentForTests } from '@/lib/activeEnvironment'
import { resetStoreForEnvironmentSwitch, useStore } from '@/store'
import { summarySnapshot } from '@/test/conversationWire'
import { deferred, switchEnvironment } from '@/test/environments'

class MockEventSource {
    static instances: MockEventSource[] = []
    onopen: (() => void) | null = null
    onmessage: ((event: MessageEvent) => void) | null = null
    onerror: (() => void) | null = null
    closed = false
    constructor(public url: string) { MockEventSource.instances.push(this) }
    close() { this.closed = true }
    emit(envelope: unknown) {
        this.onmessage?.({ data: JSON.stringify(envelope) } as MessageEvent)
    }
}

const projectRow = (projectPath: string, options: { display_name?: string; is_default?: boolean; active_conversation_id?: string | null; last_accessed_at?: string | null } = {}) => ({
    project_id: projectPath,
    project_path: projectPath,
    display_name: options.display_name ?? projectPath.split('/').at(-1) ?? projectPath,
    is_default: options.is_default ?? false,
    is_favorite: false,
    active_conversation_id: options.active_conversation_id ?? null,
    last_accessed_at: options.last_accessed_at ?? null,
})

const jsonResponse = (body: unknown, status = 200) =>
    new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })

const resolveRequestUrl = (input: RequestInfo | URL) =>
    typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url

const isProjectsListUrl = (url: string) =>
    /\/workspace\/api\/projects(?:\?|$)/.test(url)

describe('live project registry sync', () => {
    beforeEach(() => {
        MockEventSource.instances = []
        resetActiveEnvironmentForTests()
        useStore.setState(useStore.getInitialState(), true)
        vi.stubGlobal('EventSource', MockEventSource)
    })

    afterEach(() => {
        resetActiveEnvironmentForTests()
        vi.restoreAllMocks()
        vi.unstubAllGlobals()
    })

    it('surfaces newly added projects and removes externally deleted projects in ProjectsPanel when projects.changed arrives', async () => {
        let serverProjects = [
            projectRow('/tmp/home', { display_name: 'Home', is_default: true }),
            projectRow('/tmp/alpha', { display_name: 'alpha', last_accessed_at: '2026-04-01T00:00:00Z' }),
        ]
        vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
            const url = resolveRequestUrl(input)
            if (isProjectsListUrl(url)) return jsonResponse(serverProjects)
            if (url.includes('/workspace/api/projects/conversations')) {
                const projectPath = new URL(url, 'http://localhost').searchParams.get('project_path') ?? ''
                return jsonResponse(summarySnapshot([], { project_path: projectPath }))
            }
            if (url.includes('/workspace/api/projects/metadata')) {
                return jsonResponse({ branch: 'main', commit: 'abcdef0' })
            }
            if (url.includes('/workspace/api/projects/chat-models')) {
                return jsonResponse({ providers: {}, models: [] })
            }
            if (url.includes('/attractor/api/llm-profiles')) {
                return jsonResponse({ profiles: [] })
            }
            return jsonResponse({})
        }))

        render(
            <DialogProvider>
                <WorkspaceLiveEventsController />
                <HomeSessionController />
                <ProjectsPanel />
            </DialogProvider>,
        )

        const projectGroups = () => screen.queryAllByTestId('chats-project-group').map((el) => el.dataset.projectPath)
        await waitFor(() => expect(projectGroups()).toEqual(expect.arrayContaining(['/tmp/home', '/tmp/alpha'])))

        const source = MockEventSource.instances.at(-1)!
        expect(new URL(source.url, 'http://localhost').searchParams.get('include_projects')).toBe('true')

        // External addition (e.g. via CLI or another window) appears without reloading.
        serverProjects = [
            ...serverProjects,
            projectRow('/tmp/beta', { display_name: 'beta' }),
        ]
        act(() => source.emit({
            type: 'projects.changed',
            project_path: null,
            resource: { kind: 'projects', id: null },
            cursor: null,
            payload: {},
        }))
        await waitFor(() => expect(projectGroups()).toEqual(expect.arrayContaining(['/tmp/home', '/tmp/alpha', '/tmp/beta'])))

        // External deletion removes /tmp/alpha from the UI and falls back activeProjectPath.
        act(() => {
            useStore.getState().setActiveProjectPath('/tmp/alpha')
            useStore.getState().updateHomeProjectSession('/tmp/alpha', { chatDraft: 'draft to drop' })
        })
        serverProjects = [
            projectRow('/tmp/home', { display_name: 'Home', is_default: true }),
            projectRow('/tmp/beta', { display_name: 'beta' }),
        ]
        act(() => source.emit({
            type: 'projects.changed',
            project_path: null,
            resource: { kind: 'projects', id: null },
            cursor: null,
            payload: {},
        }))
        await waitFor(() => expect(projectGroups()).not.toContain('/tmp/alpha'))
        expect(projectGroups()).toEqual(expect.arrayContaining(['/tmp/home', '/tmp/beta']))
        expect(useStore.getState().activeProjectPath).toBe('/tmp/home')
        expect(useStore.getState().homeProjectSessionsByPath['/tmp/alpha']).toBeUndefined()
    })

    it('avoids a spurious initial fetch when projectRegistry is pre-seeded, while still refetching on spark:projects-live-event', async () => {
        const projectLoads = vi.fn(async () => jsonResponse([
            projectRow('/tmp/seeded', { display_name: 'seeded' }),
            projectRow('/tmp/live-added', { display_name: 'live-added' }),
        ]))
        vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
            const url = resolveRequestUrl(input)
            if (isProjectsListUrl(url)) return projectLoads()
            if (url.includes('/workspace/api/projects/conversations')) {
                const projectPath = new URL(url, 'http://localhost').searchParams.get('project_path') ?? ''
                return jsonResponse(summarySnapshot([], { project_path: projectPath }))
            }
            if (url.includes('/workspace/api/projects/metadata')) return jsonResponse({ branch: 'main', commit: 'abc' })
            if (url.includes('/workspace/api/projects/chat-models')) return jsonResponse({ providers: {}, models: [] })
            if (url.includes('/attractor/api/llm-profiles')) return jsonResponse({ profiles: [] })
            return jsonResponse({})
        }))

        act(() => {
            useStore.getState().registerProject('/tmp/seeded')
        })

        render(<DialogProvider><ProjectsPanel /></DialogProvider>)
        await new Promise((resolve) => setTimeout(resolve, 0))
        expect(projectLoads).not.toHaveBeenCalled()

        act(() => {
            window.dispatchEvent(new Event('spark:projects-live-event'))
        })
        await waitFor(() => expect(useStore.getState().projectRegistry['/tmp/live-added']).toBeDefined())
        expect(projectLoads).toHaveBeenCalledTimes(1)
    })

    it('ignores stale out-of-order responses when a newer live refresh resolves first', async () => {
        const first = deferred<Response>()
        const second = deferred<Response>()
        let calls = 0
        vi.stubGlobal('fetch', vi.fn((input: RequestInfo | URL) => {
            const url = resolveRequestUrl(input)
            if (isProjectsListUrl(url)) {
                calls += 1
                return calls === 1 ? first.promise : second.promise
            }
            return Promise.resolve(jsonResponse({}))
        }))

        act(() => {
            useStore.getState().registerProject('/tmp/initial')
        })
        const { unmount } = renderHook(() => {
            const hydrateProjectRegistry = useStore((state) => state.hydrateProjectRegistry)
            useProjectRegistryBootstrap({ hydrateProjectRegistry, enabled: false })
        })

        act(() => { window.dispatchEvent(new Event('spark:projects-live-event')) })
        act(() => { window.dispatchEvent(new Event('spark:projects-live-event')) })
        expect(calls).toBe(2)

        await act(async () => {
            second.resolve(jsonResponse([projectRow('/tmp/initial'), projectRow('/tmp/newer')]))
            await second.promise
        })
        await waitFor(() => expect(useStore.getState().projectRegistry['/tmp/newer']).toBeDefined())

        await act(async () => {
            first.resolve(jsonResponse([projectRow('/tmp/initial'), projectRow('/tmp/stale')]))
            await first.promise
        })
        await new Promise((resolve) => setTimeout(resolve, 0))
        expect(useStore.getState().projectRegistry['/tmp/newer']).toBeDefined()
        expect(useStore.getState().projectRegistry['/tmp/stale']).toBeUndefined()
        unmount()
    })

    it('cancels in-flight live refreshes on unmount and on environment switch', async () => {
        const inFlightForUnmount = deferred<Response>()
        const inFlightForSwitch = deferred<Response>()
        let calls = 0
        vi.stubGlobal('fetch', vi.fn((input: RequestInfo | URL) => {
            const url = resolveRequestUrl(input)
            if (isProjectsListUrl(url)) {
                calls += 1
                return calls === 1 ? inFlightForUnmount.promise : inFlightForSwitch.promise
            }
            return Promise.resolve(jsonResponse({}))
        }))

        act(() => {
            useStore.getState().registerProject('/tmp/local')
        })
        const firstHook = renderHook(() => {
            const hydrateProjectRegistry = useStore((state) => state.hydrateProjectRegistry)
            useProjectRegistryBootstrap({ hydrateProjectRegistry, enabled: false })
        })
        act(() => { window.dispatchEvent(new Event('spark:projects-live-event')) })
        firstHook.unmount()
        await act(async () => {
            inFlightForUnmount.resolve(jsonResponse([projectRow('/tmp/local'), projectRow('/tmp/after-unmount')]))
            await inFlightForUnmount.promise
        })
        await new Promise((resolve) => setTimeout(resolve, 0))
        expect(useStore.getState().projectRegistry['/tmp/after-unmount']).toBeUndefined()

        const secondHook = renderHook(() => {
            const hydrateProjectRegistry = useStore((state) => state.hydrateProjectRegistry)
            useProjectRegistryBootstrap({ hydrateProjectRegistry, enabled: false })
        })
        act(() => { window.dispatchEvent(new Event('spark:projects-live-event')) })
        await act(async () => {
            await switchEnvironment('env-remote')
            resetStoreForEnvironmentSwitch(false)
        })
        await act(async () => {
            inFlightForSwitch.resolve(jsonResponse([projectRow('/tmp/local-leaked')]))
            await inFlightForSwitch.promise
        })
        await new Promise((resolve) => setTimeout(resolve, 0))
        expect(useStore.getState().projectRegistry['/tmp/local-leaked']).toBeUndefined()
        secondHook.unmount()
    })
})
