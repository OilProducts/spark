//! Pinned chat instructions. Keep edits with the chat's other in-memory drafts.
use super::*;

pub(super) const LIMIT: usize = 32 * 1024;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Action {
    Clear,
    Revert,
    Save,
    Done,
}

pub(super) struct Status {
    pub bytes: usize,
    pub dirty: bool,
    pub pinned: bool,
    pub can_save: bool,
    pub notice: Option<&'static str>,
}

pub(super) struct Editor {
    pub input: Entity<TextareaState>,
    pub busy: bool,
    original: String,
    // A scoped read can beat the live summary. Retain only the newer result.
    ahead: Option<(i64, String)>,
    path: String,
    handle: String,
    created: String,
    generation: String,
    notice: Option<&'static str>,
}

impl Chat {
    pub(super) fn local(&self) -> bool {
        self.scope == "workspace" && self.metadata.revision > 0
    }

    fn pinned(&self) -> &str {
        self.metadata.instructions.as_deref().unwrap_or("").trim()
    }
}

impl Editor {
    fn matches(&self, chat: &Chat, generation: &str) -> bool {
        chat.local()
            && self.generation == generation
            && self.path == chat.project_path
            && self.handle == chat.handle
            && self.created == chat.created_at
    }

    fn saved<'a>(&'a self, chat: &'a Chat) -> (i64, &'a str) {
        let revision = chat.metadata.revision;
        match &self.ahead {
            Some((rev, value)) if *rev > revision => (*rev, value),
            _ => (revision, chat.pinned()),
        }
    }

    fn dirty(&self, cx: &App) -> bool {
        self.input.read(cx).value().trim() != self.original
    }
}

impl Spark {
    pub(super) fn instructions_editor(&self) -> Option<(&str, &Editor)> {
        let (id, _) = self.selected()?;
        Some((id, self.drafts.get(id)?.instructions.as_ref()?))
    }

    pub(super) fn instructions_state(&self, id: &str, chat: &Chat, cx: &App) -> (bool, bool) {
        let draft = self.drafts.get(id).and_then(|d| d.instructions.as_ref());
        let saved = draft.map_or(chat.pinned(), |ed| ed.saved(chat).1);
        (!saved.is_empty(), draft.is_some_and(|ed| ed.dirty(cx)))
    }

    pub(super) fn instructions_button(&self, id: &str, chat: &Chat, cx: &Context<Self>) -> Button {
        let (pinned, dirty) = self.instructions_state(id, chat, cx);
        let label = if self.instructions_editor().is_some_and(|(_, ed)| ed.busy) {
            "Instructions · Saving…"
        } else if dirty {
            "Instructions · Unsaved"
        } else if pinned {
            "Instructions · Pinned"
        } else {
            "Instructions"
        };
        let id = id.to_owned();
        let open = self.panel_is(Panel::Instructions);
        let disabled = !open
            && (!self.chat_visible()
                || self.disconnected
                || !self.history_ready()
                || !self.overview.summaries);
        ui::colors(cx)
            .panel_button("instructions", disabled)
            .small()
            .debug_selector(|| "instructions".into())
            .aria_expanded(open)
            .label(label)
            .accessibility_label(label)
            .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                if e.click_count() != 1 || v.active.as_ref() != Some(&id) {
                    return;
                }
                if v.panel_is(Panel::Instructions) {
                    v.instructions_action(v.instructions_epoch, Action::Done, w, cx);
                } else if v.chat_visible() {
                    v.open_instructions(w, cx);
                }
            }))
    }

    pub(super) fn open_instructions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active.clone() else {
            return;
        };
        let Some(chat) = self.chats.get(&id).filter(|c| c.local()) else {
            return;
        };
        let Some(generation) = self.history.generation.clone() else {
            return;
        };
        if self.history_syncing {
            return;
        }
        let ed = self
            .drafts
            .entry(id)
            .or_default()
            .instructions
            .get_or_insert_with(|| {
                let input = cx.new(|cx| {
                    let mut s = TextareaState::new(w, cx)
                        .auto_grow(2, 4)
                        .submit_on_enter(false);
                    s.set_value(chat.pinned().to_owned(), w, cx);
                    s
                });
                cx.subscribe(&input, |v, input, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        if let Some(ed) = v
                            .active
                            .as_ref()
                            .and_then(|id| v.drafts.get_mut(id))
                            .and_then(|d| d.instructions.as_mut())
                            && input == ed.input
                            && !ed.busy
                        {
                            ed.notice = None;
                        }
                        cx.notify();
                    }
                })
                .detach();
                Editor {
                    input,
                    busy: false,
                    original: chat.pinned().into(),
                    ahead: None,
                    path: chat.project_path.clone(),
                    handle: chat.handle.clone(),
                    created: chat.created_at.clone(),
                    generation,
                    notice: None,
                }
            });
        self.overlay = Some(Overlay::Instructions);
        self.instructions_epoch += 1;
        ed.input.update(cx, |s, cx| s.focus(w, cx));
        cx.notify();
    }

    pub(super) fn sync_instructions(
        &mut self,
        id: &str,
        chat: &Chat,
        generation: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.drafts.get_mut(id) else {
            return;
        };
        let Some(ed) = draft.instructions.as_mut() else {
            return;
        };
        let active = self.active.as_deref() == Some(id);
        if !ed.matches(chat, generation) {
            draft.instructions = None;
            if active && self.overlay == Some(Overlay::Instructions) {
                self.overlay = None;
                self.instructions_epoch += 1;
            }
            return;
        }
        if ed
            .ahead
            .as_ref()
            .is_some_and(|(r, _)| *r > chat.metadata.revision)
        {
            return;
        }
        let saved = chat.pinned();
        if active
            && self
                .chats
                .get(id)
                .is_some_and(|old| ed.saved(old).1 != saved)
        {
            self.instructions_epoch += 1;
        }
        ed.ahead = None;
        if !ed.busy && ed.original != saved {
            if !ed.dirty(cx) {
                ed.notice = None;
                ed.input
                    .update(cx, |s, cx| s.set_value(saved.to_owned(), w, cx));
            } else if ed.input.read(cx).value().trim() != saved {
                return; // Keep both the unsaved text and its base until explicit Revert.
            }
            ed.original = saved.into();
        }
    }

    pub(super) fn instructions_status(&self, cx: &App) -> Status {
        let (id, ed) = self.instructions_editor().unwrap();
        let saved = ed.saved(&self.chats[id]).1;
        let bytes = ed.input.read(cx).value().trim().len();
        let dirty = ed.dirty(cx);
        let blocked = if self.disconnected
            || !self.overview.summaries
            || self.history.generation.as_ref() != Some(&ed.generation)
        {
            Some("Reconnect to check saved instructions.")
        } else if self.chat_action_pending(id) {
            Some("Wait for the pending chat action before saving.")
        } else if !ed.busy && ed.original != saved {
            Some("Changed elsewhere. Draft kept. Revert to load the saved instructions.")
        } else if bytes > LIMIT {
            Some("Too long. Trim to 32768 bytes before saving.")
        } else {
            None
        };
        Status {
            bytes,
            dirty,
            pinned: !saved.is_empty(),
            can_save: dirty && !ed.busy && blocked.is_none(),
            notice: blocked.or(ed.notice),
        }
    }

    pub(super) fn instructions_action(
        &mut self,
        epoch: u64,
        action: Action,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panel_is(Panel::Instructions) || self.instructions_epoch != epoch {
            return;
        }
        if action == Action::Done {
            self.overlay = None;
            self.instructions_epoch += 1;
            self.return_from_panel(w, cx);
            return;
        }
        let Some((id, ed)) = self.instructions_editor() else {
            return;
        };
        if ed.busy || (action == Action::Save && !self.instructions_status(cx).can_save) {
            return;
        }
        let id = id.to_owned();
        let ed = self
            .drafts
            .get_mut(&id)
            .unwrap()
            .instructions
            .as_mut()
            .unwrap();
        if action == Action::Save {
            ed.busy = true;
            ed.notice = None;
            self.save_instructions(id, cx);
        } else {
            let value = if action == Action::Revert {
                ed.original = ed.saved(&self.chats[&id]).1.into();
                ed.original.clone()
            } else {
                String::new()
            };
            ed.notice = None;
            ed.input.update(cx, |s, cx| {
                s.set_value(value, w, cx);
                s.focus(w, cx)
            });
        }
        cx.notify();
    }

    fn save_instructions(&mut self, id: String, cx: &mut Context<Self>) {
        let (_, ed) = self.instructions_editor().unwrap();
        let input = ed.input.clone();
        let text = input.read(cx).value().trim().to_owned();
        let path = ed.path.clone();
        let api = self.api.clone();
        cx.spawn(async move |this, cx| {
            let before = api.read_chat(&id, &path).await;
            let proceed = this
                .update(cx, |v, cx| {
                    let Some(ed) = v.drafts.get(&id).and_then(|d| d.instructions.as_ref()) else {
                        return false;
                    };
                    !v.disconnected
                        && ed.input == input
                        && input.read(cx).value().trim() == text
                        && before.as_ref().is_some_and(|(generation, c)| {
                            ed.matches(c, generation)
                                && c.pinned() == ed.original
                                && v.chats.get(&id).is_some_and(|live| {
                                    ed.matches(live, generation)
                                        && ed.saved(live).1 == ed.original
                                        && c.metadata.revision >= ed.saved(live).0
                                })
                        })
                })
                .unwrap_or(false);
            // PUT has no revision precondition. Never retry on a lost response.
            let mut forbidden = false;
            let mut acknowledged = false;
            let mut after = before;
            if proceed {
                let result = api::json(api.instructions(&id, &text)).await;
                forbidden = api::forbidden(&result);
                if !forbidden {
                    acknowledged = result.is_ok_and(|v| v["ok"] == true);
                    after = api.read_chat(&id, &path).await;
                }
            }
            let _ = this.update(cx, |v, cx| {
                let Some(ed) = v
                    .drafts
                    .get_mut(&id)
                    .and_then(|d| d.instructions.as_mut())
                    .filter(|ed| ed.input == input)
                else {
                    return;
                };
                ed.busy = false;
                let Some(live) = v.chats.get(&id) else { return };
                let mut confirmed = false;
                if let Some((generation, c)) = after
                    && ed.matches(&c, &generation)
                {
                    if c.metadata.revision > ed.saved(live).0 {
                        ed.ahead = Some((c.metadata.revision, c.pinned().into()));
                    }
                    confirmed = c.pinned() == text && ed.saved(live).1 == text;
                }
                ed.notice = Some(if !proceed {
                    "Nothing sent. Check this chat and retry."
                } else if forbidden {
                    api::FORBIDDEN
                } else if confirmed {
                    if !acknowledged {
                        "Saved text verified without an acknowledgement."
                    } else if text.is_empty() {
                        "Instructions cleared."
                    } else {
                        "Instructions saved."
                    }
                } else {
                    "Save unconfirmed. Draft kept. Check saved instructions before retrying."
                });
                if ed.saved(live).1 == text {
                    ed.original = text;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_only_changes_the_selected_chats_instructions() {
        let req = Api::offline().instructions("east", "").build().unwrap();
        assert_eq!(req.method(), "PUT");
        assert!(
            req.url()
                .path()
                .ends_with("/conversations/east/instructions")
        );
        assert_eq!(
            serde_json::from_slice::<Value>(req.body().unwrap().as_bytes().unwrap()).unwrap(),
            json!({"instructions":""})
        );
    }

    #[gpui::test]
    fn trimmed_limit_staged_clear_and_concurrent_edit(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                let chat = |path: &str, text: &str| Chat {
                    scope: "workspace".into(),
                    project_path: path.into(),
                    title: "Map review".into(),
                    metadata: ChatMetadata {
                        revision: 1,
                        instructions: Some(text.into()),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                v.chats.insert("a".into(), chat("East", "Map"));
                v.select("a".into(), w, cx);
                v.live = None;
                v.history.generation = Some("one".into());
                v.overview.summaries = true;
                v.open_instructions(w, cx);
                let epoch = v.instructions_epoch;
                let input = v.instructions_editor().unwrap().1.input.clone();
                v.instructions_action(epoch, Action::Clear, w, cx);
                let clear = v.instructions_status(cx);
                assert!(clear.pinned && clear.can_save && clear.bytes == 0);
                let text = "é".repeat(LIMIT / 2);
                input.update(cx, |s, cx| s.set_value(format!("  {text}\n"), w, cx));
                assert_eq!(v.instructions_status(cx).bytes, LIMIT);
                assert!(v.instructions_status(cx).can_save);
                input.update(cx, |s, cx| s.set_value(format!("{text}x"), w, cx));
                v.instructions_action(epoch, Action::Save, w, cx);
                assert!(!v.instructions_editor().unwrap().1.busy);
                input.update(cx, |s, cx| s.set_value("Draft", w, cx));
                v.instructions_action(epoch, Action::Done, w, cx);
                let updated = chat("East", "Changed");
                v.sync_instructions("a", &updated, "one", w, cx);
                v.chats.insert("a".into(), updated);
                v.open_instructions(w, cx);
                assert!(!v.instructions_status(cx).can_save);
                v.instructions_action(epoch, Action::Revert, w, cx);
                assert_eq!(input.read(cx).value(), "Draft");
                v.instructions_action(v.instructions_epoch, Action::Revert, w, cx);
                assert_eq!(input.read(cx).value(), "Changed");
                v.sync_instructions("a", &chat("East", "Live"), "one", w, cx);
                assert_eq!(input.read(cx).value(), "Live");
                // The second save was verified before the first live change arrived.
                let ed = v
                    .drafts
                    .get_mut("a")
                    .unwrap()
                    .instructions
                    .as_mut()
                    .unwrap();
                ed.ahead = Some((3, "Live".into()));
                let mut late = chat("East", "First");
                late.metadata.revision = 2;
                v.sync_instructions("a", &late, "one", w, cx);
                v.chats.insert("a".into(), late);
                assert_eq!(input.read(cx).value(), "Live");
                let state = v.instructions_status(cx);
                assert!(!state.dirty && state.notice.is_none());
                input.update(cx, |s, cx| s.set_value("Next", w, cx));
                assert!(v.instructions_status(cx).can_save);
                v.instructions_action(v.instructions_epoch, Action::Revert, w, cx);
                assert_eq!(input.read(cx).value(), "Live");
                v.sync_instructions("a", &chat("West", "Other"), "one", w, cx);
                assert!(!v.panel_is(Panel::Instructions) && v.instructions_editor().is_none());
            });
        });
    }
}
