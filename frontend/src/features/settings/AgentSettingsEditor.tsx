import { NativeSelect } from '@/components/ui/native-select'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import { Field, FieldLabel } from '@/components/ui/field'
import { useAgentSettingsEditor } from './hooks/useAgentSettingsEditor'
import { SaveStatus } from './SaveStatus'

export function AgentSettingsEditor() {
    const editor = useAgentSettingsEditor()
    return <Card id="agent-environment" className="scroll-mt-4"><CardHeader><h2 className="text-base font-semibold">Agent environment and diagnostics</h2></CardHeader><CardContent className="space-y-3">
        <p className="text-sm text-muted-foreground">Host environment inheritance for ACP harnesses and diagnostic logging. Harness binaries, sign-in, and ACP registrations live in Models &amp; accounts › Agent harnesses.</p>
        {editor.pending ? <p role="status">Updating…</p> : !editor.saved && !editor.error ? <p role="status">Loading settings…</p> : null}
        {editor.saved?.validation_errors?.map((error) => <p role="alert" key={error} className="text-sm text-destructive">{error}</p>)}
        {!editor.draft && editor.saved?.repair_defaults && <div className="space-y-1">
            <Button variant="outline" disabled={editor.pending} onClick={() => editor.setDraft(editor.saved!.repair_defaults!)}>Reset what can’t be read</Button>
            <p className="text-xs text-muted-foreground">Shows these settings with the ones that can’t be read set to their defaults, for you to check and save. ACP harnesses are kept as they are.</p>
        </div>}
        {editor.draft && <fieldset disabled={editor.pending} className="space-y-3">
            <Field><FieldLabel htmlFor="agent-environment-inheritance">Environment variables for ACP harnesses</FieldLabel>
                <NativeSelect id="agent-environment-inheritance" value={editor.draft.environment_inheritance ?? 'inherit_core_only'} onChange={(event) => editor.setDraft((draft) => draft && ({ ...draft, environment_inheritance: event.target.value as 'inherit_all' | 'inherit_none' | 'inherit_core_only' }))}>
                    <option value="inherit_core_only">Core variables only</option><option value="inherit_all">All variables</option><option value="inherit_none">None</option>
                </NativeSelect>
                <p className="text-xs text-muted-foreground">Which host environment variables Spark passes to ACP harnesses.</p>
            </Field>
            <Label className="flex items-center gap-2 text-sm">
                <Switch checked={editor.draft.native?.agent_trace ?? false}
                    onCheckedChange={(checked) => editor.setDraft((draft) => draft && ({ ...draft, native: { ...draft.native, agent_trace: checked } }))} />
                Agent trace log
            </Label>
            <p className="text-xs text-muted-foreground">Extra diagnostic detail for troubleshooting. Leave off unless diagnosing a problem.</p>
        </fieldset>}
        <div className="flex flex-wrap gap-2">
        <Button size="sm" aria-label="Save agent environment and diagnostics" disabled={!editor.dirty || editor.pending || editor.invalid} onClick={() => void editor.save()}>Save</Button>
        <Button size="sm" aria-label="Discard agent environment and diagnostics changes" variant="ghost" disabled={editor.pending || (!editor.dirty && !editor.error)} onClick={() => void editor.discard()}>Discard</Button>
        </div>
        <SaveStatus message={editor.message} error={editor.error} dirty={editor.dirty} />
    </CardContent></Card>
}
