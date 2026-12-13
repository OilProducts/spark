import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { useStore } from '@/store'
import { fetchProjectBrowseValidated, fetchProjectMetadataValidated, registerProjectValidated } from '@/lib/api/workspaceApi'
import { useAddProject } from '../useAddProject'

vi.mock('@/lib/api/workspaceApi', async (importOriginal) => ({
    ...await importOriginal<typeof import('@/lib/api/workspaceApi')>(),
    fetchProjectBrowseValidated: vi.fn(),
    fetchProjectMetadataValidated: vi.fn(),
    registerProjectValidated: vi.fn(),
}))

beforeEach(() => {
    useStore.setState(useStore.getInitialState(), true)
    vi.stubGlobal('fetch', vi.fn(() => new Promise(() => {})))
})
afterEach(() => { vi.unstubAllGlobals(); vi.resetAllMocks() })

it.each(['\\\\server\\share\\repo', '//server/share/repo'])('uses one request and registry key for %s', async (uncPath) => {
    vi.mocked(fetchProjectBrowseValidated).mockResolvedValue({ current_path: uncPath, parent_path: '\\\\server\\share', roots: [], entries: [] })
    vi.mocked(fetchProjectMetadataValidated).mockResolvedValue({ branch: 'main', commit: 'abc123' })
    vi.mocked(registerProjectValidated).mockResolvedValue({
        project_id: 'repo', project_path: '\\\\server\\share\\repo', display_name: 'repo', created_at: '2026-11-01T00:00:00Z',
        last_opened_at: '2026-11-01T00:00:00Z', is_favorite: false, is_default: false, folder_exists: true,
    })
    const { result } = renderHook(() => useAddProject())

    await act(() => result.current.onOpenProjectDirectoryChooser())
    await act(() => result.current.onSelectProjectBrowserDirectory())

    expect(fetchProjectMetadataValidated).toHaveBeenCalledWith('//server/share/repo')
    expect(registerProjectValidated).toHaveBeenCalledWith('//server/share/repo')
    expect(Object.keys(useStore.getState().projectRegistry)).toEqual(['//server/share/repo'])
    expect(useStore.getState().projectRegistrationError).toBeNull()
})

it('keeps the UNC share prefix for a folder named with a line or paragraph separator', async () => {
    for (const name of ['repo\u2028one', 'repo\u2029two']) {
        vi.mocked(fetchProjectBrowseValidated).mockResolvedValue({ current_path: `\\\\fileserver\\share\\${name}`, parent_path: '\\\\fileserver\\share', roots: [], entries: [] })
        // The preflight refusing keeps registration out of this check.
        vi.mocked(fetchProjectMetadataValidated).mockRejectedValue(new Error('stop'))
        const { result, unmount } = renderHook(() => useAddProject())
        await act(() => result.current.onOpenProjectDirectoryChooser())
        await act(() => result.current.onSelectProjectBrowserDirectory())
        expect(fetchProjectMetadataValidated).toHaveBeenLastCalledWith(`//fileserver/share/${name}`)
        unmount()
    }
})
