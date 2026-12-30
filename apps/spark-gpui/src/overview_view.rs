//! Shared native and Wasm local Overview landing view across projects.
//! Shows fresh-profile guidance, Needs you (active Inbox items plus read-only
//! trigger issues), Recent chats / Continue with safe previews, and Running now,
//! responsive down to 650×420.

use std::collections::HashSet;

use crate::attention::AttentionItem;
use crate::board_view::project_display;
use crate::ui::colored_note as note;
use gpui::{AnyElement, SharedString};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};

use super::*;

const NEEDS_YOU_LIMIT: usize = 3;

// Keep the component's layout, focus and gestures. Its stateful base exposes
// interactivity, but the component itself lacks the stateful action builder.
struct ChatButton(Button);

impl InteractiveElement for ChatButton {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.0.interactivity()
    }
}

impl StatefulInteractiveElement for ChatButton {}

fn open_chat(button: Button, id: &str, chat: &Chat, cx: &Context<Spark>) -> Button {
    let id = id.to_owned();
    let path = chat.project_path.clone();
    let open = std::rc::Rc::new(cx.listener(move |v, _: &(), w, cx| {
        v.overview_chat(id.clone(), path.clone(), w, cx);
    }));
    let accessible = open.clone();
    // The center of a clipped card can be outside the scroll area.
    ChatButton(button.on_click(move |_, w, cx| open(&(), w, cx)))
        .on_a11y_action(gpui::AccessibleAction::Click, move |_, w, cx| {
            accessible(&(), w, cx)
        })
        .0
}

impl Spark {
    pub(super) fn overview_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let write_disabled = !self.can_create();
        let status = self.overview_status();
        let all_attention = self.inbox.items.as_deref().unwrap_or_default();
        let active_attention: Vec<_> = self.inbox.active_items(&self.reads).collect();
        let snoozed_count = all_attention.len() - active_attention.len();
        let issues: Vec<_> = self
            .triggers
            .items
            .iter()
            .filter_map(|t| t.problem.map(|label| (t, label)))
            .collect();
        let fresh = status.is_none()
            && self.chats.is_empty()
            && all_attention.is_empty()
            && issues.is_empty()
            && self.triggers.invalid.is_empty();

        let groups = self.network().groups;
        let running = running_chats(&self.chats);
        let busy = !groups.is_empty() || !running.is_empty();
        let recent = recent_chats(&self.chats, &active_attention, self.active.as_deref(), busy);
        let home = self
            .projects
            .iter()
            .find(|p| p.is_default && p.folder_exists)
            .map(|p| (p.project_path.clone(), p.created_at.clone()));

        let needs =
            !active_attention.is_empty() || !issues.is_empty() || !self.triggers.invalid.is_empty();
        let wide = !narrow_window(window)
            && !self.overview.choosing
            && (busy || (needs && !recent.is_empty()));
        let width = px(if wide { 1152. } else { 760. });
        let scroll = window
            .use_state(cx, |_, _| gpui::ScrollHandle::new())
            .read(cx)
            .clone();
        let anchor = gpui::ScrollAnchor::for_handle(scroll.clone());
        let jump = anchor.clone();
        let header = v_flex()
            .flex_shrink_0()
            .w_full()
            .max_w(width)
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_24()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Overview"),
                            )
                            .child(note(
                                if status.is_some() {
                                    colors.warning
                                } else {
                                    colors.muted
                                },
                                status.unwrap_or("Across all projects"),
                            )),
                    )
                    .when(!running.is_empty() && !self.overview.choosing, |row| {
                        row.child(
                            Button::new("overview-jump")
                                .debug_selector(|| "overview-jump".into())
                                .xsmall()
                                .rounded_full()
                                .text_color(colors.accent)
                                .label(format!("{} running ↓", running.len()))
                                .on_click(move |_, w, cx| {
                                    jump.scroll_to(w, cx);
                                    w.on_next_frame(|w, _| w.refresh());
                                }),
                        )
                    })
                    .child(self.graph_button(false, cx))
                    .child(
                        Button::new("overview-refresh")
                            .ghost()
                            .xsmall()
                            .label("Refresh")
                            .on_click(cx.listener(|v, _, _, cx| v.refresh_overview(cx))),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .when_some(home, |row, (home_path, registered)| {
                        row.child(
                            Button::new("overview-new-home")
                                .primary()
                                .xsmall()
                                .label("New chat in Home")
                                .disabled(write_disabled)
                                .when(write_disabled, |b| b.text_color(colors.fg))
                                .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                                    if e.click_count() == 1 && v.overview_visible() {
                                        v.overview.choosing = false;
                                        v.new_chat(home_path.clone(), &registered, w, cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("overview-new-project-toggle")
                            .aria_expanded(self.overview.choosing)
                            .xsmall()
                            .ghost()
                            .label(if self.overview.choosing {
                                "▾ Choose project"
                            } else {
                                "▸ New chat in…"
                            })
                            .disabled(write_disabled)
                            .when(write_disabled, |b| b.text_color(colors.muted))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.picker_focus.focus(w, cx);
                                v.overview.choosing = !v.overview.choosing;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("overview-add-project")
                            .ghost()
                            .xsmall()
                            .label("Add project")
                            .disabled(write_disabled)
                            .when(write_disabled, |b| b.text_color(colors.muted))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.overview.choosing = false;
                                v.add_project(w, cx);
                            })),
                    ),
            );
        let mut body = v_flex().w_full().flex_shrink_0().gap_4();

        if self.overview.choosing {
            body = body
                .child("Start a new chat in")
                .child(self.render_project_chooser(write_disabled, cx));
        } else if fresh {
            body = body.child(
                v_flex()
                    .items_center()
                    .gap_2()
                    .p_4()
                    .child(gpui::img(self.icon.clone()).size_10())
                    .rounded_xl()
                    .bg(colors.composer)
                    .border_1()
                    .border_color(colors.border)
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("New to Spark?"),
                    )
                    .child(note(
                        colors.muted,
                        "Sign in to a provider and choose a model in Settings. Then start a chat in Home or add a project.",
                    ))
                    .child(Button::new("onboarding-settings").small().label("Open Settings")
                        .on_click(cx.listener(|v, _, w, cx| v.open_settings(w, cx)))),
            );
        } else {
            let mut left = v_flex()
                .debug_selector(|| "overview-left".into())
                .min_w_0()
                .gap_4()
                .child(self.render_needs_you(
                    &active_attention,
                    &issues,
                    snoozed_count,
                    status.is_some(),
                    cx,
                ));
            if let Some(error) = self.other_status() {
                left = left.child(note(colors.warning, error));
            }
            let mut right = v_flex().min_w_0().gap_4();
            if !groups.is_empty() {
                right = right.child(self.collaborations(&groups, cx));
            }
            if !recent.is_empty() {
                let section = self.render_chat_section("Recent chats", &recent, false, cx);
                if wide && busy {
                    left = left.child(section);
                } else {
                    right = right.child(section);
                }
            }
            if !running.is_empty() {
                right = right.child(
                    div()
                        .id("overview-running")
                        .debug_selector(|| "overview-running".into())
                        .anchor_scroll(Some(anchor))
                        .child(self.render_chat_section("Running now", &running, true, cx)),
                );
            }
            body = if wide {
                body.flex_row()
                    .items_start()
                    .child(left.flex_1().flex_grow(1.16))
                    .child(right.flex_1())
            } else {
                body.child(left).child(right)
            };
        }

        v_flex()
            .id("overview-panel")
            .bg(colors.workspace)
            .text_color(colors.fg)
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .items_center()
            .p_4()
            .gap_3()
            .child(header)
            .child(if self.overview.choosing {
                body.max_w(width)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .id("overview-choices")
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .w_full()
                    .max_w(width)
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("overview-cards")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .child(body),
                    )
                    .vertical_scrollbar(&scroll)
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_needs_you(
        &self,
        active: &[&AttentionItem],
        issues: &[(&triggers::Trigger, &str)],
        snoozed_count: usize,
        has_status: bool,

        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let invalid = self.triggers.invalid.len();
        let total = active.len() + issues.len() + usize::from(invalid > 0);
        let limit = if self.overview.expanded {
            total
        } else {
            NEEDS_YOU_LIMIT
        };
        let mut col = v_flex().gap_2().child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if total > 0 {
                    colors.warning
                } else {
                    colors.muted
                })
                .child(if total > 0 {
                    format!("Needs you ({total})")
                } else {
                    "Needs you".into()
                }),
        );

        if total == 0 {
            if !has_status {
                col = col.child(note(
                    colors.muted,
                    if snoozed_count > 0 {
                        format!(
                            "Nothing active is waiting on you · {snoozed_count} snoozed in Inbox."
                        )
                    } else {
                        "Nothing is waiting on you.".into()
                    },
                ));
            }
            return col.into_any_element();
        }

        for (ix, item) in active.iter().take(limit).enumerate() {
            let is_req = item.kind == "user_request";
            let title = item.display_title();
            let meta = item.metadata();
            let ask = item.ask().to_owned();
            let action = if is_req && self.api.remote.is_some() {
                "View in Inbox →"
            } else if is_req {
                "Reply in Inbox →"
            } else {
                "Answer in chat →"
            };
            let a11y = format!("{action} {title} · {meta} ({}) · {ask}", item.id);
            let open_item = (*item).clone();
            col = col.child(
                colors
                    .card_btn(format!("overview-need:{}", item.key(ix)), false)
                    .tooltip(item.updated_at.clone())
                    .accessibility_label(a11y)
                    .on_click(cx.listener(move |v, _, w, cx| v.overview_item(&open_item, w, cx)))
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .justify_between()
                                    .gap_2()
                                    .child(note(
                                        if is_req {
                                            colors.accent
                                        } else {
                                            colors.warning
                                        },
                                        title,
                                    ))
                                    .child(note(colors.accent, action)),
                            )
                            .child(div().text_sm().whitespace_normal().child(ask))
                            .when(!meta.is_empty(), |c| c.child(note(colors.muted, meta))),
                    ),
            );
        }

        if invalid > 0 && active.len() < limit {
            let label =
                format!("Invalid or unreadable trigger definitions ({invalid}) · Inspect →");
            col = col.child(
                colors
                    .card_btn("overview-invalid".into(), false)
                    .accessibility_label(label.clone())
                    .child(note(colors.warning, label))
                    .on_click(cx.listener(|v, _, w, cx| v.open_triggers(None, w, cx))),
            );
        }
        for (issue, problem) in issues
            .iter()
            .take(limit.saturating_sub(active.len() + usize::from(invalid > 0)))
        {
            let key = issue.key.clone();
            let project = project_display(&key.0, &self.projects);
            let label = format!("Trigger · {problem} · Inspect →");
            let meta = format!("{project} · {}", key.1);
            col = col.child(
                colors
                    .card_btn(format!("overview-trigger:{}:{}", key.0, key.1), false)
                    .accessibility_label(format!("{label} · {} · {meta}", issue.title))
                    .on_click(
                        cx.listener(move |v, _, w, cx| v.open_triggers(Some(key.clone()), w, cx)),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_1()
                            .child(note(colors.error, label))
                            .child(
                                div()
                                    .text_sm()
                                    .whitespace_normal()
                                    .child(issue.title.clone()),
                            )
                            .child(note(colors.muted, meta)),
                    ),
            );
        }

        if total > NEEDS_YOU_LIMIT {
            let expanded = self.overview.expanded;
            col = col.child(
                h_flex().child(
                    Button::new("overview-needs-more")
                        .ghost()
                        .xsmall()
                        .aria_expanded(expanded)
                        .label(if expanded {
                            "Show fewer".into()
                        } else {
                            format!("Show {} more", total - NEEDS_YOU_LIMIT)
                        })
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.overview.expanded = !v.overview.expanded;
                            cx.notify();
                        })),
                ),
            );
        }

        if !has_status && snoozed_count > 0 {
            col = col.child(note(
                colors.muted,
                format!("{snoozed_count} snoozed in Inbox."),
            ));
        }
        col.into_any_element()
    }

    fn collaborations(&self, groups: &[graph::Group], cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let mut col = v_flex().gap_2().child(note(
            colors.accent,
            format!("Collaborations ({})", groups.len()),
        ));
        let disabled = self.disconnected || !self.overview.summaries;
        for g in groups.iter().take(if self.graph.all_groups {
            groups.len()
        } else {
            4
        }) {
            let lead = self.agent(g.lead);
            let members = &g.detail.members;
            let machines: HashSet<_> = members
                .iter()
                .map(|id| id.split_once('\x1f').map(|(env, _)| env))
                .collect();
            let paths: HashSet<_> = members
                .iter()
                .map(|id| &self.agent(id).project_path)
                .collect();
            let location = if machines.len() > 1 {
                format!("{} machines", machines.len())
            } else if paths.len() == 1 {
                project_display(&lead.project_path, &self.projects)
            } else {
                format!("{} projects", paths.len())
            };
            let mut counts = vec![location, format!("{} conversations", members.len())];
            if g.working > 0 {
                counts.push(format!("{} working", g.working));
            }
            let n = g.detail.requests.len();
            if n > 0 {
                counts.push(format!("{n} open request{}", if n == 1 { "" } else { "s" }));
            }
            if g.attention > 0 {
                counts.push(format!("{} waiting on you", g.attention));
            }
            let updated = format!("{}Z", g.updated);
            counts.push(ui::relative_time(&updated));
            let summary = counts.join(" · ");
            let expanded = self.graph.expanded.as_deref() == Some(g.lead);
            let title = format!("{} · @{}", lead.title, lead.handle);
            let id = g.lead.to_owned();
            let focus = (id.clone(), lead.project_path.clone());
            col = col.child(
                h_flex()
                    .gap_1()
                    .child(
                        colors
                            .card_btn(format!("group:{id}"), false)
                            .flex_1()
                            .min_w_0()
                            .aria_expanded(expanded)
                            .tooltip(updated)
                            .accessibility_label(format!("{title} · {summary}"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.graph.expanded = (!expanded).then(|| id.clone());
                                cx.notify();
                            }))
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_1()
                                    .child(div().text_sm().whitespace_normal().child(format!(
                                        "{} {title}",
                                        if expanded { "▾" } else { "▸" }
                                    )))
                                    .child(note(colors.muted, summary)),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("group-graph:{}", g.lead)))
                            .xsmall()
                            .ghost()
                            .label("View graph")
                            .accessibility_label(format!("Agent graph for {title} · {}", focus.1))
                            .disabled(disabled)
                            .when(disabled, |b| b.text_color(colors.muted))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_graph(Some(focus.clone()), w, cx)
                            })),
                    ),
            );
            if expanded {
                for r in &g.detail.requests {
                    col = col.child(note(
                        colors.warning,
                        format!(
                            "@{} → @{} · {}",
                            self.agent(&r.requester).handle,
                            self.agent(&r.assignee).handle,
                            r.message
                        ),
                    ));
                }
                for &id in members {
                    let chat = self.agent(id);
                    let disabled = disabled || chat.project_path.is_empty();
                    let label = format!(
                        "{} · @{} · {}",
                        chat.title,
                        chat.handle,
                        self.agent_state(id)
                    );
                    let path = &chat.project_path;
                    col = col.child(
                        Button::new(SharedString::from(format!("group-chat:{id}")))
                            .ghost()
                            .w_full()
                            .h_auto()
                            .accessibility_label(format!("Open {label} · {path}"))
                            .disabled(disabled)
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .child(note(
                                        if disabled {
                                            colors.muted
                                        } else {
                                            colors.accent
                                        },
                                        label,
                                    ))
                                    .child(note(colors.muted, path.clone())),
                            )
                            .when(!disabled, |b| open_chat(b, id, chat, cx)),
                    );
                }
            }
        }
        if groups.len() > 4 {
            col = col.child(
                Button::new("all-groups")
                    .ghost()
                    .xsmall()
                    .aria_expanded(self.graph.all_groups)
                    .label(if self.graph.all_groups {
                        "Show fewer".to_owned()
                    } else {
                        format!("Show {} more", groups.len() - 4)
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.graph.all_groups = !v.graph.all_groups;
                        cx.notify();
                    })),
            );
        }
        col.into_any_element()
    }

    fn render_chat_section(
        &self,
        title: &'static str,
        chats: &[(&str, &Chat)],
        is_running: bool,

        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let mut col = v_flex().gap_2().child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if is_running {
                    colors.accent
                } else {
                    colors.muted
                })
                .child(format!("{title} ({})", chats.len())),
        );

        for &(id, chat) in chats {
            let project = project_display(&chat.project_path, &self.projects);
            let ts = ui::relative_time(&chat.updated_at);
            let preview = (!is_running).then(|| chat_preview(chat)).flatten();
            let mut meta_parts = Vec::new();
            if !chat.handle.is_empty() {
                meta_parts.push(format!("@{}", chat.handle));
            }
            if !project.is_empty() {
                meta_parts.push(project);
            }
            if chat.metadata.inbox_paused {
                meta_parts.push("Inbox paused".into());
            }
            if !ts.is_empty() {
                meta_parts.push(ts);
            }
            let meta = meta_parts.join(" · ");
            let action = if is_running {
                "Open →"
            } else {
                "Continue →"
            };

            col = col.child(
                colors
                    .card_btn(
                        format!(
                            "overview-{}:{id}",
                            if is_running { "run" } else { "recent" }
                        ),
                        false,
                    )
                    .tooltip(chat.updated_at.clone())
                    .accessibility_label(format!("{action} {} · {meta}", chat.title))
                    .map(|b| open_chat(b, id, chat, cx))
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .whitespace_normal()
                                            .child(chat.title.clone()),
                                    )
                                    .child(note(colors.accent, action)),
                            )
                            .when_some(preview, |c, text| c.child(note(colors.muted, text)))
                            .when(!meta.is_empty(), |c| c.child(note(colors.muted, meta))),
                    ),
            );
        }
        col.into_any_element()
    }
}

fn time_key(raw: &str) -> &str {
    raw.strip_suffix('Z').unwrap_or(raw)
}

fn running_chats(chats: &HashMap<String, Chat>) -> Vec<(&str, &Chat)> {
    let mut list: Vec<(&str, &Chat)> = chats
        .iter()
        .filter(|(_, c)| c.running && !c.needs_attention)
        .map(|(id, c)| (id.as_str(), c))
        .collect();
    sort_chats(&mut list);
    list
}

fn sort_chats(list: &mut [(&str, &Chat)]) {
    list.sort_by(|a, b| chat_order(*a, *b));
}

pub(super) fn chat_order((aid, a): (&str, &Chat), (bid, b): (&str, &Chat)) -> std::cmp::Ordering {
    time_key(&b.updated_at)
        .cmp(time_key(&a.updated_at))
        .then_with(|| aid.cmp(bid))
}

fn recent_chats<'a>(
    chats: &'a HashMap<String, Chat>,
    active_attention: &[&AttentionItem],
    selected_id: Option<&str>,
    has_running: bool,
) -> Vec<(&'a str, &'a Chat)> {
    let waiting: HashSet<&str> = active_attention
        .iter()
        .filter_map(|item| item.conversation_id.as_deref())
        .collect();
    let mut available: Vec<(&str, &Chat)> = chats
        .iter()
        .filter(|(id, c)| !c.running && !waiting.contains(id.as_str()))
        .map(|(id, c)| (id.as_str(), c))
        .collect();
    sort_chats(&mut available);
    if let Some(i) = available
        .iter()
        .position(|(id, _)| Some(*id) == selected_id)
        && i > 1
    {
        available[1..=i].rotate_right(1);
    }
    available.truncate(if has_running { 2 } else { 3 });
    available
}

pub(super) fn chat_preview(chat: &Chat) -> Option<String> {
    let text = chat.preview.trim();
    if text.is_empty() {
        return None;
    }
    if chat.preview_role.as_deref() != Some("user") {
        return Some(text.to_owned());
    }
    if is_inbox_delivery_preview(text) {
        return Some("Inbox delivery".into());
    }
    Some(format!("You · {text}"))
}

fn is_inbox_delivery_preview(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("[Inbox: ") else {
        return false;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && (rest[digits..].starts_with(" event delivered asynchronously")
            || rest[digits..].starts_with(" events delivered asynchronously"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_chat(id: &str, updated_at: &str, running: bool, needs_attention: bool) -> (String, Chat) {
        (
            id.into(),
            Chat {
                title: format!("Chat {id}"),
                handle: format!("{id}-handle"),
                project_path: "/tmp/atlas".into(),
                updated_at: updated_at.into(),
                running,
                needs_attention,
                ..Default::default()
            },
        )
    }

    #[gpui::test]
    fn overview_columns_and_jump_follow_the_viewport_and_activity(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let cx = cx.add_empty_window();
        let app = cx.update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, _| {
                v.live = None;
                v.chats = (0..9)
                    .map(|i| mk_chat(&i.to_string(), "2026-01-01T12:00:00Z", i > 1, false))
                    .collect();
            });
            w.replace_root(cx, |w, cx| Root::new(app.clone(), w, cx));
            app
        });
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(1024.), px(450.)));
        cx.run_until_parked();
        let left = cx.debug_bounds("overview-left").unwrap();
        let running = cx.debug_bounds("overview-running").unwrap();
        assert!(running.left() > left.right() && left.size.width > running.size.width);
        cx.simulate_resize(size(px(1023.), px(450.)));
        cx.run_until_parked();
        let left = cx.debug_bounds("overview-left").unwrap();
        let running = cx.debug_bounds("overview-running").unwrap();
        assert!(running.top() > left.bottom());
        let jump = cx.debug_bounds("overview-jump").unwrap().center();
        cx.simulate_click(jump, Default::default());
        cx.update(|w, cx| w.simulate_next_frame(cx));
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("overview-running").unwrap().top(),
            left.top()
        );

        app.update(cx, |v, cx| {
            v.chats.retain(|_, c| !c.running);
            cx.notify();
        });
        cx.simulate_resize(size(px(1500.), px(780.)));
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("overview-left").unwrap().size.width,
            px(760.)
        );
        assert!(cx.debug_bounds("overview-jump").is_none());
    }

    #[test]
    fn chat_preview_redacts_inbox_delivery_payloads_and_labels_user_text() {
        let mut chat = Chat {
            preview_role: Some("user".into()),
            preview: "[Inbox: 2 events delivered asynchronously (peer message). Private peer text]"
                .into(),
            ..Default::default()
        };
        assert_eq!(chat_preview(&chat).as_deref(), Some("Inbox delivery"));

        chat.preview = "[Inbox: 1 event delivered asynchronously]".into();
        assert_eq!(chat_preview(&chat).as_deref(), Some("Inbox delivery"));

        chat.preview = "Check the trail map".into();
        assert_eq!(
            chat_preview(&chat).as_deref(),
            Some("You · Check the trail map")
        );

        chat.preview_role = Some("assistant".into());
        assert_eq!(chat_preview(&chat).as_deref(), Some("Check the trail map"));

        chat.preview = "   ".into();
        assert_eq!(chat_preview(&chat), None);
    }

    #[test]
    fn recent_and_running_sorting_excludes_waiting_and_retains_active_chat() {
        let chats = HashMap::from([
            mk_chat("c-run", "2026-01-31T10:05:00Z", true, false),
            mk_chat("c-run-wait", "2026-01-31T10:06:00Z", true, true),
            mk_chat("c-newest", "2026-01-31T10:04:00.500Z", false, false),
            mk_chat("c-mid", "2026-01-31T10:04:00Z", false, false),
            mk_chat("c-selected", "2026-01-31T09:00:00Z", false, false),
            mk_chat("c-waiting", "2026-01-31T10:07:00Z", false, false),
        ]);
        let waiting = AttentionItem {
            kind: "user_request".into(),
            id: "req-1".into(),
            title: Some("quiet-pine".into()),
            question: Some("Approve?".into()),
            project_path: "/tmp/atlas".into(),
            conversation_id: Some("c-waiting".into()),
            conversation_handle: Some("quiet-pine".into()),
            updated_at: "2026-01-31T10:07:00Z".into(),
        };

        let running = running_chats(&chats);
        assert_eq!(
            running.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec!["c-run"]
        );

        let recent_busy = recent_chats(&chats, &[&waiting], Some("c-selected"), true);
        assert_eq!(
            recent_busy.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec!["c-newest", "c-selected"]
        );

        let recent_idle = recent_chats(&chats, &[&waiting], Some("c-selected"), false);
        assert_eq!(
            recent_idle.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec!["c-newest", "c-selected", "c-mid"]
        );
    }
}
