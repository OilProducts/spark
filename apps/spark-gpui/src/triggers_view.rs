//! Shared trigger list, details and schedule navigation.
use crate::board_view::project_display;
use crate::graph_view::{ACCENT, BORDER, MUTED, SURFACE, WARNING, card_btn, chat_full, note};
use crate::triggers::{Invalid, Trigger};
use gpui::{AnyElement, Role, SharedString};
use gpui_base::A11yDisabledExt as _;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};

use super::*;

pub(super) fn heading(title: impl Into<SharedString>, color: u32) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(title.into())
}

pub(super) fn card() -> gpui::Div {
    v_flex()
        .w_full()
        .gap_1p5()
        .p_3()
        .rounded_xl()
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(BORDER))
}

// Plain text below the fold must also be reachable without a pointer.
pub(super) fn section(title: &'static str, lines: Vec<String>) -> impl IntoElement {
    card()
        .id(title)
        .role(Role::Group)
        .aria_label(format!("{title} · {}", lines.join(" · ")))
        .tab_index(0)
        .focus_visible(|s| s.border_color(rgb(ACCENT)))
        .child(heading(title, MUTED))
        .children(lines.into_iter().map(|line| note(MUTED, line)))
        // Use the same control root as GPUI buttons to reveal Tab focus in the scroll area.
        .a11y_disabled(false)
}

fn status_badge(t: &Trigger) -> (u32, &'static str) {
    if let Some(problem) = t.problem {
        (WARNING, problem)
    } else if t.enabled {
        (ACCENT, "Enabled")
    } else {
        (MUTED, "Disabled")
    }
}

fn trigger_timing(t: &Trigger) -> Option<String> {
    let next = t.next.as_ref().map(|v| format!("Next: {v}"));
    let last = t.last.as_ref().map(|v| format!("Last: {v}"));
    match (next, last) {
        (Some(a), Some(b)) => Some(format!("{a} · {b}")),
        (a, b) => a.or(b),
    }
}

fn title(t: &Trigger) -> impl IntoElement {
    let (color, badge) = status_badge(t);
    h_flex()
        .flex_wrap()
        .justify_between()
        .gap_2()
        .child(
            div()
                .min_w_0()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_normal()
                .child(t.title.clone()),
        )
        .child(note(color, badge))
}

fn row_meta(t: &Trigger, projects: &[Project]) -> String {
    format!(
        "{} · {} · ID: {}",
        project_display(&t.key.0, projects),
        t.source,
        t.key.1
    )
}

fn row_a11y(t: &Trigger, projects: &[Project]) -> String {
    let (_, badge) = status_badge(t);
    let kind = if t.protected { "System" } else { "Custom" };
    format!(
        "Inspect trigger {} · {kind} · {badge} · {}",
        t.title,
        row_meta(t, projects)
    )
}

fn invalid_label(inv: &Invalid, projects: &[Project]) -> String {
    let project = project_display(&inv.project_path, projects);
    match inv
        .trigger_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => format!("{id} in {project} (invalid or unreadable definition)"),
        None => format!("Check project folder and trigger files in {project}"),
    }
}

fn refresh_a11y(status: Option<&str>, invalid: &[Invalid], projects: &[Project]) -> String {
    let mut label = "Refresh triggers".to_owned();
    if let Some(status) = status {
        label.push_str(&format!(" · {status}"));
    }
    for i in invalid {
        label.push_str(&format!(" · {}", invalid_label(i, projects)));
    }
    label
}

impl Spark {
    pub(super) fn triggers_panel(&self, cx: &Context<Self>) -> AnyElement {
        let status = self.triggers_status();
        use schedule::{Action, Page};
        use trigger_editor::on_action;
        let page = self.schedule.page;
        let editing = page != Page::Inspector;
        let epoch = self.schedule.epoch;
        let nav_disabled = self.sending || self.action_pending || self.schedule.busy;
        let has_selected = self.triggers.selected.is_some();
        let back = match (&self.triggers.selected, self.triggers.current()) {
            (_, Some(t)) => format!(
                "Back to all triggers · {} · {} · {}",
                t.title,
                status_badge(t).1,
                row_meta(t, &self.projects)
            ),
            (Some((path, id)), None) => {
                format!("Back to all triggers · Trigger unavailable · {path} · {id}")
            }
            _ => String::new(),
        };
        let mut header = h_flex()
            .flex_wrap()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Triggers"));
        if editing {
            header = header.child(
                Button::new("schedule-back")
                    .ghost()
                    .xsmall()
                    .label("← Back")
                    .disabled(nav_disabled)
                    .on_click(on_action(epoch, Action::Back, cx)),
            );
        } else if has_selected {
            header = header.child(
                Button::new("triggers-back")
                    .ghost()
                    .xsmall()
                    .label("← All triggers")
                    .accessibility_label(back)
                    .disabled(nav_disabled)
                    .on_click(cx.listener(|v, _, w, cx| v.open_triggers(None, w, cx))),
            );
        }
        if !editing
            && (!has_selected
                || self
                    .triggers
                    .current()
                    .is_some_and(|t| t.schedule.is_some()))
        {
            header = header.child(
                Button::new("schedule-open")
                    .xsmall()
                    .label(if has_selected { "Edit" } else { "New schedule" })
                    .disabled(nav_disabled || status.is_some())
                    .on_click(on_action(
                        epoch,
                        if has_selected {
                            Action::Edit
                        } else {
                            Action::New
                        },
                        cx,
                    )),
            );
        }
        if !editing && !has_selected {
            header = header.child(
                Button::new("new-board-reply")
                    .xsmall()
                    .label("New Board reply trigger")
                    .accessibility_label("New Board reply trigger")
                    .disabled(nav_disabled || status.is_some())
                    .on_click(on_action(epoch, Action::NewBoard, cx)),
            );
        }
        let notice = if self.schedule.busy {
            Some("Checking and saving…")
        } else {
            self.schedule.notice
        };
        let blocker = self
            .schedule_block()
            .filter(|msg| !self.schedule.busy && status.is_none() && Some(*msg) != notice);
        let mut summary = refresh_a11y(status, &self.triggers.invalid, &self.projects);
        for msg in notice.into_iter().chain(blocker) {
            summary.push_str(" · ");
            summary.push_str(msg);
        }
        let refresh = Button::new("triggers-refresh")
            .ghost()
            .xsmall()
            .label("Refresh")
            .accessibility_label(summary)
            .disabled(nav_disabled)
            .on_click(cx.listener(|v, _, w, cx| {
                v.picker_focus.focus(w, cx);
                if v.schedule.notice == Some(schedule::CHECK_FAILED) {
                    v.schedule.notice = None;
                }
                v.refresh_triggers(cx);
            }));
        let close = Button::new("triggers-close")
            .ghost()
            .xsmall()
            .label("Close")
            .accessibility_label("Close triggers")
            .on_click(cx.listener(|v, _, w, cx| v.close_triggers(w, cx)));
        let header = h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .justify_between()
            .gap_1()
            .child(header)
            .child(h_flex().gap_1().child(refresh).child(close));
        let body = if editing {
            self.trigger_editor_panel(cx)
        } else {
            match &self.triggers.selected {
                Some(key) => self.render_trigger_detail(key, status, nav_disabled, cx),
                None => self.render_trigger_list(status, nav_disabled, cx),
            }
        };
        v_flex()
            .id("triggers-panel")
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            .on_key_down(cx.listener(|v, event: &gpui::KeyDownEvent, w, cx| {
                if event.keystroke.key == "escape" {
                    if v.schedule.page != Page::Inspector {
                        v.schedule_action(v.schedule.epoch, Action::Back, w, cx);
                    } else if v.triggers.selected.is_some() {
                        v.open_triggers(None, w, cx);
                    } else {
                        v.close_triggers(w, cx);
                    }
                }
            }))
            .child(header)
            .when_some(notice, |c, msg| c.child(note(WARNING, msg)))
            .when_some(blocker, |c, msg| c.child(note(WARNING, msg)))
            .when_some(status, |c, msg| c.child(note(WARNING, msg)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(body)
                    .overflow_y_scrollbar()
                    .id(match page {
                        Page::Form => "schedule-form",
                        Page::Chats => "schedule-chats",
                        Page::Projects => "schedule-projects",
                        Page::Confirm => "schedule-confirm",
                        Page::Inspector if has_selected => "triggers-detail-scroll",
                        Page::Inspector => "triggers-list-scroll",
                    }),
            )
            .into_any_element()
    }

    fn render_trigger_list(
        &self,
        status: Option<&'static str>,
        nav_disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut col = v_flex().w_full().gap_3();

        if !self.triggers.invalid.is_empty() {
            let mut box_ = card()
                .border_color(rgb(WARNING))
                .child(heading("Some triggers couldn't be loaded", WARNING));
            for inv in &self.triggers.invalid {
                box_ = box_.child(note(MUTED, invalid_label(inv, &self.projects)));
            }
            col = col.child(box_);
        }

        if self.triggers.items.is_empty() {
            if status.is_none() && self.triggers.invalid.is_empty() {
                col = col.child(card().child(note(MUTED, "No triggers yet.")));
            }
            return col.into_any_element();
        }

        let (system, custom): (Vec<_>, Vec<_>) =
            self.triggers.items.iter().partition(|t| t.protected);
        let grouped = !system.is_empty();
        for (kind, rows) in [("Custom", custom), ("System", system)] {
            if rows.is_empty() {
                continue;
            }
            let mut group = v_flex().w_full().gap_1p5();
            if grouped {
                group = group.child(heading(format!("{kind} ({})", rows.len()), MUTED));
            }
            for t in rows {
                let key = t.key.clone();
                let info = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_0p5()
                    .child(title(t))
                    .child(note(MUTED, row_meta(t, &self.projects)))
                    .when_some(trigger_timing(t), |c, text| c.child(note(MUTED, text)));
                group =
                    group.child(
                        card_btn(format!("trigger-row:{}:{}", key.0, key.1), false)
                            .p_2p5()
                            .disabled(nav_disabled)
                            .accessibility_label(row_a11y(t, &self.projects))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_triggers(Some(key.clone()), w, cx)
                            }))
                            .child(info),
                    );
            }
            col = col.child(group);
        }
        col.into_any_element()
    }

    fn render_trigger_detail(
        &self,
        selected_key: &(String, String),
        status: Option<&'static str>,
        nav_disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(t) = self.triggers.current() else {
            return card()
                .border_color(rgb(WARNING))
                .child(heading("Trigger unavailable", WARNING))
                .child(note(
                    MUTED,
                    format!(
                        "ID {} in {} is no longer available or could not be loaded.",
                        selected_key.1,
                        project_display(&selected_key.0, &self.projects)
                    ),
                ))
                .into_any_element();
        };

        let kind = if t.protected {
            "System trigger"
        } else {
            "Custom trigger"
        };
        let kind = if t.problem.is_some() {
            format!(
                "{kind} · {}",
                if t.enabled { "Enabled" } else { "Disabled" }
            )
        } else {
            kind.to_owned()
        };
        let project = project_display(&t.key.0, &self.projects);
        let open_disabled = nav_disabled || status.is_some();

        let target_card = if let Some(chat_id) = self.trigger_chat(t) {
            // Keep the destination inside the focus bounds when tabbing back from history.
            let full = chat_full(chat_id, &self.chats, &self.projects);
            let (open_key, open_id) = (t.key.clone(), chat_id.to_owned());
            card_btn(format!("trigger-open:{chat_id}"), false)
                .accessibility_label(format!(
                    "Open target chat {full} for trigger {} ({} · {project})",
                    t.title, t.key.1
                ))
                .disabled(open_disabled)
                .on_click(cx.listener(move |v, event: &gpui::ClickEvent, w, cx| {
                    if event.click_count() == 1 {
                        v.open_trigger_chat(open_key.clone(), open_id.clone(), w, cx);
                    }
                }))
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .child(heading("Target chat", MUTED))
                        .child(note(ACCENT, full))
                        .child(div().text_sm().child("Open chat →")),
                )
                .into_any_element()
        } else {
            let reason = if t.destination.is_some() {
                "Unavailable locally."
            } else {
                "Not bound to a local chat."
            };
            section("Target chat", vec![reason.into()]).into_any_element()
        };

        let summary_card = card()
            .child(title(t))
            .child(note(MUTED, kind))
            .child(note(MUTED, format!("Project: {project}")))
            .child(note(MUTED, format!("ID: {}", t.key.1)))
            .child(note(MUTED, format!("Source: {}", t.source)));

        let status_card = section(
            "Status",
            vec![
                format!("Last triggered: {}", t.last.as_deref().unwrap_or("Never")),
                format!(
                    "Next run: {}",
                    if t.enabled && t.schedule.as_ref().is_some_and(|d| d.board) {
                        "On new replies"
                    } else {
                        t.next.as_deref().unwrap_or("None scheduled")
                    }
                ),
                format!("Last result: {}", t.result.unwrap_or("Never")),
            ],
        );
        let history = if t.history.is_empty() {
            vec!["No trigger history yet.".into()]
        } else {
            t.history
                .iter()
                .map(|(ts, outcome)| format!("{outcome} · {ts}"))
                .collect()
        };

        v_flex()
            .w_full()
            .gap_2p5()
            .child(summary_card)
            .child(target_card)
            .child(status_card)
            .child(section("Recent history", history))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_trigger(path: &str, id: &str, title: &str, protected: bool) -> Trigger {
        Trigger {
            key: (path.into(), id.into()),
            title: title.into(),
            enabled: true,
            protected,
            source: "Every 5 minutes".into(),
            problem: None,
            last: Some("2026-12-27 00:10:00 UTC".into()),
            next: Some("2026-12-27 00:15:00 UTC".into()),
            result: Some("Succeeded"),
            history: vec![("2026-12-27 00:10:00 UTC".into(), "Succeeded")],
            schedule: None,
            destination: Some("chat-1".into()),
        }
    }

    #[test]
    fn row_labels_disambiguate_same_id_across_projects() {
        let projects = vec![
            Project {
                project_path: "/tmp/atlas-east".into(),
                display_name: "Trail Atlas".into(),
                ..Default::default()
            },
            Project {
                project_path: "/tmp/atlas-west".into(),
                display_name: "Trail Atlas".into(),
                ..Default::default()
            },
        ];
        let east = mk_trigger("/tmp/atlas-east", "daily", "Morning check", false);
        let west = mk_trigger("/tmp/atlas-west", "daily", "Morning check", true);

        let a11y_east = row_a11y(&east, &projects);
        let a11y_west = row_a11y(&west, &projects);
        assert!(a11y_east.contains("Custom") && a11y_east.contains("/tmp/atlas-east"));
        assert!(a11y_west.contains("System") && a11y_west.contains("/tmp/atlas-west"));
        assert!(a11y_east.contains("ID: daily") && a11y_west.contains("ID: daily"));
        assert_ne!(a11y_east, a11y_west);
    }

    #[test]
    fn status_timing_invalid_and_refresh_a11y_expose_safe_diagnostics() {
        let projects = vec![Project {
            project_path: "/tmp/atlas-east".into(),
            display_name: "Trail Atlas".into(),
            ..Default::default()
        }];
        let mut t = mk_trigger("/tmp/atlas-east", "sync", "Trail sync", false);
        assert_eq!(status_badge(&t), (ACCENT, "Enabled"));
        assert_eq!(
            trigger_timing(&t).as_deref(),
            Some("Next: 2026-12-27 00:15:00 UTC · Last: 2026-12-27 00:10:00 UTC")
        );
        t.enabled = false;
        assert_eq!(status_badge(&t), (MUTED, "Disabled"));
        t.problem = Some("Not running");
        assert_eq!(status_badge(&t), (WARNING, "Not running"));

        let invalid = vec![
            Invalid {
                project_path: "/tmp/atlas-east".into(),
                trigger_id: Some("broken-1".into()),
            },
            Invalid {
                project_path: "/tmp/gone".into(),
                trigger_id: None,
            },
        ];
        assert_eq!(
            invalid_label(&invalid[0], &projects),
            "broken-1 in Trail Atlas (/tmp/atlas-east) (invalid or unreadable definition)"
        );
        assert_eq!(
            invalid_label(&invalid[1], &projects),
            "Check project folder and trigger files in /tmp/gone (removed)"
        );
        let a11y = refresh_a11y(Some("Could not check triggers."), &invalid, &projects);
        assert!(a11y.contains("Could not check triggers."));
        assert!(a11y.contains("broken-1 in Trail Atlas (/tmp/atlas-east)"));
        assert!(a11y.contains("Check project folder and trigger files in /tmp/gone (removed)"));
    }
}
