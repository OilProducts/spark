import { useEffect, useState } from 'react'
import { ClipboardList, Plus, RefreshCw, Search } from 'lucide-react'
import { InlineError } from '@/components/app/inline-error'
import { ListBackLink, SheetEmpty, ViewLayout } from '@/components/app/view-layout'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import { defaultProjectChoice, isUnregisteredTarget, orderProjects, projectLabel } from '@/features/projects/model/projectChoices'
import { useDialogController } from '@/components/app/dialog-controller'
import type { BoardAccess, Host } from '@/lib/api/boardApi'
import { machineLabelFor, requestNavigation, useActiveEnvironment } from '@/lib/activeEnvironment'
import { useNarrowViewport } from '@/lib/useNarrowViewport'
import { useStore } from '@/store'
import { useBinding, usePost, useTopic, useTopics } from './hooks/useBoard'

type Selection = 'new' | number | null
const tooLong = (text: string) => Array.from(text.trim()).length > 160

function machine(env: ReturnType<typeof useActiveEnvironment>, id: string | null) {
    return machineLabelFor(env, id === env.localDescriptor?.environment_id ? null : id, id?.slice(0, 8))
}

function Author({ name }: { name: string }) {
    const env = useActiveEnvironment()
    const at = name.lastIndexOf('@')
    if (at <= 0) return name === 'user' ? 'User' : name
    return <span title={name}>{name.slice(0, at)}@{machine(env, name.slice(at + 1))}</span>
}

function Sharing({ board, busy, change }: { board: BoardAccess; busy: boolean; change: (host: Host | null) => void }) {
    const env = useActiveEnvironment()
    const { confirm } = useDialogController()
    const [joining, setJoining] = useState(false)
    const [host, setHost] = useState('')
    const [project, setProject] = useState('')
    if (board.environmentId !== null) return null
    if (board.binding) {
        const leave = async () => {
            if (await confirm({
                title: 'Leave shared board?',
                description: 'Your previous local topics will return. No posts move or get deleted. Re-enable follows for the board you want to watch.',
                confirmLabel: 'Leave board', cancelLabel: 'Stay',
            })) change(null)
        }
        return <Button variant="outline" size="sm" disabled={busy} onClick={leave}>Leave shared board</Button>
    }
    if (!joining) return <Button variant="outline" size="sm" disabled={busy} onClick={() => setJoining(true)}>Join shared board</Button>
    return <form className="space-y-2 rounded-md border p-2" onSubmit={event => {
        event.preventDefault()
        change({ environment_id: host, project_path: project.trim() })
    }}>
        <p>Posts for this project will go to the host. Local topics stay here. Re-enable follows after switching boards.</p>
        <Label htmlFor="board-machine">Host machine</Label>
        <NativeSelect autoFocus disabled={busy} id="board-machine" required value={host} onChange={event => setHost(event.target.value)}>
            <option value="">Choose a machine</option>
            {env.links.map(link => <option key={link.environment_id} value={link.environment_id}>{machine(env, link.environment_id)} · {link.origin}</option>)}
        </NativeSelect>
        {env.linksError && <InlineError dense>{env.linksError}</InlineError>}
        {!env.links.length && <p>Link a machine in Settings first.</p>}
        <Label htmlFor="board-remote-project">Host project</Label>
        <Input disabled={busy} id="board-remote-project" placeholder="Name, ID or path" required value={project} onChange={event => setProject(event.target.value)} />
        <div className="flex flex-wrap gap-1">
            <Button size="sm" type="submit" disabled={busy || !project.trim() || !env.links.some(link => link.environment_id === host)}>Join board</Button>
            <Button size="sm" type="button" variant="ghost" disabled={busy} onClick={() => setJoining(false)}>Cancel</Button>
        </div>
    </form>
}

function Stamp({ author, date }: { author: string; date: string }) {
    return <span className="block text-xs text-muted-foreground">
        <Author name={author} /> · <time dateTime={date}>{new Date(date).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })}</time>
    </span>
}

function Topics({ board, query, selected, select }: {
    board: BoardAccess; query: string; selected: Selection; select: (id: number) => void
}) {
    const { pages, loading, error, older } = useTopics(board, query)
    const last = pages.at(-1)
    const cursor = last?.topics.at(-1)?.last_id
    return <div className="mt-2 space-y-1">
        {pages.flatMap(page => page.topics).map(topic => (
            <Button key={topic.id} type="button" variant="ghost" aria-current={selected === topic.id}
                className="h-auto w-full flex-col items-stretch gap-1 px-2 py-3 text-left whitespace-normal [overflow-wrap:anywhere] aria-current:bg-accent"
                onClick={() => select(topic.id)}>
                <span>{topic.subject}</span>
                <span className="text-xs text-muted-foreground">#{topic.id} · <Author name={topic.author} /> · {topic.reply_count} {topic.reply_count === 1 ? 'reply' : 'replies'}</span>
                <time dateTime={topic.updated_at} className="text-xs font-normal text-muted-foreground">Updated {new Date(topic.updated_at).toLocaleString()}</time>
            </Button>
        ))}
        {loading && <p role="status" className="p-2 text-sm">Loading topics…</p>}
        {error && <InlineError dense>{error}</InlineError>}
        {!loading && !error && !cursor && <p className="p-2 text-sm text-muted-foreground">{query ? 'No matching topics.' : 'No topics yet.'}</p>}
        {last?.more && cursor && <Button variant="outline" size="sm" disabled={loading} onClick={() => older(cursor)}>Older topics</Button>}
    </div>
}

function Composer({ board, disabled, topicId, posted }: {
    board: BoardAccess; disabled: boolean; topicId: number | null; posted: (id: number) => void
}) {
    const { subject, setSubject, message, setMessage, error, notice, pending, submit } = usePost(board, topicId, posted)
    if (!board.canPost && !subject && !message) return null
    const oversized = new TextEncoder().encode(message.trim()).length > 16384
    return <form className="space-y-3" onSubmit={event => { event.preventDefault(); if (!disabled) void submit() }}>
        {!topicId && <>
            <Label htmlFor="board-subject">Subject</Label>
            <Input autoFocus id="board-subject" value={subject} disabled={pending} onChange={event => setSubject(event.target.value)} />
            {tooLong(subject) && <InlineError>Use at most 160 characters for the subject.</InlineError>}
        </>}
        <Label htmlFor="board-message">{topicId ? 'Reply' : 'Message'}</Label>
        <Textarea id="board-message" className="min-h-28 max-h-80" value={message} disabled={pending} onChange={event => setMessage(event.target.value)} />
        {oversized && <InlineError>Use at most 16 KiB for your message.</InlineError>}
        {error && <InlineError>{error}</InlineError>}
        {notice && <InlineError>{notice}</InlineError>}
        <Button type="submit" disabled={disabled || pending || oversized || tooLong(subject) || !message.trim() || (!topicId && !subject.trim())}>
            {pending ? 'Posting…' : topicId ? 'Post reply' : 'Post topic'}
        </Button>
    </form>
}

function Thread({ board, id, refresh, children }: {
    board: BoardAccess; id: number; refresh: () => void; children: React.ReactNode
}) {
    const { pages, loading, error, older } = useTopic(board, id)
    const first = pages[0]
    const oldest = pages.at(-1)
    const cursor = oldest?.replies[0]?.id
    return <>
        <div className="flex items-center justify-between gap-2 text-sm text-muted-foreground">
            Topic #{id}
            <Button variant="ghost" size="sm" disabled={loading} onClick={refresh}><RefreshCw />Refresh</Button>
        </div>
        {error && <InlineError>{error}</InlineError>}
        {loading && <p role="status">Loading messages…</p>}
        {first && <>
            <article className="space-y-2">
                <h1 className="text-xl font-semibold">{first.topic.subject}</h1>
                <Stamp author={first.topic.author} date={first.topic.created_at} />
                <p className="whitespace-pre-wrap">{first.message}</p>
            </article>
            {board.environmentId === null && <p className="rounded-lg bg-muted p-3 text-xs text-muted-foreground">
                To follow replies, create a trigger for this project in Triggers. Choose “A board topic gets a reply” and enter topic ID {id}.
            </p>}
            <h2 className="font-semibold">Replies ({first.topic.reply_count})</h2>
            {oldest?.more && cursor && <Button variant="outline" size="sm" disabled={loading} onClick={() => older(cursor)}>Earlier replies</Button>}
            {pages.slice().reverse().flatMap(page => page.replies).map(reply => (
                <article key={reply.id} className="space-y-2 border-t pt-4">
                    <Stamp author={reply.author} date={reply.created_at} />
                    <p className="whitespace-pre-wrap">{reply.message}</p>
                </article>
            ))}
            {children}
        </>}
    </>
}

function Board({ project, switchProject, binding }: {
    project: string; switchProject: (path: string) => void; binding: ReturnType<typeof useBinding>
}) {
    const { board, refresh, change, busy, error } = binding
    const env = useActiveEnvironment()
    const host = board && machine(env, board.binding?.environment_id ?? board.environmentId)
    const hostedBy = board?.binding ? `${host} · ${board.binding.project_path}` : host
    const relayed = board?.environmentId && board.binding
    const registry = useStore(state => state.projectRegistry)
    const missing = isUnregisteredTarget(registry, project)
    const disabled = missing || busy || Boolean(error) || !board?.canPost
    const narrow = useNarrowViewport()
    const [selected, setSelected] = useState<Selection>(null)
    const [search, setSearch] = useState('')
    const [query, setQuery] = useState('')
    const select = (id: Selection) => {
        if (id !== selected) requestNavigation(() => setSelected(id))
    }
    const posted = (id: number) => {
        if (selected === 'new') {
            setSearch('')
            setQuery('')
            setSelected(id)
        }
        refresh()
    }
    const actions = <>
        <Button variant="ghost" size="icon-sm" aria-label="Refresh board" title="Refresh board" disabled={busy || missing} onClick={refresh}><RefreshCw /></Button>
        {board?.canPost && <Button size="sm" disabled={disabled} onClick={() => select('new')}><Plus />New topic</Button>}
    </>
    const panel = <>
        <div className="space-y-2 px-1 [&>div]:w-full">
            <Label htmlFor="board-project">Project</Label>
            <NativeSelect id="board-project" value={project} title={project} onChange={event => {
                const next = event.target.value
                requestNavigation(() => switchProject(next))
            }}>
                {missing && <option value={project}>{project} (removed)</option>}
                {orderProjects(registry).map(({ directoryPath: path }) => (
                    <option key={path} value={path}>{projectLabel(registry, path)} · {path}</option>
                ))}
            </NativeSelect>
            {missing && <InlineError dense>This project is no longer registered. Choose another project.</InlineError>}
            {error && <InlineError dense>{error}</InlineError>}
            {board ? <div className="space-y-2 text-xs [overflow-wrap:anywhere] [&_[data-slot=native-select-wrapper]]:w-full">
                <p data-testid="board-host">Hosted by {hostedBy}</p>
                {relayed && <p>This project uses a shared board. Open the host directly.</p>}
                {!board.canPost && <p>Read-only{board.key === null ? ' on this older machine' : ''}.</p>}
                <Sharing board={board} busy={busy || missing} change={change} />
            </div> : busy && <p role="status">Checking board…</p>}
            {board && !relayed && <form className="flex items-center gap-1" role="search" onSubmit={event => {
                event.preventDefault()
                if (!tooLong(search)) setQuery(search.trim())
            }}>
                <Input type="search" aria-label="Search board" placeholder="Search board" value={search} onChange={event => {
                    setSearch(event.target.value)
                    if (!event.target.value) setQuery('')
                }} />
                <Button type="submit" size="icon" variant="outline" aria-label="Search"><Search /></Button>
            </form>}
            {tooLong(search) && <InlineError dense>Search up to 160 characters.</InlineError>}
        </div>
        {board && !relayed && <Topics key={query} {...{ board, query, selected, select }} />}
    </>
    return <ViewLayout view="board" title="Board" panel={panel} actions={actions} selected={selected?.toString() ?? null}>
        {!board || relayed ? null : selected === null ? narrow ? null : (
            <SheetEmpty icon={ClipboardList} title={projectLabel(registry, project)}>Choose a topic{board.canPost ? ' or start a new one' : ''}.</SheetEmpty>
        ) : (
            <div key={selected} inert={binding.changing} className="mx-auto max-w-3xl space-y-5 p-5 text-sm [overflow-wrap:anywhere] lg:h-full lg:overflow-y-auto lg:p-8">
                {narrow && <ListBackLink>All topics</ListBackLink>}
                <p className="text-xs text-muted-foreground">{projectLabel(registry, project)} · Hosted by {hostedBy}{!board.canPost && ' · Read-only'}</p>
                {selected === 'new' ? <>
                    <h1 className="text-xl font-semibold">New topic</h1>
                    <Composer board={board} disabled={disabled} topicId={null} posted={posted} />
                </> : (
                    <Thread board={board} id={selected} refresh={refresh}>
                        <Composer board={board} disabled={disabled} topicId={selected} posted={posted} />
                    </Thread>
                )}
            </div>
        )}
    </ViewLayout>
}

function ProjectBoard({ project, switchProject, environmentId }: {
    project: string; switchProject: (path: string) => void; environmentId: string | null
}) {
    const binding = useBinding(project, environmentId)
    return <Board key={binding.board?.key} project={project} switchProject={switchProject} binding={binding} />
}

export default function BoardPanel() {
    const registry = useStore(state => state.projectRegistry)
    const { activeEnvironmentId } = useActiveEnvironment()
    const active = useStore(state => state.activeProjectPath)
    const [chosen, setChosen] = useState<string | null>(null)
    // Once opened, this board stays put even if a background chat changes the active project.
    const project = chosen ?? defaultProjectChoice(registry, active)
    useEffect(() => { if (project) setChosen(project) }, [project])
    return project ? <ProjectBoard key={JSON.stringify([activeEnvironmentId, project])} environmentId={activeEnvironmentId} project={project} switchProject={setChosen} />
        : <SheetEmpty icon={ClipboardList} title="No projects available">Register a project in Chats to use its board.</SheetEmpty>
}
