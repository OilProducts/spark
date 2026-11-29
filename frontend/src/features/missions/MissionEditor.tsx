import { useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Empty, EmptyDescription } from '@/components/ui/empty'
import { InlineError } from '@/components/app/inline-error'
import { Well } from '@/components/app/well'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import { Label } from '@/components/ui/label'
import { NativeSelect, NativeSelectOption } from '@/components/ui/native-select'
import { fetchPlaybooks, type Mission, type Fields, type Playbook } from './model/missionApi'

type Props = {
    editing: Mission | null; draft: Fields; latest?: Mission
    busy: boolean; conflict: boolean; error: string; unsaved: boolean; focusRequest: number
    /** The mission's project; its playbooks are offered. */
    project: string
    /** The project a new mission is drafted in. */
    projectName?: string
    setDraft: (fields: Fields) => void
    save: () => Promise<void>; archive: () => Promise<void>; close: () => void; discard: () => void; reconcile: () => void
}
type Core = 'title' | 'description' | 'archived'
const fieldLabels: Record<Core, string> = { title: 'Title', description: 'Objective', archived: 'Archived' }
function display(value: Fields[Core] | undefined) {
    if (typeof value === 'boolean') return value ? 'Yes' : 'No'
    return value || 'Empty'
}
export function MissionEditor({ editing, draft, latest, busy, conflict, error, unsaved, focusRequest, project, projectName, setDraft, save, archive, close, discard, reconcile }: Props) {
    const heading = useRef<HTMLHeadingElement>(null)
    const title = useRef<HTMLInputElement>(null)
    useEffect(() => { title.current?.focus({ preventScroll: true }) }, [focusRequest])
    const changed = latest && latest.revision > (editing?.revision ?? 0)
    const [playbooks, setPlaybooks] = useState<Playbook[]>([])
    const [playbooksError, setPlaybooksError] = useState('')
    const started = Boolean(editing?.started_at)
    useEffect(() => {
        if (started) return
        let disposed = false
        setPlaybooksError('')
        fetchPlaybooks(project).then(value => { if (!disposed) setPlaybooks(value) }, (e: Error) => { if (!disposed) setPlaybooksError(e.message) })
        return () => { disposed = true }
    }, [started, project])
    return <section aria-label="Mission details" className="flex min-h-0 min-w-0 flex-1 flex-col" onKeyDown={e => {
        if (e.key === 'Escape' && !e.defaultPrevented && !e.nativeEvent.isComposing && !busy) { e.stopPropagation(); close() }
    }}>
        <header className="shrink-0 border-b border-border px-6 pt-5 pb-4">
            {projectName && <p data-testid="new-mission-project" className="mb-1.5 text-xs text-muted-foreground">New mission in <span className="text-foreground">{projectName}</span></p>}
            <h1 ref={heading} tabIndex={-1} className="text-xl font-semibold tracking-tight break-words focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">{editing?.fields.title ?? 'New mission'}</h1>
            {unsaved && <p className="mt-1 text-xs text-muted-foreground">Unsaved changes</p>}
        </header>
        <form className="flex min-h-0 flex-1 flex-col" onSubmit={e => { e.preventDefault(); void save() }}>
        <div className="min-h-0 flex-1 overflow-y-auto px-6 py-5"><div className="max-w-3xl space-y-4 text-sm">
            {error && <InlineError>{error}</InlineError>}
            {conflict && !changed && <p role="status">This mission changed. Refresh to see the latest version; your draft is kept.</p>}
            {changed && <Well role="status" className="space-y-3">
                <p>A newer version exists. Your edits are kept and win when you reconcile.</p>
                <dl className="space-y-2">{(Object.keys(fieldLabels) as Core[]).filter(key => latest.fields[key] !== editing?.fields[key]).map(key => <div key={key}><dt className="font-medium">{fieldLabels[key]}</dt><dd className="whitespace-pre-wrap break-words text-muted-foreground">{display(latest.fields[key])}</dd></div>)}</dl>
                <Button variant="outline" type="button" disabled={busy} onClick={reconcile}>Reconcile with latest revision</Button>
            </Well>}
            <fieldset disabled={busy} className="grid min-w-0 gap-4">
                <Label className="grid gap-2">Title<Input ref={title} required value={draft.title} onChange={e => setDraft({ ...draft, title: e.target.value })} /></Label>
                <Label className="grid gap-2">Objective<Textarea className="min-h-32" value={draft.description} onChange={e => setDraft({ ...draft, description: e.target.value })} /></Label>
                {!started && <Label className="grid gap-2">Playbook<NativeSelect className="w-full" value={draft.playbook ?? ''} onChange={e => setDraft({ ...draft, playbook: e.target.value || null })}>
                    <NativeSelectOption value="">None</NativeSelectOption>
                    {draft.playbook && !playbooks.some(p => p.name === draft.playbook) && <NativeSelectOption value={draft.playbook}>{draft.playbook}</NativeSelectOption>}
                    {playbooks.map(p => <NativeSelectOption key={p.name} value={p.name} title={p.description}>{p.title || p.name}</NativeSelectOption>)}
                </NativeSelect></Label>}
                {!started && playbooksError && <InlineError>{playbooksError}</InlineError>}
            </fieldset>
            {editing && <div className="border-t border-border pt-4"><Button type="button" size="sm" variant="outline" disabled={busy || Boolean(changed) || conflict} onClick={() => void archive()}>{editing.fields.archived ? 'Restore mission' : 'Archive mission'}</Button></div>}
            {editing && <details className="border-t border-border pt-4"><summary className="cursor-pointer rounded-sm font-medium focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">Activity</summary><ol className="mt-2 space-y-3">{(latest ?? editing).activity.map(a => <li key={a.revision} className="border-b border-border pb-3">
                <p className="text-xs text-muted-foreground">{a.actor === 'assistant' ? 'Assistant' : 'Human'} · <time>{a.at}</time></p>
                {a.note && <p className="mt-1 whitespace-pre-wrap break-words">{a.note}</p>}
                {a.after && <ul className="mt-1 space-y-1">{(Object.keys(fieldLabels) as Core[]).filter(key => a.after?.[key] !== a.before?.[key]).map(key => <li key={key} className="whitespace-pre-wrap break-words">{fieldLabels[key]}: {a.before && `${display(a.before[key])} → `}{display(a.after![key])}</li>)}</ul>}
            </li>)}</ol>{!editing.activity.length && <Empty className="mt-2 text-xs"><EmptyDescription>No activity yet</EmptyDescription></Empty>}</details>}
        </div></div>
        <footer className="flex shrink-0 flex-wrap gap-2 border-t border-border px-6 py-4">
            <Button type="submit" size="sm" aria-label={editing && !busy ? 'Save mission' : undefined} disabled={busy || Boolean(changed) || conflict}>{busy ? 'Saving…' : editing ? 'Save' : 'Create mission'}</Button>
            {/* Close keeps the draft for later; Discard throws it away. */}
            <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={close}>Close</Button>
            <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={discard}>{editing ? 'Discard changes' : 'Discard draft'}</Button>
        </footer>
        </form>
    </section>
}
