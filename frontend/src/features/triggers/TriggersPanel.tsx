import { ArrowLeft, Plus, RefreshCw, Zap } from "lucide-react"
import { useEffect, useMemo, useRef, useState } from "react"

import { TriggerEditor, WebhookDestination } from "./components/TriggerEditor"
import {
  createEmptyTriggerForm,
  formatTriggerResult,
  formatTriggerTimestamp,
  triggerProblem,
  triggerProjectSummary,
  triggerSourceSummary,
} from "./model/triggerForm"
import { useTriggersList } from "./hooks/useTriggersList"
import { useTriggerEditor } from "./hooks/useTriggerEditor"
import { useWebhookSecretRegeneration } from "./hooks/useWebhookSecretRegeneration"
import { useStore } from "@/store"
import { useNarrowViewport } from "@/lib/useNarrowViewport"
import { triggerKey } from "@/lib/api/workspaceApi"
import { fetchTriggerIssuesValidated, type TriggerIssueResponse } from "@/lib/api/triggersApi"
import { defaultProjectChoice, isUnregisteredTarget } from "@/features/projects/model/projectChoices"
import { SheetEmpty, ViewLayout } from "@/components/app/view-layout"
import { InlineError } from "@/components/app/inline-error"
import { SaveStatus } from "@/features/settings/SaveStatus"
import { SectionHeading } from "@/components/app/section-heading"
import { ListGroupLabel, SidePanelRow } from "@/components/app/side-panel-row"
import { Well } from "@/components/app/well"
import { Button } from "@/components/ui/button"
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card"

export function TriggersPanel() {
  const projectRegistry = useStore((state) => state.projectRegistry)
  const activeProjectPath = useStore((state) => state.activeProjectPath)
  const triggersSession = useStore((state) => state.triggersSession)
  const updateTriggersSession = useStore((state) => state.updateTriggersSession)
  const setTriggersSessionNewDraft = useStore((state) => state.setTriggersSessionNewDraft)
  const revealedWebhookSecrets = triggersSession.revealedWebhookSecrets
  const isNarrowViewport = useNarrowViewport()
  const {
    customTriggers,
    error,
    loading,
    refreshTriggers,
    selectedTrigger,
    selectedTriggerId,
    status,
    setError,
    setSelectedTriggerId,
    systemTriggers,
  } = useTriggersList({ manageSync: false })
  const revealWebhookSecret = (key: string, secret: string) => {
    updateTriggersSession({
      revealedWebhookSecrets: {
        ...revealedWebhookSecrets,
        [key]: secret,
      },
    })
  }
  const {
    pending,
    dirty,
    saved,
    externalChange,
    discard,
    editTriggerForm,
    editTriggerErrors,
    newTriggerForm,
    newTriggerErrors,
    onCreateTrigger,
    onDeleteSelectedTrigger,
    onSaveSelectedTrigger,
    setEditTriggerForm,
    setNewTriggerForm,
  } = useTriggerEditor({
    refreshTriggers,
    selectedTrigger,
    setError,
    revealWebhookSecret,
    setSelectedTriggerId,
  })
  const { isRegenerating, onRegenerateWebhookSecret } = useWebhookSecretRegeneration({
    refreshTriggers,
    selectedTrigger,
    setError,
    revealWebhookSecret,
  })
  const visibleTriggers = useMemo(
    () => [...customTriggers, ...systemTriggers],
    [customTriggers, systemTriggers],
  )
  // Definitions that cannot run are missing from the list; show why.
  const [issues, setIssues] = useState<TriggerIssueResponse[]>([])
  useEffect(() => {
    if (status !== 'ready') {
      return
    }
    let disposed = false
    void fetchTriggerIssuesValidated()
      .then((next) => { if (!disposed) setIssues(next) })
      .catch(() => { if (!disposed) setIssues([]) })
    return () => { disposed = true }
  }, [status, triggersSession.triggers])

  useEffect(() => {
    // Keep a restored selection until the list has loaded.
    if (status !== 'ready') {
      return
    }
    if (selectedTriggerId && visibleTriggers.some((trigger) => triggerKey(trigger) === selectedTriggerId)) {
      return
    }
    // A desktop shows the first trigger beside the list; a phone opens on the list.
    const fallbackTriggerId = !isNarrowViewport && visibleTriggers[0] ? triggerKey(visibleTriggers[0]) : null
    if (fallbackTriggerId !== selectedTriggerId) {
      setSelectedTriggerId(fallbackTriggerId)
    }
  }, [isNarrowViewport, selectedTriggerId, setSelectedTriggerId, status, visibleTriggers])

  const createFormOpen = triggersSession.createFormOpen
  const nothingPicked = !createFormOpen && !(selectedTrigger && editTriggerForm)
  const listFailed = status === 'error' && visibleTriggers.length === 0
  const openCreateForm = () => {
    if (!newTriggerForm.name.trim() && !newTriggerForm.projectPath) {
      setTriggersSessionNewDraft({ form: createEmptyTriggerForm(defaultProjectChoice(projectRegistry, activeProjectPath)) })
    }
    updateTriggersSession({ createFormOpen: true })
  }
  // On a phone the form sits below the whole list: going back clears the pick and
  // focuses where it was opened from, which scrolls the list back into view.
  const listRef = useRef<HTMLDivElement>(null)
  const newButtonRef = useRef<HTMLButtonElement>(null)
  const backToList = () => {
    const openedFrom = createFormOpen ? null : selectedTriggerId
    updateTriggersSession({ createFormOpen: false, selectedTriggerId: null })
    const row = Array.from(listRef.current?.querySelectorAll<HTMLElement>('[data-trigger-key]') ?? [])
      .find((entry) => entry.dataset.triggerKey === openedFrom)
    ;(row ?? newButtonRef.current)?.focus()
  }
  const triggerGroups = [
    // System triggers show only when there are any, so loading and an empty list are said once, here.
    { title: 'Custom', note: null, triggers: customTriggers },
    ...(systemTriggers.length ? [{ title: 'System', note: 'Built in: system triggers cannot be deleted.', triggers: systemTriggers }] : []),
  ]

  const panel = (
    <div ref={listRef} className="space-y-4">
      {triggerGroups.map((group) => (
        <div key={group.title} className="space-y-0.5">
          {/* A lone Custom group needs no heading: there is nothing to tell it from. */}
          {triggerGroups.length > 1 ? (
            <ListGroupLabel>
              <h3>{group.title}</h3>
              {group.note ? <p className="font-normal">{group.note}</p> : null}
            </ListGroupLabel>
          ) : null}
          {status !== 'ready' && status !== 'error' && group.title === 'Custom' ? (
            <p data-testid="triggers-custom-list-loading" className="px-3 py-1 text-sm text-muted-foreground" aria-live="polite">Restoring triggers…</p>
          ) : null}
          {group.triggers.map((trigger) => {
            const unregistered = isUnregisteredTarget(projectRegistry, trigger.project_path)
            const problem = triggerProblem(trigger)
            return (
              <SidePanelRow
                key={triggerKey(trigger)}
                data-testid={`trigger-row-${trigger.id}`}
                data-trigger-key={triggerKey(trigger)}
                data-unregistered-target={unregistered ? 'true' : undefined}
                selected={selectedTriggerId === triggerKey(trigger) && !createFormOpen}
                // A disabled trigger is the exception: hollow dot plus the word.
                // One the server could not turn on, or whose last firing failed, is a problem: red dot plus why.
                tone={problem ? 'danger' : 'neutral'}
                hollow={!trigger.enabled && !problem}
                title={trigger.name}
                meta={(
                  <>
                    {/* First, so a narrow row never truncates it away. */}
                    {problem ? <span data-testid="trigger-row-problem" className="text-destructive" title={problem.detail}>{problem.label} · </span> : null}
                    {trigger.enabled || problem ? null : 'Disabled · '}
                    <span
                      data-testid="trigger-row-project"
                      title={trigger.project_path}
                      className={unregistered ? 'text-warning' : undefined}
                    >
                      {triggerProjectSummary(trigger, projectRegistry)}
                    </span>
                    {' · '}{triggerSourceSummary(trigger)}
                  </>
                )}
                onClick={() => {
                  setSelectedTriggerId(triggerKey(trigger))
                  updateTriggersSession({ createFormOpen: false })
                }}
              />
            )
          })}
          {/* With no triggers at all, a desktop says so once, beside the list; a phone shows only the list. */}
          {status === 'ready' && group.triggers.length === 0 && (triggerGroups.length > 1 || isNarrowViewport) ? (
            <p className="px-3 py-1 text-sm text-muted-foreground">{triggerGroups.length > 1 ? 'No custom triggers yet.' : 'No triggers yet.'}</p>
          ) : null}
        </div>
      ))}
    </div>
  )

  return (
    <ViewLayout
      view="triggers"
      title="Triggers"
      actions={(
        <>
          <Button type="button" variant="ghost" size="icon-sm" aria-label="Refresh triggers" title="Refresh triggers" onClick={() => void refreshTriggers()}>
            <RefreshCw aria-hidden="true" className={loading ? "animate-spin" : undefined} />
          </Button>
          <Button ref={newButtonRef} type="button" data-testid="trigger-new-button" variant="outline" size="sm" aria-label="New trigger" onClick={openCreateForm}>
            <Plus aria-hidden="true" />
            New
          </Button>
        </>
      )}
      panel={panel}
      selected={createFormOpen ? 'new' : selectedTriggerId}
    >
    {/* On a phone the list alone shows until a trigger is picked, unless there's a problem to say. */}
    {isNarrowViewport && nothingPicked && !error && issues.length === 0 ? null : (
    <section data-testid="triggers-panel" className="flex h-full flex-col overflow-auto p-6">
      <div className="flex w-full max-w-3xl flex-col gap-6">
        {error && !(nothingPicked && listFailed) ? (
          <InlineError>{error}</InlineError>
        ) : null}

        {issues.length > 0 ? (
          <InlineError title="Some triggers can't be loaded" data-testid="trigger-issues">
            <ul className="space-y-1">
              {issues.map((issue) => (
                <li key={`${issue.project_path}\u0000${issue.trigger_id ?? ''}`}>
                  {issue.trigger_id ?? 'Trigger files'} in {issue.project_path}: {issue.error}
                </li>
              ))}
            </ul>
          </InlineError>
        ) : null}

        {createFormOpen ? (
            <Card className="gap-6 border-t-0 py-0">
              <CardHeader className="px-0">
                <CardTitle role="heading" aria-level={1} className="text-xl font-semibold tracking-tight">New trigger</CardTitle>
              </CardHeader>
              <CardContent className="px-0 pt-0">
                <TriggerEditor
                  form={newTriggerForm}
                  onChange={setNewTriggerForm}
                  mode="create"
                  protectedTrigger={false}
                  errors={newTriggerErrors}
                />
                <div className="mt-6 flex flex-wrap gap-2">
                  <Button
                    type="button"
                    data-testid="trigger-create-button"
                    size="sm"
                    disabled={pending || isRegenerating || !newTriggerForm.projectPath}
                    onClick={() => {
                      // The new trigger opens; its heading takes focus, so focus isn't lost with the form.
                      void onCreateTrigger().then((created) => {
                        if (created) requestAnimationFrame(() => document.querySelector<HTMLElement>('[data-testid="trigger-detail-heading"]')?.focus())
                      })
                    }}
                  >
                    Create trigger
                  </Button>
                  {/* Close keeps the draft for the next New. */}
                  <Button
                    type="button"
                    aria-label="Close new trigger"
                    data-testid="trigger-create-cancel-button"
                    variant="ghost"
                    size="sm"
                    disabled={pending}
                    onClick={() => isNarrowViewport ? backToList() : updateTriggersSession({ createFormOpen: false })}
                  >
                    Close
                  </Button>
                </div>
              </CardContent>
            </Card>
          ) : selectedTrigger && editTriggerForm ? (
            <Card className="gap-6 border-t-0 py-0">
              {isNarrowViewport ? (
                <Button type="button" variant="link" size="sm" className="h-auto self-start p-0 text-muted-foreground" onClick={backToList}>
                  <ArrowLeft aria-hidden="true" />
                  All triggers
                </Button>
              ) : null}
              <CardHeader className="flex flex-row items-start justify-between gap-2 px-0">
                <div className="min-w-0">
                  <CardTitle role="heading" aria-level={1} tabIndex={-1} data-testid="trigger-detail-heading" className="truncate rounded-sm text-xl leading-snug font-semibold tracking-tight focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">{selectedTrigger.name}</CardTitle>
                  <div className="mt-1 text-sm text-muted-foreground">
                    {selectedTrigger.protected ? 'System trigger' : 'Custom trigger'}
                  </div>
                </div>
                {!selectedTrigger.protected ? (
                  <Button
                    type="button"
                    data-testid="trigger-delete-button"
                    disabled={pending || isRegenerating}
                    onClick={() => void onDeleteSelectedTrigger()}
                    variant="destructive"
                    size="sm"
                  >
                    Delete
                  </Button>
                ) : null}
              </CardHeader>

              <CardContent className="px-0 pt-0">
                {selectedTrigger.state.activation_error ? (
                  <InlineError title="Not running: Spark couldn't turn this trigger on" data-testid="trigger-activation-error" className="mb-6">
                    <p>{selectedTrigger.state.activation_error}</p>
                    <p>To try again, fix the problem, turn on Enabled and save.</p>
                  </InlineError>
                ) : null}
                <TriggerEditor
                  form={editTriggerForm}
                  onChange={setEditTriggerForm}
                  mode="edit"
                  protectedTrigger={selectedTrigger.protected}
                  errors={editTriggerErrors}
                />

                {selectedTrigger.source_type === 'webhook' ? (
                  <Well className="mt-6 space-y-2 text-sm">
                    <SectionHeading>Calling this webhook</SectionHeading>
                    <div className="text-muted-foreground"><WebhookDestination then=", with these headers:" /></div>
                    <div className="font-mono text-xs text-foreground">Content-Type: application/json</div>
                    <div className="font-mono text-xs text-foreground">
                      X-Spark-Webhook-Key: {String(selectedTrigger.source.webhook_key ?? '')}
                    </div>
                    <div className="font-mono text-xs text-foreground">
                      X-Spark-Webhook-Secret: {revealedWebhookSecrets[triggerKey(selectedTrigger)] ?? <span className="font-sans text-muted-foreground">shown only once, when created. Regenerate it to get a new one.</span>}
                    </div>
                    <Button
                      type="button"
                      data-testid="trigger-regenerate-secret-button"
                      onClick={() => void onRegenerateWebhookSecret()}
                      variant="outline"
                      size="sm"
                    >
                      {isRegenerating ? 'Regenerating…' : 'Regenerate secret'}
                    </Button>
                  </Well>
                ) : null}

                <div className="mt-6 grid gap-4 sm:grid-cols-2">
                  <Well className="text-sm">
                    <SectionHeading>Status</SectionHeading>
                    {/* The Project field names a registered project; only a lost one needs saying here. */}
                    {isUnregisteredTarget(projectRegistry, selectedTrigger.project_path) ? (
                      <div className="mt-2 text-warning">{triggerProjectSummary(selectedTrigger, projectRegistry)}</div>
                    ) : null}
                    <div className="mt-2 text-muted-foreground">Last triggered: {formatTriggerTimestamp(selectedTrigger.state.last_fired_at)}</div>
                    <div className="text-muted-foreground">Next run: {formatTriggerTimestamp(selectedTrigger.state.next_run_at)}</div>
                    <div data-testid="trigger-last-result" className="text-muted-foreground">
                      Last result: {formatTriggerResult(selectedTrigger.state.last_result)}
                    </div>
                    {selectedTrigger.state.last_error ? (
                      <div className="mt-2 text-destructive">{selectedTrigger.state.last_error}</div>
                    ) : null}
                  </Well>
                  <Well className="text-sm">
                    <SectionHeading>Recent history</SectionHeading>
                    <div className="mt-2 space-y-2">
                      {selectedTrigger.state.recent_history.slice(0, 5).map((entry) => (
                        <div key={`${entry.timestamp}-${entry.status}-${entry.run_id ?? ''}`} data-testid="trigger-history-entry">
                          <div className="text-xs text-foreground">{formatTriggerResult(entry.status)}</div>
                          <div className="text-xs text-muted-foreground">{formatTriggerTimestamp(entry.timestamp)}</div>
                          {entry.message ? <div className="text-xs text-muted-foreground">{entry.message}</div> : null}
                        </div>
                      ))}
                      {selectedTrigger.state.recent_history.length === 0 ? (
                        <p className="text-xs text-muted-foreground">No trigger history yet.</p>
                      ) : null}
                    </div>
                  </Well>
                </div>

                {externalChange ? <p role="status" className="mt-4 text-sm">This trigger changed elsewhere. Your draft is retained; discard to reload.</p> : null}
                <div className="mt-6 flex flex-wrap gap-2">
                  <Button aria-label="Save selected trigger"
                    type="button"
                    data-testid="trigger-save-button"
                    size="sm"
                    disabled={!dirty || pending || isRegenerating}
                    onClick={() => void onSaveSelectedTrigger()}
                  >
                    {pending && dirty ? 'Saving…' : 'Save'}
                  </Button>
                  <Button aria-label="Discard selected trigger changes" type="button" variant="ghost" size="sm" disabled={!dirty || pending || isRegenerating} onClick={discard}>Discard</Button>
                  <div className="self-center"><SaveStatus message={saved ? 'Saved.' : undefined} dirty={dirty} /></div>
                </div>
              </CardContent>
            </Card>
          ) : null}
      </div>
      {/* A list that never loaded can't say there are no triggers. */}
      {nothingPicked && listFailed ? (
        <SheetEmpty
          data-testid="triggers-load-failed"
          icon={Zap}
          title="Triggers couldn’t load"
          className="h-auto flex-1"
          action={<Button type="button" variant="outline" size="sm" onClick={() => void refreshTriggers()}>Try again</Button>}
        >
          {error}
        </SheetEmpty>
      ) : nothingPicked && !isNarrowViewport ? (
        <SheetEmpty
          icon={Zap}
          title={visibleTriggers.length ? 'No trigger selected' : 'No triggers yet'}
          className="h-auto flex-1"
          action={<Button type="button" variant="outline" size="sm" onClick={openCreateForm}><Plus aria-hidden="true" />Create a trigger</Button>}
        >
          Triggers deliver to chats on a schedule, when a web address changes, from webhooks, or on board replies.{visibleTriggers.length ? ' Select one or create a new one.' : ''}
        </SheetEmpty>
      ) : null}
    </section>
    )}
    </ViewLayout>
  )
}
