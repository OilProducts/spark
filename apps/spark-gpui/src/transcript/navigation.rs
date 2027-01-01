//! Keep the main virtual list mounted in state while reading another thread.
use super::*;
use crate::{Input, InputEvent, InputState};
use gpui::prelude::FluentBuilder as _;

pub(super) struct Thread {
    id: String,
    pub(super) pane: Entity<Transcript>,
    pub(super) split: bool,
}

pub(super) struct Find {
    input: Entity<InputState>,
    _subscription: Subscription,
    previous: Option<gpui::FocusHandle>,
    pub(super) following: bool,
    matches: Vec<String>,
    current: usize,
}

impl Row {
    pub(super) fn agent(&self) -> Option<(&str, &str, &str)> {
        match &self.kind {
            RowKind::Tool {
                kind,
                id,
                title,
                status,
                ..
            } if kind == "subagent" => Some((id, title, status)),
            _ => None,
        }
    }
}

impl Transcript {
    pub(super) fn sync_thread(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = &self.thread else { return };
        let Some(start) = self
            .all_rows
            .iter()
            .position(|r| r.agent().is_some_and(|(id, ..)| id == thread.id))
        else {
            self.thread = None;
            return;
        };
        // Projection is depth first. Direct children belong to this pane. Nested
        // calls still own their own disclosures and can also be opened as tabs.
        let mut parents = HashSet::from([thread.id.as_str()]);
        let mut rows = vec![self.all_rows[start].clone()];
        rows[0].parent = None;
        for row in &self.all_rows[start + 1..] {
            let Some(parent) = &row.parent else { break };
            if !parents.contains(parent.id.as_str()) {
                break;
            }
            if let Some((id, ..)) = row.agent() {
                parents.insert(id);
            }
            let mut row = row.clone();
            if parent.id == thread.id {
                row.parent = None;
            }
            rows.push(row);
        }
        thread.pane.update(cx, |pane, cx| {
            let reset = pane.all_rows.is_empty();
            pane.author = rows[0]
                .agent()
                .map(|(_, title, _)| tool_summary(title).into());
            pane.all_rows = rows;
            pane.show_thinking = self.show_thinking;
            pane.read_only = self.read_only;
            pane.sync_rows(reset, cx);
        });
    }

    fn select_thread(
        &mut self,
        id: Option<String>,
        split: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        gpui_base::TextSelection::clear(w, cx);
        self.end_find(cx);
        self.thread = id.map(|id| {
            let pane = cx.new(Self::new);
            cx.subscribe(&pane, |_, _, _: &ToolOpened, cx| cx.emit(ToolOpened))
                .detach();
            cx.subscribe(&pane, |_, _, peer: &PeerChat, cx| cx.emit(peer.clone()))
                .detach();
            Thread { id, pane, split }
        });
        self.sync_thread(cx);
        cx.notify();
    }

    pub(super) fn tabs(&self, wide: bool, cx: &Context<Self>) -> Option<AnyElement> {
        let agents = self
            .agents
            .iter()
            .filter_map(|&ix| self.all_rows[ix].agent());
        let first = agents.clone().next()?.0.to_owned();
        let colors = crate::ui::colors(cx);
        let selected = self.thread.as_ref().map(|t| t.id.as_str());
        let split = self.thread.as_ref().is_some_and(|t| t.split);
        let all = format!("All ({})", self.agents.len());
        let tabs = h_flex()
            .id("thread-tabs")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .gap_1()
            .children(agents.map(|(id, title, status)| {
                let name = title.split_once(" · ").map_or(title, |(_, name)| name);
                let mut name: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
                if let Some((end, _)) = name.char_indices().nth(22) {
                    name.truncate(end);
                    name.push('…');
                }
                let state = match status {
                    "running" => "Running",
                    "failed" => "Failed",
                    "yielded" => "Yielded",
                    _ => "Done",
                };
                let label = format!("{name} · {state}");
                let key = id.to_owned();
                div()
                    .flex_shrink_0()
                    .debug_selector(|| format!("agent-{id}"))
                    .child(colors.choice_button(
                        format!("agent:{id}"),
                        label,
                        format!("{title} · {state}"),
                        selected == Some(id),
                        false,
                        cx.listener(move |this, _, w, cx| {
                            this.select_thread(Some(key.clone()), split, w, cx);
                        }),
                    ))
            }));
        Some(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .px_3()
                .py_1()
                .gap_1()
                // Keep the composer focused through pointer activation on the canvas.
                .capture_any_mouse_down(|_, w, _| w.prevent_default())
                .border_b_1()
                .border_color(cx.theme().border)
                .child(colors.choice_button(
                    "thread-all".into(),
                    all.clone(),
                    all,
                    selected.is_none(),
                    false,
                    cx.listener(|this, _, w, cx| this.select_thread(None, false, w, cx)),
                ))
                .child(tabs)
                .when(wide, |bar| {
                    bar.child(div().debug_selector(|| "split-tab".into()).child(
                        colors.choice_button(
                            "split".into(),
                            "Split",
                            "Split",
                            split,
                            false,
                            cx.listener(move |this, _, w, cx| {
                                if let Some(thread) = &mut this.thread {
                                    gpui_base::TextSelection::clear(w, cx);
                                    thread.split = !thread.split;
                                    cx.notify();
                                } else {
                                    this.select_thread(Some(first.clone()), true, w, cx);
                                }
                            }),
                        ),
                    ))
                })
                .into_any_element(),
        )
    }

    pub(crate) fn shortcut(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if key == "escape" {
            if self.close_open_find(w, cx) {
                return true;
            }
            if gpui_base::TextSelection::has_selection(w, cx) {
                gpui_base::TextSelection::clear(w, cx);
                return true;
            }
            if self.thread.is_some() {
                self.select_thread(None, false, w, cx);
                return true;
            }
        }
        if key == "f" {
            if let Some(thread) = &self.thread {
                return thread.pane.update(cx, |pane, cx| pane.shortcut(key, w, cx));
            }
            if self.find.is_none() {
                let input = cx.new(|cx| InputState::new(w, cx).placeholder("Find in chat…"));
                let subscription = cx.subscribe(&input, |this, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.refresh_find(true, cx);
                    }
                });
                self.find = Some(Find {
                    input,
                    _subscription: subscription,
                    previous: w.focused(cx),
                    following: self.scroller.read(cx).is_following_tail(),
                    matches: Vec::new(),
                    current: 0,
                });
            }
            self.find
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, cx| input.focus(w, cx));
            cx.notify();
            return true;
        }
        false
    }

    // Escape in the instructions drawer can close Find, but must leave the tab open.
    pub(crate) fn close_open_find(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(thread) = &self.thread
            && thread
                .pane
                .update(cx, |pane, cx| pane.close_open_find(w, cx))
        {
            return true;
        }
        if self.find.is_some() {
            self.close_find(w, cx);
            return true;
        }
        false
    }

    fn end_find(&mut self, cx: &mut Context<Self>) -> Option<gpui::FocusHandle> {
        let find = self.find.take()?;
        if find.following {
            self.scroller
                .update(cx, MessageScrollerState::scroll_to_end);
        }
        cx.notify();
        find.previous
    }

    fn close_find(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(previous) = self.end_find(cx)
            && previous.is_rendered(w)
        {
            previous.focus(w, cx);
        }
    }

    pub(super) fn active_match(&self) -> Option<&str> {
        let find = self.find.as_ref()?;
        find.matches.get(find.current).map(String::as_str)
    }

    // ponytail: Rescan and lowercase visible rows on refresh. Cache if long chats lag.
    pub(super) fn refresh_find(&mut self, restart: bool, cx: &mut Context<Self>) {
        let old = self.active_match().map(str::to_owned);
        let Some(find) = &mut self.find else { return };
        let query = find.input.read(cx).value().to_lowercase();
        find.matches.clear();
        if !query.is_empty() {
            for row in &self.rows {
                let collapsed = matches!(&row.kind, RowKind::Thinking { id, .. } if self.collapsed_thinking.contains(id));
                let mut text = row.body_text(collapsed);
                if let RowKind::Tool {
                    detail,
                    files,
                    id,
                    output,
                    ..
                } = &row.kind
                {
                    text.push_str(&format!(" {detail}"));
                    if let Some(file) = files.first() {
                        text.push_str(&format!(" {}", file.label));
                    }
                    if let Some(read) = self.expanded_tools.get(id) {
                        let content = match read.as_ref().map(|r| &r.output) {
                            Some(ToolOutput::Full(full)) => Some(full.as_ref()),
                            _ => output.as_deref(),
                        };
                        if let Some(content) = content {
                            text.push(' ');
                            text.push_str(content);
                        }
                    }
                }
                if text.to_lowercase().contains(&query) {
                    find.matches.push(row.key.clone());
                }
            }
        }
        find.current = if restart {
            0
        } else {
            old.as_ref()
                .and_then(|key| find.matches.iter().position(|m| m == key))
                .unwrap_or_else(|| find.current.min(find.matches.len().saturating_sub(1)))
        };
        if restart || old.as_deref() != self.active_match() {
            self.reveal_match(cx);
        }
        cx.notify();
    }

    fn step_find(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let n = find.matches.len();
        if n == 0 {
            return;
        }
        find.current = (find.current + if back { n - 1 } else { 1 }) % n;
        self.reveal_match(cx);
        cx.notify();
    }

    fn reveal_match(&self, cx: &mut Context<Self>) {
        if let Some(key) = self.active_match()
            && let Some(ix) = self.rows.iter().position(|row| row.key == key)
        {
            self.scroller.update(cx, |s, cx| s.scroll_to_item(ix, cx));
        } else if self.find.as_ref().is_some_and(|f| f.following) {
            self.scroller
                .update(cx, MessageScrollerState::scroll_to_end);
        }
    }

    pub(super) fn find_bar(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let n = find.matches.len();
        let status = if find.input.read(cx).value().is_empty() {
            String::new()
        } else if n == 0 {
            "No matches".into()
        } else {
            format!("{} / {n}", find.current + 1)
        };
        let step = |label: &'static str, back| {
            Button::new(label)
                .ghost()
                .xsmall()
                .label(label)
                .accessibility_label(label)
                .disabled(n == 0)
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.step_find(back, cx);
                    if let Some(find) = &this.find {
                        find.input.update(cx, |input, cx| input.focus(w, cx));
                    }
                }))
        };
        Some(
            h_flex()
                .w_full()
                .justify_end()
                .flex_shrink_0()
                .px_2()
                .py_1()
                .child(
                    h_flex()
                        .id("find-bar")
                        .block_mouse_except_scroll()
                        .flex_wrap()
                        .max_w_full()
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().background)
                        .p_1()
                        .gap_1()
                        .child(
                            div()
                                .w(px(168.))
                                .capture_key_down(cx.listener(
                                    |this, e: &gpui::KeyDownEvent, w, cx| {
                                        if e.keystroke.key == "enter"
                                            && !crate::keys::composing(w, cx)
                                        {
                                            w.prevent_default();
                                            cx.stop_propagation();
                                            this.step_find(e.keystroke.modifiers.shift, cx);
                                        }
                                    },
                                ))
                                .child(Input::new(&find.input).small().aria_label("Find in chat")),
                        )
                        .child(crate::ui::status("match-count", status).text_xs())
                        .child(step("Previous", true))
                        .child(step("Next", false))
                        .child(
                            Button::new("close-find")
                                .ghost()
                                .xsmall()
                                .label("Close")
                                .accessibility_label("Close find")
                                .on_click(cx.listener(|this, _, w, cx| this.close_find(w, cx))),
                        ),
                )
                .into_any_element(),
        )
    }
}
