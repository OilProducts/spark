import { useId, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import { Card, CardContent, CardHeader } from '@/components/ui/card'
import { parseExecutionProfiles, type ExecutionProfileSettings } from './services/profileSettings'
import { useProfileSettingsEditor } from './hooks/useProfileSettingsEditor'
import { SaveStatus } from './SaveStatus'
import { SettingsSummary } from './SettingsSummary'

const splitLines = (value: string) => value.split('\n').map((entry) => entry.trim()).filter(Boolean)
const duplicateIds = (profiles: { id: string }[]) => profiles.some((profile, index) => !profile.id.trim() || profile.id !== profile.id.trim() || profiles.findIndex((entry) => entry.id === profile.id) !== index)

const EXECUTION_MODE_PLACES: Record<ExecutionProfileSettings['mode'], string> = { native: 'On this computer', local_container: 'In a local container' }

function ExecutionProfileFields({ profile, index, change, remove, onValidity, deletionBlocked, invalidId, saved }: {
    saved: boolean; deletionBlocked: boolean; invalidId: boolean; profile: ExecutionProfileSettings; index: number; change: (patch: Partial<ExecutionProfileSettings>) => void; remove: () => void; onValidity: (invalid: boolean) => void
}) {
    const id = useId()
    const [metadata, setMetadata] = useState(JSON.stringify(profile.metadata, null, 2))
    const [error, setError] = useState('')
    const mounts = profile.metadata['container.mounts']
    const [mountText, setMountText] = useState(Array.isArray(mounts) ? mounts.join('\n') : '')
    return <details ref={(node) => { if (node && (invalidId || !profile.label.trim() || (profile.mode === 'local_container' && !profile.image?.trim()) || !!error)) node.open = true }} className="space-y-3 rounded-xl bg-muted p-3"><SettingsSummary>{profile.label || profile.id || `Execution profile ${index + 1}`} · {EXECUTION_MODE_PLACES[profile.mode]}{profile.enabled ? '' : ' · Off'}{saved ? '' : ' · Not saved yet'}</SettingsSummary>
        <Field><FieldLabel htmlFor={`${id}-id`}>Profile ID</FieldLabel><Input id={`${id}-id`} aria-invalid={invalidId} aria-describedby={invalidId ? `${id}-profile-error` : undefined} value={profile.id} onChange={(event) => change({ id: event.target.value })} /></Field>
        <Field><FieldLabel htmlFor={`${id}-label`}>Label</FieldLabel><Input id={`${id}-label`} aria-invalid={!profile.label.trim()} aria-describedby={!profile.label.trim() ? `${id}-profile-error` : undefined} value={profile.label} onChange={(event) => change({ label: event.target.value })} /></Field>
        {(invalidId || !profile.label.trim()) && <p id={`${id}-profile-error`} role="alert">Enter a unique profile ID without surrounding whitespace and a nonempty label.</p>}
        <Field><FieldLabel htmlFor={`${id}-mode`}>Mode</FieldLabel><NativeSelect id={`${id}-mode`} aria-label="Mode" value={profile.mode} onChange={(event) => change({ mode: event.target.value as ExecutionProfileSettings['mode'] })}><option value="native">{EXECUTION_MODE_PLACES.native}</option><option value="local_container">{EXECUTION_MODE_PLACES.local_container}</option></NativeSelect></Field>
        <Label className="flex items-center gap-2"><Switch checked={profile.enabled} onCheckedChange={(enabled) => change({ enabled })} />Enabled</Label>
        <div hidden={profile.mode !== 'local_container'} className="space-y-3">
        <Field><FieldLabel htmlFor={`${id}-image`}>Container image</FieldLabel><Input id={`${id}-image`} aria-invalid={profile.mode === 'local_container' && !profile.image?.trim()} aria-describedby={profile.mode === 'local_container' && !profile.image?.trim() ? `${id}-image-error` : undefined} value={profile.image ?? ''} onChange={(event) => change({ image: event.target.value || undefined })} /></Field>
        {profile.mode === 'local_container' && !profile.image?.trim() && <p id={`${id}-image-error`} role="alert">A container image is required.</p>}
        <Field><FieldLabel htmlFor={`${id}-mounts`}>Mounts (host:container[:options], one per line)</FieldLabel><Textarea id={`${id}-mounts`} value={mountText} onChange={(event) => {
            setMountText(event.target.value)
            const next = { ...profile.metadata, 'container.mounts': splitLines(event.target.value) }
            change({ metadata: next }); setMetadata(JSON.stringify(next, null, 2)); setError(''); onValidity(false)
        }} /></Field>
        </div>
        <details ref={(node) => { if (node && (!!error)) node.open = true }} className="space-y-3"><SettingsSummary>Advanced</SettingsSummary>
        <Field><FieldLabel htmlFor={`${id}-capabilities`}>Capabilities (one per line)</FieldLabel><Textarea id={`${id}-capabilities`} value={profile.capabilities.join('\n')} onChange={(event) => change({ capabilities: event.target.value.split('\n') })} onBlur={(event) => change({ capabilities: splitLines(event.target.value) })} /></Field>
        <Field><FieldLabel htmlFor={`${id}-metadata`}>Metadata (JSON object)</FieldLabel><Textarea id={`${id}-metadata`} className="font-mono text-xs" aria-invalid={!!error} aria-describedby={error ? `${id}-metadata-error` : undefined} value={metadata} onChange={(event) => {
            setMetadata(event.target.value)
            try {
                const value: unknown = JSON.parse(event.target.value)
                if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('Expected an object')
                const next = value as Record<string, unknown>
                change({ metadata: next }); setMountText(Array.isArray(next['container.mounts']) ? next['container.mounts'].join('\n') : ''); setError(''); onValidity(false)
            } catch { setError('Enter a valid JSON object.'); onValidity(true) }
        }} /></Field>
        {error && <p id={`${id}-metadata-error`} role="alert">{error}</p>}
        </details>
        <Button variant="outline" disabled={deletionBlocked} aria-describedby={deletionBlocked ? "execution-delete-help" : undefined} onClick={remove}>Delete execution profile {profile.id}</Button>
    </details>
}

export function ExecutionProfilesEditor() {
    const id = useId()
    const [invalidMetadata, setInvalidMetadata] = useState<Record<number, boolean>>({})
    const editor = useProfileSettingsEditor('execution_profiles', parseExecutionProfiles, Object.values(invalidMetadata).some(Boolean))
    const [generation, setGeneration] = useState(0)
    const profiles = editor.draft?.profiles ?? []
    const invalid = duplicateIds(profiles) || profiles.some((profile) => !profile.label.trim() || (profile.mode === 'local_container' && !profile.image?.trim())) || Object.values(invalidMetadata).some(Boolean)
    const change = (index: number, patch: Partial<ExecutionProfileSettings>) => editor.setDraft((draft) => draft && ({ ...draft, profiles: draft.profiles.map((profile, at) => at === index ? { ...profile, ...patch } : profile) }))
    return <Card><CardHeader><h2 className="text-base font-semibold">Execution profiles</h2></CardHeader><CardContent className="space-y-3">
        {editor.pending ? <p role="status">Updating…</p> : !editor.saved && !editor.error ? <p role="status">Loading settings…</p> : null}
        <p className="text-sm text-muted-foreground">Where runs execute: directly on the Spark machine or in a local container. Running work keeps the profile it started with.</p>
        <fieldset disabled={editor.pending || !editor.saved} className="space-y-3">
            <Field><FieldLabel htmlFor={`${id}-default`}>Default execution profile</FieldLabel><NativeSelect id={`${id}-default`} aria-label="Default execution profile" value={editor.draft?.default_execution_profile_id ?? ''} onChange={(event) => editor.setDraft((draft) => draft && ({ ...draft, default_execution_profile_id: event.target.value || null }))}>
                <option value="">Spark default</option>{profiles.filter((profile) => profile.enabled).map((profile, index) => <option key={index} value={profile.id}>{profile.label || profile.id}</option>)}
            </NativeSelect></Field>
            {profiles.map((profile, index) => <ExecutionProfileFields key={`${editor.saved?.revision}-${generation}-${index}`} profile={profile} index={index} saved={!!editor.saved?.stored?.profiles.some((saved) => saved.id === profile.id)} invalidId={!profile.id.trim() || profile.id !== profile.id.trim() || profiles.filter((p) => p.id === profile.id).length > 1} deletionBlocked={Object.values(invalidMetadata).some(Boolean)} change={(patch) => change(index, patch)}
                onValidity={(invalid) => setInvalidMetadata((value) => ({ ...value, [index]: invalid }))}
                remove={() => { if (Object.values(invalidMetadata).some(Boolean)) return; editor.setDraft((draft) => draft && ({ ...draft, profiles: profiles.filter((_, at) => at !== index) })); setGeneration((value) => value + 1); setInvalidMetadata({}) }} />)}
            <Button variant="outline" onClick={() => editor.setDraft((draft) => draft && ({ ...draft, profiles: [...profiles, { id: '', label: '', mode: 'native', enabled: true, capabilities: [], metadata: {} }] }))}>Add execution profile</Button>
        </fieldset>
        {Object.values(invalidMetadata).some(Boolean) && <p id="execution-delete-help" role="alert">Fix invalid metadata JSON before deleting any execution profile.</p>}
        {duplicateIds(profiles) && <p role="alert">Enter unique, nonempty profile IDs without surrounding whitespace.</p>}
        <div className="flex flex-wrap gap-2"><Button size="sm" aria-label="Save execution profiles" disabled={!editor.dirty || editor.pending || invalid} onClick={() => void editor.save()}>Save</Button>
            <Button size="sm" aria-label="Discard execution profiles changes" variant="ghost" disabled={editor.pending || (!editor.dirty && !editor.error)} onClick={() => { void editor.discard().then((discarded) => { if (discarded) { setGeneration((value) => value + 1); setInvalidMetadata({}) } }) }}>Discard</Button></div>
        {!editor.draft && editor.saved?.repair_defaults && <Button variant="outline" disabled={editor.pending} onClick={() => editor.setDraft(editor.saved!.repair_defaults!)}>Reset to defaults</Button>}
            {editor.saved?.validation_errors?.map((error) => <p role="alert" key={error}>{error}</p>)}
            <SaveStatus message={editor.message} error={editor.error} dirty={editor.dirty} />
    </CardContent></Card>
}
