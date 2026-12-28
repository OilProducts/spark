//! Shared native and Wasm ACP sign-in panel for a registered signed-out agent.

use crate::acp_sign_in::{Action, Phase, SignIn};
use crate::ui::{colored_heading, colored_note, scroll_box};
use gpui::AnyElement;
use gpui_component::{h_flex, v_flex};

use super::*;

const INTERACTIVE_NOTE: &str =
    "This agent may open a browser window to finish sign-in. Spark waits up to 3 minutes.";
const TERMINAL_WARNING: &str = "POSIX shell only. Review private arguments and method values before use. Saved environment values are omitted. Spark does not run it.";
const UNSAFE_COMMAND_NOTE: &str = "This terminal command cannot be displayed safely.";
const NO_METHOD_NOTE: &str = "This agent offered no sign-in methods. Sign in with its own terminal command or edit its Environment variables, then Recheck.";
const CANCEL_WARNING: &str = "Cancelling stops all pending sign-ins for this agent ID on the server, including other clients.";

fn agent_label(name: &str, id: &str) -> String {
    let target = format!("acp:{id}");
    if name.trim().is_empty() || name == id {
        target
    } else {
        format!("{name} ({target})")
    }
}

fn method_a11y(verb: &str, number: usize, name: &str) -> String {
    format!("{verb} for method {number}: {name}")
}

fn cancel_a11y(id: &str) -> String {
    format!("Cancel all pending sign-ins for acp:{id} on the server, including other clients")
}

impl Spark {
    pub(super) fn acp_sign_in_panel(&self, s: &SignIn, cx: &Context<Self>) -> AnyElement {
        let colors = ui::colors(cx);
        let epoch = s.epoch;
        let target = format!("acp:{}", s.id);
        let who = agent_label(&s.name, &s.id);
        let run =
            |act: Action| cx.listener(move |v, _: &(), w, cx| v.acp_action(epoch, act, w, cx));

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
                    .child("ACP sign-in"),
            )
            .child(
                h_flex()
                    .gap_1()
                    .when(matches!(s.phase, Phase::Choose | Phase::Finished), |row| {
                        row.child(colors.action_button(
                            format!("acp-recheck:{epoch}"),
                            "Recheck",
                            format!("Recheck {target} and return to Models & accounts"),
                            false,
                            false,
                            run(Action::Recheck),
                        ))
                    })
                    .child(colors.action_button(
                        format!("acp-back:{epoch}"),
                        "Back",
                        if s.revealed.is_some() {
                            "Back to sign-in methods"
                        } else if s.phase == Phase::Waiting {
                            "Back to Models & accounts without cancelling sign-in"
                        } else {
                            "Back to Models & accounts"
                        },
                        false,
                        false,
                        run(Action::Back),
                    )),
            );

        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .gap_2p5()
            .child(colors.section("Agent", vec![who.clone()]));
        if let Some(msg) = s.notice
            && s.phase != Phase::Choose
        {
            body = body.child(colors.section("Status", vec![msg.to_owned()]));
        }

        match s.phase {
            Phase::Choose if s.revealed.is_some() => {
                let i = s.revealed.unwrap();
                let m = &s.methods[i];
                let mut item = colors
                    .card()
                    .child(colored_heading(format!("{}. {}", i + 1, m.name), colors.fg))
                    .child(colored_note(colors.warning, TERMINAL_WARNING));
                if let Some(cmd) = s.command(i) {
                    // Plain text only. Never add the command to an accessibility label.
                    item = item
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .whitespace_normal()
                                .child(cmd),
                        )
                        .child(h_flex().child(colors.action_button(
                            format!("acp-copy:{epoch}:{i}"),
                            "Copy command",
                            method_a11y("Copy terminal command", i + 1, &m.name),
                            true,
                            false,
                            run(Action::Copy(i)),
                        )));
                } else {
                    item = item
                        .child(colors.section("Unavailable", vec![UNSAFE_COMMAND_NOTE.to_owned()]));
                }
                body = body.child(item);
                if let Some(msg) = s.notice {
                    body = body.child(colors.section("Status", vec![msg.into()]));
                }
            }
            Phase::Choose => {
                if s.methods.is_empty() {
                    body = body.child(colors.section(
                        "No sign-in methods offered",
                        vec![NO_METHOD_NOTE.to_owned()],
                    ));
                } else {
                    body = body.child(colored_heading("Sign-in methods", colors.muted));
                    for (ix, m) in s.methods.iter().enumerate() {
                        let n = ix + 1;
                        let title = format!("{n}. {}", m.name);
                        let mut item = colors.card().child(
                            div()
                                .min_w_0()
                                .text_sm()
                                .whitespace_normal()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        );
                        if m.terminal.is_some() {
                            item = item.child(colored_note(colors.warning, TERMINAL_WARNING));
                            item = item.child(h_flex().child(colors.action_button(
                                format!("acp-reveal:{epoch}:{ix}"),
                                "Show command",
                                format!(
                                    "{}. {TERMINAL_WARNING}",
                                    method_a11y("Show terminal command", n, &m.name)
                                ),
                                false,
                                false,
                                run(Action::Reveal(ix)),
                            )));
                        } else {
                            item = item
                                .child(colored_note(colors.muted, INTERACTIVE_NOTE))
                                .child(h_flex().child(colors.action_button(
                                    format!("acp-start:{epoch}:{ix}"),
                                    "Sign in",
                                    format!(
                                        "{}. {INTERACTIVE_NOTE}",
                                        method_a11y(&format!("Sign in to {target}"), n, &m.name)
                                    ),
                                    true,
                                    false,
                                    run(Action::Start(ix)),
                                )));
                        }
                        body = body.child(item);
                    }
                }
            }
            Phase::Checking => {
                body = body.child(colors.section(
                    "Checking sign-in",
                    vec![format!("Checking the latest reported methods for {who}…")],
                ));
            }
            Phase::Waiting => {
                body = body.child(colors.section(
                    "Sign-in in progress",
                    vec![INTERACTIVE_NOTE.to_owned(), CANCEL_WARNING.to_owned()],
                ));
            }
            Phase::CancelSent => {
                body = body.child(colors.section(
                    "Waiting for sign-in result",
                    vec!["The agent may have finished before cancellation.".into()],
                ));
            }
            Phase::Cancelling => {
                body = body.child(colors.section(
                    "Cancelling sign-in",
                    vec![format!("Cancelling pending sign-ins for {target}…")],
                ));
            }
            Phase::Finished => {
                body = body.child(colors.section(
                    "Sign-in result",
                    vec![
                        s.result
                            .unwrap_or("Check finished. Use Recheck or Back to return.")
                            .to_owned(),
                    ],
                ));
            }
        }

        v_flex()
            .id("acp-sign-in-panel")
            .track_focus(&self.picker_focus)
            .bg(colors.workspace)
            .text_color(colors.fg)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            .on_key_down(cx.listener(move |v, e: &gpui::KeyDownEvent, w, cx| {
                if !e.is_held && e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                    w.prevent_default();
                    cx.stop_propagation();
                    v.acp_action(epoch, Action::Back, w, cx);
                }
            }))
            .child(header)
            .child(scroll_box(format!("acp-sign-in-scroll:{epoch}"), body))
            .when(s.phase == Phase::Waiting, |panel| {
                panel.child(
                    h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .w_full()
                        .min_w_0()
                        .justify_end()
                        .pt_2()
                        .border_t_1()
                        .border_color(colors.border)
                        .child(colors.action_button(
                            format!("acp-cancel:{epoch}"),
                            format!("Cancel all for {target}"),
                            cancel_a11y(&s.id),
                            true,
                            false,
                            run(Action::Cancel),
                        )),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_warnings_scope_agent_id_and_keep_commands_out_of_a11y() {
        assert_eq!(agent_label("Atlas", "agy-1"), "Atlas (acp:agy-1)");
        assert_eq!(agent_label("agy-1", "agy-1"), "acp:agy-1");
        assert_ne!(agent_label("Atlas", "agy-1"), agent_label("Atlas", "agy-2"));

        let reveal = method_a11y("Show terminal command", 1, "Terminal login");
        let copy = method_a11y("Copy terminal command", 1, "Terminal login");
        assert_eq!(reveal, "Show terminal command for method 1: Terminal login");
        assert_eq!(copy, "Copy terminal command for method 1: Terminal login");
        assert!(!copy.contains("--token"));

        let cancel = cancel_a11y("agy-1");
        assert!(cancel.contains("acp:agy-1") && cancel.contains("other clients"));
        assert!(TERMINAL_WARNING.contains("POSIX shell"));
        assert!(TERMINAL_WARNING.contains("private arguments"));
        assert!(TERMINAL_WARNING.contains("environment values"));
        assert!(CANCEL_WARNING.contains("all pending sign-ins"));
        assert!(INTERACTIVE_NOTE.contains("3 minutes"));
        assert!(NO_METHOD_NOTE.contains("Recheck"));
    }
}
