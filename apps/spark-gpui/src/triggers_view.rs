//! Trigger list, private diagnostics and editor navigation.
use crate::board_view::project_display;
use crate::graph_view::chat_full;
use crate::schedule::Source;
use crate::triggers::{Invalid, Trigger};
use crate::ui::{colored_heading as heading, colored_note as note};
use gpui::AnyElement;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};

use super::*;

fn status_badge(colors: &ui::Colors, t: &Trigger) -> (gpui::Hsla, &'static str) {
    if let Some(problem) = t.problem {
        (colors.warning, problem)
    } else if t.enabled {
        (colors.accent, "Enabled")
    } else {
        (colors.muted, "Disabled")
    }
}

fn trigger_timing(t: &Trigger, now: &jiff::Zoned) -> Option<String> {
    let next = t
        .next
        .map(|v| format!("Next: {}", ui::relative_time_at(v, now)));
    let last = t
        .last
        .map(|v| format!("Last: {}", ui::relative_time_at(v, now)));
    match (next, last) {
        (Some(a), Some(b)) => Some(format!("{a} · {b}")),
        (a, b) => a.or(b),
    }
}

fn title(t: &Trigger, (color, badge): (gpui::Hsla, &'static str)) -> impl IntoElement {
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

fn row_a11y(t: &Trigger, projects: &[Project], badge: &str) -> String {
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
    pub(super) fn new_trigger_button(&self, cx: &Context<Self>) -> Option<Button> {
        self.api.remote.is_none().then(|| {
            Button::new("trigger-new")
                .ghost()
                .xsmall()
                .label("New")
                .accessibility_label("New trigger")
                .disabled(self.triggers_status().is_some() || self.schedule.busy())
                .on_click(trigger_editor::on_action(
                    self.schedule.epoch,
                    schedule::Action::New(Source::Schedule),
                    cx,
                ))
        })
    }

    pub(super) fn triggers_panel(&self, cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let status = self.triggers_status();
        use schedule::{Action, Page};
        use trigger_editor::on_action;
        let page = self.schedule.page;
        let editing = page != Page::Inspector;
        let epoch = self.schedule.epoch;
        let has_selected = self.triggers.selected.is_some();
        let back = match (&self.triggers.selected, self.triggers.current()) {
            (_, Some(t)) => format!(
                "Back to all triggers · {} · {} · {}",
                t.title,
                status_badge(&colors, t).1,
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
                    .on_click(on_action(epoch, Action::Back, cx)),
            );
        } else if has_selected {
            header = header.child(
                Button::new("triggers-back")
                    .ghost()
                    .xsmall()
                    .label("← All triggers")
                    .accessibility_label(back)
                    .on_click(cx.listener(|v, _, w, cx| v.open_triggers(None, w, cx))),
            );
        }
        if self.api.remote.is_none()
            && !editing
            && let Some(d) = self.triggers.current().and_then(|t| t.definition.as_ref())
        {
            let label = if d.source_type == Source::FlowEvent {
                "Delete…"
            } else if d.legacy.is_some() {
                "Rebind or delete…"
            } else {
                "Edit"
            };
            header = header.child(
                colors
                    .panel_button("schedule-open", status.is_some())
                    .xsmall()
                    .label(label)
                    .on_click(on_action(epoch, Action::Edit, cx)),
            );
        }
        let has_details = self
            .triggers
            .current()
            .is_some_and(|t| !t.diagnostics.is_empty());
        if !editing && has_details {
            header = header.child(
                Button::new("trigger-diagnostics")
                    .ghost()
                    .xsmall()
                    .label(if self.schedule.diagnostics {
                        "Hide diagnostics"
                    } else {
                        "Show private diagnostics"
                    })
                    .on_click(on_action(epoch, Action::Diagnostics, cx)),
            );
        }
        let notice = if self.schedule.busy() {
            Some("Checking and saving…")
        } else {
            self.schedule.notice
        };
        let blocker = self
            .schedule_block()
            .filter(|msg| !self.schedule.busy() && status.is_none() && Some(*msg) != notice);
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
                Some(key) => self.render_trigger_detail(key, status, cx),
                None => note(
                    colors.muted,
                    "Choose a trigger in the sidebar to see its status and recent history.",
                )
                .into_any_element(),
            }
        };
        v_flex()
            .id("triggers-panel")
            .bg(colors.workspace)
            .text_color(colors.fg)
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            .child(header)
            .when_some(notice, |c, msg| c.child(note(colors.warning, msg)))
            .when_some(blocker, |c, msg| c.child(note(colors.warning, msg)))
            .when_some(status, |c, msg| c.child(note(colors.warning, msg)))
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
                        Page::Inspector => "triggers-empty",
                    }),
            )
            .into_any_element()
    }

    pub(super) fn trigger_sidebar(&self, cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let status = self.triggers_status();
        let mut col = v_flex().w_full().px_2().pb_3().gap_3();
        if self.sidebar.open {
            col = col
                .when_some(status, |c, msg| c.child(note(colors.warning, msg)))
                .child(
                    h_flex().child(
                        Button::new("drawer-refresh")
                            .xsmall()
                            .ghost()
                            .label("Refresh")
                            .accessibility_label(refresh_a11y(
                                status,
                                &self.triggers.invalid,
                                &self.projects,
                            ))
                            .on_click(cx.listener(|v, _, _, cx| v.refresh_triggers(cx))),
                    ),
                );
        }

        if !self.triggers.invalid.is_empty() {
            let mut box_ = colors
                .card()
                .border_color(colors.warning)
                .child(heading("Unreadable triggers", colors.warning));
            for (index, inv) in self.triggers.invalid.iter().enumerate() {
                box_ = box_.child(note(colors.muted, invalid_label(inv, &self.projects)));
                if self.schedule.file_diagnostics
                    && let Some(msg) = &inv.error
                {
                    box_ = box_.child(
                        div()
                            .id(("file-error", index))
                            .child(colors.section("File error", vec![msg.clone()])),
                    );
                }
            }
            if self.triggers.invalid.iter().any(|i| i.error.is_some()) {
                box_ = box_.child(
                    Button::new("file-diagnostics")
                        .ghost()
                        .xsmall()
                        .label(if self.schedule.file_diagnostics {
                            "Hide diagnostics"
                        } else {
                            "Show private diagnostics"
                        })
                        .accessibility_label(if self.schedule.file_diagnostics {
                            "Hide file diagnostics"
                        } else {
                            "Show private diagnostics for invalid triggers"
                        })
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.schedule.file_diagnostics = !v.schedule.file_diagnostics;
                            cx.notify();
                        })),
                );
            }
            col = col.child(box_);
        }

        if self.triggers.items.is_empty() && status.is_none() && self.triggers.invalid.is_empty() {
            col = col.child(colors.card().child(note(colors.muted, "No triggers yet.")));
        }

        let (system, custom): (Vec<_>, Vec<_>) =
            self.triggers.items.iter().partition(|t| t.protected);

        let now = jiff::Zoned::now();
        for (kind, rows) in [("Custom", custom), ("System", system)] {
            if rows.is_empty() {
                continue;
            }
            let mut group = v_flex()
                .w_full()
                .gap_1p5()
                .child(heading(format!("{kind} ({})", rows.len()), colors.muted));
            for t in rows {
                let key = t.key.clone();
                let selected = self.triggers.selected.as_ref() == Some(&key);
                let badge = status_badge(&colors, t);
                let info = v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_0p5()
                    .child(title(t, badge))
                    .child(note(colors.muted, row_meta(t, &self.projects)))
                    .when_some(trigger_timing(t, &now), |c, text| {
                        c.child(note(colors.muted, text))
                    });
                group =
                    group.child(
                        colors
                            .card_btn(format!("trigger-row:{}:{}", key.0, key.1), selected)
                            .aria_selected(selected)
                            .when(selected, |b| b.bg(colors.selected))
                            .p_2()
                            .accessibility_label(row_a11y(t, &self.projects, badge.1))
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_triggers(Some(key.clone()), w, cx)
                            }))
                            .child(info),
                    );
            }
            col = col.child(group);
        }
        ui::scroll_box("triggers-list-scroll".into(), col)
    }

    fn render_trigger_detail(
        &self,
        selected_key: &(String, String),
        status: Option<&'static str>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let Some(t) = self.triggers.current() else {
            return colors
                .card()
                .border_color(colors.warning)
                .child(heading("Trigger unavailable", colors.warning))
                .child(note(
                    colors.muted,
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
        let open_disabled = status.is_some();

        let target_card = if let Some(chat_id) = self.trigger_chat(t) {
            // Keep the destination inside the focus bounds when tabbing back from history.
            let full = chat_full(chat_id, &self.chats, &self.projects);
            let (open_key, open_id) = (t.key.clone(), chat_id.to_owned());
            colors
                .card_btn(format!("trigger-open:{chat_id}"), false)
                .accessibility_label(format!(
                    "Open target chat {full} for trigger {} ({} · {project})",
                    t.title, t.key.1
                ))
                .disabled(open_disabled)
                .when(open_disabled, |b| b.text_color(colors.muted))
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
                        .child(heading("Target chat", colors.muted))
                        .child(note(colors.accent, full))
                        .child(div().text_sm().child("Open chat →")),
                )
                .into_any_element()
        } else {
            let reason = if t.destination.is_some() {
                "Unavailable locally."
            } else {
                "Not bound to a local chat."
            };
            colors
                .section("Target chat", vec![reason.into()])
                .into_any_element()
        };

        let mut summary_card = colors
            .card()
            .child(title(t, status_badge(&colors, t)))
            .child(note(colors.muted, kind))
            .child(note(colors.muted, format!("Project: {project}")))
            .child(note(colors.muted, format!("ID: {}", t.key.1)))
            .child(note(colors.muted, format!("Source: {}", t.source)));

        if let Some(d) = &t.definition {
            match d.source_type {
                Source::FlowEvent => summary_card = summary_card.child(note(
                    colors.warning,
                    "Flow event triggers are retired. Create a new trigger to replace this one.",
                )),
                Source::Webhook if self.api.remote.is_none() => {
                    use crate::schedule::Action;
                    use trigger_editor::on_action;
                    let epoch = self.schedule.epoch;
                    summary_card = summary_card.child(note(
                        colors.muted,
                        "POST /workspace/api/webhooks · Content-Type: application/json",
                    ));
                    if let Some(key) = d.source["webhook_key"].as_str() {
                        summary_card = summary_card
                            .child(note(colors.muted, format!("X-Spark-Webhook-Key: {key}")))
                            .child(
                                h_flex().child(
                                    colors
                                        .panel_button("copy-webhook-key", false)
                                        .small()
                                        .label("Copy key")
                                        .on_click(on_action(epoch, Action::CopyKey, cx)),
                                ),
                            );
                        if let Some(secret) = self.schedule.secret(t) {
                            summary_card = summary_card.child(note(colors.muted,"X-Spark-Webhook-Secret · Store this now. Spark only returns a new secret once."))
                                .child(h_flex().gap_2()
                                .child(colors.panel_button("copy-secret", false).small().label("Copy secret").on_click(on_action(epoch,Action::CopySecret,cx)))
                                .child(colors.panel_button("reveal-secret", false).small().label(if self.schedule.reveal { "Hide secret" } else { "Show secret" })
                                    .on_click(on_action(epoch,Action::Reveal,cx))));
                            if self.schedule.reveal {
                                summary_card =
                                    summary_card.child(note(colors.fg, secret.to_owned()));
                            }
                        } else if !t.protected {
                            summary_card = summary_card.child(note(colors.muted, "Need a new X-Spark-Webhook-Secret? Open the editor and choose Regenerate secret on save."));
                        }
                    } else {
                        summary_card = summary_card.child(note(
                            colors.muted,
                            "Enable this webhook to generate credentials.",
                        ));
                    }
                }
                _ => {}
            }
        }
        let now = jiff::Zoned::now();
        let with_time = |stamp: jiff::Timestamp| {
            let local = stamp.to_zoned(now.time_zone().clone());
            format!(
                "{} ({})",
                ui::relative_time_at(stamp, &now),
                local.strftime("%b %-d, %Y · %H:%M:%S %:z")
            )
        };
        let status_card = colors.section(
            "Status",
            vec![
                format!(
                    "Last triggered: {}",
                    t.last.map_or_else(|| "Never".into(), with_time)
                ),
                format!(
                    "Next run: {}",
                    if t.enabled
                        && t.definition
                            .as_ref()
                            .is_some_and(|d| d.source_type == Source::BoardReply)
                    {
                        "On new replies".into()
                    } else {
                        t.next.map_or_else(|| "None scheduled".into(), with_time)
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
                .map(|(ts, outcome)| format!("{outcome} · {}", with_time(*ts)))
                .collect()
        };

        v_flex()
            .w_full()
            .gap_2p5()
            .when_some(t.problem, |c, problem| {
                let message = match problem {
                    "Last firing failed" => {
                        "The most recent delivery failed. Check the target chat and firing history."
                    }
                    "Not running" => {
                        "Activation failed. Check the trigger settings before enabling it again."
                    }
                    _ => problem,
                };
                c.child(
                    ui::status("trigger-problem", message)
                        .whitespace_normal()
                        .text_sm()
                        .text_color(colors.warning),
                )
            })
            .child(summary_card)
            .child(target_card)
            .child(status_card)
            .when(
                self.schedule.diagnostics && !t.diagnostics.is_empty(),
                |c| c.child(colors.section("Diagnostics", t.diagnostics.clone())),
            )
            .child(colors.section("Recent history", history))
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
            last: Some("2026-12-27T00:10:00Z".parse().unwrap()),
            next: Some("2026-12-27T00:15:00Z".parse().unwrap()),
            result: Some("Succeeded"),
            history: vec![("2026-12-27T00:10:00Z".parse().unwrap(), "Succeeded")],
            definition: None,
            diagnostics: vec![],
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

        let a11y_east = row_a11y(&east, &projects, "Enabled");
        let a11y_west = row_a11y(&west, &projects, "Enabled");
        assert!(a11y_east.contains("Custom") && a11y_east.contains("/tmp/atlas-east"));
        assert!(a11y_west.contains("System") && a11y_west.contains("/tmp/atlas-west"));
        assert!(a11y_east.contains("ID: daily") && a11y_west.contains("ID: daily"));
        assert_ne!(a11y_east, a11y_west);
    }

    #[gpui::test]
    fn status_badges_follow_the_theme(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                let colors = &ui::colors(cx);
                let mut t = mk_trigger("/tmp/atlas-east", "sync", "Trail sync", false);
                assert_eq!(status_badge(colors, &t), (colors.accent, "Enabled"));
                t.enabled = false;
                assert_eq!(status_badge(colors, &t), (colors.muted, "Disabled"));
                t.problem = Some("Not running");
                assert_eq!(status_badge(colors, &t), (colors.warning, "Not running"));
            }
        });
    }

    #[test]
    fn status_timing_invalid_and_refresh_a11y_expose_safe_diagnostics() {
        let projects = vec![Project {
            project_path: "/tmp/atlas-east".into(),
            display_name: "Trail Atlas".into(),
            ..Default::default()
        }];
        let t = mk_trigger("/tmp/atlas-east", "sync", "Trail sync", false);
        let now = "2026-12-27T00:12:00Z[UTC]".parse().unwrap();
        assert_eq!(
            trigger_timing(&t, &now).as_deref(),
            Some("Next: in 3m · Last: 2m ago")
        );

        let invalid = vec![
            Invalid {
                error: None,
                project_path: "/tmp/atlas-east".into(),
                trigger_id: Some("broken-1".into()),
            },
            Invalid {
                error: None,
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
