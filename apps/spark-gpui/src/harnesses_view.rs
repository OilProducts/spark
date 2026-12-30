//! Shared native and Wasm Models & accounts view for local built-in,
//! registered, and server-detected ACP agents.

use crate::harnesses::{Kind, Panel, Review, Row};
use crate::ui::{colored_heading as heading, colored_note as note, scroll_box};
use gpui::{AnyElement, Role, SharedString};
use gpui_component::{h_flex, v_flex};

use super::*;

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

impl Spark {
    pub(super) fn harnesses_panel(&self, cx: &Context<Self>) -> AnyElement {
        let Some(panel) = self.harnesses.as_ref() else {
            return div().into_any_element();
        };
        if let Some(s) = &self.acp_sign_in {
            if panel.login {
                return self.acp_sign_in_panel(s, cx);
            }
            let c = ui::colors(cx);
            return v_flex()
                .bg(c.workspace)
                .text_color(c.fg)
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(h_flex().p_1().child(c.action_button(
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
                    false,
                    cx.listener(|v, _: &(), w, cx| {
                        if let Some(p) = &mut v.harnesses {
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
        let c = ui::colors(cx);
        let epoch = panel.epoch;
        let saving = self.harness_saving();
        let checking = panel.checking();
        let repair = panel
            .agents
            .as_ref()
            .and_then(|a| a.native.as_ref())
            .is_some_and(|s| s.repair.is_some());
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
                        .child(c.action_button(
                            format!("environment:{epoch}"),
                            if repair {
                                "Review repair"
                            } else {
                                "Environment"
                            },
                            if repair {
                                "Review repair of agent settings"
                            } else {
                                "Agent environment and diagnostics"
                            },
                            false,
                            saving || panel.loading() || panel.agents.is_none(),
                            cx.listener(move |v, _: &(), w, cx| v.open_native(epoch, None, w, cx)),
                        ))
                        .child(c.action_button(
                            format!("harnesses-add:{epoch}"),
                            "Add ACP",
                            "Add ACP agent manually",
                            true,
                            saving || panel.loading() || panel.agents.is_none(),
                            cx.listener(move |v, _: &(), w, cx| v.open_editor(epoch, None, w, cx)),
                        ))
                        .child(c.action_button(
                            format!("harnesses-recheck:{epoch}"),
                            if checking { "Checking…" } else { "Recheck" },
                            "Recheck local agents",
                            false,
                            saving || checking,
                            cx.listener(move |v, _: &(), w, cx| v.recheck_harnesses(epoch, w, cx)),
                        ))
                        .child(c.action_button(
                            format!("harnesses-close:{epoch}"),
                            "Close",
                            "Close Models & accounts",
                            false,
                            false,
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
            .bg(c.workspace)
            .text_color(c.fg)
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            .child(header)
            .child(content)
            .into_any_element()
    }

    fn harness_list(&self, panel: &Panel, cx: &Context<Self>) -> AnyElement {
        let c = ui::colors(cx);
        let epoch = panel.epoch;
        let saving = self.harness_saving();
        let disabled = saving || panel.loading();
        let mut body = v_flex().w_full().min_w_0().gap_2p5();
        if saving {
            body = body.child(c.section("Status", vec!["Saving agent changes…".into()]));
        } else if let Some(msg) = panel.notice {
            body = body.child(c.section("Status", vec![msg.to_owned()]));
        }
        if panel.rows.is_empty() && panel.loading() {
            body = body.child(note(c.muted, "Checking local agents…"));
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
            body = body.child(heading(title, c.muted));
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
                    .focus_visible(|s| s.border_color(c.accent))
                    .child(
                        div()
                            .min_w_0()
                            .text_sm()
                            .whitespace_normal()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.fg)
                            .child(who.clone()),
                    )
                    .child(note(c.muted, row.status.clone()));
                if !row.capabilities.is_empty() {
                    info = info.child(note(
                        c.muted,
                        format!("Capabilities: {}", row.capabilities.join(", ")),
                    ));
                }
                if row.methods.is_some() {
                    let id = row.id.clone();
                    info = info.child(h_flex().child(c.action_button(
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
                    c.action_button(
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
                    c.card().child(
                        h_flex()
                            .flex_wrap()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .child(info.map(ui::group))
                            .when(row.kind == Kind::Builtin, |r| {
                                let provider = if row.id == "codex" {
                                    auth::Provider::Codex
                                } else {
                                    auth::Provider::Claude
                                };
                                r.child(c.action_button(
                                    format!("sign-in:{epoch}:{ix}"),
                                    "Sign in…",
                                    format!("Sign in to {}", provider.label()),
                                    false,
                                    saving || self.disconnected,
                                    cx.listener(move |v, _: &(), w, cx| {
                                        v.open_auth(provider, w, cx)
                                    }),
                                ))
                                .child(c.action_button(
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
                                r.child(c.action_button(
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
        let c = ui::colors(cx);
        let epoch = panel.epoch;
        let saving = self.harness_saving();
        let is_add = review.command.is_some();
        let name = &review.name;
        let who = identity(name, &review.id);
        let mut body = v_flex().w_full().min_w_0().gap_2p5().child(c.section(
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
                c.choice_button(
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
                .child(c.section("Detected command", vec![cmd.clone()]))
                .child(
                    c.card()
                        .child(heading("Permission requests", c.muted))
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_1p5()
                                .child(policy_btn(false, "Allow (default)", ALLOW_NOTE))
                                .child(policy_btn(true, "Deny", DENY_NOTE)),
                        )
                        .child(note(
                            if review.deny { c.warning } else { c.muted },
                            if review.deny { DENY_NOTE } else { ALLOW_NOTE },
                        )),
                );
        } else {
            body = body.child(c.section("Before removing", vec![REMOVE_WARNING.to_owned()]));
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
                    .border_color(c.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when_some(panel.notice, |el, msg| el.child(note(c.warning, msg))),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(c.action_button(
                                format!("harnesses-cancel:{epoch}"),
                                "Cancel",
                                "Cancel agent change",
                                false,
                                saving,
                                cx.listener(move |v, _: &(), w, cx| {
                                    v.close_harnesses(epoch, w, cx)
                                }),
                            ))
                            .child(c.action_button(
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
