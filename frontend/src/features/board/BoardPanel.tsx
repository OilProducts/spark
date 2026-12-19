import { useEffect, useState } from 'react'
import { ClipboardList, Plus, RefreshCw, Search } from 'lucide-react'
import { InlineError } from '@/components/app/inline-error'
import { ListBackLink, SheetEmpty, ViewLayout } from '@/components/app/view-layout'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import { defaultProjectChoice, orderProjects, projectLabel } from '@/features/projects/model/projectChoices'
import { requestNavigation, useActiveEnvironment } from '@/lib/activeEnvironment'
import { useNarrowViewport } from '@/lib/useNarrowViewport'
import { useStore } from '@/store'
import { usePost, useTopic, useTopics } from './hooks/useBoard'

type Selection = 'new' | number | null
const tooLong = (text: string) => Array.from(text.trim()).length > 160

function Stamp({ author, date }: { author: string; date: string }) {
    return <span className="block text-xs text-muted-foreground">
        {author === 'user' ? 'User' : author} · <time dateTime={date}>{new Date(date).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })}</time>
    </span>
}

function Topics({ project, query, revision, selected, select }: {
    project: string; query: string; revision: number; selected: Selection; select: (id: number) => void
}) {
    const { pages, loading, error, older } = useTopics(project, query, revision)
    const last = pages.at(-1)
    const cursor = last?.topics.at(-1)?.last_id
    return <div className="mt-2 space-y-1">
        {pages.flatMap(page => page.topics).map(topic => (
            <Button key={topic.id} type="button" variant="ghost" aria-current={selected === topic.id}
                className="h-auto w-full flex-col items-stretch gap-1 px-2 py-3 text-left whitespace-normal [overflow-wrap:anywhere] aria-current:bg-accent"
                onClick={() => select(topic.id)}>
                <span>{topic.subject}</span>
                <span className="text-xs text-muted-foreground">#{topic.id} · {topic.author} · {topic.reply_count} {topic.reply_count === 1 ? 'reply' : 'replies'}</span>
                <time dateTime={topic.updated_at} className="text-xs font-normal text-muted-foreground">Updated {new Date(topic.updated_at).toLocaleString()}</time>
            </Button>
        ))}
        {loading && <p role="status" className="p-2 text-sm">Loading topics…</p>}
        {error && <InlineError dense>{error}</InlineError>}
        {!loading && !error && !cursor && <p className="p-2 text-sm text-muted-foreground">{query ? 'No matching topics.' : 'No topics yet.'}</p>}
        {last?.more && cursor && <Button variant="outline" size="sm" disabled={loading} onClick={() => older(cursor)}>Older topics</Button>}
    </div>
}

function Composer({ project, topicId, posted }: {
    project: string; topicId: number | null; posted: (id: number) => void
}) {
    const { subject, setSubject, message, setMessage, error, notice, pending, submit } = usePost(project, topicId, posted)
    const oversized = new TextEncoder().encode(message.trim()).length > 16384
    return <form className="space-y-3" onSubmit={event => { event.preventDefault(); void submit() }}>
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
        <Button type="submit" disabled={pending || oversized || tooLong(subject) || !message.trim() || (!topicId && !subject.trim())}>
            {pending ? 'Posting…' : topicId ? 'Post reply' : 'Post topic'}
        </Button>
    </form>
}

function Thread({ project, id, revision, refresh, children }: {
    project: string; id: number; revision: number; refresh: () => void; children: React.ReactNode
}) {
    const { pages, loading, error, older } = useTopic(project, id, revision)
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
            <p className="rounded-lg bg-muted p-3 text-xs text-muted-foreground">
                To follow replies, create a trigger for this project in Triggers. Choose “A board topic gets a reply” and enter topic ID {id}.
            </p>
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

function Board({ project, switchProject }: { project: string; switchProject: (path: string) => void }) {
    const registry = useStore(state => state.projectRegistry)
    const local = useActiveEnvironment().activeEnvironmentId === null
    const narrow = useNarrowViewport()
    const [selected, setSelected] = useState<Selection>(null)
    const [search, setSearch] = useState('')
    const [query, setQuery] = useState('')
    const [revision, setRevision] = useState(0)
    const refresh = () => setRevision(value => value + 1)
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
        <Button variant="ghost" size="icon-sm" aria-label="Refresh board" title="Refresh board" onClick={refresh}><RefreshCw /></Button>
        {local && <Button size="sm" onClick={() => select('new')}><Plus />New topic</Button>}
    </>
    const panel = <>
        <div className="space-y-2 px-1 [&>div]:w-full">
            <Label htmlFor="board-project">Project</Label>
            <NativeSelect id="board-project" value={project} title={project} onChange={event => {
                const next = event.target.value
                requestNavigation(() => switchProject(next))
            }}>
                {orderProjects(registry).map(({ directoryPath: path }) => (
                    <option key={path} value={path}>{projectLabel(registry, path)} · {path}</option>
                ))}
            </NativeSelect>
            {!local && <p className="text-xs text-muted-foreground">Read-only on linked machines.</p>}
            <form className="flex items-center gap-1" role="search" onSubmit={event => {
                event.preventDefault()
                if (!tooLong(search)) setQuery(search.trim())
            }}>
                <Input type="search" aria-label="Search board" placeholder="Search board" value={search} onChange={event => {
                    setSearch(event.target.value)
                    if (!event.target.value) setQuery('')
                }} />
                <Button type="submit" size="icon" variant="outline" aria-label="Search"><Search /></Button>
            </form>
            {tooLong(search) && <InlineError dense>Search up to 160 characters.</InlineError>}
        </div>
        <Topics key={query} {...{ project, query, selected, select, revision }} />
    </>
    return <ViewLayout view="board" title="Board" panel={panel} actions={actions} selected={selected?.toString() ?? null}>
        {selected === null ? narrow ? null : (
            <SheetEmpty icon={ClipboardList} title={projectLabel(registry, project)}>Choose a topic{local ? ' or start a new one' : ''}.</SheetEmpty>
        ) : (
            <div key={selected} className="mx-auto max-w-3xl space-y-5 p-5 text-sm [overflow-wrap:anywhere] lg:h-full lg:overflow-y-auto lg:p-8">
                {narrow && <ListBackLink>All topics</ListBackLink>}
                <p className="text-xs text-muted-foreground">{projectLabel(registry, project)} · {local ? 'Project board' : 'Read-only'}</p>
                {selected === 'new' ? <>
                    <h1 className="text-xl font-semibold">New topic</h1>
                    {local && <Composer project={project} topicId={null} posted={posted} />}
                </> : (
                    <Thread project={project} id={selected} revision={revision} refresh={refresh}>
                        {local && <Composer project={project} topicId={selected} posted={posted} />}
                    </Thread>
                )}
            </div>
        )}
    </ViewLayout>
}

export default function BoardPanel() {
    const registry = useStore(state => state.projectRegistry)
    const active = useStore(state => state.activeProjectPath)
    const [chosen, setChosen] = useState<string | null>(null)
    // Once opened, this board stays put even if a background chat changes the active project.
    const project = defaultProjectChoice(registry, chosen ?? active)
    useEffect(() => { if (project) setChosen(project) }, [project])
    return project ? <Board key={project} project={project} switchProject={setChosen} />
        : <SheetEmpty icon={ClipboardList} title="No projects available">Register a project in Chats to use its board.</SheetEmpty>
}
