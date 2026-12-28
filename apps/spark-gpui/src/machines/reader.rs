//! One checked snapshot at a time. No remote live subscription or profile.
use super::*;
use api::LinkedRead;

pub(super) struct Reader {
    target: Rc<Target>,
    identity: String,
    page: Page,
}

enum Page {
    Checking { _read: Task<()> },
    Failed(String),
    Chats(Vec<Rc<Selection>>),
    Transcript(Box<Reading>),
}

struct Reading {
    selection: Rc<Selection>,
    history: History,
    transcript: Entity<Transcript>,
}

impl Reading {
    fn append(&mut self, batch: Batch, cx: &mut App) -> Result<()> {
        self.selection.verify_page(&batch)?;
        let reset = !self.history.loaded();
        self.history.merge(&self.selection.id, batch, true)?;
        let (turns, segments) = self.history.ordered();
        self.transcript.update(cx, |view, cx| {
            view.set(&turns, &segments, &self.history.workflows, reset, cx)
        });
        Ok(())
    }
}

struct Selection {
    generation: String,
    id: String,
    chat: Chat,
}

impl Selection {
    fn label(&self) -> String {
        format!("{} {}", visible(&self.chat.title), self.detail())
    }

    fn detail(&self) -> String {
        format!(
            "@{} · {}",
            visible(&self.chat.handle),
            visible(&self.chat.project_path)
        )
    }

    fn verify_page(&self, batch: &Batch) -> Result<()> {
        let mut rows = batch.rows.iter().filter(|r| r.kind == "conversation");
        let row = rows.next().ok_or_else(|| anyhow::anyhow!("Missing chat"))?;
        ensure!(
            batch.generation == self.generation
                && rows.next().is_none()
                && row.id == self.id
                && !row.deleted
                && row.payload["project_path"] == self.chat.project_path
                && row.payload["handle"] == self.chat.handle
                && row.payload["created_at"] == self.chat.created_at
        );
        Ok(())
    }
}

fn chats(batch: Batch) -> Result<Vec<Rc<Selection>>> {
    ensure!(!batch.generation.is_empty());
    let mut ids = std::collections::HashSet::new();
    let mut chats = Vec::new();
    for row in batch.rows {
        ensure!(
            row.kind == "conversation"
                && row.id == row.conversation_id
                && !row.deleted
                && !row.id.trim().is_empty()
                && ids.insert(row.id.clone())
        );
        let chat: Chat = serde_json::from_value(row.payload)?;
        chats.push(Rc::new(Selection {
            generation: batch.generation.clone(),
            id: row.id,
            chat,
        }));
    }
    chats.sort_by(|a, b| overview_view::chat_order((&a.id, &a.chat), (&b.id, &b.chat)));
    Ok(chats)
}

fn check_descriptor(data: &Value, expected: &str) -> Result<()> {
    ensure!(
        data["environment_id"] == expected && data["display_name"].is_string(),
        "Could not confirm machine identity. Return and check the saved link."
    );
    // Keep in sync with spark-storage/src/environment.rs (native only).
    ensure!(
        data["protocol_version"] == 3
            && data["ui_api_version"] == 5
            && ["spark_version", "build_id"]
                .iter()
                .all(|k| data[k].as_str().is_some_and(|s| !s.trim().is_empty())),
        "Incompatible Spark versions. Check both machines for updates."
    );
    Ok(())
}

async fn get(request: reqwest::RequestBuilder) -> Result<Value> {
    api::json(request.header("Cache-Control", "no-cache"))
        .await
        .map_err(|e| {
            anyhow::anyhow!(match api::http_error(&e).map(|e| e.status.as_u16()) {
                Some(401 | 403) => "Access denied. Return and check permissions.",
                Some(404) => "Machine or chat unavailable. Return and refresh Machines.",
                Some(409) => "Chat data changed. Retry to reload the list.",
                Some(502) => "Could not confirm the machine. Return and check the saved link.",
                _ => "Could not read chats. Check the connection and retry.",
            })
        })
}

impl Target {
    async fn snapshot(&self, api: &Api, read: LinkedRead<'_>) -> Result<Batch> {
        let Target::Link { server, link } = self else {
            anyhow::bail!("Choose a saved link.")
        };
        self.verify(api).await?;
        check_descriptor(&get(api.environment()).await?, server)?;
        let id = &link.environment_id;
        check_descriptor(
            &get(api.linked_read(id, LinkedRead::Environment)?).await?,
            id,
        )?;
        let request = api
            .linked_read(id, read)
            .map_err(|_| anyhow::anyhow!("Invalid chat ID."))?;
        let data = get(request).await?;
        self.verify(api).await?;
        if let LinkedRead::Transcript { id, .. } = read {
            ensure!(
                data["conversation_id"] == id,
                "Unexpected chat. Retry to reload the list."
            );
        }
        serde_json::from_value(data).map_err(|_| anyhow::anyhow!("Invalid chat snapshot."))
    }
}

impl Spark {
    pub(super) fn switch_machine(
        &mut self,
        target: &Target,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panel_is(Panel::Machines) || self.disconnected || w.has_active_dialog(cx) {
            return;
        }
        let Some(panel) = &mut self.machines else {
            return;
        };
        let Some(row) = panel.listed(target) else {
            return;
        };
        let Target::Link { link, .. } = target else {
            return;
        };
        let identity = format!("ID {} · {}", link.environment_id.escape_default(), row.name);
        panel.projects = None;
        // Suspend local updates until Return. Already submitted writes keep their owner.
        self.live = None;
        self.live_epoch += 1;
        // An outstanding Earlier page can still merge, without starting tool reads.
        self.history_syncing = self.history.loaded();
        self.history.clear_transient();
        self.sync_progress(cx);
        self.read_machine(target.clone(), identity, None, w, cx);
    }

    fn read_machine(
        &mut self,
        target: Target,
        identity: String,
        selection: Option<Rc<Selection>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        // A control belongs to one rendered page. Keep the transcript and
        // its scroll position only when prepending to that same chat.
        let previous = panel.reader.take();
        let reading = selection.map(|selection| match previous.map(|r| r.page) {
            Some(Page::Transcript(chat)) if Rc::ptr_eq(&chat.selection, &selection) => chat,
            _ => Box::new(Reading {
                selection,
                history: History::default(),
                transcript: cx.new(|cx| {
                    let mut view = Transcript::new(cx);
                    view.read_only = true;
                    view
                }),
            }),
        });
        let target = Rc::new(target);
        let api = self.api.clone();
        let request = target.clone();
        let task = cx.spawn(async move |this, cx| {
            let read = match &reading {
                Some(chat) => LinkedRead::Transcript {
                    id: &chat.selection.id,
                    project: &chat.selection.chat.project_path,
                    before: chat.history.before.as_deref(),
                },
                None => LinkedRead::Chats,
            };
            let result = request.snapshot(&api, read).await;
            let _ = this.update(cx, |v, cx| {
                let Some(reader) = v
                    .machines
                    .as_mut()
                    .and_then(|m| m.reader.as_mut())
                    .filter(|r| Rc::ptr_eq(&request, &r.target))
                else {
                    return;
                };
                reader.page = match result {
                    Err(error) => Page::Failed(error.to_string()),
                    Ok(batch) => match reading {
                        Some(mut chat) => match chat.append(batch, cx) {
                            Ok(()) => Page::Transcript(chat),
                            Err(_) => Page::Failed(
                                "Could not verify this chat. Retry to reload the list.".into(),
                            ),
                        },
                        None => chats(batch)
                            .map(Page::Chats)
                            .unwrap_or_else(|_| Page::Failed("Invalid chat list.".into())),
                    },
                };
                cx.notify();
            });
        });
        panel.reader = Some(Reader {
            target,
            identity,
            page: Page::Checking { _read: task },
        });
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    pub(crate) fn machine_reader(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let reader = self.machines.as_ref()?.reader.as_ref()?;
        let colors = ui::colors(cx);
        let open = |selection: Option<Rc<Selection>>| {
            let request = reader.target.clone();
            cx.listener(move |v, _: &(), w, cx| {
                if let Some(active) = v.machines.as_ref().and_then(|m| m.reader.as_ref())
                    && Rc::ptr_eq(&request, &active.target)
                {
                    v.read_machine(
                        (*request).clone(),
                        active.identity.clone(),
                        selection.clone(),
                        w,
                        cx,
                    );
                }
            })
        };
        let list_button = |id: &str, label: &'static str, description: &'static str| {
            colors.action_button(id.into(), label, description, false, false, open(None))
        };
        let mut header = h_flex()
            .w_full()
            .flex_shrink_0()
            .gap_3()
            .child(colors.action_button(
                "return-local".into(),
                "Return",
                "Return to local Machines",
                false,
                false,
                cx.listener(|v, _, w, cx| v.back_from_machines(w, cx)),
            ))
            .child(
                div().flex_1().min_w_0().child(
                    LiveRegion::new(
                        "remote-identity",
                        format!("Read-only snapshot · {}", reader.identity),
                    )
                    .text_sm()
                    .max_h(px(72.))
                    .overflow_hidden()
                    .text_color(colors.accent),
                ),
            );
        let body = match &reader.page {
            Page::Checking { .. } => {
                LiveRegion::new("remote-check", "Checking access… Return to cancel.")
                    .into_any_element()
            }
            Page::Failed(message) => {
                header = header.child(list_button("retry", "Retry", "Retry loading chats"));
                LiveRegion::new("remote-error", message.clone())
                    .text_color(colors.warning)
                    .into_any_element()
            }
            Page::Chats(chats) => {
                header = header.child(list_button("refresh", "Refresh", "Refresh chat list"));
                let mut list = v_flex()
                    .gap_2()
                    .w_full()
                    .max_w(px(760.))
                    .child(LiveRegion::new(
                        "remote-count",
                        format!("Chats · {}", chats.len()),
                    ));
                // ponytail: render the single summary batch like Overview. Virtualize for large lists.
                for (i, chat) in chats.iter().enumerate() {
                    let select = open(Some(chat.clone()));
                    list = list.child(
                        colors.action_card(
                            format!("remote-{i}"),
                            format!("Read {}", chat.label()),
                            false,
                            false,
                            v_flex()
                                .w_full()
                                .gap_1()
                                .child(ui::colored_heading(visible(&chat.chat.title), colors.fg))
                                .child(ui::colored_note(colors.muted, chat.detail())),
                            move |_, w, cx| select(&(), w, cx),
                        ),
                    );
                }
                ui::scroll_box("remote-chats".into(), v_flex().items_center().child(list))
            }
            Page::Transcript(chat) => {
                let Reading {
                    selection: sel,
                    history,
                    transcript,
                } = &**chat;
                header = header.child(list_button("chats", "Chats", "Back to chats"));
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    LiveRegion::new("remote-title", sel.label())
                                        .text_sm()
                                        .truncate(),
                                ),
                            )
                            .when(history.before.is_some(), |row| {
                                row.child(colors.action_button(
                                    "older".into(),
                                    "Earlier",
                                    "Read earlier messages",
                                    false,
                                    false,
                                    open(Some(sel.clone())),
                                ))
                            }),
                    )
                    .child(transcript.clone())
                    .into_any_element()
            }
        };
        Some(
            v_flex()
                .id("machine-reader")
                .track_focus(&self.picker_focus)
                .on_key_down(cx.listener(Self::handle_panel_escape))
                .size_full()
                .gap_3()
                .p_4()
                .child(header)
                .child(body)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_scoped_to_the_local_authenticated_proxy() {
        let api = Api::offline();
        let read = |kind| api.linked_read("west/lab", kind).unwrap().build().unwrap();
        for (kind, path) in [
            (LinkedRead::Environment, "environment"),
            (LinkedRead::Chats, "projects/conversations"),
            (
                LinkedRead::Transcript {
                    id: "a/b?#",
                    project: "/East & West",
                    before: Some("next+"),
                },
                "conversations/a%2Fb%3F%23?project_path=%2FEast+%26+West&before=next%2B",
            ),
        ] {
            let request = read(kind);
            assert_eq!(request.method(), reqwest::Method::GET);
            assert_eq!(
                request.url().as_str(),
                format!(
                    "http://127.0.0.1:0/environments/links/west%2Flab/proxy/workspace/api/{path}"
                )
            );
        }
        for id in [".", "..", "", "a\tb"] {
            assert!(api.linked_read(id, LinkedRead::Chats).is_err());
            assert!(
                api.linked_read(
                    "west",
                    LinkedRead::Transcript {
                        id,
                        project: "/x",
                        before: None
                    }
                )
                .is_err()
            );
        }
    }

    #[test]
    fn requires_an_authenticated_descriptor_for_the_expected_machine_and_client() {
        use spark_storage::environment::{PROTOCOL_VERSION, UI_API_VERSION};
        let data = json!({"environment_id":"west","display_name":"Studio",
            "spark_version":"1","build_id":"current","protocol_version":PROTOCOL_VERSION,"ui_api_version":UI_API_VERSION});
        check_descriptor(&data, "west").unwrap();
        assert!(check_descriptor(&data, "east").is_err());
        for (field, value) in [
            ("protocol_version", json!(0)),
            ("ui_api_version", json!(1)),
            ("build_id", Value::Null),
            ("display_name", json!(42)),
            ("spark_version", json!("")),
        ] {
            let mut other = data.clone();
            other[field] = value;
            assert!(check_descriptor(&other, "west").is_err(), "{field}");
        }
    }

    #[test]
    fn same_chat_id_is_insufficient_after_a_reset_or_replacement() {
        let data = json!({"generation":"db","rows":[{
            "kind":"conversation","id":"a","conversation_id":"a","revision":"1","deleted":false,
            "payload":{"title":"Map","scope":"workspace","project_path":"/Atlas","created_at":"today",
                "updated_at":"today","handle":"hill","preview":"","running":false,"needs_attention":false,"metadata":{}}
        }]});
        let row = &data["rows"][0];
        let list =
            |rows| chats(serde_json::from_value(json!({"generation":"db","rows":rows})).unwrap());
        assert!(list(json!([row, row])).is_err());
        for (field, invalid) in [
            ("deleted", json!(true)),
            ("id", json!("")),
            ("conversation_id", json!("other")),
            ("kind", json!("turn")),
            ("payload", Value::Null),
        ] {
            let mut invalid_row = row.clone();
            invalid_row[field] = invalid;
            assert!(list(json!([invalid_row])).is_err(), "{field}");
        }
        let selected = list(json!([row])).unwrap().pop().unwrap();
        let check = |data| selected.verify_page(&serde_json::from_value(data).unwrap());
        check(data.clone()).unwrap();
        for rows in [json!([]), json!([row, row])] {
            assert!(check(json!({"generation":"db","rows":rows})).is_err());
        }
        for field in [
            "/generation",
            "/rows/0/id",
            "/rows/0/payload/handle",
            "/rows/0/payload/created_at",
            "/rows/0/payload/project_path",
        ] {
            let mut other = data.clone();
            *other.pointer_mut(field).unwrap() = json!("changed");
            assert!(check(other).is_err(), "{field}");
        }
    }
}
