import { DisclosureSummary } from '@/components/app/disclosure-summary'
import { ModelChooser } from '@/components/model-chooser/ModelChooser'
import { EMPTY_MODEL_SETTINGS, modelRequirement } from '@/components/model-chooser/modelSelection'
import { useModelOptions } from '@/components/model-chooser/useModelOptions'
import { Tabs, TabsList, TabsTrigger, TabsContent } from '@/components/ui/tabs'
import { HarnessSettings } from "./HarnessSettings"
import { AgentSettingsEditor } from "./AgentSettingsEditor"
import { ClientPreferencesEditor } from "./ClientPreferencesEditor"
import { UtilityModelSettingsEditor } from "./UtilityModelSettingsEditor"
import { useEffect, useLayoutEffect, useRef, useState } from "react"
import { useStore } from "@/store"
import { Card, CardContent, CardHeader } from "@/components/ui/card"
import { Switch } from "@/components/ui/switch"
import { useDialogController } from "@/components/app/dialog-controller"
import { Button } from "@/components/ui/button"
import { ConnectionSettingsEditor } from "./ConnectionSettingsEditor"
import { DelegationsCard } from "./DelegationsCard"
import { EnvironmentLinksCard } from "./EnvironmentLinksCard"
import { RuntimeSettingsEditor } from "./RuntimeSettingsEditor"
import { useSettingsNavigationProtection } from "./hooks/useSettingsNavigationProtection"
import { useModelSettingsEditor } from "./hooks/useModelSettingsEditor"
import { SaveStatus } from './SaveStatus'
import { ViewLayout } from '@/components/app/view-layout'
import { Well } from '@/components/app/well'
import { useNarrowViewport } from '@/lib/useNarrowViewport'
import { useActiveEnvironment } from '@/lib/activeEnvironment'

type TauriInvoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>

type DesktopServerSettings = {
    remote_access_enabled: boolean
    bind_host: string
    server_url: string
    requires_restart: boolean
    revision: string
    remote_access_warning: string
}

declare global {
    interface Window {
        __TAURI__?: {
            core?: {
                invoke?: TauriInvoke
            }
        }
    }
}

function getTauriInvoke(): TauriInvoke | null {
    return window.__TAURI__?.core?.invoke ?? null
}

// Each category's heading and intro open the main pane.
const categories = {
    models: { title: 'Models & accounts', intro: 'The agents that run chats and flows, provider sign-ins, and the models new work uses by default.' },
    preferences: { title: 'Preferences', intro: 'Appearance and editor defaults for this browser or desktop app.' },
    execution: { title: 'Execution', intro: 'Environment inheritance and diagnostic logging for agent sessions.' },
    system: { title: 'System', intro: 'Manage your machines, server connections and storage.' },
}

// Category rows look like the other side panels' rows.
const categoryRow = 'h-auto flex-none justify-start rounded-lg px-2.5 py-2 text-sm font-medium text-foreground after:hidden hover:bg-background/60 hover:text-foreground data-[state=active]:border-border data-[state=active]:bg-background'

export function SettingsPanel() {
    const models = useModelSettingsEditor()
    const { confirm } = useDialogController()
    const discovery = useModelOptions(null)
    const { activeEnvironmentId } = useActiveEnvironment()
    const isRemoteEnvironment = activeEnvironmentId !== null
    const [desktopSettings, setDesktopSettings] = useState<DesktopServerSettings | null>(null)
    const [desktopSettingsError, setDesktopSettingsError] = useState<string | null>(null)
    const [isSavingDesktopSettings, setIsSavingDesktopSettings] = useState(false)

    const [desktopMessage, setDesktopMessage] = useState('')
    const [remoteDraft, setRemoteDraft] = useState<boolean | null>(null)
    const desktopDirty = remoteDraft !== null && remoteDraft !== desktopSettings?.remote_access_enabled
    useSettingsNavigationProtection(desktopDirty, isSavingDesktopSettings)

    const invalidModel = !!models.draft && modelRequirement(models.draft, discovery?.payload?.providers) === 'missing'
    // The category is route state, so it survives leaving Settings and reloads.
    const storedCategory = useStore(state => state.settingsCategory)
    const category = Object.hasOwn(categories, storedCategory) ? storedCategory as keyof typeof categories : 'models'
    const setCategory = useStore(state => state.setSettingsCategory)
    // Each category opens at its top, not at the last one's scroll position.
    const paneRef = useRef<HTMLDivElement | null>(null)
    useLayoutEffect(() => {
        if (paneRef.current) paneRef.current.scrollTop = 0
    }, [category])
    // On a phone the categories sit above the settings, so they take two short rows, not four.
    const narrow = useNarrowViewport()
    const [desktopRetry, setDesktopRetry] = useState(0)

    useEffect(() => {
        const invoke = getTauriInvoke()
        if (!invoke || isRemoteEnvironment) return
        let cancelled = false
        const refresh = () => {
            if (isSavingDesktopSettings) return
            void invoke<DesktopServerSettings>('desktop_server_settings').then((payload) => {
                if (cancelled || payload.revision === desktopSettings?.revision) return
                if (desktopDirty) {
                    setDesktopMessage('Desktop settings changed elsewhere. Your draft is retained; Discard reloads the latest values.')
                } else {
                    setDesktopSettings(payload)
                    setRemoteDraft(null)
                    setDesktopSettingsError(null)
                    setDesktopMessage('')
                }
            }).catch((error: unknown) => {
                if (!cancelled) setDesktopSettingsError(error instanceof Error ? error.message : 'Unable to load desktop settings.')
            })
        }
        refresh()
        window.addEventListener('spark:settings-live-event', refresh)
        window.addEventListener('focus', refresh)
        return () => {
            cancelled = true
            window.removeEventListener('spark:settings-live-event', refresh)
            window.removeEventListener('focus', refresh)
        }
    }, [desktopSettings?.revision, desktopDirty, isSavingDesktopSettings, desktopRetry, isRemoteEnvironment])

    const updateRemoteAccess = async (enabled: boolean) => {
        const invoke = getTauriInvoke()
        if (!invoke || !desktopSettings || isSavingDesktopSettings) {
            return
        }
        setIsSavingDesktopSettings(true)
        try {
            const confirmedWarning = enabled
                ? await confirm({
                    title: 'Enable remote access?',
                    description: desktopSettings.remote_access_warning,
                    confirmLabel: 'Enable',
                    cancelLabel: 'Cancel',
                })
                : false
            if (enabled && !confirmedWarning) return
            const payload = await invoke<DesktopServerSettings>('set_desktop_remote_access_enabled', {
                enabled,
                confirmedWarning,
                expectedRevision: desktopSettings.revision,
            })
            setDesktopSettings(payload)
            setRemoteDraft(null)
            setDesktopMessage('Saved.')
            setDesktopSettingsError(null)
        } catch (error) {
            setDesktopSettingsError(error instanceof Error ? error.message : 'Unable to save desktop settings.')
        } finally {
            setIsSavingDesktopSettings(false)
        }
    }

    // The categories are the side panel; the chosen category fills the main area.
    return (
        <Tabs className="absolute inset-0 flex-col gap-0" orientation={narrow ? 'horizontal' : 'vertical'} value={category} onValueChange={setCategory}>
        <ViewLayout
            view="settings"
            title="Settings"
            panel={(
                <TabsList className={narrow ? 'grid w-full grid-cols-2 gap-0.5 p-0 group-data-[orientation=horizontal]/tabs:h-auto' : 'w-full items-stretch gap-0.5 p-0'} aria-label="Settings categories">
                    {Object.entries(categories).map(([value, { title }]) => <TabsTrigger key={value} className={categoryRow} value={value}>{title}</TabsTrigger>)}
                </TabsList>
            )}
        >
        <div ref={paneRef} data-testid="settings-panel" className="absolute inset-0 overflow-auto p-3 sm:p-6 [overflow-wrap:anywhere] [&_fieldset]:min-w-0 [&_summary]:cursor-pointer [&_summary]:rounded [&_summary]:py-2 [&_summary]:focus-visible:outline-2 [&_details>div]:min-w-0 [&_[data-slot=button]]:max-w-full [&_[data-slot=button]]:whitespace-normal [&_[data-slot=button]]:h-auto [&_[data-slot=button]]:min-h-8 [&_[data-slot=card]]:border-0 [&_[data-slot=card]]:gap-2 [&_[data-slot=card]]:py-4 [&_[data-slot=card-header]]:grid-rows-none">
            <div className="w-full max-w-3xl space-y-6">
                <header className={category === 'system' ? 'space-y-1 max-sm:sr-only' : 'space-y-1'}>
                    <h1 className="text-xl font-semibold tracking-tight">{categories[category].title}</h1>
                    <p className="text-sm text-muted-foreground">
                        {categories[category].intro}
                        {/* Preferences are this client's own; the rest are server settings that overrides can shadow. */}
                        {category !== 'preferences' && category !== 'system' && ' Saved changes apply to new work; environment and command-line overrides take precedence.'}
                    </p>
                </header>

                <TabsContent value="models" forceMount hidden={category !== 'models'} className="space-y-6">
                <HarnessSettings />

                <Card className="gap-4 py-4">
                    <CardHeader className="gap-1 px-4">
                        <h2 className="text-base font-semibold">Model defaults</h2>
                    </CardHeader>
                    <CardContent className="space-y-3 px-4 pt-0">
                        <p className="text-sm text-muted-foreground">Used by chats, missions, and flows that don’t choose their own model. Changes apply from their next message.</p>
                        <fieldset disabled={!models.saved || models.pending} className="space-y-3">
                        {models.pending ? <p role="status">Updating…</p> : !models.saved && !models.error ? <p role="status">Loading settings…</p> : null}
                        {/* The workspace has no parent and no built-in default model until the user chooses one. */}
                        <ModelChooser disabled={!models.saved || models.pending} value={models.draft ?? EMPTY_MODEL_SETTINGS} onChange={next => models.setDraft(next.provider ? next : null)} projectPath={null} inheritLabel="No default model" invalidModel={!!invalidModel} />
                        </fieldset>
                        <div className="flex flex-wrap gap-2">
                            <Button aria-label="Save model defaults" size="sm" disabled={!models.dirty || models.pending || !!invalidModel} onClick={() => void models.save()}>Save</Button>
                            <Button aria-label="Discard model defaults changes" size="sm" variant="ghost" disabled={models.pending || (!models.dirty && !models.error)} onClick={() => void models.discard()}>Discard</Button>
                        </div>
                        {!models.draft && models.saved?.repair_defaults !== undefined && !models.repairing && <Button variant="outline" disabled={models.pending} onClick={models.reset}>Reset to defaults</Button>}
            {models.saved?.validation_errors?.map((error) => <p role="alert" key={error}>{error}</p>)}
                        <SaveStatus message={models.message} error={models.error} dirty={models.dirty} />
                    </CardContent>
                </Card>

                <UtilityModelSettingsEditor projectPath={null} />
                </TabsContent>
                <TabsContent value="preferences" forceMount hidden={category !== 'preferences'} className="space-y-6"><ClientPreferencesEditor /></TabsContent>
                <TabsContent value="execution" forceMount hidden={category !== 'execution'} className="space-y-6">
                <AgentSettingsEditor />
                </TabsContent>
                <TabsContent value="system" forceMount hidden={category !== 'system'} className="space-y-6">
                <EnvironmentLinksCard active={category === 'system'} />
                {getTauriInvoke() && !isRemoteEnvironment ? (
                    <details className="rounded-xl bg-muted/60 px-3 py-1">
                        <DisclosureSummary>Advanced desktop access</DisclosureSummary>
                        <div className="mb-2 mt-1">
                            <Card className="gap-4 rounded-lg py-4">
                                <CardHeader className="gap-1 px-4">
                                    <h2 className="text-base font-semibold">Desktop server</h2>
                                    <p className="text-sm text-muted-foreground">Legacy remote access uses unencrypted HTTP. To connect your own machines, use an invite instead.</p>
                                </CardHeader>
                                <CardContent className="space-y-4 px-4 pt-0">
                                    {desktopSettings ? <>
                                    <Well className="flex items-center justify-between gap-4 px-3 py-2">
                                        <div className="min-w-0 space-y-1">
                                            <div className="text-sm font-medium text-foreground">Remote access</div>
                                            <div className="break-all text-xs text-muted-foreground">{desktopSettings.bind_host} - {desktopSettings.server_url}</div>
                                        </div>
                                        <Switch data-testid="desktop-remote-access-toggle" checked={remoteDraft ?? desktopSettings.remote_access_enabled}
                                            disabled={isSavingDesktopSettings} onCheckedChange={setRemoteDraft} aria-label="Remote desktop server access" />
                                    </Well>
                                    <div className="flex flex-wrap gap-2">
                                        <Button size="sm" aria-label="Save Desktop Server settings" disabled={!desktopDirty || isSavingDesktopSettings} onClick={() => void updateRemoteAccess(remoteDraft ?? false)}>Save</Button>
                                        <Button size="sm" aria-label="Discard Desktop Server changes" variant="ghost" disabled={isSavingDesktopSettings || (!desktopDirty && !desktopSettingsError)} onClick={() => {
                                            const invoke = getTauriInvoke()
                                            if (!invoke) return
                                            setIsSavingDesktopSettings(true)
                                            void invoke<DesktopServerSettings>('desktop_server_settings').then((value) => {
                                                setDesktopSettings(value); setRemoteDraft(null); setDesktopSettingsError(null); setDesktopMessage('')
                                            }).catch(() => setDesktopSettingsError('Unable to reload Desktop settings.'))
                                                .finally(() => setIsSavingDesktopSettings(false))
                                        }}>Discard</Button>
                                    </div>
                                    {isSavingDesktopSettings && <p role="status">Updating…</p>}
                                    {desktopSettings.requires_restart ? <div className="border-0 border-l border-warning px-3 py-2 text-xs text-warning">Restart Spark Desktop to apply the server binding change.</div> : null}
                                    </> : desktopSettingsError ? <Button variant="outline" onClick={() => { setDesktopSettingsError(null); setDesktopRetry((value) => value + 1) }}>Retry Desktop settings</Button> : <p role="status">Loading Desktop settings…</p>}
                                    <SaveStatus message={desktopMessage} error={desktopSettingsError} dirty={desktopDirty} />
                                </CardContent>
                            </Card>
                        </div>
                    </details>
                ) : null}
                <details className="rounded-xl bg-muted/60 px-3 py-1">
                    <DisclosureSummary>Advanced connections and delegated work</DisclosureSummary>
                    <div className="mb-2 mt-1 space-y-3">
                        <ConnectionSettingsEditor />
                        <DelegationsCard active={category === 'system'} />
                    </div>
                </details>
                <RuntimeSettingsEditor />
                </TabsContent>
            </div>
        </div>
        </ViewLayout>
        </Tabs>
    )
}
