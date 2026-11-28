import { isModelSelectionValid } from '@/lib/llmSuggestions'
import { ModelChooser } from '@/components/model-chooser/ModelChooser'
import { EMPTY_MODEL_SETTINGS } from '@/components/model-chooser/modelSelection'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import { Button } from '@/components/ui/button'
import { useLlmProfiles } from '@/lib/useLlmProfiles'
import { useModelOptions } from '@/components/model-chooser/useModelOptions'
import { useModelSettingsEditor } from './hooks/useModelSettingsEditor'
import { SaveStatus } from './SaveStatus'

// Small, fast models for the first provider available: Codex, then Claude Code.
const UTILITY_DEFAULTS = [
    { ...EMPTY_MODEL_SETTINGS, provider: 'codex', model: 'gpt-5.6-luna' },
    { ...EMPTY_MODEL_SETTINGS, provider: 'claude-code', model: 'claude-sonnet-5-5' },
]

export function UtilityModelSettingsEditor({ projectPath }: { projectPath: string | null }) {
    const editor = useModelSettingsEditor(undefined, 'utility_models')
    const profiles = useLlmProfiles()
    const discovery = useModelOptions(projectPath)
    const utilityDefault = UTILITY_DEFAULTS.find(({ provider }) => discovery?.payload?.providers?.[provider]?.status === 'available') ?? EMPTY_MODEL_SETTINGS
    const invalidModel = !!editor.draft && (
        Boolean(editor.draft.provider?.startsWith('acp:'))
        || !isModelSelectionValid(editor.draft.llm_profile || editor.draft.provider || '', editor.draft.model, profiles)
    )
    const missingSelection = !!editor.draft && !editor.draft.provider && !editor.draft.llm_profile
    return <Card className="gap-4 py-4">
        <CardHeader className="gap-1 px-4"><h2 className="text-base font-semibold">Utility model</h2></CardHeader>
        <CardContent className="space-y-3 px-4 pt-0">
            <p className="text-sm text-muted-foreground">A small, fast model Spark uses for housekeeping, such as naming threads. Off until you choose one; Spark does not fall back to the chat model.</p>
            {editor.pending ? <p role="status">Updating…</p> : !editor.saved && !editor.error ? <p role="status">Loading settings…</p> : null}
            <fieldset disabled={!editor.saved || editor.pending} className="space-y-3">
                <Label className="flex items-center gap-2 text-sm"><Switch checked={editor.draft !== null}
                    onCheckedChange={(checked) => editor.setDraft(checked ? { ...utilityDefault } : null)} />Use a utility model</Label>
                {editor.draft && <ModelChooser sessionControls={false} excludeAcp disabled={!editor.saved || editor.pending} value={editor.draft} onChange={next => editor.setDraft(next.provider || next.llm_profile ? next : { ...EMPTY_MODEL_SETTINGS })} projectPath={projectPath} inheritLabel="Choose a model" invalidModel={!!invalidModel} />}
            </fieldset>
            <div className="flex flex-wrap gap-2">
                <Button aria-label="Save utility model" size="sm" disabled={!editor.dirty || editor.pending || !!invalidModel || missingSelection} onClick={() => void editor.save()}>Save</Button>
                <Button aria-label="Discard utility model changes" size="sm" variant="ghost" disabled={editor.pending || (!editor.dirty && !editor.error)} onClick={() => void editor.discard()}>Discard</Button>
            </div>
            {!editor.draft && editor.saved?.repair_defaults && <Button variant="outline" disabled={editor.pending} onClick={() => editor.setDraft(editor.saved!.repair_defaults!)}>Reset to defaults</Button>}
            {editor.saved?.validation_errors?.map((error) => <p role="alert" key={error}>{error}</p>)}
            <SaveStatus message={editor.message} error={editor.error} dirty={editor.dirty} />
        </CardContent>
    </Card>
}
