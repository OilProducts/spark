//! Shared native and Wasm project Board panel: project chooser with full paths,
//! host/permission display, topic list/search/paging, thread reading/paging, and
//! deliberate new-topic/reply forms where Enter inserts a newline.

use crate::board::{Access, Editor, Inspection, Page, Topic};
use crate::sidebar::{order_projects, project_label};
use crate::ui::colored_note as note;
use gpui::{AnyElement, Role, SharedString};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};

use super::*;

const MAX_SHORT_CHARS: usize = 160;
const MAX_BODY_BYTES: usize = 16_384;

impl Spark {
    fn board_machines<'a>(&'a self, cx: &'a App) -> &'a machines::Switcher {
        self.sidebar
            .home
            .as_ref()
            .and_then(|h| h.upgrade())
            .map_or(&self.switcher, |home| &home.read(cx).switcher)
    }

    pub(super) fn new_topic_button(&self, cx: &Context<Self>) -> Option<Button> {
        let b = &self.board;
        let epoch = b.epoch;
        b.access.as_ref().filter(|a| a.can_post)?;
        Some(
            Button::new("board-new-topic")
                .ghost()
                .xsmall()
                .label("New topic")
                .accessibility_label(format!(
                    "New board topic in {}",
                    project_display(&b.project_path, &self.projects)
                ))
                .disabled(
                    !b.can_post() || self.disconnected || self.removing_project(&b.project_path),
                )
                .on_click(cx.listener(move |v, _, w, cx| v.board_page(Page::New, epoch, w, cx))),
        )
    }

    pub(super) fn board_sidebar(&self, cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let b = &self.board;
        let epoch = b.epoch;
        let project = project_display(&b.project_path, &self.projects);
        let host = b.access.as_ref().map(|access| {
            let mut label = match (&access.binding, &self.api.remote) {
                (Some(host), _) => format!(
                    "Shared · {}",
                    self.board_machines(cx).name(&host.environment_id)
                ),
                (None, Some(_)) => format!("Hosted by {}", self.machine_name()),
                (None, None) => "Local".into(),
            };
            if !access.can_post {
                label.push_str(" · Read-only");
            }
            label
        });
        let mut row = h_flex().gap_1().child(
            Button::new("board-project-toggle")
                .aria_expanded(b.choosing)
                .flex_1()
                .min_w_0()
                .justify_start()
                .small()
                .ghost()
                .accessibility_label(format!(
                    "Change board project: {project} · {}",
                    host.as_deref().unwrap_or("Checking board")
                ))
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .child(format!("{} {project}", if b.choosing { "▾" } else { "▸" })),
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.board.close_inspection();
                    v.board.choosing = !v.board.choosing;
                    cx.notify();
                })),
        );
        if self.api.remote.is_none()
            && let Some(access) = &b.access
        {
            let action = if access.binding.is_some() {
                "Leave"
            } else {
                "Join"
            };
            row = row.child(
                Button::new("board-sharing")
                    .xsmall()
                    .label("Sharing")
                    .accessibility_label(format!("Sharing · {action} shared board for {project}"))
                    .disabled(!self.can_share_board())
                    .on_click(
                        cx.listener(move |v, _, w, cx| v.board_page(Page::Sharing, epoch, w, cx)),
                    ),
            );
        }
        let mut col = v_flex()
            .px_2()
            .pb_3()
            .gap_2()
            .child(row)
            .when_some(host, |col, host| {
                col.child(
                    div()
                        .px_2()
                        .text_xs()
                        .truncate()
                        .text_color(colors.muted)
                        .child(host),
                )
            });
        if self.sidebar.open {
            col = col
                .when_some(b.error.clone(), |c, e| c.child(note(colors.error, e)))
                .when_some(b.change_error(), |c, e| {
                    c.child(note(colors.error, e.clone()))
                })
                .when_some(b.notice(), |c, (_, msg)| {
                    c.child(note(colors.warning, msg.to_owned()))
                })
                .child(
                    h_flex().child(
                        Button::new("board-refresh")
                            .debug_selector(|| "board-drawer-refresh".into())
                            .ghost()
                            .xsmall()
                            .label("Refresh")
                            .disabled(
                                b.loading
                                    || b.choosing
                                    || b.changing_in(&b.project_path)
                                    || self.disconnected,
                            )
                            .on_click(
                                cx.listener(|v, _, _, cx| v.read_board(Page::List, None, cx)),
                            ),
                    ),
                );
        }
        let body = if b.choosing {
            self.render_project_chooser(false, cx)
        } else {
            self.render_topic_list(epoch, &project, cx)
        };
        ui::scroll_box("board-topics".into(), col.child(body))
    }

    pub(super) fn board_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        // The chooser lives in the sidebar. Hiding it must release the posting guard.
        if narrow_window(window) || self.sidebar.collapsed {
            self.board.choosing = false;
        }
        let editor = self.board_editor(window, cx);
        let epoch = self.board.epoch;
        let page = self.board.page;
        let loading = self.board.loading;
        let project_text = project_display(&self.board.project_path, &self.projects);
        let remote = self.api.remote.as_ref().map(|_| self.machine_name());
        let host_text = host_summary(
            self.board.access.as_ref(),
            remote.as_deref(),
            self.board_machines(cx),
            self.board.error.is_some() || self.disconnected,
            loading,
        );
        let changing = self.board.changing_in(&self.board.project_path);
        let notice = self.board.notice().map(|(err, msg)| (err, msg.to_owned()));

        let header_scroll = window
            .use_state(cx, |_, _| gpui::ScrollHandle::new())
            .read(cx)
            .clone();
        let header = v_flex()
            .id("board-header")
            .max_h(gpui::relative(0.44))
            .overflow_y_scroll()
            .track_scroll(&header_scroll)
            .flex_shrink_0()
            .w_full()
            .gap_1p5()
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Board"),
                            )
                            .when(page != Page::List, |row| {
                                row.child(
                                    Button::new("board-back")
                                        .ghost()
                                        .xsmall()
                                        .label("← All topics")
                                        .accessibility_label("Back to all board topics")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            v.board_page(Page::List, epoch, w, cx);
                                        })),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1p5()
                            .child(
                                Button::new("board-refresh")
                                    .ghost()
                                    .xsmall()
                                    .label(if loading { "Refreshing…" } else { "Refresh" })
                                    .disabled(changing || loading || self.disconnected)
                                    .on_click(cx.listener(|v, _, _, cx| v.refresh_board(cx))),
                            )
                            .child(
                                Button::new("board-close")
                                    .ghost()
                                    .xsmall()
                                    .label("Close")
                                    .on_click(cx.listener(|v, _, w, cx| v.close_board(w, cx))),
                            ),
                    ),
            )
            .when_some(host_text.as_ref(), |c, host| {
                c.child(note(colors.muted, format!("{project_text} · {host}")))
            })
            .when(self.disconnected, |c| {
                c.child(note(
                    colors.error,
                    "Disconnected from Spark. Board data may be stale and posting is disabled.",
                ))
            })
            .when_some(self.board.error.as_ref(), |c, err| {
                c.child(note(colors.error, err.clone()))
            })
            .when_some(self.board.change_error(), |c, msg| {
                c.child(note(colors.error, msg.clone()))
            })
            .when_some(notice, |c, (is_err, n)| {
                c.child(note(if is_err { colors.error } else { colors.warning }, n))
            });
        // Reveal keyboard focus without overlaying a scrollbar on Close.
        let header = gpui_base::ScrollBounce::new("board-header-focus", &header_scroll, header)
            .enabled(false)
            .scroll_wheel(false);

        let pinned_reply = if let Page::Topic(id) = page
            && let Some(thread) = self.board.visible_thread(id)
            && let Some(ed) = editor.as_ref()
        {
            Some(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .h_auto()
                    .max_h(gpui::relative(0.42))
                    .child(self.render_editor(
                        ed,
                        epoch,
                        Some(&thread.topic),
                        &project_text,
                        host_text.as_deref(),
                        cx,
                    ))
                    .overflow_y_scrollbar()
                    .id("board-reply-dock"),
            )
        } else {
            None
        };

        let body_id = match page {
            Page::List => "board-empty",
            Page::Sharing => "board-sharing-form",
            Page::New => "board-new",
            Page::Topic(_) => "board-thread",
        };
        let body = if changing {
            note(colors.muted, "Changing board membership…").into_any_element()
        } else {
            match page {
                Page::Sharing => self.render_sharing(epoch, cx),
                Page::List => note(
                    colors.muted,
                    "Choose a topic in the sidebar to read the discussion.",
                )
                .into_any_element(),
                Page::New => self.render_new_topic(
                    epoch,
                    &project_text,
                    host_text.as_deref(),
                    editor.as_ref(),
                    cx,
                ),
                Page::Topic(id) => self.render_topic_thread(id, cx),
            }
        };

        v_flex()
            .id("board-panel")
            .bg(colors.workspace)
            .text_color(colors.fg)
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .p_5()
            .gap_2p5()
            .child(header)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap_2p5()
                    .child(body)
                    .overflow_y_scrollbar()
                    .id(body_id),
            )
            .when_some(pinned_reply, |panel, reply_box| panel.child(reply_box))
            .into_any_element()
    }

    pub(super) fn render_project_chooser(&self, disabled: bool, cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let projects = order_projects(&self.projects);
        // Keep the 3px outer focus ring on this surface and inside the scroll area.
        let mut list = v_flex().bg(colors.workspace).p_1().gap_1p5();
        if projects.is_empty() {
            list = list.child(note(colors.muted, "No registered projects available."));
        }
        for project in projects {
            let mut heading = project_label(project).to_owned();
            if project.is_favorite {
                heading.push_str(" · Pinned");
            }
            if !project.folder_exists {
                heading.push_str(" · Missing folder");
            }
            let board = self.panel_is(Panel::Board);
            let selected = board && self.board.project_path == project.project_path;
            let path = project.project_path.clone();
            let registered = project.created_at.clone();
            let action = if board {
                "Select board project"
            } else {
                "New chat in"
            };
            let disabled = disabled || (!board && !project.folder_exists);
            let path_color = if selected {
                Theme::global(cx).button_primary_foreground
            } else {
                colors.muted
            };
            let a11y = format!("{action} {heading} ({path})");
            list = list.child(
                Button::new(SharedString::from(format!("board-proj:{path}")))
                    .small()
                    .w_full()
                    .h_auto()
                    .py_1p5()
                    .justify_start()
                    .when(board, |b| b.aria_selected(selected))
                    .when(!selected, |b| b.ghost())
                    .when(selected, |b| b.primary())
                    .disabled(disabled)
                    .accessibility_label(a11y)
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .whitespace_normal()
                                    .when(disabled, |d| d.text_color(colors.muted))
                                    .child(heading),
                            )
                            .child(note(path_color, path.clone())),
                    )
                    .on_click(cx.listener(move |v, event: &gpui::ClickEvent, w, cx| {
                        if board {
                            v.select_board_project(path.clone(), w, cx);
                        } else if event.click_count() == 1
                            && v.overview_visible()
                            && v.overview.choosing
                        {
                            v.overview.choosing = false;
                            v.new_chat(path.clone(), &registered, w, cx);
                        }
                    })),
            );
        }
        list.into_any_element()
    }

    fn render_sharing(&self, epoch: u64, cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let b = &self.board;
        let host = b.access.as_ref().and_then(|a| a.binding.as_ref());
        let leave = host.is_some();
        let path = &b.project_path;
        let confirmation = if let Some(host) = host {
            format!(
                "Leave board {} · {} · {} for {path}",
                self.board_machines(cx).name(&host.environment_id),
                host.environment_id,
                host.project_path
            )
        } else if let Some((link, project)) = b.selection(cx) {
            format!(
                "Join board {} · {} · {project} for {path}",
                machines::link_name(&link.label),
                link.environment_id
            )
        } else {
            format!("Join board for {path}")
        };
        let mut form = v_flex()
            .gap_2()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if leave {
                        "Leave shared board?"
                    } else {
                        "Join shared board"
                    }),
            )
            .child(note(
                colors.muted,
                if leave {
                    "Local topics will return. No posts move or get deleted."
                } else {
                    "Posts for this project will go to the host. Local topics stay here."
                },
            ))
            .child(note(
                colors.warning,
                "Switching boards disables follows. Recheck them before enabling them again.",
            ));
        let machine = b
            .selected_link()
            .filter(|_| !b.loading && b.error.is_none());
        if let Some(join) = b.join() {
            if b.loading {
                form = form.child(note(colors.muted, "Checking linked machines…"));
            } else if b.error.is_none() {
                if b.links.is_empty() {
                    form = form.child(note(
                        colors.muted,
                        "Link a machine in Settings > Machines first, then refresh.",
                    ));
                } else {
                    form = form.child(note(colors.muted, "Choose a host machine"));
                }
                for link in &b.links {
                    let selected = join.selected.as_ref() == Some(link);
                    let link = link.clone();
                    let label =
                        format!("{} · {} · {}", link.label, link.origin, link.environment_id);
                    form = form.child(
                        Button::new(SharedString::from(format!(
                            "board-link:{}",
                            link.environment_id
                        )))
                        .small()
                        .w_full()
                        .h_auto()
                        .py_2()
                        .justify_start()
                        .when(selected, |b| b.primary())
                        .aria_selected(selected)
                        .accessibility_label(format!("Select host {label}"))
                        .child(div().w_full().min_w_0().whitespace_normal().child(label))
                        .on_click(
                            cx.listener(move |v, _, w, cx| v.choose_link(&link, epoch, w, cx)),
                        ),
                    );
                }
            }
            let label = match machine {
                Some(link) => format!("Host project on {} · {}", link.label, link.environment_id),
                None => "Host project".into(),
            };
            form = form
                .child(note(colors.muted, label.clone()))
                .child(Input::new(&join.project).aria_label(format!("{label} · name, ID or path")));
        }
        if b.writing_in(&b.project_path) || self.schedule.saving_board_in(&b.project_path) {
            form = form.child(note(
                colors.muted,
                "Wait for the pending post or Board trigger save.",
            ));
        }
        form = form.child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("board-confirm-change")
                        .small()
                        .primary()
                        .label(if leave { "Leave board" } else { "Join board" })
                        .accessibility_label(confirmation)
                        .disabled(!self.sharing_ready(cx))
                        .on_click(
                            cx.listener(move |v, _, w, cx| v.change_membership(epoch, w, cx)),
                        ),
                )
                .child(
                    Button::new("board-cancel-change")
                        .small()
                        .ghost()
                        .label(if leave { "Stay" } else { "Cancel" })
                        .on_click(
                            cx.listener(move |v, _, w, cx| v.board_page(Page::List, epoch, w, cx)),
                        ),
                ),
        );
        if let Some(link) = machine {
            let label = b.inspection.label();
            form = form.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("board-show-projects")
                            .small()
                            .aria_expanded(b.inspection.expanded())
                            .label(label)
                            .accessibility_label(format!("{label} on {}", link.environment_id))
                            .disabled(!self.can_share_board())
                            .on_click(cx.listener(move |v, _, _, cx| v.toggle_projects(epoch, cx))),
                    )
                    .child(note(colors.muted, format!("Projects on {}", link.label))),
            );
            match &b.inspection {
                Inspection::Closed => {}
                Inspection::Loading => form = form.child(note(colors.muted, "Loading projects…")),
                Inspection::Failed(error) => form = form.child(note(colors.error, error.clone())),
                Inspection::Paths(paths) if paths.is_empty() => {
                    form = form.child(note(
                        colors.muted,
                        "No registered projects on this machine.",
                    ));
                }
                Inspection::Paths(paths) => {
                    form = form.child(note(colors.muted, "Choose a path to fill in Host project."));
                    for (index, path) in paths.iter().enumerate() {
                        let path = path.clone();
                        form = form.child(
                            Button::new(("board-host-project", index))
                                .small()
                                .w_full()
                                .h_auto()
                                .py_2()
                                .justify_start()
                                .accessibility_label(format!(
                                    "Use {path} on {}",
                                    link.environment_id
                                ))
                                .disabled(!self.can_share_board())
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .child(path.clone()),
                                )
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.use_project_path(epoch, &path, w, cx)
                                })),
                        );
                    }
                }
            }
        }
        form.into_any_element()
    }

    fn render_topic_list(&self, epoch: u64, project_text: &str, cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let loading = self.board.loading;
        let search_val = self.board.search.read(cx).value();
        let search_too_long = search_val.trim().chars().count() > MAX_SHORT_CHARS;
        let mut col = v_flex().gap_2();

        if self.board.access.is_some() {
            let show_clear = !search_val.is_empty() || !self.board.query.is_empty();
            col = col
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.board.search)
                                    .aria_label(format!("Search topics in {project_text}")),
                            ),
                        )
                        .child(
                            Button::new("board-search")
                                .small()
                                .label("Search")
                                .disabled(loading || self.disconnected || search_too_long)
                                .on_click(cx.listener(|v, _, _, cx| v.search_board(cx))),
                        )
                        .when(show_clear, |row| {
                            row.child(
                                Button::new("board-search-clear")
                                    .ghost()
                                    .small()
                                    .label("Clear")
                                    .disabled(loading || self.disconnected)
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.board.search.update(cx, |s, cx| s.set_value("", w, cx));
                                        v.search_board(cx);
                                    })),
                            )
                        }),
                )
                .when(search_too_long, |c| {
                    c.child(note(colors.error, "Search up to 160 characters."))
                });
        }

        let topics = self.board.topics.as_deref().unwrap_or_default();
        if topics.is_empty() {
            let message = if loading {
                "Loading topics…"
            } else if self.disconnected {
                "Disconnected — unable to confirm board topics."
            } else if self.board.topics.is_none() {
                if self.board.page == Page::Sharing {
                    "Topics not loaded. Go back to All topics to load them."
                } else {
                    "Topics not loaded. Use Refresh to try again."
                }
            } else if !self.board.query.is_empty() {
                "No matching topics."
            } else {
                "No topics yet."
            };
            col = col.child(note(colors.muted, message));
        } else {
            for topic in topics {
                col = col.child(render_topic_row(
                    topic,
                    epoch,
                    self.board.page == Page::Topic(topic.id),
                    self.board.visible_thread(topic.id),
                    self.board_machines(cx),
                    cx,
                ));
            }
            if self.board.more {
                col = col.child(
                    h_flex().child(
                        Button::new("board-older-topics")
                            .small()
                            .label(if loading {
                                "Loading…"
                            } else {
                                "Older topics"
                            })
                            .disabled(loading || self.disconnected)
                            .on_click(cx.listener(|v, _, _, cx| v.older_board(Page::List, cx))),
                    ),
                );
            }
        }
        col.into_any_element()
    }

    fn render_new_topic(
        &self,
        epoch: u64,
        project_text: &str,
        host_text: Option<&str>,
        editor: Option<&Editor>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let mut col = v_flex().gap_2().child(
            div()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .child("New topic"),
        );
        if let Some(ed) = editor {
            col = col.child(self.render_editor(ed, epoch, None, project_text, host_text, cx));
        } else {
            col = col.child(note(
                colors.muted,
                if self.board.loading {
                    "Checking board permissions…"
                } else {
                    "Posting is unavailable for this board right now."
                },
            ));
        }
        col.into_any_element()
    }

    fn render_topic_thread(&self, topic_id: u64, cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let loading = self.board.loading;
        let mut col = v_flex().gap_2p5();
        let Some(thread) = self.board.visible_thread(topic_id) else {
            return col
                .child(note(
                    colors.muted,
                    if loading {
                        "Loading messages…"
                    } else if self.disconnected {
                        "Disconnected — unable to load this topic."
                    } else {
                        "Could not load this topic. Use Refresh or go back to All topics."
                    },
                ))
                .into_any_element();
        };

        let author = display_author(&thread.topic.author, self.board_machines(cx));
        let topic = format!("Topic ID {} · {author}", thread.topic.id);
        let meta = format!("{topic} · {}", ui::relative_time(&thread.topic.created_at));
        col = col
            .child(
                v_flex()
                    .id("board-topic-post")
                    .role(Role::Group)
                    .aria_label(format!(
                        "{}. {topic} · {}. {}",
                        thread.topic.subject, thread.topic.created_at, thread.message
                    ))
                    .tab_index(0)
                    .focus_visible(|s| s.border_color(colors.accent))
                    .gap_1p5()
                    .p_3()
                    .rounded_xl()
                    .bg(colors.composer)
                    .border_1()
                    .border_color(colors.border)
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .whitespace_normal()
                            .child(thread.topic.subject.clone()),
                    )
                    .child(note(colors.muted, meta))
                    .child(
                        div()
                            .text_sm()
                            .whitespace_normal()
                            .child(thread.message.clone()),
                    )
                    .map(ui::group),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("Replies ({})", thread.topic.reply_count)),
            );

        if thread.has_more {
            col =
                col.child(
                    h_flex().child(
                        Button::new("board-earlier-replies")
                            .small()
                            .label(if loading {
                                "Loading…"
                            } else {
                                "Earlier replies"
                            })
                            .disabled(loading || self.disconnected)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.older_board(Page::Topic(topic_id), cx)
                            })),
                    ),
                );
        }

        for reply in &thread.replies {
            let author = display_author(&reply.author, self.board_machines(cx));
            let meta = format!("{author} · {}", ui::relative_time(&reply.created_at));
            col = col.child(
                v_flex()
                    .id(SharedString::from(format!("board-reply-{}", reply.id)))
                    .role(Role::Group)
                    .aria_label(format!(
                        "{author} · {}. {}",
                        reply.created_at, reply.message
                    ))
                    .tab_index(0)
                    .focus_visible(|s| s.border_color(colors.accent))
                    .gap_1()
                    .p_3()
                    .rounded_lg()
                    .bg(colors.composer)
                    .border_1()
                    .border_color(colors.divider)
                    .child(note(colors.muted, meta))
                    .child(
                        div()
                            .text_sm()
                            .whitespace_normal()
                            .child(reply.message.clone()),
                    )
                    .map(ui::group),
            );
        }

        col.into_any_element()
    }

    fn render_editor(
        &self,
        editor: &Editor,
        epoch: u64,
        reply_to: Option<&Topic>,
        project_text: &str,
        host_text: Option<&str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let posting = self.board.target_posting();
        let read_only = self.board.access.as_ref().is_some_and(|a| !a.can_post);
        let input_readonly = posting || read_only;
        let subject_text = editor
            .subject
            .as_ref()
            .map(|s| s.read(cx).value().to_string())
            .unwrap_or_default();
        let message_text = editor.message.read(cx).value();
        let subject_trimmed = subject_text.trim();
        let subject_bad = subject_trimmed.chars().count() > MAX_SHORT_CHARS
            || subject_trimmed.contains(['\r', '\n']);
        let body_too_large = message_text.trim().len() > MAX_BODY_BYTES;
        let blank =
            message_text.trim().is_empty() || (reply_to.is_none() && subject_trimmed.is_empty());
        let disabled = !self.board.can_post()
            || self.disconnected
            || self.removing_project(&self.board.project_path)
            || blank
            || subject_bad
            || body_too_large;
        let dest = format!("{project_text} · {}", host_text.unwrap_or_default());
        let target_desc = match reply_to {
            Some(t) => format!("reply to #{} “{}” in {}", t.id, t.subject, dest),
            None => format!("new topic in {}", dest),
        };

        let mut form = v_flex()
            .gap_1p5()
            .p_3()
            .rounded_xl()
            .bg(colors.composer)
            .border_1()
            .border_color(colors.border)
            .when(read_only, |f| {
                f.child(note(
                    colors.warning,
                    "This board is read-only. Your draft is preserved below.",
                ))
            })
            .when_some(reply_to, |f, topic| {
                f.child(
                    div()
                        .text_xs()
                        .text_color(colors.accent)
                        .truncate()
                        .child(format!("Replying to #{} “{}”", topic.id, topic.subject)),
                )
            });

        if let Some(subject) = &editor.subject {
            form = form
                .child(note(colors.muted, "Subject"))
                .child(
                    Input::new(subject)
                        .aria_label(format!("Subject for {target_desc}"))
                        .readonly(input_readonly),
                )
                .when(subject_bad, |f| {
                    f.child(note(
                        colors.error,
                        "Use a single line of at most 160 characters for the subject.",
                    ))
                });
        }

        form.when(reply_to.is_none(), |form| {
            form.child(note(colors.muted, "Message"))
        })
        .child(
            Textarea::new(&editor.message)
                .aria_label(format!("Message for {target_desc}"))
                .readonly(input_readonly),
        )
        .when(body_too_large, |f| {
            f.child(note(colors.error, "Use at most 16 KiB for your message."))
        })
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(note(colors.muted, "Enter inserts a new line."))
                .child(
                    Button::new(if reply_to.is_some() {
                        "board-post-reply"
                    } else {
                        "board-post-topic"
                    })
                    .primary()
                    .small()
                    .disabled(disabled)
                    .accessibility_label(format!("Post {target_desc}"))
                    .label(if posting {
                        "Posting…"
                    } else if reply_to.is_some() {
                        "Post reply"
                    } else {
                        "Post topic"
                    })
                    .on_click(cx.listener(move |v, _, _, cx| v.post_board(epoch, cx))),
                ),
        )
        .into_any_element()
    }
}

fn render_topic_row(
    topic: &Topic,
    epoch: u64,
    selected: bool,
    thread: Option<&board::Thread>,
    machines: &machines::Switcher,
    cx: &Context<Spark>,
) -> AnyElement {
    let id = topic.id;
    let replies = if topic.reply_count == 1 {
        "1 reply".to_owned()
    } else {
        format!("{} replies", topic.reply_count)
    };
    let meta = format!(
        "#{id} · {} · {replies}",
        display_author(&topic.author, machines)
    );
    Button::new(SharedString::from(format!("board-topic-{id}")))
        .ghost()
        .w_full()
        .h_auto()
        .px_3()
        .py_2()
        .aria_selected(selected)
        .tooltip(topic.updated_at.clone())
        .when(selected, |b| b.bg(ui::colors(cx).selected))
        .accessibility_label(format!(
            "Open topic #{id} {}: {meta} · Updated {}",
            topic.subject, topic.updated_at
        ))
        .on_click(cx.listener(move |v, _, w, cx| v.board_page(Page::Topic(id), epoch, w, cx)))
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_normal()
                        .child(topic.subject.clone()),
                )
                .when_some(thread, |c, t| {
                    c.child(
                        div()
                            .text_xs()
                            .text_color(ui::colors(cx).muted)
                            .truncate()
                            .child(t.message.lines().next().unwrap_or_default().to_owned()),
                    )
                })
                .child(note(ui::colors(cx).muted, meta))
                .child(note(
                    ui::colors(cx).muted,
                    ui::relative_time(&topic.updated_at),
                )),
        )
        .into_any_element()
}

pub(super) fn project_display(path: &str, projects: &[Project]) -> String {
    if path.is_empty() {
        return "Choose project".into();
    }
    match projects.iter().find(|p| p.project_path == path) {
        Some(p) if path.rsplit(['/', '\\']).next() != Some(project_label(p)) => {
            format!("{} ({path})", project_label(p))
        }
        None if !projects.is_empty() => format!("{path} (removed)"),
        _ => path.to_owned(),
    }
}

fn host_summary(
    access: Option<&Access>,
    remote: Option<&str>,
    machines: &machines::Switcher,
    stale: bool,
    refreshing: bool,
) -> Option<String> {
    let access = access?;
    let host = match &access.binding {
        Some(host) => format!(
            "Hosted by {} · {}",
            machines.name(&host.environment_id),
            host.project_path
        ),
        None => match remote {
            Some(name) => format!("Hosted by {name}"),
            None => "This machine".into(),
        },
    };
    if stale {
        return Some(format!("{host} (last known) · Posting paused"));
    }
    if refreshing {
        return Some(format!("{host} · Refreshing… · Posting paused"));
    }
    let perm = if !access.can_post {
        "Read-only"
    } else if access.binding.is_some() {
        "Host checks each post"
    } else {
        "Can post"
    };
    Some(format!("{host} · {perm}"))
}

fn display_author(author: &str, machines: &machines::Switcher) -> String {
    let (handle, machine) = author
        .rsplit_once('@')
        .map_or((author, None), |(h, id)| (h, Some(id)));
    let handle = if handle == "user" { "User" } else { handle };
    match machine {
        Some(id) => format!("{handle}@{}", machines.name(id)),
        None => handle.to_owned(),
    }
}

// Attention and graph metadata also use the shared list format.
pub(super) use crate::ui::relative_time as readable_utc;

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn a_paired_workspace_can_post_but_cannot_manage_board_membership(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let mut slot = None;
        let window = cx.open_window(size(px(1100.), px(780.)), |w, cx| {
            let link = serde_json::from_value(serde_json::json!({
                "environment_id": "pine", "label": "Studio", "origin": "https://studio.example",
                "created_at": "first", "link_revision": "revision"
            }))
            .unwrap();
            let api = Api::offline().workspace(&link, "db".into()).unwrap();
            let app = cx.new(|cx| Spark::new(api, w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.projects.push(Project {
                    project_path: "/Atlas".into(),
                    created_at: "first".into(),
                    ..Project::default()
                });
                v.open_board(w, cx);
                v.board.cancel_read();
                v.board.access = Some(Access {
                    board_key: "pine:/Atlas".into(),
                    binding: None,
                    can_post: true,
                });
            });
            slot = Some(app.clone());
            Root::new(app, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("Change board project: /Atlas · Hosted by Studio"));
        assert!(!tree.contains("Shared · Studio"));
        assert!(tree.contains("New board topic"));
        assert!(!tree.contains("Join shared board"));
        cx.simulate_resize(size(px(720.), px(700.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-alt-b");
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("Board topics drawer") && tree.contains("New board topic"));

        // Dismiss the composition, not the editor.
        let app = slot.unwrap();
        let subject = cx.update(|w, cx| {
            app.update(cx, |v, cx| {
                v.board_page(Page::New, v.board.epoch, w, cx);
                v.board_editor(w, cx).unwrap().subject.unwrap()
            })
        });
        cx.run_until_parked();
        cx.update(|w, cx| {
            subject.update(cx, |s, cx| {
                use gpui::EntityInputHandler as _;
                s.replace_and_mark_text_in_range(None, "漢", None, w, cx)
            })
        });
        assert!(subject.read_with(&cx, |s, _| s.is_composing()));
        for expected in [Page::New, Page::List] {
            cx.update(|w, cx| {
                assert!(w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx));
                app.update(cx, |v, _| {
                    assert_eq!(v.board.page, expected);
                    assert_eq!(v.sidebar.open, expected == Page::List);
                    v.board.cancel_read();
                });
                assert!(!subject.read(cx).is_composing());
                assert_eq!(subject.read(cx).value(), "漢");
            });
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn drawer_refresh_keeps_the_submitted_query(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let cx = cx.add_empty_window();
        cx.simulate_resize(size(px(720.), px(700.)));
        let app = cx.update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.projects.push(Project {
                    project_path: "/Atlas".into(),
                    ..Default::default()
                });
                v.open_board(w, cx);
                v.board.cancel_read();
                v.board.access = Some(Access {
                    board_key: "local:/Atlas".into(),
                    binding: None,
                    can_post: true,
                });
                v.board.query = "Trail".into();
                v.board
                    .search
                    .update(cx, |s, cx| s.set_value("Unsubmitted", w, cx));
            });
            w.replace_root(cx, |w, cx| Root::new(app.clone(), w, cx));
            app
        });
        cx.run_until_parked();
        let epoch = app.read_with(cx, |v, _| v.board.epoch);
        let pos = cx.debug_bounds("board-drawer-refresh").unwrap().center();
        cx.simulate_click(pos, Default::default());
        app.read_with(cx, |v, cx| {
            assert!(v.board.epoch > epoch);
            assert_eq!(v.board.query, "Trail");
            assert_eq!(v.board.search.read(cx).value(), "Unsubmitted");
        });
    }

    #[gpui::test]
    fn tab_reveals_scrolled_board_actions(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (tx, rx) = std::sync::mpsc::channel();
        let _sub = cx.update(|cx| {
            cx.observe_new::<gpui::ScrollHandle>(move |s, _, _| tx.send(s.clone()).unwrap())
        });
        let window = cx.open_window(size(px(650.), px(278.)), |w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                v.projects.push(Project {
                    project_path: "/Atlas".into(),
                    display_name: "Pine Forest trail map ".repeat(30),
                    ..Default::default()
                });
                v.open_board(w, cx);
                v.board.cancel_read();
                v.sidebar.open = false;
                v.board.access = Some(Access {
                    board_key: "local:/Atlas".into(),
                    binding: None,
                    can_post: true,
                });
            });
            Root::new(app, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let position = gpui::point(px(390.), px(104.));
        let header = rx
            .try_iter()
            .find(|s| s.bounds().contains(&position))
            .unwrap();

        // Scroll past Refresh and Close before each focus change.
        for key in ["tab", "tab", "shift-tab"] {
            cx.simulate_event(gpui::ScrollEvent {
                position,
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-340.))),
                ..Default::default()
            });
            assert_ne!(header.top_item(), 0, "actions must start hidden");
            cx.simulate_keystrokes(key);
            assert_eq!(header.top_item(), 0, "{key}");
        }
    }

    #[test]
    fn linked_board_defers_posting_permission_to_the_host() {
        let machines = machines::Switcher::default();
        let mut shared = Access {
            board_key: "pine:/maps".into(),
            binding: Some(board::Host {
                environment_id: "pine".into(),
                project_path: "/maps".into(),
            }),
            can_post: true,
        };
        assert_eq!(
            host_summary(Some(&shared), None, &machines, false, false).unwrap(),
            "Hosted by pine · /maps · Host checks each post"
        );
        shared.can_post = false;
        assert_eq!(
            host_summary(Some(&shared), None, &machines, false, false).unwrap(),
            "Hosted by pine · /maps · Read-only"
        );
    }

    #[test]
    fn formats_board_host_destination_and_duplicate_project_paths() {
        assert_eq!(project_display("/tmp/atlas-a", &[]), "/tmp/atlas-a");
        let projects = vec![
            Project {
                project_path: "/tmp/atlas-a".into(),
                display_name: "Trail Atlas".into(),
                ..Default::default()
            },
            Project {
                project_path: "/tmp/atlas-b".into(),
                display_name: "Trail Atlas".into(),
                ..Default::default()
            },
        ];
        assert_eq!(
            project_display("/tmp/atlas-a", &projects),
            "Trail Atlas (/tmp/atlas-a)"
        );
        assert_eq!(
            project_display("/tmp/atlas-b", &projects),
            "Trail Atlas (/tmp/atlas-b)"
        );
        assert_eq!(
            project_display("/tmp/gone", &projects),
            "/tmp/gone (removed)"
        );
        let machines = machines::Switcher::default();
        let local = Access {
            board_key: "east".into(),
            binding: None,
            can_post: true,
        };
        assert_eq!(
            host_summary(Some(&local), Some("east"), &machines, false, false).unwrap(),
            "Hosted by east · Can post"
        );
        assert_eq!(
            host_summary(Some(&local), None, &machines, false, false).unwrap(),
            "This machine · Can post"
        );
        assert_eq!(
            host_summary(Some(&local), None, &machines, false, true).unwrap(),
            "This machine · Refreshing… · Posting paused"
        );
        assert_eq!(
            host_summary(Some(&local), None, &machines, true, false).unwrap(),
            "This machine (last known) · Posting paused"
        );
        assert_eq!(display_author("user", &machines), "User");
        assert_eq!(display_author("quiet-pine", &machines), "quiet-pine");
        assert_eq!(
            display_author("quiet-pine@unknown", &machines),
            "quiet-pine@unknown"
        );
    }
}
