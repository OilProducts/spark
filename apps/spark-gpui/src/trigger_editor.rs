//! Project and chat choices, timing, private reminder and deletion review.
use crate::board_view::project_display;
use crate::graph_view::{ACCENT, MUTED, WARNING, card_btn, chat_full, chat_meta, chat_name, note};
use crate::schedule::{Action, Editor, Kind, Page};
use crate::sidebar::{order_projects, project_label};
use crate::triggers_view::{card, heading};
use gpui::AnyElement;
use gpui_component::{h_flex, v_flex};

use super::*;

const WEEKDAYS: [(&str, &str); 7] = [
    ("Mon", "Monday"),
    ("Tue", "Tuesday"),
    ("Wed", "Wednesday"),
    ("Thu", "Thursday"),
    ("Fri", "Friday"),
    ("Sat", "Saturday"),
    ("Sun", "Sunday"),
];

pub(super) fn on_action(
    epoch: u64,
    action: Action,
    cx: &Context<Spark>,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |v, event: &gpui::ClickEvent, w, cx| {
        if event.click_count() == 1 {
            v.schedule_action(epoch, action.clone(), w, cx);
        }
    })
}

fn choice_btn(id: &'static str, active: bool) -> Button {
    let btn = Button::new(id).xsmall();
    if active { btn.primary() } else { btn.ghost() }
}

fn activation_effect(board: bool, enabled: bool) -> &'static str {
    match (board, enabled) {
        (true, true) => {
            "After saving, a new reply from someone else can wake the chat with topic ID, reply ID and author only, plus any reminder. No replay or Board posts."
        }
        (true, false) => "Saving disables Board reply deliveries until you enable them.",
        (false, true) => {
            "Saving enables automatic chat delivery. Overdue schedules may run immediately."
        }
        (false, false) => "Saving disables scheduled deliveries until you enable them.",
    }
}

fn delete_effect(board: bool) -> &'static str {
    if board {
        "This deletes the project’s trigger file and local settings. Board topics, chats and other files stay."
    } else {
        "This deletes the project’s schedule file and local settings. Chats and other files stay."
    }
}

fn confirm_delete_a11y(board: bool, name: &str, id: &str, project: &str, summary: &str) -> String {
    let effect = delete_effect(board);
    if board {
        format!(
            "Confirm delete Board reply trigger {name} (ID {id}, {summary} in {project}). {effect}"
        )
    } else {
        format!("Confirm delete schedule {name} (ID {id} in {project}). {effect}")
    }
}

impl Spark {
    pub(super) fn trigger_editor_panel(&self, cx: &Context<Self>) -> AnyElement {
        let epoch = self.schedule.epoch;
        let busy = self.schedule.busy;
        match (self.schedule.page, &self.schedule.editor) {
            (Page::Projects, _) => {
                self.render_schedule_projects(epoch, busy || self.triggers_status().is_some(), cx)
            }
            (Page::Chats, Some(ed)) => self.render_schedule_chats(ed, epoch, busy, cx),
            (Page::Form, Some(ed)) => self.render_schedule_form(ed, epoch, busy, cx),
            (Page::Confirm, Some(ed)) => self.render_schedule_confirm(ed, epoch, busy, cx),
            _ => unreachable!("a schedule page requires its draft"),
        }
    }

    fn render_schedule_projects(&self, epoch: u64, busy: bool, cx: &Context<Self>) -> AnyElement {
        let board = self.schedule.new_board;
        let mut col = v_flex()
            .w_full()
            .gap_2()
            .child(heading(
                if board {
                    "Choose project for new Board reply trigger"
                } else {
                    "Choose project for new schedule"
                },
                MUTED,
            ))
            .child(note(
                MUTED,
                if board {
                    "The trigger file is saved in this project. Choose a local Board topic and chat in the same project."
                } else {
                    "The schedule file is saved in this project. Choose a chat in the same project."
                },
            ));

        for p in order_projects(&self.projects)
            .into_iter()
            .filter(|p| p.folder_exists)
        {
            let label = project_label(p);
            let path = p.project_path.clone();

            col = col.child(
                card_btn(format!("sched-proj:{path}"), false)
                    .p_2p5()
                    .disabled(busy)
                    .accessibility_label(format!(
                        "New {} in {label} ({path})",
                        if board {
                            "Board reply trigger"
                        } else {
                            "schedule"
                        }
                    ))
                    .on_click(on_action(epoch, Action::Project(path.clone()), cx))
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .min_w_0()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .whitespace_normal()
                                    .child(label.to_owned()),
                            )
                            .child(note(MUTED, path)),
                    ),
            );
        }
        col.into_any_element()
    }

    fn render_schedule_chats(
        &self,
        ed: &Editor,
        epoch: u64,
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let project = project_display(&ed.path, &self.projects);
        let chats = self.schedule_chats(&ed.path);
        let mut col = v_flex()
            .w_full()
            .gap_2()
            .child(heading(format!("Choose target chat in {project}"), MUTED))
            .child(note(
                MUTED,
                "Only local chats in this project can receive trigger deliveries.",
            ))
            .when(ed.chat.is_some(), |col| {
                col.child(
                    h_flex().child(
                        Button::new("sched-chat-clear")
                            .ghost()
                            .xsmall()
                            .label("Clear target chat")
                            .disabled(busy)
                            .on_click(on_action(epoch, Action::Chat(None), cx)),
                    ),
                )
            });

        if chats.is_empty() && self.triggers_status().is_none() {
            return col
                .child(card().child(note(
                    MUTED,
                    "No local chats in this project yet. You can still save this trigger disabled.",
                )))
                .into_any_element();
        }

        for id in chats {
            let chat = &self.chats[id];
            let selected = ed.chat.as_deref() == Some(id);
            let full = chat_full(id, &self.chats, &self.projects);
            let target_id = id.to_owned();
            col = col.child(
                card_btn(format!("sched-chat:{id}"), selected)
                    .p_2p5()
                    .disabled(busy)
                    .accessibility_label(format!(
                        "Select target chat {full}{}",
                        if selected { " (selected)" } else { "" }
                    ))
                    .on_click(on_action(epoch, Action::Chat(Some(target_id)), cx))
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_0p5()
                            .child(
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
                                            .child(chat_name(chat, id).to_owned()),
                                    )
                                    .when(selected, |r| r.child(note(ACCENT, "Selected"))),
                            )
                            .child(note(MUTED, chat_meta(chat, id, &self.projects))),
                    ),
            );
        }
        col.into_any_element()
    }

    fn render_schedule_form(
        &self,
        ed: &Editor,
        epoch: u64,
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let is_create = ed.id.is_none();
        let project = project_display(&ed.path, &self.projects);
        let blocked = busy || self.schedule_block().is_some();
        let save_blocked = blocked || (ed.board && !self.topic_ready(ed, cx));
        let noun = if ed.board {
            "Board reply trigger"
        } else {
            "schedule"
        };

        let scope_line = match &ed.id {
            None => format!("New {noun} · {project}"),
            Some(id) if ed.protected => format!("System {noun} · {project} · ID {id}"),
            Some(id) => format!("Custom {noun} · {project} · ID {id}"),
        };

        let identity_card = card()
            .child(heading(scope_line, MUTED))
            .when(ed.protected, |c| {
                c.child(note(
                    MUTED,
                    "Only name and activation can change for system triggers.",
                ))
            })
            .child(heading("Name", MUTED))
            .child(
                Input::new(&ed.name)
                    .aria_label(format!(
                        "{} name in {project}",
                        if ed.board {
                            "Board reply trigger"
                        } else {
                            "Schedule"
                        }
                    ))
                    .readonly(busy),
            );

        let target = self
            .schedule_target(ed)
            .map(|id| chat_full(id, &self.chats, &self.projects));
        let destination = target.as_deref().unwrap_or(if ed.chat.is_some() {
            "Target chat unavailable in this project."
        } else {
            "No chat selected. A local chat is required to enable delivery."
        });
        let mut target_card = card().child(heading("Target chat", MUTED)).child(note(
            if target.is_some() { ACCENT } else { WARNING },
            destination.to_owned(),
        ));
        if !ed.protected {
            target_card = target_card.child(
                h_flex().child(
                    Button::new("sched-choose-chat")
                        .ghost()
                        .small()
                        .label(if ed.chat.is_some() {
                            "Change chat…"
                        } else {
                            "Choose chat…"
                        })
                        .accessibility_label(format!(
                            "Choose target chat in {project} · {destination}"
                        ))
                        .disabled(busy)
                        .on_click(on_action(epoch, Action::ChooseChat, cx)),
                ),
            );
        }

        let source_card = if ed.board {
            self.render_board_fields(ed, &project, epoch, busy, cx)
        } else if ed.protected {
            card()
                .child(heading("Schedule (read-only)", MUTED))
                .child(note(MUTED, ed.summary.clone()))
        } else {
            self.render_schedule_fields(ed, epoch, busy, cx)
        };

        let effect = activation_effect(ed.board, ed.enabled);
        let activation_card = card()
            .child(heading("Activation", MUTED))
            .child(
                h_flex().child(
                    Button::new("sched-toggle-enabled")
                        .small()
                        .label(if ed.enabled {
                            "✓ Enabled"
                        } else {
                            "Disabled"
                        })
                        .accessibility_label(if ed.enabled {
                            "Enabled when saved. Toggle to disable"
                        } else {
                            "Disabled when saved. Toggle to enable"
                        })
                        .disabled(busy)
                        .on_click(on_action(epoch, Action::Toggle, cx)),
                ),
            )
            .child(note(if ed.enabled { ACCENT } else { MUTED }, effect));

        let save_label = match (is_create, ed.board) {
            (true, true) => "Create trigger",
            (true, false) => "Create schedule",
            (false, _) => "Save changes",
        };
        let save_label = if ed.board && self.topic_ready(ed, cx) {
            format!("{save_label} · #{}", ed.topic_id(cx).unwrap())
        } else {
            save_label.to_owned()
        };
        let save_a11y = format!(
            "{save_label} · {} · {project} · {destination} · {effect}",
            ed.id.as_deref().unwrap_or(if ed.board {
                "New Board reply trigger"
            } else {
                "New schedule"
            }),
        );
        let actions = h_flex()
            .flex_wrap()
            .gap_1p5()
            .child(
                Button::new("sched-save")
                    .primary()
                    .small()
                    .label(save_label)
                    .accessibility_label(save_a11y)
                    .disabled(save_blocked)
                    .on_click(on_action(epoch, Action::Save, cx)),
            )
            .child(
                Button::new("sched-discard")
                    .ghost()
                    .small()
                    .label("Discard draft")
                    .accessibility_label(format!("Discard unsaved {noun} changes"))
                    .disabled(busy)
                    .on_click(on_action(epoch, Action::Discard, cx)),
            )
            .when(!is_create && !ed.protected, |row| {
                let id = ed.id.as_deref().unwrap_or_default();
                row.child(
                    Button::new("sched-delete")
                        .ghost()
                        .small()
                        .label("Delete…")
                        .accessibility_label(format!(
                            "Review deletion of {noun} {} (ID {id} in {project})",
                            ed.original_name
                        ))
                        .disabled(blocked)
                        .on_click(on_action(epoch, Action::Delete, cx)),
                )
            });

        let mut col = v_flex()
            .w_full()
            .gap_2p5()
            .child(identity_card)
            .child(target_card)
            .child(source_card);

        if !ed.protected {
            col = col.child(
                card()
                    .child(heading("Private reminder (optional)", MUTED))
                    .child(
                        Textarea::new(&ed.reminder)
                            .aria_label("Optional private reminder note")
                            .readonly(busy),
                    )
                    .child(note(
                        MUTED,
                        "Stored locally. Enter adds a line. The reminder goes to the chat when the trigger fires.",
                    )),
            );
        }

        col.child(activation_card).child(actions).into_any_element()
    }

    fn render_board_fields(
        &self,
        ed: &Editor,
        project: &str,
        epoch: u64,
        busy: bool,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let status = self.topic_status(ed, cx);
        let ready = self.topic_ready(ed, cx);
        card()
            .child(heading(
                if ed.protected {
                    "Board topic ID (read-only)"
                } else {
                    "Board topic ID"
                },
                MUTED,
            ))
            .child(
                Input::new(&ed.topic)
                    .aria_label(format!("Board topic ID in {project}"))
                    .readonly(busy || ed.protected),
            )
            .child(note(
                MUTED,
                "Use the topic number from this project’s local Board thread.",
            ))
            .child(note(if ready { ACCENT } else { WARNING }, status.clone()))
            .child(
                h_flex().child(
                    Button::new("sched-check-topic")
                        .ghost()
                        .small()
                        .label("Check topic")
                        .accessibility_label(format!("Check topic in {project} · {status}"))
                        .disabled(busy)
                        .on_click(on_action(epoch, Action::CheckTopic, cx)),
                ),
            )
    }

    fn render_schedule_fields(
        &self,
        ed: &Editor,
        epoch: u64,
        busy: bool,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let mut c = card().child(heading("Schedule", MUTED)).child(
            h_flex()
                .flex_wrap()
                .gap_1()
                .child(
                    choice_btn("sched-kind-interval", ed.kind == Kind::Interval)
                        .label("Interval")
                        .disabled(busy)
                        .on_click(on_action(epoch, Action::Kind(Kind::Interval), cx)),
                )
                .child(
                    choice_btn("sched-kind-once", ed.kind == Kind::Once)
                        .label("Once")
                        .disabled(busy)
                        .on_click(on_action(epoch, Action::Kind(Kind::Once), cx)),
                )
                .child(
                    choice_btn("sched-kind-weekly", ed.kind == Kind::Weekly)
                        .label("Weekly")
                        .disabled(busy)
                        .on_click(on_action(epoch, Action::Kind(Kind::Weekly), cx)),
                ),
        );

        match ed.kind {
            Kind::Once => {
                c = c
                    .child(heading("Run at (RFC3339 with Z or offset)", MUTED))
                    .child(
                        Input::new(&ed.once)
                            .aria_label("Run at timestamp in RFC3339 with Z or offset")
                            .readonly(busy),
                    )
                    .child(note(
                        MUTED,
                        "Example 2046-06-01T09:00:00Z. Changing the time won’t repeat a completed one-off.",
                    ));
            }
            Kind::Interval => {
                c = c
                    .child(heading("Repeat every (seconds)", MUTED))
                    .child(
                        Input::new(&ed.seconds)
                            .aria_label("Repeat interval in seconds")
                            .readonly(busy),
                    )
                    .child(note(MUTED, "Measured from creation or the last firing. Enabling can run overdue work immediately."));
            }
            Kind::Weekly => {
                let mut days_row = h_flex().flex_wrap().gap_1();
                for (ix, (short, full)) in WEEKDAYS.iter().enumerate() {
                    let on = ed.days[ix];
                    days_row = days_row.child(
                        choice_btn(short, on)
                            .label(*short)
                            .accessibility_label(format!(
                                "{full}: {}",
                                if on { "selected" } else { "not selected" }
                            ))
                            .disabled(busy)
                            .on_click(on_action(epoch, Action::Day(ix), cx)),
                    );
                }
                c = c
                    .child(heading("Days", MUTED))
                    .child(days_row)
                    .child(heading("Time (HH:MM, 24-hour)", MUTED))
                    .child(
                        Input::new(&ed.clock)
                            .aria_label("Weekly time in 24-hour HH:MM")
                            .readonly(busy),
                    )
                    .child(heading("Time zone (IANA, defaults to UTC)", MUTED))
                    .child(
                        Input::new(&ed.zone)
                            .aria_label("Weekly IANA time zone")
                            .readonly(busy),
                    )
                    .child(note(
                        MUTED,
                        "Leave blank for UTC or enter a zone such as America/Denver.",
                    ));
            }
        }
        c
    }

    fn render_schedule_confirm(
        &self,
        ed: &Editor,
        epoch: u64,
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = ed.id.as_deref().unwrap_or_default();
        let project = project_display(&ed.path, &self.projects);
        let blocked = busy || self.schedule_block().is_some();

        card()
            .border_color(rgb(WARNING))
            .gap_2()
            .child(heading(
                if ed.board {
                    "Delete Board reply trigger?"
                } else {
                    "Delete schedule?"
                },
                WARNING,
            ))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .whitespace_normal()
                    .child(ed.original_name.clone()),
            )
            .child(note(MUTED, format!("Project: {project}")))
            .child(note(MUTED, format!("ID: {id}")))
            .when(ed.board && !ed.summary.is_empty(), |c| {
                c.child(note(MUTED, ed.summary.clone()))
            })
            .child(note(MUTED, delete_effect(ed.board)))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .child(
                        Button::new("sched-delete-keep")
                            .ghost()
                            .small()
                            .label(if ed.board {
                                "Keep trigger"
                            } else {
                                "Keep schedule"
                            })
                            .accessibility_label(if ed.board {
                                "Keep trigger and return to editor"
                            } else {
                                "Keep schedule and return to editor"
                            })
                            .disabled(busy)
                            .on_click(on_action(epoch, Action::Back, cx)),
                    )
                    .child(
                        Button::new("sched-delete-confirm")
                            .danger()
                            .small()
                            .label("Confirm delete")
                            .accessibility_label(confirm_delete_a11y(
                                ed.board,
                                &ed.original_name,
                                id,
                                &project,
                                &ed.summary,
                            ))
                            .disabled(blocked)
                            .on_click(on_action(epoch, Action::Confirm, cx)),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_delete_and_activation_copy_stay_explicit_and_private() {
        let sched = confirm_delete_a11y(
            false,
            "Daily check",
            "daily-1",
            "Trail Atlas (/tmp/atlas-east)",
            "",
        );
        assert_eq!(
            sched,
            "Confirm delete schedule Daily check (ID daily-1 in Trail Atlas (/tmp/atlas-east)). This deletes the project’s schedule file and local settings. Chats and other files stay."
        );
        let board = confirm_delete_a11y(
            true,
            "Reply watcher",
            "reply-1",
            "Trail Atlas (/tmp/atlas-east)",
            "Board topic #42",
        );
        assert_eq!(
            board,
            "Confirm delete Board reply trigger Reply watcher (ID reply-1, Board topic #42 in Trail Atlas (/tmp/atlas-east)). This deletes the project’s trigger file and local settings. Board topics, chats and other files stay."
        );
        assert!(activation_effect(false, true).contains("immediately"));
        assert!(activation_effect(false, false).contains("disables"));
        assert!(activation_effect(true, true).contains("from someone else"));
        assert!(activation_effect(true, true).contains("topic ID, reply ID and author only"));
        assert!(activation_effect(true, true).contains("No replay"));
        assert!(activation_effect(true, true).contains("or Board posts"));
        assert!(activation_effect(true, false).contains("disables"));
    }
}
