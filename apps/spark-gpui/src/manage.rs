//! Owner actions on the exact sidebar target, independent of the selected chat.

use crate::actions::{Action, Target};
use crate::sidebar::project_label;
use gpui::{AnyElement, SharedString};
use gpui_component::{h_flex, v_flex};

use super::*;

const MUTED: u32 = 0xa0a4b2;
const WARNING: u32 = 0xf5b96b;

#[derive(Default)]
pub(super) struct Management {
    rename: Option<Entity<InputState>>,
    pub(super) confirm: bool,
}

fn note(color: u32, text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_xs()
        .whitespace_normal()
        .text_color(rgb(color))
        .child(text.into())
}

impl Spark {
    pub(super) fn management_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(target) = self.target.clone() else {
            return div().into_any_element();
        };
        let busy = self.action_pending || self.sending || self.disconnected;
        let content = match &target {
            Target::Chat(id) => self.render_chat_panel(&target, id, busy, cx),
            Target::Project(..) => self.render_project_panel(&target, busy, cx),
        };

        div()
            .id("management-panel")
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_6()
            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !view.action_pending {
                    view.close_management(window, cx);
                }
            }))
            .child(
                div()
                    .max_w(px(520.))
                    .p_5()
                    .rounded_xl()
                    .bg(rgb(0x26282f))
                    .border_1()
                    .border_color(rgb(0x424653))
                    .child(content),
            )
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

        let mut col = card_header(
            "Manage chat",
            &chat.title,
            identity,
            self.action_pending,
            cx,
        );
        if self.management.confirm {
            let warning = "Permanently delete this chat, its messages, uploaded attachments and unsent draft from Spark? Project files on disk will be kept.";
            let description = format!(
                "“{}” @{} in {}. {warning}",
                chat.title, chat.handle, chat.project_path
            );
            col = col.child(note(WARNING, warning)).child(confirm_controls(
                target.clone(),
                description,
                busy,
                cx,
            ));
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
                            Button::new("manage-save-rename")
                                .primary()
                                .small()
                                .label(if self.action_pending {
                                    "Saving…"
                                } else {
                                    "Save title"
                                })
                                .disabled(!can_save)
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
                            Button::new("manage-cancel-rename")
                                .ghost()
                                .small()
                                .label("Cancel")
                                .disabled(self.action_pending)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.management.rename = None;
                                    cx.notify();
                                })),
                        ),
                );
        } else {
            let initial = chat.title.clone();
            let fork_target = target.clone();
            col = col.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .child(
                        Button::new("manage-open-rename")
                            .small()
                            .label("Rename")
                            .disabled(busy)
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
                        Button::new("manage-fork-chat")
                            .small()
                            .label(if self.action_pending {
                                "Forking…"
                            } else {
                                "Fork"
                            })
                            .disabled(busy)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.run_action(&fork_target, Action::Fork, window, cx);
                            })),
                    )
                    .child(
                        Button::new("manage-delete-chat")
                            .ghost()
                            .small()
                            .label("Delete…")
                            .disabled(busy)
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

        let mut col = card_header("Manage project", label, details, self.action_pending, cx);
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
            col = col.child(note(WARNING, warning)).child(confirm_controls(
                target.clone(),
                description,
                busy,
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
                        Button::new("manage-pin-project")
                            .small()
                            .label(if project.is_favorite {
                                "Unpin project"
                            } else {
                                "Pin project"
                            })
                            .disabled(busy)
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
                        Button::new("manage-remove-project")
                            .ghost()
                            .small()
                            .label("Remove project…")
                            .disabled(busy)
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

fn card_header(
    heading: &'static str,
    title: &str,
    subtitle: String,
    pending: bool,
    cx: &Context<Spark>,
) -> gpui::Div {
    v_flex()
        .gap_3()
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(MUTED))
                        .child(heading),
                )
                .child(
                    Button::new("manage-close")
                        .ghost()
                        .xsmall()
                        .label("Close")
                        .disabled(pending)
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
                .child(note(MUTED, subtitle)),
        )
}

fn empty_card(heading: &'static str, message: &'static str, cx: &Context<Spark>) -> AnyElement {
    card_header(heading, message, String::new(), false, cx).into_any_element()
}

fn confirm_controls(
    target: Target,
    description: String,
    busy: bool,
    cx: &Context<Spark>,
) -> impl IntoElement {
    let (keep_label, confirm_label, busy_label) = match target {
        Target::Chat(_) => ("Keep chat", "Delete chat", "Deleting…"),
        Target::Project(..) => ("Keep project", "Remove project", "Removing…"),
    };
    h_flex()
        .flex_wrap()
        .gap_2()
        .pt_1()
        .child(
            Button::new("manage-keep")
                .small()
                .label(keep_label)
                .disabled(busy)
                .on_click(cx.listener(|view, _, _, cx| {
                    view.management.confirm = false;
                    cx.notify();
                })),
        )
        .child(
            Button::new("manage-confirm")
                .danger()
                .small()
                .label(if busy { busy_label } else { confirm_label })
                .accessibility_label(format!("{confirm_label} {description}"))
                .disabled(busy)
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

    #[test]
    fn rename_requires_a_non_empty_changed_title() {
        assert!(!valid_rename("   ", "Plan route"));
        assert!(!valid_rename("  Plan route  ", "Plan route"));
        assert!(valid_rename("New title", "Plan route"));
    }
}
