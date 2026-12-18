import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Textarea } from '@/components/ui/textarea'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import { Field, FieldLabel } from '@/components/ui/field'
import { useRuntimeSettingsEditor } from './hooks/useRuntimeSettingsEditor'
import { SaveStatus } from './SaveStatus'

const isShadowed = (source?: string) => !!source && !['stored', 'built-in default'].includes(source)

export function RuntimeSettingsEditor() {
    const { saved, draft, setDraft, pending, error, message, setMessage, dirty, save, discard } = useRuntimeSettingsEditor()
    const source = saved?.sources?.ui_dir
    return <Card className="gap-4 py-4">
        <CardHeader className="px-4"><h2 className="text-base font-semibold">Runtime paths</h2></CardHeader>
        <CardContent className="space-y-3 px-4">
            {pending ? <p role="status">Updating…</p> : !saved && !error ? <p role="status">Loading settings…</p> : null}
            <p className="text-sm text-muted-foreground">Changes require restart. Leave a path empty to use its default.</p>
            {draft && saved && <>
                <Field>
                    <FieldLabel htmlFor="runtime-ui_dir">UI directory</FieldLabel>
                    <Input id="runtime-ui_dir" disabled={pending} value={draft.ui_dir ?? ''} placeholder="Not configured" onChange={(event) => { setDraft({ ...draft, ui_dir: event.target.value || null }); setMessage('') }} />
                    {(!saved.effective || isShadowed(source) || saved.effective.ui_dir !== saved.stored?.ui_dir) &&
                        <p className="text-xs text-muted-foreground">In use: {saved.effective ? saved.effective.ui_dir ?? 'Not configured' : 'Unavailable'}{source ? ` · ${source}` : ''}</p>}
                </Field>
                <Field>
                    <FieldLabel htmlFor="runtime-project-roots">Project roots (one absolute path per line)</FieldLabel>
                    <Textarea id="runtime-project-roots" className="min-h-20" disabled={pending} placeholder="Default roots" value={draft.project_roots.join('\n')} onChange={(event) => { setDraft({ ...draft, project_roots: event.target.value ? event.target.value.split('\n') : [] }); setMessage('') }} />
                    {(!saved.effective || isShadowed(saved.sources?.project_roots) || saved.effective.project_roots.join('\n') !== (saved.stored?.project_roots ?? []).join('\n')) && (
                        <p className="text-xs text-muted-foreground">In use: {saved.effective ? saved.effective.project_roots.join(', ') || 'Default roots' : 'Unavailable'}{saved.sources?.project_roots ? ` · ${saved.sources.project_roots}` : ''}</p>
                    )}
                </Field>
                <div className="flex flex-wrap gap-2">
                    <Button size="sm" aria-label="Save runtime paths" disabled={!dirty || pending} onClick={() => void save()}>Save</Button>
                    <Button size="sm" aria-label="Discard runtime paths changes" variant="ghost" disabled={pending || (!dirty && !error)} onClick={() => void discard()}>Discard</Button>
                </div>
            </>}
            {saved?.validation_errors?.length && saved.active_startup ? <p className="text-xs text-muted-foreground">Running paths: UI {saved.active_startup.ui_dir ?? 'not configured'}, roots {saved.active_startup.project_roots.join(', ') || 'default roots'}.</p> : null}
            {!draft && saved?.repair_defaults && <Button variant="outline" disabled={pending} onClick={() => setDraft(saved!.repair_defaults!)}>Reset to defaults</Button>}
            {saved?.validation_errors?.map((error) => <p role="alert" key={error}>{error}</p>)}
            <SaveStatus message={message} error={error} dirty={dirty} />
        </CardContent>
    </Card>
}
