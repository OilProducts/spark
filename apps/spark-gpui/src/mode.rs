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
}

impl Chat {
    fn mode(&self) -> Option<(Mode, i64)> {
        let rev = self.metadata.settings_revision?;
        (self.local() && rev >= 0).then_some((self.metadata.chat_mode?, rev))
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
            d.composed_in = self.chats.get(id).and_then(|c| c.metadata.chat_mode);
        }
    }

    fn plan_supported(&self) -> bool {
        let Some(choice) = self.chat_model.as_ref().and_then(|m| m.effective.as_ref()) else {
            return false;
        };
        let Some(discovery) = &self.discovery else {
            return false;
        };
        discovery.find(choice).is_some_and(|model| {
            supports_plan(&model.provider, &discovery.providers[&model.provider])
        })
    }

    fn mode_ready(&self, rev: i64) -> bool {
        self.chat_visible()
            && !self.disconnected
            && self.history.loaded()
            && self.overview.summaries
            && self.settings_task.is_none()
            && self.model_list.is_none()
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
        match intent {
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
                    if self.settings_task.is_some()
                        || draft.instructions.as_ref().is_some_and(|ed| ed.busy)
                    {
                        return Err("Wait for chat settings to finish saving.");
                    }
                }
            }
            Intent::Setting(..) => {
                if chat.running {
                    return Err("Wait for the turn to finish before changing models.");
                }
                if draft.attachments.pending() {
                    return Err("Wait for file operations to finish.");
                }
                if !chat.mode().is_some_and(|(_, rev)| self.mode_ready(rev)) {
                    return Err("Waiting for current chat settings.");
                }
            }
            Intent::Local("/model") if self.models_locked(false) => {
                return Err("Model picker unavailable. Wait for an idle chat and settings.");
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
            && !self.sending
            && !self.action_pending
            && !c.running
            && !d.questions.is_pending()
            && !d.attachments.pending();
        let plan = self.model_ready() && self.plan_supported();
        let text = self.composer.read(cx).value();
        let hint = match self.intent(&text, d, c) {
            Err(error) => Some(error.into()),
            Ok(Intent::Fork | Intent::Rename(_)) if self.action_pending => {
                Some("Waiting for a chat change…".into())
            }
            Ok(Intent::Fork) => Some("Open a separate chat without files.".into()),
            Ok(Intent::Rename(_)) => Some("Sets a manual title for this chat.".into()),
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
            || !self.history.loaded()
            || d.questions.is_pending()
            || self.composer.read(cx).is_composing()
        {
            return false;
        }
        let (mode, msg) = match self.intent(&text, d, c) {
            Ok(Intent::Send(mode, msg)) => (mode, msg),
            Ok(Intent::Local(_) | Intent::Fork | Intent::Rename(_)) => return true,
            Ok(Intent::Setting(name, arg)) => return self.model_change(name, arg).is_ok(),
            Err(_) => return false,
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
        self.model_ready() && (mode.unwrap_or(current) == Mode::Chat || self.plan_supported())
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

    fn dispatch(
        &mut self,
        intent: Intent<'_>,
        consume: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, c) = self.selected().unwrap();
        let (mode, turn, model) = match intent {
            Intent::Fork => return self.chat_command(actions::Action::Fork, w, cx),
            Intent::Rename(title) => {
                return self.chat_command(actions::Action::Rename(title.into()), w, cx);
            }
            Intent::Local(name) => return self.run_shortcut(name, w, cx),
            Intent::Setting(name, arg) => {
                let Ok(group) = self.model_change(name, arg) else {
                    return;
                };
                (None, None, Some(group))
            }
            Intent::Send(mode, msg) => {
                let d = &self.drafts[id];
                let turn = (consume && (!msg.is_empty() || d.attachments.has_files()))
                    .then(|| d.turn(&c.project_path, msg, mode));
                (mode, turn, None)
            }
        };
        let epoch = self.slash.epoch;
        let id = id.to_owned();
        let original = c.mode().unwrap();
        let path = c.project_path.clone();
        let created = c.created_at.clone();
        let handle = c.handle.clone();
        let generation = self.history.generation.clone().unwrap();
        let expected = self.chat_model.clone().unwrap();
        // One scoped read checks identity, activity, mode and the effective
        // model (including a changed inherited default).
        let api = self.api.clone();
        let needs_idle = model.is_some()
            || mode.is_some()
            || turn.as_ref().is_some_and(|t| t.0["message"] == "/compact");
        let request = if let Some((body, client, _)) = &turn {
            let mut payload = body.clone();
            payload["client_turn_id"] = json!(client);
            self.api.post(&id, &["turns"], payload)
        } else if let Some(group) = &model {
            self.patch_chat_model(&id, &path, &expected.revision, Some(group))
        } else if let Some(mode) = mode {
            self.api.chat_mode(&id, &path, original.1, mode)
        } else {
            return;
        };
        self.sending = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let identity =
                |c: &Chat| c.handle == handle && c.project_path == path && c.created_at == created;
            let same = |v: &Spark| {
                v.active.as_ref() == Some(&id)
                    && v.history.generation.as_ref() == Some(&generation)
                    && v.chats.get(&id).is_some_and(identity)
            };
            let read = || async {
                let data = api::json(api.latest(&id, &path)).await.ok()?;
                scoped_chat(serde_json::from_value(data).ok()?, &id, &generation)
            };
            let fresh = read().await;
            let proceed = this
                .update(cx, |v, cx| {
                    let Some((row, settings)) = fresh else {
                        return false;
                    };
                    if !same(v) || !identity(&row) || !v.mode_ready(original.1) {
                        return false;
                    }
                    let live = &v.chats[&id];
                    live.mode() == Some(original)
                        && row.mode() == Some(original)
                        && expected.matches_current(&settings, v.chat_model.as_ref())
                        && (!needs_idle || (!row.running && !live.running))
                        && if let Some(group) = &model {
                            let text = v.composer.read(cx).value();
                            let Ok(Intent::Setting(name, arg)) = parse(&text) else {
                                return false;
                            };
                            epoch == v.slash.epoch
                                && v.ready_to_send(cx)
                                && v.model_change(name, arg).as_ref() == Ok(group)
                        } else if consume {
                            v.ready_to_send(cx)
                        } else {
                            !v.drafts[&id].questions.is_pending()
                                && (mode == Some(Mode::Chat)
                                    || v.model_ready() && v.plan_supported())
                        }
                })
                .unwrap_or(false);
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
                        Err(e) => Err(model_failure(&e.to_string())),
                        _ => Err(MODEL_UNCONFIRMED),
                    }
                }
            } else {
                let client = turn.as_ref().map(|t| t.1.as_str());
                let result = api::json(request)
                    .await
                    .map_err(|e| failure(&e.to_string(), client.is_some()));
                result.and_then(|mut ack| {
                    let row = serde_json::from_value(ack["changes"].take())
                        .ok()
                        .and_then(|batch| scoped_chat(batch, &id, &generation))
                        .map(|(chat, _)| chat)
                        .filter(identity);
                    if let Some(client) = client {
                        // A replay can return the original acceptance without a current row.
                        if ack["client_turn_id"].as_str() != Some(client) {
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
                v.sending = false;
                cx.notify();
                if !same(v) {
                    if v.selected().is_none()
                        && !v.overview.open
                        && let Some(next) = v.first_chat()
                    {
                        v.select(next, w, cx);
                    }
                    return;
                }
                let Some(draft) = v.drafts.get_mut(&id) else {
                    return;
                };
                let result = result.and_then(|row| {
                    let (_, revision) = row.as_ref().and_then(Chat::mode).unwrap_or(original);
                    let superseded = v.chats[&id].mode().is_none_or(|(_, r)| r > revision)
                        || v.chat_model
                            .as_ref()
                            .is_some_and(|m| m.revision.parse::<i64>().is_ok_and(|r| r > revision));
                    if model.is_some() && (epoch != v.slash.epoch || v.disconnected || superseded) {
                        return Err("Model changed again. Review the current selection.");
                    }
                    Ok(row)
                });
                match result {
                    Ok(row) => {
                        let chat = v.chats.get_mut(&id).unwrap();
                        if let Some(row) = row {
                            chat.keep_newer_mode(&row);
                        }
                        if turn.is_some() {
                            draft.retry = None;
                            draft.attachments = Default::default();
                        } else if mode.is_some() && chat.metadata.chat_mode != mode {
                            v.error = Some("Mode changed again. Check the current mode.".into());
                        }
                        if consume {
                            v.composer.update(cx, |s, cx| s.set_value("", w, cx));
                        } else {
                            draft.composed_in = mode;
                        }
                        v.track_draft_mode(cx);
                        if v.chat_visible() {
                            v.composer.update(cx, |s, cx| s.focus(w, cx));
                        }
                    }
                    Err(msg) => {
                        if proceed && turn.is_some() {
                            draft.retry = turn;
                        }
                        v.error = Some(msg.into());
                    }
                }
                if model.is_some() || mode.is_some() || v.error.is_some() {
                    v.load_settings(cx);
                }
            });
        })
        .detach();
    }
}

const MODEL_UNCONFIRMED: &str = "Model change not confirmed. Check this chat before retrying.";

fn model_failure(error: &str) -> &'static str {
    match error.split_whitespace().next() {
        Some("409") => "Settings changed. Review the current selection before retrying.",
        Some("400" | "403" | "404" | "422") => "Model change rejected. Check the chat and model.",
        _ => MODEL_UNCONFIRMED,
    }
}

const UNCONFIRMED: &str = "Send unconfirmed. Retry the unchanged draft to reuse its turn ID.";
const UNKNOWN_MODE: &str = "Mode change unconfirmed. Check the saved mode before retrying.";

fn failure(error: &str, turn: bool) -> &'static str {
    match error.split_whitespace().next() {
        Some("409") => "Conflict. Review the chat and settings before retrying.",
        Some("400") if error.contains("Use PNG, JPEG, GIF or WebP.") => {
            "Image rejected. Use PNG, JPEG, GIF or WebP."
        }
        Some("400" | "403" | "404" | "413" | "422") if turn => {
            "Send rejected. Check the chat, message and files."
        }
        Some("400" | "403" | "404" | "422") => "Mode change rejected. Check the chat and provider.",
        _ if turn => UNCONFIRMED,
        _ => UNKNOWN_MODE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Mode::Plan;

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
}
