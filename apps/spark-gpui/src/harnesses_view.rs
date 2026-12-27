//! Shared native and Wasm Models & accounts view for local built-in,
//! registered, and server-detected ACP agents.

use std::rc::Rc;

use crate::graph_view::{ACCENT, BORDER, MUTED, WARNING, note};
use crate::harnesses::{Kind, Panel, Review, Row};
use crate::triggers_view::{card, heading, section};
use gpui::{AnyElement, Role, SharedString};
use gpui_base::A11yDisabledExt as _;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};

use super::*;

const TEXT: u32 = 0xeaeaf0;
pub(super) const ALLOW_NOTE: &str = "Allow once when offered, otherwise allow always.";
pub(super) const DENY_NOTE: &str = "Refuse every permission request.";
const REMOVE_WARNING: &str = "Saved settings for this registration will be deleted. Chats using it will stop working until it is added again.";

fn identity(name: &str, id: &str) -> String {
    if name.trim().is_empty() || name == id {
        id.to_owned()
    } else {
        format!("{name} ({id})")
    }
}

fn row_a11y(row: &Row) -> String {
    let who = identity(&row.name, &row.id);
    if row.capabilities.is_empty() {
        format!("{who} · {}", row.status)
    } else {
        format!(
            "{who} · {} · Capabilities: {}",
            row.status,
            row.capabilities.join(", ")
        )
    }
}

fn confirm_a11y(review: &Review) -> String {
    let who = identity(&review.name, &review.id);
    if review.command.is_some() {
        format!(
            "Confirm adding detected agent {who} ({})",
            if review.deny { "Deny" } else { "Allow" }
        )
    } else {
        format!("Confirm removing registered agent {who}")
    }
}

pub(super) fn action(
    id: String,
    label: impl Into<SharedString>,
    a11y: impl Into<SharedString>,
    selected: bool,
    disabled: bool,
    run: impl Fn(&(), &mut Window, &mut App) + 'static,
) -> AnyElement {
    let run = Rc::new(run);
    let a11y_run = run.clone();
    // Avoid AT-SPI click-through when rows scroll behind pinned controls.
    gpui_base::Button::new(SharedString::from(id))
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .text_xs()
        .border_color(rgb(if selected { ACCENT } else { BORDER }))
        .when(selected, |b| b.bg(rgb(0x2a3244)))
        // A selected policy or primary action already has an accent border.
        .focus_visible(|b| {
            b.bg(rgb(0xffdf9e))
                .border_color(rgb(0xffffff))
                .text_color(rgb(0x15181e))
        })
        .hover(|b| b.border_color(rgb(0xffffff)))
        .accessibility_label(a11y.into())
        .disabled(disabled)
        .when(disabled, |b| b.text_color(rgb(MUTED)))
        .when(!disabled, |b| {
            b.cursor_pointer()
                .text_color(rgb(if selected { ACCENT } else { TEXT }))
                .on_click(move |e, w, cx| {
                    if e.click_count() == 1 {
                        run(&(), w, cx);
                    }
                })
                .on_a11y_action(gpui::AccessibleAction::Click, move |_, w, cx| {
                    a11y_run(&(), w, cx);
                })
        })
        .max_w_full()
        .child(div().min_w_0().whitespace_normal().child(label.into()))
        .into_any_element()
}

pub(super) fn scroll_box(id: String, body: impl IntoElement) -> AnyElement {
    div()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .child(body)
        .overflow_y_scrollbar()
        .id(SharedString::from(id))
        .into_any_element()
}

impl Spark {
    pub(super) fn harnesses_panel(&self, cx: &Context<Self>) -> AnyElement {
        let Some(panel) = self.harnesses.as_ref() else {
            return div().into_any_element();
        };
        if let Some(s) = &self.acp_sign_in {
            if panel.login {
                return self.acp_sign_in_panel(s, cx);
            }
            return v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(h_flex().p_1().child(action(
                    format!("resume-acp:{}", s.epoch),
                    format!(
                        "{} · acp:{}",
                        if s.phase == acp_sign_in::Phase::Finished {
                            "Sign-in result"
                        } else {
                            "Signing in…"
                        },
                        s.id
                    ),
                    format!("View sign-in for acp:{}", s.id),
                    true,
                    self.sending,
                    cx.listener(|v, _: &(), w, cx| {
                        if let Some(p) = &mut v.harnesses
                            && !v.sending
                        {
                            p.login = true;
                            v.picker_focus.focus(w, cx);
                            cx.notify();
                        }
                    }),
                )))
                .child(self.registrations(panel, cx))
                .into_any_element();
        }
        self.registrations(panel, cx)
    }

    fn registrations(&self, panel: &Panel, cx: &Context<Self>) -> AnyElement {
        if let Some(ed) = &self.harness_editor {
            return self.harness_editor_panel(ed, panel.epoch, cx);
        }
        let epoch = panel.epoch;
        let saving = self.sending;
        let header = h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .w_full()
            .items_center()
            .justify_between()
            .gap_1p5()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Models & accounts"),
            )
            .when(panel.review.is_none(), |row| {
                row.child(
                    h_flex()
                        .gap_1()
                        .child(action(
                            format!("environment:{epoch}"),
                            "Environment",
                            "Agent environment and diagnostics",
                            false,
                            saving || panel.loading() || panel.agents.is_none(),
                            cx.listener(move |v, _: &(), w, cx| v.open_native(epoch, None, w, cx)),
                        ))
                        .child(action(
                            format!("harnesses-add:{epoch}"),
                            "Add ACP",
                            "Add ACP agent manually",
                            true,
                            saving || panel.loading() || panel.agents.is_none(),
                            cx.listener(move |v, _: &(), w, cx| v.open_editor(epoch, None, w, cx)),
                        ))
                        .child(action(
                            format!("harnesses-recheck:{epoch}"),
                            if panel.loading() {
                                "Checking…"
                            } else {
                                "Recheck"
                            },
                            "Recheck local agents",
                            false,
                            saving || panel.loading(),
                            cx.listener(move |v, _: &(), w, cx| v.recheck_harnesses(epoch, w, cx)),
                        ))
                        .child(action(
                            format!("harnesses-close:{epoch}"),
                            "Close",
                            "Close Models & accounts",
                            false,
                            saving,
                            cx.listener(move |v, _: &(), w, cx| v.close_harnesses(epoch, w, cx)),
                        )),
                )
            });

        let content = match panel.review.as_ref() {
            Some(review) => self.harness_review(panel, review, cx),
            None => self.harness_list(panel, cx),
        };
        v_flex()
            .id("harnesses-panel")
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            .on_key_down(cx.listener(move |v, e: &gpui::KeyDownEvent, w, cx| {
                if !v.sending
                    && !e.is_held
                    && e.keystroke.key == "escape"
                    && !e.keystroke.modifiers.modified()
                {
                    w.prevent_default();
                    cx.stop_propagation();
                    v.close_harnesses(epoch, w, cx);
                }
            }))
            .child(header)
            .child(content)
            .into_any_element()
    }

    fn harness_list(&self, panel: &Panel, cx: &Context<Self>) -> AnyElement {
        let epoch = panel.epoch;
        let disabled = self.sending || panel.loading();
        let mut body = v_flex().w_full().min_w_0().gap_2p5();
        if let Some(msg) = panel.notice {
            body = body.child(section("Status", vec![msg.to_owned()]));
        }
        if panel.rows.is_empty() && panel.loading() {
            body = body.child(note(MUTED, "Checking local agents…"));
        }
        for (kind, title) in [
            (Kind::Builtin, "Built-in agents"),
            (Kind::Registered, "Registered ACP agents"),
            (Kind::Detected, "Detected on the server"),
        ] {
            let mut rows = panel
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.kind == kind)
                .peekable();
            if rows.peek().is_none() {
                continue;
            }
            body = body.child(heading(title, MUTED));
            for (ix, row) in rows {
                let who = identity(&row.name, &row.id);
                let mut info = v_flex()
                    .id(SharedString::from(format!("harness-info:{epoch}:{ix}")))
                    .role(Role::Group)
                    .aria_label(row_a11y(row))
                    .tab_index(0)
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .rounded_md()
                    .p_0p5()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible(|s| s.border_color(rgb(ACCENT)))
                    .child(
                        div()
                            .min_w_0()
                            .text_sm()
                            .whitespace_normal()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child(who.clone()),
                    )
                    .child(note(MUTED, row.status.clone()));
                if !row.capabilities.is_empty() {
                    info = info.child(note(
                        MUTED,
                        format!("Capabilities: {}", row.capabilities.join(", ")),
                    ));
                }
                if row.methods.is_some() {
                    let id = row.id.clone();
                    info = info.child(h_flex().child(action(
                        format!("harnesses-sign-in:{epoch}:{ix}"),
                        "Sign in…",
                        format!("Sign in to {who} · acp:{id}"),
                        true,
                        disabled || self.acp_sign_in.is_some(),
                        cx.listener(move |v, _: &(), w, cx| v.open_acp_sign_in(epoch, &id, w, cx)),
                    )));
                }
                let btn = row.actionable().then(|| {
                    let is_add = row.kind == Kind::Detected;
                    let target = row.id.clone();
                    action(
                        format!(
                            "harnesses-{}:{epoch}:{ix}",
                            if is_add { "add" } else { "remove" }
                        ),
                        if is_add { "Add" } else { "Remove" },
                        if is_add {
                            format!("Add detected {who}")
                        } else {
                            format!("Remove {who}")
                        },
                        false,
                        disabled,
                        cx.listener(move |v, _: &(), w, cx| {
                            v.review_harness(epoch, &target, w, cx)
                        }),
                    )
                });
                body = body.child(
                    card().child(
                        h_flex()
                            .flex_wrap()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .child(info.a11y_disabled(false))
                            .when(row.kind == Kind::Builtin, |r| {
                                let provider = if row.id == "codex" {
                                    auth::Provider::Codex
                                } else {
                                    auth::Provider::Claude
                                };
                                r.child(action(
                                    format!("builtin:{epoch}:{ix}"),
                                    "Settings",
                                    format!("{} settings", provider.label()),
                                    false,
                                    disabled,
                                    cx.listener(move |v, _: &(), w, cx| {
                                        v.open_native(epoch, Some(provider), w, cx)
                                    }),
                                ))
                            })
                            .when(row.actionable() && row.kind == Kind::Registered, |r| {
                                let target = row.id.clone();
                                r.child(action(
                                    format!("harnesses-edit:{epoch}:{ix}"),
                                    "Edit",
                                    format!("Edit {who}"),
                                    false,
                                    disabled,
                                    cx.listener(move |v, _: &(), w, cx| {
                                        v.open_editor(epoch, Some(&target), w, cx)
                                    }),
                                ))
                            })
                            .when_some(btn, |r, b| r.child(b)),
                    ),
                );
            }
        }
        scroll_box(format!("harnesses-scroll:{epoch}"), body)
    }

    fn harness_review(&self, panel: &Panel, review: &Review, cx: &Context<Self>) -> AnyElement {
        let epoch = panel.epoch;
        let saving = self.sending;
        let is_add = review.command.is_some();
        let name = &review.name;
        let who = identity(name, &review.id);
        let mut body = v_flex().w_full().min_w_0().gap_2p5().child(section(
            if is_add {
                "Add detected ACP agent"
            } else {
                "Remove registered ACP agent"
            },
            vec![who.clone(), format!("Provider ID · acp:{}", review.id)],
        ));

        if let Some(cmd) = review.command.as_ref() {
            let policy_btn = |deny: bool, label: &'static str, detail: &'static str| {
                let selected = review.deny == deny;
                action(
                    format!(
                        "harnesses-policy-{}:{epoch}",
                        if deny { "deny" } else { "allow" }
                    ),
                    if selected {
                        format!("✓ {label}")
                    } else {
                        label.into()
                    },
                    format!(
                        "{label}{} for {who}. {detail}",
                        if selected { ", selected" } else { "" }
                    ),
                    selected,
                    saving,
                    cx.listener(move |v, _: &(), _, cx| v.deny_harness(epoch, deny, cx)),
                )
            };
            body = body
                .child(section("Detected command", vec![cmd.clone()]))
                .child(
                    card()
                        .child(heading("Permission requests", MUTED))
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_1p5()
                                .child(policy_btn(false, "Allow (default)", ALLOW_NOTE))
                                .child(policy_btn(true, "Deny", DENY_NOTE)),
                        )
                        .child(note(
                            if review.deny { WARNING } else { MUTED },
                            if review.deny { DENY_NOTE } else { ALLOW_NOTE },
                        )),
                );
        } else {
            body = body.child(section("Before removing", vec![REMOVE_WARNING.to_owned()]));
        }

        let confirm_label = match (saving, is_add) {
            (true, true) => "Adding…",
            (true, false) => "Removing…",
            (false, true) => "Add agent",
            (false, false) => "Remove agent",
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_2()
            .child(scroll_box(format!("harnesses-review:{epoch}"), body))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .flex_wrap()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when_some(panel.notice, |el, msg| el.child(note(WARNING, msg))),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(action(
                                format!("harnesses-cancel:{epoch}"),
                                "Cancel",
                                "Cancel agent change",
                                false,
                                saving,
                                cx.listener(move |v, _: &(), w, cx| {
                                    v.close_harnesses(epoch, w, cx)
                                }),
                            ))
                            .child(action(
                                format!(
                                    "harnesses-confirm-{}:{epoch}",
                                    if is_add { "add" } else { "remove" }
                                ),
                                confirm_label,
                                confirm_a11y(review),
                                true,
                                saving || panel.loading(),
                                cx.listener(move |v, _: &(), w, cx| {
                                    v.confirm_harness(epoch, w, cx)
                                }),
                            )),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colliding_names_show_plain_ids_and_review_copy_states_effects() {
        let reg = Row {
            id: "agy-1".into(),
            name: "Atlas".into(),
            kind: Kind::Registered,
            status: "Ready".into(),
            methods: None,
            capabilities: vec!["Model choice", "Plan mode"],
        };
        let det = Row {
            id: "agy-2".into(),
            name: "Atlas".into(),
            kind: Kind::Detected,
            status: "Detected on the server".into(),
            methods: None,
            capabilities: Vec::new(),
        };
        assert_ne!(row_a11y(&reg), row_a11y(&det));
        assert!(row_a11y(&reg).contains("Atlas (agy-1)"));
        assert!(row_a11y(&reg).contains("Capabilities: Model choice, Plan mode"));

        let add = Review {
            name: "Atlas".into(),
            id: "agy-2".into(),
            command: Some(r#"["agy","acp"]"#.into()),
            deny: true,
        };
        assert!(confirm_a11y(&add).contains("Atlas (agy-2) (Deny)"));
        assert!(ALLOW_NOTE.contains("Allow once") && ALLOW_NOTE.contains("allow always"));
        assert!(DENY_NOTE.contains("Refuse"));

        let remove = Review {
            name: "Atlas".into(),
            id: "agy-1".into(),
            command: None,
            deny: false,
        };
        assert!(confirm_a11y(&remove).contains("removing registered agent Atlas (agy-1)"));
        assert!(
            REMOVE_WARNING.contains("Saved settings")
                && REMOVE_WARNING.contains("until it is added again")
        );
    }
}
