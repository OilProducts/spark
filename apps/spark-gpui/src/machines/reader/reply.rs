//! A remote draft belongs to one pairing and one existing chat, independent of navigation.
use super::*;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Destination {
    server: String,
    machine: String,
    link_revision: String,
    generation: String,
    id: String,
    project: String,
    handle: String,
    created_at: String,
}

impl Destination {
    fn new(target: &Target, sel: &Selection) -> Option<Self> {
        let Target::Link { server, link } = target else {
            return None;
        };
        let revision = link.link_revision.as_ref()?;
        let chat = &sel.chat;
        if chat.scope != "workspace"
            || [revision, &chat.project_path, &chat.handle, &chat.created_at]
                .iter()
                .any(|s| s.trim().is_empty())
        {
            return None;
        }
        Some(Self {
            server: server.clone(),
            machine: link.environment_id.clone(),
            link_revision: revision.clone(),
            generation: sel.generation.clone(),
            id: sel.id.clone(),
            project: chat.project_path.clone(),
            handle: chat.handle.clone(),
            created_at: chat.created_at.clone(),
        })
    }

    fn request(&self, api: &Api, message: &str, client: &str) -> Result<reqwest::RequestBuilder> {
        api.linked_turn(
            &self.machine,
            &self.id,
            &self.link_revision,
            json!({
                "environment_id": self.machine,
                "generation": self.generation,
                "project_path": self.project,
                "handle": self.handle,
                "created_at": self.created_at,
                "message": message,
                "client_turn_id": client
            }),
        )
    }
}

#[derive(Default)]
pub(crate) struct LinkedDrafts(HashMap<Destination, Reply>);

struct Reply {
    input: Entity<TextareaState>,
    pending: Option<Task<()>>,
    retry: Option<(String, String)>,
    error: Option<&'static str>,
}

impl LinkedDrafts {
    pub(super) fn open(
        &mut self,
        target: &Target,
        sel: &Selection,
        w: &mut Window,
        cx: &mut Context<Spark>,
    ) -> Option<Destination> {
        let key = Destination::new(target, sel)?;
        self.0
            .retain(|_, d| d.pending.is_some() || d.input.read(cx).text().len() != 0);
        self.0.entry(key.clone()).or_insert_with(|| {
            let input = cx.new(|cx| {
                TextareaState::new(w, cx)
                    .placeholder("Message this remote chat")
                    .auto_grow(2, 3)
                    .submit_on_enter(true)
            });
            cx.subscribe_in(&input, w, |v, input, event, w, cx| match event {
                InputEvent::PressEnter { shift: true, .. } => v.keys.hold("enter", cx),
                InputEvent::PressEnter { shift: false, .. } if v.keys.first_enter(cx) => {
                    v.send_linked(input, w, cx)
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            })
            .detach();
            Reply {
                input,
                pending: None,
                retry: None,
                error: None,
            }
        });
        Some(key)
    }
}

fn message(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

impl Reply {
    fn can_send(&self, live: bool, message: &str, cx: &App) -> bool {
        live && self.pending.is_none()
            && !self.input.read(cx).is_composing()
            && !message.is_empty()
            && !message.starts_with('/')
    }

    fn attempt(&self, message: &str) -> String {
        self.retry
            .as_ref()
            .filter(|(prior, _)| prior == message)
            .map(|(_, client)| client.clone())
            .unwrap_or_else(client_turn_id)
    }

    fn finish(
        &mut self,
        result: Result<Value>,
        key: &Destination,
        text: &str,
        w: &mut Window,
        cx: &mut App,
    ) {
        self.pending = None;
        self.error = match result {
            Ok(ack)
                if ack["generation"] == key.generation
                    && self
                        .retry
                        .as_ref()
                        .is_some_and(|(_, id)| ack["client_turn_id"] == *id) =>
            {
                self.retry = None;
                if self.input.read(cx).value() == text {
                    self.input
                        .update(cx, |input, cx| input.set_value("", w, cx));
                }
                None
            }
            Err(e)
                if api::http_error(&e).is_some_and(|e| {
                    matches!(e.status.as_u16(), 400 | 401 | 403 | 404 | 409 | 413 | 422)
                }) =>
            {
                Some("Send rejected. Check the saved link, chat and message.")
            }
            _ => Some(mode::UNCONFIRMED),
        };
    }
}

impl Spark {
    fn send_linked(
        &mut self,
        input: &Entity<TextareaState>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Reader {
            page: Page::Transcript(chat),
            ..
        }) = self.machines.as_ref().and_then(|p| p.reader.as_ref())
        else {
            return;
        };
        let Some(key) = chat.destination.clone() else {
            return;
        };
        let Some(draft) = self.linked_drafts.0.get_mut(&key) else {
            return;
        };
        let text = input.read(cx).value();
        let message = message(&text);
        if &draft.input != input
            || !draft.can_send(chat.caught_up, message, cx)
            || w.has_active_dialog(cx)
        {
            return;
        }
        let client = draft.attempt(message);
        let Ok(request) = key.request(&self.api, message, &client) else {
            draft.error = Some("Invalid destination. Check the saved machine.");
            cx.notify();
            return;
        };
        draft.error = None;
        draft.retry = Some((message.into(), client));
        draft.pending = Some(cx.spawn_in(w, async move |this, cx| {
            let result = api::json(request).await;
            let _ = this.update_in(cx, |v, w, cx| {
                let Some(draft) = v.linked_drafts.0.get_mut(&key) else {
                    return;
                };
                draft.finish(result, &key, &text, w, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    // A read-only transcript also owns the live region, even without an input.
    #[cfg(target_family = "wasm")]
    pub(crate) fn reader_editor(&self) -> Option<(String, Option<&Entity<TextareaState>>)> {
        let reader = self.machines.as_ref()?.reader.as_ref()?;
        let Page::Transcript(chat) = &reader.page else {
            return None;
        };
        let input = chat
            .destination
            .as_ref()
            .and_then(|key| self.linked_drafts.0.get(key))
            .map(|draft| &draft.input);
        Some((
            format!("Message {} on {}", chat.label, reader.identity),
            input,
        ))
    }

    pub(super) fn linked_composer(
        &self,
        reader: &Reader,
        chat: &Reading,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let Some(draft) = chat
            .destination
            .as_ref()
            .and_then(|key| self.linked_drafts.0.get(key))
        else {
            return LiveRegion::new(
                "remote-read-only",
                "Read-only · Sending requires a workspace chat and compatible servers.",
            )
            .text_xs()
            .text_color(colors.muted)
            .into_any_element();
        };
        let input = draft.input.clone();
        let pending = draft.pending.is_some();
        let who = format!("{} on {}", chat.selection.detail(), reader.identity);
        let text = input.read(cx).value();
        let message = message(&text);
        let hint = if message.starts_with('/') {
            Some("Only plain text is supported. Remove the leading slash to send.")
        } else {
            draft.error
        };
        v_flex()
            .flex_shrink_0()
            .gap_1()
            .when_some(hint, |row, hint| {
                row.child(
                    LiveRegion::new("remote-send-status", hint)
                        .text_xs()
                        .text_color(colors.warning),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Textarea::new(&input)
                                .aria_label(format!("Message {who}"))
                                .readonly(pending),
                        ),
                    )
                    .child(colors.action_button(
                        "remote-send".into(),
                        if pending { "Sending…" } else { "Send" },
                        format!("Send to {who}"),
                        true,
                        !draft.can_send(chat.caught_up, message, cx),
                        cx.listener(move |v, _, w, cx| v.send_linked(&input, w, cx)),
                    )),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(revision: Option<&str>) -> Target {
        links(json!({"environment_id":"home","links":[{
            "environment_id":"west/lab","label":"Studio","origin":"https://example.test",
            "created_at":"2026-05-20T09:10:00Z", "link_revision":revision
        }]}))
        .unwrap()
        .pop()
        .unwrap()
        .target
        .unwrap()
    }

    fn selection() -> Selection {
        Selection {
            generation: "db".into(),
            id: "a/b?#".into(),
            chat: Chat {
                scope: "workspace".into(),
                project_path: "/Atlas".into(),
                handle: "print-room".into(),
                created_at: "today".into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn sends_only_to_the_selected_existing_chat_through_the_local_proxy() {
        let mut chat = selection();
        assert!(Destination::new(&target(None), &chat).is_none());
        let link = target(Some("pair"));
        let key = Destination::new(&link, &chat).unwrap();
        let request = key
            .request(&Api::offline(), "Hello", "turn-1")
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(
            request.url().as_str(),
            "http://127.0.0.1:0/environments/links/west%2Flab/proxy/workspace/api/conversations/a%2Fb%3F%23/turns/existing"
        );
        assert_eq!(request.headers()["x-spark-link-revision"], "pair");
        let body: Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"environment_id":"west/lab","generation":"db","project_path":"/Atlas",
            "handle":"print-room","created_at":"today","message":"Hello","client_turn_id":"turn-1"})
        );
        chat.chat.scope.clear();
        assert!(Destination::new(&link, &chat).is_none());
    }

    #[gpui::test]
    fn only_the_confirmed_remote_draft_clears(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                let drafts = &mut v.linked_drafts;
                let mut chat = selection();
                let link = target(Some("pair"));
                let key = drafts.open(&link, &chat, w, cx).unwrap();
                let input = drafts.0[&key].input.clone();
                input.update(cx, |i, cx| i.set_value("Hello", w, cx));
                let new = drafts.open(&target(Some("new")), &chat, w, cx).unwrap();
                assert!(drafts.0[&new].input.read(cx).value().is_empty());
                drafts.0.get_mut(&new).unwrap().pending = Some(Task::ready(()));
                chat.generation = "other".into();
                let other = drafts.open(&link, &chat, w, cx).unwrap();
                assert!(drafts.0[&new].pending.is_some());
                drafts.0[&other]
                    .input
                    .update(cx, |i, cx| i.set_value("Separate", w, cx));

                let d = drafts.0.get_mut(&key).unwrap();
                assert!(!d.can_send(false, "Hello", cx));
                assert!(!d.can_send(true, message(" \u{feff} /compact"), cx));
                assert!(d.can_send(true, "Hello", cx));
                d.retry = Some(("Hello".into(), "first".into()));
                for (db, id) in [("other", "first"), ("db", "different")] {
                    d.finish(
                        Ok(json!({"generation":db,"client_turn_id":id})),
                        &key,
                        "Hello",
                        w,
                        cx,
                    );
                    assert_eq!(d.error, Some(mode::UNCONFIRMED));
                    assert_eq!(input.read(cx).value(), "Hello");
                    assert_eq!(d.attempt("Hello"), "first");
                    assert_ne!(d.attempt("Changed"), "first");
                }
                for (code, expected) in [
                    (
                        409,
                        "Send rejected. Check the saved link, chat and message.",
                    ),
                    (503, mode::UNCONFIRMED),
                ] {
                    let error = api::HttpError {
                        status: reqwest::StatusCode::from_u16(code).unwrap(),
                        detail: "private error detail".into(),
                    };
                    d.finish(Err(error.into()), &key, "Hello", w, cx);
                    assert_eq!(d.error, Some(expected));
                    assert_eq!(d.attempt("Hello"), "first");
                    assert_eq!(input.read(cx).value(), "Hello");
                }
                let ack = |id| Ok(json!({"generation":"db","client_turn_id":id}));
                input.update(cx, |i, cx| i.set_value("Edited", w, cx));
                d.finish(ack("first"), &key, "Hello", w, cx);
                assert_eq!(input.read(cx).value(), "Edited");
                assert!(d.retry.is_none());
                d.retry = Some(("Edited".into(), "second".into()));
                d.finish(ack("second"), &key, "Edited", w, cx);
                assert!(input.read(cx).value().is_empty());
                assert!(d.error.is_none() && d.retry.is_none());
                assert_eq!(drafts.0[&other].input.read(cx).value(), "Separate");
            });
        });
    }
}
