//! Stable, project- and agent-grouped sidebar for Spark GPUI (native + WASM).
//!
//! Reference: `specs/spark-workspace.md` (Chat sidebar).

use std::collections::{HashMap, HashSet};

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, Theme,
    button::ButtonVariants as _,
    h_flex,
    input::{InputEvent, InputState},
    scroll::ScrollableElement as _,
    v_flex,
};

use crate::actions::Target;
use crate::read_state::Status;

use super::{Button, Chat, Input, Overlay, Panel, Project, Spark, ui};

const RAIL_WIDTH: gpui::Pixels = px(72.);

struct Resize(u64);

fn clamp_width(width: gpui::Pixels, viewport: gpui::Pixels) -> gpui::Pixels {
    width
        .clamp(px(240.), (viewport - px(380.)).clamp(px(240.), px(480.)))
        .round()
}

const RECENT_ROOTS: usize = 5;
const RECENT_AGENTS: usize = 4;
const MORE_CHATS: usize = 20;
const FIRST_PAGE: usize = RECENT_ROOTS + MORE_CHATS;

struct SidebarColors {
    bg: Hsla,
    border: Hsla,
    active: Hsla,
    muted: Hsla,
    accent: Hsla,
    warning: Hsla,
    fg: Hsla,
}

fn sidebar_colors(theme: &Theme) -> SidebarColors {
    if theme.is_dark() {
        // Keep Spark's existing dark sidebar alongside the dark workspace.
        SidebarColors {
            bg: rgb(0x16171c).into(),
            border: rgb(0x33353d).into(),
            active: rgb(0x2a3244).into(),
            muted: rgb(0xa0a4b2).into(),
            accent: rgb(0xa6c4ff).into(),
            warning: rgb(0xf5b96b).into(),
            fg: rgb(0xeaeaf0).into(),
        }
    } else {
        // The default muted and warning colors lack contrast on selected rows.
        SidebarColors {
            bg: theme.sidebar,
            border: theme.sidebar_border,
            active: gpui_component::blue_100(),
            muted: gpui_component::neutral_600(),
            accent: gpui_component::blue_800(),
            warning: gpui_component::amber_800(),
            fg: theme.sidebar_foreground,
        }
    }
}

struct ProjectMore {
    limit: usize,
    search: Option<(Entity<InputState>, Subscription)>,
}

struct ProjectDrag {
    epoch: u64,
    index: usize,
    favorite: bool,
}

struct DragLabel {
    label: String,
    _escape: Subscription,
}

impl gpui::Render for DragLabel {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = sidebar_colors(cx.theme());
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(colors.active)
            .border_1()
            .border_color(colors.accent)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.fg)
            .child(self.label.clone())
    }
}

fn reorder_key_delta(e: &KeyDownEvent) -> Option<isize> {
    let mods = e.keystroke.modifiers;
    if e.is_held || !mods.alt || mods.control || mods.platform || mods.shift {
        return None;
    }
    match e.keystroke.key.as_str() {
        "up" => Some(-1),
        "down" => Some(1),
        _ => None,
    }
}

/// Local UI state owned by `Spark::sidebar` (no persistence or backend mutations).
#[derive(Default)]
pub(super) struct SidebarState {
    pub(super) open: bool,
    pub(super) home: Option<gpui::WeakEntity<Spark>>,
    pub(super) collapsed: bool,
    dragging: Option<gpui::Pixels>,
    expanded: HashMap<String, bool>,
    scroll: gpui::ScrollHandle,
    last_active: Option<String>,
    more: HashMap<String, ProjectMore>,
    /// Present when a root's agents are expanded; remembers the older idle agent
    /// IDs folded behind "N earlier agent(s)" so live updates never shift rows.
    expanded_agents: HashMap<String, HashSet<String>>,
}

impl SidebarState {
    fn width(&self, viewport: gpui::Pixels, ratio: Option<f64>) -> gpui::Pixels {
        if self.collapsed {
            return px(0.);
        }
        let width = self
            .dragging
            .unwrap_or_else(|| ratio.map_or(px(264.), |r| viewport * r as f32));
        clamp_width(width, viewport)
    }

    pub(super) fn reveal(&mut self, path: &str) {
        self.expanded.insert(path.to_owned(), true);
        self.more.remove(path);
    }

    fn sync_active_project(&mut self, active: Option<&str>, chats: &HashMap<String, Chat>) {
        if self.last_active.as_deref() == active {
            return;
        }
        match active {
            None => self.last_active = None,
            Some(id) => {
                if let Some(chat) = chats.get(id) {
                    self.last_active = Some(id.to_string());
                    self.expanded.insert(chat.project_path.clone(), true);
                }
            }
        }
    }

    fn is_expanded(&self, project: &Project, active_project: Option<&str>) -> bool {
        self.expanded
            .get(&project.project_path)
            .copied()
            .unwrap_or(project.is_default || active_project == Some(project.project_path.as_str()))
    }

    fn toggle_project(&mut self, path: &str, currently_expanded: bool) {
        if currently_expanded {
            self.more.remove(path);
        }
        self.expanded.insert(path.to_string(), !currently_expanded);
    }

    fn toggle_agents(&mut self, root_id: &str, agents: &[ChatRef<'_>], active: Option<&str>) {
        if self.expanded_agents.remove(root_id).is_some() {
            return;
        }
        let older_end = agents.len().saturating_sub(RECENT_AGENTS);
        let hidden = agents[..older_end]
            .iter()
            .filter(|a| !a.chat.running && a.status != Status::NeedsYou && active != Some(a.id))
            .map(|a| a.id.to_string())
            .collect();
        self.expanded_agents.insert(root_id.to_string(), hidden);
    }
}

impl Spark {
    // Start on a root chat even when an agent just wrote the latest update.
    pub(super) fn first_chat_in(&self, preferred: Option<&str>) -> Option<String> {
        self.chats
            .iter()
            .min_by_key(|(id, chat)| {
                let other_project = preferred.is_some_and(|p| chat.project_path != p);
                let child = local_creator_id(chat)
                    .and_then(|creator| self.chats.get(creator))
                    .is_some_and(|parent| parent.project_path == chat.project_path);
                (
                    other_project,
                    child,
                    std::cmp::Reverse(activity_key(chat)),
                    *id,
                )
            })
            .map(|(id, _)| id.clone())
    }

    fn sidebar_label(&self, path: &str, label: &str) -> String {
        if self
            .projects
            .iter()
            .any(|p| p.project_path != path && project_label(p) == label)
        {
            let mut parts = path.rsplit(['/', '\\']);
            let _ = parts.next();
            format!("{}/{label}", parts.next().unwrap_or_default())
        } else {
            label.to_owned()
        }
    }

    fn toggle_sidebar(&mut self, w: &mut gpui::Window, cx: &mut Context<Self>) {
        self.sidebar.collapsed = !self.sidebar.collapsed;
        self.return_from_panel(w, cx);
    }

    fn open_chats(&mut self, w: &mut gpui::Window, cx: &mut Context<Self>) {
        if super::narrow_window(w) {
            self.sidebar.open = !self.sidebar.open;
            if self.sidebar.open {
                self.close_chat_picker(cx);
                self.picker_focus.focus(w, cx);
                cx.notify();
                return;
            }
        } else if self.sidebar.collapsed {
            self.sidebar.collapsed = false;
        } else if let Some(id) = self.active.clone().or_else(|| self.first_chat_in(None)) {
            self.leave_overlays(cx);
            self.select(id, w, cx);
        }
        self.return_from_panel(w, cx);
    }

    pub(super) fn activity_bar(&self, w: &gpui::Window, cx: &Context<Self>) -> gpui::Div {
        let colors = ui::colors(cx);
        let narrow = super::narrow_window(w);
        // Leave room for the switcher and remote header in short windows.
        let icons = !narrow && w.viewport_size().height >= px(560.);
        let current = if self.sidebar.open {
            Panel::Chat
        } else if matches!(
            self.overlay,
            Some(Overlay::Settings | Overlay::ServerSettings(_))
        ) {
            Panel::Settings
        } else {
            self.visible_panel()
        };
        let unread = self.overview.unread(&self.inbox, &self.reads);
        let activity = self
            .chats
            .iter()
            .any(|(id, chat)| self.chat_status(id, chat) != Status::Read);
        let problem = !self.triggers.invalid.is_empty()
            || self.triggers.items.iter().any(|t| t.problem.is_some());
        let dirty = self.overview.server_editors.values().any(|e| e.dirty(cx));
        let (inbox, count) = self.inbox.badge(self.disconnected, &self.reads);

        let item = |button: Button,
                    label: &'static str,
                    path: &str,
                    panel: Panel,
                    dot: Option<Hsla>| {
            let selected = current == panel;
            let color = if selected { colors.accent } else { colors.fg };
            let mut content = div()
                .debug_selector(|| label.into())
                .flex()
                .items_center()
                .justify_center()
                .gap_1()
                .text_xs()
                .text_color(color);
            if icons {
                let icon = format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="{path}" fill="none" stroke="black" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round"/></svg>"#
                );
                content = content
                    .flex_col()
                    .child(gpui::svg().data(icon.as_bytes()).size_5().text_color(color));
            }
            let caption = h_flex()
                .gap_1()
                .child(label)
                .when(panel == Panel::Inbox, |row| {
                    row.child(
                        div()
                            .rounded_md()
                            .px_0p5()
                            .bg(colors.selected)
                            .text_color(colors.accent)
                            .child(count.clone()),
                    )
                });
            button
                .ghost()
                .small()
                .aria_selected(selected)
                .when(selected, |b| b.bg(colors.selected))
                .h(if icons { px(48.) } else { px(32.) })
                .when(!narrow, |b| b.w_full().px_0())
                .child(content.child(caption))
                .when_some(dot, |b, color| {
                    b.child(
                        div()
                            .absolute()
                            .right_1()
                            .top_1()
                            .when(!icons, |d| d.right(px(2.)).top(px(2.)))
                            .size_1p5()
                            .rounded_full()
                            .bg(color),
                    )
                })
        };

        let overview = Button::new("overview")
            .accessibility_label(if unread {
                "Overview, new attention"
            } else {
                "Overview"
            })
            .on_click(cx.listener(|v, _, w, cx| v.open_overview(w, cx)));
        let chats = Button::new("activity-chats")
            .when(!narrow && self.sidebar.collapsed, |b| {
                b.tooltip("Show chat sidebar (Ctrl+Alt+B)")
            })
            .accessibility_label(if activity {
                "Chats, new activity"
            } else {
                "Chats"
            })
            .on_click(cx.listener(|v, _, w, cx| v.open_chats(w, cx)));
        let board = Button::new("board")
            .accessibility_label("Project Board")
            .disabled(self.projects.is_empty())
            .on_click(cx.listener(|v, _, w, cx| v.open_board(w, cx)));
        let triggers = Button::new("activity-triggers")
            .accessibility_label(if problem {
                "Triggers, failing or invalid"
            } else {
                "Triggers"
            })
            .on_click(cx.listener(|v, _, w, cx| v.open_triggers(None, w, cx)));
        let preferences = Button::new("settings")
            .accessibility_label(if dirty {
                "Settings · Unsaved"
            } else {
                "Settings"
            })
            .on_click(cx.listener(|v, _, w, cx| v.open_settings(w, cx)));
        let inbox = Button::new("inbox")
            .accessibility_label(inbox.clone())
            .tooltip(inbox)
            .on_click(cx.listener(|v, _, w, cx| v.open_inbox(w, cx)));

        div()
            .flex()
            .flex_shrink_0()
            .p_1()
            .gap_1()
            .border_color(colors.divider)
            .bg(colors.workspace)
            .map(|bar| {
                if narrow {
                    bar.flex_wrap().border_b_1()
                } else {
                    bar.flex_col().w(RAIL_WIDTH).border_r_1()
                }
            })
            .child(item(
                overview,
                "Overview",
                "M3 10 12 3 21 10V21H15V14H9V21H3Z",
                Panel::Overview,
                unread.then_some(colors.accent),
            ))
            .child(
                item(
                    chats,
                    "Chats",
                    "M3 4H21V17H10L4 21V17H3Z M7 9H17 M7 12H13",
                    Panel::Chat,
                    activity.then_some(colors.accent),
                )
                .when(narrow, |b| b.aria_expanded(self.sidebar.open)),
            )
            .child(item(
                board,
                "Board",
                "M3 4H21V20H3Z M9 4V20 M15 4V20",
                Panel::Board,
                None,
            ))
            .child(item(
                triggers,
                "Triggers",
                "M14 2 4 14H11L10 22 20 10H13Z",
                Panel::Triggers,
                problem.then_some(colors.error),
            ))
            .child(item(
                preferences,
                "Settings",
                "M3 7H12 M17 7H21 M3 17H7 M12 17H21 M12 4H17V10H12Z M7 14H12V20H7Z",
                Panel::Settings,
                dirty.then_some(colors.warning),
            ))
            .when(!narrow, |bar| bar.child(div().flex_1()))
            .child(item(
                self.usage_button(cx),
                "Usage",
                "M4 20H20 M6 16V10 M12 16V4 M18 16V7",
                Panel::Usage,
                None,
            ))
            .child(item(
                inbox,
                "Inbox",
                "M3 14 6 4H18L21 14V20H3Z M3 14H8L10 16H14L16 14H21",
                Panel::Inbox,
                None,
            ))
    }

    pub(super) fn desktop_sidebar(
        &mut self,
        frame: gpui::Div,
        w: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let frame = frame.capture_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
            let m = e.keystroke.modifiers;
            if e.keystroke.key == "b" && m.control && m.alt && !m.shift && !m.platform {
                if !e.is_held {
                    v.keys.block("b", true, cx);
                    v.toggle_sidebar(w, cx);
                }
                cx.stop_propagation();
            }
        }));
        if !cx.has_active_drag() {
            self.sidebar.dragging = None;
        }
        // A linked workspace uses the window owner's client preference, never a peer's.
        let home = self.sidebar.home.as_ref().and_then(|h| h.upgrade());
        let owner = home.as_ref().map_or(&*self, |h| h.read(cx));
        let width = self
            .sidebar
            .width(w.viewport_size().width, owner.preferences.ratio);
        let epoch = owner
            .can_save_preferences()
            .then_some(owner.preferences.epoch);
        self.transcript
            .update(cx, |t, _| t.sidebar_width = RAIL_WIDTH + width);
        let frame = frame.child(self.activity_bar(w, cx));
        if self.sidebar.collapsed {
            return frame;
        }
        let home = home.unwrap_or_else(|| cx.entity());
        let sidebar = div()
            .relative()
            .flex()
            .flex_shrink_0()
            .child(self.sidebar(w, width, cx))
            .when_some(epoch, |col, epoch| {
                col.child(
                    gpui_base::resize_handle("sidebar-resize", gpui::Axis::Horizontal)
                        .inside(gpui_base::HandleEdge::Trailing)
                        .on_drag(Resize(epoch), |_, _, _, cx| cx.new(|_| gpui::Empty)),
                )
            });
        frame
            .child(sidebar)
            .on_drag_move::<Resize>(cx.listener(|v, _, w, cx| {
                v.sidebar.dragging = Some(w.mouse_position().x - RAIL_WIDTH);
                cx.notify();
            }))
            .on_drop(move |drag: &Resize, w, cx| {
                let viewport = w.viewport_size().width;
                let width = clamp_width(w.mouse_position().x - RAIL_WIDTH, viewport);
                let ratio = f64::from(width) / f64::from(viewport);
                home.update(cx, |v, cx| v.save_layout(drag.0, Some(ratio), cx));
            })
    }

    pub(super) fn sidebar(
        &mut self,
        window: &gpui::Window,
        width: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.sidebar
            .sync_active_project(self.active.as_deref(), &self.chats);

        let active_id = self.active.as_deref();
        let active_project = active_id
            .and_then(|id| self.chats.get(id))
            .map(|c| c.project_path.as_str());
        // Drafts are local to this window, separate from saved chat counts and actions.
        let mut drafts: Vec<_> = self
            .drafts
            .iter()
            .filter_map(|(id, d)| Some((id, d.blank.as_deref()?)))
            .collect();
        // All draft titles are "Draft N". Compare digit counts first so 2 precedes 10.
        drafts.sort_by_key(|(_, chat)| (chat.title.len(), &chat.title));
        let ordered = order_projects_with(&self.projects, &self.preferences.keys);
        // Tab reveals new focus. Moving a focused header doesn't change focus.
        if !self.preferences.busy()
            && let Some((focus, path)) = self.preferences.moved.take()
            && focus.is_focused(window)
            && let Some(index) = ordered.iter().position(|p| p.project_path == path)
        {
            self.sidebar.scroll.scroll_to_item(drafts.len() + index);
        }
        let colors = sidebar_colors(cx.theme());
        let drafts = drafts.into_iter().map(|(id, chat)| {
            let selected = active_id == Some(id);
            let id = id.clone();
            let label = self
                .projects
                .iter()
                .find(|p| p.project_path == chat.project_path)
                .map(project_label)
                .unwrap_or("Unavailable");
            let label = self.sidebar_label(&chat.project_path, label);
            let disabled = self.deleting_chat(&id);
            let button = Button::new(SharedString::from(format!("draft-{id}")))
                .small()
                .ghost()
                .w_full()
                .aria_selected(selected)
                .when(selected, |b| b.bg(colors.active))
                .justify_start()
                .child(div().truncate().child(format!("{} · {label}", chat.title)))
                .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                    if e.click_count() == 1 && v.drafts.get(&id).is_some_and(|d| d.blank.is_some())
                    {
                        if v.panel_is(Panel::Board) {
                            v.close_board(w, cx);
                        }
                        if v.panel_is(Panel::Inbox) {
                            v.close_inbox(w, cx);
                        }
                        v.select(id.clone(), w, cx);
                    }
                }));
            crate::ui::chat_button(
                button,
                format!("Open {} in {}", chat.title, chat.project_path),
                disabled,
            )
        });
        let mut chats = chats_by_project(&self.chats, |id, chat| self.chat_status(id, chat));
        let blocks: Vec<AnyElement> = ordered
            .into_iter()
            .enumerate()
            .map(|(ix, project)| {
                let all = chats
                    .remove(project.project_path.as_str())
                    .unwrap_or_default();
                self.render_project(project, ix, all, active_id, active_project, cx)
            })
            .collect();

        v_flex()
            .map(|col| {
                if self.sidebar.open {
                    col.flex_1().min_h_0().w_full()
                } else {
                    col.w(width).flex_shrink_0()
                }
            })
            .bg(colors.bg)
            .text_color(colors.fg)
            .border_r_1()
            .border_color(colors.border)
            .child(
                h_flex()
                    .justify_between()
                    .gap_1()
                    .px_2()
                    .h_16()
                    .when(!self.sidebar.open, |row| {
                        row.child(
                            Button::new("toggle-sidebar")
                                .aria_expanded(true)
                                .small()
                                .ghost()
                                .label("«")
                                .debug_selector(|| "collapse-sidebar".into())
                                .accessibility_label("Hide sidebar")
                                .on_click(cx.listener(|v, _, w, cx| v.toggle_sidebar(w, cx))),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(self.sidebar.open || width >= px(256.), |row| {
                                row.child(gpui::img(self.icon.clone()).size_7())
                            })
                            .child("Spark"),
                    )
                    .child(
                        Button::new("add-project")
                            .ghost()
                            .xsmall()
                            .disabled(!self.can_create() || self.adding.is_some())
                            .accessibility_label("Add project")
                            .label("Add project")
                            .on_click(cx.listener(|this, _, w, cx| this.add_project(w, cx))),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("conversations")
                            .track_scroll(&self.sidebar.scroll)
                            .overflow_y_scroll()
                            .size_full()
                            .px_2()
                            .pb_3()
                            .when(blocks.is_empty(), |col| {
                                col.child(
                                    tag(
                                        if self.project_error.is_some() || self.disconnected {
                                            "Projects unavailable"
                                        } else {
                                            "Loading projects…"
                                        },
                                        colors.muted,
                                    )
                                    .px_3()
                                    .py_2(),
                                )
                            })
                            .children(drafts)
                            .children(blocks),
                    )
                    .vertical_scrollbar(&self.sidebar.scroll),
            )
            .when(self.reads.session_only, |col| {
                col.child(tag("Read status and snoozes last this session", colors.warning).px_3())
            })
            .when_some(self.preferences.notice, |col, notice| {
                col.child(
                    ui::status("preference-notice", notice)
                        .px_3()
                        .text_xs()
                        .whitespace_normal()
                        .text_color(colors.warning),
                )
            })
    }

    fn render_project(
        &self,
        project: &Project,
        index: usize,
        chats: Vec<ChatRef<'_>>,
        active_id: Option<&str>,
        active_project: Option<&str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = sidebar_colors(cx.theme());
        let path = &project.project_path;
        let label = project_label(project);
        let expanded = self.sidebar.is_expanded(project, active_project);
        let header = self.render_project_header(project, index, label, expanded, &chats, cx);
        if !expanded {
            return v_flex().gap_0p5().mb_1p5().child(header).into_any_element();
        }

        let grouped = group_chats(chats);
        let more_entry = self.sidebar.more.get(path);
        let more_open = more_entry.is_some();
        let limit = more_entry.map(|m| m.limit).unwrap_or(RECENT_ROOTS);
        let search_input = more_entry.and_then(|m| m.search.as_ref().map(|(e, _)| e.clone()));
        let query = search_input
            .as_ref()
            .map(|e| e.read(cx).value().to_string())
            .unwrap_or_default();

        let view = visible_project_view(&grouped, active_id, limit, &query);
        let show_search = more_open && (view.searchable || !query.is_empty());
        let can_expand = view.remaining > 0 || (!more_open && view.searchable);

        let mut rows = v_flex().gap_0p5().pl_2();
        if show_search && let Some(input_state) = search_input {
            rows = rows.child(render_search_bar(path, label, input_state, cx));
        }

        if grouped.all.is_empty() {
            let empty = if project.is_default {
                "Chats outside a repository land here."
            } else {
                "No chats yet."
            };
            rows = rows.child(tag(empty, colors.muted).px_3().py_1());
        } else if view.visible.is_empty() {
            rows = rows.child(tag("No matching chats", colors.muted).px_3().py_1());
        } else {
            for &root in &view.visible {
                let agents = if view.searching {
                    &[][..]
                } else {
                    grouped
                        .agents
                        .get(root.id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[])
                };
                let disclosure = (!agents.is_empty())
                    .then(|| self.render_agent_disclosure(path, root, agents, cx));
                rows = rows.child(render_chat_row(
                    root,
                    false,
                    active_id == Some(root.id),
                    self.deleting_chat(root.id),
                    self.chat_action_pending(root.id),
                    disclosure,
                    cx,
                ));
                if !agents.is_empty() {
                    rows = rows.children(self.render_agent_children(root, agents, active_id, cx));
                }
            }
        }

        if can_expand || (more_open && !show_search) {
            rows = rows.child(render_more_footer(
                path,
                limit,
                more_open,
                show_search,
                can_expand,
                &view,
                cx,
            ));
        }

        v_flex()
            .gap_0p5()
            .mb_1p5()
            .child(header)
            .child(rows)
            .into_any_element()
    }

    fn render_project_header(
        &self,
        project: &Project,
        index: usize,
        label: &str,
        expanded: bool,
        chats: &[ChatRef<'_>],
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = sidebar_colors(cx.theme());
        let path = project.project_path.clone();
        let new_path = path.clone();
        let registered = project.created_at.clone();
        let epoch = self.preferences.epoch;
        let reorderable = !project.is_default && self.can_reorder();
        let favorite = project.is_favorite;
        let accessible = if project.is_default {
            label.to_owned()
        } else {
            format!("{label} at {path}")
        };
        let action = if expanded { "Collapse" } else { "Expand" };
        let mut toggle_a11y = format!("{action} {accessible}");
        if reorderable {
            toggle_a11y.push_str(". Alt+Up or Alt+Down to reorder");
        }
        let manage_path = path.clone();
        let manage_created = project.created_at.clone();
        let missing = !project.folder_exists;
        let any_needs_you = chats.iter().any(|c| c.status == Status::NeedsYou);
        let any_working = chats.iter().any(|c| c.chat.running);
        let count_tag = if missing {
            Some(("missing".to_string(), colors.warning))
        } else if !project.is_default && !chats.is_empty() {
            Some((chats.len().to_string(), colors.muted))
        } else {
            None
        };

        let title = self.sidebar_label(&path, label);
        let toggle = Button::new(SharedString::from(format!("proj-toggle:{path}")))
            .ghost()
            .xsmall()
            .flex_1()
            .min_w_0()
            .when(reorderable, |mut button| {
                let label = title.clone();
                button.interactivity().on_drag(
                    ProjectDrag {
                        epoch,
                        index,
                        favorite,
                    },
                    move |_, _, _, cx| {
                        cx.new(|cx| DragLabel {
                            label: label.clone(),
                            // The header can be dragged while a different control has focus.
                            _escape: cx.intercept_keystrokes(|e, w, cx| {
                                if e.keystroke.key == "escape" && cx.stop_active_drag(w) {
                                    w.prevent_default();
                                    cx.stop_propagation();
                                }
                            }),
                        })
                    },
                );
                button
                    .tooltip("Drag or use Alt+Up or Alt+Down to reorder")
                    .on_key_down(cx.listener(move |this, e: &KeyDownEvent, w, cx| {
                        let Some(delta) = reorder_key_delta(e) else {
                            return;
                        };
                        w.prevent_default();
                        cx.stop_propagation();
                        this.keys
                            .block(if delta < 0 { "up" } else { "down" }, true, cx);
                        if let Some(to) = index.checked_add_signed(delta) {
                            this.reorder_projects(epoch, index, to, w.focused(cx), cx);
                        }
                    }))
            })
            .h_7()
            .px_1()
            .aria_expanded(expanded)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.sidebar.toggle_project(&path, expanded);
                cx.notify();
            }))
            .child(
                h_flex()
                    .gap_1p5()
                    .w_full()
                    .min_w_0()
                    .child(tag(if expanded { "▾" } else { "▸" }, colors.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if missing { colors.muted } else { colors.fg })
                            .child(title),
                    ),
            );

        h_flex()
            .gap_1()
            .h_8()
            .px_1()
            .rounded_lg()
            .when(reorderable, |row| {
                // GPUI skips repainting rejected drops with can_drop. Always
                // handle release and validate the move again before saving.
                row.drag_over::<ProjectDrag>(move |s, drag, _, _| {
                    if drag.epoch != epoch || drag.index == index || drag.favorite != favorite {
                        return s;
                    }
                    let s = s.bg(colors.active).border_color(colors.accent);
                    if drag.index < index {
                        s.border_b_2()
                    } else {
                        s.border_t_2()
                    }
                })
                .on_drop(cx.listener(move |this, drag: &ProjectDrag, _, cx| {
                    this.reorder_projects(drag.epoch, drag.index, index, None, cx);
                }))
            })
            .child(crate::ui::chat_button(toggle, toggle_a11y, false))
            .when(project.is_favorite, |row| {
                row.child(tag("★", colors.warning))
            })
            .when(!expanded && any_needs_you, |row| {
                row.child(tag("Needs you", colors.warning))
            })
            .when(!expanded && !any_needs_you && any_working, |row| {
                row.child(tag("Working…", colors.accent))
            })
            .when_some(count_tag, |row, (text, color)| row.child(tag(text, color)))
            .when(!missing, |row| {
                row.child(crate::ui::chat_button(
                    Button::new(SharedString::from(format!("proj-new:{new_path}")))
                        .ghost()
                        .xsmall()
                        .label("+ New")
                        .on_click(cx.listener(move |this, e: &gpui::ClickEvent, w, cx| {
                            if e.click_count() == 1 {
                                this.new_chat(new_path.clone(), &registered, w, cx);
                            }
                        })),
                    format!("New chat in {accessible}"),
                    !self.can_create(),
                ))
            })
            .when(!project.is_default, |row| {
                row.child(
                    Button::new(SharedString::from(format!("proj-manage:{manage_path}")))
                        .ghost()
                        .xsmall()
                        .accessibility_label(format!("Manage {accessible}"))
                        .label("…")
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.manage(
                                Target::Project(manage_path.clone(), manage_created.clone()),
                                w,
                                cx,
                            );
                        })),
                )
            })
            .into_any_element()
    }

    fn render_agent_disclosure(
        &self,
        project_path: &str,
        root: ChatRef<'_>,
        agents: &[ChatRef<'_>],
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = sidebar_colors(cx.theme());
        let expanded = self.sidebar.expanded_agents.contains_key(root.id);
        let (summary, tone) = agent_disclosure_summary(agents);
        let color = match tone {
            DisclosureTone::Warning => colors.warning,
            DisclosureTone::Working => colors.accent,
            DisclosureTone::Muted => colors.muted,
        };
        let root_id = root.id.to_string();
        let proj = project_path.to_string();

        Button::new(SharedString::from(format!("agents-toggle:{}", root.id)))
            .ghost()
            .xsmall()
            .aria_expanded(expanded)
            .accessibility_label(format!(
                "{} agents for {}, {summary}",
                if expanded { "Hide" } else { "Show" },
                root.chat.title
            ))
            .text_color(color)
            .label(format!("{} {summary}", if expanded { "▾" } else { "▸" }))
            .on_click(cx.listener(move |this, _, _, cx| {
                // Use the latest members and statuses when the disclosure is clicked.
                let chats = this
                    .chats
                    .iter()
                    .filter(|(_, chat)| chat.project_path == proj)
                    .map(|(id, chat)| ChatRef {
                        id,
                        chat,
                        status: this.chat_status(id, chat),
                    })
                    .collect();
                let grouped = group_chats(chats);
                let children = grouped
                    .agents
                    .get(root_id.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                this.sidebar
                    .toggle_agents(&root_id, children, this.active.as_deref());
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_agent_children(
        &self,
        root: ChatRef<'_>,
        agents: &[ChatRef<'_>],
        active_id: Option<&str>,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let hidden_older = self.sidebar.expanded_agents.get(root.id);
        let expanded = hidden_older.is_some();
        let (visible, earlier) = visible_agents_for_root(agents, active_id, hidden_older);
        let mut out: Vec<AnyElement> = visible
            .into_iter()
            .map(|agent| {
                render_chat_row(
                    agent,
                    true,
                    active_id == Some(agent.id),
                    self.deleting_chat(agent.id),
                    self.chat_action_pending(agent.id),
                    None,
                    cx,
                )
            })
            .collect();
        if expanded && earlier > 0 {
            let root_id = root.id.to_string();
            out.push(
                div()
                    .pl_6()
                    .child(
                        Button::new(SharedString::from(format!("agents-earlier:{}", root.id)))
                            .ghost()
                            .xsmall()
                            .text_color(sidebar_colors(cx.theme()).muted)
                            .label(format!(
                                "{earlier} earlier agent{}",
                                if earlier == 1 { "" } else { "s" }
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sidebar
                                    .expanded_agents
                                    .insert(root_id.clone(), HashSet::new());
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        out
    }
}

fn tag(text: impl Into<SharedString>, color: Hsla) -> gpui::Div {
    div()
        .flex_shrink_0()
        .text_xs()
        .text_color(color)
        .child(text.into())
}

fn render_search_bar(
    path: &str,
    label: &str,
    input_state: Entity<InputState>,
    cx: &Context<Spark>,
) -> AnyElement {
    let esc_path = path.to_string();
    let less_path = path.to_string();
    let esc_input = input_state.clone();
    h_flex()
        .gap_1()
        .py_1()
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, w, cx| {
            if event.keystroke.key != "escape" {
                return;
            }
            w.prevent_default();
            cx.stop_propagation();
            if !esc_input.read(cx).value().is_empty() {
                esc_input.update(cx, |s, cx| s.set_value("", w, cx));
            } else {
                this.sidebar.more.remove(&esc_path);
            }
            cx.notify();
        }))
        .child(
            div().flex_1().min_w_0().child(
                Input::new(&input_state)
                    .xsmall()
                    .aria_label(format!("Search chats in {label}")),
            ),
        )
        .child(
            Button::new(SharedString::from(format!("proj-less-s:{path}")))
                .ghost()
                .xsmall()
                .text_color(sidebar_colors(cx.theme()).muted)
                .label("Less")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sidebar.more.remove(&less_path);
                    cx.notify();
                })),
        )
        .into_any_element()
}

fn render_more_footer(
    path: &str,
    limit: usize,
    more_open: bool,
    show_search: bool,
    can_expand: bool,
    view: &ProjectView<'_>,
    cx: &Context<Spark>,
) -> AnyElement {
    let colors = sidebar_colors(cx.theme());
    let more_path = path.to_string();
    let less_path = path.to_string();
    let next_limit = limit + MORE_CHATS;
    let open_search = view.searchable;
    let label = if view.remaining == 0 {
        "Search chats".to_string()
    } else if view.remaining > MORE_CHATS {
        format!("Show {MORE_CHATS} more")
    } else {
        format!("{} more", view.remaining)
    };
    let badge = if view.hidden_needs_attention {
        Some(("· Needs you".to_string(), colors.warning))
    } else if view.hidden_working > 0 {
        Some((format!("· {} working", view.hidden_working), colors.accent))
    } else {
        None
    };

    h_flex()
        .gap_1()
        .pl_2()
        .pt_0p5()
        .when(can_expand, |row| {
            row.child(
                Button::new(SharedString::from(format!("proj-more:{path}")))
                    .ghost()
                    .xsmall()
                    .accessibility_label(match &badge {
                        Some((text, _)) => format!("{label} {text}"),
                        None => label.clone(),
                    })
                    .on_click(cx.listener(move |this, _, w, cx| {
                        let entry =
                            this.sidebar
                                .more
                                .entry(more_path.clone())
                                .or_insert_with(|| ProjectMore {
                                    limit: RECENT_ROOTS,
                                    search: None,
                                });
                        entry.limit = next_limit;
                        if open_search && entry.search.is_none() {
                            let state =
                                cx.new(|cx| InputState::new(w, cx).placeholder("Search chats"));
                            let sub = cx.subscribe_in(&state, w, |_, _, ev, _, cx| {
                                if matches!(ev, InputEvent::Change) {
                                    cx.notify();
                                }
                            });
                            state.update(cx, |s, cx| s.focus(w, cx));
                            entry.search = Some((state, sub));
                        }
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .gap_1()
                            .text_xs()
                            .text_color(colors.muted)
                            .child(label)
                            .when_some(badge, |r, (text, color)| r.child(tag(text, color))),
                    ),
            )
        })
        .when(more_open && !show_search, |row| {
            row.child(
                Button::new(SharedString::from(format!("proj-less:{path}")))
                    .ghost()
                    .xsmall()
                    .text_color(colors.muted)
                    .label("Show less")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sidebar.more.remove(&less_path);
                        cx.notify();
                    })),
            )
        })
        .into_any_element()
}

fn render_chat_row(
    entry: ChatRef<'_>,
    is_agent: bool,
    selected: bool,
    disabled: bool,
    manage_disabled: bool,
    disclosure: Option<AnyElement>,
    cx: &Context<Spark>,
) -> AnyElement {
    let colors = sidebar_colors(cx.theme());
    let id = entry.id.to_string();
    let manage_id = id.clone();
    let chat = entry.chat;
    let status = entry.status;
    let identity = format!("{} @{}", chat.title, chat.handle);
    let accessible = chat_accessible_label(chat, status);
    let has_disclosure = disclosure.is_some();
    let (meta, meta_color) = chat_meta_line(chat, status, selected, has_disclosure, &colors);

    let btn = Button::new(SharedString::from(format!("chat:{id}")))
        .aria_selected(selected)
        .ghost()
        .w_full()
        .h(px(46.))
        .px_2p5()
        .when(selected, |b| b.bg(colors.active))
        .on_click(cx.listener(move |view, _, w, cx| {
            if view.panel_is(Panel::Board) {
                view.close_board(w, cx);
            }
            if view.panel_is(Panel::Inbox) {
                view.close_inbox(w, cx);
            }
            view.select(id.clone(), w, cx);
        }))
        .child(
            h_flex()
                .gap_2()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .w(px(7.))
                        .flex_shrink_0()
                        .when(status != Status::Read, |slot| {
                            slot.child(div().size(px(7.)).rounded_full().bg(meta_color))
                        }),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .pr(px(28.))
                                .text_sm()
                                .text_color(colors.fg)
                                .when(status == Status::Unread, |t| {
                                    t.font_weight(FontWeight::SEMIBOLD)
                                })
                                .child(chat.title.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(meta_color)
                                .when(has_disclosure, |m| m.pr(px(94.)))
                                .child(meta),
                        ),
                ),
        );

    let actions = Button::new(SharedString::from(format!("chat-manage:{manage_id}")))
        .ghost()
        .xsmall()
        .disabled(manage_disabled)
        .accessibility_label(format!("Manage {identity}"))
        .label("…")
        .on_click(cx.listener(move |view, _, w, cx| {
            view.manage(Target::Chat(manage_id.clone()), w, cx);
        }))
        .into_any_element();

    let row = wrap_row_overlays(
        crate::ui::chat_button(btn, accessible, disabled),
        actions,
        disclosure,
    );
    if is_agent {
        div()
            .ml_4()
            .pl_2()
            .border_l_1()
            .border_color(colors.border)
            .child(row)
            .into_any_element()
    } else {
        row
    }
}

/// Keeps every chat row the exact same height (46px) with or without a collapsed
/// agent disclosure by overlaying the `…` actions button on line 1 and the
/// agent disclosure on line 2 as separate occluded sibling controls.
fn wrap_row_overlays(
    row: AnyElement,
    actions: AnyElement,
    disclosure: Option<AnyElement>,
) -> AnyElement {
    div()
        .relative()
        .w_full()
        .min_w_0()
        .child(row)
        .child(
            div()
                .absolute()
                .top(px(3.))
                .right_1()
                .occlude()
                .child(actions),
        )
        .when_some(disclosure, |el, disclosure| {
            el.child(
                div()
                    .absolute()
                    .bottom(px(3.))
                    .right_1()
                    .occlude()
                    .child(disclosure),
            )
        })
        .into_any_element()
}

impl Status {
    fn label(self) -> Option<&'static str> {
        Some(match self {
            Status::NeedsYou => "Needs you",
            Status::Working => "Working…",
            Status::Unread => "Unread",
            Status::Read => return None,
        })
    }
}

fn chat_accessible_label(chat: &Chat, status: Status) -> String {
    let mut identity = format!("{} @{}", chat.title, chat.handle);
    if let Some(label) = status.label() {
        identity.push_str(" · ");
        identity.push_str(label);
    }
    identity
}

fn chat_meta_line(
    chat: &Chat,
    status: Status,
    selected: bool,
    has_disclosure: bool,
    colors: &SidebarColors,
) -> (String, Hsla) {
    let color = match status {
        Status::NeedsYou => colors.warning,
        Status::Working => colors.accent,
        Status::Unread => colors.fg,
        Status::Read if selected => colors.accent,
        Status::Read => colors.muted,
    };
    let Some(label) = status.label() else {
        return (chat.handle.clone(), color);
    };
    let text = if has_disclosure {
        label.to_string()
    } else {
        format!("{} · {label}", chat.handle)
    };
    (text, color)
}

// ---------------------------------------------------------------------------
// Pure ordering, grouping, visibility, and search model
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct ChatRef<'a> {
    id: &'a str,
    chat: &'a Chat,
    status: Status,
}

struct ProjectChats<'a> {
    all: Vec<ChatRef<'a>>,
    roots: Vec<ChatRef<'a>>,
    agents: HashMap<&'a str, Vec<ChatRef<'a>>>,
}

struct ProjectView<'a> {
    visible: Vec<ChatRef<'a>>,
    remaining: usize,
    hidden_needs_attention: bool,
    hidden_working: usize,
    searchable: bool,
    searching: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisclosureTone {
    Warning,
    Working,
    Muted,
}

/// Exact registration key matching frontend `JSON.stringify([path, createdAt])`.
fn project_key(project: &Project) -> String {
    serde_json::to_string(&(&project.project_path, &project.created_at))
        .expect("project key serialization")
}

/// Home first, pinned next, then newest registrations with deterministic path tie-break.
pub(super) fn order_projects(projects: &[Project]) -> Vec<&Project> {
    order_projects_with(projects, &[])
}

/// Home first, pinned next, custom sidebar order within each tier (new registrations lead),
/// then newest registration and deterministic path tie-break.
pub(super) fn order_projects_with<'a>(
    projects: &'a [Project],
    order: &[String],
) -> Vec<&'a Project> {
    let rank: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(ix, key)| (key.as_str(), ix))
        .collect();
    let mut ordered: Vec<_> = projects.iter().collect();
    ordered.sort_by_cached_key(|&p| {
        let position = if rank.is_empty() {
            None
        } else {
            rank.get(project_key(p).as_str()).copied()
        };
        (
            !p.is_default,
            !p.is_favorite,
            position,
            std::cmp::Reverse(&p.created_at),
            &p.project_path,
        )
    });
    ordered
}

/// Moves a non-Home project within its pinned/unpinned tier and returns all registration keys.
pub(super) fn move_project(
    ordered: &[&Project],
    from: usize,
    to_index: usize,
) -> Option<Vec<String>> {
    let source = ordered.get(from)?;
    let target = ordered.get(to_index)?;
    if source.is_default
        || target.is_default
        || source.is_favorite != target.is_favorite
        || from == to_index
    {
        return None;
    }
    let mut keys: Vec<String> = ordered.iter().map(|p| project_key(p)).collect();
    let moved = keys.remove(from);
    keys.insert(to_index, moved);
    Some(keys)
}

pub(super) fn project_label(project: &Project) -> &str {
    let name = project.display_name.trim();
    if !name.is_empty() {
        return name;
    }
    project
        .project_path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&project.project_path)
}

/// Direct user activity timestamp (falling back to creation), stripping trailing `Z`
/// so fractional seconds within the same UTC second sort newer than whole seconds.
fn activity_key(chat: &Chat) -> &str {
    let raw = chat
        .metadata
        .last_user_activity_at
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(if chat.created_at.is_empty() {
            &chat.updated_at
        } else {
            &chat.created_at
        });
    raw.strip_suffix('Z').unwrap_or(raw)
}

/// Only local creators in the same environment may group descendants.
pub(super) fn local_creator_id(chat: &Chat) -> Option<&str> {
    if chat
        .metadata
        .created_by_environment_id
        .as_deref()
        .is_some_and(|env| !env.trim().is_empty())
    {
        return None;
    }
    chat.metadata
        .created_by_conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

#[cfg(test)]
fn group_project_chats<'a>(
    project_path: &str,
    chats: &'a HashMap<String, Chat>,
) -> ProjectChats<'a> {
    let mut by_project = chats_by_project(chats, |_, chat| {
        if chat.needs_attention {
            Status::NeedsYou
        } else {
            Status::Read
        }
    });
    group_chats(by_project.remove(project_path).unwrap_or_default())
}

fn chats_by_project<'a>(
    chats: &'a HashMap<String, Chat>,
    status: impl Fn(&str, &Chat) -> Status,
) -> HashMap<&'a str, Vec<ChatRef<'a>>> {
    let mut projects = HashMap::new();
    for (id, chat) in chats {
        projects
            .entry(chat.project_path.as_str())
            .or_insert_with(Vec::new)
            .push(ChatRef {
                id,
                chat,
                status: status(id, chat),
            });
    }
    projects
}

fn group_chats<'a>(mut all: Vec<ChatRef<'a>>) -> ProjectChats<'a> {
    all.sort_by(|a, b| {
        activity_key(b.chat)
            .cmp(activity_key(a.chat))
            .then_with(|| a.id.cmp(b.id))
    });

    let by_id: HashMap<&'a str, ChatRef<'a>> = all.iter().map(|c| (c.id, *c)).collect();
    let mut roots = Vec::new();
    let mut agents: HashMap<&'a str, Vec<ChatRef<'a>>> = HashMap::new();

    for &entry in &all {
        let mut root = entry;
        let mut seen = HashSet::from([entry.id]);
        let mut cycled = false;
        while let Some(parent_id) = local_creator_id(root.chat) {
            let Some(&parent) = by_id.get(parent_id) else {
                break;
            };
            if !seen.insert(parent.id) {
                cycled = true;
                break;
            }
            root = parent;
        }
        if cycled || root.id == entry.id {
            roots.push(entry);
        } else {
            agents.entry(root.id).or_default().push(entry);
        }
    }

    for children in agents.values_mut() {
        children.sort_by(|a, b| {
            a.chat
                .created_at
                .trim_end_matches('Z')
                .cmp(b.chat.created_at.trim_end_matches('Z'))
                .then_with(|| a.id.cmp(b.id))
        });
    }
    ProjectChats { all, roots, agents }
}

fn visible_project_view<'a>(
    grouped: &ProjectChats<'a>,
    active: Option<&str>,
    limit: usize,
    raw_query: &str,
) -> ProjectView<'a> {
    let query = raw_query.trim().to_lowercase();
    let searching = !query.is_empty();
    let matches: Vec<ChatRef<'a>> = if searching {
        grouped
            .all
            .iter()
            .copied()
            .filter(|c| {
                c.chat.title.to_lowercase().contains(&query)
                    || c.chat.handle.to_lowercase().contains(&query)
                    || c.chat.preview.to_lowercase().contains(&query)
            })
            .collect()
    } else {
        grouped.roots.clone()
    };

    let children_of = |id: &str| -> &[ChatRef<'a>] {
        if searching {
            &[]
        } else {
            grouped.agents.get(id).map(Vec::as_slice).unwrap_or(&[])
        }
    };

    let active_index = active.and_then(|aid| {
        matches
            .iter()
            .position(|c| c.id == aid || children_of(c.id).iter().any(|ch| ch.id == aid))
    });

    let mut visible: Vec<ChatRef<'a>> = matches.iter().take(limit).copied().collect();
    if let Some(ix) = active_index
        && ix >= limit
    {
        visible.push(matches[ix]);
    }
    let remaining = matches.len().saturating_sub(visible.len());

    let mut hidden_needs_attention = false;
    let mut hidden_working = 0usize;
    for (ix, chat) in matches.iter().enumerate() {
        if ix < limit || active_index == Some(ix) {
            continue;
        }
        let children = children_of(chat.id);
        hidden_needs_attention |= chat.status == Status::NeedsYou
            || children.iter().any(|c| c.status == Status::NeedsYou);
        hidden_working +=
            usize::from(chat.chat.running) + children.iter().filter(|c| c.chat.running).count();
    }

    ProjectView {
        visible,
        remaining,
        hidden_needs_attention,
        hidden_working,
        searchable: grouped.all.len() > FIRST_PAGE || !grouped.agents.is_empty(),
        searching,
    }
}

fn visible_agents_for_root<'a>(
    agents: &'a [ChatRef<'a>],
    active: Option<&str>,
    hidden_older: Option<&HashSet<String>>,
) -> (Vec<ChatRef<'a>>, usize) {
    let visible: Vec<ChatRef<'a>> = agents
        .iter()
        .copied()
        .filter(|a| {
            active == Some(a.id)
                || hidden_older
                    .is_some_and(|hidden| !hidden.contains(a.id) || a.status == Status::NeedsYou)
        })
        .collect();
    let earlier = agents.len().saturating_sub(visible.len());
    (visible, earlier)
}

fn agent_disclosure_summary(agents: &[ChatRef<'_>]) -> (String, DisclosureTone) {
    let waiting = agents
        .iter()
        .filter(|a| a.status == Status::NeedsYou)
        .count();
    let working = agents.iter().filter(|a| a.chat.running).count();
    if waiting > 0 {
        (
            format!("{waiting} need{} you", if waiting == 1 { "s" } else { "" }),
            DisclosureTone::Warning,
        )
    } else if working > 0 {
        (format!("{working} working"), DisclosureTone::Working)
    } else {
        (
            format!(
                "{} agent{}",
                agents.len(),
                if agents.len() == 1 { "" } else { "s" }
            ),
            DisclosureTone::Muted,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ChatMetadata;

    const PROJ: &str = "/work/demo";

    fn project(path: &str, name: &str, created_at: &str) -> Project {
        Project {
            project_path: path.into(),
            display_name: name.into(),
            created_at: created_at.into(),
            is_default: false,
            is_favorite: false,
            folder_exists: true,
        }
    }

    fn chat(id: &str, created_at: &str) -> (String, Chat) {
        (
            id.into(),
            Chat {
                registration: None,
                scope: "workspace".into(),
                preview_role: None,
                title: id.into(),
                handle: format!("{id}-handle"),
                project_path: PROJ.into(),
                created_at: created_at.into(),
                updated_at: created_at.into(),
                preview: String::new(),
                running: false,
                needs_attention: false,
                revision: 1,
                metadata: ChatMetadata::default(),
            },
        )
    }

    #[test]
    fn orders_home_pinned_and_empty_registered_projects_deterministically() {
        let mut home = project("/home/me", "Home", "2026-01-01T00:00:00Z");
        home.is_default = true;
        let mut pinned = project("/work/pinned", "pinned", "2026-01-02T00:00:00Z");
        pinned.is_favorite = true;
        let list = vec![
            project("/work/alpha", "alpha", "2026-02-01T00:00:00Z"),
            project("/work/beta", "beta", "2026-03-01T00:00:00Z"),
            pinned,
            home,
            project("/work/aaaa", "aaaa", "2026-03-01T00:00:00Z"),
        ];
        let paths: Vec<&str> = order_projects(&list)
            .into_iter()
            .map(|p| p.project_path.as_str())
            .collect();
        assert_eq!(
            paths,
            vec![
                "/home/me",
                "/work/pinned",
                "/work/aaaa",
                "/work/beta",
                "/work/alpha"
            ]
        );
        assert!(
            group_project_chats("/work/alpha", &HashMap::new())
                .all
                .is_empty()
        );
    }

    #[test]
    fn multi_agent_burst_never_displaces_five_roots_and_only_direct_sends_reorder() {
        let mut chats = HashMap::new();
        for id in ["a", "b", "c", "d", "e"] {
            let (k, v) = chat(id, "2026-01-01T00:00:00Z");
            chats.insert(k, v);
        }
        for i in 1..=6 {
            let (k, mut v) = chat(&format!("r{i}"), &format!("2026-01-01T00:00:0{i}Z"));
            v.running = true;
            v.updated_at = "2026-12-26T12:00:00Z".into();
            v.metadata.created_by_conversation_id = Some("a".into());
            chats.insert(k, v);
        }

        let grouped = group_project_chats(PROJ, &chats);
        assert_eq!(
            grouped.roots.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec!["a", "b", "c", "d", "e"]
        );
        assert_eq!(
            agent_disclosure_summary(&grouped.agents["a"]),
            ("6 working".into(), DisclosureTone::Working)
        );

        // Background updated_at on `d` does not reorder; direct user send on `e` does.
        chats.get_mut("d").unwrap().updated_at = "2026-12-26T23:59:59Z".into();
        assert_eq!(
            group_project_chats(PROJ, &chats)
                .roots
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            vec!["a", "b", "c", "d", "e"]
        );
        chats.get_mut("e").unwrap().metadata.last_user_activity_at =
            Some("2026-01-01T00:00:00.123456789Z".into());
        assert_eq!(
            group_project_chats(PROJ, &chats)
                .roots
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            vec!["e", "a", "b", "c", "d"]
        );
    }

    #[test]
    fn hidden_selected_descendant_needs_input_remote_missing_cross_project_and_cycles() {
        let mut chats = HashMap::new();
        for id in ["a", "b", "c", "d", "e", "leader"] {
            let (k, v) = chat(id, "2026-01-01T00:00:00Z");
            chats.insert(k, v);
        }
        let (ak, mut av) = chat("agent", "2026-01-01T00:00:01Z");
        av.metadata.created_by_conversation_id = Some("leader".into());
        av.preview = "Investigated parser edge cases".into();
        chats.insert(ak, av);

        let (rk, mut rv) = chat("review", "2026-01-01T00:00:02Z");
        rv.metadata.created_by_conversation_id = Some("agent".into());
        rv.needs_attention = true;
        chats.insert(rk, rv);

        let (rem_k, mut rem_v) = chat("remote-child", "2026-01-01T00:00:00Z");
        rem_v.metadata.created_by_conversation_id = Some("a".into());
        rem_v.metadata.created_by_environment_id = Some("other-box".into());
        chats.insert(rem_k, rem_v);

        let (c1k, mut c1v) = chat("cyc1", "2025-12-01T00:00:00Z");
        c1v.metadata.created_by_conversation_id = Some("cyc2".into());
        chats.insert(c1k, c1v);
        let (c2k, mut c2v) = chat("cyc2", "2025-12-01T00:00:00Z");
        c2v.metadata.created_by_conversation_id = Some("cyc1".into());
        chats.insert(c2k, c2v);

        let grouped = group_project_chats(PROJ, &chats);
        assert_eq!(
            grouped.agents["leader"]
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            vec!["agent", "review"]
        );
        for root_id in ["remote-child", "cyc1", "cyc2"] {
            assert!(grouped.roots.iter().any(|c| c.id == root_id));
        }

        // Hidden beyond 5 roots flags Needs you; selecting nested descendant surfaces it.
        let view = visible_project_view(&grouped, Some("a"), RECENT_ROOTS, "");
        assert_eq!(view.visible.len(), 5);
        assert!(view.hidden_needs_attention);

        let view = visible_project_view(&grouped, Some("review"), RECENT_ROOTS, "");
        assert_eq!(view.visible.len(), 6);
        assert_eq!(view.visible.last().unwrap().id, "leader");
        let (vis_agents, earlier) =
            visible_agents_for_root(&grouped.agents["leader"], Some("review"), None);
        assert_eq!(
            vis_agents.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec!["review"]
        );
        assert_eq!(earlier, 1);

        // Search finds folded agents by handle and preview.
        assert_eq!(
            visible_project_view(&grouped, Some("a"), FIRST_PAGE, "agent-handle")
                .visible
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            vec!["agent"]
        );
        assert_eq!(
            visible_project_view(&grouped, Some("a"), FIRST_PAGE, "parser edge")
                .visible
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            vec!["agent"]
        );

        // Missing parent promotes `agent`; cross-project creator stays root in its project.
        chats.remove("leader");
        let promoted = group_project_chats(PROJ, &chats);
        assert!(promoted.roots.iter().any(|c| c.id == "agent"));
        assert_eq!(
            promoted.agents["agent"]
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            vec!["review"]
        );

        let (other_k, mut other_v) = chat("cross-proj", "2026-01-01T00:00:05Z");
        other_v.project_path = "/work/other".into();
        other_v.metadata.created_by_conversation_id = Some("a".into());
        chats.insert(other_k, other_v);
        assert_eq!(
            group_project_chats("/work/other", &chats)
                .roots
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            vec!["cross-proj"]
        );
    }

    #[test]
    fn needs_attention_persists_for_running_and_interrupted_and_earlier_agents_expand() {
        let mut chats = HashMap::new();
        let (pk, pv) = chat("parent", "2026-01-01T00:00:00Z");
        chats.insert(pk, pv);
        for (i, id) in ["a", "b", "c", "d", "e"].iter().enumerate() {
            let (k, mut v) = chat(id, &format!("2026-01-01T00:00:0{}Z", i + 1));
            v.metadata.created_by_conversation_id = Some("parent".into());
            chats.insert(k, v);
        }
        chats.get_mut("d").unwrap().running = true;
        chats.get_mut("d").unwrap().needs_attention = true;
        chats.get_mut("e").unwrap().running = false;
        chats.get_mut("e").unwrap().needs_attention = true;

        let grouped = group_project_chats(PROJ, &chats);
        let agents = &grouped.agents["parent"];
        assert_eq!(
            agent_disclosure_summary(agents),
            ("2 need you".into(), DisclosureTone::Warning)
        );

        // Expanding shows latest 4 (`b..=e`) and folds `a` behind "1 earlier agent".
        let mut state = SidebarState::default();
        state.toggle_agents("parent", agents, None);
        let (vis, earlier) =
            visible_agents_for_root(agents, None, state.expanded_agents.get("parent"));
        assert_eq!(
            vis.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec!["b", "c", "d", "e"]
        );
        assert_eq!(earlier, 1);

        state
            .expanded_agents
            .insert("parent".into(), HashSet::new());
        let (vis, earlier) =
            visible_agents_for_root(agents, None, state.expanded_agents.get("parent"));
        assert_eq!(
            vis.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec!["a", "b", "c", "d", "e"]
        );
        assert_eq!(earlier, 0);

        // Clearing the running question still leaves the interrupted non-running question flagged.
        chats.get_mut("d").unwrap().running = false;
        chats.get_mut("d").unwrap().needs_attention = false;
        assert_eq!(
            agent_disclosure_summary(&group_project_chats(PROJ, &chats).agents["parent"]),
            ("1 needs you".into(), DisclosureTone::Warning)
        );

        // Selecting a chat before its summary arrives still auto-expands its project once loaded,
        // and lets the user manually collapse it afterwards.
        let proj = project(PROJ, "demo", "2026-01-01T00:00:00Z");
        let mut s = SidebarState::default();
        s.sync_active_project(Some("late"), &chats);
        assert!(!s.is_expanded(&proj, None));
        let (lk, lv) = chat("late", "2026-01-01T00:00:09Z");
        chats.insert(lk, lv);
        s.sync_active_project(Some("late"), &chats);
        assert!(s.is_expanded(&proj, Some(PROJ)));
        s.toggle_project(PROJ, true);
        s.sync_active_project(Some("late"), &chats);
        assert!(!s.is_expanded(&proj, Some(PROJ)));
    }

    #[gpui::test]
    fn overlaid_disclosure_preserves_parent_height_and_isolates_clicks(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Bounds, MouseButton, Pixels, Render, VisualTestContext, point};
        use gpui_component::Root;
        use std::cell::RefCell;
        use std::rc::Rc;

        struct OverlayHarness {
            show_disclosure: bool,
            parent_clicks: usize,
            manage_clicks: usize,
            disclosure_clicks: usize,
            row_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
            manage_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
            disclosure_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
        }

        impl Render for OverlayHarness {
            fn render(&mut self, _: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
                let mut parent_chat = chat("parent", "2026-01-01T00:00:00Z").1;
                parent_chat.running = true;
                let (meta, color) = chat_meta_line(
                    &parent_chat,
                    Status::Working,
                    true,
                    self.show_disclosure,
                    &sidebar_colors(cx.theme()),
                );
                assert_eq!(
                    meta,
                    if self.show_disclosure {
                        "Working…"
                    } else {
                        "parent-handle · Working…"
                    }
                );

                let parent_btn = Button::new("test-parent")
                    .ghost()
                    .w_full()
                    .h(px(46.))
                    .px_2p5()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.parent_clicks += 1;
                        cx.notify();
                    }))
                    .child(
                        v_flex()
                            .gap_0p5()
                            .w_full()
                            .child(div().text_sm().pr(px(28.)).child("Review the route"))
                            .child(div().text_xs().text_color(color).child(meta)),
                    )
                    .into_any_element();

                let mgmt_bounds = self.manage_bounds.clone();
                let actions = div()
                    .on_children_prepainted(move |bounds, _, _| {
                        *mgmt_bounds.borrow_mut() = bounds.first().copied();
                    })
                    .child(
                        Button::new("test-manage")
                            .ghost()
                            .xsmall()
                            .label("…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.manage_clicks += 1;
                                cx.notify();
                            })),
                    )
                    .into_any_element();

                let disc_bounds = self.disclosure_bounds.clone();
                let disclosure = self.show_disclosure.then(|| {
                    div()
                        .on_children_prepainted(move |bounds, _, _| {
                            *disc_bounds.borrow_mut() = bounds.first().copied();
                        })
                        .child(
                            Button::new("test-disclosure")
                                .ghost()
                                .xsmall()
                                .label("▸ 1 needs you")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.disclosure_clicks += 1;
                                    cx.notify();
                                })),
                        )
                        .into_any_element()
                });

                let row_bounds = self.row_bounds.clone();
                v_flex()
                    .w(px(248.))
                    .gap_0p5()
                    .on_children_prepainted(move |bounds, _, _| {
                        *row_bounds.borrow_mut() = bounds;
                    })
                    .child(wrap_row_overlays(parent_btn, actions, disclosure))
                    .child(
                        Button::new("test-sibling")
                            .ghost()
                            .w_full()
                            .h(px(46.))
                            .child("Next root"),
                    )
            }
        }

        cx.update(gpui_component::init);
        let row_bounds = Rc::new(RefCell::new(Vec::new()));
        let manage_bounds = Rc::new(RefCell::new(None));
        let disclosure_bounds = Rc::new(RefCell::new(None));
        let mut slot = None;
        let window = cx.add_window(|window, cx| {
            let h = cx.new(|_| OverlayHarness {
                show_disclosure: false,
                parent_clicks: 0,
                manage_clicks: 0,
                disclosure_clicks: 0,
                row_bounds: row_bounds.clone(),
                manage_bounds: manage_bounds.clone(),
                disclosure_bounds: disclosure_bounds.clone(),
            });
            slot = Some(h.clone());
            Root::new(h, window, cx)
        });
        let harness = slot.expect("harness mounted");
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let before = row_bounds.borrow().clone();
        assert_eq!(before.len(), 2);
        assert_eq!(before[0].size.height, px(46.));
        let sibling_y_before = before[1].origin.y;

        // First child arrives -> collapsed disclosure overlays on parent's second line with 0px shift.
        harness.update(&mut cx, |h, cx| {
            h.show_disclosure = true;
            cx.notify();
        });
        cx.run_until_parked();

        let after = row_bounds.borrow().clone();
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].size.height, px(46.));
        assert_eq!(after[1].origin.y, sibling_y_before);

        // Clicking the overlaid `…` button only opens management, not parent selection or disclosure.
        let mgmt = manage_bounds.borrow().expect("manage button painted");
        cx.simulate_click(mgmt.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        harness.read_with(&cx, |h, _| {
            assert_eq!(h.manage_clicks, 1);
            assert_eq!(h.parent_clicks, 0);
            assert_eq!(h.disclosure_clicks, 0);
        });

        // Clicking the overlaid disclosure button only triggers disclosure, not parent selection or manage.
        let disc = disclosure_bounds.borrow().expect("disclosure painted");
        cx.simulate_click(disc.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        harness.read_with(&cx, |h, _| {
            assert_eq!(h.disclosure_clicks, 1);
            assert_eq!(h.parent_clicks, 0);
            assert_eq!(h.manage_clicks, 1);
        });

        // Clicking the parent's top-left title area only selects the parent.
        let parent_top_left = point(after[0].origin.x + px(16.), after[0].origin.y + px(12.));
        cx.simulate_mouse_down(parent_top_left, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_up(parent_top_left, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        harness.read_with(&cx, |h, _| {
            assert_eq!(h.parent_clicks, 1);
            assert_eq!(h.disclosure_clicks, 1);
            assert_eq!(h.manage_clicks, 1);
        });
    }

    #[gpui::test]
    fn preference_notice_updates_and_clears_as_a_status(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (app, cx) = cx.add_window_view(|w, cx| {
            let mut app = Spark::new(crate::Api::offline(), w, cx);
            app.live = None;
            app
        });
        cx.simulate_accessibility_activation();

        let saving = "Saving appearance…";
        let failed = "Save failed";
        let mut id = None;
        for notice in [None, Some(saving), Some(failed), None] {
            app.update(cx, |app, cx| {
                app.preferences.notice = notice;
                cx.notify();
            });
            cx.run_until_parked();
            let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let nodes = tree["nodes"].as_object().unwrap();
            let mut notices = nodes.values().filter(|node| {
                let label = &node["aria"]["label"];
                label == saving || label == failed
            });
            if let Some(text) = notice {
                let node = notices.next().expect("missing preference notice");
                let aria = &node["aria"];
                assert_eq!(aria["role"], "Status");
                assert_eq!(aria["label"], text);
                assert_eq!(aria["value"], text);
                let current = node["accesskit_id"].as_str().unwrap();
                assert_eq!(id.get_or_insert_with(|| current.to_owned()), current);
            }
            assert!(notices.next().is_none());
        }
    }

    #[gpui::test]
    fn activity_navigation_survives_collapse_and_narrow_windows(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, VisualTestContext, size};
        use serde_json::{Value, json};

        cx.update(gpui_component::init);
        let mut slot = None;
        let window = cx.open_window(size(px(1024.), px(650.)), |w, cx| {
            let app = cx.new(|cx| Spark::new(crate::Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.projects.push(project(PROJ, "Demo", "now"));
                let (id, mut chat) = chat("hill", "now");
                chat.running = true;
                v.chats.insert(id.clone(), chat);
                v.select(id, w, cx);
                v.live = None;
                v.triggers.invalid.push(crate::triggers::Invalid {
                    project_path: PROJ.into(),
                    trigger_id: None,
                    error: None,
                });
                v.inbox.items = Some(
                    serde_json::from_value(json!([{
                        "id":"one", "kind":"user_request", "project_path":PROJ,
                        "question":"Which trail?", "updated_at":"now"
                    }]))
                    .unwrap(),
                );
                v.open_overview(w, cx);
            });
            slot = Some(app.clone());
            crate::Root::new(app, w, cx)
        });
        let app = slot.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let click = |cx: &mut VisualTestContext, id| {
            let center = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(center, Modifiers::none());
            cx.run_until_parked();
        };
        let tree = |cx: &mut VisualTestContext| cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        let labels = tree(&mut cx);
        for label in [
            "Chats, new activity",
            "Triggers, failing or invalid",
            "Inbox · 1",
        ] {
            assert!(labels.contains(label), "{label}");
        }
        let overview = cx.debug_bounds("Overview").unwrap();
        click(&mut cx, "collapse-sidebar");
        assert_eq!(cx.debug_bounds("Overview"), Some(overview));
        assert!(cx.debug_bounds("collapse-sidebar").is_none());
        assert!(!tree(&mut cx).contains("Show sidebar"));
        click(&mut cx, "Chats");
        assert!(cx.debug_bounds("collapse-sidebar").is_some());
        cx.simulate_keystrokes("ctrl-alt-b");
        assert!(cx.debug_bounds("collapse-sidebar").is_none());
        click(&mut cx, "Chats");
        for (button, panel, label) in [
            ("Triggers", Panel::Triggers, "Triggers"),
            ("Board", Panel::Board, "Project Board"),
            ("Settings", Panel::Settings, "Settings"),
            ("Chats", Panel::Chat, "Chats"),
            ("Usage", Panel::Usage, "Usage"),
            ("Inbox", Panel::Inbox, "Inbox"),
            ("Overview", Panel::Overview, "Overview"),
        ] {
            click(&mut cx, button);
            assert_eq!(app.read_with(&cx, |v, _| v.visible_panel()), panel);
            let tree: Value = serde_json::from_str(&tree(&mut cx)).unwrap();
            assert!(
                tree["nodes"].as_object().unwrap().values().any(|node| {
                    let aria = &node["aria"];
                    aria["selected"] == true
                        && aria["label"].as_str().is_some_and(|s| s.starts_with(label))
                }),
                "{label}"
            );
        }
        cx.simulate_resize(size(px(650.), px(420.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("collapse-sidebar").is_none());
        let inbox = cx.debug_bounds("Inbox").unwrap();
        assert!(inbox.right() <= px(650.) && inbox.bottom() <= px(41.));
        click(&mut cx, "Chats");
        assert!(app.read_with(&cx, |v, _| v.sidebar.open));
        cx.simulate_keystrokes("escape");
        assert!(app.read_with(&cx, |v, _| !v.sidebar.open && v.overview_visible()));
        click(&mut cx, "Chats");
        click(&mut cx, "Settings");
        assert!(app.read_with(&cx, |v, _| !v.sidebar.open && v.panel_is(Panel::Settings)));
    }

    #[test]
    fn desktop_sidebar_respects_both_panes_and_restores_the_ratio() {
        let mut s = SidebarState::default();
        assert_eq!(s.width(px(650.), None), px(264.));
        assert_eq!(s.width(px(650.), Some(0.9)), px(270.));
        assert_eq!(s.width(px(1200.), Some(0.01)), px(240.));
        assert_eq!(s.width(px(1200.), Some(0.9)), px(480.));
        s.collapsed = true;
        assert_eq!(s.width(px(1200.), Some(0.3)), px(0.));
        s.collapsed = false;
        assert_eq!(s.width(px(1200.), Some(0.3)), px(360.));
        s.dragging = Some(px(1000.));
        assert_eq!(s.width(px(650.), None), px(270.));
    }

    #[gpui::test]
    fn sidebar_text_and_focus_contrast_across_theme_changes(cx: &mut gpui::TestAppContext) {
        use crate::ui::luminance;
        use gpui_component::ThemeMode;

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::configure_focus_rings(Theme::global_mut(cx));
            for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Dark] {
                Theme::change(mode, None, cx);
                let theme = cx.theme();
                assert_eq!(theme.ring, gpui_base::Theme::global(cx).tokens.colors.ring);
                let colors = sidebar_colors(theme);
                assert_eq!(luminance(colors.bg) < 0.5, mode.is_dark());
                assert_ne!(colors.active, colors.bg);
                let ring = theme.ring.opacity(0.5);
                for bg in [colors.bg, colors.active, theme.accent] {
                    for (ink, minimum) in [
                        (colors.fg, 4.5),
                        (colors.muted, 4.5),
                        (colors.accent, 4.5),
                        (colors.warning, 4.5),
                        // Row rings blend with the sidebar, menu rings with the row.
                        (colors.bg.blend(ring), 3.0),
                        (bg.blend(ring), 3.0),
                    ] {
                        let (a, b) = (luminance(bg), luminance(ink));
                        let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                        assert!(
                            ratio >= minimum,
                            "{mode:?}: {ink:?} on {bg:?} has contrast {ratio:.2}"
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn chat_status_labels_meta_and_request_backed_needs_you_stay_distinct() {
        let (_, row) = chat("alpha", "2026-01-01T00:00:00Z");

        assert_eq!(
            chat_accessible_label(&row, Status::NeedsYou),
            "alpha @alpha-handle · Needs you"
        );
        assert_eq!(
            chat_accessible_label(&row, Status::Working),
            "alpha @alpha-handle · Working…"
        );
        assert_eq!(
            chat_accessible_label(&row, Status::Unread),
            "alpha @alpha-handle · Unread"
        );
        assert_eq!(
            chat_accessible_label(&row, Status::Read),
            "alpha @alpha-handle"
        );

        let colors = sidebar_colors(&Theme::default());
        // Unread remains visibly distinct without color even on selected-but-unseen or disclosure rows.
        assert_eq!(
            chat_meta_line(&row, Status::Unread, true, false, &colors),
            ("alpha-handle · Unread".into(), colors.fg)
        );
        assert_eq!(
            chat_meta_line(&row, Status::Unread, true, true, &colors),
            ("Unread".into(), colors.fg)
        );
        assert_eq!(
            chat_meta_line(&row, Status::Read, true, false, &colors),
            ("alpha-handle".into(), colors.accent)
        );

        // Matching owner requests flow into hidden Needs you, agent disclosure, and older-agent visibility.
        let mut chats: HashMap<String, Chat> = (0..7)
            .map(|i| chat(&format!("r{i}"), &format!("2026-01-0{}T00:00:00Z", i + 1)))
            .collect();
        let (aid, mut child) = chat("agent-req", "2026-01-08T00:00:00Z");
        child.metadata.created_by_conversation_id = Some("r6".into());
        chats.insert(aid, child);

        let (id, mut elsewhere) = chat("away", "2026-01-09T00:00:00Z");
        elsewhere.project_path = "/other".into();
        elsewhere.running = true;
        chats.insert(id, elsewhere);

        let mut projects = chats_by_project(&chats, |id, c| {
            if c.needs_attention || id == "r0" || id == "agent-req" {
                Status::NeedsYou
            } else {
                Status::Read
            }
        });
        // Collapsed headers use the unsorted rows, including child agents.
        let other = &projects["/other"];
        assert_eq!(other.len(), 1);
        assert!(other[0].chat.running);
        let all = projects.remove(PROJ).unwrap();
        assert_eq!(all.len(), 8);
        assert!(!all.iter().any(|c| c.chat.running));
        assert_eq!(
            all.iter().filter(|c| c.status == Status::NeedsYou).count(),
            2
        );
        let grouped = group_chats(all);
        let view = visible_project_view(&grouped, None, RECENT_ROOTS, "");
        assert!(view.hidden_needs_attention);
        assert_eq!(
            agent_disclosure_summary(&grouped.agents["r6"]),
            ("1 needs you".into(), DisclosureTone::Warning)
        );
        let hidden = HashSet::from(["agent-req".to_string()]);
        let (vis_agents, _) = visible_agents_for_root(&grouped.agents["r6"], None, Some(&hidden));
        assert_eq!(vis_agents.len(), 1);
    }

    #[test]
    fn sidebar_order_respects_tiers_and_registration_times() {
        let mut list = [
            project("/home", "Home", "1"),
            project("/a", "A", "2"),
            project("/b", "B", "3"),
            project("/east/Atlas", "Atlas", "4"),
            project("/west/Atlas", "Atlas", "5"),
        ];
        list[0].is_default = true;
        list[1].is_favorite = true;
        list[2].is_favorite = true;
        let saved = list.each_ref().map(project_key);
        assert_eq!(saved[3], r#"["/east/Atlas","4"]"#);
        let paths = |items: Vec<&Project>| {
            items
                .iter()
                .map(|p| p.project_path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            paths(order_projects(&list)),
            ["/home", "/b", "/a", "/west/Atlas", "/east/Atlas"]
        );
        let ordered = order_projects_with(&list, &saved);
        assert_eq!(
            paths(ordered.clone()),
            ["/home", "/a", "/b", "/east/Atlas", "/west/Atlas"]
        );
        for (from, to) in [(0, 1), (1, 0), (2, 3), (3, 2), (3, 3), (3, 5)] {
            assert!(move_project(&ordered, from, to).is_none());
        }
        let moved = move_project(&ordered, 4, 3).unwrap();
        let mut expected = saved;
        expected.swap(3, 4);
        assert_eq!(moved, expected);
        list[1].created_at = "6".into();
        list[3].created_at = "7".into();
        expected.swap(1, 2);
        assert_eq!(
            paths(order_projects_with(&list, &expected)),
            ["/home", "/a", "/b", "/east/Atlas", "/west/Atlas"]
        );
    }

    #[test]
    fn reorder_shortcut_only_matches_plain_alt_up_or_down() {
        let key = |spec: &'static str, is_held: bool| KeyDownEvent {
            keystroke: gpui::Keystroke::parse(spec).unwrap(),
            is_held,
            prefer_character_input: false,
        };
        assert_eq!(reorder_key_delta(&key("alt-up", false)), Some(-1));
        assert_eq!(reorder_key_delta(&key("alt-down", false)), Some(1));
        assert_eq!(reorder_key_delta(&key("alt-up", true)), None);
        assert_eq!(reorder_key_delta(&key("up", false)), None);
        assert_eq!(reorder_key_delta(&key("ctrl-alt-up", false)), None);
        assert_eq!(reorder_key_delta(&key("shift-alt-down", false)), None);
    }
}
