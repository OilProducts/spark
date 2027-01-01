//! Project and chat choices, timing, private reminder and deletion review.
use crate::board_view::project_display;
use crate::graph_view::{chat_full, chat_meta, chat_name};
use crate::schedule::{Action, Editor, Kind, Page, Source};
use crate::sidebar::{order_projects, project_label};
use crate::ui::{colored_heading as heading, colored_note as note};
use gpui::AnyElement;
use gpui_component::{button::ButtonCustomVariant, h_flex, v_flex};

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

fn activation_effect(source: Source, enabled: bool) -> &'static str {
    if !enabled {
        return "Saving disables deliveries until you enable them.";
    }
    match source {
        Source::BoardReply => {
            "After saving, a new reply from someone else can wake the chat with topic ID, reply ID and author only, plus any reminder. No replay or Board posts."
        }
        Source::Poll => {
            "Each check can send every item with an ID to the chat, including items seen before."
        }
        Source::Webhook => "Requests with the key and secret can start work in this chat.",
        _ => "Saving enables automatic chat delivery. Overdue schedules may run immediately.",
    }
}

const DELETE_EFFECT: &str = "This deletes the project’s trigger file and local settings. Board topics, chats and other files stay.";

fn confirm_delete_a11y(name: &str, id: &str, project: &str, summary: &str) -> String {
    format!("Confirm delete {name} (ID {id}, {summary} in {project}). {DELETE_EFFECT}")
}

impl Spark {
    pub(super) fn trigger_editor_panel(&self, cx: &Context<Self>) -> AnyElement {
        let epoch = self.schedule.epoch;
        let busy = self.schedule.busy();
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
        let colors = ui::colors(cx);
        let noun = self.schedule.new_source.label();
        let mut sources = h_flex().gap_1().flex_wrap();
        for source in [
            Source::Schedule,
            Source::BoardReply,
            Source::Poll,
            Source::Webhook,
        ] {
            let selected = source == self.schedule.new_source;
            sources = sources.child(
                colors
                    .panel_button(source.label(), busy)
                    .small()
                    .aria_selected(selected)
                    .when(selected, |b| b.primary())
                    .label(format!("New {}", source.label()))
                    .on_click(on_action(epoch, Action::New(source), cx)),
            );
        }
        let mut col = v_flex()
            .w_full()
            .gap_2()
            .child(sources)
            .child(heading(
                format!("Choose project for new {noun}"),
                colors.muted,
            ))
            .child(note(
                colors.muted,
                "The trigger file is saved in this project. Choose a chat in the same project.",
            ));

        for p in order_projects(&self.projects)
            .into_iter()
            .filter(|p| p.folder_exists)
        {
            let label = project_label(p);
            let path = p.project_path.clone();

            col = col.child(
                colors
                    .card_btn(format!("sched-proj:{path}"), false)
                    .p_2p5()
                    .disabled(busy)
                    .when(busy, |b| b.text_color(colors.muted))
                    .accessibility_label(format!("New {noun} in {label} ({path})"))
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
                            .child(note(colors.muted, path)),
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
        let colors = ui::colors(cx);
        let project = project_display(&ed.path, &self.projects);
        let chats = self.schedule_chats(&ed.path);
        let mut col = v_flex()
            .w_full()
            .gap_2()
            .child(heading(
                format!("Choose target chat in {project}"),
                colors.muted,
            ))
            .child(note(
                colors.muted,
                "Only local chats in this project can receive trigger deliveries.",
            ))
            .when(ed.chat.is_some(), |col| {
                col.child(
                    h_flex().child(
                        colors
                            .panel_button("sched-chat-clear", busy)
                            .ghost()
                            .xsmall()
                            .label("Clear target chat")
                            .on_click(on_action(epoch, Action::Chat(None), cx)),
                    ),
                )
            });

        if chats.is_empty() && self.triggers_status().is_none() {
            return col
                .child(colors.card().child(note(
                    colors.muted,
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
                colors
                    .card_btn(format!("sched-chat:{id}"), selected)
                    .aria_selected(selected)
                    .p_2p5()
                    .disabled(busy)
                    .when(busy, |b| b.text_color(colors.muted))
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
                                    .when(selected, |r| r.child(note(colors.accent, "Selected"))),
                            )
                            .child(note(colors.muted, chat_meta(chat, id, &self.projects))),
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
        let colors = ui::colors(cx);
        let is_create = ed.id.is_none();
        let project = project_display(&ed.path, &self.projects);
        let blocked = busy || self.schedule_block().is_some();
        let save_blocked = blocked || (ed.needs_topic(cx) && !self.topic_ready(ed, cx));
        let noun = ed.source_type.label();
        let scope_line = match &ed.id {
            None => format!("New {noun} · {project}"),
            Some(id) if ed.protected => format!("System {noun} · {project} · ID {id}"),
            Some(id) => format!("Custom {noun} · {project} · ID {id}"),
        };

        let identity_card = colors
            .card()
            .child(heading(scope_line, colors.muted))
            .when(ed.protected, |c| {
                c.child(note(
                    colors.muted,
                    "Only name and activation can change for system triggers.",
                ))
            })
            .when(is_create, |c| {
                c.child(
                    h_flex().child(
                        colors
                            .panel_button("change-project", busy)
                            .ghost()
                            .xsmall()
                            .label("Change project…")
                            .accessibility_label(
                                "Change project · Keep a separate draft for each project",
                            )
                            .on_click(on_action(epoch, Action::New(ed.source_type), cx)),
                    ),
                )
            })
            .child(heading("Name", colors.muted))
            .child(
                Input::new(&ed.name)
                    .aria_label(format!("{noun} name in {project}"))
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
        let mut target_card = colors
            .card()
            .child(heading("Target chat", colors.muted))
            .child(note(
                if target.is_some() {
                    colors.accent
                } else {
                    colors.warning
                },
                destination.to_owned(),
            ));
        if let Some(legacy) = ed.retired_action() {
            target_card = target_card.child(note(
                colors.warning,
                format!(
                    "Retired action · {legacy}. Choose a chat to replace it or delete this trigger."
                ),
            ));
        }
        if !ed.protected {
            target_card = target_card.child(
                h_flex().child(
                    colors
                        .panel_button("sched-choose-chat", busy)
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
                        .on_click(on_action(epoch, Action::ChooseChat, cx)),
                ),
            );
        }

        let source_card = if ed.source_type == Source::BoardReply {
            self.render_board_fields(ed, &project, epoch, busy, cx)
        } else if ed.protected {
            colors
                .card()
                .child(heading("Source (read-only)", colors.muted))
                .child(note(colors.muted, ed.summary.clone()))
        } else if ed.source_type == Source::Poll {
            let mut card = colors.card().child(heading("Web poll", colors.muted));
            for (label, field) in [
                ("Web address", &ed.url),
                ("List path · e.g. data.items", &ed.items),
                ("Item ID path · e.g. id", &ed.item_id),
                (
                    "Private headers · JSON object of strings (optional)",
                    &ed.headers,
                ),
            ] {
                card = card
                    .child(note(colors.muted, label))
                    .child(Input::new(field).aria_label(label).readonly(busy));
            }
            card = card.child(self.interval_fields(ed, epoch, busy, cx));
            let masked = ed.headers.read(cx).presentation().is_masked();
            card.child(h_flex().child(colors.panel_button("poll-mask", busy).small()
                .label(if masked { "Show headers" } else { "Hide headers" })
                .on_click(on_action(epoch, Action::Headers, cx))))
                .child(note(colors.muted,"The URL and paths are saved in the project file. Put credentials in headers, which stay on this machine."))
        } else if ed.source_type == Source::Webhook {
            colors.card()
                .child(heading("Webhook", colors.muted))
                .child(note(colors.muted,"POST JSON to /workspace/api/webhooks. Copy the key and new secret from the trigger after saving."))
                .when(!is_create, |card| card
                    .child(h_flex().child(colors.panel_button("rotate-secret", busy).aria_selected(ed.regenerate).small()
                        .label(if ed.regenerate { "✓ Replace secret on save" } else { "Regenerate secret on save" })
                        .on_click(on_action(epoch, Action::Regenerate, cx))))
                    .when(ed.regenerate, |c| c.child(note(colors.warning,"Saving invalidates the old secret. Update the calling service."))))
        } else {
            self.render_schedule_fields(ed, epoch, busy, cx)
        };

        let effect = activation_effect(ed.source_type, ed.enabled);
        let activation_card = colors
            .card()
            .child(heading("Activation", colors.muted))
            .child(
                h_flex().child(
                    colors
                        .panel_button("sched-toggle-enabled", busy)
                        .aria_selected(ed.enabled)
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
                        .on_click(on_action(epoch, Action::Toggle, cx)),
                ),
            )
            .child(note(
                if ed.enabled {
                    colors.accent
                } else {
                    colors.muted
                },
                effect,
            ));

        let save_label = if is_create {
            format!("Create {noun}")
        } else {
            "Save changes".to_owned()
        };
        let save_a11y = format!(
            "{save_label} · {} · {project} · {destination} · {effect}",
            ed.id.as_deref().unwrap_or(noun)
        );
        let actions = h_flex()
            .flex_wrap()
            .gap_1p5()
            .child(
                colors
                    .panel_button("sched-save", save_blocked)
                    .primary()
                    .small()
                    .label(save_label)
                    .accessibility_label(save_a11y)
                    .on_click(on_action(epoch, Action::Save, cx)),
            )
            .child(
                colors
                    .panel_button("sched-discard", busy)
                    .ghost()
                    .small()
                    .label("Discard draft")
                    .accessibility_label(format!("Discard unsaved {noun} changes"))
                    .on_click(on_action(epoch, Action::Discard, cx)),
            )
            .when(!is_create && !ed.protected, |row| {
                let id = ed.id.as_deref().unwrap_or_default();
                row.child(
                    colors
                        .panel_button("sched-delete", blocked)
                        .ghost()
                        .small()
                        .label("Delete…")
                        .accessibility_label(format!(
                            "Review deletion of {noun} {} (ID {id} in {project})",
                            ed.original_name
                        ))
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
                colors.card()
                    .child(heading("Private reminder (optional)", colors.muted))
                    .child(
                        Textarea::new(&ed.reminder)
                            .aria_label("Optional private reminder note")
                            .readonly(busy),
                    )
                    .child(note(
                        colors.muted,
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
        let colors = ui::colors(cx);
        let status = self.topic_status(ed, cx);
        let ready = self.topic_ready(ed, cx);
        colors
            .card()
            .child(heading(
                if ed.protected {
                    "Board topic ID (read-only)"
                } else {
                    "Board topic ID"
                },
                colors.muted,
            ))
            .child(
                Input::new(&ed.topic)
                    .aria_label(format!("Board topic ID in {project}"))
                    .readonly(busy || ed.protected),
            )
            .child(note(
                colors.muted,
                "Use the topic number on this project’s Board, including a shared Board.",
            ))
            .child(note(
                if ready { colors.accent } else { colors.warning },
                status.clone(),
            ))
            .child(
                h_flex().child(
                    colors
                        .panel_button("sched-check-topic", busy)
                        .ghost()
                        .small()
                        .label("Check topic")
                        .accessibility_label(format!("Check topic in {project} · {status}"))
                        .on_click(on_action(epoch, Action::CheckTopic, cx)),
                ),
            )
    }

    fn interval_fields(
        &self,
        ed: &Editor,
        epoch: u64,
        busy: bool,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let colors = ui::colors(cx);
        let mut row = h_flex().gap_1().flex_wrap().child(
            div().w(px(88.)).child(
                Input::new(&ed.interval)
                    .aria_label("Repeat interval")
                    .readonly(busy),
            ),
        );
        for (unit, label, _) in schedule::UNITS.into_iter().rev() {
            let selected = ed.unit == unit;
            row = row.child(
                colors
                    .panel_button(label, busy)
                    .small()
                    .label(label)
                    .aria_selected(selected)
                    .when(selected, |b| b.primary())
                    .on_click(on_action(epoch, Action::Unit(unit), cx)),
            );
        }
        v_flex()
            .gap_1()
            .child(heading("Repeat every", colors.muted))
            .child(row)
    }

    fn render_schedule_fields(
        &self,
        ed: &Editor,
        epoch: u64,
        busy: bool,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let colors = ui::colors(cx);
        let choice_btn = |id, active| {
            let btn = colors.panel_button(id, busy).xsmall().aria_selected(active);
            if active {
                btn.primary()
                    .when(busy, |b| b.bg(colors.accent).text_color(colors.on_accent))
            } else {
                btn.ghost()
            }
        };
        let mut c = colors
            .card()
            .child(heading("Schedule", colors.muted))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        choice_btn("sched-kind-interval", ed.kind == Kind::Interval)
                            .label("Interval")
                            .on_click(on_action(epoch, Action::Kind(Kind::Interval), cx)),
                    )
                    .child(
                        choice_btn("sched-kind-once", ed.kind == Kind::Once)
                            .label("Once")
                            .on_click(on_action(epoch, Action::Kind(Kind::Once), cx)),
                    )
                    .child(
                        choice_btn("sched-kind-weekly", ed.kind == Kind::Weekly)
                            .label("Weekly")
                            .on_click(on_action(epoch, Action::Kind(Kind::Weekly), cx)),
                    ),
            );

        match ed.kind {
            Kind::Once => {
                let mut row = h_flex().gap_2().flex_wrap();
                for (label, field) in [
                    ("Date (YYYY-MM-DD)", &ed.date),
                    ("Time (HH:MM UTC)", &ed.once_time),
                ] {
                    row = row.child(
                        v_flex()
                            .w(px(160.))
                            .gap_1()
                            .child(heading(label, colors.muted))
                            .child(Input::new(field).aria_label(label).readonly(busy)),
                    );
                }
                c = c.child(row).child(note(
                    colors.muted,
                    "Changing the time won’t repeat a completed one-off.",
                ));
            }
            Kind::Interval => {
                c = c.child(self.interval_fields(ed, epoch, busy, cx))
                    .child(note(colors.muted, "Measured from creation or the last firing. Enabling can run overdue work immediately."));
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
                            .on_click(on_action(epoch, Action::Day(ix), cx)),
                    );
                }
                let mut zones = h_flex().gap_1().flex_wrap();
                let current = ed.zone.read(cx).value();
                for zone in [
                    "UTC",
                    "America/New_York",
                    "America/Chicago",
                    "America/Denver",
                    "America/Los_Angeles",
                    "Europe/London",
                    "Europe/Berlin",
                    "Asia/Tokyo",
                ] {
                    zones = zones.child(
                        choice_btn(zone, current.trim() == zone)
                            .label(zone.rsplit('/').next().unwrap().replace('_', " "))
                            .accessibility_label(format!("Use {zone}"))
                            .on_click(on_action(epoch, Action::Zone(zone), cx)),
                    );
                }
                c = c
                    .child(heading("Days", colors.muted))
                    .child(days_row)
                    .child(heading("Time (HH:MM, 24-hour)", colors.muted))
                    .child(
                        Input::new(&ed.clock)
                            .aria_label("Weekly time in 24-hour HH:MM")
                            .readonly(busy),
                    )
                    .child(heading("Time zone", colors.muted))
                    .child(zones)
                    .child(
                        Input::new(&ed.zone)
                            .aria_label("Weekly IANA time zone")
                            .readonly(busy),
                    )
                    .child(note(
                        colors.muted,
                        "Choose a city or enter another IANA time zone. Blank uses UTC.",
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
        let colors = ui::colors(cx);
        let danger = Theme::global(cx).danger;
        let id = ed.id.as_deref().unwrap_or_default();
        let project = project_display(&ed.path, &self.projects);
        let blocked = busy || self.schedule_block().is_some();

        colors
            .card()
            .border_color(colors.warning)
            .gap_2()
            .child(heading(
                format!("Delete {}?", ed.source_type.label()),
                colors.warning,
            ))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .whitespace_normal()
                    .child(ed.original_name.clone()),
            )
            .child(note(colors.muted, format!("Project: {project}")))
            .child(note(colors.muted, format!("ID: {id}")))
            .when(!ed.summary.is_empty(), |c| {
                c.child(note(colors.muted, ed.summary.clone()))
            })
            .child(note(colors.muted, DELETE_EFFECT))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .child(
                        colors
                            .panel_button("sched-delete-keep", busy)
                            .ghost()
                            .small()
                            .label("Keep trigger")
                            .on_click(on_action(epoch, Action::Back, cx)),
                    )
                    .child(
                        colors
                            .panel_button("sched-delete-confirm", blocked)
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(danger)
                                    .foreground(colors.error)
                                    .hover(danger.opacity(0.1))
                                    .active(danger.opacity(0.05)),
                            )
                            .small()
                            .label("Confirm delete")
                            .accessibility_label(confirm_delete_a11y(
                                &ed.original_name,
                                id,
                                &project,
                                &ed.summary,
                            ))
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
        let board = confirm_delete_a11y(
            "Reply watcher",
            "reply-1",
            "Trail Atlas (/tmp/atlas-east)",
            "Board topic #42",
        );
        assert_eq!(
            board,
            "Confirm delete Reply watcher (ID reply-1, Board topic #42 in Trail Atlas (/tmp/atlas-east)). This deletes the project’s trigger file and local settings. Board topics, chats and other files stay."
        );
        assert!(activation_effect(Source::Schedule, true).contains("immediately"));
        assert!(activation_effect(Source::Schedule, false).contains("disables"));
        assert!(activation_effect(Source::BoardReply, true).contains("from someone else"));
        assert!(
            activation_effect(Source::BoardReply, true)
                .contains("topic ID, reply ID and author only")
        );
        assert!(activation_effect(Source::BoardReply, true).contains("No replay"));
        assert!(activation_effect(Source::BoardReply, true).contains("or Board posts"));
        assert!(activation_effect(Source::BoardReply, false).contains("disables"));
    }
}
