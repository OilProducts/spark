import { Button } from '@/components/ui/button'
import { Card, CardContent } from '@/components/ui/card'
import { Field, FieldLabel } from '@/components/ui/field'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Switch } from '@/components/ui/switch'
import { useClientPreferencesEditor } from './hooks/useClientPreferencesEditor'
import type { Appearance } from '@/lib/theme'
import { SaveStatus } from './SaveStatus'

// The page's heading names these preferences, so each group is a section heading of its own,
// sized and spaced like the other categories' section headings, above the field labels.
const groupHeading = 'pt-6 text-base font-semibold first:pt-0'

export function ClientPreferencesEditor() {
    const editor = useClientPreferencesEditor()
    const hasCustomLayout = editor.draft?.home_sidebar_primary_split_ratio != null
    return <Card>
        <CardContent className="space-y-3">
            {editor.pending ? <p role="status">Updating…</p> : !editor.saved && !editor.error ? <p role="status">Loading settings…</p> : null}
            <fieldset disabled={!editor.draft || editor.pending} className="space-y-3">
                <h2 className={groupHeading}>Appearance</h2>
                <Field><FieldLabel htmlFor="preference-appearance">Theme</FieldLabel>
                    <NativeSelect id="preference-appearance" value={editor.theme}
                        onChange={(event) => editor.setTheme(event.target.value as Appearance)}>
                        <option value="system">System</option><option value="light">Light</option><option value="dark">Dark</option>
                    </NativeSelect>
                </Field>
                <h2 className={groupHeading}>Transcripts</h2>
                <Label className="flex items-center gap-2 text-sm">
                    <Switch id="preference-show_thinking" checked={editor.draft?.show_thinking ?? true}
                        onCheckedChange={(checked) => editor.setDraft((draft) => draft && ({ ...draft, show_thinking: checked }))} />
                    Show thinking
                </Label>
                <h2 className={groupHeading}>Layout</h2>
                <p className="-mt-1.5 text-sm text-muted-foreground">The chat sidebar layout is saved automatically.</p>
                <Button size="sm" variant="outline" disabled={!hasCustomLayout}
                    onClick={() => editor.setDraft((draft) => draft && ({
                        ...draft,
                        home_sidebar_primary_split_ratio: null,
                    }))}>Reset layout</Button>
            </fieldset>
            <div className="flex flex-wrap gap-2">
                <Button size="sm" aria-label="Save client preferences" disabled={!editor.dirty || editor.pending} onClick={() => void editor.save()}>Save</Button>
                <Button size="sm" aria-label="Discard client preferences changes" disabled={editor.pending || (!editor.dirty && !editor.error)} onClick={() => void editor.discard()}>Discard</Button>
            </div>
            <SaveStatus message={editor.message} error={editor.error} dirty={editor.dirty} />
        </CardContent>
    </Card>
}
