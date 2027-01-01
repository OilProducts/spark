use crate::Button;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

mod links;
mod navigation;
mod selection;

use crate::attachments::{Attachment, FileEvent, Inline, Sent, file_size};
use crate::history::Workflows;
use crate::questions::{form_fields, prop_choices, public_question};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FontWeight,
    Hsla, ImageSource, InteractiveElement as _, IntoElement, ListAlignment, ObjectFit, Overflow,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, StyleRefinement,
    Styled as _, StyledImage as _, Subscription, Window, div, img, px, relative, rgb,
};
use gpui_base::ElementExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, Theme,
    button::ButtonVariants as _,
    h_flex,
    live_region::LiveRegion,
    message_scroller::{MessageScroller, MessageScrollerState},
    text::{
        MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView,
        TextViewState, TextViewStyle, markdown_ast,
    },
    v_flex,
};
use serde_json::Value;
use spark_common::forms::{FormReply, check_reply};

#[cfg(target_family = "wasm")]
const SAVE_LABEL: &str = "Download";
#[cfg(not(target_family = "wasm"))]
const SAVE_LABEL: &str = "Save";

struct TranscriptColors {
    card: Hsla,
    accent: Hsla,
    muted: Hsla,
    info: Hsla,
    warning: Hsla,
    danger: Hsla,
    success: Hsla,
}

fn transcript_colors(theme: &Theme) -> TranscriptColors {
    if theme.is_dark() {
        TranscriptColors {
            card: theme.muted,
            accent: rgb(crate::ui::ACCENT).into(),
            muted: theme.muted_foreground,
            info: theme.info,
            warning: theme.warning,
            danger: theme.danger,
            success: theme.success,
        }
    } else {
        // GPUI's light status colors are fills. Use darker shades for text.
        TranscriptColors {
            // GPUI renders quotes and completed tasks with its own muted foreground.
            card: theme.background,
            accent: gpui_component::blue_800(),
            muted: gpui_component::neutral_600(),
            info: gpui_component::cyan_800(),
            warning: gpui_component::amber_900(),
            danger: gpui_component::red_700(),
            success: gpui_component::green_800(),
        }
    }
}

struct CachedText {
    state: Entity<TextViewState>,
    _sub: Subscription,
}

pub(super) struct ToggleThinking(pub bool);
pub(super) struct ToolOpened;
pub(super) struct RetryTurn(pub String);

// Only the open row owns the request and its result. Dropping the task cancels the read.
struct ToolRead {
    revision: u64,
    output: ToolOutput,
}

enum ToolOutput {
    Loading { _task: gpui::Task<()> },
    Full(SharedString),
    Failed(&'static str),
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct PeerChat {
    pub machine: Option<String>,
    pub id: String,
    pub path: String,
    pub handle: Option<String>,
}

pub(super) struct ScrollPosition {
    key: String,
    offset: gpui::ListOffset,
    // An anchor can be inside a disclosure. Cache only IDs, never output or tasks.
    groups: HashSet<String>,
    tools: Vec<String>,
}

pub(super) struct LoadEarlier;
#[derive(PartialEq)]
pub(super) struct Earlier {
    pub loading: bool,
    pub disabled: bool,
    pub error: Option<String>,
}

/// Virtualized, streaming-safe GPUI transcript entity.
pub struct Transcript {
    pub(super) read_only: bool,
    pub(super) sidebar_width: gpui::Pixels,
    pub(super) retry_enabled: bool,
    pub(super) earlier: Option<Earlier>,
    scroller: Entity<MessageScrollerState>,
    agents: Vec<usize>,
    thread: Option<navigation::Thread>,
    author: Option<SharedString>,
    find: Option<navigation::Find>,
    pub(super) epoch: u64,
    pub(super) sent: Option<Sent>,
    pub(super) images: bool,
    web_image: Option<links::Preview>,
    all_rows: Vec<Row>,
    reply: Option<SharedString>,
    has_thinking: bool,
    rows: Vec<Row>,
    show_thinking: bool,
    thinking_busy: bool,
    thinking_focus: gpui::FocusHandle,
    reading: Option<(String, gpui::FocusHandle)>,
    live_thinking: Option<(u64, Option<u64>)>,
    selection: selection::Selection,
    texts: HashMap<String, CachedText>,
    expanded_groups: HashSet<String>,
    expanded_tools: HashMap<String, Option<ToolRead>>,
    collapsed_thinking: HashSet<String>,
}

impl EventEmitter<LoadEarlier> for Transcript {}
impl EventEmitter<RetryTurn> for Transcript {}
impl EventEmitter<ToolOpened> for Transcript {}
impl EventEmitter<FileEvent> for Transcript {}
impl EventEmitter<ToggleThinking> for Transcript {}
impl EventEmitter<PeerChat> for Transcript {}

impl Transcript {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let scroller = cx.new(|cx| {
            MessageScrollerState::new(0, cx)
                .with_alignment(ListAlignment::Top)
                // ponytail: uniform height hint sizes the scrollbar before off-screen rows measure.
                .with_uniform_item_height(px(64.))
        });
        // Programmatic scrolling and late text measurements notify the scroller.
        cx.observe(&scroller, |_, _, cx| cx.notify()).detach();
        cx.on_release(Self::close_image).detach();
        Self {
            read_only: false,
            sidebar_width: px(0.),
            retry_enabled: false,
            earlier: None,
            scroller,
            agents: Vec::new(),
            thread: None,
            author: None,
            find: None,
            epoch: 0,
            sent: None,
            images: false,
            web_image: None,
            all_rows: Vec::new(),
            reply: None,
            has_thinking: false,
            rows: Vec::new(),
            show_thinking: false,
            thinking_busy: true,
            thinking_focus: cx.focus_handle(),
            reading: None,
            live_thinking: None,
            selection: selection::Selection::new(cx),
            texts: HashMap::new(),
            expanded_groups: HashSet::new(),
            expanded_tools: HashMap::new(),
            collapsed_thinking: HashSet::new(),
        }
    }

    pub(super) fn scroll_position(&self, cx: &App) -> Option<ScrollPosition> {
        let list = self.scroller.read(cx);
        if list.is_following_tail() || self.find.as_ref().is_some_and(|find| find.following) {
            return None;
        }
        let offset = list.logical_scroll_top();
        Some(ScrollPosition {
            key: self.rows.get(offset.item_ix)?.key.clone(),
            offset,
            groups: self.expanded_groups.clone(),
            tools: self.expanded_tools.keys().cloned().collect(),
        })
    }

    pub(super) fn restore_scroll(&mut self, mut position: ScrollPosition, cx: &mut Context<Self>) {
        if !position.groups.is_empty() || !position.tools.is_empty() {
            self.expanded_groups = position.groups;
            self.expanded_tools
                .extend(position.tools.into_iter().map(|id| (id, None)));
            self.sync_rows(false, cx);
        }
        if let Some(item_ix) = self.rows.iter().position(|row| row.key == position.key) {
            position.offset.item_ix = item_ix;
            self.scroller
                .update(cx, |s, cx| s.scroll_to_offset(position.offset, cx));
        }
    }

    /// Projects ordered turns, their segments and linked workflow history.
    /// Pass `reset = true` on conversation switch; `reset = false` on live updates,
    /// streaming deltas, or prepended older pages.
    pub fn set(
        &mut self,
        turns: &[&Value],
        segments: &[&Value],
        workflows: &Workflows,
        reset: bool,
        cx: &mut Context<Self>,
    ) {
        let (all_rows, has_thinking) = build_all_rows(turns, segments, workflows);
        // A queued follow-up can sit below the answer that's still arriving.
        fn latest_reply(rows: &[Row]) -> Option<&Row> {
            rows.iter().rfind(|row| {
                row.parent.is_none()
                    && matches!(&row.kind, RowKind::Assistant { status, .. }
                        if matches!(status.as_str(), "complete" | "failed"))
            })
        }
        if reset {
            self.reply = None;
        } else if let Some(reply) = latest_reply(&all_rows)
            && latest_reply(&self.all_rows).is_none_or(|old| old.kind != reply.kind)
            // An earlier page can supply the first assistant row in memory.
            && (self.all_rows.is_empty() || !all_rows.ends_with(&self.all_rows))
        {
            self.reply = Some(reply.reading_text(false, self.author.as_deref()).into());
        } else if let Some(last) = all_rows.last()
            && matches!(last.kind, RowKind::User { .. })
            && self.all_rows.last().is_none_or(|old| old.key != last.key)
        {
            self.reply = None;
        }
        self.agents = all_rows
            .iter()
            .enumerate()
            .filter_map(|(ix, row)| row.agent().map(|_| ix))
            .collect();
        self.all_rows = all_rows;
        self.has_thinking = has_thinking;
        if reset {
            self.epoch = self.epoch.wrapping_add(1);
            self.sent = None;
            self.thread = None;
            self.find = None;
            self.close_image(cx);
            self.reading = None;
            self.texts.clear();
            self.close_tools();
            self.collapsed_thinking.clear();
        } else {
            // A second call arriving must not hide a result the reader already opened.
            self.expanded_groups.extend(
                self.expanded_tools
                    .keys()
                    .map(|id| format!("group:tool:{id}")),
            );
        }
        self.sync_rows(reset, cx);
    }

    #[cfg(test)]
    pub(super) fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn set_sent(&mut self, sent: Option<Sent>, cx: &mut Context<Self>) {
        let old = self.sent.take();
        let old_turn = old.as_ref().map(|s| s.turn.clone());
        let new_turn = sent.as_ref().map(|s| s.turn.clone());
        self.sent = sent;
        if let Some(turn) = old_turn.as_deref() {
            self.remeasure_key(&format!("user:{turn}"), cx);
        }
        if let Some(turn) = new_turn.as_deref()
            && old_turn.as_deref() != Some(turn)
        {
            self.remeasure_key(&format!("user:{turn}"), cx);
        }
        cx.notify();
    }

    pub(super) fn remeasure_key(&self, key: &str, cx: &mut Context<Self>) {
        if let Some(ix) = self.rows.iter().position(|r| r.key == key) {
            self.scroller.update(cx, |s, cx| {
                s.remeasure_items(ix..ix + 1, cx);
            });
        }
    }

    pub(super) fn set_show_thinking(&mut self, show: bool, busy: bool, cx: &mut Context<Self>) {
        let changed = self.show_thinking != show;
        self.show_thinking = show;
        self.thinking_busy = busy;
        if changed {
            self.sync_rows(false, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn set_live_thinking(
        &mut self,
        live: Option<(u64, Option<u64>)>,
        cx: &mut Context<Self>,
    ) {
        if self.live_thinking == live {
            return;
        }
        let toggled = self.live_thinking.is_some() != live.is_some();
        self.live_thinking = live;
        if toggled {
            self.sync_rows(false, cx);
        } else {
            cx.notify();
        }
    }

    fn toggle_show_thinking(&mut self, cx: &mut Context<Self>) {
        if !self.thinking_busy {
            cx.emit(ToggleThinking(!self.show_thinking));
        }
    }

    pub(super) fn close_tools(&mut self) {
        self.expanded_groups.clear();
        self.expanded_tools.clear();
    }

    fn toggle_tool(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.expanded_tools.remove(id).is_none() {
            self.expanded_tools.insert(id.to_owned(), None);
            cx.emit(ToolOpened);
        }
        if self
            .all_rows
            .iter()
            .any(|r| r.parent.as_ref().is_some_and(|p| p.id == id))
        {
            self.sync_rows(false, cx);
        }
        self.remeasure_key(&format!("tool:{id}"), cx);
        self.refresh_find(false, cx);
    }

    // An already-open tool can settle or be replaced by a new stored revision.
    pub(super) fn load_tool_outputs<F: Future<Output = anyhow::Result<String>> + 'static>(
        &mut self,
        history: &crate::History,
        fetch: impl Fn(&str) -> F,
        cx: &mut Context<Self>,
    ) {
        if let Some(thread) = &self.thread {
            thread
                .pane
                .update(cx, |pane, cx| pane.load_outputs(history, &fetch, cx));
        }
        self.load_outputs(history, &fetch, cx);
    }

    fn load_outputs<F: Future<Output = anyhow::Result<String>> + 'static>(
        &mut self,
        history: &crate::History,
        fetch: &impl Fn(&str) -> F,
        cx: &mut Context<Self>,
    ) {
        let mut changed = Vec::new();
        for (id, slot) in &mut self.expanded_tools {
            let revision = history.tool_output_revision(id);
            if revision == slot.as_ref().map(|read| read.revision) {
                continue;
            }
            changed.push(format!("tool:{id}"));
            *slot = revision.map(|revision| {
                let read = fetch(id);
                let id = id.clone();
                let task = cx.spawn(async move |this, cx| {
                    let output = match read.await {
                        Ok(text) => ToolOutput::Full(text.into()),
                        Err(e) => ToolOutput::Failed(
                            match crate::api::http_error(&e).map(|e| e.status.as_u16()) {
                                Some(404) => "Full output is no longer available.",
                                _ => "Could not load full output. Close and reopen to retry.",
                            },
                        ),
                    };
                    let _ = this.update(cx, |view, cx| {
                        if let Some(Some(read)) = view.expanded_tools.get_mut(&id) {
                            read.output = output;
                            view.remeasure_key(&format!("tool:{id}"), cx);
                            view.refresh_find(false, cx);
                        }
                    });
                });
                ToolRead {
                    revision,
                    output: ToolOutput::Loading { _task: task },
                }
            });
        }
        for key in changed {
            self.remeasure_key(&key, cx);
        }
    }

    fn toggle_set(set: &mut HashSet<String>, id: &str) {
        if !set.remove(id) {
            set.insert(id.to_string());
        }
    }

    fn remeasure_row(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        if row_ix < self.rows.len() {
            self.scroller.update(cx, |s, cx| {
                s.remeasure_items(row_ix..row_ix + 1, cx);
            });
        }
        cx.notify();
    }

    // Transient frames only change one segment's text. Let the full projection
    // handle structural changes, including a thinking summary appearing or vanishing.
    pub(super) fn update_stream(&mut self, segment: &Value, cx: &mut Context<Self>) -> bool {
        if !segment["request_user_input"].is_null() {
            return false;
        }
        if let Some(thread) = &self.thread {
            thread
                .pane
                .update(cx, |pane, cx| pane.update_stream(segment, cx));
        }
        let id = s(segment, "id");
        let key = match s(segment, "kind") {
            "assistant_message" | "plan" => format!("msg:{id}"),
            "reasoning" => format!("think:{id}"),
            "tool_call" => format!("tool:{id}"),
            _ => return false,
        };
        let Some(row) = self.all_rows.iter_mut().rev().find(|r| r.key == key) else {
            return false;
        };
        let text = s(segment, "content");
        let mut redraw = true;
        match &mut row.kind {
            RowKind::Assistant { content, .. } => text.clone_into(content),
            RowKind::Thinking { details, .. } => {
                if details.trim().is_empty() != text.trim().is_empty() {
                    return false;
                }
                text.clone_into(details);
                if !self.show_thinking || text.trim().is_empty() {
                    return true;
                }
            }
            RowKind::Tool { id, output, .. } => {
                *output = opt_s(&segment["tool_call"], "output");
                redraw = self.expanded_tools.contains_key(id);
            }
            _ => return false,
        }
        let Some(ix) = self.rows.iter().rposition(|r| r.key == key) else {
            // Hidden tools and subagent activity only need their stored text updated.
            return row.parent.is_some() || matches!(row.kind, RowKind::Tool { .. });
        };
        let invalid = self.selection.endpoint(&key) && !selection::extends(&self.rows[ix], row);
        self.rows[ix].kind.clone_from(&row.kind);
        if redraw {
            self.rows[ix].sync_text(&mut self.texts, cx);
            // An existing Markdown body remeasures itself when parsing finishes.
            if !matches!(row.kind, RowKind::Assistant { .. }) || !self.texts.contains_key(&key) {
                self.remeasure_row(ix, cx);
            }
        }
        if invalid {
            self.clear_selection(cx);
        }
        self.refresh_find(false, cx);
        true
    }

    fn sync_rows(&mut self, reset: bool, cx: &mut Context<Self>) {
        let next = filter_visible_rows(
            &self.all_rows,
            &self.expanded_tools,
            &self.expanded_groups,
            self.show_thinking,
            self.live_thinking.is_some(),
        );
        let previous = std::mem::take(&mut self.rows);
        let old: HashMap<_, _> = previous.iter().map(|row| (&row.key, row)).collect();
        let mut live = HashSet::new();
        let mut changed = Vec::new();
        for (ix, row) in next.iter().enumerate() {
            live.insert(&row.key);
            if !reset && old.get(&row.key).copied() == Some(row) {
                continue;
            }
            changed.push(ix);
            row.sync_text(&mut self.texts, cx);
        }
        // Transfer focus only when a new group replaces a standalone call.
        if let Some((key, _)) = &mut self.reading
            && !live.contains(key)
        {
            let group = format!("group:{key}");
            if live.contains(&group) && !old.contains_key(&group) {
                *key = group;
            }
        }
        if reset
            || previous
                .iter()
                .filter(|r| self.selection.endpoint(&r.key))
                .any(|r| {
                    !next
                        .iter()
                        .any(|n| n.key == r.key && selection::extends(r, n))
                })
        {
            self.clear_selection(cx);
        }
        self.texts.retain(|key, _| live.contains(key));
        self.expanded_groups.retain(|key| live.contains(key));
        self.expanded_tools
            .retain(|id, _| live.contains(&format!("tool:{id}")));

        // MessageScroller::splice handles both prepends and appends. Preserve
        // measured rows outside the changed range, including the reading anchor.
        self.scroller.update(cx, |scroller, cx| {
            if reset {
                scroller.reset(next.len(), cx);
                return;
            }
            let start = previous
                .iter()
                .zip(&next)
                .take_while(|(a, b)| a.key == b.key)
                .count();
            let suffix = previous[start..]
                .iter()
                .rev()
                .zip(next[start..].iter().rev())
                .take_while(|(a, b)| a.key == b.key)
                .count();
            let end = previous.len() - suffix;
            let inserted = next.len() - suffix - start;
            if start != end || inserted != 0 {
                // Splice resets anchors inside its range, even when an open result survives.
                let anchor = scroller.logical_scroll_top();
                let following = scroller.is_following_tail();
                scroller.splice(start..end, inserted, cx);
                if start == 0 && end == 0 && suffix > 0 && self.earlier.is_some() {
                    // The former first row no longer includes the pagination control.
                    scroller.remeasure_items(inserted..inserted + 1, cx);
                }
                if !following
                    && (start..end).contains(&anchor.item_ix)
                    && let Some(item_ix) = next
                        .iter()
                        .position(|r| r.key == previous[anchor.item_ix].key)
                {
                    scroller.scroll_to_offset(gpui::ListOffset { item_ix, ..anchor }, cx);
                }
            }
            for ix in changed {
                if ix < start || ix >= start + inserted {
                    scroller.remeasure_items(ix..ix + 1, cx);
                }
            }
        });
        self.rows = next;
        self.sync_thread(cx);
        self.refresh_find(false, cx);
        cx.notify();
    }

    fn new_text(key: &str, markdown: &str, cx: &mut Context<Self>) -> CachedText {
        let state = cx.new(|cx| {
            TextViewState::markdown(markdown, cx)
                .selectable(true)
                .hit_testable(true)
        });
        let obs_key = key.to_string();
        let sub = cx.observe(&state, move |this, state, cx| {
            if !this.selection.highlight_notified.remove(&state.entity_id()) {
                this.remeasure_key(&obs_key, cx);
            }
        });
        CachedText { state, _sub: sub }
    }

    fn markdown_style(theme: &Theme) -> TextViewStyle {
        let mut table = StyleRefinement::default();
        table.overflow.x = Some(Overflow::Scroll);
        let mut code_block = StyleRefinement::default();
        code_block.overflow.x = Some(Overflow::Scroll);
        let mut style = TextViewStyle {
            is_dark: theme.is_dark(),
            ..TextViewStyle::default()
        }
        .table(table)
        .table_head(StyleRefinement::default().text_color(theme.foreground))
        .code_block(code_block);
        // Code in a quote or other muted container otherwise inherits low-contrast text.
        if !theme.is_dark() {
            style.inline_code.color = Some(theme.foreground);
            style.code_block.text.color = Some(theme.foreground);
        }
        style
    }

    fn text_view(
        &self,
        ix: usize,
        state: &Entity<TextViewState>,
        enable_copy: bool,
        streaming: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let read_only = self.read_only;
        let diagrams = enable_copy && !read_only;
        let mut extensions = MarkdownExtensions::default()
            .parser_revision(if diagrams { 4 } else { 3 })
            .raw_html(false)
            .plugin(links::Links {
                view: cx.weak_entity(),
                text: state.downgrade(),
            })
            .plugin(crate::math::Math::Inline)
            .plugin(crate::math::Math::Display);
        if diagrams {
            extensions = extensions.plugin(crate::diagram::Mermaid(state.entity_id()));
        }
        let view = TextView::new(state)
            .selectable(true)
            .stream_fade(streaming)
            .style(Self::markdown_style(cx.theme()))
            .markdown_extensions(extensions)
            .link(move |link, _| {
                if read_only {
                    return None;
                }
                safe_http_url(link.url.as_ref()).map(|u| link.clone().url(u))
            })
            .on_link_click(|url, _, _, cx| {
                if let Some(safe) = safe_http_url(url.as_ref()) {
                    cx.open_url(&safe);
                }
            })
            .code_block_actions(move |block, _, cx| {
                render_code_actions(block.lang(), block.code(), enable_copy, cx)
            });
        self.selection
            .track(ix, self.rows[ix].key.clone(), state.clone(), view, cx)
    }

    // Only mounted rows have tab stops. Scroll and give the destination a
    // handle in the same frame so keyboard navigation crosses that boundary.
    fn read_row(
        &mut self,
        ix: usize,
        e: &gpui::KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if e.keystroke.modifiers.modified() || ix >= self.rows.len() {
            return;
        }
        let last = self.rows.len() - 1;
        let next = match e.keystroke.key.as_str() {
            "up" => ix.saturating_sub(1),
            "down" => (ix + 1).min(last),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        cx.stop_propagation();
        self.scroller.update(cx, |s, cx| s.scroll_to_item(next, cx));
        let focus = cx.focus_handle().tab_stop(true);
        focus.focus(w, cx);
        self.reading = Some((self.rows[next].key.clone(), focus));
        cx.notify();
    }

    pub(super) fn set_earlier(&mut self, earlier: Option<Earlier>, cx: &mut Context<Self>) {
        if self.earlier != earlier {
            self.earlier = earlier;
            if !self.rows.is_empty() {
                self.scroller
                    .update(cx, |s, cx| s.remeasure_items(0..1, cx));
            }
        }
    }

    fn earlier_button(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let state = self.earlier.as_ref()?;
        let label = if state.loading {
            "Loading earlier…"
        } else if state.error.is_some() {
            "Retry"
        } else {
            "Load earlier"
        };
        let epoch = self.epoch;
        let button = Button::new("older")
            .small()
            .label(label)
            .on_click(cx.listener(move |t, _, _, cx| {
                if epoch == t.epoch {
                    cx.emit(LoadEarlier);
                }
            }));
        Some(
            v_flex()
                .w_full()
                .items_center()
                .py_2()
                .px_4()
                .gap_1()
                .children(state.error.as_ref().map(|e| {
                    crate::ui::status(
                        "earlier-error",
                        format!("Could not load earlier messages. {e}"),
                    )
                    .text_color(crate::ui::colors(cx).error)
                    .text_xs()
                    .whitespace_normal()
                }))
                .child(crate::ui::chat_button(
                    button,
                    if state.error.is_some() {
                        "Retry loading earlier messages"
                    } else {
                        label
                    },
                    state.loading || state.disabled,
                ))
                .into_any_element(),
        )
    }

    fn retry_button(&self, turn: String, cx: &Context<Self>) -> AnyElement {
        let epoch = self.epoch;
        let button = Button::new("retry-turn")
            .small()
            .label("Retry")
            .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                if e.click_count() == 1 && this.epoch == epoch {
                    cx.emit(RetryTurn(turn.clone()));
                }
            }));
        crate::ui::chat_button(button, "Retry failed turn", !self.retry_enabled)
    }

    fn render_row(&mut self, ix: usize, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(ix) else {
            return div().into_any_element();
        };
        // ponytail: Main and pane share #messages. Keep the pane's rows after the main list.
        #[cfg(target_family = "wasm")]
        let dom_row = ix + if self.author.is_some() { 1 << 30 } else { 0 };
        // TextView installs the safe Markdown rules during layout. A collapsed
        // body has no TextView and must not start a default parse on its own.
        let collapsed = matches!(&row.kind, RowKind::Thinking { id, .. } if self.collapsed_thinking.contains(id));
        if !collapsed
            && !self.texts.contains_key(&row.key)
            && let Some(markdown) = row.markdown_source()
        {
            self.texts
                .insert(row.key.clone(), Self::new_text(&row.key, &markdown, cx));
        }
        let mut id = gpui::ElementId::from(format!("row-{}", row.key));
        if w.is_a11y_active() {
            // Orca remembers a removed object as defunct. Give a row a fresh
            // AT-SPI identity when it scrolls back into the virtual list.
            let mount = w.use_keyed_state(id, cx, |_, _| ());
            id = gpui::ElementId::View(mount.entity_id());
        }
        let is_tool = matches!(row.kind, RowKind::Tool { .. } | RowKind::ToolGroup(_));
        // Keep the handle from arrow navigation in the tab order after reading moves on.
        let state = w.use_keyed_state(format!("focus-{}", row.key), cx, |_, cx| {
            cx.focus_handle().tab_stop(true)
        });
        if let Some((key, handle)) = &self.reading
            && *key == row.key
        {
            if state.read(cx) != handle {
                state.update(cx, |saved, _| *saved = handle.clone());
            }
        } else if is_tool && state.read(cx).is_focused(w) {
            self.reading = Some((row.key.clone(), state.read(cx).clone()));
        }
        let focus = state.read(cx).clone();
        let cards = match &row.kind {
            RowKind::User {
                id, attachments, ..
            } if !attachments.is_empty() => {
                Some(self.render_user_attachments(id, attachments, w, cx))
            }
            _ => None,
        };
        let theme = cx.theme();
        let colors = transcript_colors(theme);

        let with_time = |mut label: String| {
            if let Some(meta) = &row.turn_header
                && !meta.is_empty()
            {
                label.push(' ');
                label.push_str(meta);
            }
            label
        };
        let tool_header = |button: gpui_base::Button, label: String, expanded: bool| {
            let label = with_time(label);
            let epoch = self.epoch;
            let toggle = || {
                let key = row.key.clone();
                cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                    if this.epoch != epoch {
                        return;
                    }
                    if let Some(id) = key.strip_prefix("tool:") {
                        this.toggle_tool(id, cx);
                    } else {
                        Self::toggle_set(&mut this.expanded_groups, &key);
                        this.sync_rows(false, cx);
                    }
                })
            };
            let accessible_toggle = toggle();
            let header = button
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                    gpui_base::GlobalState::suppress_text_selection(cx)
                })
                .track_focus(&focus)
                .debug_selector(|| "tool-toggle".into())
                .on_any_mouse_down(|_, w, _| w.prevent_default())
                .accessibility_label(label.clone())
                .aria_expanded(expanded)
                .focus_visible(|s| s.border_color(theme.primary))
                .on_click(toggle())
                .on_a11y_action(gpui::AccessibleAction::Click, move |_, w, cx| {
                    accessible_toggle(&gpui::ClickEvent::default(), w, cx)
                });
            #[cfg(target_family = "wasm")]
            let header = crate::browser::Control {
                item: header,
                label: label.into(),
                disabled: false,
                kind: crate::browser::Kind::Expanded(expanded),
                row: Some(dom_row),
                reading: Some(focus.clone()),
                track: gpui_base::Button::track_focus,
            };
            header
        };
        let message_copy = |id: String, text: &str| {
            copy_button(id, text.to_owned(), colors.muted)
                .opacity(0.)
                .group_hover("message", |s| s.opacity(1.))
                .focus(|s| s.opacity(1.))
        };
        let body: AnyElement = match &row.kind {
            RowKind::User {
                id,
                content,
                status,
                error,
                ..
            } => {
                let delivery = message_delivery(status, error.as_deref());
                let mut bubble = v_flex()
                    .max_w(relative(0.82))
                    .min_w_0()
                    .gap_1()
                    .rounded_xl()
                    .rounded_br_sm()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.accent)
                    .px_3p5()
                    .py_2()
                    .text_sm()
                    .text_color(theme.accent_foreground);
                if let Some(cached) = self.texts.get(&row.key) {
                    bubble = bubble.child(self.text_view(ix, &cached.state, false, false, cx));
                }
                bubble = bubble.children(cards);
                if let Some(note) = delivery {
                    let color = if status == "failed" {
                        colors.danger
                    } else {
                        colors.muted
                    };
                    bubble =
                        bubble.child(div().text_xs().text_color(color).child(note.to_string()));
                }
                v_flex()
                    .w_full()
                    .min_w_0()
                    .items_end()
                    .gap_0p5()
                    .pt_2()
                    .child(bubble)
                    .children(
                        (!content.is_empty())
                            .then(|| message_copy(format!("copy-u-{id}"), content)),
                    )
                    .into_any_element()
            }

            RowKind::Assistant {
                id,
                content,
                status,
                error,
                is_plan,
                retry,
            } => {
                let complete = status == "complete";
                let failed = status == "failed";
                let streaming = !complete && !failed;
                let mut col = v_flex().w_full().min_w_0().gap_1();
                if *is_plan {
                    col = col
                        .p_3()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(colors.card)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.muted)
                                .child("Plan"),
                        );
                }
                if !failed && (complete || !content.trim().is_empty()) {
                    if let Some(cached) = self.texts.get(&row.key) {
                        col = col.child(self.text_view(ix, &cached.state, complete, streaming, cx));
                    }
                } else if failed {
                    let msg = if !content.trim().is_empty() {
                        content.as_str()
                    } else {
                        error.as_deref().unwrap_or("Response failed.")
                    };
                    col = col.child(
                        div()
                            .text_sm()
                            .text_color(colors.danger)
                            .child(gpui::text!(id = format!("failure-{id}"), msg.to_string())),
                    );
                    if !content.trim().is_empty()
                        && let Some(err) = error
                            .as_deref()
                            .filter(|e| !e.trim().is_empty() && *e != content)
                    {
                        col = col.child(
                            div()
                                .text_sm()
                                .text_color(colors.danger)
                                .child(gpui::text!(id = format!("error-{id}"), err.to_string())),
                        );
                    }
                    if let Some(turn) = retry
                        && !self.read_only
                    {
                        col = col.child(h_flex().child(self.retry_button(turn.clone(), cx)));
                    }
                } else if self.live_thinking.is_none() {
                    col = col.child(
                        div()
                            .text_sm()
                            .italic()
                            .text_color(colors.muted)
                            .child("Thinking…"),
                    );
                }
                if complete && !content.is_empty() {
                    col = col.child(
                        h_flex()
                            .w_full()
                            .justify_end()
                            .child(message_copy(format!("copy-a-{id}"), content)),
                    );
                }
                col.into_any_element()
            }

            RowKind::ThinkingIndicator => div()
                .text_xs()
                .italic()
                .text_color(colors.muted)
                .child("Thinking…")
                .into_any_element(),

            RowKind::Thinking { id, details, .. } => {
                let (title, body) = summary_parts(details);
                let expanded = !collapsed;
                let mut col = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .key_context("ThinkingSummary");
                if body.is_empty() {
                    col = col.child(
                        div()
                            .text_xs()
                            .text_color(colors.muted)
                            .whitespace_normal()
                            .child(title.to_string()),
                    );
                } else {
                    let action = if expanded { "Collapse" } else { "Expand" };
                    let toggle = |tid: String| {
                        cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                            if e.click_count() == 1 {
                                Self::toggle_set(&mut this.collapsed_thinking, &tid);
                                this.refresh_find(false, cx);
                                if expanded {
                                    let key = format!("think:{tid}");
                                    if this.selection.endpoint(&key) {
                                        this.clear_selection(cx);
                                    }
                                    this.texts.remove(&key);
                                }
                                this.remeasure_row(ix, cx);
                            }
                        })
                    };
                    let accessible_toggle = toggle(id.clone());
                    let label = if title == "Thinking" {
                        format!("{action} thinking summary")
                    } else {
                        format!("{action} {title}")
                    };
                    col = col.child(
                        h_flex().w_full().min_w_0().child(
                            crate::ui::base_button(
                                gpui_base::Button::new(format!("think-{id}"))
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        gpui_base::GlobalState::suppress_text_selection(cx)
                                    })
                                    .text_xs()
                                    .px_1()
                                    .h_5()
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(gpui::transparent_black())
                                    .focus_visible(|s| s.border_color(theme.primary))
                                    .hover(|s| s.bg(theme.muted))
                                    .min_w_0()
                                    .max_w_full()
                                    .child(div().min_w_0().truncate().child(format!(
                                        "{} {title}",
                                        if expanded { "▾" } else { "▸" }
                                    )))
                                    .on_click(toggle(id.clone()))
                                    .on_a11y_action(
                                        gpui::AccessibleAction::Click,
                                        move |_, w, cx| {
                                            accessible_toggle(&gpui::ClickEvent::default(), w, cx)
                                        },
                                    ),
                                label,
                            )
                            .aria_expanded(expanded),
                        ),
                    );
                }
                if expanded && let Some(cached) = self.texts.get(&row.key) {
                    col = col.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .pl_3()
                            .border_l_2()
                            .border_color(theme.border)
                            .text_color(colors.muted)
                            .child(self.text_view(ix, &cached.state, false, false, cx)),
                    );
                }
                col.into_any_element()
            }

            RowKind::ToolGroup(summary) => {
                let expanded = self.expanded_groups.contains(&row.key);
                let (arrow, action) = if expanded {
                    ("▾", "Collapse")
                } else {
                    ("▸", "Expand")
                };
                let button = gpui_base::Button::new("toggle")
                    .text_xs()
                    .text_color(colors.muted)
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .hover(|s| s.bg(theme.muted))
                    .child(format!("{arrow}  {summary}"));
                h_flex()
                    .child(tool_header(button, format!("{action} {summary}"), expanded))
                    .into_any_element()
            }
            RowKind::Tool {
                id,
                title,
                detail,
                files,
                status,
                output,
                truncated,
                ..
            } => {
                let tool = self.expanded_tools.get(id);
                let expanded = tool.is_some();
                let badge = match status.as_str() {
                    "running" => Some(("Running", colors.info)),
                    "failed" => Some(("Failed", colors.danger)),
                    "yielded" => Some(("Yielded", colors.muted)),
                    _ => None,
                };
                let action = if expanded { "Collapse" } else { "Expand" };
                let heading = tool_summary(title);
                let shortened = heading != *title;
                let mut command = match files.first() {
                    Some(file) if detail.is_empty() => tool_summary(&file.label),
                    _ => tool_summary(detail),
                };
                if command == heading {
                    command.clear();
                }
                let mut label = format!("{action} {heading}");
                if !command.is_empty() {
                    label.push_str(", ");
                    label.push_str(&command);
                }
                if let Some((status, _)) = badge {
                    label.push_str(", ");
                    label.push_str(status);
                }
                let header = gpui_base::Button::new("toggle")
                    .items_start()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .cursor_pointer()
                    .text_xs()
                    .line_height(relative(1.5))
                    .child(div().text_color(colors.muted).child(if expanded {
                        "▾"
                    } else {
                        "▸"
                    }))
                    .child({
                        let text = div().min_w_0().text_color(colors.muted);
                        if expanded && !shortened && title != detail {
                            text.child(heading)
                        } else {
                            text.truncate().child(heading)
                        }
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.foreground)
                            .child(command),
                    )
                    .children(badge.map(|(label, color)| div().text_color(color).child(label)));
                let header = tool_header(header, label, expanded);
                let mut col = v_flex()
                    .id(SharedString::from(row.key.clone()))
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(header);
                if let Some(tool) = tool {
                    let mut body = v_flex().id("output").w_full().min_w_0().gap_1();
                    // Screen readers can skip a button's children. Put omitted text in the body.
                    if shortened && title != detail {
                        body = body.child(div().text_xs().child(gpui::text!(title.clone())));
                    }
                    let block = || {
                        div()
                            .w_full()
                            .min_w_0()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .px_2p5()
                            .py_1p5()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                    };
                    if !detail.is_empty() {
                        body = body.child(
                            block()
                                .id("detail")
                                .overflow_x_scroll()
                                .child(gpui::text!(detail.clone())),
                        );
                    }
                    for (i, file) in files.iter().enumerate() {
                        let mut item = v_flex()
                            .id(("file", i))
                            .w_full()
                            .min_w_0()
                            .gap_1()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .child(gpui::text!(file.label.clone()));
                        // ponytail: lay out each reported patch on expansion. Page it if large diffs stall the view.
                        if !file.diff.is_empty() {
                            let diff = gpui::StyledText::new(file.diff.clone())
                                .with_highlights(diff_highlights(&file.diff, &colors));
                            item = item.child(ToolScroll {
                                height: px(240.),
                                block: block().child(diff),
                                value: file.diff.clone(),
                            });
                        }
                        body = body.child(item);
                    }
                    let preview = || output.clone().map(SharedString::from);
                    let (text, notice) = match tool.as_ref().map(|read| &read.output) {
                        None => (preview(), truncated.then_some("Showing truncated preview.")),
                        Some(ToolOutput::Loading { .. }) => {
                            (preview(), Some("Loading full output…"))
                        }
                        Some(ToolOutput::Full(text)) => (Some(text.clone()), None),
                        Some(ToolOutput::Failed(message)) => (preview(), Some(*message)),
                    };
                    // ponytail: lay out the full text on demand. Page it if large outputs stall the view.
                    if let Some(out) = text.as_ref().filter(|o| !o.is_empty()) {
                        body = body.child(ToolScroll {
                            height: px(200.),
                            block: block().text_color(colors.muted).child(out.clone()),
                            value: out.clone(),
                        });
                    }
                    if let Some(notice) = notice {
                        body = body.child(
                            LiveRegion::new("output-status", notice)
                                .text_xs()
                                .text_color(colors.muted),
                        );
                    }
                    #[cfg(target_family = "wasm")]
                    let body = {
                        let mut lines = Vec::new();
                        if shortened && title != detail {
                            lines.push(title.as_str());
                        }
                        lines.push(detail.as_str());
                        for file in files {
                            lines.extend([file.label.as_ref(), file.diff.as_ref()]);
                        }
                        lines.extend(text.as_deref());
                        lines.extend(notice);
                        lines.retain(|line| !line.is_empty());
                        crate::browser::Control {
                            item: body,
                            label: lines.join("\n").into(),
                            disabled: false,
                            kind: crate::browser::Kind::ToolOutput,
                            row: Some(dom_row),
                            reading: None,
                            track: gpui::InteractiveElement::track_focus,
                        }
                    };
                    col = col.child(body);
                }
                col.into_any_element()
            }

            RowKind::Peer {
                target,
                direction,
                sender,
                content,
            } => {
                let heading = match direction {
                    Direction::To => format!("→ Sent to {sender}"),
                    Direction::From => format!("← {sender}"),
                    Direction::Launch => sender.clone(),
                };
                let label = div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading);
                let heading = if let Some(peer) = target
                    && !self.read_only
                {
                    let epoch = self.epoch;
                    let open = |peer: PeerChat| {
                        cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                            if e.click_count() == 1 && this.epoch == epoch {
                                cx.emit(peer.clone());
                            }
                        })
                    };
                    let accessible = open(peer.clone());
                    let button = gpui_base::Button::new(format!("open-{}", row.key))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            gpui_base::GlobalState::suppress_text_selection(cx)
                        })
                        .min_w_0()
                        .px_1()
                        .py_0p5()
                        .cursor_pointer()
                        .text_color(colors.accent)
                        .rounded_sm()
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .hover(|s| s.underline())
                        .focus_visible(|s| s.border_color(theme.primary))
                        .child(label.line_height(gpui::relative(1.5)))
                        .on_click(open(peer.clone()))
                        .on_a11y_action(gpui::AccessibleAction::Click, move |_, w, cx| {
                            accessible(&gpui::ClickEvent::default(), w, cx)
                        });
                    let label = format!("Open {sender}");
                    crate::ui::base_button(button, label).into_any_element()
                } else {
                    label.into_any_element()
                };
                let mut card = v_flex()
                    .id(SharedString::from(row.key.clone()))
                    .role(gpui::Role::Group)
                    .aria_label(match direction {
                        Direction::To => format!("Message sent to {sender}"),
                        Direction::From => format!("Message from {sender}"),
                        Direction::Launch => sender.clone(),
                    })
                    .w_full()
                    .min_w_0()
                    .gap_1p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(if *direction == Direction::To {
                        theme.primary
                    } else {
                        theme.border
                    })
                    .bg(colors.card)
                    .px_3p5()
                    .py_2()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(heading)
                            .children((!content.is_empty()).then(|| {
                                copy_button(
                                    format!("copy-{}", row.key),
                                    content.clone(),
                                    colors.muted,
                                )
                            })),
                    );
                if let Some(cached) = self.texts.get(&row.key) {
                    card = card.child(self.text_view(ix, &cached.state, true, false, cx));
                }
                card.into_any_element()
            }

            RowKind::Notice { text, warning } => h_flex()
                .id(SharedString::from(row.key.clone()))
                .role(gpui::Role::Status)
                .aria_label(text.clone())
                .w_full()
                .min_w_0()
                .items_start()
                .gap_1p5()
                .py_0p5()
                .text_xs()
                .text_color(colors.muted)
                .children(warning.then(|| div().text_color(colors.warning).child("⚠")))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .children(text.lines().map(|line| {
                            div().min_w_0().whitespace_normal().child(line.to_owned())
                        })),
                )
                .into_any_element(),
        };

        let mut wrapper = v_flex()
            .group("message")
            .w_full()
            .max_w(px(840.))
            .mx_auto()
            .px_4()
            .min_w_0()
            .gap_1();
        if self.active_match() == Some(row.key.as_str()) {
            wrapper = wrapper
                .bg(colors.accent.opacity(0.16))
                .border_l_2()
                .border_color(colors.accent);
        }
        if let Some(meta) = &row.turn_header {
            wrapper = wrapper.pt_2().child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(div().text_sm().text_color(colors.accent).child("✦"))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("Spark"),
                    )
                    .children((!meta.is_empty()).then(|| {
                        div()
                            .min_w_0()
                            .text_xs()
                            .text_color(colors.muted)
                            .child(meta.clone())
                    })),
            );
        }
        let content_el = if let Some(parent) = &row.parent {
            v_flex()
                .id(format!("activity-{}", row.key))
                .role(gpui::Role::Group)
                .aria_label(format!("Activity of {}", parent.label))
                .w_full()
                .min_w_0()
                .pl_8()
                .child(
                    v_flex()
                        .min_w_0()
                        .border_l_2()
                        .border_color(theme.border)
                        .pl_3()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .truncate()
                                .text_color(colors.muted)
                                .child(parent.label.clone()),
                        )
                        .child(body),
                )
                .into_any_element()
        } else if row.indented {
            div()
                .w_full()
                .min_w_0()
                .pl_5()
                .child(body)
                .into_any_element()
        } else {
            body
        };
        let mut wrapper = wrapper
            .id(id)
            .on_key_down(cx.listener(move |this, e, w, cx| this.read_row(ix, e, w, cx)));
        if !is_tool {
            let text = with_time(row.reading_text(collapsed, self.author.as_deref()));
            wrapper = wrapper
                .tab_index(0)
                .track_focus(&focus)
                .role(gpui::Role::Group)
                .aria_label(text.clone())
                .on_any_mouse_down(|_, w, _| w.prevent_default())
                .focus_visible(|s| s.border_l_2().border_color(theme.primary));
            #[cfg(target_family = "wasm")]
            return crate::browser::Control {
                item: wrapper.child(content_el),
                label: text.into(),
                disabled: false,
                kind: crate::browser::Kind::Message,
                row: Some(dom_row),
                reading: Some(focus.clone()),
                track: gpui::InteractiveElement::track_focus,
            }
            .into_any_element();
        }
        wrapper.child(content_el).into_any_element()
    }
}

impl Render for Transcript {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let scroller = MessageScroller::new(
            "spark-transcript-scroller",
            self.scroller.clone(),
            move |ix, w, cx| {
                entity.update(cx, |this, cx| {
                    let row = this.render_row(ix, w, cx);
                    if ix == 0
                        && let Some(button) = this.earlier_button(cx)
                    {
                        return v_flex().child(button).child(row).into_any_element();
                    }
                    row
                })
            },
        )
        .flex_1()
        .min_h_0()
        .w_full()
        .with_row_style(StyleRefinement::default().pb_2())
        .jump_button(false);

        // The cached view lays out its contents as a separate root.
        let mut root = v_flex()
            .key_context("Transcript")
            .flex_1()
            .min_h_0()
            .size_full()
            .min_w_0();
        // The workspace still paints a dark background and supplies pale patch context.
        let theme = cx.theme();
        if !theme.is_dark() {
            root = root.bg(theme.background).text_color(theme.foreground);
        }
        let wide = window.viewport_size().width >= px(1024.);
        root = root.children(self.tabs(wide, cx));
        if self.has_thinking && !self.read_only {
            // Another window can hide the row containing keyboard focus.
            if !self.show_thinking
                && window
                    .context_stack()
                    .iter()
                    .any(|k| k.contains("ThinkingSummary"))
            {
                self.thinking_focus.focus(window, cx);
            }
            let label = if self.show_thinking {
                "Hide thinking"
            } else {
                "Show thinking"
            };
            root = root.child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .max_w(px(840.))
                    .mx_auto()
                    .px_4()
                    .py_1()
                    .justify_end()
                    .child(
                        Button::new(label)
                            .track_focus(&self.thinking_focus)
                            .ghost()
                            .xsmall()
                            .label(label)
                            .accessibility_label(label)
                            .disabled(self.thinking_busy)
                            .on_click(cx.listener(|this, e: &gpui::ClickEvent, _, cx| {
                                if e.click_count() == 1 {
                                    this.toggle_show_thinking(cx);
                                }
                            })),
                    ),
            );
        }
        let mut main = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(self.find_bar(cx));
        if self.rows.is_empty() {
            main = main.children(self.earlier_button(cx));
        }
        main = main.child(self.selection_host(scroller, cx));
        if !self.rows.is_empty() && !self.scroller.read(cx).is_following_tail() {
            let label = "Jump to bottom";
            let button = Button::new("jump-to-bottom")
                .small()
                .label(label)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.scroller
                        .update(cx, MessageScrollerState::scroll_to_end);
                }));
            main = main.child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .justify_end()
                    .px_6()
                    .py_2()
                    .child(crate::ui::chat_button(button, label, false)),
            );
        }
        let mut panes = h_flex().w_full().flex_1().min_h_0().min_w_0();
        if let Some(thread) = &self.thread {
            if wide && thread.split {
                panes = panes.child(
                    main.border_r_1()
                        .border_color(cx.theme().border)
                        .contain_text_selection("transcript-main"),
                );
            }
            panes = panes.child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(thread.pane.clone())
                    .contain_text_selection("transcript-thread"),
            );
        } else {
            panes = panes.child(main.contain_text_selection("transcript-main"));
        }
        root = root.child(panes);
        if self.author.is_none() && (cfg!(target_family = "wasm") || window.is_a11y_active()) {
            // Start quiet on each visit. Keep one status object until we leave,
            // then give it a fresh ID because Orca remembers removed objects.
            let mount = window.use_state(cx, |_, _| self.reply = None);
            #[cfg(target_family = "wasm")]
            crate::browser::announce(self.reply.as_deref());
            if window.is_a11y_active() {
                root = root.child(
                    LiveRegion::new(
                        ("reply", mount.entity_id()),
                        self.reply.clone().unwrap_or_default(),
                    )
                    .absolute()
                    .size_0()
                    .overflow_hidden(),
                );
            }
        }
        if let Some((elapsed, tokens)) = self.live_thinking {
            root = root.child(
                div()
                    .id("transcript-live-thinking")
                    .role(gpui::Role::Status)
                    .aria_label("Thinking")
                    .flex_shrink_0()
                    .w_full()
                    .max_w(px(840.))
                    .mx_auto()
                    .px_4()
                    .py_1()
                    .text_xs()
                    .italic()
                    .whitespace_normal()
                    .text_color(cx.theme().muted_foreground)
                    .child(live_thinking_text(elapsed, tokens)),
            );
        }
        root
    }
}

impl Transcript {
    fn render_user_attachments(
        &self,
        turn_id: &str,
        attachments: &[UserAttachment],
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let epoch = self.epoch;
        let any_busy = self.sent.as_ref().is_some_and(|s| s.busy);
        let multi = attachments.len() > 1;
        let mut list = v_flex().w_full().min_w_0().gap_1();

        for (att_ix, entry) in attachments.iter().enumerate() {
            let theme = cx.theme();
            let label = attachment_label(entry, att_ix, multi);
            let UserAttachment::Valid(att) = entry else {
                list = list.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(format!("{label} · Unavailable attachment")),
                );
                continue;
            };

            let active = self
                .sent
                .as_ref()
                .filter(|s| s.turn == turn_id && s.file == *att);
            let inline = (self.images && !self.read_only && att.previewable()).then(|| {
                let mut created = false;
                let state = w.use_keyed_state(
                    format!("inline:{epoch}:{turn_id}:{att_ix}:{att:?}"),
                    cx,
                    |_, cx| {
                        created = true;
                        cx.on_release(|inline: &mut Inline, cx| {
                            if let Some(image) = inline.image.take() {
                                cx.drop_image(image, None);
                            }
                        })
                        .detach();
                        Inline::default()
                    },
                );
                if created {
                    cx.emit(FileEvent {
                        epoch,
                        turn: turn_id.to_owned(),
                        file: att.clone(),
                        preview: Some(state.downgrade()),
                    });
                }
                state
            });
            let theme = cx.theme();
            let image = inline
                .as_ref()
                .and_then(|state| state.read(cx).image.as_ref());
            let notice = active
                .and_then(|s| s.notice)
                .or_else(|| inline.as_ref().and_then(|state| state.read(cx).error));
            let meta = format!("{} · {}", file_size(att.size_bytes), att.media_type);
            let a11y_suffix = attachment_a11y_suffix(&label, att, notice);

            let file_btn = |kind: &'static str,
                            text: &'static str,
                            preview: Option<gpui::WeakEntity<Inline>>| {
                let turn = turn_id.to_owned();
                let file = att.clone();
                Button::new(SharedString::from(format!(
                    "att-{kind}:{turn_id}:{}:{att_ix}",
                    att.id
                )))
                .ghost()
                .xsmall()
                .label(if multi {
                    format!("{text} #{}", att_ix + 1)
                } else {
                    text.to_owned()
                })
                .accessibility_label(format!("{text} {a11y_suffix}"))
                .disabled(any_busy)
                .on_click(cx.listener(
                    move |_, event: &gpui::ClickEvent, _, cx| {
                        if event.click_count() == 1 {
                            cx.emit(FileEvent {
                                epoch,
                                turn: turn.clone(),
                                file: file.clone(),
                                preview: preview.clone(),
                            });
                        }
                    },
                ))
            };

            let mut actions = h_flex().flex_wrap().gap_1();
            if let Some(state) = &inline
                && state.read(cx).error.is_some()
            {
                actions = actions.child(file_btn(
                    "preview",
                    "Retry preview",
                    Some(state.downgrade()),
                ));
            }
            let expanded = inline.as_ref().is_some_and(|state| state.read(cx).expanded);
            if let Some(state) = &inline
                && image.is_some_and(|image| image.size(0).height.0 > 168)
            {
                let label = if expanded { "Shrink" } else { "Expand" };
                let key = format!("user:{turn_id}");
                let state = state.downgrade();
                actions = actions.child(
                    Button::new(format!("resize:{turn_id}:{att_ix}"))
                        .debug_selector(|| "resize-sent-image".into())
                        .ghost()
                        .xsmall()
                        .label(label)
                        .accessibility_label(format!("{label} {a11y_suffix}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let _ = state.update(cx, |inline, cx| {
                                inline.expanded = !inline.expanded;
                                cx.notify();
                            });
                            this.remeasure_key(&key, cx);
                        })),
                );
            }
            actions = actions.child(file_btn("save", SAVE_LABEL, None));

            let mut card = v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .px_2()
                .py_1p5()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(label),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(meta),
                )
                .children((!self.read_only).then_some(actions));

            if let Some(render_img) = image {
                card = card.child(
                    img(ImageSource::Render(render_img.clone()))
                        .id(SharedString::from(format!(
                            "att-img:{turn_id}:{}:{att_ix}",
                            att.id
                        )))
                        .max_h(px(if expanded { 360. } else { 168. }))
                        .max_w_full()
                        .object_fit(ObjectFit::Contain)
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border),
                );
            }
            if let Some(msg) = notice {
                card = card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_xs()
                        .whitespace_normal()
                        .text_color(theme.muted_foreground)
                        .child(msg),
                );
            }
            list = list.child(card);
        }
        list.into_any_element()
    }
}

// ---------------------------------------------------------------------------
// Wire projection + safe Markdown helpers
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
enum UserAttachment {
    Valid(Attachment),
    Invalid { name: String },
}

fn parse_attachments(val: &Value) -> Vec<UserAttachment> {
    val.get("attachments")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| {
                    serde_json::from_value::<Attachment>(a.clone())
                        .ok()
                        .filter(Attachment::valid)
                        .map(UserAttachment::Valid)
                        .unwrap_or_else(|| UserAttachment::Invalid {
                            name: opt_s(a, "filename").unwrap_or_else(|| "Attachment".into()),
                        })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn attachment_label(entry: &UserAttachment, ix: usize, multi: bool) -> String {
    let name = match entry {
        UserAttachment::Valid(att) => att.filename.as_str(),
        UserAttachment::Invalid { name } => name.as_str(),
    };
    if multi {
        format!("#{} {name}", ix + 1)
    } else {
        name.to_owned()
    }
}

fn attachment_a11y_suffix(label: &str, att: &Attachment, notice: Option<&str>) -> String {
    let short_id: String = att.id.chars().take(8).collect();
    match notice {
        Some(msg) => format!(
            "{label} ({short_id} · {} · {} B) · {msg}",
            att.media_type, att.size_bytes
        ),
        None => format!(
            "{label} ({short_id} · {} · {} B)",
            att.media_type, att.size_bytes
        ),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Subagent {
    id: String,
    label: SharedString,
}

#[derive(Clone, PartialEq, Eq)]
struct Row {
    key: String,
    parent: Option<Arc<Subagent>>,
    indented: bool,
    turn_header: Option<SharedString>,
    kind: RowKind,
}

#[derive(Clone, PartialEq, Eq)]
enum Direction {
    From,
    To,
    Launch,
}

#[derive(Clone, PartialEq, Eq)]
enum RowKind {
    User {
        id: String,
        content: String,
        status: String,
        error: Option<String>,
        attachments: Vec<UserAttachment>,
    },
    Assistant {
        id: String,
        content: String,
        status: String,
        error: Option<String>,
        is_plan: bool,
        retry: Option<String>,
    },
    Thinking {
        id: String,
        details: String,
        status: String,
    },
    ThinkingIndicator,
    ToolGroup(String),
    Tool {
        kind: String,
        id: String,
        title: String,
        detail: String,
        files: Vec<ToolFile>,
        status: String,
        output: Option<String>,
        truncated: bool,
    },
    Peer {
        target: Option<PeerChat>,
        direction: Direction,
        sender: String,
        content: String,
    },
    Notice {
        text: String,
        warning: bool,
    },
}

impl Row {
    fn reading_text(&self, collapsed: bool, pane_author: Option<&str>) -> String {
        let body = self.body_text(collapsed);
        match self.kind {
            RowKind::User { .. } => format!("You · {body}"),
            RowKind::Assistant { .. } => {
                let author = self
                    .parent
                    .as_ref()
                    .map(|p| p.label.as_ref())
                    .or(pane_author)
                    .unwrap_or("Spark");
                format!("{author} · {body}")
            }
            _ => body,
        }
    }

    fn body_text(&self, collapsed: bool) -> String {
        match &self.kind {
            RowKind::User {
                content,
                attachments,
                status,
                error,
                ..
            } => {
                let mut text = content.clone();
                for a in attachments {
                    text.push_str(&format!(" · {}", attachment_label(a, 0, false)));
                }
                if let Some(note) = message_delivery(status, error.as_deref()) {
                    text.push_str(&format!(" · {note}"));
                }
                text
            }
            RowKind::Assistant {
                content,
                status,
                error,
                ..
            } => {
                if status == "failed" && content.trim().is_empty() {
                    return error.as_deref().unwrap_or("Response failed.").to_owned();
                }
                let mut text = content.clone();
                if status == "failed"
                    && let Some(e) = error.as_deref().filter(|e| *e != content)
                {
                    text.push_str(&format!(" · {e}"));
                }
                text
            }
            RowKind::Thinking { details, .. } if collapsed => summary_parts(details).0.into(),
            RowKind::Thinking { details, .. } => details.clone(),
            RowKind::ThinkingIndicator => "Thinking…".into(),
            RowKind::Notice { text, .. } => text.clone(),
            RowKind::Peer {
                sender,
                content,
                direction,
                ..
            } => {
                let direction = match direction {
                    Direction::To => "To",
                    Direction::From => "From",
                    Direction::Launch => "Remote work",
                };
                format!("{direction} {sender} · {content}")
            }
            RowKind::Tool { title, .. } | RowKind::ToolGroup(title) => title.clone(),
        }
    }

    fn sync_text(&self, texts: &mut HashMap<String, CachedText>, cx: &mut Context<Transcript>) {
        // Unseen rows keep their latest content without starting a parser.
        if let Some(cached) = texts.get(&self.key) {
            if let Some(markdown) = self.markdown_source() {
                cached.state.update(cx, |s, cx| s.set_text(&markdown, cx));
            } else {
                texts.remove(&self.key);
            }
        }
    }

    fn markdown_source(&self) -> Option<String> {
        match &self.kind {
            RowKind::User { content, .. } if !content.is_empty() => Some(typed_markdown(content)),
            RowKind::Assistant {
                content, status, ..
            } if status != "failed" && (status == "complete" || !content.trim().is_empty()) => {
                Some(if status == "complete" {
                    fence_if_raw_json(content)
                } else {
                    content.clone()
                })
            }
            RowKind::Thinking { details, .. } => {
                let (_, body) = summary_parts(details);
                (!body.is_empty()).then(|| body.to_owned())
            }
            RowKind::Peer { content, .. } if !content.is_empty() => Some(content.clone()),
            _ => None,
        }
    }
}

fn s<'a>(val: &'a Value, key: &str) -> &'a str {
    val.get(key).and_then(Value::as_str).unwrap_or("")
}

fn opt_s(val: &Value, key: &str) -> Option<String> {
    let text = s(val, key).trim();
    (!text.is_empty()).then(|| text.to_string())
}

// Incoming events identify their sender in source. Outgoing segments carry a recipient.
fn peer_message(peer: &Value, source: Option<&str>, content: String) -> RowKind {
    let id = s(peer, "conversation_id");
    let path = s(peer, "project_path");
    let handle = s(peer, "conversation_handle");
    let mut sender = opt_s(peer, "title")
        .or_else(|| opt_s(peer, "conversation_handle"))
        .or_else(|| opt_s(peer, "label"))
        .unwrap_or_else(|| "Peer".into());
    if !handle.is_empty() && handle != sender {
        sender = if handle.contains('@') {
            format!("{sender} ({handle})")
        } else {
            format!("{sender} @{handle}")
        };
    }
    // Remote IDs and titles can coincide with local chats. Keep the origin visible.
    let remote = !peer["environment_id"].is_null()
        || !peer["environment_label"].is_null()
        || handle.contains('@')
        || source.is_some_and(|s| s.contains('@'));
    if remote {
        sender = match opt_s(peer, "environment_label").or_else(|| opt_s(peer, "environment_id")) {
            Some(label) => format!("Remote · {label} · {sender}"),
            None => format!("Remote · {sender}"),
        };
    }
    // Remote deliveries use handle@machine as their source. Never infer a
    // destination from display text or try a remote ID on the local server.
    let target = (|| {
        let (machine, bare, expected) = if remote {
            let machine = peer["environment_id"].as_str()?;
            let (bare, suffix) = handle.split_once('@')?;
            if suffix != machine || !crate::api::valid_segment(machine) {
                return None;
            }
            (Some(machine.to_owned()), bare, handle)
        } else {
            (None, handle, id)
        };
        (peer["conversation_kind"] == "chat"
            && crate::api::valid_segment(id)
            && !path.trim().is_empty()
            && !bare.trim().is_empty()
            && source.is_none_or(|s| s == expected))
        .then(|| PeerChat {
            machine,
            id: id.into(),
            path: path.into(),
            handle: Some(bare.into()),
        })
    })();
    RowKind::Peer {
        target,
        sender,
        direction: if source.is_none() {
            Direction::To
        } else {
            Direction::From
        },
        content,
    }
}

fn row(key: String, indented: bool, kind: RowKind) -> Row {
    Row {
        key,
        indented,
        turn_header: None,
        parent: None,
        kind,
    }
}

fn message_delivery<'a>(status: &str, error: Option<&'a str>) -> Option<&'a str> {
    match status {
        "queued" => Some("Queued · starts when the current turn ends"),
        "delivered" => Some("Sent into the running turn"),
        "delivery_pending" => Some("Sending into the running turn…"),
        "failed" => Some(error.unwrap_or("Not sent")),
        _ => None,
    }
}

// An inbox batch is a user turn when idle or a user_message segment during a turn.
fn push_inbox(rows: &mut Vec<Row>, source: &Value, status: &str) -> bool {
    let Some(events) = source["inbox_events"]
        .as_array()
        .filter(|events| !events.is_empty())
    else {
        return false;
    };
    let id = s(source, "id");
    for (i, ev) in events.iter().enumerate() {
        let ev_id = opt_s(ev, "id").unwrap_or_else(|| format!("{id}:{i}"));
        let payload = &ev["payload"];
        let message = s(payload, "message");
        let with_message = |mut title: String| {
            if !message.trim().is_empty() {
                title.push('\n');
                title.push_str(message);
            }
            title
        };
        let key = format!("inbox:{ev_id}");
        // A batch can mix peer messages with user replies and runtime events.
        let kind = match s(ev, "kind") {
            "thread.message" if !message.trim().is_empty() => peer_message(
                &payload["sender"],
                Some(s(ev, "source")),
                message.to_owned(),
            ),
            // Never split the delivery prompt on event markers. They can occur
            // inside a peer's message, and the prompt includes raw external data.
            other => RowKind::Notice {
                text: match other {
                    "thread.message" => "Peer message unavailable".into(),
                    "user.response" => match opt_s(payload, "question") {
                        Some(question) if !message.trim().is_empty() => {
                            format!("Inbox question · {question}\nReply · {message}")
                        }
                        _ => with_message("User replied in Inbox".into()),
                    },
                    "human.message" => with_message("User message".into()),
                    "trigger.fired" => match opt_s(payload, "trigger_name") {
                        Some(name) => {
                            let mut title = format!("Trigger fired · {name}");
                            if let Some(kind) = opt_s(payload, "source_type") {
                                title.push_str(&format!(" ({kind})"));
                            }
                            with_message(title)
                        }
                        None => "Trigger fired".into(),
                    },
                    _ => "Inbox event".into(),
                },
                warning: false,
            },
        };
        rows.push(row(key, false, kind));
    }
    // A restart can leave delivery uncertain. Keep raw diagnostics off the card.
    if let Some(text) = message_delivery(
        status,
        Some("Delivery unconfirmed. Check before resending."),
    ) {
        rows.push(row(
            format!("inbox-status:{id}"),
            false,
            RowKind::Notice {
                text: text.into(),
                warning: status == "failed",
            },
        ));
    }
    true
}

// Older chats may retain a workflow marker after its record has disappeared.
fn workflow_notice(seg: &Value, workflows: &Workflows) -> Option<String> {
    let kind = s(seg, "kind");
    let label = match kind {
        "flow_run_request" => "Workflow request",
        "flow_launch" => "Workflow launch",
        "run_recovery" => "Run recovery",
        _ => return None,
    };
    let fallback = || Some(format!("Historical {}", label.to_ascii_lowercase()));
    let id = seg["artifact_id"].as_str().filter(|id| !id.is_empty())?;
    let Some(record) = workflows.get(kind, id, s(seg, "turn_id")) else {
        return fallback();
    };
    let mut flow = opt_s(record, "flow_name");
    let (title, fields): (_, &[&str]) = if kind == "run_recovery" {
        let Some(run) = opt_s(record, "source_run_id") else {
            return fallback();
        };
        let action = match s(record, "operation") {
            "continue" => match opt_s(record, "start_node") {
                Some(node) => format!("Continue {run} from {node}"),
                None => format!("Continue {run}"),
            },
            "retry" => format!("Retry {run}"),
            _ => return fallback(),
        };
        (action, &["result_run_id", "recovery_error"])
    } else {
        let Some(summary) = opt_s(record, "summary").or_else(|| flow.take()) else {
            return fallback();
        };
        if kind == "flow_run_request" {
            (summary, &["run_id", "review_message", "launch_error"])
        } else {
            (summary, &["run_id", "launch_error"])
        }
    };
    let mut text = format!("{label} · {title}");
    if let Some(status) = opt_s(record, "status") {
        text.push_str(&format!(" ({})", status.replace('_', " ")));
    }
    let detail = flow
        .into_iter()
        .chain(fields.iter().filter_map(|key| opt_s(record, key)))
        .collect::<Vec<_>>()
        .join(" · ");
    if !detail.is_empty() {
        text.push('\n');
        text.push_str(&detail);
    }
    Some(text)
}

fn turn_metadata(turn: &Value, segments: &[&Value]) -> String {
    use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};
    let parse = |raw: &str| OffsetDateTime::parse(raw, &Rfc3339).ok();
    let Some(start) = parse(s(turn, "timestamp"))
        .or_else(|| segments.iter().find_map(|seg| parse(s(seg, "timestamp"))))
    else {
        return String::new();
    };
    let Some(utc) = start.checked_to_offset(UtcOffset::UTC) else {
        return String::new();
    };
    let mut meta = format!("· {:02}:{:02} UTC", utc.hour(), utc.minute());
    // Later peer messages and lifecycle events can be attached to a finished turn.
    if turn["status"] == "complete"
        && let Some(last) = segments.iter().rev().find(|seg| {
            matches!(
                s(seg, "kind"),
                "assistant_message" | "plan" | "tool_call" | "reasoning"
            )
        })
        && let Some(end) = parse(s(last, "completed_at"))
        && let Ok(seconds) = u64::try_from((end - start).whole_seconds())
        && seconds > 0
    {
        meta.push_str(&format!(" · worked {}", format_elapsed(seconds)));
    }
    meta
}

fn build_all_rows(
    turns: &[&Value],
    segments: &[&Value],
    workflows: &Workflows,
) -> (Vec<Row>, bool) {
    // A provider can reuse call IDs in the next turn. Group before walking so
    // even activity received before its call stays in the right thread.
    let mut threads: HashMap<(&str, &str), Vec<&Value>> = HashMap::new();
    for &seg in segments {
        let tid = s(seg, "turn_id");
        if !tid.is_empty() {
            let parent = s(seg, "parent_call_id").trim();
            let parent = if parent.is_empty() {
                s(&seg["tool_call"], "parent_call_id").trim()
            } else {
                parent
            };
            threads.entry((tid, parent)).or_default().push(seg);
        }
    }

    let mut rows = Vec::new();
    let mut has_thinking = false;

    for &turn in turns {
        let tid = s(turn, "id");
        let id = tid.to_string();
        let kind = s(turn, "kind");
        let role = s(turn, "role");
        let content = s(turn, "content").to_string();
        let status = opt_s(turn, "status").unwrap_or_else(|| "complete".into());
        let error = opt_s(turn, "error");

        if kind == "mode_change" {
            let text = if content == "plan" {
                "Switched to Plan mode"
            } else {
                "Switched to Chat mode"
            };
            rows.push(row(
                format!("notice:{id}"),
                false,
                RowKind::Notice {
                    text: text.into(),
                    warning: false,
                },
            ));
            continue;
        }
        if kind == "remote_launch" && turn["remote_work"].is_object() {
            let work = &turn["remote_work"];
            let machine = s(work, "environment_id");
            let path = s(work, "project_path");
            let target = s(work, "target_id");
            let summary = match s(work, "summary") {
                "" => target,
                name => name,
            };
            let label = match s(work, "environment_label") {
                "" => machine,
                name => name,
            };
            let link = matches!(s(work, "kind"), "chat" | "mission")
                && crate::api::valid_segment(machine)
                && crate::api::valid_segment(target)
                && !path.trim().is_empty();
            rows.push(row(
                format!("notice:{id}"),
                false,
                RowKind::Peer {
                    direction: Direction::Launch,
                    sender: format!("{summary} · {label}"),
                    content,
                    target: link.then(|| PeerChat {
                        machine: Some(machine.into()),
                        id: target.into(),
                        path: path.into(),
                        handle: None,
                    }),
                },
            ));
            continue;
        }
        if kind == "notice" || kind == "remote_launch" {
            rows.push(row(
                format!("notice:{id}"),
                false,
                RowKind::Notice {
                    text: content,
                    warning: false,
                },
            ));
            continue;
        }
        if role == "user" {
            if push_inbox(&mut rows, turn, &status) {
                continue;
            }
            let attachments = parse_attachments(turn);
            rows.push(row(
                format!("user:{id}"),
                false,
                RowKind::User {
                    id,
                    content,
                    status,
                    error,
                    attachments,
                },
            ));
            continue;
        }
        if role != "assistant" {
            continue;
        }

        let start = rows.len();
        let roots = threads.remove(&(tid, "")).unwrap_or_default();
        let meta = turn_metadata(turn, &roots);
        if !roots.is_empty() {
            let mut pending: Vec<_> = roots.into_iter().rev().map(|seg| (seg, None)).collect();
            let mut agent_number = 0;
            while let Some((seg, parent)) = pending.pop() {
                let row = |key, indented, kind| Row {
                    parent: parent.clone(),
                    ..row(key, indented, kind)
                };
                let sid = s(seg, "id").to_string();
                let skind = s(seg, "kind");
                // Even a malformed question must never reach a message or Copy action.
                let notice =
                    if skind == "request_user_input" || !seg["request_user_input"].is_null() {
                        Some(question_history_notice(seg))
                    } else {
                        workflow_notice(seg, workflows).map(|text| (text, false))
                    };
                if let Some((text, warning)) = notice {
                    rows.push(row(
                        format!("notice:{sid}"),
                        true,
                        RowKind::Notice { text, warning },
                    ));
                    continue;
                }
                let raw_status = opt_s(seg, "status").unwrap_or_else(|| "complete".into());
                let seg_status = if raw_status == "running" {
                    "streaming".into()
                } else {
                    raw_status.clone()
                };
                let seg_content = s(seg, "content").to_string();
                let seg_err = opt_s(seg, "error");
                match skind {
                    "assistant_message" | "plan" => rows.push(row(
                        format!("msg:{sid}"),
                        true,
                        RowKind::Assistant {
                            id: sid,
                            content: seg_content,
                            status: seg_status,
                            error: seg_err,
                            is_plan: skind == "plan",
                            retry: None,
                        },
                    )),
                    "user_message" => {
                        let uid = sid
                            .strip_prefix("segment-user-message-")
                            .unwrap_or(&sid)
                            .to_string();
                        let ustatus = if raw_status == "failed" || raw_status == "delivery_pending"
                        {
                            raw_status
                        } else {
                            "delivered".into()
                        };
                        let before = rows.len();
                        if push_inbox(&mut rows, seg, &ustatus) {
                            for row in &mut rows[before..] {
                                row.parent = parent.clone();
                            }
                            continue;
                        }
                        rows.push(row(
                            format!("user:{uid}"),
                            false,
                            RowKind::User {
                                id: uid,
                                content: seg_content,
                                status: ustatus,
                                error: seg_err,
                                attachments: Vec::new(),
                            },
                        ));
                    }
                    "reasoning" => {
                        has_thinking |= !seg_content.trim().is_empty();
                        rows.push(row(
                            format!("think:{sid}"),
                            true,
                            RowKind::Thinking {
                                id: sid,
                                details: seg_content,
                                status: seg_status,
                            },
                        ));
                    }
                    "tool_call" => {
                        if let Some(tc) = seg.get("tool_call") {
                            let detail = opt_s(tc, "command")
                                .or_else(|| opt_s(tc, "summary"))
                                .or_else(|| opt_s(tc, "progress"))
                                .unwrap_or_default();
                            let mut title = opt_s(tc, "title").unwrap_or_else(|| "Tool".into());
                            if tc["kind"] == "subagent" {
                                agent_number += 1;
                                title = format!("Subagent {agent_number} · {title}");
                                // Consume each thread once. Orphans and cycles stay unreachable.
                                let call = s(tc, "id").trim();
                                if !call.is_empty()
                                    && let Some(children) = threads.remove(&(tid, call))
                                {
                                    let agent = Arc::new(Subagent {
                                        id: sid.clone(),
                                        label: tool_summary(&title).into(),
                                    });
                                    pending.extend(
                                        children
                                            .into_iter()
                                            .rev()
                                            .map(|child| (child, Some(agent.clone()))),
                                    );
                                }
                            }
                            rows.push(row(
                                format!("tool:{sid}"),
                                true,
                                RowKind::Tool {
                                    kind: s(tc, "kind").to_owned(),
                                    id: sid,
                                    title,
                                    detail,
                                    files: tool_files(tc),
                                    status: opt_s(tc, "status")
                                        .unwrap_or_else(|| "completed".into()),
                                    output: opt_s(tc, "output"),
                                    truncated: tc
                                        .get("output_truncated")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                },
                            ));
                        }
                    }
                    "peer_message" => rows.push(row(
                        format!("peer:{sid}"),
                        true,
                        peer_message(&seg["recipient"], None, seg_content),
                    )),
                    "context_compaction" => rows.push(row(
                        format!("notice:{sid}"),
                        true,
                        RowKind::Notice {
                            text: if seg_content.trim().is_empty() {
                                "Context compacted.".into()
                            } else {
                                seg_content
                            },
                            warning: false,
                        },
                    )),
                    "agent_event" if s(seg, "event_status") == "interrupted" => rows.push(row(
                        format!("notice:{sid}"),
                        true,
                        RowKind::Notice {
                            text: "Stopped".into(),
                            warning: false,
                        },
                    )),
                    "agent_event" if s(seg, "category") == "warning" => rows.push(row(
                        format!("notice:{sid}"),
                        true,
                        RowKind::Notice {
                            text: seg_content,
                            warning: true,
                        },
                    )),
                    _ => {}
                }
            }
        }

        if rows.len() == start {
            if status != "complete" && status != "failed" {
                has_thinking |= !content.trim().is_empty();
                rows.push(row(
                    format!("think:{id}:placeholder"),
                    true,
                    RowKind::Thinking {
                        id: format!("{id}:placeholder"),
                        details: content,
                        status,
                    },
                ));
            } else {
                rows.push(row(
                    format!("msg:{id}:placeholder"),
                    true,
                    RowKind::Assistant {
                        id: format!("{id}:placeholder"),
                        retry: (status == "failed").then_some(id),
                        content,
                        status,
                        error,
                        is_plan: false,
                    },
                ));
            }
        } else if status == "failed" {
            // The server retries a turn, never a segment or a nested agent.
            if let Some(slot) = rows[start..]
                .iter_mut()
                .rev()
                .find_map(|r| match &mut r.kind {
                    RowKind::Assistant { status, retry, .. }
                        if r.parent.is_none() && status == "failed" =>
                    {
                        Some(retry)
                    }
                    _ => None,
                })
            {
                *slot = Some(id);
            } else {
                rows.push(row(
                    format!("msg:{id}:failed"),
                    true,
                    RowKind::Assistant {
                        id: format!("{id}:failed"),
                        retry: Some(id),
                        content: String::new(),
                        status: "failed".into(),
                        error,
                        is_plan: false,
                    },
                ));
            }
        }
        if let Some(first) = rows[start..].iter_mut().find(|r| r.indented) {
            first.turn_header = Some(meta.into());
        }
    }
    (rows, has_thinking)
}

fn format_form_value(prop: &Value, value: &Value) -> Option<String> {
    let choices = prop_choices(prop);
    let shown = |item: &str| {
        choices.iter().find(|(id, _, _)| *id == item).map_or_else(
            || {
                if item.is_empty() {
                    "(empty)".into()
                } else {
                    item.to_owned()
                }
            },
            |(_, label, _)| label.to_string(),
        )
    };
    match value {
        Value::Array(items) if items.iter().all(Value::is_string) => Some(if items.is_empty() {
            "None".into()
        } else {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(shown)
                .collect::<Vec<_>>()
                .join(", ")
        }),
        Value::Bool(flag) => Some(if *flag { "Yes" } else { "No" }.into()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(text) => Some(shown(text)),
        _ => None,
    }
}

/// Read-only question history strictly from structured `request_user_input`
/// fields. Never reads `seg["content"]`, which may hold raw secret answers.
fn question_history_notice(seg: &Value) -> (String, bool) {
    let request = &seg["request_user_input"];
    let expired = match request.get("status").and_then(Value::as_str) {
        Some("answered") => false,
        Some("expired") => true,
        Some("pending") => return ("Waiting for input…".into(), false),
        _ => return ("Input request.".into(), false),
    };

    let mut lines = vec![if expired {
        "Expired request · Send a new message to continue.".to_owned()
    } else {
        "Answered request".to_owned()
    }];

    let questions = request["questions"].as_array();
    if let Some(form) = request.get("form").filter(|v| v.is_object()) {
        let prompt = opt_s(form, "message").unwrap_or_else(|| "Form".into());
        let asker = opt_s(form, "harness_label")
            .or_else(|| opt_s(form, "harness"))
            .unwrap_or_else(|| "The agent".into());
        let reply = request
            .get("reply")
            .filter(|r| r.is_object())
            .and_then(|r| serde_json::from_value::<FormReply>(r.clone()).ok());
        let outcome = match &reply {
            Some(FormReply::Accept { .. }) => "Submitted",
            Some(FormReply::Decline) => "Declined",
            Some(FormReply::Cancel) => "Cancelled",
            None => "No answer submitted",
        };
        let req_id = opt_s(form, "request_id")
            .map(|id| format!(" · Request ID: {id}"))
            .unwrap_or_default();
        lines.push(format!("{prompt} · Asked by {asker} · {outcome}{req_id}"));

        if let Some(reply @ FormReply::Accept { content }) = &reply {
            if request
                .get("questions")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
                && let Some(schema) = form.get("schema")
                && check_reply(schema, reply).is_ok()
            {
                let start = lines.len();
                for (name, label) in form_fields(schema) {
                    if let Some(raw_val) = content.get(name)
                        && let Some(shown) = format_form_value(&schema["properties"][name], raw_val)
                    {
                        lines.push(format!("{label}: {shown}"));
                    }
                }
                if lines.len() == start {
                    lines.push("No values given.".into());
                }
            } else {
                lines.push("Answer submitted.".into());
            }
        }
    }

    if let Some(raw_questions) = questions {
        // An absent ID on a secret entry makes the mapping ambiguous.
        let hidden: HashSet<_> = raw_questions
            .iter()
            .filter(|q| !public_question(q))
            .map(|q| s(q, "id").trim())
            .collect();
        let answers = request["answers"].as_object();
        for q in raw_questions {
            let Some(prompt) = opt_s(q, "question").or_else(|| opt_s(q, "header")) else {
                continue;
            };
            let qid = opt_s(q, "id");
            let is_secret =
                hidden.contains("") || qid.as_deref().is_some_and(|id| hidden.contains(id));
            let answer = qid
                .as_deref()
                .and_then(|id| answers?.get(id))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|a| !a.is_empty());
            let shown = match (is_secret, answer) {
                (true, Some(_)) => "Answer submitted",
                (false, Some(text)) => text,
                (_, None) => "No answer submitted",
            };
            lines.push(format!("{prompt} · {shown}"));
        }
    }

    (lines.join("\n"), expired)
}

fn group_summary(rows: &[Row]) -> String {
    let mut commands = true;
    let mut failed = 0;
    let mut running = false;
    for row in rows {
        if let RowKind::Tool { kind, status, .. } = &row.kind {
            commands &= kind == "command_execution";
            failed += usize::from(status == "failed");
            running |= status == "running";
        }
    }
    let mut summary = if commands && !running {
        format!("Ran {} commands", rows.len())
    } else {
        format!("{} tool calls", rows.len())
    };
    if failed > 0 {
        summary.push_str(&format!(" · {failed} failed"));
    }
    if running {
        summary.push_str(" · Running…");
    }
    summary
}

fn filter_visible_rows(
    all: &[Row],
    expanded: &HashMap<String, Option<ToolRead>>,
    groups: &HashSet<String>,
    show_thinking: bool,
    live_thinking: bool,
) -> Vec<Row> {
    let mut out = Vec::with_capacity(all.len());
    let mut header = None;
    let mut open = HashSet::new();
    // Split before filtering so even hidden thinking ends a run.
    let tool = |r: &Row| matches!(&r.kind, RowKind::Tool { kind, .. } if kind != "subagent");
    for run in
        all.chunk_by(|a, b| b.turn_header.is_none() && a.parent == b.parent && tool(a) && tool(b))
    {
        let r = &run[0];
        if r.turn_header.is_some() {
            header = r.turn_header.clone();
        }
        if r.parent
            .as_ref()
            .is_some_and(|p| !open.contains(p.id.as_str()))
        {
            continue;
        }
        if run.len() > 1 {
            let key = format!("group:{}", r.key);
            let expanded = groups.contains(&key);
            out.push(Row {
                parent: r.parent.clone(),
                turn_header: header.take(),
                ..row(key, true, RowKind::ToolGroup(group_summary(run)))
            });
            if expanded {
                let start = out.len();
                out.extend_from_slice(run);
                out[start].turn_header = None;
            }
            continue;
        }
        if let RowKind::Tool { id, .. } = &r.kind
            && expanded.contains_key(id)
        {
            open.insert(id.as_str());
        }
        if !r.indented && r.parent.is_none() {
            header.get_or_insert_default();
            out.push(r.clone());
            continue;
        }
        let mut next = match &r.kind {
            RowKind::Thinking {
                id,
                details,
                status,
            } => {
                if show_thinking && !details.trim().is_empty() {
                    r.clone()
                } else if status == "complete" || status == "failed" || live_thinking {
                    continue;
                } else {
                    Row {
                        parent: r.parent.clone(),
                        ..row(format!("think-live:{id}"), true, RowKind::ThinkingIndicator)
                    }
                }
            }
            _ => r.clone(),
        };
        next.turn_header = header.take();
        out.push(next);
    }
    out
}

#[derive(Clone, PartialEq, Eq)]
struct ToolFile {
    label: SharedString,
    diff: SharedString,
}

fn tool_files(tool: &Value) -> Vec<ToolFile> {
    let mut files = Vec::new();
    let mut named = HashSet::new();
    // Keep every patch in order, including repeated edits to the same file.
    for change in tool["file_changes"].as_array().into_iter().flatten() {
        let (Some(path), Some(diff)) = (change["path"].as_str(), change["diff"].as_str()) else {
            continue;
        };
        named.insert(path);
        let mut label = match s(change, "kind") {
            "add" => "Added ",
            "delete" => "Deleted ",
            "update" => "Updated ",
            "move" => "Moved ",
            _ => "",
        }
        .to_owned();
        if let Some(from) = change["move_from"].as_str().filter(|p| !p.is_empty()) {
            named.insert(from);
            label.push_str(from);
            label.push_str(" → ");
        }
        label.push_str(path);
        if change["truncated"] == true {
            label.push_str(" · Preview truncated");
        }
        files.push(ToolFile {
            label: label.into(),
            diff: diff.to_owned().into(),
        });
    }
    for path in tool["file_paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !path.is_empty() && named.insert(path) {
            files.push(ToolFile {
                label: path.to_owned().into(),
                diff: SharedString::default(),
            });
        }
    }
    files
}

// Each open result and file already has its own element scope. Keep scroll
// state there so closing a row releases it along with the displayed text.
#[derive(IntoElement)]
struct ToolScroll {
    height: gpui::Pixels,
    block: gpui::Div,
    value: SharedString,
}

impl gpui::RenderOnce for ToolScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use gpui_base::A11yDisabledExt as _;

        let scroll = window
            .use_state(cx, |_, _| gpui::ScrollHandle::new())
            .read(cx)
            .clone();
        // GPUI 0.3 can inflate max_offset for content above the window.
        // Measure the single text child with the box's symmetric insets instead.
        let overflowing = |s: &gpui::ScrollHandle| {
            s.bounds_for_item(0).is_some_and(|text| {
                let panel = s.bounds();
                let inset = text.top() - panel.top();
                (text.bottom() + inset - panel.bottom()).round() > px(0.)
            })
        };
        let tab_stop = overflowing(&scroll);
        let measured = scroll.clone();
        let view = window.current_view();
        let primary = cx.theme().primary;
        // List rows render during prepaint, inside the transcript’s clip above the composer.
        // Leave room for the last row’s padding and the list’s bottom inset
        // when tabbing to the output resumes tail following.
        let available = (window.content_mask().bounds.size.height - window.rem_size()).max(px(0.));
        self.block
            .max_h(self.height.min(available))
            .on_children_prepainted(move |_, w, _| {
                // Layout knows which boxes actually need a tab stop, even
                // after resizing or replacing a preview with the full output.
                if tab_stop != overflowing(&measured) {
                    w.request_animation_frame();
                }
            })
            .id("tool-text")
            .overflow_scroll()
            .track_scroll(&scroll)
            .role(gpui::Role::Label)
            .aria_value(self.value)
            .tab_index(0)
            .tab_stop(tab_stop)
            .focus_visible(move |s| s.border_color(primary))
            .on_any_mouse_down(|_, w, _| w.prevent_default())
            .on_key_down(move |event, _, cx| {
                let key = &event.keystroke;
                if key.modifiers.modified() {
                    return;
                }
                let old = scroll.offset();
                let max = scroll.max_offset().y;
                let step = px(32.);
                let page = (scroll.bounds().size.height - step).max(step);
                let y = match key.key.as_str() {
                    "up" => old.y + step,
                    "down" => old.y - step,
                    "pageup" => old.y + page,
                    "pagedown" => old.y - page,
                    "home" => px(0.),
                    "end" => -max,
                    _ => return,
                }
                .clamp(-max, px(0.));
                if y != old.y {
                    scroll.set_offset(gpui::point(old.x, y));
                    cx.notify(view);
                }
                cx.stop_propagation();
            })
            // Registers the box with gpui-base so Tab scrolls it into view.
            .a11y_disabled(false)
    }
}

// Providers also send bare hunks and partial patches. Color the literal text
// like the shipping DiffBlock, without requiring a complete unified diff.
fn diff_highlights(
    diff: &str,
    colors: &TranscriptColors,
) -> impl Iterator<Item = (std::ops::Range<usize>, gpui::HighlightStyle)> {
    let mut in_hunk = !diff.lines().any(|line| line.starts_with("@@"));
    let mut offset = 0;
    diff.split_inclusive('\n').filter_map(move |line| {
        let start = offset;
        offset += line.len();
        if line.starts_with("diff ") {
            in_hunk = false;
        }
        let color = if line.starts_with("@@") {
            in_hunk = true;
            colors.muted
        } else if !in_hunk {
            colors.muted
        } else if line.starts_with('+') {
            colors.success
        } else if line.starts_with('-') {
            colors.danger
        } else {
            return None;
        };
        Some((start..offset, color.into()))
    })
}

// Keep visual and spoken headings short. Expansion exposes the full text.
fn tool_summary(text: &str) -> String {
    let mut summary: String = text
        .chars()
        .take(120)
        .take_while(|c| !matches!(c, '\n' | '\r'))
        .collect();
    if summary.len() < text.len() {
        summary.push('…');
    }
    summary
}

// The shipping transcript uses a leading bold line as the disclosure label.
fn summary_parts(text: &str) -> (&str, &str) {
    if let Some((title, body)) = text
        .trim()
        .strip_prefix("**")
        .and_then(|s| s.split_once("**"))
        && !title.trim().is_empty()
        && !title.contains(['\r', '\n'])
        && (body.is_empty() || body.starts_with(char::is_whitespace))
    {
        return (title.trim(), body.trim());
    }
    ("Thinking", text)
}

fn format_elapsed(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

fn format_tokens(tokens: u64) -> String {
    let mut digits = tokens.to_string();
    let mut i = digits.len();
    while i > 3 {
        i -= 3;
        digits.insert(i, ',');
    }
    digits
}

fn live_thinking_text(elapsed_secs: u64, estimated_tokens: Option<u64>) -> String {
    let elapsed = format_elapsed(elapsed_secs);
    match estimated_tokens {
        Some(tokens) => format!("Thinking · {elapsed} · ~{} tokens", format_tokens(tokens)),
        None => format!("Thinking · {elapsed}"),
    }
}

fn safe_http_url(raw: &str) -> Option<String> {
    links::web_url(raw).map(|url| url.to_string())
}

fn fence_if_raw_json(text: &str) -> String {
    let trimmed = text.trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<Value>(trimmed).is_ok()
    {
        format!("```json\n{trimmed}\n```")
    } else {
        text.to_string()
    }
}

// TextView uses the same parser with full GFM enabled. Restrict the first pass
// to the constructs people can type, then quote prose for TextView. Source
// offsets keep the indentation that paragraph text nodes have already lost.
fn typed_markdown(input: &str) -> String {
    use markdown::{Constructs, ParseOptions, mdast::Node};

    fn literal(out: &mut String, text: &str) {
        // TextView trims ordinary leading whitespace even after a hard break.
        let mut indent = out.is_empty() || out.ends_with('\n');
        for ch in text.chars() {
            match ch {
                '\n' => out.push_str("  \n"),
                ' ' if indent => out.push('\u{a0}'),
                '\t' if indent => out.push_str("\u{a0}\u{a0}\u{a0}\u{a0}"),
                _ => {
                    if ch.is_ascii_punctuation() {
                        out.push('\\');
                    }
                    out.push(ch);
                }
            }
            indent = ch == '\n' || (indent && matches!(ch, ' ' | '\t'));
        }
    }

    fn write(node: &Node, source: &str, out: &mut String) {
        let pos = node.position().unwrap();
        let mut start = pos.start.offset;
        let end = pos.end.offset;
        let raw = &source[start..end];
        match node {
            Node::Link(_) => {
                let url = raw
                    .split(['<', '>'])
                    .next()
                    .unwrap()
                    .trim_end_matches(['"', '\'']);
                if safe_http_url(url).is_some() {
                    out.push('<');
                    out.push_str(url);
                    out.push('>');
                    literal(out, &raw[url.len()..]);
                } else {
                    literal(out, raw);
                }
            }
            // Only pass through spans that TextView will parse with the same boundaries.
            // Input line endings are normalized below. Keep block markers inside the span.
            Node::InlineCode(_) | Node::InlineMath(_) => out.push_str(&raw.replace('\n', " ")),
            // Indented code starts at the indentation, fenced code at the marker.
            Node::Code(_) if raw.starts_with("```") || raw.starts_with("~~~") => out.push_str(raw),
            Node::Math(_) => out.push_str(raw),
            // GFM reads a delimiter starting with "- " as a list before testing for tables.
            Node::Table(_)
                if raw.lines().nth(1).is_some_and(|line| {
                    let line = line.trim_start();
                    line.starts_with("- ") || line.starts_with("-\t")
                }) =>
            {
                literal(out, raw)
            }
            Node::Paragraph(_)
            | Node::Root(_)
            | Node::Table(_)
            | Node::TableRow(_)
            | Node::TableCell(_) => {
                // Table separators and block boundaries stay verbatim.
                for (index, child) in node.children().unwrap().iter().enumerate() {
                    // A literalized indented line must not become another table row.
                    if index > 0 && matches!(node, Node::Root(_)) {
                        out.push('\n');
                    }
                    let span = child.position().unwrap();
                    let gap = &source[start..span.start.offset];
                    if matches!(node, Node::Paragraph(_)) {
                        literal(out, gap);
                    } else {
                        out.push_str(gap);
                    }
                    write(child, source, out);
                    start = span.end.offset;
                }
                out.push_str(&source[start..end]);
            }
            _ => literal(out, raw),
        }
    }

    let options = ParseOptions {
        constructs: Constructs {
            attention: false,
            autolink: false,
            block_quote: false,
            character_escape: false,
            character_reference: false,
            definition: false,
            hard_break_escape: false,
            hard_break_trailing: false,
            heading_atx: false,
            heading_setext: false,
            html_flow: false,
            html_text: false,
            label_start_image: false,
            label_start_link: false,
            label_end: false,
            list_item: false,
            thematic_break: false,
            gfm_table: true,
            gfm_autolink_literal: true,
            math_flow: true,
            math_text: true,
            ..Default::default()
        },
        math_text_single_dollar: false,
        ..Default::default()
    };
    let source = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(source.len());
    match markdown::to_mdast(&source, &options) {
        Ok(root) => write(&root, &source, &mut out),
        Err(_) => literal(&mut out, &source),
    }
    out
}

pub(super) fn copy_button(id: impl Into<SharedString>, text: String, muted: gpui::Hsla) -> Button {
    Button::new(id.into())
        .ghost()
        .xsmall()
        .text_color(muted)
        .label("Copy")
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        })
}

fn render_code_actions(
    lang: Option<SharedString>,
    code: SharedString,
    enable_copy: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let muted = transcript_colors(theme).muted;
    h_flex()
        .items_center()
        .gap_1p5()
        .children(lang.filter(|l| !l.trim().is_empty()).map(|lang| {
            div()
                .px_1p5()
                .py(px(1.))
                .rounded_sm()
                .bg(theme.background)
                .border_1()
                .border_color(theme.border)
                .text_xs()
                .text_color(muted)
                .child(lang)
        }))
        .children(enable_copy.then(|| copy_button("code-copy", code.to_string(), muted)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use gpui_component::Root;
    use serde_json::json;

    #[test]
    fn only_http_and_https_links_can_open() {
        assert_eq!(
            safe_http_url("HTTPS://EXAMPLE.COM:443/Path?a=1#b").as_deref(),
            Some("https://example.com/Path?a=1#b")
        );
        for blocked in [
            "javascript:alert(1)",
            "data:text/html,bad",
            "file:///etc/passwd",
            "//evil.test/x",
            "/tmp/local.rs:12",
            " https://example.com",
            "https://example.com\n",
        ] {
            assert_eq!(safe_http_url(blocked), None, "must block {blocked:?}");
        }
    }

    fn set_owned(
        t: &Entity<Transcript>,
        turns: &[Value],
        segs: &[Value],
        reset: bool,
        cx: &mut VisualTestContext,
    ) {
        let (tr, sr): (Vec<&Value>, Vec<&Value>) = (turns.iter().collect(), segs.iter().collect());
        t.update(cx, |v, cx| {
            v.set(&tr, &sr, &Workflows::default(), reset, cx)
        });
    }

    fn drag(
        cx: &mut VisualTestContext,
        from: gpui::Point<gpui::Pixels>,
        to: gpui::Point<gpui::Pixels>,
    ) {
        let button = gpui::MouseButton::Left;
        cx.simulate_mouse_down(from, button, Default::default());
        cx.simulate_mouse_move(to, button, Default::default());
        cx.simulate_mouse_up(to, button, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn selection_over_tools(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_resize(gpui::size(px(650.), px(300.)));
        let mut turns = vec![json!({"id":"a","role":"assistant"})];
        let mut rows = vec![message(0)];
        for i in 1..40 {
            turns.push(json!({"id":i.to_string(),"role":"assistant"}));
            rows.push(json!({"id":i.to_string(),"turn_id":i.to_string(),"kind":"tool_call","tool_call":{"title":"Check"}}));
        }
        set_owned(&t, &turns, &rows, true, &mut cx);
        scroll_to_first_row(&t, &mut cx);
        let start = at(&t, "msg:0", &cx);
        let left = gpui::MouseButton::Left;
        cx.simulate_mouse_down(start, left, Default::default());
        let edge = gpui::point(start.x, px(390.));
        cx.simulate_mouse_move(edge, left, Default::default());
        for _ in 0..8 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            cx.run_until_parked();
        }
        cx.simulate_mouse_up(edge, left, Default::default());
        assert!(t.read_with(
            &cx,
            |t, cx| t.scroller.read(cx).logical_scroll_top().item_ix > 0
        ));
        assert_eq!(
            cx.update(gpui_base::TextSelection::selected_text),
            "sage 00 sample"
        );
    }

    #[gpui::test]
    fn native_selection_and_highlight_notifications(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        let turns = [json!({"id":"a","role":"assistant"})];
        let mut table = message(1);
        table["content"] = json!("| First | Second |\n|---|---|\n| North | South |");
        let thinking =
            json!({"id":"r","turn_id":"a","kind":"reasoning","content":"**Route**\nThinking body"});
        t.update(&mut cx, |t, cx| t.set_show_thinking(true, false, cx));
        set_owned(&t, &turns, &[message(0), table, thinking], true, &mut cx);
        cx.run_until_parked();
        let position = at(&t, "msg:0", &cx);
        let button = gpui::MouseButton::Left;
        let copy = gpui_base::TextSelection::selected_text;
        for (click_count, expected) in [(2, "Message"), (3, "Message 00 sample")] {
            cx.simulate_event(gpui::MouseDownEvent {
                position,
                button,
                click_count,
                ..Default::default()
            });
            cx.simulate_event(gpui::MouseUpEvent {
                position,
                button,
                click_count,
                ..Default::default()
            });
            cx.run_until_parked();
            assert_eq!(cx.update(copy).trim(), expected);
        }
        let cell = t.read_with(&cx, |t, cx| {
            t.texts["msg:1"]
                .state
                .read(cx)
                .bounds_for_source_offset(2, Default::default())
                .unwrap()
                .center()
        });
        drag(&mut cx, cell, cell + gpui::point(px(300.), px(0.)));
        assert_eq!(cx.update(copy).trim(), "First");
        let end = at(&t, "think:r", &cx);
        // Native selection changes notify TextView on press and on handoff.
        cx.simulate_mouse_down(position, button, Default::default());
        cx.simulate_mouse_move(end, button, Default::default());
        cx.run_until_parked();
        let scroller = t.read_with(&cx, |t, _| t.scroller.clone());
        let watch = cx
            .update(|_, cx| cx.observe(&scroller, |_, _| panic!("highlight remeasured the list")));
        cx.simulate_mouse_move(position, button, Default::default());
        cx.simulate_mouse_move(end, button, Default::default());
        cx.simulate_mouse_up(end, button, Default::default());
        cx.run_until_parked();
        assert!(cx.update(copy).contains("North"));
        drop(watch);
        let toggle = end - gpui::point(px(0.), px(24.));
        cx.simulate_click(toggle, Default::default());
        cx.run_until_parked();
        assert!(t.read_with(&cx, |t, _| t.collapsed_thinking.contains("r")));
        assert!(!cx.update(gpui_base::TextSelection::has_selection));
    }

    fn selection_window(
        cx: &mut TestAppContext,
        tall: bool,
    ) -> (Entity<Transcript>, VisualTestContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_resize(gpui::size(px(650.), px(360.)));
        let mut rows = (0..30).map(message).collect::<Vec<_>>();
        if tall {
            rows[1]["content"] = json!(
                (0..40)
                    .map(|i| format!("Paragraph {i:02} sample"))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            );
        }
        set_owned(
            &t,
            &[json!({"id":"a","role":"assistant"})],
            &rows,
            true,
            &mut cx,
        );
        scroll_to_first_row(&t, &mut cx);
        (t, cx)
    }

    #[gpui::test]
    fn tall_message_keeps_native_selection_until_its_real_edge(cx: &mut TestAppContext) {
        let (t, mut cx) = selection_window(cx, true);
        let left = gpui::MouseButton::Left;
        for bottom in [true, false] {
            let start = gpui::point(at(&t, "msg:1", &cx).x, px(160.));
            let edge = gpui::point(start.x, px(if bottom { 370. } else { -10. }));
            cx.simulate_mouse_down(start, left, Default::default());
            cx.simulate_mouse_move(edge, left, Default::default());
            cx.run_until_parked();
            cx.simulate_mouse_up(edge, left, Default::default());
            let copy = cx.update(gpui_base::TextSelection::selected_text);
            assert!(
                t.read_with(&cx, |t, _| t.selection.applied.is_empty()),
                "premature promotion: {copy:?}"
            );
            assert!(
                !copy.is_empty() && !copy.contains(if bottom { "39 sample" } else { "00 sample" }),
                "{copy:?}"
            );
            t.update(&mut cx, |t, cx| {
                t.scroller.update(cx, |s, cx| {
                    s.scroll_to_offset(
                        gpui::ListOffset {
                            item_ix: 1,
                            offset_in_item: px(600.),
                        },
                        cx,
                    )
                })
            });
            cx.run_until_parked();
        }
        scroll_to_first_row(&t, &mut cx);
        let start = at(&t, "msg:1", &cx);
        cx.simulate_mouse_down(start, left, Default::default());
        cx.simulate_mouse_move(gpui::point(start.x, px(370.)), left, Default::default());
        t.update(&mut cx, |t, cx| {
            t.scroller.update(cx, |s, cx| s.scroll_to_item(2, cx))
        });
        cx.run_until_parked();
        let end = at(&t, "msg:2", &cx);
        cx.simulate_mouse_move(end, left, Default::default());
        cx.simulate_mouse_up(end, left, Default::default());
        let copy = cx.update(gpui_base::TextSelection::selected_text);
        assert!(copy.ends_with("39 sample\n\nMes"), "{copy:?}");
    }

    #[gpui::test]
    fn promoted_highlights_follow_remount_and_theme_without_swallowing_notifications(
        cx: &mut TestAppContext,
    ) {
        use futures_util::{FutureExt as _, StreamExt as _};

        let (t, mut cx) = selection_window(cx, false);
        let a = at(&t, "msg:0", &cx);
        let b = at(&t, "msg:2", &cx);
        drag(&mut cx, a, b);
        t.read_with(&cx, |t, _| {
            assert!(
                t.selection.highlight_notified.is_empty(),
                "{:?}",
                t.selection.highlight_notified
            )
        });
        t.update(&mut cx, |t, cx| {
            t.scroller.update(cx, MessageScrollerState::scroll_to_end)
        });
        cx.run_until_parked();
        assert!(t.read_with(&cx, |t, _| t.selection.applied.is_empty()));
        let anchor = t.read_with(&cx, |t, _| t.texts["msg:0"].state.clone());
        let mut repaint = cx.notifications(&anchor);
        scroll_to_first_row(&t, &mut cx);
        assert!(repaint.next().now_or_never().flatten().is_some());
        let scroller = t.read_with(&cx, |t, _| {
            assert!(t.selection.applied.contains_key("msg:0"));
            assert!(t.selection.highlight_notified.is_empty());
            t.scroller.clone()
        });
        for mode in [
            gpui_component::ThemeMode::Dark,
            gpui_component::ThemeMode::Light,
        ] {
            cx.update(|_, cx| Theme::change(mode, None, cx));
            cx.run_until_parked();
            t.read_with(&cx, |t, cx| {
                assert_eq!(
                    t.selection.applied["msg:0"].background(),
                    cx.theme().selection
                )
            });
        }
        let mut notifications = cx.notifications(&scroller);
        anchor.update(&mut cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(notifications.next().now_or_never().flatten().is_some());
        cx.update(|w, cx| {
            gpui_base::TextSelection::activate_scope(gpui_base::TextSelectionScopeId::new(), w, cx)
        });
        cx.run_until_parked();
        assert!(!cx.update(gpui_base::TextSelection::has_selection));
        assert!(t.read_with(&cx, |t, _| t.selection.applied.is_empty()));
    }

    #[gpui::test]
    fn native_drag_in_tall_message_after_promotion(cx: &mut TestAppContext) {
        let (t, mut cx) = selection_window(cx, true);
        let a = at(&t, "msg:0", &cx);
        let b = at(&t, "msg:1", &cx);
        drag(&mut cx, a, b);
        assert!(!t.read_with(&cx, |t, _| t.selection.applied.is_empty()));
        drag(&mut cx, b, b + gpui::point(px(75.), px(0.)));
        let copy = cx.update(gpui_base::TextSelection::selected_text);
        assert!(copy.contains("graph"), "{copy:?}");
    }

    #[gpui::test]
    fn native_drag_from_blank_space_after_promotion(cx: &mut TestAppContext) {
        let (t, mut cx) = selection_window(cx, false);
        let a = at(&t, "msg:0", &cx);
        let b = at(&t, "msg:1", &cx);
        drag(&mut cx, a, b);
        drag(&mut cx, b - gpui::point(px(0.), px(17.)), b);
        let copy = cx.update(gpui_base::TextSelection::selected_text);
        assert_eq!(copy.trim(), "Mes");
    }

    fn message(i: usize) -> Value {
        json!({"id":i.to_string(),"turn_id":"a","kind":"assistant_message","content":format!("Message {i:02} sample")})
    }

    fn at(t: &Entity<Transcript>, key: &str, cx: &VisualTestContext) -> gpui::Point<gpui::Pixels> {
        t.read_with(cx, |t, cx| {
            t.texts[key].state.read(cx).bounds().origin + gpui::point(px(32.), px(10.))
        })
    }

    #[gpui::test]
    fn virtual_selection(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_resize(gpui::size(px(650.), px(360.)));
        let mut rows = (0..60).map(message).collect::<Vec<_>>();
        rows[30]["content"] = json!("**Middle** [link](https://example.com)");
        let turns = [
            json!({"id":"a","role":"assistant"}),
            json!({"id":"raw","role":"user","content":"*raw* []"}),
            json!({"id":"b","role":"assistant"}),
        ];
        for row in &mut rows[31..] {
            row["turn_id"] = json!("b");
        }
        set_owned(&t, &turns, &rows, true, &mut cx);
        scroll_to_first_row(&t, &mut cx);
        let a = at(&t, "msg:0", &cx);
        let b = at(&t, "msg:2", &cx);
        drag(&mut cx, a, b);
        let copy = gpui_base::TextSelection::selected_text;
        let visible = "sage 00 sample\n\nMessage 01 sample\n\nMes";
        assert_eq!(cx.update(copy), visible);
        t.update(&mut cx, |t, cx| {
            t.scroller.update(cx, MessageScrollerState::scroll_to_end)
        });
        cx.run_until_parked();
        assert_eq!(cx.update(copy), visible);
        let end = at(&t, "msg:59", &cx);
        cx.simulate_click(
            end,
            gpui::Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        cx.run_until_parked();
        let extended = cx.update(copy);
        assert!(extended.starts_with(visible), "{extended:?}");
        assert!(extended.contains("\n\nMiddle link\n\n"));
        assert!(extended.contains("\n\n*raw* []\n\nMessage 31 sample"));
        assert!(extended.ends_with("\n\nMes"));
        assert!(t.read_with(&cx, |t, _| !t.texts.contains_key("msg:30")
            && !t.texts.contains_key("user:raw")));
        scroll_to_first_row(&t, &mut cx);
        let left = gpui::MouseButton::Left;
        cx.simulate_mouse_down(a, left, Default::default());
        cx.simulate_mouse_move(b, left, Default::default());
        let edge = gpui::point(b.x, px(420.));
        cx.simulate_mouse_move(edge, left, Default::default());
        for _ in 0..12 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            cx.run_until_parked();
        }
        cx.simulate_mouse_up(edge, left, Default::default());
        let top = t.read_with(&cx, |t, cx| {
            t.scroller.read(cx).logical_scroll_top().item_ix
        });
        assert!(top > 6);
        let selected = cx.update(copy);
        let pieces = selected.split("\n\n").collect::<Vec<_>>();
        assert!(pieces.len() > top);
        assert_eq!(pieces[0], "sage 00 sample");
        for (ix, piece) in pieces.iter().enumerate().skip(1) {
            assert_eq!(*piece, format!("Message {ix:02} sample"));
        }
        scroll_to_first_row(&t, &mut cx);
        assert_eq!(cx.update(copy), selected);
        assert!(t.read_with(&cx, |t, _| t.selection.applied.contains_key("msg:0")));
        cx.update(|w, cx| t.update(cx, |t, cx| assert!(t.shortcut("escape", w, cx))));
        assert!(!cx.update(gpui_base::TextSelection::has_selection));
    }

    #[gpui::test]
    fn selection_copies_custom_blocks(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_resize(gpui::size(px(800.), px(1000.)));
        let mut body = message(1);
        body["status"] = json!("complete");
        body["content"] = json!(
            "Inline $$x+1$$\n\n![Map](https://example.invalid/map.png)\n\n```mermaid\ngraph TD; A-->B\n```"
        );
        let turns = [json!({"id":"a","role":"assistant","status":"complete"})];
        set_owned(&t, &turns, &[message(0), body, message(2)], true, &mut cx);
        cx.run_until_parked();
        let start = at(&t, "msg:0", &cx);
        let end = at(&t, "msg:2", &cx);
        drag(&mut cx, start, end);
        let copy = cx.update(gpui_base::TextSelection::selected_text);
        for part in ["x+1", "[image: Map]", "graph TD; A-->B"] {
            assert!(copy.contains(part), "{copy:?}");
        }
    }

    #[gpui::test]
    fn selection_lifecycle_and_links(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        let mut rows = vec![message(0), message(1), message(2)];
        rows[2]["content"] = json!("[Explore](https://example.com/)");
        let turns = [json!({"id":"a","role":"assistant"})];
        set_owned(&t, &turns, &rows, true, &mut cx);
        cx.run_until_parked();
        let a = at(&t, "msg:0", &cx);
        let link = at(&t, "msg:2", &cx);
        drag(&mut cx, a, link);
        assert!(cx.opened_url().is_none());
        let copy = gpui_base::TextSelection::selected_text;
        let selected = cx.update(copy);
        assert!(selected.contains("Message 01 sample"));
        rows[0]["content"] = json!("Message 00 sample extended");
        t.update(&mut cx, |t, cx| assert!(t.update_stream(&rows[0], cx)));
        cx.run_until_parked();
        assert!(cx.update(copy).contains("extended"));
        rows.insert(0, message(3));
        set_owned(&t, &turns, &rows, false, &mut cx);
        cx.run_until_parked();
        assert!(cx.update(copy).starts_with("sage 00 sample extended"));
        rows[1]["content"] = json!("replacement");
        set_owned(&t, &turns, &rows, false, &mut cx);
        cx.run_until_parked();
        assert!(!cx.update(gpui_base::TextSelection::has_selection));
        let link = at(&t, "msg:2", &cx);
        cx.simulate_click(link, Default::default());
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/"));
        for reset in [true, false] {
            let start = at(&t, "msg:0", &cx);
            drag(&mut cx, start, link);
            assert!(cx.update(gpui_base::TextSelection::has_selection));
            set_owned(
                &t,
                &turns,
                &rows[..if reset { 4 } else { 3 }],
                reset,
                &mut cx,
            );
            cx.run_until_parked();
            assert!(!cx.update(gpui_base::TextSelection::has_selection));
        }
    }

    #[gpui::test]
    fn transcript_selection_in_split(cx: &mut TestAppContext) {
        let (app, mut cx) = crate::nav_tests::composer_window(cx);
        cx.simulate_resize(gpui::size(px(1100.), px(800.)));
        let t = app.read_with(&cx, |app, _| app.transcript.clone());
        set_owned(
            &t,
            &[json!({"id":"a","role":"assistant"})],
            &[
                json!({"id":"main","turn_id":"a","kind":"assistant_message","content":"Main message"}),
                json!({"id":"survey","turn_id":"a","kind":"tool_call","tool_call":{"id":"c","kind":"subagent","title":"Survey"}}),
                json!({"id":"east","turn_id":"a","kind":"assistant_message","parent_call_id":"c","content":"East path"}),
                message(1),
            ],
            true,
            &mut cx,
        );
        cx.run_until_parked();
        let split = cx.debug_bounds("split-tab").unwrap().center();
        cx.simulate_click(split, Default::default());
        cx.run_until_parked();
        let (main, east) = t.read_with(&cx, |t, cx| {
            let pane = t.thread.as_ref().unwrap().pane.read(cx);
            (
                t.texts["msg:main"].state.read(cx).bounds().origin,
                pane.texts["msg:east"].state.read(cx).bounds().origin,
            )
        });
        let start = gpui::point(px(2.), px(10.));
        let end = gpui::point(px(85.), px(10.));
        for (from, to, expected) in [
            (main + start, east + end, "Main message"),
            (east + end, main + start, "East path"),
        ] {
            drag(&mut cx, from, to);
            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-c"
            } else {
                "ctrl-c"
            });
            let copied = cx
                .update(|_, cx| cx.read_from_clipboard().and_then(|s| s.text()))
                .unwrap();
            assert_eq!(copied, expected);
        }
        let selected =
            |cx: &mut VisualTestContext| cx.update(gpui_base::TextSelection::has_selection);
        let next = at(&t, "msg:1", &cx);
        drag(&mut cx, main + start, gpui::point(east.x, next.y));
        assert_eq!(
            cx.update(gpui_base::TextSelection::selected_text),
            "Main message\n\nMessage 01 sample"
        );
        cx.simulate_click(east + start, Default::default());
        assert!(!selected(&mut cx));
        drag(&mut cx, main + start, next);
        assert!(selected(&mut cx));
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-f"
        });
        let thread = t.read_with(&cx, |t, _| t.thread.as_ref().unwrap().pane.clone());
        assert!(thread.read_with(&cx, |p, _| p.find.is_some()));
        cx.simulate_keystrokes("escape");
        assert!(thread.read_with(&cx, |p, _| p.find.is_none()));
        assert!(selected(&mut cx));
        cx.simulate_keystrokes("escape");
        assert!(!selected(&mut cx));
        assert!(t.read_with(&cx, |t, _| t.thread.is_some()));
        cx.simulate_keystrokes("escape");
        assert!(t.read_with(&cx, |t, _| t.thread.is_none()));

        let select_main = |cx: &mut VisualTestContext| {
            drag(cx, main + start, main + end);
            assert!(selected(cx));
        };
        select_main(&mut cx);
        cx.simulate_keystrokes("escape");
        assert!(!selected(&mut cx));
        select_main(&mut cx);
        let agent = cx.debug_bounds("agent-survey").unwrap().center();
        cx.simulate_click(agent, Default::default());
        assert!(t.read_with(&cx, |t, _| t.thread.is_some()));
        assert!(!selected(&mut cx));
    }

    #[gpui::test]
    fn transcript_selection_mac(cx: &mut TestAppContext) {
        cx.set_platform_info(gpui::PlatformInfo {
            os: gpui::OperatingSystem::Mac,
            target: gpui::PlatformTarget::Web,
        });
        let (app, mut cx) = crate::nav_tests::composer_window(cx);
        cx.simulate_keystrokes("a b c cmd-a cmd-c");
        let copied = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|s| s.text()))
        };
        assert_eq!(copied(&mut cx).as_deref(), Some("abc"));
        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("old".into())));
        cx.simulate_keystrokes("cmd-x");
        let draft = |cx: &VisualTestContext| {
            app.read_with(cx, |v, cx| v.composer.read(cx).value().to_string())
        };
        assert_eq!(draft(&cx), "");
        cx.simulate_keystrokes("cmd-v");
        assert_eq!(draft(&cx), "abc");
        let origin = app.read_with(&cx, |v, cx| {
            v.transcript.read(cx).texts["user:1"]
                .state
                .read(cx)
                .bounds()
                .origin
        });
        drag(
            &mut cx,
            origin + gpui::point(px(1.), px(10.)),
            origin + gpui::point(px(20.), px(10.)),
        );
        cx.simulate_keystrokes("cmd-a cmd-c");
        assert_eq!(copied(&mut cx).as_deref(), Some("Hello"));
        app.update_in(&mut cx, |v, w, cx| {
            assert!(gpui_base::TextSelection::has_selection(w, cx));
            v.chats.entry("b".into()).or_default();
            v.select("b".into(), w, cx);
            assert!(!gpui_base::TextSelection::has_selection(w, cx));
        });
    }

    fn mount(cx: &mut TestAppContext) -> (Entity<Transcript>, VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_http_client(gpui::http_client::FakeHttpClient::create(
                |req| async move {
                    panic!("Transcript requested {}", req.uri());
                },
            ));
        });
        let mut slot = None;
        let window = cx.add_window(|window, cx| {
            let t = cx.new(Transcript::new);
            slot = Some(t.clone());
            Root::new(t, window, cx)
        });
        (
            slot.expect("mounted"),
            VisualTestContext::from_window(window.into(), cx),
        )
    }

    #[gpui::test]
    fn thread_tabs_split_at_1024_and_escape_restores_the_main_list(cx: &mut TestAppContext) {
        use gpui::Focusable;
        let (app, mut cx) = crate::nav_tests::composer_window(cx);
        let t = app.read_with(&cx, |app, _| app.transcript.clone());
        let tree = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|w, _| w.debug_a11y_tree_json().unwrap())
        };
        assert!(!tree(&mut cx).contains("All ("));
        cx.simulate_resize(gpui::size(px(1024.), px(720.)));
        let turns = [
            json!({"id":"q","role":"user","content":"Main question"}),
            json!({"id":"a","role":"assistant"}),
        ];
        let mut segments = [
            json!({"id":"survey","turn_id":"a","kind":"tool_call","tool_call":{"id":"c","kind":"subagent","title":"Survey","status":"running"}}),
            json!({"id":"east","turn_id":"a","kind":"assistant_message","parent_call_id":"c","content":"East path"}),
            json!({"id":"other","turn_id":"a","kind":"tool_call","tool_call":{"id":"d","kind":"subagent","title":"Access"}}),
            json!({"id":"west","turn_id":"a","kind":"assistant_message","parent_call_id":"d","content":"West path"}),
        ];
        set_owned(&t, &turns, &segments, true, &mut cx);
        let all = tree(&mut cx);
        assert!(
            all.contains("All (2)")
                && all.contains("Survey · Running")
                && !all.contains("East path")
        );
        let click = |id, cx: &mut VisualTestContext| {
            let center = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(center, Default::default());
        };
        click("agent-survey", &mut cx);
        let focused = tree(&mut cx);
        assert!(
            focused.contains("East path")
                && !focused.contains("West path")
                && !focused.contains("Main question")
        );
        segments[1]["content"] = json!("Updated east");
        t.update(&mut cx, |t, cx| assert!(t.update_stream(&segments[1], cx)));
        cx.run_until_parked();
        click("split-tab", &mut cx);
        let split = tree(&mut cx);
        assert!(
            split.contains("Main question") && split.contains("Subagent 1 · Survey · Updated east")
        );
        cx.simulate_resize(gpui::size(px(1023.), px(720.)));
        let narrow = tree(&mut cx);
        assert!(!narrow.contains("Main question") && narrow.contains("Updated east"));
        assert!(cx.debug_bounds("split-tab").is_none());

        // In a linked workspace, only a subsequent Escape leaves the composer.
        cx.update(|w, cx| {
            app.update(cx, |app, cx| {
                let link = serde_json::from_value(json!({
                    "environment_id":"west","label":"Studio","origin":"https://example.test",
                    "created_at":"2026-01-31T09:05:12Z","link_revision":"first"
                }))
                .unwrap();
                app.api = app.api.workspace(&link, "db".into()).unwrap();
                app.composer.update(cx, |input, cx| input.focus(w, cx));
            })
        });
        cx.simulate_keystrokes("ctrl-f escape");
        assert!(tree(&mut cx).contains("Updated east"));
        cx.simulate_keystrokes("escape");
        let all = tree(&mut cx);
        assert!(all.contains("Main question") && !all.contains("Updated east"));
        cx.update(|w, cx| assert!(app.read(cx).composer.focus_handle(cx).is_focused(w)));
        cx.simulate_keystrokes("escape");
        cx.update(|w, cx| assert!(app.read(cx).picker_focus.is_focused(w)));
    }

    #[cfg(feature = "dictation")]
    #[gpui::test]
    fn escape_dismisses_dictation_before_split(cx: &mut TestAppContext) {
        use crate::dictation::{Phase, State};
        let (app, mut cx) = crate::nav_tests::composer_window(cx);
        let t = app.read_with(&cx, |app, _| app.transcript.clone());
        cx.simulate_resize(gpui::size(px(1024.), px(720.)));
        set_owned(
            &t,
            &[json!({"id":"a","role":"assistant"})],
            &[
                json!({"id":"survey","turn_id":"a","kind":"tool_call","tool_call":{"id":"c","kind":"subagent","title":"Survey"}}),
            ],
            true,
            &mut cx,
        );
        cx.run_until_parked();
        let split = cx.debug_bounds("split-tab").unwrap().center();
        cx.simulate_click(split, Default::default());
        cx.update(|w, cx| {
            app.update(cx, |app, cx| {
                app.dictation = State::Active {
                    identity: app.history_identity("a"),
                    phase: Phase::Starting,
                    _task: gpui::Task::ready(()),
                };
                app.composer.update(cx, |input, cx| input.focus(w, cx));
                cx.notify();
            })
        });
        cx.run_until_parked();
        app.read_with(&cx, |app, _| assert!(app.dictating()));
        cx.simulate_keystrokes("ctrl-f");
        let pane = t.read_with(&cx, |t, _| t.thread.as_ref().unwrap().pane.clone());
        pane.read_with(&cx, |p, _| assert!(p.find.is_some()));
        cx.simulate_keystrokes("escape");
        pane.read_with(&cx, |p, _| assert!(p.find.is_none()));
        app.read_with(&cx, |app, _| assert!(app.dictating()));

        cx.simulate_keystrokes("escape");
        app.read_with(&cx, |app, _| assert!(matches!(app.dictation, State::Idle)));
        t.read_with(&cx, |t, _| assert!(t.thread.is_some()));
        cx.simulate_keystrokes("escape");
        t.read_with(&cx, |t, _| assert!(t.thread.is_none()));
    }

    #[gpui::test]
    fn find_in_chat_cycles_rows_and_restores_follow_and_focus(cx: &mut TestAppContext) {
        let (app, mut cx) = crate::nav_tests::composer_window(cx);
        let t = app.read_with(&cx, |app, _| app.transcript.clone());
        let mut turns: Vec<_> = (0..40)
            .map(|i| {
                let text = if i == 1 || i == 15 { "TRail" } else { "Other" };
                json!({"id":i.to_string(), "role":"user", "content":text})
            })
            .collect();
        set_owned(&t, &turns, &[], true, &mut cx);
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("tRaIl");
        let check = |cx: &mut VisualTestContext, ix: usize| {
            cx.run_until_parked();
            t.read_with(cx, |t, cx| {
                assert_eq!(t.active_match(), Some(t.rows[ix].key.as_str()));
                assert_eq!(t.scroller.read(cx).logical_scroll_top().item_ix, ix);
                assert!(t.scroll_position(cx).is_none());
            });
        };
        check(&mut cx, 1);
        for (key, ix) in [("enter", 15), ("enter", 1), ("shift-enter", 15)] {
            cx.simulate_keystrokes(key);
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
            });
            check(&mut cx, ix);
        }
        turns.insert(0, json!({"id":"earlier","role":"user","content":"Trail"}));
        set_owned(&t, &turns, &[], false, &mut cx);
        check(&mut cx, 16);
        cx.simulate_input("x");
        cx.run_until_parked();
        assert!(
            cx.update(|w, _| w.debug_a11y_tree_json().unwrap())
                .contains("No matches")
        );
        cx.simulate_keystrokes("escape");
        cx.simulate_input("draft");
        app.read_with(&cx, |app, cx| {
            assert_eq!(app.composer.read(cx).value(), "draft")
        });
        t.read_with(&cx, |t, cx| {
            assert!(t.find.is_none() && t.scroller.read(cx).is_following_tail())
        });
        cx.simulate_keystrokes("cmd-f");
        cx.run_until_parked();
        t.read_with(&cx, |t, _| assert!(t.find.is_some()));
        set_owned(&t, &[], &[], true, &mut cx);
        t.read_with(&cx, |t, _| assert!(t.find.is_none()));
    }

    #[gpui::test]
    fn find_ignores_authors_but_matches_their_names_in_messages(cx: &mut TestAppContext) {
        let (app, mut cx) = crate::nav_tests::composer_window(cx);
        let t = app.read_with(&cx, |app, _| app.transcript.clone());
        for (query, ix) in [("you", 0), ("spark", 1)] {
            let mut turns = [
                json!({"id":"q","role":"user","content":"Question"}),
                json!({"id":"a","role":"assistant","content":"Answer"}),
            ];
            set_owned(&t, &turns, &[], true, &mut cx);
            cx.simulate_keystrokes("ctrl-f");
            cx.simulate_input(query);
            cx.run_until_parked();
            t.read_with(&cx, |t, _| assert_eq!(t.active_match(), None));
            turns[ix]["content"] = json!("Did you see a spark?");
            set_owned(&t, &turns, &[], false, &mut cx);
            t.read_with(&cx, |t, _| {
                assert_eq!(t.active_match(), Some(t.rows[ix].key.as_str()))
            });
            cx.simulate_keystrokes("escape");
        }
    }

    #[gpui::test]
    fn visible_sent_images_each_request_a_preview_without_a_click(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        let seen = std::rc::Rc::new(std::cell::RefCell::new(HashSet::new()));
        t.update(&mut cx, |t, cx| {
            t.images = true;
            let seen = seen.clone();
            cx.subscribe(&cx.entity(), move |_, _, event: &FileEvent, _| {
                assert!(event.preview.is_some());
                seen.borrow_mut().insert(event.file.id.clone());
            })
            .detach();
        });
        let files = ["east", "west"].map(
            |id| json!({"id":id,"media_type":"image/png","size_bytes":10,"filename":"map.png"}),
        );
        set_owned(
            &t,
            &[json!({"id":"a","role":"user","attachments":files})],
            &[],
            true,
            &mut cx,
        );
        cx.run_until_parked();
        assert_eq!(
            *seen.borrow(),
            HashSet::from(["east".to_string(), "west".to_string()])
        );
    }

    #[gpui::test]
    fn subagent_activity_follows_its_open_call_in_turn_order(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        let turns = ["a", "b"].map(|id| json!({"id":id,"role":"assistant"}));
        let first = json!({"id":"one","kind":"tool_call","turn_id":"a",
            "tool_call":{"kind":"subagent","id":"same","title":"Survey"}});
        let mut segments = vec![
            json!({"id":"early","kind":"assistant_message","turn_id":"a","parent_call_id":"same","content":"Old"}),
            json!({"id":"inside","kind":"plan","turn_id":"a","parent_call_id":"nested","content":"Route"}),
            json!({"id":"next","kind":"tool_call","turn_id":"a",
                "tool_call":{"kind":"subagent","id":"nested","parent_call_id":"same","title":"Ferry"}}),
            json!({"id":"late","kind":"tool_call","turn_id":"a","parent_call_id":"same",
                "tool_call":{"id":"check","title":"Map","output":"Distance"}}),
            json!({"id":"reply","kind":"assistant_message","turn_id":"a","content":"Main"}),
            json!({"id":"two","kind":"tool_call","turn_id":"b",
                "tool_call":{"kind":"subagent","id":"same","title":"Survey"}}),
            json!({"id":"other","kind":"assistant_message","turn_id":"b","parent_call_id":"same","content":"Other","status":"complete"}),
        ];
        let keys = |cx: &VisualTestContext| {
            t.read_with(cx, |t, _| {
                t.rows.iter().map(|r| r.key.clone()).collect::<Vec<_>>()
            })
        };
        set_owned(&t, &turns, &segments, true, &mut cx);
        t.update(&mut cx, |t, cx| t.toggle_tool("two", cx));
        assert_eq!(keys(&cx), ["msg:reply", "tool:two", "msg:other"]);

        segments.insert(1, first);
        set_owned(&t, &turns, &segments, false, &mut cx);
        t.read_with(&cx, |t, _| assert!(t.reply.is_none()));
        t.update(&mut cx, |t, cx| {
            segments[0]["content"] = json!("Updated");
            assert!(t.update_stream(&segments[0], cx));
            t.toggle_tool("one", cx);
            assert_eq!(t.rows[1].markdown_source().as_deref(), Some("Updated"));
            t.toggle_tool("next", cx);
            t.toggle_tool("late", cx);
            assert_eq!(
                t.rows[3].parent.as_ref().unwrap().label.as_ref(),
                "Subagent 2 · Ferry"
            );
            assert_eq!(
                t.rows[4].parent.as_ref().unwrap().label.as_ref(),
                "Subagent 1 · Survey"
            );
        });
        assert_eq!(
            keys(&cx),
            [
                "tool:one",
                "msg:early",
                "tool:next",
                "msg:inside",
                "tool:late",
                "msg:reply",
                "tool:two",
                "msg:other"
            ]
        );
        t.update(&mut cx, |t, cx| {
            t.toggle_tool("one", cx);
            assert!(!t.expanded_tools.contains_key("late"));
            t.toggle_tool("one", cx);
        });
        assert!(!keys(&cx).contains(&"msg:inside".to_string()));
        set_owned(&t, &turns, &segments, true, &mut cx);
        assert_eq!(keys(&cx), ["tool:one", "msg:reply", "tool:two"]);
    }

    #[test]
    fn retry_targets_the_failed_turn_once_even_with_multiple_segments() {
        let turn = json!({"id":"turn","role":"assistant","status":"failed"});
        let segments = ["first", "last"].map(|id| {
            json!({
                "id":id, "turn_id":"turn", "kind":"assistant_message", "status":"failed"
            })
        });
        let (rows, _) = build_all_rows(
            &[&turn],
            &[&segments[0], &segments[1]],
            &Workflows::default(),
        );
        let retries: Vec<_> = rows
            .iter()
            .filter_map(|row| match &row.kind {
                RowKind::Assistant {
                    id,
                    retry: Some(turn),
                    ..
                } => Some((id.as_str(), turn.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(retries, [("last", "turn")]);
    }

    #[gpui::test]
    fn subagent_disclosure_respects_thinking_questions_and_turn_failures(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant","status":"failed","error":"Main failure"})];
        let segments = [
            json!({"id":"one","kind":"tool_call","turn_id":"a",
                "tool_call":{"kind":"subagent","id":"agent","title":"Survey"}}),
            json!({"id":"idea","kind":"reasoning","turn_id":"a","parent_call_id":"agent","content":"**Look north**\nReview route"}),
            json!({"id":"q","kind":"assistant_message","turn_id":"a","parent_call_id":"agent","content":"PRIVATE",
                "request_user_input":{"status":"answered","questions":[{"id":"q","question":"Key?","is_secret":true}],"answers":{"q":"PRIVATE"}}}),
            json!({"id":"error","kind":"assistant_message","turn_id":"a","parent_call_id":"agent","status":"failed","error":"Survey failure"}),
        ];
        set_owned(&t, &turns, &segments, true, &mut cx);
        let check = |cx: &mut VisualTestContext, open: bool, thinking: bool| {
            cx.run_until_parked();
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            assert!(tree.contains("Main failure"));
            assert_eq!(tree.matches("Retry failed turn").count(), 1);
            assert_eq!(tree.contains("Activity of Subagent 1 · Survey"), open);
            assert!(!tree.contains("PRIVATE"));
            assert_eq!(tree.contains("Subagent 1 · Survey · Survey failure"), open);
            assert_eq!(tree.contains("Answer submitted"), open);
            assert_eq!(tree.contains("Look north"), thinking);
        };
        check(&mut cx, false, false);
        t.update(&mut cx, |t, cx| t.toggle_tool("one", cx));
        check(&mut cx, true, false);
        t.update(&mut cx, |t, cx| t.set_show_thinking(true, false, cx));
        check(&mut cx, true, true);
        t.update(&mut cx, |t, cx| t.toggle_tool("one", cx));
        check(&mut cx, false, false);
    }

    #[test]
    fn completed_turn_time_uses_own_work_and_ignores_later_events() {
        let mut turn = json!({"timestamp":"2026-06-12T23:05:00-04:00","status":"complete"});
        let mut answer = json!({"kind":"assistant_message","completed_at":"2026-06-13T03:06:14Z"});
        let peer = json!({"kind":"peer_message","completed_at":"2026-06-14T03:00:00Z"});
        assert_eq!(
            turn_metadata(&turn, &[&answer, &peer]),
            "· 03:05 UTC · worked 1m 14s"
        );
        turn["status"] = json!("streaming");
        assert_eq!(turn_metadata(&turn, &[&answer]), "· 03:05 UTC");
        turn["status"] = json!("complete");
        turn["timestamp"] = json!("invalid");
        assert!(turn_metadata(&turn, &[&answer]).is_empty());
        answer["timestamp"] = json!("2026-06-13T03:06:02Z");
        assert_eq!(turn_metadata(&turn, &[&answer]), "· 03:06 UTC · worked 12s");
        answer["completed_at"] = json!("2026-06-13T03:06:00Z");
        assert_eq!(turn_metadata(&turn, &[&answer]), "· 03:06 UTC");
        answer["completed_at"] = Value::Null;
        assert_eq!(turn_metadata(&turn, &[&answer]), "· 03:06 UTC");
    }

    #[gpui::test]
    fn groups_stop_at_turns_subagents_text_notices_and_hidden_thinking(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        let turns = ["a", "b"].map(|id| json!({"id":id,"role":"assistant"}));
        let call =
            |id, turn| json!({"id":id,"turn_id":turn,"kind":"tool_call","tool_call":{"title":id}});
        let segments = [
            call("1", "a"),
            call("2", "b"),
            json!({"id":"agent","turn_id":"b","kind":"tool_call","tool_call":{"kind":"subagent"}}),
            call("3", "b"),
            json!({"id":"think","turn_id":"b","kind":"reasoning","content":"Thought"}),
            call("4", "b"),
            json!({"id":"answer","turn_id":"b","kind":"assistant_message","content":"Ready"}),
            call("5", "b"),
            json!({"id":"notice","turn_id":"b","kind":"context_compaction"}),
            call("6", "b"),
            call("7", "b"),
        ];
        set_owned(&t, &turns, &segments, true, &mut cx);
        t.read_with(&cx, |t, _| {
            assert_eq!(
                t.rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
                [
                    "tool:1",
                    "tool:2",
                    "tool:agent",
                    "tool:3",
                    "tool:4",
                    "msg:answer",
                    "tool:5",
                    "notice:notice",
                    "group:tool:6"
                ]
            );
            assert_eq!(
                t.rows.last().unwrap().reading_text(false, None),
                "2 tool calls"
            );
        });

        let turn = json!({"id":"a","role":"assistant","status":"complete","timestamp":"2026-06-12T03:05:00Z"});
        let steered = [
            json!({"id":"r","turn_id":"a","kind":"reasoning","content":"Thought"}),
            json!({"id":"u","turn_id":"a","kind":"user_message","content":"Take the east trail"}),
            json!({"id":"m","turn_id":"a","kind":"assistant_message","content":"Ready","completed_at":"2026-06-12T03:05:12Z"}),
        ];
        set_owned(&t, &[turn], &steered, true, &mut cx);
        t.read_with(&cx, |t, _| {
            assert_eq!(t.rows[1].key, "msg:m");
            assert_eq!(
                t.rows[1].turn_header.as_deref(),
                Some("· 03:05 UTC · worked 12s")
            );
        });
    }

    #[gpui::test]
    fn tool_group_promotion_preserves_open_result_offset(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        let turns = [json!({"id":"a","role":"assistant"})];
        let calls = [
            json!({"id":"one","turn_id":"a","kind":"tool_call","tool_call":{"title":"North","output":"Line\n".repeat(80)}}),
            json!({"id":"two","turn_id":"a","kind":"tool_call","tool_call":{"title":"East"}}),
        ];
        let window = cx.update(|w, _| w.window_handle());
        cx.simulate_window_resize(window, gpui::size(px(640.), px(180.)));
        set_owned(&t, &turns, &calls[..1], true, &mut cx);
        t.update(&mut cx, |t, cx| t.toggle_tool("one", cx));
        cx.run_until_parked();
        t.update(&mut cx, |t, cx| {
            t.scroller.update(cx, |s, cx| {
                s.scroll_to_offset(
                    gpui::ListOffset {
                        item_ix: 0,
                        offset_in_item: px(23.),
                    },
                    cx,
                )
            })
        });
        let check = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            t.read_with(cx, |t, cx| {
                let pos = t.scroll_position(cx).unwrap();
                assert_eq!(pos.key, "tool:one");
                assert_eq!(pos.offset.offset_in_item, px(23.));
            });
        };
        check(&mut cx);
        set_owned(&t, &turns, &calls, false, &mut cx);
        check(&mut cx);
    }

    fn focused_label(cx: &mut VisualTestContext) -> Value {
        cx.run_until_parked();
        let tree: Value =
            serde_json::from_str(&cx.update(|w, _| w.debug_a11y_tree_json().unwrap())).unwrap();
        tree["nodes"][tree["gpui_focus"].as_str().unwrap_or_default()]["aria"]["label"].clone()
    }

    fn check_promotion_focus(cx: &mut TestAppContext, home: bool) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant"})];
        let calls = ["North", "East"]
            .map(|id| json!({"id":id,"turn_id":"a","kind":"tool_call","tool_call":{"title":id}}));
        set_owned(&t, &turns, &calls[..1], true, &mut cx);
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        if home {
            cx.simulate_keystrokes("home");
        }
        assert_eq!(focused_label(&mut cx), "Expand North");
        set_owned(&t, &turns, &calls, false, &mut cx);
        assert_eq!(focused_label(&mut cx), "Expand 2 tool calls");
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert_eq!(focused_label(&mut cx), "Collapse 2 tool calls");
        t.read_with(&cx, |t, _| assert_eq!(t.rows.len(), 3));
    }

    #[gpui::test]
    fn tool_group_promotion_keeps_home_focus(cx: &mut TestAppContext) {
        check_promotion_focus(cx, true);
    }

    #[gpui::test]
    fn tool_group_promotion_keeps_tab_focus(cx: &mut TestAppContext) {
        check_promotion_focus(cx, false);
    }

    fn check_row_focus(cx: &mut VisualTestContext, steps: &[(&str, &str)]) {
        for &(key, label) in steps {
            cx.simulate_keystrokes(key);
            if key == "enter" {
                cx.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse("enter").unwrap(),
                });
            }
            assert_eq!(focused_label(cx), label, "after {key}");
        }
    }

    #[gpui::test]
    fn adjacent_tool_returns_focus_to_answer_at_tail(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant"})];
        let segments = [
            json!({"id":"n","turn_id":"a","kind":"tool_call","tool_call":{"title":"North"}}),
            json!({"id":"m","turn_id":"a","kind":"assistant_message","content":"Ready"}),
        ];
        set_owned(&t, &turns, &segments, true, &mut cx);
        cx.run_until_parked();
        t.read_with(&cx, |t, cx| {
            assert!(t.scroller.read(cx).is_following_tail())
        });
        check_row_focus(
            &mut cx,
            &[
                ("tab", "Expand North"),
                ("end", "Spark · Ready"),
                ("shift-tab", "Expand North"),
                ("tab", "Spark · Ready"),
            ],
        );
    }

    // While following the tail GPUI lays out rows in reverse.
    fn scroll_to_first_row(t: &Entity<Transcript>, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        t.update(cx, |t, cx| {
            t.scroller.update(cx, |s, cx| s.scroll_to_item(0, cx))
        });
        cx.run_until_parked();
        t.read_with(cx, |t, cx| {
            assert!(!t.scroller.read(cx).is_following_tail())
        });
    }

    #[gpui::test]
    fn adjacent_tool_returns_focus_to_thinking_when_scrolled_up(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant"})];
        let segments = [
            json!({"id":"r","turn_id":"a","kind":"reasoning","content":"**Route**"}),
            json!({"id":"n","turn_id":"a","kind":"tool_call","tool_call":{"title":"North"}}),
            json!({"id":"m","turn_id":"a","kind":"assistant_message","content":"Line\n\n".repeat(100)}),
        ];
        t.update(&mut cx, |t, cx| t.set_show_thinking(true, false, cx));
        set_owned(&t, &turns, &segments, true, &mut cx);
        scroll_to_first_row(&t, &mut cx);
        check_row_focus(
            &mut cx,
            &[
                ("tab", "Hide thinking"),
                ("tab", "**Route**"),
                ("home", "**Route**"),
                ("tab", "Expand North"),
                ("shift-tab", "**Route**"),
            ],
        );
    }

    fn check_tool_focus(cx: &mut TestAppContext, steps: &[(&str, &str)]) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant"})];
        let segments = [
            json!({"id":"n","turn_id":"a","kind":"tool_call","tool_call":{"title":"North"}}),
            json!({"id":"e","turn_id":"a","kind":"tool_call","tool_call":{"title":"East"}}),
            json!({"id":"m","turn_id":"a","kind":"assistant_message","content":"Line\n\n".repeat(100)}),
        ];
        set_owned(&t, &turns, &segments, true, &mut cx);
        scroll_to_first_row(&t, &mut cx);
        check_row_focus(&mut cx, steps);
        t.read_with(&cx, |t, _| assert_eq!(t.rows.len(), 4));
    }

    #[gpui::test]
    fn tool_group_keeps_focus_after_shift_tab_and_collapse(cx: &mut TestAppContext) {
        check_tool_focus(
            cx,
            &[
                ("tab", "Expand 2 tool calls"),
                ("enter", "Collapse 2 tool calls"),
                ("tab", "Expand North"),
                ("shift-tab", "Collapse 2 tool calls"),
                ("enter", "Expand 2 tool calls"),
                ("enter", "Collapse 2 tool calls"),
            ],
        );
    }

    #[gpui::test]
    fn mixed_navigation_returns_to_group_heading(cx: &mut TestAppContext) {
        check_tool_focus(
            cx,
            &[
                ("tab", "Expand 2 tool calls"),
                ("home", "Expand 2 tool calls"),
                ("enter", "Collapse 2 tool calls"),
                ("tab", "Expand North"),
                ("shift-tab", "Collapse 2 tool calls"),
                ("enter", "Expand 2 tool calls"),
                ("enter", "Collapse 2 tool calls"),
            ],
        );
    }

    #[gpui::test]
    fn mixed_navigation_returns_to_first_call(cx: &mut TestAppContext) {
        check_tool_focus(
            cx,
            &[
                ("tab", "Expand 2 tool calls"),
                ("enter", "Collapse 2 tool calls"),
                ("down", "Expand North"),
                ("tab", "Expand East"),
                ("shift-tab", "Expand North"),
            ],
        );
    }

    #[gpui::test]
    fn tool_group_keyboard_and_output_survive_streaming(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant"})];
        let mut calls = ["North", "South", "East"].map(|id| {
            json!({"id":id,"turn_id":"a","kind":"tool_call",
            "tool_call":{"title":id,"kind":"command_execution","status":"completed"}})
        });
        calls[1]["tool_call"]["status"] = json!("failed");
        calls[0]["tool_call"]["status"] = json!("running");
        set_owned(&t, &turns, &calls[..2], true, &mut cx);
        let tree = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|w, _| w.debug_a11y_tree_json().unwrap())
        };
        let enter = |cx: &mut VisualTestContext| {
            cx.simulate_keystrokes("enter");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
        };
        let collapsed = tree(&mut cx);
        assert!(collapsed.contains("Expand 2 tool calls · 1 failed · Running…"));
        assert!(!collapsed.contains("North"));
        calls[0]["tool_call"]["output"] = json!("Hidden");
        t.update(&mut cx, |t, cx| assert!(t.update_stream(&calls[0], cx)));
        cx.update(|w, cx| w.focus_next(cx));
        enter(&mut cx);
        assert!(tree(&mut cx).contains("Expand North"));
        cx.simulate_keystrokes("down");
        enter(&mut cx);
        assert!(tree(&mut cx).contains("Hidden"));
        calls[0]["tool_call"]["output"] = json!("Updated");
        t.update(&mut cx, |t, cx| assert!(t.update_stream(&calls[0], cx)));
        calls[0]["tool_call"]["status"] = json!("completed");
        set_owned(&t, &turns, &calls, false, &mut cx);
        let expanded = tree(&mut cx);
        assert!(expanded.contains("Collapse Ran 3 commands · 1 failed"));
        assert!(expanded.contains("Updated"));
        cx.simulate_keystrokes("up");
        enter(&mut cx);
        assert!(!tree(&mut cx).contains("North"));
        set_owned(&t, &turns, &calls[..1], false, &mut cx);
        t.update(&mut cx, |t, cx| t.toggle_tool("North", cx));
        set_owned(&t, &turns, &calls, false, &mut cx);
        assert!(tree(&mut cx).contains("Updated"));
    }

    #[gpui::test]
    fn keyboard_toggles_tool_results_independently_across_turns(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = ["a", "b"].map(|id| json!({"id":id,"role":"assistant","status":"complete"}));
        // Older rows may store a command only in the title.
        let long = format!("North {}", "é".repeat(114));
        let full_title = format!("{long} last word");
        let tools = [
            json!({"id":"n","turn_id":"a","kind":"tool_call","tool_call":{
                "id":"call-1","title":full_title,"output":"3 km"}}),
            json!({"id":"e","turn_id":"b","kind":"tool_call","tool_call":{
                "id":"call-1","title":"Measure","command":"East\nCheck route","status":"failed",
                "output":"No route","output_truncated":true}}),
        ];
        set_owned(&t, &turns, &tools, true, &mut cx);

        let check = |cx: &mut VisualTestContext, north: bool, east: bool| {
            cx.run_until_parked();
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            let parsed: Value = serde_json::from_str(&tree).unwrap();
            let nodes = parsed["nodes"].as_object().unwrap();
            assert_eq!(tree.contains("Showing truncated preview."), east);
            assert_eq!(tree.contains("Check route"), east);
            assert_eq!(
                nodes.values().any(|n| n["aria"]["value"] == full_title),
                north
            );
            for (label, output, expanded) in [
                (format!("{long}…").as_str(), "3 km", north),
                ("Measure, East…, Failed", "No route", east),
            ] {
                let action = if expanded { "Collapse" } else { "Expand" };
                let label = format!("{action} {label}");
                assert!(
                    nodes.values().any(|n| {
                        let a = &n["aria"];
                        a["role"] == "Button"
                            && a["label"] == label
                            && a["expanded"] == expanded
                            && n["children"].is_null()
                    }),
                    "{label} expanded={expanded}"
                );
                assert_eq!(tree.contains(output), expanded);
            }
        };
        let press = |cx: &mut VisualTestContext, key: &'static str| {
            cx.simulate_keystrokes(key);
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
            });
        };
        check(&mut cx, false, false);
        cx.update(|w, cx| w.focus_next(cx));
        press(&mut cx, "enter");
        check(&mut cx, true, false);
        cx.update(|w, cx| w.focus_next(cx));
        press(&mut cx, "space");
        check(&mut cx, true, true);
        press(&mut cx, "enter");
        check(&mut cx, true, false);
    }

    #[gpui::test]
    fn reply_status_stays_mounted_between_answers(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let status = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let tree: Value =
                serde_json::from_str(&cx.update(|w, _| w.debug_a11y_tree_json().unwrap())).unwrap();
            let n = tree["nodes"]
                .as_object()
                .unwrap()
                .values()
                .find(|n| n["aria"]["role"] == "Status")
                .unwrap();
            (n["accesskit_id"].clone(), n["aria"]["label"].clone())
        };
        let turns = [
            json!({"id":"a","role":"assistant","status":"complete","content":"First"}),
            json!({"id":"b","role":"user","kind":"message","content":"Next?"}),
            json!({"id":"c","role":"assistant","status":"complete","content":"Second"}),
        ];
        set_owned(&t, &turns[..1], &[], true, &mut cx);
        let (id, name) = status(&mut cx);
        assert_eq!(name, Value::Null);
        assert!(!id.is_null());
        set_owned(&t, &turns[..2], &[], false, &mut cx);
        assert_eq!(status(&mut cx), (id.clone(), Value::Null));
        set_owned(&t, &turns, &[], false, &mut cx);
        assert_eq!(status(&mut cx), (id.clone(), json!("Spark · Second")));

        // Leave this transcript, then reopen the same one without reloading history.
        cx.update(|w, cx| w.replace_root(cx, |w, cx| Root::new(cx.new(Transcript::new), w, cx)));
        cx.run_until_parked();
        cx.update(|w, cx| w.replace_root(cx, |w, cx| Root::new(t.clone(), w, cx)));
        let (reopened, name) = status(&mut cx);
        assert_eq!(name, Value::Null);
        assert_ne!(id, reopened);
    }

    #[gpui::test]
    fn a_queued_message_does_not_hide_an_incoming_reply(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        let mut turns = vec![
            json!({"id":"older","role":"assistant","status":"complete","content":"Earlier"}),
            json!({"id":"q","role":"user","content":"Question"}),
            json!({"id":"a","role":"assistant","status":"streaming"}),
            json!({"id":"b","role":"user","status":"queued","content":"Next?"}),
        ];
        let mut segments = [json!({"id":"s","turn_id":"a","kind":"assistant_message",
            "content":"First","status":"streaming"})];
        set_owned(&t, &turns[1..], &segments, true, &mut cx);
        set_owned(&t, &turns, &segments, false, &mut cx);
        t.read_with(&cx, |t, _| assert!(t.reply.is_none()));

        turns[2]["status"] = json!("complete");
        segments[0]["status"] = json!("complete");
        set_owned(&t, &turns, &segments, false, &mut cx);
        t.read_with(&cx, |t, _| {
            assert_eq!(t.reply.as_deref(), Some("Spark · First"))
        });

        turns[3]["status"] = json!("complete");
        turns.push(json!({"id":"c","role":"assistant","status":"streaming"}));
        set_owned(&t, &turns, &segments, false, &mut cx);
        t.read_with(&cx, |t, _| {
            assert_eq!(t.reply.as_deref(), Some("Spark · First"))
        });
    }

    #[gpui::test]
    fn read_and_open_offscreen_rows_without_a_pointer(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let mut turns = vec![json!({"id":"first","role":"assistant","status":"complete"})];
        turns.extend((1..50).map(|i| {
            json!({"id":i.to_string(), "role":"user","kind":"message",
            "status":"complete","content":format!("Turn {i}")})
        }));
        let tools = [
            json!({"id":"s","turn_id":"first","kind":"tool_call","tool_call":{
            "title":"Check route","output":"North"}}),
        ];
        set_owned(&t, &turns, &tools, true, &mut cx);
        let tree = |cx: &mut VisualTestContext| -> Value {
            cx.run_until_parked();
            serde_json::from_str(&cx.update(|w, _| w.debug_a11y_tree_json().unwrap())).unwrap()
        };
        let focused = |cx: &mut VisualTestContext| {
            let tree = tree(cx);
            tree["nodes"][tree["gpui_focus"].as_str().unwrap()]["aria"]["label"].clone()
        };
        assert!(!tree(&mut cx).to_string().contains("Check route"));
        cx.update(|w, cx| w.focus_next(cx));
        cx.simulate_keystrokes("home");
        assert_eq!(focused(&mut cx), "Expand Check route");
        let focused_id = |cx: &mut VisualTestContext| {
            let tree = tree(cx);
            tree["nodes"][tree["gpui_focus"].as_str().unwrap()]["accesskit_id"].clone()
        };
        let first = focused_id(&mut cx);
        cx.simulate_keystrokes("end");
        assert!(!tree(&mut cx).to_string().contains("Check route"));
        cx.simulate_keystrokes("home");
        assert_eq!(focused(&mut cx), "Expand Check route");
        assert_ne!(first, focused_id(&mut cx));
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(tree(&mut cx).to_string().contains("North"));
        cx.simulate_keystrokes("down");
        assert_eq!(focused(&mut cx), "You · Turn 1");
        cx.simulate_keystrokes("end");
        assert_eq!(focused(&mut cx), "You · Turn 49");
        cx.simulate_keystrokes("up");
        assert_eq!(focused(&mut cx), "You · Turn 48");
    }

    #[gpui::test]
    fn keyboard_scrolls_each_long_tool_panel(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        let turns = [json!({"id":"a","role":"assistant","status":"complete"})];
        let mut tool = json!({"id":"s","turn_id":"a","kind":"tool_call","tool_call":{
            "title":"Check route", "output":"Start",
            "file_changes":[{"path":"short","diff":"+a"},{"path":"long","diff":"+new\n".repeat(50)}]
        }});
        set_owned(&t, &turns, std::slice::from_ref(&tool), true, &mut cx);
        cx.update(|w, cx| w.focus_next(cx));

        let heading = cx.update(|w, cx| w.focused(cx).unwrap());
        // Observe the real offsets after layout without adding hooks to the view.
        let (tx, rx) = std::sync::mpsc::channel();
        let _sub = cx.update(|_, cx| {
            cx.observe_new::<gpui::ScrollHandle>(move |s, _, _| tx.send(s.clone()).unwrap())
        });
        t.update(&mut cx, |t, cx| t.toggle_tool("s", cx));
        cx.update(|w, cx| w.simulate_next_frame(cx));
        cx.run_until_parked();
        tool["tool_call"]["output"] = json!("Stop\n".repeat(40));
        t.update(&mut cx, |t, cx| assert!(t.update_stream(&tool, cx)));
        cx.update(|w, cx| w.simulate_next_frame(cx));
        cx.run_until_parked();
        let panels: Vec<_> = rx.try_iter().collect();
        let [short, diff, output] = panels.as_slice() else {
            panic!("{} panels", panels.len())
        };
        let top = |s: &gpui::ScrollHandle| -s.offset().y;
        cx.simulate_click(diff.bounds().center(), gpui::Modifiers::none());
        assert_eq!(cx.update(|w, cx| w.focused(cx).unwrap()), heading);
        cx.update(|w, cx| w.focus_next(cx)); // skips the short patch
        cx.simulate_keystrokes("end");
        assert_eq!(top(diff), diff.max_offset().y);
        assert_eq!(top(output), px(0.));
        cx.update(|w, cx| w.focus_next(cx));
        cx.simulate_keystrokes("ctrl-end");
        assert_eq!(top(output), px(0.));
        cx.update(|w, cx| {
            w.dispatch_keystroke(gpui::Keystroke::parse("pageup").unwrap(), cx);
            assert_eq!(top(output), px(0.));
            w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx);
        });
        let line = top(output);
        assert!(line > px(0.));
        cx.simulate_keystrokes("pagedown");
        assert!(top(output) > line * 2.);
        cx.simulate_keystrokes("pageup");
        assert_eq!(top(output), line);
        cx.simulate_keystrokes("up");
        assert_eq!(top(output), px(0.));
        cx.update(|w, cx| w.focus_prev(cx));
        assert_eq!(top(diff), diff.max_offset().y);
        cx.simulate_keystrokes("home");
        assert_eq!(top(diff), px(0.));

        let window = cx.update(|w, _| w.window_handle());
        cx.simulate_window_resize(window, gpui::size(px(650.), px(146.)));
        cx.run_until_parked();
        let visible =
            |s: &gpui::ScrollHandle| s.bounds().top() >= px(0.) && s.bounds().bottom() <= px(146.);
        cx.simulate_keystrokes("tab");
        assert!(visible(output));
        cx.simulate_keystrokes("shift-tab");
        assert!(visible(diff));
        // The short patch above the viewport is still skipped on the way back.
        cx.update(|w, cx| w.simulate_next_frame(cx));
        assert!(short.bounds().bottom() <= px(0.));
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(cx.update(|w, cx| w.focused(cx).unwrap()), heading);
    }

    #[gpui::test]
    fn transcript_text_and_patch_colors_follow_the_theme(cx: &mut TestAppContext) {
        use gpui_component::ThemeMode;

        fn luminance(color: Hsla) -> f32 {
            let linear = |v: f32| {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            let rgb = color.to_rgb();
            0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
        }

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::configure_code_colors(Theme::global_mut(cx));
            for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Dark] {
                Theme::change(mode, None, cx);
                let theme = cx.theme();
                let text = transcript_colors(theme);
                let check = |fg, bg| {
                    let (a, b) = (luminance(bg), luminance(fg));
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(
                        ratio >= 4.5,
                        "{mode:?}: {fg:?} on {bg:?} has contrast {ratio:.2}"
                    );
                };
                check(theme.muted_foreground, text.card);
                let style = Transcript::markdown_style(theme);
                let muted = theme.muted_foreground;
                check(style.inline_code.color.unwrap_or(muted), theme.accent);
                check(style.code_block.text.color.unwrap_or(muted), theme.muted);
                for name in [
                    "comment",
                    "comment.doc",
                    "attribute",
                    "link_uri",
                    "boolean",
                    "constant",
                    "variable.special",
                    "tag",
                ] {
                    let color = theme.highlight_theme.style(name).unwrap().color.unwrap();
                    check(color, theme.muted);
                    check(color, theme.muted.blend(theme.selection));
                }
                for bg in [theme.background, theme.muted, theme.accent] {
                    for fg in [
                        theme.foreground,
                        text.accent,
                        text.muted,
                        text.info,
                        text.warning,
                        text.danger,
                        text.success,
                    ] {
                        check(fg, bg);
                    }
                }
                if mode.is_dark() {
                    assert_eq!(text.success, theme.success);
                    assert_eq!(text.danger, theme.danger);
                }
                assert_ne!(text.success, text.danger);
                patch_colors_distinguish_headers_and_edits(&text);
            }
        });
    }

    fn patch_colors_distinguish_headers_and_edits(theme: &TranscriptColors) {
        let muted = theme.muted;
        let colors = |diff: &'static str| {
            diff_highlights(diff, theme)
                .map(|(range, style)| (&diff[range], style.color.unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            colors("-旧\n+new"),
            [("-旧\n", theme.danger), ("+new", theme.success)]
        );
        assert_eq!(
            colors("--- file\n@@\n same\n---旧\n+new\ndiff next\n+++ file"),
            [
                ("--- file\n", muted),
                ("@@\n", muted),
                ("---旧\n", theme.danger),
                ("+new\n", theme.success),
                ("diff next\n", muted),
                ("+++ file", muted)
            ]
        );
    }

    #[gpui::test]
    fn expanded_tools_show_reported_files_and_literal_patches(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant","status":"complete"})];
        let diff = "@@\n-旧\n+![track](https://example.invalid/map)\n context  \n";
        let mut tool = json!({"id":"s","turn_id":"a","kind":"tool_call","tool_call":{
            "title":"Edit maps","command":"trail update","output":"Done.",
            "file_paths":["old.md","new.md","extra.md","extra.md"],
            "file_changes":[{"kind":"move","path":"new.md","move_from":"old.md","diff":diff},
                {"kind":"delete","path":"west.md","truncated":true,"diff":""},
                {"kind":"update","path":"new.md","diff":"-a\n+b"}]
        }});
        let tree = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|w, _| w.debug_a11y_tree_json().unwrap())
        };
        set_owned(&t, &turns, std::slice::from_ref(&tool), true, &mut cx);
        assert!(!tree(&mut cx).contains("new.md"));
        t.update(&mut cx, |t, cx| t.toggle_tool("s", cx));
        let open = tree(&mut cx);
        assert!(open.contains("Moved old.md → new.md"));
        assert!(open.contains("Deleted west.md") && open.contains("Preview truncated"));
        assert!(open.contains("Updated new.md") && open.contains("Done."));
        assert_eq!(open.matches("extra.md").count(), 1);
        assert_eq!(open.matches("old.md").count(), 1);
        assert_eq!(open.matches("new.md").count(), 2);
        let has_label = |tree: &str, text: &str| {
            let data: Value = serde_json::from_str(tree).unwrap();
            data["nodes"]
                .as_object()
                .unwrap()
                .values()
                .any(|n| n["aria"]["value"] == text)
        };
        assert!(has_label(&open, diff) && has_label(&open, "-a\n+b"));
        assert!(has_label(&open, "trail update"));
        tool["tool_call"] = json!({"title":"Read maps","file_paths":["east.md","south.md"]});
        set_owned(&t, &turns, &[tool], false, &mut cx);
        let updated = tree(&mut cx);
        assert!(updated.contains("Collapse Read maps, east.md"));
        assert!(has_label(&updated, "east.md") && has_label(&updated, "south.md"));
        assert!(!updated.contains("new.md"));
    }

    #[gpui::test]
    fn window_loads_tool_output_on_open_and_after_sync(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let cx = cx.add_empty_window();
        let app = cx.update(|w, cx| cx.new(|cx| crate::Spark::new(crate::Api::offline(), w, cx)));
        let transcript = app.update(cx, |view, _| {
            view.live = None;
            view.disconnected = false;
            view.active = Some("chat".into());
            view.chats.entry("chat".into()).or_default();
            view.history.generation = Some("db".into());
            view.transcript.clone()
        });
        // Inspect scheduled reads synchronously, then drop them before polling any HTTP.
        let change = |cx: &mut VisualTestContext, rows: Value| {
            let frame = json!({"type":"conversation.changes","resource":{"id":"chat"},
                "payload":{"generation":"db","rows":rows}});
            cx.update(|w, cx| app.update(cx, |v, cx| v.receive(frame, w, cx).unwrap()));
        };
        let segment = |rev: &str, status: &str| {
            json!({
                "id":"s","kind":"segment","conversation_id":"chat","revision":rev,"deleted":false,
                "payload":{"id":"s","turn_id":"t","order":1,"kind":"tool_call","status":status,
                    "tool_call":{"id":"call-1","title":"Measure","output":"Sample","output_truncated":true}}
            })
        };
        let toggle =
            |cx: &mut VisualTestContext| transcript.update(cx, |t, cx| t.toggle_tool("s", cx));
        let reading = |cx: &VisualTestContext| {
            transcript.read_with(cx, |t, _| {
                t.expanded_tools["s"].as_ref().map(|read| read.revision)
            })
        };
        change(
            cx,
            json!([{"id":"t","kind":"turn","position":"1","conversation_id":"chat",
            "revision":"1","deleted":false,"payload":{"id":"t","role":"assistant","status":"complete"}},
            segment("1","running")]),
        );
        toggle(cx);
        assert_eq!(reading(cx), None);
        change(cx, json!([segment("2", "complete")]));
        assert_eq!(reading(cx), Some(2));
        change(cx, json!([segment("3", "complete")]));
        assert_eq!(reading(cx), Some(3));
        toggle(cx);
        toggle(cx);
        assert_eq!(reading(cx), Some(3));
        toggle(cx);
        app.update(cx, |v, _| v.history_syncing = true);
        toggle(cx);
        assert_eq!(reading(cx), None);
        change(cx, json!([]));
        assert_eq!(reading(cx), Some(3));
        change(
            cx,
            json!([{"id":"s","kind":"segment","conversation_id":"chat","deleted":true,
            "payload":null,"revision":"4"}]),
        );
        transcript.read_with(cx, |t, _| assert!(t.expanded_tools.is_empty()));
        change(cx, json!([segment("5", "complete")]));
        app.update(cx, |v, _| v.disconnected = true);
        toggle(cx);
        assert_eq!(reading(cx), None);
        app.update(cx, |v, cx| v.reset_chat_state(cx));
        transcript.read_with(cx, |t, _| assert!(t.expanded_tools.is_empty()));
    }

    #[gpui::test]
    fn full_output_belongs_to_the_open_tool_revision(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant","status":"complete"})];
        let mut history = crate::History::default();
        history.generation = Some("db".into());
        let (tx, mut reads) = tokio::sync::mpsc::unbounded_channel();
        let sync = |cx: &mut VisualTestContext, history: &crate::History| {
            t.update(cx, |t, cx| {
                t.load_tool_outputs(
                    history,
                    |id| {
                        assert_eq!(id, "s");
                        let (send, receive) = tokio::sync::oneshot::channel();
                        tx.send(send).unwrap();
                        async move { receive.await.unwrap() }
                    },
                    cx,
                )
            });
            cx.run_until_parked();
        };
        let commit = |cx: &mut VisualTestContext,
                      history: &mut crate::History,
                      revision: &str,
                      status: &str,
                      truncated: bool| {
            let segment = json!({"id":"s","turn_id":"a","order":1,"kind":"tool_call","status":status,
                "tool_call":{"id":"call-1","title":"Measure","output":"Preview","output_truncated":truncated}});
            let rows = json!({"generation":"db","rows":[{"id":"s","kind":"segment","conversation_id":"chat",
                "revision":revision,"deleted":false,"payload":segment}]});
            history
                .merge("chat", serde_json::from_value(rows).unwrap(), false)
                .unwrap();
            set_owned(&t, &turns, &[segment], false, cx);
            sync(cx, history);
        };
        let tree = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|w, _| w.debug_a11y_tree_json().unwrap())
        };
        let toggle = |cx: &mut VisualTestContext| {
            cx.simulate_keystrokes("enter");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
        };

        commit(&mut cx, &mut history, "1", "streaming", true);
        cx.update(|w, cx| w.focus_next(cx));
        toggle(&mut cx);
        sync(&mut cx, &history);
        assert!(tree(&mut cx).contains("Preview"));
        assert!(reads.is_empty());

        commit(&mut cx, &mut history, "2", "complete", true);
        let pending = reads.try_recv().unwrap();
        sync(&mut cx, &history);
        assert!(reads.is_empty());
        let loading = tree(&mut cx);
        let tree_data: Value = serde_json::from_str(&loading).unwrap();
        assert!(loading.contains("Preview"));
        assert!(
            tree_data["nodes"]
                .as_object()
                .unwrap()
                .values()
                .any(|node| {
                    node["aria"]["role"] == "Status"
                        && node["aria"]["label"] == "Loading full output…"
                })
        );
        // The stored output can change even when the prefix stays the same.
        commit(&mut cx, &mut history, "3", "complete", true);
        assert!(pending.is_closed());
        reads
            .try_recv()
            .unwrap()
            .send(Err(anyhow::anyhow!("offline")))
            .unwrap();
        let failed = tree(&mut cx);
        assert!(failed.contains("Preview") && failed.contains("Could not load full output"));
        sync(&mut cx, &history);
        assert!(reads.is_empty());

        toggle(&mut cx);
        toggle(&mut cx);
        sync(&mut cx, &history);
        reads
            .try_recv()
            .unwrap()
            .send(Ok("Full text".into()))
            .unwrap();
        let loaded = tree(&mut cx);
        assert!(loaded.contains("Full text") && !loaded.contains("Preview"));
        commit(&mut cx, &mut history, "4", "complete", false);
        assert!(tree(&mut cx).contains("Preview") && reads.is_empty());

        commit(&mut cx, &mut history, "5", "failed", true);
        let pending = reads.try_recv().unwrap();
        toggle(&mut cx);
        cx.run_until_parked();
        assert!(pending.is_closed());
        toggle(&mut cx);
        sync(&mut cx, &history);
        let pending = reads.try_recv().unwrap();
        set_owned(&t, &turns, &[], true, &mut cx);
        cx.run_until_parked();
        assert!(pending.is_closed());
    }

    #[gpui::test]
    fn streamed_rows_match_full_projection_through_visibility_changes(cx: &mut TestAppContext) {
        let (transcript, mut cx) = mount(cx);
        let turn = json!({"id":"a","role":"assistant","status":"streaming"});
        let mut thinking = json!({"id":"r","turn_id":"a","kind":"reasoning","status":"streaming","content":"First"});
        let mut tool = json!({"id":"s","turn_id":"a","kind":"tool_call","tool_call":{
            "id":"call","output":"old","file_changes":[{"path":"east.md","diff":"-a\n+b"}]}});
        let mut answer = json!({"id":"m","turn_id":"a","kind":"assistant_message","status":"streaming","content":"Start"});
        transcript.update(&mut cx, |t, cx| {
            t.set(
                &[&turn],
                &[&thinking, &tool, &answer],
                &Workflows::default(),
                true,
                cx,
            )
        });
        cx.run_until_parked();
        let id = transcript.read_with(&cx, |t, _| t.texts["msg:m"].state.entity_id());
        let check = |t: &Transcript, segments: &[&Value]| {
            let (rows, has_thinking) = build_all_rows(&[&turn], segments, &Workflows::default());
            assert_eq!(t.has_thinking, has_thinking);
            assert!(t.all_rows == rows);
            assert!(
                t.rows
                    == filter_visible_rows(
                        &rows,
                        &t.expanded_tools,
                        &t.expanded_groups,
                        t.show_thinking,
                        false
                    )
            );
        };
        transcript.update(&mut cx, |t, cx| {
            thinking["content"] = json!("**Heading**\nUpdated summary");
            tool["tool_call"]["output"] = json!("  first line  ");
            answer["content"] = json!("Start **here**");
            for segment in [&thinking, &tool, &answer] {
                assert!(t.update_stream(segment, cx));
            }
            assert!(!t.texts.contains_key("think:r"));
            check(t, &[&thinking, &tool, &answer]);
            t.set_show_thinking(true, false, cx);
            t.expanded_tools.entry("s".into()).or_default();
            tool["tool_call"]["output"] = json!("first line\nsecond line");
            assert!(t.update_stream(&tool, cx));
            check(t, &[&thinking, &tool, &answer]);
        });
        cx.run_until_parked();
        transcript.update(&mut cx, |t, cx| {
            let state = &t.texts["msg:m"].state;
            assert_eq!(id, state.entity_id());
            assert!(state.read(cx).rendered_text().as_str().contains("here"));
            assert!(
                t.texts["think:r"]
                    .state
                    .read(cx)
                    .rendered_text()
                    .as_str()
                    .contains("Updated summary")
            );
            let mut question = answer.clone();
            question["request_user_input"] = json!({"status":"answered"});
            question["content"] = json!("Private");
            assert!(!t.update_stream(&question, cx));
            check(t, &[&thinking, &tool, &answer]);

            thinking["content"] = json!(" ");
            assert!(!t.update_stream(&thinking, cx));
            t.set(
                &[&turn],
                &[&thinking, &tool, &answer],
                &Workflows::default(),
                false,
                cx,
            );
            check(t, &[&thinking, &tool, &answer]);
        });
    }

    #[gpui::test]
    fn snapshot_keeps_code_and_copy_without_local_controls(cx: &mut TestAppContext) {
        let (view, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        for read_only in [false, true] {
            view.update(&mut cx, |t, _| t.read_only = read_only);
            set_owned(
                &view,
                &[
                    json!({"id":"u","role":"user","kind":"message","status":"complete",
                    "attachments":[{"id":"att-print","filename":"print.png","media_type":"image/png","size_bytes":32}]}),
                    json!({"id":"a","role":"assistant","status":"complete"}),
                ],
                &[
                    json!({"id":"r","turn_id":"a","order":1,"kind":"reasoning","content":"Checking."}),
                    json!({"id":"s","turn_id":"a","order":2,"kind":"assistant_message",
                    "content":"```mermaid\ngraph TD; A-->B\n```"}),
                ],
                true,
                &mut cx,
            );
            cx.run_until_parked();
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            assert!(tree.contains("\"Copy\""));
            assert!(!tree.contains("Preview print.png"));
            for label in ["Expand", "Show thinking", SAVE_LABEL] {
                assert_eq!(tree.contains(label), !read_only, "{label}");
            }
        }
    }

    #[gpui::test]
    fn streams_rich_markdown_safely_and_toggles_thinking_and_tools(cx: &mut TestAppContext) {
        let (transcript, mut cx) = mount(cx);
        let turns = vec![
            json!({ "id": "u1", "role": "user", "kind": "message", "content": "1. Check **literal** [x](y)", "status": "complete" }),
            json!({ "id": "a1", "role": "assistant", "kind": "message", "content": "", "status": "streaming" }),
        ];
        let wide = "wide".repeat(40);
        let initial_md = format!(
            "| Step | Wide |\n| --- | --- |\n| Review | {wide} |\n\n\
             Costs $31.10: $26.97\n\n$$\n\\frac{{1}}{{2}}\n$$\n\n\
             [web](https://example.com) [bad](javascript:alert(1)) ![remote](https://example.invalid/a.png)\n\n\
             <script>evil()</script>\n\n```rust\nfn answer() -> u32 {{ 42 }}\n```\n\n```mermaid\ngraph TD; A["
        );
        let mut segs = vec![
            json!({ "id": "s1", "turn_id": "a1", "order": 1, "kind": "reasoning", "status": "complete", "content": "Checked parser." }),
            json!({ "id": "s2", "turn_id": "a1", "order": 2, "kind": "tool_call", "status": "complete", "tool_call": { "id": "tc1", "kind": "command_execution", "status": "completed", "title": "cargo test", "command": "cargo test", "output": "ok" } }),
            json!({ "id": "s3", "turn_id": "a1", "order": 3, "kind": "assistant_message", "status": "streaming", "content": initial_md }),
        ];

        set_owned(&transcript, &turns, &segs, true, &mut cx);
        cx.run_until_parked();
        let (rows_before, msg_id_before) = transcript.read_with(&cx, |t, _| {
            assert!(t.has_thinking && !t.show_thinking);
            assert!(t.rows[1].turn_header.is_some());
            (
                t.rows.len(),
                t.texts.get("msg:s3").map(|c| c.state.entity_id()),
            )
        });
        assert_eq!(rows_before, 3); // user, tool (with Spark header), assistant msg
        assert!(msg_id_before.is_some());

        segs[2]["content"] = json!(format!(
            "{}Streaming]-->B[Rendered]\n```",
            segs[2]["content"].as_str().unwrap()
        ));
        segs[2]["status"] = json!("complete");
        set_owned(&transcript, &turns, &segs, false, &mut cx);
        cx.run_until_parked();

        transcript.read_with(&cx, |t, cx| {
            let cached = t.texts.get("msg:s3").expect("assistant text");
            assert_eq!(Some(cached.state.entity_id()), msg_id_before);
            let text = cached.state.read(cx).rendered_text();
            let s = text.as_str();
            assert!(
                s.contains("Review")
                    && s.contains("Costs $31.10: $26.97")
                    && s.contains("\\frac{1}{2}")
                    && s.contains("Streaming]-->B[Rendered]")
                    && s.contains("[image: remote]"),
                "unexpected rendered text: {s}"
            );
        });
        // The rich reply can fill the viewport. Scroll back to the question.
        transcript.update(&mut cx, |t, cx| {
            t.scroller.update(cx, |s, cx| s.scroll_to_item(0, cx));
        });
        cx.run_until_parked();
        transcript.read_with(&cx, |t, cx| {
            assert_eq!(
                t.texts
                    .get("user:u1")
                    .unwrap()
                    .state
                    .read(cx)
                    .rendered_text()
                    .as_str()
                    .trim(),
                "1. Check **literal** [x](y)"
            );
        });

        transcript.update(&mut cx, |t, cx| t.set_show_thinking(true, false, cx));
        cx.run_until_parked();
        transcript.read_with(&cx, |t, _| assert_eq!(t.rows.len(), 4));
        transcript.update(&mut cx, |t, cx| {
            t.expanded_tools.entry("s2".into()).or_default();
            assert!(
                matches!(&t.rows[2].kind, RowKind::Tool { id, .. } if t.expanded_tools.contains_key(id))
            );
            t.remeasure_row(2, cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn chat_keeps_scrolling_and_accessible_actions_while_typing(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let mut slot = None;
        let window = cx.add_window(|w, cx| {
            let app = cx.new(|cx| crate::Spark::new(crate::Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.page = crate::BasePage::Chat;
                v.active = Some("a".into());
                v.chats.entry("a".into()).or_default();
                v.drafts.entry("a".into()).or_default();
                v.history.generation = Some("db".into());
                v.composer.update(cx, |input, cx| input.focus(w, cx));
                slot = Some((v.transcript.clone(), v.composer.clone()));
            });
            Root::new(app, w, cx)
        });
        let (transcript, composer) = slot.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let turns: Vec<_> = (0..40)
            .map(|i| {
                json!({"id":i.to_string(), "role":"user", "kind":"message",
                "content":format!("Turn {i}"), "status":"complete"})
            })
            .collect();
        set_owned(&transcript, &turns, &[], true, &mut cx);
        cx.run_until_parked();
        cx.simulate_keystrokes("a b");
        transcript.update(&mut cx, |t, cx| {
            let list = t.scroller.read(cx);
            assert!(list.is_following_tail() && list.logical_scroll_top().item_ix < 39);
            assert!(!t.texts.contains_key("user:0"));
            t.scroller.update(cx, |s, cx| s.scroll_to_item(0, cx));
        });
        cx.run_until_parked();
        transcript.read_with(&cx, |t, _| assert!(t.texts.contains_key("user:0")));

        // A screen reader can connect after the window has already painted.
        cx.simulate_accessibility_activation();
        cx.simulate_keystrokes("c d");
        cx.run_until_parked();
        assert_eq!(composer.read_with(&cx, |input, _| input.value()), "abcd");
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("\"Copy\""));

        // A held key must not activate a second control as focus moves.
        set_owned(
            &transcript,
            &[
                turns[0].clone(),
                json!({"id":"a","role":"assistant","status":"complete"}),
            ],
            &[
                json!({"id":"s","turn_id":"a","kind":"tool_call","tool_call":{
                "title":"Run\nList files","command":"Run\nList files"}}),
            ],
            true,
            &mut cx,
        );
        cx.run_until_parked();
        cx.update(|w, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("untouched".into()));
            w.focus_prev(cx); // Tool heading
        });
        cx.simulate_keystrokes("space");
        cx.update(|w, cx| w.focus_prev(cx)); // Copy
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().unwrap().text())
                .as_deref(),
            Some("untouched")
        );

        cx.simulate_keystrokes("enter");
        cx.update(|w, cx| composer.update(cx, |input, cx| input.focus(w, cx)));
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(composer.read_with(&cx, |input, _| input.value()), "abcd");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(composer.read_with(&cx, |input, _| input.value()), "abcd\n");

        // Clicking the heading reveals the full command once and keeps the draft focused.
        #[cfg(debug_assertions)]
        {
            let heading = cx.debug_bounds("tool-toggle").unwrap();
            cx.simulate_click(heading.center(), gpui::Modifiers::none());
            cx.simulate_keystrokes("e");
            cx.run_until_parked();
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            assert_eq!(tree.matches("List files").count(), 1);
            assert_eq!(composer.read_with(&cx, |input, _| input.value()), "abcd\ne");
        }
    }

    #[gpui::test]
    fn jump_to_bottom_only_appears_away_from_the_tail(cx: &mut TestAppContext) {
        let (view, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let visible = |cx: &mut VisualTestContext| {
            cx.update(|w, _| w.debug_a11y_tree_json().unwrap().contains("Jump to bottom"))
        };
        assert!(!visible(&mut cx));
        let turns = (0..40).map(|i| json!({"id":i.to_string(),"role":"user","kind":"message","content":format!("Turn {i}"),"status":"complete"})).collect::<Vec<_>>();
        set_owned(&view, &turns, &[], true, &mut cx);
        cx.run_until_parked();
        assert!(!visible(&mut cx));
        view.update(&mut cx, |v, cx| {
            v.scroller.update(cx, |s, cx| s.scroll_to_item(0, cx))
        });
        cx.run_until_parked();
        assert!(visible(&mut cx));
        cx.update(|w, cx| w.focus_prev(cx));
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert!(!visible(&mut cx));
        view.read_with(&cx, |v, cx| {
            assert!(v.scroller.read(cx).is_following_tail())
        });
    }

    #[gpui::test]
    fn removing_cached_history_also_discards_its_scroll(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| crate::Spark::new(crate::Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.active = Some("a".into());
                v.chats.entry("a".into()).or_default().handle = "trail".into();
                v.summary_generation = Some("db".into());
                v.history.cursor_revision = Some(1);
                v.history.generation = Some("db".into());
                v.history.merge("a", serde_json::from_value(json!({"generation":"db","rows":[
                    {"kind":"turn","id":"u","position":"1","revision":"1","conversation_id":"a",
                    "deleted":false,"payload":{"id":"u","role":"user","content":"First"}}
                ]})).unwrap(), false).unwrap();
                v.show(true, cx);
                v.transcript.update(cx, |t, cx| {
                    t.scroller.update(cx, |s, cx| s.scroll_to_item(0, cx))
                });
                v.stash_active_history(cx);
                assert!(v.restore_cached_history(cx).is_some());
                assert!(v.transcript.read(cx).scroll_position(cx).is_some());
                v.stash_active_history(cx);
                v.history_cache.remove("a");
                assert!(v.restore_cached_history(cx).is_none());
            });
        });
    }

    #[gpui::test]
    fn long_chat_preserves_scroll_on_prepend_and_return(cx: &mut TestAppContext) {
        let (transcript, mut cx) = mount(cx);
        let make = |range: std::ops::Range<usize>| -> (Vec<Value>, Vec<Value>) {
            let (mut turns, mut segs) = (Vec::new(), Vec::new());
            for i in range {
                turns.push(json!({ "id": format!("u-{i}"), "role": "user", "kind": "message", "content": format!("Question {i}"), "status": "complete" }));
                turns.push(json!({ "id": format!("a-{i}"), "role": "assistant", "kind": "message", "content": "", "status": "complete" }));
                segs.push(json!({ "id": format!("s-{i}"), "turn_id": format!("a-{i}"), "order": 1, "kind": "assistant_message", "status": "complete", "content": format!("Answer **{i}**") }));
            }
            (turns, segs)
        };

        transcript.update(&mut cx, |t, cx| {
            t.set_earlier(
                Some(Earlier {
                    loading: false,
                    disabled: false,
                    error: None,
                }),
                cx,
            )
        });
        let (recent_t, recent_s) = make(20..40);
        set_owned(&transcript, &recent_t, &recent_s, true, &mut cx);
        cx.run_until_parked();
        transcript.read_with(&cx, |t, cx| {
            assert!(t.rows.len() == 40 && t.scroller.read(cx).is_following_tail())
        });

        transcript.update(&mut cx, |t, cx| {
            t.scroller.update(cx, |s, cx| {
                s.scroll_to_item(10, cx);
            })
        });
        cx.run_until_parked();

        let (all_t, mut all_s) = make(0..40);
        set_owned(&transcript, &all_t, &all_s, false, &mut cx);
        transcript.update(&mut cx, |t, cx| t.set_earlier(None, cx));
        cx.run_until_parked();
        transcript.read_with(&cx, |t, cx| {
            assert!(t.rows.len() == 80 && t.scroller.read(cx).logical_scroll_top().item_ix == 50);
            assert!(t.rows[..40].iter().all(|r| !t.texts.contains_key(&r.key)));
        });

        let (more_t, more_s) = make(0..41);
        set_owned(&transcript, &more_t, &more_s, false, &mut cx);
        cx.run_until_parked();
        transcript.read_with(&cx, |t, cx| {
            assert_eq!(t.scroller.read(cx).logical_scroll_top().item_ix, 50);
        });

        // The first render of an older row must use its latest text and image policy.
        all_s[0]["content"] = json!(format!(
            "![Map](https://example.invalid/map.png)\n\n{}",
            "Trail ".repeat(800)
        ));
        set_owned(&transcript, &all_t, &all_s, false, &mut cx);
        cx.run_until_parked();
        transcript.update(&mut cx, |t, cx| {
            assert!(!t.texts.contains_key("msg:s-0"));
            t.scroller.update(cx, |s, cx| s.scroll_to_item(0, cx));
        });
        cx.run_until_parked();
        transcript.read_with(&cx, |t, cx| {
            let text = t.texts["msg:s-0"].state.read(cx).rendered_text();
            assert!(text.as_str().contains("[image: Map]"));
        });

        let offset = gpui::ListOffset {
            item_ix: 50,
            offset_in_item: px(13.),
        };
        let a = transcript.update(&mut cx, |t, cx| {
            t.scroller
                .update(cx, |s, cx| s.scroll_to_offset(offset, cx));
            t.scroll_position(cx).unwrap()
        });
        let (other_t, other_s) = make(100..140);
        set_owned(&transcript, &other_t, &other_s, true, &mut cx);
        cx.run_until_parked();
        transcript.read_with(&cx, |t, cx| {
            assert!(
                t.rows.len() == 80
                    && t.scroller.read(cx).is_following_tail()
                    && t.scroll_position(cx).is_none()
                    && !t.texts.contains_key("msg:s-25")
            )
        });
        set_owned(&transcript, &more_t, &more_s, true, &mut cx);
        transcript.update(&mut cx, |t, cx| t.restore_scroll(a, cx));
        cx.run_until_parked();
        transcript.read_with(&cx, |t, cx| {
            assert!(!t.scroller.read(cx).is_following_tail());
            assert_eq!(t.scroller.read(cx).logical_scroll_top(), offset);
        });
        let (other_t, other_s) = make(100..141);
        set_owned(&transcript, &other_t, &other_s, true, &mut cx);
        cx.run_until_parked();
        transcript.read_with(&cx, |t, cx| {
            assert!(t.scroller.read(cx).is_following_tail());
            assert!(t.texts.contains_key("msg:s-140"));
        });
    }

    #[test]
    fn parses_file_only_duplicate_and_malformed_attachments_safely() {
        let turn = json!({
            "id": "u-files",
            "role": "user",
            "kind": "message",
            "content": "",
            "status": "complete",
            "attachments": [
                { "id": "att-1111aaaa", "filename": "photo.png", "media_type": "image/png", "size_bytes": 2048 },
                { "id": "att-2222bbbb", "filename": "photo.png", "media_type": "image/png", "size_bytes": 2048 },
                { "id": "att-3333cccc", "filename": "notes.txt", "media_type": "text/plain", "size_bytes": 512 },
                { "id": "", "filename": "broken.bin", "media_type": "application/octet-stream", "size_bytes": 10 }
            ]
        });
        let (rows, _) = build_all_rows(&[&turn], &[], &Workflows::default());
        assert_eq!(rows.len(), 1);
        assert!(rows[0].markdown_source().is_none());
        let RowKind::User { attachments, .. } = &rows[0].kind else {
            panic!("expected user row");
        };
        assert_eq!(attachments.len(), 4);
        assert!(
            matches!(&attachments[0], UserAttachment::Valid(a) if a.id == "att-1111aaaa" && a.previewable())
        );
        assert!(
            matches!(&attachments[1], UserAttachment::Valid(a) if a.id == "att-2222bbbb" && a.previewable())
        );
        assert!(
            matches!(&attachments[2], UserAttachment::Valid(a) if a.id == "att-3333cccc" && !a.previewable())
        );
        assert!(
            matches!(&attachments[3], UserAttachment::Invalid { name } if name == "broken.bin")
        );

        let labels: Vec<String> = attachments
            .iter()
            .enumerate()
            .map(|(ix, e)| attachment_label(e, ix, true))
            .collect();
        assert_eq!(
            labels,
            vec![
                "#1 photo.png",
                "#2 photo.png",
                "#3 notes.txt",
                "#4 broken.bin"
            ]
        );
        assert_eq!(attachment_label(&attachments[2], 0, false), "notes.txt");

        let UserAttachment::Valid(att) = &attachments[0] else {
            unreachable!();
        };
        assert_eq!(
            attachment_a11y_suffix("#1 photo.png", att, Some("Loading preview…")),
            "#1 photo.png (att-1111 · image/png · 2048 B) · Loading preview…"
        );
    }

    #[gpui::test]
    fn sent_attachment_state_tracks_epoch_remeasures_and_clears_on_reset(cx: &mut TestAppContext) {
        let (transcript, mut cx) = mount(cx);
        let turns = vec![json!({
            "id": "u1",
            "role": "user",
            "kind": "message",
            "content": "",
            "status": "complete",
            "attachments": [
                { "id": "att-1", "filename": "map.png", "media_type": "image/png", "size_bytes": 1024 }
            ]
        })];
        set_owned(&transcript, &turns, &[], true, &mut cx);
        cx.run_until_parked();

        let att = Attachment {
            id: "att-1".into(),
            filename: "map.png".into(),
            media_type: "image/png".into(),
            size_bytes: 1024,
        };
        transcript.update(&mut cx, |t, cx| {
            assert_eq!(t.epoch, 1);
            t.set_sent(
                Some(Sent {
                    turn: "u1".into(),
                    file: att.clone(),
                    notice: Some("Saving…"),
                    busy: true,
                }),
                cx,
            );
        });
        cx.run_until_parked();

        // Streaming / non-reset updates preserve epoch and active attachment state.
        set_owned(&transcript, &turns, &[], false, &mut cx);
        cx.run_until_parked();
        transcript.read_with(&cx, |t, _| {
            assert_eq!(t.epoch, 1);
            assert!(t.sent.as_ref().is_some_and(|s| s.turn == "u1" && s.busy));
        });

        // Conversation switch (reset = true) increments epoch and clears sent state.
        set_owned(&transcript, &[], &[], true, &mut cx);
        cx.run_until_parked();
        transcript.read_with(&cx, |t, _| {
            assert_eq!(t.epoch, 2);
            assert!(t.sent.is_none());
        });
    }

    #[gpui::test]
    fn collapsed_reasoning_waits_for_safe_markdown_on_expand(cx: &mut TestAppContext) {
        let (transcript, mut cx) = mount(cx);
        let turn = json!({"id":"a", "role":"assistant", "status":"complete"});
        // Long messages are parsed asynchronously. A later parse could mask a first-frame fetch.
        let body = format!(
            "**Route**\n![Map](https://example.invalid/map.png)\n\n<b>Trail</b>\n\n{}",
            "Path ".repeat(1000)
        );
        let segment = json!({"id":"r", "turn_id":"a", "kind":"reasoning", "status":"complete", "content":body});
        set_owned(&transcript, &[turn], &[segment], true, &mut cx);
        let toggle = |cx: &mut VisualTestContext| {
            transcript.update(cx, |t, cx| {
                Transcript::toggle_set(&mut t.collapsed_thinking, "r");
                t.remeasure_row(0, cx);
            });
            cx.run_until_parked();
        };
        let show = |enabled, cx: &mut VisualTestContext| {
            transcript.update(cx, |t, cx| t.set_show_thinking(enabled, false, cx));
            cx.run_until_parked();
        };
        show(true, &mut cx);
        toggle(&mut cx);
        show(false, &mut cx);
        show(true, &mut cx);
        let prepared_while_collapsed =
            transcript.read_with(&cx, |t, _| t.texts.contains_key("think:r"));
        toggle(&mut cx);
        assert!(!prepared_while_collapsed);
        transcript.read_with(&cx, |t, cx| {
            let text = t.texts["think:r"].state.read(cx).rendered_text();
            assert!(text.as_str().contains("[image: Map]"));
            assert!(text.as_str().contains("<b>Trail</b>"));
        });
    }

    #[gpui::test]
    fn thinking_visibility_is_separate_from_progress(cx: &mut TestAppContext) {
        assert_eq!(live_thinking_text(12, None), "Thinking · 12s");
        assert_eq!(
            live_thinking_text(65, Some(1200)),
            "Thinking · 1m 5s · ~1,200 tokens"
        );
        assert_eq!(
            summary_parts("**Checking routes**\nDetails"),
            ("Checking routes", "Details")
        );
        assert_eq!(summary_parts("**Map**"), ("Map", ""));
        assert_eq!(summary_parts("Map"), ("Thinking", "Map"));

        let (transcript, mut cx) = mount(cx);
        let turn = json!({"id":"a","role":"assistant","status":"streaming"});
        let mut seg =
            json!({"id":"r","turn_id":"a","kind":"reasoning","status":"streaming","content":""});
        transcript.update(&mut cx, |t, cx| {
            assert!(!t.show_thinking && t.thinking_busy);
            t.set(&[&turn], &[&seg], &Workflows::default(), true, cx);
            assert!(!t.has_thinking && matches!(t.rows[0].kind, RowKind::ThinkingIndicator));
            t.set_live_thinking(Some((3, None)), cx);
            assert!(t.rows.is_empty());
            seg["content"] = json!("Checking routes.");
            t.set(&[&turn], &[&seg], &Workflows::default(), false, cx);
            assert!(t.has_thinking && t.rows.is_empty());
            t.set_show_thinking(true, false, cx);
        });
        cx.run_until_parked();
        transcript.update(&mut cx, |t, cx| {
            let text = t.texts["think:r"].state.entity_id();
            t.set_live_thinking(Some((4, Some(500))), cx);
            assert_eq!(text, t.texts["think:r"].state.entity_id());
            t.set_live_thinking(None, cx);
            seg["content"] = json!(" ");
            seg["status"] = json!("complete");
            t.set(&[&turn], &[&seg], &Workflows::default(), false, cx);
            assert!(!t.has_thinking && t.rows.is_empty());
        });
    }

    #[gpui::test]
    fn streamed_math_waits_for_fences_and_preserves_source(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant","status":"streaming"})];
        let mut answer =
            json!({"id":"m","turn_id":"a","kind":"assistant_message","status":"streaming"});
        let literal = r"$5 and $10. `$$x$$` and $$\unknown{x}$$. $$\colorbox{yellow}{x+1}$$";
        let block = r"$$
\sum_{k=1}^{n} k = \frac{n(n+1)}{2}";
        answer["content"] = json!(format!("{literal}\n\n{block}"));
        set_owned(&t, &turns, std::slice::from_ref(&answer), true, &mut cx);
        cx.run_until_parked();
        let tree = |cx: &mut VisualTestContext| cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(!tree(&mut cx).contains("Formula "));
        t.read_with(&cx, |v, app| {
            let text = v.texts["msg:m"].state.read(app).rendered_text();
            assert!(
                text.as_str()
                    .contains(r"$5 and $10. $$x$$ and $$\unknown{x}$$. $$\colorbox{yellow}{x+1}$$")
            );
        });
        answer["content"] = json!(format!("{literal}\n\n{block}\n$$"));
        set_owned(&t, &turns, std::slice::from_ref(&answer), false, &mut cx);
        cx.run_until_parked();
        assert!(tree(&mut cx).contains(r"Formula \\sum"));
        cx.update(|_, app| gpui_component::Theme::global_mut(app).font_size = px(14.));
        cx.simulate_scale_factor_change(1.25);
        answer["content"] = json!("For $$1$$ dot.");
        set_owned(&t, &turns, &[answer], false, &mut cx);
        cx.run_until_parked();
        assert!(tree(&mut cx).contains("Formula 1"));
        // A baseline outside the measured box substitutes plain text with the same label.
        #[cfg(debug_assertions)]
        assert!(cx.debug_bounds("math").is_some());
        t.read_with(&cx, |v, app| {
            let state = v.texts["msg:m"].state.read(app);
            assert_eq!(state.rendered_text().as_str().trim(), "For $$1$$ dot.");
        });
    }

    #[gpui::test]
    fn markdown_actions_are_explicit_and_snapshot_images_stay_offline(cx: &mut TestAppContext) {
        let (view, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let answer = json!({"id":"s","turn_id":"a","kind":"assistant_message","status":"complete",
            "content":"[Plan](<docs/Gallery plan.md>) ![Print](art.png)\n\n[**See** ![Sunset](cover.png)](plan.md)\n\n![Landscape](https://example.test/map.png)\n\n![Bad](file:///a) [No](javascript:bad) `[Code](demo)`"});
        for offline in [true, false] {
            view.update(&mut cx, |v, _| v.read_only = offline);
            set_owned(
                &view,
                &[json!({"id":"a","role":"assistant","status":"complete"})],
                std::slice::from_ref(&answer),
                true,
                &mut cx,
            );
            cx.run_until_parked();
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            assert!(
                tree.contains("Copy path docs/Gallery plan.md")
                    && tree.contains("Copy path art.png")
            );
            view.read_with(&cx, |v, app| {
                let label = v.texts["msg:s"].state.read(app).rendered_text();
                assert!(label.as_str().contains("Sunset"), "{}", label.as_str());
            });
            assert_eq!(tree.contains("Load image · https://example.test"), !offline);
            assert!(
                !tree.contains("Copy path file")
                    && !tree.contains("Copy path javascript")
                    && !tree.contains("Copy path demo")
            );
            assert!(view.read_with(&cx, |v, _| v.web_image.is_none()));
        }
    }

    #[gpui::test]
    fn completed_mermaid_is_inline_and_expands_until_escape(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [json!({"id":"a","role":"assistant","status":"complete"})];
        let mut answer = json!({"id":"m","turn_id":"a","kind":"assistant_message","status":"streaming",
            "content":"```mermaid\ngraph TD; A-->B\n```\n\n```rust\nfn main() {}\n```"});
        let tree = |cx: &mut VisualTestContext| cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        set_owned(&t, &turns, std::slice::from_ref(&answer), true, &mut cx);
        cx.run_until_parked();
        assert!(!tree(&mut cx).contains("Expand"));
        answer["status"] = json!("complete");
        set_owned(&t, &turns, &[answer], false, &mut cx);
        cx.run_until_parked();
        let initial = tree(&mut cx);
        assert_eq!(initial.matches("Expand").count(), 1);
        assert!(!initial.contains("Mermaid diagram"));
        let enter = |cx: &mut VisualTestContext| {
            cx.simulate_keystrokes("enter");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
            cx.run_until_parked();
        };
        cx.update(|w, cx| {
            w.focus_next(cx); // Message
            w.focus_next(cx); // Expand
            w.focus_next(cx); // Code
        });
        enter(&mut cx);
        assert!(tree(&mut cx).contains("Diagram"));
        enter(&mut cx);
        assert!(tree(&mut cx).contains("Image"));
        cx.update(|w, cx| w.focus_next(cx));
        enter(&mut cx);
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().unwrap().text())
                .as_deref(),
            Some("graph TD; A-->B")
        );
        cx.update(|w, cx| {
            w.focus_prev(cx);
            w.focus_prev(cx);
        });
        enter(&mut cx);
        let modal = tree(&mut cx);
        assert!(modal.contains("Mermaid diagram") && modal.contains("Image"));
        assert!(modal.contains("graph TD; A-->B"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!tree(&mut cx).contains("Mermaid diagram"));
        let peer = json!({"id":"p","turn_id":"a","kind":"peer_message",
            "content":"```mermaid\ngraph TD; A-->\n```"});
        set_owned(&t, &turns, &[peer], true, &mut cx);
        cx.run_until_parked();
        assert!(!tree(&mut cx).contains("Expand"));
        assert!(tree(&mut cx).contains("Copy"));
    }

    #[gpui::test]
    fn find_searches_inline_mermaid_source(cx: &mut TestAppContext) {
        let (app, mut cx) = crate::nav_tests::composer_window(cx);
        let t = app.read_with(&cx, |app, _| app.transcript.clone());
        set_owned(
            &t,
            &[json!({"id":"a","role":"assistant","status":"complete"})],
            &[
                json!({"id":"m","turn_id":"a","kind":"assistant_message","status":"complete",
            "content":"```mermaid\ngraph TD; Sketch-->Proof\n```"}),
            ],
            true,
            &mut cx,
        );
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("Sketch-->Proof");
        cx.run_until_parked();
        t.read_with(&cx, |t, _| assert_eq!(t.active_match(), Some("msg:m")));
    }

    #[test]
    fn typed_urls_only_link_web_addresses_outside_code() {
        let source = "https://example.test/a_b?x=1&y=2. HTTP://example.test/ok\n\n`https://example.test/code` javascript:alert(1) file:///tmp/a [a](local) ![b](img) www.example.test";
        let markdown = typed_markdown(source);
        let root = markdown::to_mdast(&markdown, &markdown::ParseOptions::gfm()).unwrap();
        let links: Vec<_> = root
            .children()
            .unwrap()
            .iter()
            .flat_map(|p| p.children().unwrap())
            .filter_map(|node| match node {
                markdown_ast::Node::Link(link) => Some(link.url.as_str()),
                markdown_ast::Node::Image(_) => panic!("Unexpected image"),
                _ => None,
            })
            .collect();
        assert_eq!(
            links,
            ["https://example.test/a_b?x=1&y=2", "HTTP://example.test/ok"]
        );
    }

    #[test]
    fn typed_markdown_preserves_text_and_boundaries_in_text_view() {
        use markdown::mdast::Node;

        fn check<'a>(node: &'a Node, links: &mut Vec<&'a str>) {
            match node {
                Node::Root(_)
                | Node::Paragraph(_)
                | Node::Text(_)
                | Node::Break(_)
                | Node::InlineCode(_)
                | Node::InlineMath(_)
                | Node::Code(_)
                | Node::Math(_)
                | Node::Table(_)
                | Node::TableRow(_)
                | Node::TableCell(_) => {}
                Node::Link(link) => {
                    assert_eq!(node.to_string(), link.url);
                    links.push(&link.url);
                }
                _ => panic!("unexpected formatting: {node:?}"),
            }
            if let Some(children) = node.children() {
                for child in children {
                    check(child, links);
                }
            }
        }

        let mut options = markdown::ParseOptions::gfm();
        options.constructs.math_flow = true;
        options.constructs.math_text = true;
        let web: &[&str] = &["https://a.test/x"];
        for (input, expected, urls) in [
            (r#"<a href="https://a.test/x">click</a>"#, None, web),
            (r#"<a href="https://a.test/x">**now**</a>"#, None, web),
            ("curl https://a.test/x>out.txt", None, web),
            ("'https://a.test/x'<br>", None, web),
            (
                "https://example.test/a>[spoof](https://evil.test)",
                None,
                &["https://example.test/a", "https://evil.test"],
            ),
            (
                "https://example.test/a>![img](https://evil.test/x.png)",
                None,
                &["https://example.test/a", "https://evil.test/x.png"],
            ),
            (
                "a `x\r\n# h\r- l\n> q\n<div>` b",
                Some("a x # h - l > q <div> b"),
                &[],
            ),
            (
                "a $$x\n# h\n- l\n> q\n<div>$$ b",
                Some("a x # h - l > q <div> b"),
                &[],
            ),
            ("    # *literal*", None, &[]),
            ("    `hi` *x*", None, &[]),
            ("    ```rust\n    # hi\n    ```", None, &[]),
            ("    $$\n    *x*\n    $$", None, &[]),
            ("    |a|b|\n    |-|-|\n    |# hi|x|", None, &[]),
            (
                "```\nfoo\n    ```\n# **hi**\n```",
                Some("foo\n    ```\n# **hi**"),
                &[],
            ),
            ("a\n- |", None, &[]),
        ] {
            let root = markdown::to_mdast(&typed_markdown(input), &options).unwrap();
            let mut links = Vec::new();
            check(&root, &mut links);
            assert_eq!(links, urls, "{input:?}");
            // mdast concatenates text across breaks and table cells.
            assert_eq!(
                root.to_string().replace('\u{a0}', " "),
                expected
                    .map(str::to_owned)
                    .unwrap_or_else(|| input.replace('\n', "")),
                "{input:?}"
            );
        }

        let table = typed_markdown("|a|b|\n|-|-|\n    *x*");
        let root = markdown::to_mdast(&table, &options).unwrap();
        let [Node::Table(_), Node::Paragraph(line)] = root.children().unwrap().as_slice() else {
            panic!("expected a table followed by a separate line: {root:?}");
        };
        assert_eq!(
            line.children[0].to_string().replace('\u{a0}', " "),
            "    *x*"
        );
    }

    #[gpui::test]
    fn typed_messages_format_code_tables_and_math_but_copy_verbatim(cx: &mut TestAppContext) {
        let (view, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let source = "  # *glob* __id__ \\ &amp; <b>\r\n    - item\n> quote `a*b` $$x^2$$\n<a href=\"https://a.test/x\">**now**</a>\na `x\n# h\n- l` b\n\n~~~rust\nlet a = *p;\n~~~\n\n| A | B |\n|---|---|\n| *raw* | `ok` |\n\n$$\nx^3\n$$";
        let turn =
            json!({"id":"u","role":"user","kind":"message","content":source,"status":"complete"});
        set_owned(&view, &[turn], &[], true, &mut cx);
        cx.run_until_parked();
        view.read_with(&cx, |v, cx| {
            let text = v.texts["user:u"].state.read(cx).rendered_text();
            let text = text.as_str().replace('\u{a0}', " ");
            assert!(
                text.contains("  # *glob* __id__ \\ &amp; <b>\n    - item\n> quote a*b"),
                "{text:?}"
            );
            assert!(
                text.contains(r#"<a href="https://a.test/x">**now**</a>"#)
                    && text.contains("a x # h - l b")
                    && text.contains("let a = *p;")
                    && text.contains("*raw*")
                    && !text.contains("~~~")
                    && !text.contains("---"),
                "{text:?}"
            );
        });
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("Formula x^2") && tree.contains("Formula x^3"));
        cx.update(|w, cx| w.focus_prev(cx));
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|s| s.text()))
                .as_deref(),
            Some(source)
        );
    }

    #[gpui::test]
    fn math_respects_message_kind_and_visibility(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let turns = [
            json!({"id":"u","role":"user","content":"$$x^2$$"}),
            json!({"id":"a","role":"assistant","status":"complete"}),
        ];
        let segments = [
            json!({"id":"r","turn_id":"a","kind":"reasoning","content":"**Area**\n$$y^2$$"}),
            json!({"id":"p","turn_id":"a","kind":"peer_message","content":"$$z^2$$\n\n> $$\n> z^3\n> $$"}),
        ];
        set_owned(&t, &turns, &segments, true, &mut cx);
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("$$x^2$$") && tree.contains("Formula x^2"));
        assert!(tree.contains("Formula z^2") && tree.contains("Formula z^3"));
        assert!(!tree.contains("Formula y^2"));
        t.update(&mut cx, |t, cx| t.set_show_thinking(true, false, cx));
        cx.run_until_parked();
        assert!(
            cx.update(|w, _| w.debug_a11y_tree_json().unwrap())
                .contains("Formula y^2")
        );
    }

    #[gpui::test]
    fn peer_actions_require_matching_identities_in_both_directions(cx: &mut TestAppContext) {
        let (t, mut cx) = mount(cx);
        cx.simulate_accessibility_activation();
        let peer = json!({"conversation_id":"b", "project_path":"/east", "conversation_kind":"chat",
            "conversation_handle":"blue-sky", "title":"Guide"});
        for (key, value) in [
            ("conversation_handle", "blue-sky@west"),
            ("conversation_handle", " "),
            ("conversation_kind", "role"),
        ] {
            let mut incomplete = peer.clone();
            incomplete[key] = json!(value);
            assert!(matches!(
                peer_message(&incomplete, None, String::new()),
                RowKind::Peer { target: None, .. }
            ));
        }
        let mut remote = peer.clone();
        remote["environment_id"] = json!("west");
        remote["environment_label"] = json!("West ridge");
        assert!(matches!(
            peer_message(&remote, None, String::new()),
            RowKind::Peer { target: None, .. }
        ));
        remote["conversation_handle"] = json!("blue-sky@west");
        for source in ["b", "blue-sky@east"] {
            assert!(matches!(
                peer_message(&remote, Some(source), String::new()),
                RowKind::Peer { target: None, .. }
            ));
        }
        let RowKind::Peer {
            target: Some(address),
            ..
        } = peer_message(&remote, None, String::new())
        else {
            panic!()
        };
        assert_eq!(address.machine.as_deref(), Some("west"));
        assert_eq!(address.handle.as_deref(), Some("blue-sky"));
        let turn = json!({"id":"t", "role":"user","inbox_events":[
            {"id":"one","kind":"thread.message","source":"b",
             "payload":{"sender":peer, "message":"![Map](https://example.invalid/map.png)"}},
            {"id":"two","kind":"thread.message","source":"blue-sky@west",
             "payload":{"sender":remote, "message":"Remote"}},
            {"id":"three","kind":"thread.message","source":"other",
             "payload":{"sender":peer, "message":"Mismatched sender"}}
        ]});
        let sent = |id: &str, recipient: &Value| {
            json!({"id":id, "turn_id":"a",
            "kind":"peer_message", "recipient":recipient, "content":"Which path?"})
        };
        set_owned(
            &t,
            &[turn, json!({"id":"a","role":"assistant"})],
            &[sent("local", &peer), sent("remote", &remote)],
            true,
            &mut cx,
        );
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert_eq!(tree.matches("Open Guide @blue-sky").count(), 2);
        assert!(tree.contains("Message from Remote · West ridge"));
        assert!(tree.contains("Message sent to Remote · West ridge"));
        assert_eq!(tree.matches("Open Remote · West ridge").count(), 2);

        t.update(&mut cx, |t, cx| {
            t.read_only = true;
            cx.notify();
        });
        cx.run_until_parked();
        let snapshot = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(!snapshot.contains("Open Guide @blue-sky"));
        assert!(!snapshot.contains("Open Remote"));
    }

    #[test]
    fn historical_remote_launch_opens_only_a_chat_with_an_exact_destination() {
        for (kind, path, link) in [
            ("chat", "/East", true),
            ("mission", "/East", true),
            ("run", "/East", false),
            ("chat", "", false),
        ] {
            let turn = json!({"id":"t","kind":"remote_launch","remote_work":{
                "kind":kind,"project_path":path,"environment_id":"west","target_id":"work","summary":"Prints"
            }});
            let (rows, _) = build_all_rows(&[&turn], &[], &Workflows::default());
            let RowKind::Peer { sender, target, .. } = &rows[0].kind else {
                panic!()
            };
            assert_eq!(sender, "Prints · west");
            assert_eq!(target.is_some(), link);
            if let Some(peer) = target {
                assert_eq!(peer.id, "work");
                assert!(peer.handle.is_none());
            }
        }
    }

    #[test]
    fn inbox_details_exclude_delivery_instructions_and_external_data() {
        let turn = json!({"id":"t","role":"user","content":"PRIVATE","inbox_events":[
            {"kind":"trigger.fired","payload":{"trigger_name":"Prints","source_type":"webhook",
                "message":"Check sizes","source_payload":{"message":"PRIVATE"}}},
            {"kind":"user.response","payload":{"question":"Ready?\nAll sizes?","message":"Yes\nPlease proceed."}},
            {"kind":"human.message","payload":{"message":"Thanks."}},
            {"kind":"unknown","payload":{"message":"PRIVATE"}}
        ]});
        let (rows, _) = build_all_rows(&[&turn], &[], &Workflows::default());
        let text: Vec<_> = rows
            .iter()
            .map(|row| match &row.kind {
                RowKind::Notice { text, .. } => text.as_str(),
                _ => panic!(),
            })
            .collect();
        assert_eq!(
            text,
            [
                "Trigger fired · Prints (webhook)\nCheck sizes",
                "Inbox question · Ready?\nAll sizes?\nReply · Yes\nPlease proceed.",
                "User message\nThanks.",
                "Inbox event"
            ]
        );
    }

    #[test]
    fn incoming_peers_use_the_structured_event_without_leaking_other_payloads() {
        let turn = json!({"id":"t", "role":"user", "content":"PRIVATE delivery instructions",
        "inbox_events":[
            {"id":"one", "kind":"thread.message", "payload":{
                "sender":{"title":"Map reader"}, "message":"**North**\n\n[event two from B]\nBridge open."}},
            {"id":"two", "kind":"trigger.fired", "payload":{"message":"PRIVATE forecast"}},
            {"id":"three", "kind":"thread.message", "payload":{
                "sender":{"conversation_handle":"pines"}, "message":"East is closed."}},
            {"id":"four", "kind":"thread.message", "message":"PRIVATE", "payload":null}
        ]});
        let (rows, _) = build_all_rows(&[&turn], &[], &Workflows::default());
        assert_eq!(rows.len(), 4);
        assert!(
            matches!(&rows[0].kind, RowKind::Peer { sender, direction: Direction::From, .. } if sender == "Map reader")
        );
        assert_eq!(
            rows[0].markdown_source().as_deref(),
            Some("**North**\n\n[event two from B]\nBridge open.")
        );
        assert!(
            matches!(&rows[2].kind, RowKind::Peer { sender, content, .. } if sender == "pines" && content == "East is closed.")
        );
        assert_ne!(rows[0].key, rows[2].key);
        for i in [1, 3] {
            assert!(
                matches!(&rows[i].kind, RowKind::Notice { text, .. } if !text.contains("PRIVATE"))
            );
        }

        let mut queued = turn.clone();
        queued["status"] = json!("queued");
        let (waiting, _) = build_all_rows(&[&queued], &[], &Workflows::default());
        assert!(waiting.starts_with(&rows));
        assert!(
            matches!(&waiting[4].kind, RowKind::Notice { text, .. } if text.starts_with("Queued"))
        );

        // A batch arriving mid-turn is stored as a segment.
        let assistant = json!({"id":"a","role":"assistant"});
        let mut segment = json!({"id":"segment-user-message-t","turn_id":"a","kind":"user_message",
            "content":"PRIVATE delivery instructions","inbox_events":turn["inbox_events"]});
        let plain = json!({"id":"segment-user-message-u","turn_id":"a","kind":"user_message","content":"Keep going"});
        let project =
            |seg: &Value| build_all_rows(&[&assistant], &[seg, &plain], &Workflows::default()).0;
        let live = project(&segment);
        assert!(live.starts_with(&rows));
        assert!(
            matches!(&live[4].kind, RowKind::Notice { text, .. } if text == "Sent into the running turn")
        );
        assert!(matches!(&live[5].kind, RowKind::User { content, .. } if content == "Keep going"));
        segment["status"] = json!("delivery_pending");
        assert!(
            matches!(&project(&segment)[4].kind, RowKind::Notice { text, .. } if text.starts_with("Sending"))
        );
        segment["status"] = json!("failed");
        segment["error"] = json!("PRIVATE payload");
        let failed = project(&segment);
        assert!(
            matches!(&failed[4].kind, RowKind::Notice { text, warning: true }
                if text.starts_with("Delivery unconfirmed") && !text.contains("PRIVATE"))
        );
    }

    #[test]
    fn workflow_notices_use_only_matching_history_and_respect_tombstones() {
        let batch = |rows| serde_json::from_value(json!({"generation":"g", "rows":rows})).unwrap();
        let artifact = |collection: &str, data: Value| {
            let mut payload = json!({"id":"same", "conversation_id":"c", "source_turn_id":"a",
                "flow_name":"map.dot", "launch_context":{"key":"PRIVATE"}});
            payload
                .as_object_mut()
                .unwrap()
                .extend(data.as_object().unwrap().clone());
            json!({"kind":"artifact", "collection":collection, "id":"same", "turn_id":"a",
                "conversation_id":"c", "revision":"4", "deleted":false, "payload":payload})
        };
        let mut history = crate::history::History::default();
        let request = artifact(
            "flow_run_requests",
            json!({"status":"pending","summary":"**Review**"}),
        );
        let launch = artifact(
            "flow_launches",
            json!({"status":"launched","summary":"Build","run_id":"forest"}),
        );
        let recovery = artifact(
            "run_recoveries",
            json!({"operation":"continue","source_run_id":"forest",
            "start_node":"verify","status":"started","result_run_id":"ridge"}),
        );
        history.merge("c", batch(json!([
            {"kind":"conversation","id":"c","conversation_id":"c","deleted":false,"revision":"4","payload":{}},
            request, launch, recovery, artifact("event_log",json!({"summary":"PRIVATE"}))
        ])), true).unwrap();
        assert_eq!(history.row_count(), 3);

        let turn = json!({"id":"a","role":"assistant","status":"complete"});
        let segment = |kind: &str| json!({"id":kind,"turn_id":"a","kind":kind,"artifact_id":"same","content":"PRIVATE"});
        let request_seg = segment("flow_run_request");
        let launch_seg = segment("flow_launch");
        let recovery_seg = segment("run_recovery");
        let notices = |h: &crate::history::History| {
            let (rows, _) = build_all_rows(
                &[&turn],
                &[&request_seg, &launch_seg, &recovery_seg],
                &h.workflows,
            );
            rows.into_iter()
                .map(|r| {
                    assert!(r.markdown_source().is_none());
                    let RowKind::Notice { text, .. } = r.kind else {
                        panic!("expected a notice")
                    };
                    text
                })
                .collect::<Vec<_>>()
        };
        let first = notices(&history);
        assert_eq!(
            first,
            [
                "Workflow request · **Review** (pending)\nmap.dot",
                "Workflow launch · Build (launched)\nmap.dot · forest",
                "Run recovery · Continue forest from verify (started)\nmap.dot · ridge"
            ]
        );

        let mut changed = request.clone();
        changed["revision"] = json!("5");
        changed["payload"]["source_turn_id"] = json!("different");
        let mut deleted = launch.clone();
        deleted["revision"] = json!("5");
        deleted["deleted"] = json!(true);
        deleted["payload"] = Value::Null;
        history
            .merge("c", batch(json!([changed, deleted])), false)
            .unwrap();
        history
            .merge("c", batch(json!([request, launch])), true)
            .unwrap();
        let later = notices(&history);
        assert_eq!(
            later[..2],
            ["Historical workflow request", "Historical workflow launch"]
        );
        assert_eq!(later[2], first[2]);
    }

    #[test]
    fn question_history_renders_structured_answers_and_withholds_secrets_and_raw_content() {
        let (text, warning) = question_history_notice(&json!({
            "content": "SENTINEL-RAW SENTINEL-SECRET",
            "request_user_input": {
                "status": "answered",
                "questions": [
                    { "id": "env", "question": "Env?", "is_secret": false },
                    { "id": "tok", "question": "Token?", "is_secret": true }
                ],
                "answers": { "env": "staging", "tok": "SENTINEL-SECRET", "rogue": "SENTINEL-EXTRA" }
            }
        }));
        assert!(
            !warning
                && text.contains("Env? · staging")
                && text.contains("Token? · Answer submitted")
        );
        for s in ["SENTINEL-RAW", "SENTINEL-SECRET", "SENTINEL-EXTRA"] {
            assert!(!text.contains(s), "leaked {s}");
        }

        // Missing/null/ambiguous secret flags, duplicate IDs, unidentified secrets, pending/unknown/corrupt all withhold.
        for seg in [
            json!({ "content": "SENTINEL-RAW", "request_user_input": { "status": "answered", "questions": [{ "id": "q1", "question": "K?" }], "answers": { "q1": "SENTINEL-AMB" } } }),
            json!({ "content": "SENTINEL-RAW", "request_user_input": { "status": "answered", "questions": [{ "id": "q1", "question": "K?", "is_secret": null }], "answers": { "q1": "SENTINEL-AMB" } } }),
            json!({ "content": "SENTINEL-RAW", "request_user_input": { "status": "answered", "questions": [{ "id": "q1", "question": "K?", "isSecret": true }], "answers": { "q1": "SENTINEL-AMB" } } }),
            json!({ "content": "SENTINEL-RAW", "request_user_input": { "status": "answered", "questions": [{ "id": "q1", "question": "K?", "is_secret": "false" }], "answers": { "q1": "SENTINEL-AMB" } } }),
            json!({ "content": "SENTINEL-RAW", "request_user_input": { "status": "answered", "questions": [{ "id": "q1", "question": "P?", "is_secret": false }, { "id": "q1", "question": "S?", "is_secret": true }], "answers": { "q1": "SENTINEL-AMB" } } }),
            json!({ "content": "SENTINEL-RAW", "request_user_input": { "status": "answered", "questions": [{ "id": "q1", "question": "P?", "is_secret": false }, { "question": "No ID", "is_secret": true }], "answers": { "q1": "SENTINEL-AMB" } } }),
            json!({ "content": "SENTINEL-RAW", "request_user_input": { "status": "pending", "questions": [{ "id": "q1", "question": "P?" }], "answers": { "q1": "SENTINEL-AMB" } } }),
            json!({ "content": "SENTINEL-RAW", "request_user_input": { "status": "mystery" } }),
            json!({ "content": "SENTINEL-RAW", "request_user_input": "corrupt" }),
        ] {
            let (out, _) = question_history_notice(&seg);
            assert!(
                !out.contains("SENTINEL-RAW") && !out.contains("SENTINEL-AMB"),
                "{out}"
            );
        }

        // Expired keeps non-secret retained data, withholds secrets, marks unanswered and warning=true.
        let (exp, warn) = question_history_notice(&json!({
            "content": "SENTINEL-RAW",
            "request_user_input": {
                "status": "expired",
                "questions": [
                    { "id": "env", "question": "Env?", "is_secret": false },
                    { "id": "tok", "question": "Token?", "is_secret": true },
                    { "id": "note", "question": "Note?", "is_secret": false }
                ],
                "answers": { "env": "sandbox", "tok": "SENTINEL-EXP" }
            }
        }));
        assert!(warn && exp.contains("Expired request") && exp.contains("Env? · sandbox"));
        assert!(
            exp.contains("Token? · Answer submitted")
                && exp.contains("Note? · No answer submitted")
        );
        assert!(!exp.contains("SENTINEL-EXP") && !exp.contains("SENTINEL-RAW"));
    }

    #[test]
    fn question_history_renders_acp_forms_and_guards_invalid_or_mixed_secrets() {
        let schema = json!({
            "type": "object",
            "properties": {
                "q10": { "type": "boolean", "title": "Confirm" },
            "q2_other":{"type":"string","title":"Other"},
                "q1": { "type": "string", "title": "Region", "oneOf": [{ "const": "us_east", "title": "US East", "description": "Primary" }] },
                "q2": { "type": "array", "title": "Checks", "items": { "type": "string", "anyOf": [{ "const": "lint", "title": "Lint" }, { "const": "smoke", "title": "Smoke" }] } }
            },
            "required": ["q1"]
        });
        let (text, warn) = question_history_notice(&json!({
            "content": "SENTINEL-RAW",
            "request_user_input": {
                "status": "answered",
                "form": { "request_id": "req-42", "harness_label": "Antigravity", "message": "Deploy", "schema": schema },
                "reply": { "action": "accept", "content": { "q10": true, "q2_other":"Walk", "q2": ["lint", "smoke"], "q1": "us_east" } }
            }
        }));
        assert!(!warn && !text.contains("SENTINEL-RAW"));
        assert_eq!(
            text,
            "Answered request\nDeploy · Asked by Antigravity · Submitted · Request ID: req-42\nRegion: US East\nChecks: Lint, Smoke\nChecks (Other): Walk\nConfirm: Yes"
        );

        for (status, reply, expect, expect_warn) in [
            (
                "answered",
                Some(json!({ "action": "decline" })),
                "Declined",
                false,
            ),
            (
                "answered",
                Some(json!({ "action": "cancel" })),
                "Cancelled",
                false,
            ),
            (
                "answered",
                Some(json!({ "action": "accept", "content": {} })),
                "No values given.",
                false,
            ),
            ("expired", None, "No answer submitted", true),
        ] {
            let mut rui = json!({ "status": status, "form": { "harness_label": "Agy", "message": "Go?", "schema": { "type": "object", "properties": {} } } });
            if let Some(reply) = reply {
                rui["reply"] = reply;
            }
            let (out, w) = question_history_notice(
                &json!({ "content": "SENTINEL-RAW", "request_user_input": rui }),
            );
            assert_eq!(w, expect_warn);
            assert!(
                out.contains(expect) && !out.contains("SENTINEL-RAW"),
                "{out}"
            );
        }

        // Invalid reply or mixed form + secret legacy field withholds content.
        for rui in [
            json!({ "status": "answered", "form": { "harness_label": "Agy", "message": "Bad", "schema": { "type": "object", "properties": { "a": { "type": "string" } } } }, "reply": { "action": "accept", "content": { "rogue": "SENTINEL-BAD" } } }),
            json!({ "status": "answered", "questions": [{ "id": "k", "question": "K?", "is_secret": true }], "answers": { "k": "SENTINEL-SEC" }, "form": { "harness_label": "Agy", "message": "Mix", "schema": { "type": "object", "properties": { "a": { "type": "string" } } } }, "reply": { "action": "accept", "content": { "a": "SENTINEL-FORM" } } }),
        ] {
            let (out, _) = question_history_notice(
                &json!({ "content": "SENTINEL-RAW", "request_user_input": rui }),
            );
            for s in [
                "SENTINEL-BAD",
                "SENTINEL-SEC",
                "SENTINEL-FORM",
                "SENTINEL-RAW",
            ] {
                assert!(!out.contains(s), "leaked {s} in {out}");
            }
        }
    }

    #[gpui::test]
    fn question_history_updates_in_live_transcript_without_markdown_or_leaks(
        cx: &mut TestAppContext,
    ) {
        let (transcript, mut cx) = mount(cx);
        let turn = json!({ "id": "t1", "role": "assistant", "status": "streaming" });
        let mut seg = json!({
            "id": "qseg", "turn_id": "t1", "kind": "request_user_input", "content": "SENTINEL-RAW",
            "request_user_input": { "status": "pending", "questions": [{ "id": "env", "question": "Env?" }] }
        });
        set_owned(
            &transcript,
            std::slice::from_ref(&turn),
            std::slice::from_ref(&seg),
            true,
            &mut cx,
        );
        cx.run_until_parked();
        transcript.read_with(&cx, |t, _| {
            assert!(t.texts.is_empty());
            assert!(matches!(&t.rows[0].kind, RowKind::Notice { text, warning: false } if text == "Waiting for input…"));
        });
        seg["request_user_input"] = json!({
            "status": "answered",
            "questions": [{ "id": "env", "question": "Env?", "is_secret": false }, { "id": "k", "question": "K?", "is_secret": true }],
            "answers": { "env": "prod", "k": "SENTINEL-SEC" }
        });
        seg["kind"] = json!("assistant_message"); // Contradictory tag must not offer Copy.
        set_owned(&transcript, &[turn], &[seg], false, &mut cx);
        cx.run_until_parked();
        transcript.read_with(&cx, |t, _| {
            assert!(t.texts.is_empty());
            assert!(
                matches!(&t.rows[0].kind, RowKind::Notice { text, warning: false }
                if text.contains("Env? · prod") && text.contains("K? · Answer submitted")
                && !text.contains("SENTINEL-SEC") && !text.contains("SENTINEL-RAW"))
            );
        });
    }
}
