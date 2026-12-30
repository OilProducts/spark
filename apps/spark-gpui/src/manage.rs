//! Owner actions on the exact sidebar target, independent of the selected chat.

use crate::actions::{Action, Target};
use crate::sidebar::project_label;
use crate::ui::{colored_heading, colored_note as note};
use gpui::AnyElement;
use gpui_component::{button::ButtonCustomVariant, h_flex, v_flex};

use super::*;

#[derive(Default)]
pub(super) struct Management {
    rename: Option<Entity<InputState>>,
    pub(super) confirm: bool,
}

impl Spark {
    pub(super) fn management_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(target) = self.target.clone() else {
            return div().into_any_element();
        };
        let colors = ui::colors(cx);
        let busy = self.target_busy(&target) || self.disconnected;
        let content = match &target {
            Target::Chat(id) => self.render_chat_panel(&target, id, busy, cx),
            Target::Project(..) => self.render_project_panel(&target, busy, cx),
        };

        div()
            .bg(colors.workspace)
            .text_color(colors.fg)
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .p_6()
            .child(colors.card().max_w(px(520.)).p_5().child(content))
            .overflow_y_scrollbar()
            .id("management-panel")
            .into_any_element()
    }

    fn render_chat_panel(
        &self,
        target: &Target,
        id: &str,
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(chat) = self.chats.get(id) else {
            return empty_card("Manage chat", "This chat is no longer available.", cx);
        };
        let project = self
            .projects
            .iter()
            .find(|p| p.project_path == chat.project_path)
            .map(|p| project_label(p).to_owned())
            .unwrap_or_else(|| chat.project_path.clone());
        let project_id = if project == chat.project_path {
            project.clone()
        } else {
            format!("{project} ({})", chat.project_path)
        };
        let mut identity = if chat.handle.is_empty() {
            project_id
        } else {
            format!("@{} · {project_id}", chat.handle)
        };
        if chat.running {
            identity.push_str(" · Working…");
        }

        let mut col = card_header("Manage chat", &chat.title, identity, cx);
        if self.management.confirm {
            let warning = "Permanently delete this chat, its messages, uploaded attachments and unsent draft from Spark? Project files on disk will be kept.";
            let description = format!(
                "“{}” @{} in {}. {warning}",
                chat.title, chat.handle, chat.project_path
            );
            col = col
                .child(note(ui::colors(cx).warning, warning))
                .child(confirm_controls(target.clone(), description, busy, cx));
        } else if let Some(input) = &self.management.rename {
            let can_save = !busy && valid_rename(&input.read(cx).value(), &chat.title);
            let save_target = target.clone();
            col = col
                .child(
                    Input::new(input)
                        .aria_label("New chat title")
                        .readonly(busy),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            panel_button("manage-save-rename", !can_save, cx)
                                .primary()
                                .label(if self.pending_actions.contains_key(target) {
                                    "Saving…"
                                } else {
                                    "Save title"
                                })
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    let Some(input) = &view.management.rename else {
                                        return;
                                    };
                                    let title = input.read(cx).value().trim().to_owned();
                                    view.run_action(
                                        &save_target,
                                        Action::Rename(title),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            panel_button("manage-cancel-rename", busy, cx)
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.management.rename = None;
                                    cx.notify();
                                })),
                        ),
                );
        } else {
            let initial = chat.title.clone();
            let fork_target = target.clone();
            let owner_disabled = busy || self.api.remote.is_some();
            let fork_disabled = owner_disabled || chat.running || chat.needs_attention;
            col = col.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .child(
                        panel_button("manage-open-rename", owner_disabled, cx)
                            .label("Rename")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                let title = initial.clone();
                                let input = cx.new(|cx| {
                                    let mut s =
                                        InputState::new(window, cx).placeholder("Chat title");
                                    s.set_value(title, window, cx);
                                    s
                                });
                                cx.subscribe(&input, |_, _, event, cx| {
                                    if matches!(event, InputEvent::Change) {
                                        cx.notify();
                                    }
                                })
                                .detach();
                                input.update(cx, |s, cx| s.focus(window, cx));
                                view.management.confirm = false;
                                view.management.rename = Some(input);
                                cx.notify();
                            })),
                    )
                    .child(
                        panel_button("manage-fork-chat", fork_disabled, cx)
                            .label(
                                if matches!(self.pending_actions.get(target), Some(Action::Fork)) {
                                    "Forking…"
                                } else {
                                    "Fork"
                                },
                            )
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.run_action(&fork_target, Action::Fork, window, cx);
                            })),
                    )
                    .child(
                        panel_button("manage-delete-chat", busy, cx)
                            .ghost()
                            .label("Delete…")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.management.rename = None;
                                view.management.confirm = true;
                                cx.notify();
                            })),
                    ),
            );
        }
        col.into_any_element()
    }

    fn render_project_panel(&self, target: &Target, busy: bool, cx: &Context<Self>) -> AnyElement {
        let Some(project) = target.project(&self.projects) else {
            return empty_card(
                "Manage project",
                "This registration is no longer available.",
                cx,
            );
        };
        let path = &project.project_path;
        let label = project_label(project);
        let chats = self
            .chats
            .values()
            .filter(|c| &c.project_path == path)
            .count();
        let mut details = project.project_path.clone();
        if !project.created_at.is_empty() {
            details.push_str(&format!(" · Registered {}", project.created_at));
        }
        if project.is_favorite {
            details.push_str(" · Pinned");
        }
        if !project.folder_exists {
            details.push_str(" · Folder missing");
        }

        let mut col = card_header("Manage project", label, details, cx);
        if self.management.confirm {
            let chat_text = match chats {
                0 => "no local chats".to_owned(),
                1 => "1 local chat".to_owned(),
                n => format!("{n} local chats"),
            };
            let warning = format!(
                "Remove this project from Spark? This deletes its registration, {chat_text}, board topics and replies, and triggers. Its files, learned memory and working files will be kept."
            );
            let description = format!("“{label}” at {path}. {warning}");
            col = col
                .child(note(ui::colors(cx).warning, warning))
                .child(confirm_controls(
                    target.clone(),
                    description,
                    busy || self.project_writing(path),
                    cx,
                ));
        } else {
            let next_favorite = !project.is_favorite;
            let pin_target = target.clone();
            col = col.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .child(
                        panel_button("manage-pin-project", busy, cx)
                            .label(if project.is_favorite {
                                "Unpin project"
                            } else {
                                "Pin project"
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.run_action(
                                    &pin_target,
                                    Action::Pin(next_favorite),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        panel_button("manage-remove-project", busy, cx)
                            .ghost()
                            .label("Remove project…")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.management.confirm = true;
                                cx.notify();
                            })),
                    ),
            );
        }
        col.into_any_element()
    }
}

fn panel_button(id: &'static str, disabled: bool, cx: &App) -> Button {
    ui::colors(cx).panel_button(id, disabled).small()
}

fn card_header(
    heading: &'static str,
    title: &str,
    subtitle: String,
    cx: &Context<Spark>,
) -> gpui::Div {
    let colors = ui::colors(cx);
    v_flex()
        .gap_3()
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(colored_heading(heading, colors.muted))
                .child(
                    Button::new("manage-close")
                        .ghost()
                        .xsmall()
                        .label("Close")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.close_management(window, cx);
                        })),
                ),
        )
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_normal()
                        .child(title.to_owned()),
                )
                .child(note(colors.muted, subtitle)),
        )
}

fn empty_card(heading: &'static str, message: &'static str, cx: &Context<Spark>) -> AnyElement {
    card_header(heading, message, String::new(), cx).into_any_element()
}

fn confirm_controls(
    target: Target,
    description: String,
    busy: bool,
    cx: &Context<Spark>,
) -> impl IntoElement {
    let danger = Theme::global(cx).danger;
    let (keep_label, confirm_label, busy_label) = match target {
        Target::Chat(_) => ("Keep chat", "Delete chat", "Deleting…"),
        Target::Project(..) => ("Keep project", "Remove project", "Removing…"),
    };
    h_flex()
        .flex_wrap()
        .gap_2()
        .pt_1()
        .child(
            panel_button("manage-keep", busy, cx)
                .label(keep_label)
                .on_click(cx.listener(|view, _, _, cx| {
                    view.management.confirm = false;
                    cx.notify();
                })),
        )
        .child(
            panel_button("manage-confirm", busy, cx)
                .custom(
                    ButtonCustomVariant::new(cx)
                        .color(danger)
                        .foreground(ui::colors(cx).error)
                        .hover(danger.opacity(0.1))
                        .active(danger.opacity(0.05)),
                )
                .label(if busy { busy_label } else { confirm_label })
                .accessibility_label(format!("{confirm_label} {description}"))
                .on_click(cx.listener(move |view, _, window, cx| {
                    let action = match target {
                        Target::Chat(_) => Action::Delete,
                        Target::Project(..) => Action::Remove,
                    };
                    view.run_action(&target, action, window, cx);
                })),
        )
}

fn valid_rename(input: &str, current: &str) -> bool {
    let trimmed = input.trim();
    slash::valid_title(input) && trimmed != current.trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn tab_reveals_management_actions_in_both_directions(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (tx, rx) = std::sync::mpsc::channel();
        let _sub = cx.update(|cx| {
            cx.observe_new::<gpui::ScrollHandle>(move |s, _, _| tx.send(s.clone()).unwrap())
        });
        let window = cx.add_window(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |view, cx| {
                view.live = None;
                view.chats.entry("a".into()).or_default().title = "Trail survey ".repeat(120);
                view.manage(Target::Chat("a".into()), w, cx);
                view.management.confirm = true;
            });
            Root::new(app, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_window_resize(window.into(), size(px(650.), px(420.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("tab"); // Close
        cx.simulate_keystrokes("tab"); // Keep chat
        let panel = rx
            .try_iter()
            .find(|s| s.max_offset().y > s.bounds().size.height)
            .expect("overflowing Manage panel");
        // The panel and card leave 45px beyond the first and last controls.
        assert!(panel.max_offset().y + panel.offset().y <= px(45.));
        cx.simulate_keystrokes("shift-tab");
        assert!(-panel.offset().y <= px(45.));
    }

    #[test]
    fn rename_requires_a_non_empty_changed_title() {
        assert!(!valid_rename("   ", "Plan route"));
        assert!(!valid_rename("  Plan route  ", "Plan route"));
        assert!(valid_rename("New title", "Plan route"));
    }
}
