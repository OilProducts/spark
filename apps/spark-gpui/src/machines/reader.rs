//! One saved machine. Older servers retain the chat reader.
use super::*;
use api::LinkedRead;
use transcript::PeerChat;

impl gpui::EventEmitter<PeerChat> for Spark {}

impl PeerChat {
    pub(crate) fn matches(&self, chat: &Chat) -> bool {
        chat.local()
            && chat.project_path == self.path
            && self
                .handle
                .as_ref()
                .is_none_or(|handle| chat.handle == *handle)
    }
}

mod reply;
pub(crate) use reply::LinkedDrafts;

pub(super) struct Reader {
    target: Rc<Target>,
    identity: String,
    page: Page,
}

enum Access {
    ReadOnly,
    Text,
    Workspace(Api),
}

enum Page {
    Workspace(Entity<Spark>),
    Checking { _read: Task<()>, chat: bool },
    Failed(String),
    Chats(Vec<Rc<Selection>>),
    Transcript(Box<Reading>),
}

struct Reading {
    selection: Rc<Selection>,
    label: String,
    history: History,
    transcript: Entity<Transcript>,
    _live: Task<()>,
    earlier: Option<Task<()>>,
    caught_up: bool,
    destination: Option<reply::Destination>,
}

const UNVERIFIED: &str = "Could not verify this chat. Retry to reload the list.";
const CLOSED: &str = "Live connection lost. Check access and retry.";

impl Reading {
    fn open(
        selection: Rc<Selection>,
        batch: Batch,
        target: Rc<Target>,
        api: Api,
        cx: &mut Context<Spark>,
    ) -> Result<Box<Self>> {
        let label = selection.verified_label(&batch)?;
        let revision = batch.watermark.parse()?;
        let mut history = History::default();
        history.merge(&selection.id, batch, true)?;
        history.cursor_revision = Some(revision);
        let follow = selection.clone();
        let chat = Box::new(Self {
            selection,
            label,
            history,
            transcript: cx.new(|cx| {
                let mut view = Transcript::new(cx);
                view.read_only = true;
                view
            }),
            caught_up: false,
            destination: None,
            earlier: None,
            _live: cx.spawn(async move |this, cx| {
                let message = target
                    .follow(&api, &follow, revision, |frame| {
                        this.update(cx, |v, cx| {
                            let Some(Page::Transcript(chat)) = v.reader_page(&target) else {
                                anyhow::bail!("Reader closed");
                            };
                            chat.receive(frame, cx)
                        })?
                    })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    if let Some(page @ Page::Transcript(_)) = v.reader_page(&target) {
                        *page = Page::Failed(message.into());
                        cx.notify();
                    }
                });
            }),
        });
        chat.show(true, cx);
        Ok(chat)
    }

    fn prepend(&mut self, batch: Batch, cx: &mut App) -> Result<()> {
        self.selection.verified_label(&batch)?;
        // Earlier pages can race live changes. Only the stream updates
        // the label and advances the live cursor after opening.
        self.history.merge(&self.selection.id, batch, true)?;
        self.show(false, cx);
        Ok(())
    }

    fn receive(&mut self, mut frame: Value, cx: &mut Context<Spark>) -> Result<()> {
        let sel = &self.selection;
        ensure!(
            frame["resource"]["kind"] == "conversation"
                && frame["resource"]["id"] == sel.id
                && frame["project_path"] == sel.chat.project_path
        );
        let payload = frame["payload"].take();
        match frame["type"].as_str() {
            Some("conversation.changes") => {
                let from: u64 = payload["from_revision"]
                    .as_str()
                    .unwrap_or_default()
                    .parse()?;
                let batch: Batch = serde_json::from_value(payload)?;
                let watermark = batch.watermark.parse()?;
                ensure!(self.history.cursor_revision == Some(from) && watermark >= from);
                for row in &batch.rows {
                    let revision: u64 = row.revision.parse()?;
                    ensure!(revision > from && revision <= watermark);
                }
                let label = if batch.rows.iter().any(|r| r.kind == "conversation") {
                    Some(sel.verified_label(&batch)?)
                } else {
                    None
                };
                let changed = !batch.rows.is_empty();
                self.history.merge(&sel.id, batch, false)?;
                self.history.cursor_revision = Some(watermark);
                let mut notify = !self.caught_up;
                self.caught_up = true;
                if let Some(label) = label {
                    notify |= self.label != label;
                    self.label = label;
                }
                if notify {
                    cx.notify();
                }
                if changed {
                    self.show(false, cx);
                }
            }
            Some("conversation.stream_delta") => {
                ensure!(
                    self.caught_up
                        && payload["conversation_id"] == sel.id
                        && frame["cursor"]["kind"] == "conversation_stream_sequence"
                        && payload["stream_sequence"].is_u64()
                        && frame["cursor"]["value"] == payload["stream_sequence"]
                );
                if let Some(segment) = self.history.delta(&payload)
                    && !self
                        .transcript
                        .update(cx, |t, cx| t.update_stream(segment, cx))
                {
                    self.show(false, cx);
                }
            }
            _ => anyhow::bail!("Unexpected live event or reset"),
        }
        Ok(())
    }

    fn show(&self, reset: bool, cx: &mut App) {
        let (turns, segments) = self.history.ordered();
        self.transcript.update(cx, |view, cx| {
            view.set(&turns, &segments, &self.history.workflows, reset, cx)
        });
    }
}

struct Selection {
    generation: String,
    id: String,
    chat: Chat,
}

impl Selection {
    fn label(&self, title: &str) -> String {
        format!("{} {}", visible(title), self.detail())
    }

    fn detail(&self) -> String {
        format!(
            "@{} · {}",
            visible(&self.chat.handle),
            visible(&self.chat.project_path)
        )
    }

    fn verified_label(&self, batch: &Batch) -> Result<String> {
        let mut rows = batch.rows.iter().filter(|r| r.kind == "conversation");
        let row = rows.next().ok_or_else(|| anyhow::anyhow!("Missing chat"))?;
        ensure!(
            batch.generation == self.generation
                && rows.next().is_none()
                && row.id == self.id
                && row.conversation_id == self.id
                && !row.deleted
                && row.payload["project_path"] == self.chat.project_path
                && row.payload["handle"] == self.chat.handle
                && row.payload["created_at"] == self.chat.created_at
        );
        let title = row.payload["title"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Missing chat title"))?;
        Ok(self.label(title))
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

pub(super) fn check_descriptor(data: &Value, expected: &str) -> Result<()> {
    ensure!(
        data["environment_id"] == expected && data["display_name"].is_string(),
        "Could not confirm machine identity. Return and check the saved link."
    );
    ensure!(
        api::compatible(data)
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
    async fn follow(
        &self,
        api: &Api,
        sel: &Selection,
        revision: u64,
        mut apply: impl FnMut(Value) -> Result<()>,
    ) -> &'static str {
        let Target::Link { link, .. } = self else {
            return UNVERIFIED;
        };
        let read = LinkedRead::Live {
            id: &sel.id,
            project: &sel.chat.project_path,
            generation: &sel.generation,
            revision,
        };
        let Ok(request) = api.linked_read(link, read) else {
            return UNVERIFIED;
        };
        let Ok(response) = request.header("Cache-Control", "no-cache").send().await else {
            return CLOSED;
        };
        match response.status().as_u16() {
            200 => (),
            401 | 403 => return "Access denied. Return and check permissions.",
            404 => return "Machine or chat unavailable. Return and refresh Machines.",
            502 => return "Could not confirm the machine. Return and check the saved link.",
            _ => return CLOSED,
        }
        // The snapshot just checked the saved link. The proxy can repair
        // it during connection, so check again before applying any events.
        if self.verify(api).await.is_err() {
            return "Could not verify the saved link. Return and check Machines.";
        }
        let mut message = CLOSED;
        let _ = api::read_events(response, |frame| {
            apply(frame).inspect_err(|_| message = UNVERIFIED)
        })
        .await;
        message
    }

    async fn snapshot(&self, api: &Api, read: LinkedRead<'_>) -> Result<(Batch, Access)> {
        let Target::Link { server, link } = self else {
            anyhow::bail!("Choose a saved link.")
        };
        self.verify(api).await?;
        let home = get(api.environment()).await?;
        check_descriptor(&home, server)?;
        let remote = get(api.linked_read(link, LinkedRead::Environment)?).await?;
        check_descriptor(&remote, &link.environment_id)?;
        let request = api
            .linked_read(link, read)
            .map_err(|_| anyhow::anyhow!("Invalid chat ID."))?;
        let data = get(request).await?;
        self.verify(api).await?;
        if let LinkedRead::Transcript { id, .. } = read {
            ensure!(
                data["conversation_id"] == id,
                "Unexpected chat. Retry to reload the list."
            );
        }
        let batch: Batch =
            serde_json::from_value(data).map_err(|_| anyhow::anyhow!("Invalid chat snapshot."))?;
        let access = if matches!(read, LinkedRead::Chats)
            && home["linked_workspace"] == true
            && remote["linked_workspace"] == true
            && link
                .link_revision
                .as_ref()
                .is_some_and(|r| !r.trim().is_empty())
        {
            Access::Workspace(
                api.workspace(link, batch.generation.clone())
                    .map_err(|_| anyhow::anyhow!("Invalid remote workspace."))?,
            )
        } else if remote["existing_chat_turns"] == true {
            Access::Text
        } else {
            Access::ReadOnly
        };
        Ok((batch, access))
    }
}

impl Spark {
    // Only home resolves links, including when the message is in a paired
    // workspace. Replacing the panel drops any unfinished lookup.
    pub(crate) fn follow_peer(&mut self, peer: PeerChat, w: &mut Window, cx: &mut Context<Self>) {
        if self.api.remote.is_some() || w.has_active_dialog(cx) {
            return;
        }
        if matches!(self.machine_change, Some(Change::Pending(_))) {
            return Self::peer_unavailable(w, cx);
        }
        let Some(machine) = peer.machine.clone() else {
            return;
        };
        let from_remote = if let Some(active) = self.mounted_workspace() {
            active.update(cx, |v, cx| v.suspend(cx));
            true
        } else {
            self.suspend(cx);
            false
        };
        let lookup = self.api.environment_links();
        let opening = cx.spawn_in(w, async move |this, cx| {
            let links = get(lookup).await.and_then(link_snapshot);
            let _ = this.update_in(cx, |v, w, cx| {
                if let Ok(snapshot) = links {
                    if from_remote && snapshot.server.as_ref() == Some(&machine) {
                        v.machines = None;
                        v.resume_peer(peer, w, cx);
                        return;
                    }
                    for row in snapshot.rows {
                        if let Some(Target::Link { server, link }) = row.target
                            && link.environment_id == machine
                        {
                            let target = Target::Link { server, link };
                            let identity =
                                format!("ID {} · {}", machine.escape_default(), row.name);
                            v.read_machine(target, identity, None, Some(peer), w, cx);
                            return;
                        }
                    }
                }
                v.back_from_machines(w, cx);
                Self::peer_unavailable(w, cx);
            });
        });
        self.machines = Some(Machines {
            opening_peer: Some(opening),
            ..Default::default()
        });
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    fn resume_peer(&mut self, peer: PeerChat, w: &mut Window, cx: &mut Context<Self>) {
        self.leave_overlays(cx);
        self.page = BasePage::Overview;
        if self.suspended {
            self.resume_workspace(cx);
        }
        // Wait for this machine's fresh summaries, even if its old sidebar
        // still has a chat with the same ID.
        self.peer_on_resume = Some(peer);
        self.picker_focus.focus(w, cx);
    }

    fn switch_from_bar(&mut self, target: Option<&Target>, w: &mut Window, cx: &mut Context<Self>) {
        if self.api.remote.is_some() || w.has_active_dialog(cx) {
            return;
        }
        let Some(target) = target else {
            if self.suspended {
                if let Some(peer) = self.mounted_workspace() {
                    peer.update(cx, |v, cx| v.suspend(cx));
                }
                self.machines = None;
                self.resume_workspace(cx);
                self.return_from_panel(w, cx);
            }
            return;
        };
        if self.disconnected
            || matches!(self.machine_change, Some(Change::Pending(_)))
            || !self
                .switcher
                .links
                .as_ref()
                .is_some_and(|s| s.rows.iter().any(|r| r.target.as_ref() == Some(target)))
        {
            return;
        }
        if let Some(active) = self.mounted_workspace() {
            active.update(cx, |v, cx| v.suspend(cx));
        } else if !self.suspended {
            self.leave_overlays(cx);
            self.suspend(cx);
        }
        self.machines = Some(Machines::default());
        self.open_saved(target, w, cx);
    }

    fn open_saved(&mut self, target: &Target, w: &mut Window, cx: &mut Context<Self>) {
        let Target::Link { link, .. } = target else {
            return;
        };
        let identity = format!(
            "ID {} · {}",
            link.environment_id.escape_default(),
            link_name(&link.label)
        );
        self.read_machine(target.clone(), identity, None, None, w, cx);
    }

    pub(crate) fn machine_name(&self) -> String {
        if let Some(name) = &self.api.linked_label {
            return name.clone();
        }
        let local = self.switcher.links.as_ref().and_then(|s| s.server.as_ref());
        self.switcher
            .local
            .as_ref()
            .filter(|(id, _)| Some(id) == local)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| local.map_or("This computer".into(), |id| visible(id)))
    }

    pub(crate) fn machine_switcher(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.api.remote.is_none()
            && !self.suspended
            && self
                .switcher
                .links
                .as_ref()
                .is_none_or(|s| s.rows.is_empty())
        {
            return None;
        }
        // Even a mounted peer only switches among the home server's saved links.
        let home = self
            .sidebar
            .home
            .as_ref()
            .and_then(|h| h.upgrade())
            .unwrap_or_else(|| cx.entity());
        let reader = self.machines.as_ref().and_then(|m| m.reader.as_ref());
        let name = match reader.map(|r| r.target.as_ref()) {
            Some(Target::Link { link, .. }) => link_name(&link.label),
            _ => self.machine_name(),
        };
        let linked = self.api.remote.is_some() || reader.is_some();
        let label = if linked {
            format!("Switch machine · {name} · linked")
        } else {
            format!("Switch machine · {name} · local")
        };
        let c = ui::colors(cx);
        let teal = workspace_bar::teal(cx);
        let toggle = cx.listener(|v, _: &(), _, cx| {
            v.switcher.open = !v.switcher.open;
            cx.notify();
        });
        let trigger = gpui_base::Button::new("machine-switcher")
            .debug_selector(|| "machine-switcher".into())
            .cursor_pointer()
            .text_sm()
            .text_color(c.fg)
            .rounded_md()
            .gap_1()
            .hover(|b| b.bg(c.hover))
            .focus_visible(|b| b.border_color(c.accent))
            .h(px(28.))
            .min_w_0()
            .max_w_full()
            .px_2()
            .border_1()
            .border_color(c.border)
            .when(linked, |b| {
                b.bg(teal.opacity(0.1))
                    .border_color(teal.opacity(0.5))
                    .text_color(teal)
            })
            .on_a11y_action(gpui::AccessibleAction::Click, move |_, w, cx| {
                toggle(&(), w, cx)
            })
            .child(workspace_bar::icon("M2 4h20v13H2z M12 17v4 M8 21h8"))
            .child(div().min_w_0().max_w(px(154.)).truncate().child(name))
            .child("⌄")
            .map(|b| ui::base_button(b, label));
        let view = cx.entity();
        Some(
            gpui_base::Popover::new("machine-menu")
                .min_w_0()
                .max_w_full()
                .open(self.switcher.open)
                .on_open_change(cx.listener(|v, open, _, cx| {
                    v.switcher.open = *open;
                    cx.notify();
                }))
                .offset(px(6.))
                .trigger_with(move |open, _, _| trigger.aria_expanded(open).into_any_element())
                .content(move |_, w, cx| view.read(cx).machine_choices(home.clone(), w, cx))
                .into_any_element(),
        )
    }

    fn machine_choices(
        &self,
        home: Entity<Self>,
        w: &Window,
        cx: &Context<gpui_base::PopoverState>,
    ) -> impl IntoElement + use<> {
        let c = ui::colors(cx);
        let owner = home.read(cx);
        let rows = owner
            .switcher
            .links
            .as_ref()
            .map_or(&[][..], |s| s.rows.as_slice());
        let reader = owner.machines.as_ref().and_then(|m| m.reader.as_ref());
        let switch = |target: Option<Target>| {
            let home = home.clone();
            cx.listener(move |menu, _, w, cx| {
                menu.dismiss(w, cx);
                home.update(cx, |v, cx| v.switch_from_bar(target.as_ref(), w, cx));
            })
        };
        let local = format!("Local · {}", owner.machine_name());
        let mut menu = v_flex()
            .id("machine-choices")
            .debug_selector(|| "machine-choices".into())
            .w(px(310.))
            .max_h(w.viewport_size().height - px(56.))
            .overflow_y_scroll()
            .gap_1()
            .p_2()
            .rounded_lg()
            .shadow_lg()
            .bg(c.composer)
            .border_1()
            .border_color(c.border)
            .child(c.choice_button(
                "machine-local".into(),
                local.clone(),
                local,
                !owner.suspended,
                !owner.suspended,
                switch(None),
            ));
        for (i, row) in rows.iter().enumerate() {
            let Some(target @ Target::Link { link, .. }) = &row.target else {
                menu = menu.child(ui::colored_note(
                    c.muted,
                    format!("Unavailable · {}", row.name),
                ));
                continue;
            };
            let status = reader
                .filter(|r| r.target.as_ref() == target)
                .map(|r| match r.page {
                    Page::Checking { .. } => "Checking",
                    Page::Failed(_) => "Unavailable",
                    Page::Workspace(_) if self.disconnected => "Disconnected",
                    _ => "Active",
                });
            let state = status.unwrap_or_else(|| self.graph.link_status(&link.environment_id));
            let label = format!("{state} · {}", row.name);
            let name = format!("{label} · ID {}", link.environment_id.escape_default());
            let duplicate = rows
                .iter()
                .any(|other| other.name == row.name && other.target != row.target);
            let disabled = status.is_some()
                || owner.disconnected
                || matches!(owner.machine_change, Some(Change::Pending(_)));
            menu = menu.child(c.choice_button(
                format!("machine-link-{i}"),
                if duplicate { name.clone() } else { label },
                name,
                status.is_some(),
                disabled,
                switch(Some(target.clone())),
            ));
        }
        menu.child(
            Button::new("manage-machines")
                .small()
                .ghost()
                .label("Manage machines…")
                .disabled(owner.disconnected)
                .on_click(cx.listener(move |menu, _, w, cx| {
                    menu.dismiss(w, cx);
                    home.update(cx, |v, cx| {
                        v.switch_from_bar(None, w, cx);
                        v.open_settings(w, cx);
                        v.open_machines(w, cx);
                    });
                })),
        )
    }

    pub(super) fn switch_machine(
        &mut self,
        target: &Target,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.api.remote.is_some()
            || !self.panel_is(Panel::Machines)
            || self.disconnected
            || w.has_active_dialog(cx)
        {
            return;
        }
        let Some(panel) = &mut self.machines else {
            return;
        };
        if !matches!(target, Target::Link { .. }) || panel.listed(target).is_none() {
            return;
        }
        panel.projects = None;
        panel.invite = None;
        panel.manual = None;
        self.suspend(cx);
        self.open_saved(target, w, cx);
    }

    pub(crate) fn mounted_workspace(&self) -> Option<&Entity<Spark>> {
        match &self.machines.as_ref()?.reader.as_ref()?.page {
            Page::Workspace(peer) => Some(peer),
            _ => None,
        }
    }

    pub(crate) fn suspend(&mut self, cx: &mut Context<Self>) {
        self.peer_on_resume = None;
        #[cfg(all(not(target_family = "wasm"), feature = "dictation"))]
        self.dictation.leave_draft();
        self.close_chat_picker(cx);
        self.switcher.open = false;
        self.suspended = true;
        self.live = None;
        self.live_epoch += 1;
        // An outstanding Earlier page can still merge, without starting tool reads.
        self.history_syncing = self.history.loaded();
        self.history.clear_transient();
        self.sync_progress(cx);
        if self.api.remote.is_some() {
            self.keys = Default::default();
            self.auth = None;
            self.machines = None;
        }
        self.clear_previews(cx);
        cx.notify();
    }

    pub(super) fn resume_workspace(&mut self, cx: &mut Context<Self>) {
        self.suspended = false;
        if self.disconnected {
            return self.connect(cx);
        }
        // Resume in place so a long transcript keeps all its loaded pages.
        let cursor = self
            .resumable_history()
            .map(|(_, identity, revision)| (identity.generation, revision));
        if cursor.is_none() {
            self.reset_chat_state(cx);
        }
        self.open_live(cursor, cx);
        cx.notify();
    }

    fn read_machine(
        &mut self,
        target: Target,
        identity: String,
        selection: Option<Rc<Selection>>,
        peer_chat: Option<PeerChat>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &mut self.machines else {
            return;
        };
        panel.opening_peer = None;
        let chat = selection.is_some();
        let target = Rc::new(target);
        let api = self.api.clone();
        let request = target.clone();
        let task = cx.spawn_in(w, async move |this, cx| {
            let read = match &selection {
                Some(sel) => LinkedRead::Transcript {
                    id: &sel.id,
                    project: &sel.chat.project_path,
                    before: None,
                },
                None => LinkedRead::Chats,
            };
            let result = request.snapshot(&api, read).await;
            let _ = this.update_in(cx, |v, w, cx| {
                let Some(reader) = v
                    .machines
                    .as_mut()
                    .and_then(|p| p.reader.as_mut())
                    .filter(|r| Rc::ptr_eq(&request, &r.target))
                else {
                    return;
                };
                reader.page = match result {
                    Err(error) => Page::Failed(error.to_string()),
                    Ok((_, Access::Workspace(api))) => {
                        let key = api.remote.clone().unwrap();
                        let peer = v.workspaces.entry(key).or_insert_with(|| {
                            let home = cx.weak_entity();
                            let workspace = cx.new(|cx| {
                                let mut peer = Spark::new(api, w, cx);
                                peer.sidebar.home = Some(home);
                                peer.graph.home = Some(v.api.clone());
                                peer
                            });
                            cx.subscribe_in(
                                &workspace,
                                w,
                                |home, source, chat: &PeerChat, w, cx| {
                                    if home.mounted_workspace() == Some(source) {
                                        home.follow_peer(chat.clone(), w, cx);
                                    }
                                },
                            )
                            .detach();
                            workspace
                        });
                        peer.update(cx, |peer, cx| {
                            if let Some(chat) = peer_chat {
                                peer.resume_peer(chat, w, cx);
                            } else if peer.suspended {
                                peer.resume_workspace(cx);
                            }
                            peer.picker_focus.focus(w, cx);
                        });
                        Page::Workspace(peer.clone())
                    }
                    Ok((batch, _)) if peer_chat.is_some() => {
                        // Older servers still use the list's verified selection.
                        let peer = peer_chat.unwrap();
                        let selected = chats(batch).ok().and_then(|list| {
                            list.into_iter()
                                .find(|s| s.id == peer.id && peer.matches(&s.chat))
                        });
                        if let Some(sel) = selected {
                            let name = reader.identity.clone();
                            return v.read_machine(
                                (*request).clone(),
                                name,
                                Some(sel),
                                None,
                                w,
                                cx,
                            );
                        }
                        Page::Failed("Peer chat unavailable.".into())
                    }
                    Ok((batch, access)) => match selection {
                        Some(sel) => Reading::open(sel, batch, request, api, cx)
                            .map(|mut chat| {
                                if matches!(access, Access::Text) {
                                    chat.destination = v.linked_drafts.open(
                                        &reader.target,
                                        &chat.selection,
                                        w,
                                        cx,
                                    );
                                }
                                Page::Transcript(chat)
                            })
                            .unwrap_or_else(|_| Page::Failed(UNVERIFIED.into())),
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
            page: Page::Checking { _read: task, chat },
        });
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    // A new Rc is issued on every navigation, even when reopening the same ID.
    fn reader_page(&mut self, target: &Rc<Target>) -> Option<&mut Page> {
        let reader = self.machines.as_mut()?.reader.as_mut()?;
        Rc::ptr_eq(target, &reader.target).then_some(&mut reader.page)
    }

    fn read_earlier(&mut self, target: Rc<Target>, w: &mut Window, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let Some(Page::Transcript(chat)) = self.reader_page(&target) else {
            return;
        };
        let Some(before) = chat.history.before.clone() else {
            return;
        };
        if chat.earlier.is_some() {
            return;
        }
        let sel = chat.selection.clone();
        chat.earlier = Some(cx.spawn(async move |this, cx| {
            let result = target
                .snapshot(
                    &api,
                    LinkedRead::Transcript {
                        id: &sel.id,
                        project: &sel.chat.project_path,
                        before: Some(&before),
                    },
                )
                .await;
            let _ = this.update(cx, |v, cx| {
                let Some(page) = v.reader_page(&target) else {
                    return;
                };
                let Page::Transcript(chat) = page else { return };
                chat.earlier = None;
                match result {
                    Err(error) => *page = Page::Failed(error.to_string()),
                    Ok((batch, _)) => {
                        if chat.prepend(batch, cx).is_err() {
                            *page = Page::Failed(UNVERIFIED.into());
                        }
                    }
                }
                cx.notify();
            });
        }));
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    pub(crate) fn machine_reader(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let panel = self.machines.as_ref()?;
        let colors = ui::colors(cx);
        if panel.opening_peer.is_some() {
            return Some(
                h_flex()
                    .self_start()
                    .track_focus(&self.picker_focus)
                    .gap_3()
                    .p_3()
                    .child(colors.workspace_button(
                        "return-local".into(),
                        "Return",
                        "Return to local Machines",
                        false,
                        cx.listener(|v, _, w, cx| v.back_from_machines(w, cx)),
                    ))
                    .child(ui::status("peer-lookup", "Checking saved links…"))
                    .into_any_element(),
            );
        }
        let reader = panel.reader.as_ref()?;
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
                        None,
                        w,
                        cx,
                    );
                }
            })
        };
        let list_button = |id: &str, label: &'static str, description: &'static str| {
            colors.action_button(id.into(), label, description, false, false, open(None))
        };
        let status = match &reader.page {
            Page::Transcript(chat) if chat.caught_up => "Live",
            Page::Transcript(_) => "Connecting…",
            Page::Workspace(peer) => return Some(peer.clone().into_any_element()),
            Page::Chats(_) => "Snapshot",
            _ => "Chats",
        };
        let mut header = h_flex()
            .w_full()
            .flex_shrink_0()
            .gap_3()
            .children(self.machine_switcher(cx))
            .child(colors.workspace_button(
                "return-local".into(),
                "Return",
                "Return to local Machines",
                false,
                cx.listener(|v, _, w, cx| v.back_from_machines(w, cx)),
            ))
            .child(
                div().flex_1().min_w_0().child(
                    ui::status(
                        "remote-identity",
                        format!("Remote · {status} · {}", reader.identity),
                    )
                    .text_sm()
                    .max_h(px(72.))
                    .overflow_hidden()
                    .text_color(colors.accent),
                ),
            );
        let body = match &reader.page {
            Page::Workspace(_) => unreachable!(),
            Page::Checking { chat, .. } => {
                if *chat {
                    header = header.child(list_button("chats", "Chats", "Back to chats"));
                }
                ui::status("remote-check", "Checking access… Return to cancel.").into_any_element()
            }
            Page::Failed(message) => {
                header = header.child(list_button("retry", "Retry", "Retry loading chats"));
                ui::status("remote-error", message.clone())
                    .text_color(colors.warning)
                    .into_any_element()
            }
            Page::Chats(chats) => {
                header = header.child(list_button("refresh", "Refresh", "Refresh chat list"));
                let mut list = v_flex().gap_2().w_full().max_w(px(760.)).child(ui::status(
                    "remote-count",
                    format!("Chats · {}", chats.len()),
                ));
                // ponytail: render the single summary batch like Overview. Virtualize for large lists.
                for (i, chat) in chats.iter().enumerate() {
                    let select = open(Some(chat.clone()));
                    list = list.child(
                        colors.action_card(
                            format!("remote-{i}"),
                            format!("Open {}", chat.label(&chat.chat.title)),
                            None,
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
                    label,
                    history,
                    transcript,
                    earlier,
                    ..
                } = &**chat;
                header = header.child(list_button("chats", "Chats", "Back to chats"));
                let target = reader.target.clone();
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    ui::status("remote-title", label.clone())
                                        .text_sm()
                                        .truncate(),
                                ),
                            )
                            .when(history.before.is_some(), |row| {
                                row.child(colors.action_button(
                                    "older".into(),
                                    if earlier.is_some() {
                                        "Loading…"
                                    } else {
                                        "Earlier"
                                    },
                                    "Read earlier messages",
                                    false,
                                    earlier.is_some(),
                                    cx.listener(move |v, _, w, cx| {
                                        v.read_earlier(target.clone(), w, cx)
                                    }),
                                ))
                            }),
                    )
                    .child(transcript.clone())
                    .child(self.linked_composer(reader, chat, cx))
                    .into_any_element()
            }
        };
        Some(
            v_flex()
                .id("machine-reader")
                .track_focus(&self.picker_focus)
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
        let mut link: board::Link = serde_json::from_value(json!({
            "environment_id":"west/lab","label":"Studio","origin":"https://example.test",
            "created_at":"2026-01-31T09:05:12Z"
        }))
        .unwrap();
        let legacy = api
            .linked_read(&link, LinkedRead::Chats)
            .unwrap()
            .build()
            .unwrap();
        assert!(!legacy.headers().contains_key("x-spark-link-revision"));
        link.link_revision = Some("pair".into());
        for (kind, path) in [
            (LinkedRead::Environment, "environment"),
            (LinkedRead::Chats, "projects/conversations"),
            (
                LinkedRead::Live {
                    id: "a/b?#",
                    project: "/East & West",
                    generation: "db+",
                    revision: 42,
                },
                "live/events?conversation_id=a%2Fb%3F%23&conversation_project_path=%2FEast+%26+West&conversation_generation=db%2B&conversation_revision=42",
            ),
            (
                LinkedRead::Transcript {
                    id: "a/b?#",
                    project: "/East & West",
                    before: Some("next+"),
                },
                "conversations/a%2Fb%3F%23?project_path=%2FEast+%26+West&before=next%2B",
            ),
        ] {
            let request = api.linked_read(&link, kind).unwrap().build().unwrap();
            assert_eq!(request.method(), reqwest::Method::GET);
            assert_eq!(request.headers()["x-spark-link-revision"], "pair");
            assert_eq!(
                request.url().as_str(),
                format!(
                    "http://127.0.0.1:0/environments/links/west%2Flab/proxy/workspace/api/{path}"
                )
            );
        }
        for id in [".", "..", "", "a\tb"] {
            let mut invalid = link.clone();
            invalid.environment_id = id.into();
            assert!(api.linked_read(&invalid, LinkedRead::Chats).is_err());
            for read in [
                LinkedRead::Transcript {
                    id,
                    project: "/x",
                    before: None,
                },
                LinkedRead::Live {
                    id,
                    project: "/x",
                    generation: "db",
                    revision: 1,
                },
            ] {
                assert!(api.linked_read(&link, read).is_err());
            }
        }
    }

    #[test]
    fn workspace_requests_stay_on_the_selected_pairing() {
        let home = Api::offline();
        let mut link: board::Link = serde_json::from_value(json!({
            "environment_id":"west/lab","label":"Studio","origin":"https://example.test",
            "created_at":"2026-01-31T09:05:12Z"
        }))
        .unwrap();
        assert!(home.workspace(&link, "db".into()).is_err());
        assert!(home.linked_update(&link, None).is_err());
        link.link_revision = Some("first".into());
        let api = home.workspace(&link, "db".into()).unwrap();
        assert!(api.home.is_none() && api.sharing.is_none());
        #[cfg(feature = "desktop")]
        assert!(api.updater.is_none());
        for (build, path) in [
            (api.live(None, None, None), "live/events"),
            (api.pause_inbox("a", true), "conversations/a/inbox"),
            (api.pause_inbox("a", false), "conversations/a/inbox"),
            (
                api.instructions("a", "Check"),
                "conversations/a/instructions",
            ),
            (api.resolve_request("r", "Yes"), "conversation-requests/r"),
            (api.project_metadata("/Atlas"), "projects/metadata"),
            (
                api.upload("a", "/Atlas", "proof.txt", vec![1]),
                "conversations/a/attachments",
            ),
            (
                api.post("a", &["turns", "existing"], json!({})),
                "conversations/a/turns/existing",
            ),
            (api.patch_settings(json!({})), "settings"),
            (
                api.link_projects("third").unwrap(),
                "environments/links/third/projects",
            ),
            (api.peer_tokens(), "environment/tokens"),
            (
                api.revoke_peer_token("other"),
                "environment/tokens/other/revoke",
            ),
        ] {
            let request = build.build().unwrap();
            assert_eq!(request.headers()["x-spark-link-revision"], "first");
            assert_eq!(
                request.url().as_str().split('?').next().unwrap(),
                format!(
                    "http://127.0.0.1:0/environments/links/west%2Flab/proxy/workspace/api/{path}"
                )
            );
        }
        assert!(api.sharing_status().build().is_err());
        assert!(api.create_invite("Studio").build().is_err());
        assert!(api.linked_read(&link, LinkedRead::Chats).is_err());
        assert!(api.pairing_code("Studio").build().is_err());
        assert!(api.linked_update(&link, None).is_err());
        let request = home
            .linked_update(&link, Some(("1.2.3", false)))
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            request.url().path(),
            "/environments/links/west%2Flab/proxy/environment/desktop-update"
        );
        assert_eq!(request.headers()["x-spark-link-revision"], "first");
        assert_eq!(
            serde_json::from_slice::<Value>(request.body().unwrap().as_bytes().unwrap()).unwrap(),
            json!({"environment_id":"west/lab", "action":"install", "expected_version":"1.2.3", "force_with_active_work":false})
        );
        assert!(
            !home
                .projects()
                .build()
                .unwrap()
                .headers()
                .contains_key("x-spark-link-revision")
        );
        let key =
            |link: &crate::board::Link, db: &str| home.workspace(link, db.into()).unwrap().remote;
        link.origin = "https://moved.test".into();
        assert!(api.remote == key(&link, "db"));
        assert!(api.remote != key(&link, "reset"));
        link.link_revision = Some("second".into());
        assert!(api.remote != key(&link, "db"));
    }

    #[gpui::test]
    fn linked_escape_stays_mounted_until_local_is_chosen(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let cx = cx.add_empty_window();
        let home = cx.update(|w, cx| {
            let home = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            w.replace_root(cx, |w, cx| Root::new(home.clone(), w, cx));
            home.update(cx, |v, cx| {
                let links = link_snapshot(json!({"environment_id":"here","links":[{
                    "environment_id":"west","label":"Studio","origin":"https://example.test",
                    "created_at":"2026-01-31T09:05:12Z","link_revision":"first"
                }]}))
                .unwrap();
                let target = links.rows[0].target.clone().unwrap();
                let Target::Link { link, .. } = &target else {
                    unreachable!()
                };
                let api = v.api.workspace(link, "db".into()).unwrap();
                v.switcher.links = Some(links);
                v.switch_from_bar(Some(&target), w, cx);
                let owner = cx.weak_entity();
                let peer = cx.new(|cx| {
                    let mut p = Spark::new(api, w, cx);
                    p.sidebar.home = Some(owner);
                    p.live = None;
                    p.page = BasePage::Chat;
                    p.active = Some("a".into());
                    p.chats.insert("a".into(), Chat::default());
                    p.drafts.entry("a".into()).or_default();
                    p.history.generation = Some("db".into());
                    p.return_from_panel(w, cx);
                    p
                });
                v.machines.as_mut().unwrap().reader.as_mut().unwrap().page = Page::Workspace(peer);
            });
            home
        });
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let peer = home.read_with(cx, |v, _| v.mounted_workspace().unwrap().clone());
        let mounted = |cx: &gpui::VisualTestContext| {
            home.read_with(cx, |v, _| v.mounted_workspace() == Some(&peer))
        };
        assert!(cx.update(|w, cx| w.focused_input(cx).is_some()));
        cx.simulate_keystrokes("escape escape");
        assert!(!cx.update(|w, cx| w.focused_input(cx).is_some()));
        assert!(mounted(cx));
        cx.update(|w, cx| {
            peer.update(cx, |p, cx| {
                p.open_overview(w, cx);
                p.open_settings(w, cx)
            })
        });
        cx.simulate_keystrokes("escape escape escape");
        assert!(mounted(cx));
        peer.read_with(cx, |v, _| assert!(v.overview_visible()));
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert_eq!(tree.matches("Project Board").count(), 1);
        assert!(
            tree.contains("Switch machine · Studio · linked")
                && !tree.contains("Return to local Machines")
        );
        let click = |cx: &mut gpui::VisualTestContext, id| {
            let pos = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(pos, Default::default());
            cx.run_until_parked();
        };
        click(cx, "machine-switcher");
        assert!(cx.debug_bounds("machine-choices").is_some());
        cx.simulate_keystrokes("escape");
        assert!(mounted(cx) && cx.debug_bounds("machine-choices").is_none());
        click(cx, "machine-switcher");
        cx.simulate_keystrokes("tab enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        home.read_with(cx, |v, _| assert!(!v.suspended && v.machines.is_none()));
    }

    #[gpui::test]
    fn switcher_cancels_checks_and_keeps_three_separate_drafts(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let home = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            w.replace_root(cx, |w, cx| Root::new(home.clone(), w, cx));
            home.update(cx, |v, cx| {
                let link = |name: &str| {
                    json!({"environment_id":name,"label":"Studio","origin":"https://example.test",
                    "created_at":"2026-01-31T09:05:12Z","link_revision":"first"})
                };
                v.switcher.links =
                    Some(link_snapshot(json!({"environment_id":"here","links":[]})).unwrap());
                assert!(v.machine_switcher(cx).is_none());
                let links = link_snapshot(
                    json!({"environment_id":"here","links":[link("west"),link("east")]}),
                )
                .unwrap();
                let targets = links
                    .rows
                    .iter()
                    .map(|r| r.target.clone().unwrap())
                    .collect::<Vec<_>>();
                v.switcher.links = Some(links);
                assert!(v.machine_switcher(cx).is_some());
                v.composer
                    .update(cx, |input, cx| input.set_value("home", w, cx));
                v.switch_from_bar(Some(&targets[0]), w, cx);
                let cancelled = v
                    .machines
                    .as_ref()
                    .unwrap()
                    .reader
                    .as_ref()
                    .unwrap()
                    .target
                    .clone();
                v.switch_from_bar(None, w, cx);
                assert!(v.reader_page(&cancelled).is_none() && !v.suspended);
                v.switch_from_bar(Some(&targets[0]), w, cx);
                v.machines.as_mut().unwrap().reader.as_mut().unwrap().page =
                    Page::Failed("Unavailable".into());
                assert!(v.machine_switcher(cx).is_some());
                v.switch_from_bar(None, w, cx);
                // Simulate the verified response for each destination before switching again.
                for target in &targets {
                    v.switch_from_bar(Some(target), w, cx);
                    let Target::Link { link, .. } = target else {
                        panic!()
                    };
                    let api = v.api.workspace(link, "db".into()).unwrap();
                    let key = api.remote.clone().unwrap();
                    let peer = cx.new(|cx| Spark::new(api, w, cx));
                    peer.read(cx).composer.clone().update(cx, |input, cx| {
                        input.set_value(link.environment_id.clone(), w, cx)
                    });
                    v.workspaces.insert(key, peer.clone());
                    let reader = v.machines.as_mut().unwrap().reader.as_mut().unwrap();
                    assert!(
                        reader.target.as_ref() == target
                            && matches!(reader.page, Page::Checking { .. })
                    );
                    reader.page = Page::Workspace(peer);
                }
                v.switch_from_bar(None, w, cx);
                assert!(!v.suspended && v.machines.is_none());
                assert_eq!(v.composer.read(cx).value().as_ref(), "home");
                for (key, peer) in &v.workspaces {
                    let peer = peer.read(cx);
                    assert!(peer.suspended && peer.live.is_none());
                    assert_eq!(peer.composer.read(cx).value().as_ref(), key.machine);
                }
            });
        });
    }

    #[gpui::test]
    fn remote_resume_rejects_a_replaced_draft_target(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let link = serde_json::from_value(json!({
                "environment_id":"west","label":"Studio","origin":"https://example.test",
                "created_at":"2026-01-31T09:05:12Z","link_revision":"first"
            }))
            .unwrap();
            let api = Api::offline().workspace(&link, "db".into()).unwrap();
            let peer = cx.new(|cx| Spark::new(api, w, cx));
            peer.update(cx, |v, cx| {
                let snapshot = |generation: &str, row: Value| {
                    json!({
                        "type":"conversations.snapshot",
                        "payload":{"generation":generation,"watermark":"1","rows":[row]}
                    })
                };
                v.receive(snapshot("db", summary()), w, cx).unwrap();
                assert!(v.reads.session_only);
                v.open_machines(w, cx);
                assert!(v.machines.is_some());
                v.back_from_machines(w, cx);
                assert!(v.machines.is_none());
                v.open_machines(w, cx);
                assert!(v.machines.is_some());
                v.suspend(cx);
                assert!(v.machines.is_none());
                v.resume_workspace(cx);
                v.select("a".into(), w, cx);
                v.composer
                    .update(cx, |input, cx| input.set_value("For the studio", w, cx));
                v.suspend(cx);
                v.open_live(None, cx);
                assert!(v.live.is_none() && !v.chat_visible());
                v.resume_workspace(cx);
                assert!(v.live.is_some() && v.chat_visible());
                let mut other = summary();
                other["payload"]["created_at"] = json!("later");
                assert!(v.receive(snapshot("db", other), w, cx).is_err());
                assert!(v.receive(snapshot("other", summary()), w, cx).is_err());
                assert_eq!(v.chats["a"].created_at, "today");
                assert_eq!(v.composer.read(cx).value().as_ref(), "For the studio");
            });
        });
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

    fn summary() -> Value {
        json!({"kind":"conversation","id":"a","conversation_id":"a","revision":"1","deleted":false,
            "payload":{"title":"Map","scope":"workspace","project_path":"/Atlas","created_at":"today",
                "updated_at":"today","handle":"hill","preview":"","running":false,"needs_attention":false,"metadata":{}}})
    }

    #[test]
    fn same_chat_id_is_insufficient_after_a_reset_or_replacement() {
        let row = summary();
        let data = json!({"generation":"db","rows":[row]});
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
        let check = |data| selected.verified_label(&serde_json::from_value(data).unwrap());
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

    #[gpui::test]
    fn only_contiguous_changes_advance_the_selected_live_chat(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let mut view = None;
        let window = cx.add_window(|w, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            spark.update(cx, |v, _| v.live = None);
            view = Some(spark.clone());
            Root::new(spark, w, cx)
        });
        let view = view.unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();
        let target = view.update(&mut cx, check_feed);
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("Read-only · Sending requires a workspace chat"));
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.back_from_machines(w, cx);
                assert!(v.reader_page(&target).is_none());
                v.live = None;
                v.machines = None;
            })
        });
    }

    fn check_feed(v: &mut Spark, cx: &mut Context<Spark>) -> Rc<Target> {
        let target = Rc::new(
            links(json!({"environment_id":"here","links":[{
                "environment_id":"west","label":"Studio","origin":"https://example.test",
                "created_at":"2026-01-31T09:05:12Z"
            }]}))
            .unwrap()
            .pop()
            .unwrap()
            .target
            .unwrap(),
        );
        let row = summary();
        let page = |revision, rows| {
            serde_json::from_value(json!({"generation":"db","watermark":revision,"rows":rows}))
                .unwrap()
        };
        let sel = chats(page("1", json!([row]))).unwrap().pop().unwrap();
        let mut opening = row.clone();
        opening["payload"]["title"] = json!("Trail map");
        let mut chat = Reading::open(
            sel,
            page("1", json!([opening])),
            target.clone(),
            Api::offline(),
            cx,
        )
        .unwrap();
        assert_eq!(chat.label, "Trail map @hill · /Atlas");
        let changes = |start, end, rows| {
            json!({"type":"conversation.changes",
                    "resource":{"kind":"conversation","id":"a"},"project_path":"/Atlas",
                    "payload":{"generation":"db","from_revision":start,"watermark":end,"rows":rows}})
        };
        let mut text = json!({"type":"conversation.stream_delta","resource":{"kind":"conversation","id":"a"},
                    "project_path":"/Atlas","cursor":{"kind":"conversation_stream_sequence","value":1},
                    "payload":{"conversation_id":"a","turn_id":"t","segment_id":"s","stream_sequence":1,
                        "delta_kind":"segment_text","text":"Writing"}});
        assert!(chat.receive(text.clone(), cx).is_err());
        chat.receive(changes("1", "1", json!([])), cx).unwrap();
        assert!(chat.caught_up && chat.transcript.read(cx).read_only);
        let turn = json!({"kind":"turn","id":"t","conversation_id":"a","revision":"2","position":"2",
                    "deleted":false,"payload":{"id":"t","role":"assistant","status":"streaming"}});
        let mut segment = json!({"kind":"segment","id":"s","conversation_id":"a","revision":"2",
                    "deleted":false,"payload":{"id":"s","turn_id":"t","order":1,"kind":"assistant_message","content":"Start"}});
        chat.receive(changes("1", "2", json!([turn, segment])), cx)
            .unwrap();
        chat.receive(text.clone(), cx).unwrap();
        assert_eq!(chat.history.ordered_segments()[0]["content"], "Writing");
        let mut thinking = text.clone();
        thinking["cursor"]["value"] = json!(2);
        thinking["payload"] = json!({"type":"stream_delta","conversation_id":"a","turn_id":"t",
            "stream_sequence":2,"base_revision":2,"delta_kind":"thinking","active":true});
        chat.receive(thinking, cx).unwrap();
        assert_eq!(chat.history.ordered_segments()[0]["content"], "Writing");
        let older = json!({"kind":"turn","id":"older","conversation_id":"a","revision":"1",
            "position":"1","deleted":false,"payload":{"id":"older","role":"user","content":"First"}});
        chat.prepend(page("7", json!([row, segment, older])), cx)
            .unwrap();
        assert_eq!(chat.history.ordered_turns()[0]["content"], "First");
        assert_eq!(chat.history.ordered_segments()[0]["content"], "Writing");
        segment["revision"] = json!("3");
        segment["payload"]["status"] = json!("complete");
        segment["payload"]["content"] = json!("Done");
        chat.receive(changes("2", "3", json!([segment])), cx)
            .unwrap();
        chat.receive(text.clone(), cx).unwrap();
        assert_eq!(chat.history.ordered_segments()[0]["content"], "Done");
        assert_eq!(chat.label, "Trail map @hill · /Atlas");
        text["payload"]["conversation_id"] = json!("other");
        assert!(chat.receive(text, cx).is_err());

        let mut update = row;
        update["revision"] = json!("4");
        update["payload"]["title"] = json!("Ridge\nroute");
        let valid = changes("3", "4", json!([update]));
        for (path, value) in [
            ("/resource/kind", json!("conversations")),
            ("/resource/id", json!("other")),
            ("/project_path", json!("/other/Atlas")),
            ("/type", json!("conversation.reset")),
            ("/payload/generation", json!("new")),
            ("/payload/from_revision", json!("2")),
            ("/payload/watermark", json!("2")),
            ("/payload/rows/0/revision", json!("5")),
            ("/payload/rows/0/deleted", json!(true)),
            ("/payload/rows/0/payload/title", Value::Null),
            ("/payload/rows/0/payload/handle", json!("replacement")),
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(path).unwrap() = value;
            assert!(chat.receive(invalid, cx).is_err(), "{path}");
            assert_eq!(chat.history.cursor_revision, Some(3));
            assert_eq!(chat.label, "Trail map @hill · /Atlas");
        }
        chat.receive(valid, cx).unwrap();
        assert_eq!(chat.label, r"Ridge\u{a}route @hill · /Atlas");
        // Keep this simulated stream open while the accessibility tree renders.
        chat._live = Task::ready(());
        v.machines = Some(Machines::default());
        v.machines.as_mut().unwrap().reader = Some(Reader {
            target: target.clone(),
            identity: "Studio".into(),
            page: Page::Transcript(chat),
        });
        assert!(v.reader_page(&Rc::new((*target).clone())).is_none());
        cx.notify();
        target
    }
}
