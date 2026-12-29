//! Shared native and Wasm local Agent graph Chat controls view: explicit
//! in-scope chat selection, Pause/Resume inbox delivery, and a separate
//! deliberate Interrupt confirmation for selected Working chats at 650×420+.

use std::collections::HashSet;

use crate::controls::Action;
use crate::graph_view::{chat_full, chat_meta, chat_name, state_color};
use crate::ui::colored_note as note;
use gpui::{AnyElement, SharedString};
use gpui_component::{h_flex, v_flex};

use super::*;

fn in_scope_targets<'a>(
    members: &[&'a str],
    selected: &HashSet<String>,
    is_working: impl Fn(&str) -> bool,
) -> (Vec<&'a str>, Vec<&'a str>) {
    let targets: Vec<&'a str> = members
        .iter()
        .copied()
        .filter(|id| selected.contains(*id))
        .collect();
    let working = targets
        .iter()
        .copied()
        .filter(|id| is_working(id))
        .collect();
    (targets, working)
}

fn toggle_a11y(
    id: &str,
    chats: &HashMap<String, Chat>,
    projects: &[Project],
    state: &str,
    paused: bool,
    checked: bool,
) -> String {
    let verb = if checked { "Selected" } else { "Select" };
    let pause_text = if paused { " · Inbox paused" } else { "" };
    format!(
        "{verb}: {} · {state}{pause_text}",
        chat_full(id, chats, projects)
    )
}

fn confirm_a11y(working: &[&str], chats: &HashMap<String, Chat>, projects: &[Project]) -> String {
    let names: Vec<String> = working
        .iter()
        .map(|id| chat_full(id, chats, projects))
        .collect();
    format!(
        "Confirm interrupt for {} working chat{}: {}. Only current work is affected. Queued messages and separate runs can still proceed.",
        working.len(),
        if working.len() == 1 { "" } else { "s" },
        names.join("; ")
    )
}

impl Spark {
    pub(super) fn graph_controls_panel(&self, members: &[&str], cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let epoch = self.controls.epoch;
        let ready = self.controls_ready();
        let (targets, working) = in_scope_targets(members, &self.controls.selected, |id| {
            self.agent_state(id) == "Working"
        });

        let mut col = v_flex().w_full().gap_2p5();

        if self.controls.busy {
            col = col.child(note(colors.accent, "Updating…"));
        }
        if let Some(notice) = &self.controls.notice {
            let results = self.controls.results.join(". ");
            col = col.child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(note(colors.warning, notice.clone())),
                    )
                    .child(colors.action_button(
                        "dismiss-control-notice".into(),
                        "Dismiss",
                        format!("Dismiss result. {notice} {results}"),
                        false,
                        false,
                        cx.listener(move |v, _: &(), w, cx| {
                            if v.controls.epoch == epoch {
                                v.controls.notice = None;
                                v.controls.results.clear();
                                v.picker_focus.focus(w, cx);
                                cx.notify();
                            }
                        }),
                    )),
            );
        }
        if !self.controls.results.is_empty() {
            let mut list = v_flex()
                .w_full()
                .gap_1()
                .p_2p5()
                .rounded_lg()
                .bg(colors.composer)
                .border_1()
                .border_color(colors.border);
            for (ix, line) in self.controls.results.iter().enumerate() {
                list = list.child(
                    div()
                        .id(SharedString::from(format!("graph-ctrl-res:{ix}")))
                        .min_w_0()
                        .text_xs()
                        .whitespace_normal()
                        .child(line.clone()),
                );
            }
            col = col.child(list);
        }

        if self.controls.confirming() {
            col = col.child(self.render_interrupt_confirm(epoch, &working, ready, cx));
        } else {
            col = col
                .child(note(
                    colors.muted,
                    "Pause queues inbox events. Current work continues. Resume may start queued work.",
                ))
                .child(self.render_controls_list(epoch, members, targets.len(), ready, cx))
                .child(self.render_controls_actions(epoch, targets.len(), working.len(), ready, cx));
        }

        col.into_any_element()
    }

    fn render_controls_list(
        &self,
        epoch: u64,
        members: &[&str],
        selected_count: usize,
        ready: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let heading = if selected_count > 0 {
            format!("Choose chats ({selected_count} selected)")
        } else {
            "Choose chats".into()
        };
        let mut col = v_flex().w_full().gap_1p5().child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.muted)
                .child(heading),
        );

        if members.is_empty() {
            if self.graph_status().is_none() {
                col = col.child(note(
                    colors.muted,
                    "No conversations in this view to control.",
                ));
            }
            return col.into_any_element();
        }

        for &id in members {
            let chat = &self.chats[id];
            let checked = self.controls.selected.contains(id);
            let state = self.agent_state(id);
            let paused = chat.metadata.inbox_paused;
            let chat_id = id.to_owned();
            let prefix = if checked { "[✓] " } else { "[ ] " };
            let entity = cx.entity();

            col = col.child(
                colors.action_card(
                    format!("graph-ctrl-chat:{id}"),
                    toggle_a11y(id, &self.chats, &self.projects, state, paused, checked),
                    Some(checked),
                    !ready,
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .flex_wrap()
                                .justify_between()
                                .gap_1p5()
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .whitespace_normal()
                                        .child(format!("{prefix}{}", chat_name(chat, id))),
                                )
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .gap_1p5()
                                        .child(note(state_color(&colors, state), state))
                                        .when(paused, |r| {
                                            r.child(note(colors.warning, "Inbox paused"))
                                        }),
                                ),
                        )
                        .child(note(colors.muted, chat_meta(chat, id, &self.projects))),
                    move |keyboard, w, cx| {
                        entity.update(cx, |v, cx| {
                            // Keep keyboard Tab focus on the row; pointer/AT-SPI focus the panel.
                            if !keyboard {
                                v.picker_focus.focus(w, cx);
                            }
                            v.toggle_control(epoch, &chat_id, cx);
                        });
                    },
                ),
            );
        }
        col.into_any_element()
    }

    fn render_controls_actions(
        &self,
        epoch: u64,
        selected: usize,
        working: usize,
        ready: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let button = |control, label: &'static str, description, count| {
            colors.action_button(
                label.into(),
                format!("{label} ({count})"),
                format!(
                    "{description} for {count} selected conversation{}. {}",
                    if count == 1 { "" } else { "s" },
                    match control {
                        Action::Pause => "New events queue. Current work continues.",
                        Action::Resume => "Queued work may start.",
                        _ => "Requires confirmation.",
                    }
                ),
                false,
                !ready
                    || count == 0
                    || (self.api.remote.is_some()
                        && matches!(control, Action::Pause | Action::Resume)),
                cx.listener(move |v, _: &(), w, cx| {
                    v.control_action(epoch, control, w, cx);
                }),
            )
        };
        h_flex()
            .flex_wrap()
            .gap_1p5()
            .child(button(
                Action::Pause,
                "Pause",
                "Pause inbox delivery",
                selected,
            ))
            .child(button(
                Action::Resume,
                "Resume",
                "Resume inbox delivery",
                selected,
            ))
            .when(working > 0, |row| {
                row.child(button(
                    Action::Interrupt,
                    "Interrupt",
                    "Review interrupt of working turns",
                    working,
                ))
            })
            .into_any_element()
    }

    fn render_interrupt_confirm(
        &self,
        epoch: u64,
        working: &[&str],
        ready: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = ui::colors(cx);
        let mut targets = v_flex().w_full().gap_1();
        if working.is_empty() {
            targets = targets.child(note(colors.muted, "No selected working chats remain."));
        } else {
            for &id in working {
                targets = targets.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .p_2()
                        .rounded_lg()
                        .bg(colors.workspace)
                        .border_1()
                        .border_color(colors.border)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .whitespace_normal()
                                .child(chat_name(&self.chats[id], id).to_owned()),
                        )
                        .child(note(
                            colors.muted,
                            chat_meta(&self.chats[id], id, &self.projects),
                        )),
                );
            }
        }

        // Place warning + target list above buttons and Cancel before Confirm so a
        // double-click on Interrupt never lands on Confirm interrupt.
        v_flex()
            .id("graph-ctrl-confirm-box")
            .w_full()
            .gap_2()
            .p_3()
            .rounded_xl()
            .bg(colors.composer)
            .border_1()
            .border_color(colors.warning)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.warning)
                    .child(format!(
                        "Interrupt {} working chat{}?",
                        working.len(),
                        if working.len() == 1 { "" } else { "s" }
                    )),
            )
            .child(note(
                colors.muted,
                "Interrupt requests only the current turn to stop. Queued messages and separate runs can still proceed.",
            ))
            .child(targets)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .child(colors.action_button(
                        "graph-ctrl-cancel".into(),
                        "Cancel",
                        "Cancel interrupt confirmation",
                        false,
                        false,
                        cx.listener(move |v, _: &(), w, cx| {
                            v.control_action(epoch, Action::Cancel, w, cx);
                        }),
                    ))
                    .child(colors.action_button(
                        "graph-ctrl-confirm".into(),
                        "Confirm interrupt",
                        confirm_a11y(working, &self.chats, &self.projects),
                        true,
                        !ready || working.is_empty(),
                        cx.listener(move |v, _: &(), w, cx| {
                            v.control_action(epoch, Action::Confirm, w, cx);
                        }),
                    )),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_chat(title: &str, handle: &str, path: &str) -> Chat {
        Chat {
            title: title.into(),
            handle: handle.into(),
            project_path: path.into(),
            ..Default::default()
        }
    }

    #[test]
    fn in_scope_targets_excludes_hidden_selections_and_filters_working_only() {
        let members = ["a", "b", "c"];
        let selected = HashSet::from(["a".into(), "c".into(), "outside-group".into()]);
        let (targets, working) = in_scope_targets(&members, &selected, |id| id == "c");
        assert_eq!(targets, vec!["a", "c"]);
        assert_eq!(working, vec!["c"]);
    }

    #[test]
    fn toggle_and_confirm_labels_identify_duplicate_titles_state_and_pause() {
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
        let chats = HashMap::from([
            (
                "c1".into(),
                mk_chat("Trail review", "quiet-pine", "/tmp/atlas-east"),
            ),
            (
                "c2".into(),
                mk_chat("Trail review", "bright-fern", "/tmp/atlas-west"),
            ),
        ]);

        let a11y_1 = toggle_a11y("c1", &chats, &projects, "Working", true, true);
        let a11y_2 = toggle_a11y("c2", &chats, &projects, "Idle", false, false);
        assert_eq!(
            a11y_1,
            "Selected: Trail review · @quiet-pine · Trail Atlas (/tmp/atlas-east) · Working · Inbox paused"
        );
        assert_eq!(
            a11y_2,
            "Select: Trail review · @bright-fern · Trail Atlas (/tmp/atlas-west) · Idle"
        );
        assert_ne!(a11y_1, a11y_2);

        let confirm = confirm_a11y(&["c1"], &chats, &projects);
        assert!(confirm.contains("1 working chat"));
        assert!(confirm.contains("@quiet-pine"));
        assert!(confirm.contains("/tmp/atlas-east"));
    }
}
