//! Composer dispatch. Chat settings and turns share one identity and revision check.
use super::*;
use slash::{Intent, parse, space};

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Chat,
    Plan,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Plan => "Plan",
        }
    }
}

pub(super) struct Controls {
    pub id: String,
    pub revision: i64,
    pub current: Mode,
    pub can_chat: bool,
    pub can_plan: bool,
    pub hint: Option<String>,
    pub quiet: bool,
}

impl Draft {
    // A reload may temporarily clear the summary, even after the server
    // accepted a turn. Keep its ID and files until delivery is confirmed.
    fn finish_turn(&mut self, turn: (Value, String, Option<Mode>), confirmed: bool) {
        if confirmed {
            self.retry = None;
            self.attachments = Default::default();
        } else {
            self.retry = Some(turn);
        }
    }
}

impl Chat {
    fn mode(&self) -> Option<(Mode, i64)> {
        let rev = self.metadata.settings_revision?;
        ((self.local() || self.registration.is_some()) && rev >= 0)
            .then_some((self.metadata.chat_mode?, rev))
    }

    fn same_chat(&self, other: &Chat) -> bool {
        self.project_path == other.project_path
            && self.handle == other.handle
            && self.created_at == other.created_at
    }

    // The acknowledgement and live stream can arrive in either order.
    pub(super) fn keep_newer_mode(&mut self, other: &Chat) {
        if self.same_chat(other)
            && let Some((mode, rev)) = other.mode()
            && self.metadata.settings_revision.is_some_and(|r| r < rev)
        {
            self.metadata.chat_mode = Some(mode);
            self.metadata.settings_revision = Some(rev);
        }
    }
}

fn supports_plan(provider: &str, status: &Value) -> bool {
    let state = status["capabilities"]["plan_mode"]["state"].as_str();
    state != Some("unsupported") && (!provider.starts_with("acp:") || state == Some("supported"))
}

fn scoped_chat(batch: Batch, id: &str, generation: &str) -> Option<(Chat, ModelSettingsView)> {
    if batch.generation != generation {
        return None;
    }
    let mut payload = batch.conversation(id)?;
    let settings = payload["settings"]["models"].take();
    if settings["scope"] != "conversation" {
        return None;
    }
    Some((
        serde_json::from_value(payload).ok()?,
        serde_json::from_value(settings).ok()?,
    ))
}

impl Spark {
    pub(super) fn track_draft_mode(&mut self, cx: &App) {
        let Some(id) = &self.active else { return };
        let current = self.selected().and_then(|(_, c)| c.metadata.chat_mode);
        let Some(d) = self.drafts.get_mut(id) else {
            return;
        };
        let empty = self
            .composer
            .read(cx)
            .value()
            .trim_matches(space)
            .is_empty();
        if empty {
            d.fork_notice = None;
        }
        if empty && !d.attachments.has_files() && !d.attachments.pending() {
            d.composed_in = None;
        } else if d.composed_in.is_none() {
            d.composed_in = current;
        }
    }

    fn plan_supported(&self) -> bool {
        let Some(choice) = self.chat_model.as_ref().and_then(|m| m.effective.as_ref()) else {
            return false;
        };
        let Some(discovery) = &self.discovery else {
            return false;
        };
        // Plan is a provider capability, including for unlisted native IDs.
        choice.provider.as_deref().is_some_and(|provider| {
            discovery
                .providers
                .get(provider)
                .is_some_and(|s| supports_plan(provider, s))
        })
    }

    fn mode_ready(&self, rev: i64) -> bool {
        self.chat_visible()
            && self
                .selected()
                .is_some_and(|(_, c)| self.draft_available(c))
            && !self.disconnected
            && self.history_ready()
            && self.overview.summaries
            && !self.awaiting_live_sync
            && self
                .chat_model
                .as_ref()
                .is_some_and(|m| m.revision == rev.to_string())
    }

    fn model_change(&self, name: &str, arg: &str) -> Result<ModelSettings, &'static str> {
        let current = self
            .chat_model
            .as_ref()
            .ok_or("Check model settings before saving.")?;
        self.discovery
            .as_ref()
            .ok_or("Model list unavailable. Refresh in /model.")?
            .command(current, name, arg)
    }

    fn intent<'a>(
        &self,
        text: &'a str,
        draft: &Draft,
        chat: &Chat,
    ) -> Result<Intent<'a>, &'static str> {
        let intent = parse(text)?;
        if !self.draft_available(chat) {
            if !self.disconnected && (!self.overview.summaries || self.projects_busy()) {
                return Err("Checking project…");
            }
            return Err("Check the project registration before saving this draft.");
        }
        match intent {
            Intent::New => {
                if draft.attachments.has_files() || draft.attachments.pending() {
                    return Err("Send or remove attached files before /new.");
                }
                if !self.can_create()
                    || !self
                        .projects
                        .iter()
                        .any(|p| p.matches(&chat.project_path, &p.created_at))
                {
                    return Err("Check the project before starting a new chat.");
                }
            }
            Intent::Fork | Intent::Rename(_) | Intent::Local("/instructions")
                if self.api.remote.is_some() =>
            {
                return Err("Open Spark on that machine to use this command.");
            }
            Intent::Fork | Intent::Rename(_) | Intent::Local("/agents" | "/instructions")
                if draft.blank.is_some() =>
            {
                return Err("Save this chat first with a message or settings change.");
            }
            Intent::Send(None, "/compact") => {
                if draft.attachments.has_files() || draft.attachments.pending() {
                    return Err("Send /compact without files.");
                }
                if chat.running {
                    return Err("Wait for the turn to finish before /compact.");
                }
                if self.history.before.is_none() && !self.history.has_reply() {
                    return Err("Wait for a completed reply before /compact.");
                }
            }
            Intent::Rename(_) | Intent::Fork => {
                if self.disconnected || !self.overview.summaries {
                    return Err("Reconnect to check this chat.");
                }
                if draft.attachments.pending() {
                    return Err("Wait for file operations to finish.");
                }
                if intent == Intent::Fork {
                    if let Some(notice) = draft.fork_notice {
                        return Err(notice);
                    }
                    if draft.attachments.has_files() {
                        return Err("Send or remove attached files before forking.");
                    }
                    if chat.running || chat.needs_attention {
                        return Err("Wait for an idle chat before forking.");
                    }
                    if draft.saving_model.is_some()
                        || draft.instructions.as_ref().is_some_and(|ed| ed.busy)
                    {
                        return Err("Wait for chat settings to finish saving.");
                    }
                }
            }
            Intent::Setting(..) => {
                if draft.attachments.pending() {
                    return Err("Wait for file operations to finish.");
                }
                if !chat.mode().is_some_and(|(_, rev)| self.mode_ready(rev)) {
                    return Err("Waiting for current chat settings.");
                }
            }
            Intent::Local("/model") if self.models_locked(PickerScope::Chat) => {
                return Err("Model picker unavailable. Check the chat settings.");
            }
            Intent::Local("/instructions") if self.disconnected || !self.overview.summaries => {
                return Err("Reconnect to edit instructions.");
            }
            _ => {}
        }
        Ok(intent)
    }

    pub(super) fn mode_controls(&self, cx: &App) -> Option<Controls> {
        let (id, c) = self.selected()?;
        let (current, revision) = c.mode()?;
        let d = self.drafts.get(id)?;
        let changed = d.composed_in.is_some_and(|m| m != current);
        let ready = self.mode_ready(revision);
        let allowed = ready
            && !self.dictating()
            && !self.chat_write_pending(id)
            && !self.chat_action_pending(id)
            && !c.running
            && !d.questions.is_pending()
            && !d.attachments.pending();
        let plan = self.model_ready() && self.plan_supported();
        let text = self.composer.read(cx).value();
        let intent = self.intent(&text, d, c);
        // Routine hints stay on the mode button.
        let quiet = matches!(intent, Ok(Intent::Send(None, _)))
            && !changed
            && (plan || current == Mode::Chat);
        let hint = match intent {
            Err(error) => Some(error.into()),
            Ok(Intent::Fork | Intent::Rename(_)) if self.chat_action_pending(id) => {
                Some("Waiting for a chat change…".into())
            }
            Ok(Intent::Fork) => Some("Open a separate chat without files.".into()),
            Ok(Intent::Rename(_)) => Some("Sets a manual title for this chat.".into()),
            Ok(Intent::New) => Some("Start a blank chat in this project.".into()),
            Ok(Intent::Local(_)) => None,
            Ok(Intent::Setting(name, arg)) => Some(match self.model_change(name, arg) {
                Ok(group) => format!(
                    "Save for this chat · {}",
                    model_settings::choice_label(&group)
                ),
                Err(error) => error.into(),
            }),
            _ if !ready => Some("Checking settings…".into()),
            _ if c.running => Some("Modes locked during a turn.".into()),
            Ok(Intent::Send(None, _)) if changed => {
                Some("Mode changed. Select a mode for this draft.".into())
            }
            _ if !plan && current == Mode::Plan => Some("Plan unavailable. Switch to Chat.".into()),
            _ if !plan => Some("Plan unavailable for this provider.".into()),
            _ => None,
        };
        Some(Controls {
            id: id.to_owned(),
            revision,
            current,
            can_chat: allowed && (current != Mode::Chat || changed),
            can_plan: allowed && plan && (current != Mode::Plan || changed),
            hint,
            quiet,
        })
    }

    pub(super) fn ready_to_send(&self, cx: &App) -> bool {
        let Some((id, c)) = self.selected() else {
            return false;
        };
        let Some((current, revision)) = c.mode() else {
            return false;
        };
        let Some(d) = self.drafts.get(id) else {
            return false;
        };
        let text = self.composer.read(cx).value();
        if !self.chat_visible()
            || self.chat_picker_open()
            || self.dictating()
            || !self.history_ready()
            || d.questions.is_pending()
            || self.composer.read(cx).is_composing()
        {
            return false;
        }
        let (mode, msg) = match self.intent(&text, d, c) {
            Ok(Intent::Send(mode, msg)) => (mode, msg),
            Ok(Intent::New | Intent::Local(_) | Intent::Fork | Intent::Rename(_)) => return true,
            Ok(Intent::Setting(name, arg)) => return self.model_change(name, arg).is_ok(),
            Err(_) | Ok(Intent::Retry(_)) => return false,
        };
        if !self.mode_ready(revision)
            || !d.attachments.can_send(text.trim_matches(space))
            || (mode.is_some() && c.running)
            || (mode.is_none() && d.composed_in.is_some_and(|m| m != current))
        {
            return false;
        }
        if mode == Some(Mode::Chat) && msg.is_empty() && !d.attachments.has_files() {
            return true;
        }
        self.model_supports(mode.unwrap_or(current))
    }

    fn model_supports(&self, mode: Mode) -> bool {
        self.model_ready() && (mode == Mode::Chat || self.plan_supported())
    }

    pub(super) fn can_retry_turn(&self) -> bool {
        self.selected().is_some_and(|(id, c)| {
            !c.running
                && c.registration.is_none()
                && !self.dictating()
                && c.mode()
                    .is_some_and(|(mode, rev)| self.mode_ready(rev) && self.model_supports(mode))
                && !self.model_busy(PickerScope::Chat)
                && self
                    .drafts
                    .get(id)
                    .is_some_and(|d| !d.questions.is_pending())
        })
    }

    pub(super) fn retry_turn(&mut self, turn: &str, w: &mut Window, cx: &mut Context<Self>) {
        if self.can_retry_turn() && api::valid_segment(turn) {
            self.dispatch(Intent::Retry(turn), false, w, cx);
        }
    }

    pub(super) fn choose_mode(
        &mut self,
        id: &str,
        revision: i64,
        mode: Mode,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(controls) = self.mode_controls(cx) else {
            return;
        };
        if controls.id != id
            || controls.revision != revision
            || !match mode {
                Mode::Chat => controls.can_chat,
                Mode::Plan => controls.can_plan,
            }
        {
            return;
        }
        self.dispatch(Intent::Send(Some(mode), ""), false, w, cx);
    }

    pub(super) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cmd) = self.completion(cx) {
            self.insert_slash(self.slash.epoch, cmd, window, cx);
            return;
        }
        if !self.can_send(cx) {
            return;
        }
        self.slash.reset(false);
        let text = self.composer.read(cx).value();
        if let Ok(intent) = parse(&text) {
            self.dispatch(intent, true, window, cx);
        }
    }

    fn consume_sent_text(&mut self, id: &str, text: &str, w: &mut Window, cx: &mut Context<Self>) {
        if self.active.as_deref() == Some(id) {
            if self.composer.read(cx).value().as_ref() == text {
                self.composer.update(cx, |s, cx| s.set_value("", w, cx));
                self.track_draft_mode(cx);
            }
        } else if let Some(draft) = self.drafts.get_mut(id)
            && draft.text == text
        {
            draft.text.clear();
            draft.composed_in = None;
            draft.fork_notice = None;
        }
    }

    fn dispatch(
        &mut self,
        intent: Intent<'_>,
        consume: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, c) = self.selected().unwrap();
        let (mode, turn, model, retry) = match intent {
            Intent::Retry(id) => (None, None, None, Some(id)),
            Intent::New => {
                let path = c.project_path.clone();
                let Some(p) = self.projects.iter().find(|p| p.project_path == path) else {
                    return;
                };
                let registered = p.created_at.clone();
                self.composer.update(cx, |s, cx| s.set_value("", w, cx));
                self.track_draft_mode(cx);
                return self.new_chat(path, &registered, w, cx);
            }
            Intent::Fork => return self.chat_command(actions::Action::Fork, w, cx),
            Intent::Rename(title) => {
                return self.chat_command(actions::Action::Rename(title.into()), w, cx);
            }
            Intent::Local(name) => return self.run_shortcut(name, w, cx),
            Intent::Setting(name, arg) => {
                let Ok(group) = self.model_change(name, arg) else {
                    return;
                };
                (None, None, Some(group), None)
            }
            Intent::Send(mode, msg) => {
                let d = &self.drafts[id];
                let turn = (consume && (!msg.is_empty() || d.attachments.has_files()))
                    .then(|| d.turn(&c.project_path, msg, mode));
                (mode, turn, None, None)
            }
        };
        let text = self.composer.read(cx).value();
        let live_epoch = self.live_epoch;
        let model_epoch = self.model_epoch;
        let id = id.to_owned();
        let original = c.mode().unwrap();
        let path = c.project_path.clone();
        let registration = c.registration.clone();
        let created = c.created_at.clone();
        let handle = c.handle.clone();
        let generation = self.history.generation.clone().unwrap();
        let expected = self.chat_model.clone().unwrap();
        // One scoped read checks identity, activity, mode and the effective
        // model (including a changed inherited default).
        let api = self.api.clone();
        let needs_idle = retry.is_some()
            || mode.is_some()
            || turn.as_ref().is_some_and(|t| t.0["message"] == "/compact");
        let request = if let Some(failed) = retry {
            // The server owns the original message and files.
            api.post(
                &id,
                &["turns", failed, "retry"],
                json!({"project_path":path}),
            )
        } else if let Some((body, client, _)) = &turn {
            let mut payload = body.clone();
            payload["client_turn_id"] = json!(client);
            if let Some(remote) = &api.remote
                && registration.is_none()
            {
                payload["workspace"] = json!(true);
                payload["environment_id"] = json!(remote.machine);
                payload["generation"] = json!(remote.generation);
                payload["handle"] = json!(handle);
                payload["created_at"] = json!(created);
                api.post(&id, &["turns", "existing"], payload)
            } else {
                api.post(&id, &["turns"], payload)
            }
        } else if let Some(group) = &model {
            self.patch_chat_model(&id, &path, &expected.revision, Some(group))
        } else if let Some(mode) = mode {
            self.api.chat_mode(&id, &path, original.1, mode)
        } else {
            return;
        };
        let draft = self.drafts.get_mut(&id).unwrap();
        let retrying = retry.is_some();
        draft.turn_error = None;
        let pending = if retrying {
            &mut draft.turn_action
        } else {
            draft.error = None;
            &mut draft.send
        };
        cx.notify();
        let task = cx.spawn_in(w, async move |this, cx| {
            let identity = |c: &Chat| {
                c.project_path == path
                    && if registration.is_some() {
                        c.local() || c.registration == registration
                    } else {
                        c.handle == handle && c.created_at == created
                    }
            };
            let same = |v: &Spark| {
                v.summary_generation.as_ref().is_none_or(|g| *g == generation)
                    && v.chat_or_draft(&id).is_some_and(identity)
            };
            let read = || async {
                let data = api::json(api.latest(&id, &path)).await.ok()?;
                scoped_chat(serde_json::from_value(data).ok()?, &id, &generation)
            };
            let check = || async {
                if let Some(stamp) = &registration {
                    // A fresh ID has scoped settings but no saved conversation.
                    let (settings, project) = futures_util::join!(
                        ModelSettingsView::read(api.settings(Some((&id, &path))), false),
                        api.check_project(&path, stamp)
                    );
                    project.ok()?;
                    settings.ok()
                } else {
                    read().await.filter(|(row, _)| {
                        identity(row) && row.mode() == Some(original) && (!needs_idle || !row.running)
                    }).map(|(_, settings)| settings)
                }
            };
            let mut fresh = check().await;
            // A subscription handoff can miss a model change while this read
            // is in flight. Revalidate against the original chat across that gap.
            if fresh.as_ref() == Some(&expected)
                && this.update(cx, |v, _| v.live_epoch != live_epoch).unwrap_or(false)
            {
                fresh = check().await;
            }
            let proceed = this.update(cx, |v, _| {
                let live_model = v.chat_model.as_ref().filter(|_| v.active.as_ref() == Some(&id));
                if !same(v) || v.disconnected || v.summary_generation.is_none()
                    || !fresh.as_ref().is_some_and(|m| expected.matches_current(m, live_model))
                    || (expected.stored.is_none() && v.model_epoch != model_epoch)
                {
                    return false;
                }
                let live = v.chat_or_draft(&id).unwrap();
                if live.registration != registration || live.mode() != Some(original)
                    || (needs_idle && live.running) || v.drafts[&id].questions.is_pending()
                    || registration.as_ref().is_some_and(|stamp| !v.projects.iter().any(|p| p.matches(&path, stamp)))
                {
                    return false;
                }
                // Only a catalog for the source project can supersede the
                // capability or command that was checked on click.
                if let Some(disc) = v.discovery.as_ref().filter(|_| v.model_scope().as_ref() == Some(&path)) {
                    if let Some(group) = &model {
                        return matches!(parse(&text), Ok(Intent::Setting(name, arg)) if disc.command(&expected, name, arg).as_ref() == Ok(group));
                    }
                    if turn.is_some() || retrying || mode == Some(Mode::Plan) {
                        return expected.effective.as_ref().is_some_and(|choice| {
                            (disc.supports(choice) || disc.supports_custom(choice))
                            && (mode.unwrap_or(original.0) != Mode::Plan ||
                                choice.provider.as_deref().is_some_and(|p| disc.providers.get(p).is_some_and(|s| supports_plan(p, s))))
                        });
                    }
                }
                true
            }).unwrap_or(false);
            let result = if !proceed {
                Err("Nothing sent. Reload and check this chat and its settings.")
            } else if let Some(group) = &model {
                // A retry after a lost response may already be saved. The
                // checked scoped read above confirms this without another PATCH.
                if expected.confirms(group) {
                    Ok(None)
                } else {
                    let ack = ModelSettingsView::read(request, false).await;
                    match ack {
                        Ok(saved) if saved.confirms(group) => {
                            let verified = read().await.filter(|(row, current)| {
                                identity(row)
                                    && *current == saved
                                    && row.mode().is_some_and(|(m, r)| {
                                        m == original.0
                                            && r > original.1
                                            && r.to_string() == saved.revision
                                    })
                            });
                            verified.map(|(row, _)| Some(row)).ok_or(
                                "Could not confirm current model settings. Review this chat.",
                            )
                        }
                        Err(e) => Err(model_failure(&e)),
                        _ => Err(MODEL_UNCONFIRMED),
                    }
                }
            } else {
                let client = turn.as_ref().map(|t| t.1.as_str());
                let result = api::json(request)
                    .await
                    .map_err(|e| if retrying {
                        if api::http_error(&e).is_some_and(|e| e.status.is_client_error()) {
                            "Retry rejected. Check the chat and provider."
                        } else {
                            RETRY_UNCONFIRMED
                        }
                    } else {
                        failure(&e, client.is_some())
                    });
                result.and_then(|mut ack| {
                    let row = serde_json::from_value(ack["changes"].take())
                        .ok()
                        .and_then(|batch| scoped_chat(batch, &id, &generation))
                        .map(|(chat, _)| chat);
                    // A first explicit /chat leaves the settings revision at zero.
                    // Its receipt names the creation revision, or zero after an
                    // upload already reserved the still-unlisted conversation.
                    if registration.is_some() && client.is_none() && mode == Some(Mode::Chat) {
                        return row
                            .filter(|c| {
                                c.project_path == path
                                    && c.scope == "workspace"
                                    && c.metadata.chat_mode == mode
                                    && c.metadata.settings_revision == Some(0)
                                    && c.metadata.revision >= 0
                                    && ack["revision"].as_str().and_then(|r| r.parse().ok())
                                        == Some(c.metadata.revision)
                            })
                            .map(|c| c.local().then_some(c))
                            .ok_or(UNKNOWN_MODE);
                    }
                    let row = row.filter(identity);
                    if retrying {
                        let mut chat = row.filter(|r| r.running).ok_or(RETRY_UNCONFIRMED)?;
                        if ack["generation"] != generation || ack["status"] != "accepted"
                            || !ack["assistant_turn_id"].as_str().is_some_and(api::valid_segment)
                        {
                            return Err(RETRY_UNCONFIRMED);
                        }
                        chat.revision = ack["revision"].as_str().and_then(|r| r.parse().ok()).ok_or(RETRY_UNCONFIRMED)?;
                        return Ok(Some(chat));
                    }
                    if let Some(client) = client {
                        // A replay can return the original acceptance without a current row.
                        if ack["client_turn_id"].as_str() != Some(client)
                            || (api.remote.is_some() && ack["generation"] != generation)
                            || (registration.is_some() && row.is_none())
                        {
                            return Err(UNCONFIRMED);
                        }
                    } else {
                        let revision = ack["revision"].as_str().and_then(|r| r.parse::<i64>().ok());
                        let saved = row.as_ref().and_then(Chat::mode);
                        if !saved.is_some_and(|(m, r)| {
                            Some(m) == mode && r >= original.1 && Some(r) == revision
                        }) {
                            return Err(UNKNOWN_MODE);
                        }
                    }
                    Ok(row)
                })
            };
            let _ = this.update_in(cx, |v, w, cx| {
                cx.notify();
                let same_source = same(v);
                let Some(draft) = v.drafts.get_mut(&id) else { return };
                let sent = turn.is_some();
                if proceed && let Some(turn) = turn {
                    draft.finish_turn(turn, same_source && result.is_ok());
                }
                let error = if retrying {
                    draft.turn_action = None;
                    &mut draft.turn_error
                } else {
                    draft.send = None;
                    &mut draft.error
                };
                if !same_source {
                    *error = Some("Chat changed. Check the result before retrying.".into());
                    return;
                }
                if retrying {
                    if let Err(msg) = result {
                        *error = Some(msg.into());
                    } else if let Ok(Some(row)) = result
                        && let Some(chat) = v.chats.get_mut(&id)
                        && row.revision > chat.revision
                    {
                        // Block another Retry even if the live summary is late.
                        chat.running = row.running;
                        chat.revision = row.revision;
                    }
                    return;
                }
                let active = v.active.as_ref() == Some(&id);
                let result = result.and_then(|row| {
                    let (_, revision) = row.as_ref().and_then(Chat::mode).unwrap_or(original);
                    let superseded = v
                        .chat_or_draft(&id)
                        .and_then(Chat::mode)
                        .is_none_or(|(_, r)| r > revision)
                        || active && v.chat_model
                            .as_ref()
                            .is_some_and(|m| m.revision.parse::<i64>().is_ok_and(|r| r > revision));
                    if model.is_some() && (v.disconnected || superseded) {
                        return Err("Model changed again. Review the current selection.");
                    }
                    Ok(row)
                });
                let Some(draft) = v.drafts.get_mut(&id) else {
                    return;
                };
                match result {
                    Ok(row) => {
                        // The write can beat its live summary. A newer summary wins.
                        if let Some(row) = row {
                            if draft.blank.take().is_some() {
                                v.chats.insert(id.clone(), row);
                            } else if let Some(chat) = v.chats.get_mut(&id) {
                                chat.keep_newer_mode(&row);
                            }
                        }
                        let Some(chat) = v.chats.get(&id).or(draft.blank.as_deref()) else {
                            return;
                        };
                        if !sent && mode.is_some() && chat.metadata.chat_mode != mode {
                            draft.error = Some("Mode changed again. Check the current mode.".into());
                        }
                        if consume {
                            v.consume_sent_text(&id, &text, w, cx);
                        } else {
                            draft.composed_in = mode;
                        }
                    }
                    Err(msg) => draft.error = Some(msg.into()),
                }
                if active && (registration.is_some() || model.is_some() || mode.is_some() || v.drafts[&id].error.is_some())
                {
                    v.load_chat_settings(cx);
                }
            });
        });
        *pending = Some(task);
    }
}

const RETRY_UNCONFIRMED: &str = "Retry unconfirmed. Check the chat before trying again.";
const MODEL_UNCONFIRMED: &str = "Model change not confirmed. Check this chat before retrying.";

fn model_failure(error: &anyhow::Error) -> &'static str {
    match api::http_error(error).map(|e| e.status.as_u16()) {
        Some(409) => "Settings changed. Review the current selection before retrying.",
        Some(400 | 403 | 404 | 422) => "Model change rejected. Check the chat and model.",
        _ => MODEL_UNCONFIRMED,
    }
}

pub(super) const UNCONFIRMED: &str =
    "Send unconfirmed. Send the unchanged draft again to reuse its turn ID.";
const UNKNOWN_MODE: &str = "Mode change unconfirmed. Check the saved mode before retrying.";

fn failure(error: &anyhow::Error, turn: bool) -> &'static str {
    match api::http_error(error) {
        Some(e) if e.status == reqwest::StatusCode::CONFLICT => {
            "Conflict. Review the chat and settings before retrying."
        }
        Some(e)
            if e.status == reqwest::StatusCode::BAD_REQUEST
                && e.detail.contains("Use PNG, JPEG, GIF or WebP.") =>
        {
            "Image rejected. Use PNG, JPEG, GIF or WebP."
        }
        Some(e) if matches!(e.status.as_u16(), 400 | 403 | 404 | 413 | 422) && turn => {
            "Send rejected. Check the chat, message and files."
        }
        Some(e) if matches!(e.status.as_u16(), 400 | 403 | 404 | 422) => {
            "Mode change rejected. Check the chat and provider."
        }
        _ if turn => UNCONFIRMED,
        _ => UNKNOWN_MODE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Mode::Plan;

    #[gpui::test]
    fn new_keeps_unlisted_drafts_separate_until_the_first_saved_summary(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.overview.summaries = true;
                v.projects.push(Project {
                    project_path: "/east".into(),
                    created_at: "one".into(),
                    folder_exists: true,
                    ..Default::default()
                });
                v.new_chat("/east".into(), "one", w, cx);
                v.live = None;
                let id = v.active.clone().unwrap();
                assert!(id.starts_with("conversation-east-"));
                let window = json!({
                    "type":"conversation.window", "resource":{"id":id},
                    "payload":{"generation":"1","rows":[]}
                });
                v.receive(window, w, cx).unwrap();
                v.overview.summaries = true;
                let (_, c) = v.selected().unwrap();
                assert_eq!(c.mode(), Some((Mode::Chat, 0)));
                assert!(c.handle.is_empty() && v.chats.is_empty() && v.history.loaded());
                assert!(v.intent("/fork", &v.drafts[&id], c).is_err());
                assert!(v.blank_current(&id, "one"));
                v.project_list = Some(Task::ready(()));
                assert!(v.draft_available(v.selected().unwrap().1));
                v.project_list = None;
                v.composer.update(cx, |s, cx| s.set_value("Stay here", w, cx));
                v.new_chat("/east".into(), "one", w, cx);
                v.live = None;
                assert_ne!(v.active.as_ref(), Some(&id));
                assert_eq!(v.drafts[&id].text, "Stay here");
                v.select(id.clone(), w, cx);
                v.live = None;
                v.overview.summaries = true;
                assert_eq!(v.drafts.len(), 1);
                assert_eq!(v.composer.read(cx).value(), "Stay here");
                v.projects[0].created_at = "two".into();
                assert!(!v.blank_current(&id, "one"));
                v.projects[0].created_at = "one".into();
                let change = |id: &str, rev, deleted| json!({
                    "type":"conversations.changes",
                    "payload":{"generation":"1","watermark":"9","rows":[{
                        "id":id, "conversation_id":id,"kind":"conversation",
                        "revision":"9", "deleted":deleted,
                        "payload":{
                            "title":"Trail", "scope":"workspace","project_path":"/east",
                            "created_at":"now","updated_at":"now","handle":"blue-sky",
                            "preview":"","running":false,"needs_attention":false,
                            "metadata":{"revision":rev,"chat_mode":"plan","settings_revision":rev}
                        }
                    }]}
                });
                for rev in [0, 9, 9] {
                    v.receive(change(&id, rev, false), w, cx).unwrap();
                    assert_eq!(v.chats.len(), usize::from(rev > 0));
                    assert_eq!(v.drafts[&id].blank.is_some(), rev == 0);
                }
                assert_eq!(v.selected().unwrap().1.mode(), Some((Plan, 9)));
                assert_eq!(v.composer.read(cx).value(), "Stay here");

                v.new_chat("/east".into(), "one", w, cx);
                v.live = None;
                v.overview.summaries = true;
                let fresh = v.active.clone().unwrap();
                v.composer.update(cx, |s, cx| s.set_value("Keep this caption", w, cx));
                v.receive(change(&id, 10, true), w, cx).unwrap();
                assert!(!v.drafts.contains_key(&id));
                v.receive(change(&fresh, 11, true), w, cx).unwrap();
                assert_eq!(v.active.as_ref(), Some(&fresh));
                assert_eq!(v.composer.read(cx).value(), "Keep this caption");
                assert!(!v.draft_available(v.selected().unwrap().1));
            });
        });
    }

    #[gpui::test]
    fn send_and_stop_belong_to_the_source_even_during_refresh(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.summary_generation = Some("db".into());
                v.overview.summaries = true;
                for id in ["a", "b"] {
                    v.chats.insert(
                        id.into(),
                        Chat {
                            scope: "workspace".into(),
                            project_path: "/east".into(),
                            handle: id.into(),
                            running: id == "a",
                            metadata: ChatMetadata {
                                revision: 1,
                                settings_revision: Some(1),
                                chat_mode: Some(Mode::Chat),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    );
                    v.select(id.into(), w, cx);
                    v.live = None;
                    v.awaiting_live_sync = false;
                    v.history.generation = Some("db".into());
                    v.chat_model = Some(ModelSettingsView {
                        revision: "1".into(),
                        source: "workspace".into(),
                        validation_errors: vec![],
                        stored: None,
                        effective: Some(ModelSettings {
                            provider: Some("codex".into()),
                            model: Some("Birch".into()),
                            ..Default::default()
                        }),
                    });
                    if id == "a" {
                        v.discovery = Some(ModelDiscovery {
                            providers: [("codex".into(), json!({"status":"available", "capabilities":{"plan_mode":{"state":"unsupported"}}}))].into(),
                            models: vec![],
                        });
                    }
                    v.composer
                        .update(cx, |s, cx| s.set_value(id.to_string(), w, cx));
                    v.track_draft_mode(cx);
                    assert_eq!(v.can_retry_turn(), id == "b");
                    if id == "b" {
                        #[cfg(feature = "dictation")]
                        {
                            v.dictation = dictation::State::Active {
                                identity: v.history_identity(id),
                                phase: dictation::Phase::Transcribing,
                                _task: Task::ready(()),
                            };
                            assert!(!v.can_retry_turn());
                            assert!(v.models_locked(PickerScope::Chat));
                            v.dictation.leave_draft();
                        }
                        v.chats.get_mut(id).unwrap().metadata.chat_mode = Some(Mode::Plan);
                        assert!(!v.can_retry_turn());
                        v.chats.get_mut(id).unwrap().metadata.chat_mode = Some(Mode::Chat);
                        v.drafts.get_mut(id).unwrap().error = Some(UNCONFIRMED.into());
                        v.retry_turn("failed", w, cx);
                        assert_eq!(v.drafts[id].error.as_deref(), Some(UNCONFIRMED));
                        assert!(v.chat_write_pending(id) && !v.can_retry_turn() && !v.can_send(cx));
                        assert!(!v.draft_locked(&v.drafts[id]));
                        let draft = v.drafts.get_mut(id).unwrap();
                        draft.turn_action = None;
                        draft.turn_error = Some("Retry rejected.".into());
                    }
                    if id == "a" {
                        assert!(!v.models_locked(PickerScope::Chat));
                        let intent = |text| v.intent(text, &v.drafts[id], &v.chats[id]);
                        assert!(intent("/effort high").is_ok());
                        assert!(intent("/compact").is_err());
                    }
                    v.load_settings(cx);
                    v.load_models(false, cx);
                    assert!(v.can_send(cx));
                    v.send(w, cx);
                    assert!(v.drafts[id].turn_error.is_none() && v.drafts[id].error.is_none());
                    assert!(v.send_pending(id) && !v.can_send(cx));
                    assert!(!v.can_retry_turn());
                    if id == "a" {
                        assert!(v.can_interrupt());
                        v.interrupt(cx);
                        assert!(!v.can_interrupt());
                    }
                }
                // No requests have run yet. Completing A must never consume B.
                assert!(v.send_pending("a") && v.send_pending("b"));
                assert_eq!(v.drafts["a"].text, "a");
                let dispatched = v.drafts["a"].turn("/east", "a", None);
                v.connect(cx);
                assert!(v.summary_generation.is_none());
                let a = v.drafts.get_mut("a").unwrap();
                a.finish_turn(dispatched.clone(), false);
                assert_eq!(a.turn("/east", "a", None), dispatched);
                assert_ne!(a.turn("/east", "new", None).1, dispatched.1);
                a.finish_turn(dispatched.clone(), true);
                assert_ne!(a.turn("/east", "a", None).1, dispatched.1);
                v.consume_sent_text("a", "a", w, cx);
                assert!(v.drafts["a"].text.is_empty());
                assert_eq!(v.composer.read(cx).value(), "b");
                v.consume_sent_text("b", "old", w, cx);
                assert_eq!(v.composer.read(cx).value(), "b");
                v.chats.get_mut("a").unwrap().project_path = "/west".into();
                v.select("a".into(), w, cx);
                assert!(v.discovery.is_none());
                v.drafts.clear();
                v.live = None;
                v.settings_task = None;
                v.chat_settings_task = None;
                v.model_list = None;
            });
        });
    }

    #[test]
    fn exact_commands_only_and_no_chaining() {
        assert_eq!(
            parse("\u{feff}/chat\t"),
            Ok(Intent::Send(Some(Mode::Chat), ""))
        );
        assert_eq!(
            parse(" /plan\n  A\n B  "),
            Ok(Intent::Send(Some(Plan), "A\n B"))
        );
        assert_eq!(
            parse("/chat /review/notes.txt"),
            Ok(Intent::Send(Some(Mode::Chat), "/review/notes.txt"))
        );
        for ordinary in ["/planner", "/Plan", "/chat.md", "/plan/path", "/unknown"] {
            assert_eq!(parse(ordinary), Ok(Intent::Send(None, ordinary)));
        }
        for nested in ["/plan /compact", "/chat\t/plan now", "/plan\n/review path"] {
            assert!(parse(nested).is_err());
        }
    }

    #[test]
    fn acp_must_opt_in() {
        assert!(supports_plan("codex", &json!({})));
        assert!(!supports_plan("acp:test", &json!({})));
        let status = |state: &str| json!({"capabilities":{"plan_mode":{"state":state}}});
        assert!(!supports_plan("claude-code", &status("unsupported")));
        assert!(supports_plan("acp:test", &status("supported")));
    }

    #[test]
    fn mode_writes_only_settings_and_never_rewinds_a_live_change() {
        let mut c = Chat {
            scope: "workspace".into(),
            metadata: ChatMetadata {
                revision: 23,
                settings_revision: Some(6),
                chat_mode: Some(Plan),
                ..Default::default()
            },
            ..Default::default()
        };
        let (_, revision) = c.mode().unwrap();
        let req = Api::offline()
            .chat_mode("east", "/atlas", revision, Mode::Chat)
            .build()
            .unwrap();
        assert_eq!(req.method(), "PUT");
        assert!(req.url().path().ends_with("/conversations/east/settings"));
        assert_eq!(
            serde_json::from_slice::<Value>(req.body().unwrap().as_bytes().unwrap()).unwrap(),
            json!({"project_path":"/atlas","expected_revision":"6","chat_mode":"chat"})
        );
        let mut older = Chat {
            scope: "workspace".into(),
            metadata: ChatMetadata {
                revision: 22,
                settings_revision: Some(2),
                chat_mode: Some(Mode::Chat),
                ..Default::default()
            },
            ..Default::default()
        };
        c.keep_newer_mode(&older);
        older.keep_newer_mode(&c);
        assert_eq!(c.mode(), Some((Plan, 6)));
        assert_eq!(older.mode(), c.mode());
    }

    #[test]
    fn retry_matches_content_and_intended_mode() {
        let mut d = Draft {
            composed_in: Some(Mode::Chat),
            ..Default::default()
        };
        let first = d.turn("/east", "Look", Some(Plan));
        assert_eq!(
            first.0,
            json!({"message":"Look","project_path":"/east","chat_mode":"plan"})
        );
        d.retry = Some(first.clone());
        assert_eq!(first, d.turn("/east", "Look", Some(Plan)));
        assert_ne!(first.1, d.turn("/east", "Look", Some(Mode::Chat)).1);
        assert_ne!(first.1, d.turn("/east", "Listen", Some(Plan)).1);
        let plain = d.turn("/east", "Look", None);
        d.retry = Some(plain.clone());
        d.composed_in = Some(Plan);
        assert_ne!(plain.1, d.turn("/east", "Look", None).1);
    }

    #[test]
    fn http_status_classification_uses_typed_errors_not_formatted_text() {
        let http = |code, detail: &str| -> anyhow::Error {
            api::HttpError {
                status: reqwest::StatusCode::from_u16(code).unwrap(),
                detail: detail.into(),
            }
            .into()
        };
        assert_eq!(
            model_failure(&http(409, "stale")),
            "Settings changed. Review the current selection before retrying."
        );
        assert_eq!(
            model_failure(&http(422, "bad")),
            "Model change rejected. Check the chat and model."
        );
        assert_eq!(model_failure(&http(503, "down")), MODEL_UNCONFIRMED);
        assert_eq!(
            model_failure(&anyhow::anyhow!("409 fake conflict text")),
            MODEL_UNCONFIRMED
        );

        assert_eq!(
            failure(&http(409, "stale"), true),
            "Conflict. Review the chat and settings before retrying."
        );
        assert_eq!(
            failure(
                &http(400, "Unsupported format. Use PNG, JPEG, GIF or WebP."),
                true
            ),
            "Image rejected. Use PNG, JPEG, GIF or WebP."
        );
        assert_eq!(
            failure(&http(413, "Request failed"), true),
            "Send rejected. Check the chat, message and files."
        );
        assert_eq!(failure(&http(413, "Request failed"), false), UNKNOWN_MODE);
        assert_eq!(
            failure(&http(400, "bad"), false),
            "Mode change rejected. Check the chat and provider."
        );
        assert_eq!(failure(&http(500, "boom"), true), UNCONFIRMED);
        assert_eq!(
            failure(&anyhow::anyhow!("400 Use PNG, JPEG, GIF or WebP."), true),
            UNCONFIRMED
        );
        assert_eq!(
            failure(&anyhow::anyhow!("409 fake conflict text"), false),
            UNKNOWN_MODE
        );
    }
}
