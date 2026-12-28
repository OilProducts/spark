//! Shared native and Wasm manual ACP harness registration and editor view.

use crate::harness_editor::{Draft, Edit, Editor, PRESETS};
use crate::harnesses_view::{ALLOW_NOTE, DENY_NOTE};
use crate::ui::{colored_heading as heading, colored_note as note, scroll_box};
use gpui::{AnyElement, Role};
use gpui_component::{h_flex, scroll::ScrollableElement as _, v_flex};

use super::*;

const PROGRAM_WARNING: &str =
    "Spark runs this program directly on the server. Only add programs you trust.";
const ARGS_LINE_NOTE: &str = "One argument per line. Put secrets in Environment below.";
const ARGS_JSON_NOTE: &str = "JSON string array for existing blank or multiline arguments. Put secrets in Environment below.";
const ENV_NOTE: &str = "Saved values stay hidden. Replace to change one, or Remove to delete it.";

fn args_help(json_args: bool) -> (&'static str, &'static str) {
    if json_args {
        ("Arguments as JSON string array", ARGS_JSON_NOTE)
    } else {
        ("Arguments, one per line", ARGS_LINE_NOTE)
    }
}

fn env_labels(ix: usize) -> (String, String, String, String, String) {
    let n = ix + 1;
    (
        format!("Environment variable {n} name"),
        format!("Environment variable {n} value"),
        format!("Replace value for environment variable {n}"),
        format!("Keep saved value for environment variable {n}"),
        format!("Remove environment variable {n}"),
    )
}

fn save_label(existing: bool, saving: bool) -> &'static str {
    match (saving, existing) {
        (true, true) => "Saving…",
        (true, false) => "Adding…",
        (false, true) => "Save",
        (false, false) => "Add agent",
    }
}

impl Spark {
    pub(super) fn harness_editor_panel(
        &self,
        draft: &Draft,
        epoch: u64,
        cx: &Context<Self>,
    ) -> AnyElement {
        let c = ui::colors(cx);
        let saving = self.harness_saving();
        let repairing = matches!(draft, Draft::Native(ed) if ed.original.repair.is_some());
        let (discard, existing, title, scroll) = match draft {
            Draft::Acp(ed) => (
                ed.discard,
                ed.existing.is_some(),
                (if ed.existing.is_some() {
                    "Edit ACP agent"
                } else {
                    "Add ACP agent"
                })
                .to_owned(),
                &ed.scroll,
            ),
            Draft::Native(ed) => (
                ed.discard,
                true,
                ed.provider.map_or_else(
                    || "Environment & diagnostics".to_owned(),
                    |provider| format!("{} settings", provider.label()),
                ),
                &ed.scroll,
            ),
        };
        let result = self.editor_change(cx);
        let error = self.harnesses.as_ref().and_then(|p| p.notice);
        let notice = match (error, result.as_ref().err()) {
            (Some(warning), Some(blocker)) => Some(format!("{warning} {blocker}")),
            (Some(warning), None) => Some(warning.to_owned()),
            (None, blocker) => blocker.map(|s| s.to_string()),
        };
        let run =
            |edit: Edit| cx.listener(move |v, _: &(), w, cx| v.edit_harness(epoch, edit, w, cx));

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
                    .child(if discard {
                        "Discard changes?".to_owned()
                    } else if repairing {
                        "Review agent settings repair".to_owned()
                    } else {
                        title
                    }),
            )
            .when(!discard, |row| {
                row.child(c.action_button(
                    format!("harness-ed-recheck:{epoch}"),
                    "Recheck",
                    "Recheck agent settings",
                    false,
                    saving,
                    run(Edit::Recheck),
                ))
            });

        let content = if discard {
            v_flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .gap_2()
                .child(scroll_box(
                    format!("harness-ed-discard-scroll:{epoch}"),
                    v_flex().w_full().min_w_0().gap_2p5().child(c.section(
                        "Unsaved edits",
                        vec!["Discard these unsaved changes?".into()],
                    )),
                ))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .w_full()
                        .justify_end()
                        .gap_1p5()
                        .pt_2()
                        .border_t_1()
                        .border_color(c.border)
                        .child(c.action_button(
                            format!("harness-ed-keep-editing:{epoch}"),
                            "Keep editing",
                            "Keep editing",
                            false,
                            saving,
                            run(Edit::Cancel),
                        ))
                        .child(c.action_button(
                            format!("harness-ed-discard:{epoch}"),
                            "Discard changes",
                            "Discard unsaved changes",
                            true,
                            saving,
                            run(Edit::Discard),
                        )),
                )
                .into_any_element()
        } else {
            let fields = match draft {
                Draft::Native(ed) => self.native_fields(ed, epoch, cx),
                Draft::Acp(ed) => self.acp_fields(ed, epoch, cx),
            };

            v_flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .gap_2()
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(fields)
                        .vertical_scrollbar(scroll),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(c.border)
                        .child(
                            div()
                                .id("agent-editor-status")
                                .flex_1()
                                .min_w_0()
                                .when_some(notice, |el, msg| {
                                    el.role(Role::Status)
                                        .aria_label(msg.clone())
                                        .child(note(c.warning, msg))
                                }),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(c.action_button(
                                    format!("harness-ed-cancel:{epoch}"),
                                    "Cancel",
                                    "Cancel agent edit",
                                    false,
                                    saving,
                                    run(Edit::Cancel),
                                ))
                                .child(c.action_button(
                                    format!("harness-ed-save:{epoch}"),
                                    if repairing && !saving { "Save repair" } else { save_label(existing, saving) },
                                    if repairing {
                                        "Save repair. Configured programs can run immediately during discovery."
                                    } else if existing {
                                        "Save agent changes"
                                    } else {
                                        "Add ACP agent"
                                    },
                                    true,
                                    saving || result.is_err(),
                                    run(Edit::Save),
                                )),
                        ),
                )
                .into_any_element()
        };

        v_flex()
            .id("harness-editor-panel")
            .bg(c.workspace)
            .text_color(c.fg)
            .track_focus(&self.picker_focus)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            // Capture unmodified Escape only so text fields keep normal keys.
            .capture_key_down(cx.listener(move |v, e: &gpui::KeyDownEvent, w, cx| {
                if !v.harness_saving()
                    && !e.is_held
                    && e.keystroke.key == "escape"
                    && !e.keystroke.modifiers.modified()
                {
                    w.prevent_default();
                    cx.stop_propagation();
                    v.edit_harness(epoch, Edit::Cancel, w, cx);
                }
            }))
            .child(header)
            .child(content)
            .into_any_element()
    }
    fn acp_fields(&self, ed: &Editor, epoch: u64, cx: &Context<Self>) -> AnyElement {
        let c = ui::colors(cx);
        let saving = self.harness_saving();
        let run = |edit| cx.listener(move |v, _: &(), w, cx| v.edit_harness(epoch, edit, w, cx));
        let mut body = v_flex().w_full().min_w_0().gap_2p5();
        if ed.templates(cx) {
            let mut row = h_flex().flex_wrap().w_full().min_w_0().gap_1();
            for (ix, &(_, name, _)) in PRESETS.iter().enumerate() {
                row = row.child(c.action_button(
                    format!("harness-ed-tpl:{epoch}:{ix}"),
                    name,
                    format!("Use {name} template"),
                    false,
                    saving,
                    run(Edit::Template(ix)),
                ));
            }
            body = body.child(
                c.card()
                    .child(heading("Start from a template", c.muted))
                    .child(row),
            );
        }

        if let Some(id) = ed.existing.as_ref() {
            body =
                body.child(c.section("Agent ID", vec![id.clone(), "This ID is permanent.".into()]));
        } else {
            body = body.child(
                    c.card()
                        .child(heading("ID", c.muted))
                        .child(Input::new(&ed.id).aria_label("Agent ID. Start with a lowercase letter or digit. Up to 64 lowercase letters, digits, hyphens and underscores.").readonly(saving))
                        .child(note(
                            c.muted,
                            "Lowercase letters, digits, '-' or '_'. Can't be changed later.",
                        )),
                );
        }

        let (args_a11y, args_note) = args_help(ed.json_args);
        body = body
            .child(
                c.card().child(heading("Name", c.muted)).child(
                    Input::new(&ed.name)
                        .aria_label("Agent name")
                        .readonly(saving),
                ),
            )
            .child(
                c.card()
                    .child(heading("Program", c.muted))
                    .child(
                        Input::new(&ed.executable)
                            .aria_label(format!("Program path or command. {PROGRAM_WARNING}"))
                            .readonly(saving),
                    )
                    .child(note(c.warning, PROGRAM_WARNING)),
            )
            .child(
                c.card()
                    .child(heading("Arguments", c.muted))
                    .child(
                        Textarea::new(&ed.args)
                            .aria_label(format!("{args_a11y}. Keep secrets in Environment."))
                            .readonly(saving),
                    )
                    .child(note(c.muted, args_note)),
            );

        // Direct children 1..=env.len() let Add and Replace reveal the entire variable.
        let mut fields = v_flex()
            .id("editor-fields")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&ed.scroll)
            .gap_2()
            .child(
                body.flex_shrink_0()
                    .child(heading("Environment", c.muted))
                    .child(note(c.muted, ENV_NOTE)),
            );
        for (ix, var) in ed.env.iter().enumerate() {
            let (key_a11y, val_a11y, replace_a11y, keep_a11y, remove_a11y) = env_labels(ix);
            let mut buttons = h_flex().flex_wrap().items_center().gap_1();
            if var.hidden {
                buttons = buttons
                    .child(note(c.muted, "Value hidden"))
                    .child(c.action_button(
                        format!("replace:{epoch}:{ix}"),
                        "Replace",
                        replace_a11y,
                        false,
                        saving,
                        run(Edit::Replace(ix)),
                    ));
            } else if var.saved {
                buttons = buttons.child(c.action_button(
                    format!("keep:{epoch}:{ix}"),
                    "Keep saved",
                    keep_a11y,
                    false,
                    saving,
                    run(Edit::Keep(ix)),
                ));
            }
            fields = fields.child(
                c.card()
                    .flex_shrink_0()
                    .child(
                        Input::new(&var.key)
                            .aria_label(key_a11y)
                            .readonly(saving || var.saved),
                    )
                    .when(!var.hidden, |r| {
                        r.child(Input::new(&var.value).aria_label(val_a11y).readonly(saving))
                    })
                    .child(buttons.child(c.action_button(
                        format!("remove:{epoch}:{ix}"),
                        "Remove",
                        remove_a11y,
                        false,
                        saving,
                        run(Edit::Remove(ix)),
                    ))),
            );
        }
        fields = fields.child(c.action_button(
            format!("harness-ed-env-add:{epoch}"),
            "Add variable",
            "Add environment variable",
            false,
            saving,
            run(Edit::AddVariable),
        ));

        let policy_btn = |deny: bool, label: &'static str, detail: &'static str| {
            let selected = ed.deny == deny;
            c.action_button(
                format!(
                    "harness-ed-policy-{}:{epoch}",
                    if deny { "deny" } else { "allow" }
                ),
                if selected {
                    format!("✓ {label}")
                } else {
                    label.into()
                },
                format!(
                    "{label}{}. {detail}",
                    if selected { ", selected" } else { "" }
                ),
                selected,
                saving,
                run(Edit::Policy(deny)),
            )
        };

        fields = fields.child(
            c.card()
                .flex_shrink_0()
                .child(heading("Permission requests", c.muted))
                .child(note(
                    if ed.deny { c.warning } else { c.muted },
                    if ed.deny { DENY_NOTE } else { ALLOW_NOTE },
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1p5()
                        .child(policy_btn(false, "Allow (default)", ALLOW_NOTE))
                        .child(policy_btn(true, "Deny", DENY_NOTE)),
                ),
        );

        fields.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_labels_warnings_and_arg_modes_keep_secrets_private() {
        let (line_a11y, line_note) = args_help(false);
        let (json_a11y, json_note) = args_help(true);
        assert!(line_a11y.contains("one per line") && line_note.contains("Environment"));
        assert!(json_a11y.contains("JSON string array") && json_note.contains("Environment"));
        assert!(PROGRAM_WARNING.contains("directly on the server"));
        assert!(ENV_NOTE.contains("Saved values stay hidden"));

        let first = env_labels(0);
        let second = env_labels(1);
        assert_eq!(first.0, "Environment variable 1 name");
        assert_eq!(first.1, "Environment variable 1 value");
        assert_eq!(first.2, "Replace value for environment variable 1");
        assert_eq!(first.3, "Keep saved value for environment variable 1");
        assert_eq!(first.4, "Remove environment variable 1");
        assert_ne!(first, second);
    }
}
