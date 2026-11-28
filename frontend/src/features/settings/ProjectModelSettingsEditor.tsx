import { useInheritedModelSettings } from '@/components/model-chooser/useInheritedModelSettings'
import { isModelSelectionValid } from '@/lib/llmSuggestions'
import { ModelChooser } from '@/components/model-chooser/ModelChooser'
import { EMPTY_MODEL_SETTINGS } from '@/components/model-chooser/modelSelection'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import { Button } from '@/components/ui/button'
import { useLlmProfiles } from '@/lib/useLlmProfiles'
import { useModelSettingsEditor } from './hooks/useModelSettingsEditor'
import { SaveStatus } from './SaveStatus'

export function ProjectModelSettingsEditor({ projectPath }: { projectPath: string }) {
    const editor = useModelSettingsEditor(projectPath)
    const profiles = useLlmProfiles()
    const inherited = useInheritedModelSettings()
    const invalidModel = !!editor.draft && !isModelSelectionValid(editor.draft.llm_profile || editor.draft.provider || '', editor.draft.model, profiles)
    return <Card className="gap-4 py-4">
        <CardHeader className="px-4"><h3 className="text-base font-semibold">Project model defaults</h3></CardHeader>
        <CardContent className="space-y-3 px-4">
            {editor.pending ? <p role="status">Updating…</p> : !editor.saved && !editor.error ? <p role="status">Loading settings…</p> : null}
            <p className="text-sm text-muted-foreground">Overrides for this project. Unsaved edits do not change the saved effective values below.</p>
            <p className="text-xs text-muted-foreground">Saved effective: {editor.saved?.effective ? <>
                Provider or profile: {profiles.find((p) => p.id === editor.saved?.effective?.llm_profile)?.label} {editor.saved.effective.llm_profile ?? editor.saved.effective.provider ?? 'Provider default'} ·
                Model: {editor.saved.effective.model ?? profiles.find((p) => p.id === editor.saved?.effective?.llm_profile)?.default_model ?? 'Provider default'} ·
                Reasoning effort: {editor.saved.effective.reasoning_effort ?? 'Provider default'}
            </> : editor.saved?.validation_errors?.length ? 'Unavailable' : 'Not set'}</p>
            <p className="text-xs text-muted-foreground">{editor.saved?.source === 'project' ? 'Project default' : 'Workspace default'}</p>
            <fieldset disabled={!editor.saved || editor.pending} className="space-y-3">
                <Label className="flex items-center gap-2 text-sm"><Switch disabled={!editor.draft && Boolean(editor.saved?.validation_errors?.length)} checked={editor.draft !== null}
                    onCheckedChange={(checked) => editor.setDraft(checked ? (editor.saved?.effective ? { ...editor.saved.effective } : { ...EMPTY_MODEL_SETTINGS }) : null)} />Override workspace model settings</Label>
                {editor.draft && <ModelChooser inherited={inherited} disabled={!editor.saved || editor.pending} value={editor.draft!} onChange={editor.setDraft} projectPath={projectPath} inheritLabel="Workspace default" invalidModel={!!invalidModel} />}
            </fieldset>
            <div className="flex flex-wrap gap-2"><Button aria-label="Save project model defaults" size="sm" disabled={!editor.dirty || editor.pending || !!invalidModel} onClick={() => void editor.save()}>Save</Button>
                <Button aria-label="Discard project model defaults changes" size="sm" variant="ghost" disabled={editor.pending || (!editor.dirty && !editor.error)} onClick={() => void editor.discard()}>Discard</Button></div>
            {!editor.draft && editor.saved?.repair_defaults && <Button variant="outline" disabled={editor.pending} onClick={() => editor.setDraft(editor.saved!.repair_defaults!)}>Reset to defaults</Button>}
            {editor.saved?.validation_errors?.map((error) => <p role="alert" key={error}>{error}</p>)}
            <SaveStatus message={editor.message} error={editor.error} dirty={editor.dirty} />
        </CardContent>
    </Card>
}
