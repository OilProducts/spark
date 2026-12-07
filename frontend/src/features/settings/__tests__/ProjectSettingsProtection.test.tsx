import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, expect, it, vi } from 'vitest'
import { DialogProvider } from '@/components/app/dialog-controller'
import { ProjectPage } from '@/features/projects/components/ProjectPage'
import { useSettingsNavigationProtection } from '@/features/settings/hooks/useSettingsNavigationProtection'
import { useStore } from '@/store'
import { deleteProjectValidated } from '@/lib/api/workspaceApi'

vi.mock('@/lib/api/workspaceApi', async (original) => ({ ...await original<object>(), deleteProjectValidated: vi.fn() }))

beforeEach(() => {
    vi.clearAllMocks()
    useStore.setState({ activeProjectPath: '/project-one', projectPagePath: '/project-one', viewMode: 'home', projectRegistry: {
        '/project-one': { directoryPath: '/project-one', isFavorite: false, lastAccessedAt: null },
        '/project-two': { directoryPath: '/project-two', isFavorite: false, lastAccessedAt: null },
    } })
})

function MountedEditor({ dirty, pending = false }: { dirty: boolean; pending?: boolean }) {
    useSettingsNavigationProtection(dirty, pending)
    return null
}

function Page({ dirty, pending = false }: { dirty: boolean; pending?: boolean }) {
    const page = useStore((state) => state.projectPagePath)
    return page ? (
        <>
            <MountedEditor dirty={dirty} pending={pending} />
            <ProjectPage projectPath={page} chats={[]} formatConversationAgeShort={() => ''} pendingDeleteConversationId={null}
                onCreateConversationThread={() => {}} onSelectConversationThread={() => {}} onDeleteConversationThread={() => {}} />
        </>
    ) : <p>Left the project page</p>
}

const removeFromPage = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(screen.getByTestId('project-page-remove'))
    await user.click(await screen.findByRole('button', { name: 'Remove project' }))
}

it('asks about unsaved settings before removing a project, and only deletes once leaving is allowed', async () => {
    vi.mocked(deleteProjectValidated).mockResolvedValue(undefined as never)
    const user = userEvent.setup()
    render(<DialogProvider><Page dirty /></DialogProvider>)

    await removeFromPage(user)
    await user.click(await screen.findByRole('button', { name: 'Keep editing' }))
    expect(deleteProjectValidated).not.toHaveBeenCalled()
    expect(useStore.getState().projectRegistry['/project-one']).toBeDefined()

    await removeFromPage(user)
    await user.click(await screen.findByRole('button', { name: 'Discard and leave' }))
    await screen.findByText('Left the project page')
    expect(deleteProjectValidated).toHaveBeenCalledWith('/project-one')
    expect(useStore.getState().projectRegistry['/project-one']).toBeUndefined()
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument()
})

it('does not remove a project while settings are saving', async () => {
    const user = userEvent.setup()
    render(<DialogProvider><Page dirty pending /></DialogProvider>)

    await removeFromPage(user)
    expect(deleteProjectValidated).not.toHaveBeenCalled()
    expect(useStore.getState().projectPagePath).toBe('/project-one')
    expect(useStore.getState().projectRegistry['/project-one']).toBeDefined()
})
