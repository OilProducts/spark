//! Shared native and Wasm built-in agent, ACP environment, and diagnostics fields.

use crate::native_settings::{Editor, Setting, choices};
use crate::ui::{Colors, colored_heading as heading, colored_note as note};
use gpui::{AnyElement, Hsla};
use gpui_component::{h_flex, v_flex};

use super::*;

const PROGRAM_NOTE: &str = "Blank uses PATH. Spark runs this program directly on the server. Use only trusted executables.";
const PATH_NOTE: &str = "Blank restores the default. Changes require restarting Spark’s server.";
const CODEX_LOG_NOTE: &str = "Logs can contain private prompts, paths and outputs.";
const CLAUDE_MODE_NOTE: &str = "Unset normally bypasses permissions. Explicit Default uses CLI rules. Spark auto-allows ordinary tool requests. Chat Plan mode overrides this choice.";
const ENV_INHERIT_NOTE: &str = "All can expose server secrets to ACP programs, even during discovery. None omits the server’s PATH. Spark and registration variables still apply.";
const TRACE_NOTE: &str = "Separate from the Codex protocol log. Spark saves this flag, but this build does not write an agent trace.";

fn field_note(index: usize) -> &'static str {
    if index == 0 { PROGRAM_NOTE } else { PATH_NOTE }
}

fn choice_heading(setting: Setting) -> (&'static str, &'static str) {
    match setting {
        Setting::CodexLog => ("Codex protocol log", CODEX_LOG_NOTE),
        Setting::ClaudeMode => ("Permission mode", CLAUDE_MODE_NOTE),
        Setting::Environment => ("ACP environment inheritance", ENV_INHERIT_NOTE),
        Setting::Trace => ("Agent trace flag", TRACE_NOTE),
    }
}

fn choice_btn_label(label: &str, selected: bool) -> String {
    if selected {
        format!("✓ {label}")
    } else {
        label.to_owned()
    }
}

fn choice_a11y(label: &str, detail: &str, selected: bool) -> String {
    if selected {
        format!("{label}, selected. {detail}")
    } else {
        format!("{label}. {detail}")
    }
}

fn active_color(c: &Colors, status: &str) -> Hsla {
    if status.starts_with("Environment override ·") || status.starts_with("CLI override ·") {
        c.warning
    } else {
        c.muted
    }
}

impl Spark {
    pub(super) fn native_fields(&self, ed: &Editor, epoch: u64, cx: &Context<Self>) -> AnyElement {
        let c = ui::colors(cx);
        let saving = self.harness_saving();
        let mut list = v_flex()
            .id("native-fields")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&ed.scroll)
            .gap_2();

        if let Some(repair) = ed.original.repair {
            let mut kept = vec![];
            for &(setting, choice) in &ed.groups {
                let (label, detail, _) = choices(setting)[choice];
                let title = if setting == Setting::ClaudeMode {
                    "Claude permission mode"
                } else {
                    choice_heading(setting).0
                };
                let line = format!("{title} · {label}. {detail}");
                if setting == repair {
                    list = list.child(c.section("Replace one invalid setting", vec![line]));
                } else {
                    kept.push(line);
                }
            }
            kept.push("Programs, startup directories and ACP registrations stay as saved.".into());
            return list.child(c.section("Keep these settings", kept))
                .child(c.section("Before you save", vec![
                    "Discovery can run configured programs immediately. Only save if you trust them. With All, ACP programs can receive server secrets.".into(),
                    "Unset normally bypasses Claude permission checks. Spark auto-allows ordinary tool requests. Protocol logs can contain private data.".into(),
                    "Effective settings are unavailable. Server overrides may still apply. Check the result before starting new work.".into(),
                ])).into_any_element();
        }

        for (ix, field) in ed.fields.iter().enumerate() {
            let active = self.native_status(field.key);
            let item = c
                .card()
                .flex_shrink_0()
                .child(heading(field.label, c.muted))
                .child(
                    Input::new(&field.input)
                        .aria_label(format!("{}. {} {}", field.label, field_note(ix), active))
                        .readonly(saving),
                )
                .child(note(
                    if ix == 0 { c.warning } else { c.muted },
                    field_note(ix),
                ));
            list = list.child(item.child(note(active_color(&c, active), active.to_owned())));
        }

        for (group_ix, &(setting, choice)) in ed.groups.iter().enumerate() {
            let active = self.native_status(setting.key());
            let (title, summary) = choice_heading(setting);
            let options = choices(setting);
            let mut buttons = h_flex().flex_wrap().w_full().min_w_0().gap_1p5();
            for (ix, &(label, detail, _)) in options.iter().enumerate() {
                let selected = choice == ix;
                buttons = buttons.child(c.choice_button(
                    format!("native-choice:{epoch}:{group_ix}:{ix}"),
                    choice_btn_label(label, selected),
                    format!(
                        "{title}. {} {summary} {}",
                        choice_a11y(label, detail, selected),
                        active
                    ),
                    selected,
                    saving,
                    cx.listener(move |v, _: &(), _, cx| v.choose_native(epoch, group_ix, ix, cx)),
                ));
            }
            let summary_color = if matches!(setting, Setting::Environment) {
                c.warning
            } else {
                c.muted
            };
            let choice_card = c
                .card()
                .when(ed.provider.is_none(), |c| c.gap_0p5().py_2())
                .flex_shrink_0()
                .child(heading(title, c.muted))
                .child(note(summary_color, summary))
                .child(buttons)
                .child(note(c.fg, options[choice].1))
                .child(note(active_color(&c, active), active.to_owned()));
            list = list.child(choice_card);
        }

        list.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_guidance_and_choice_labels_cover_native_environment_and_trace() {
        assert!(field_note(0).contains("directly on the server"));
        assert!(field_note(0).contains("PATH"));
        assert!(field_note(1).contains("restarting Spark"));

        assert_eq!(choice_heading(Setting::CodexLog).0, "Codex protocol log");
        assert!(choice_heading(Setting::CodexLog).1.contains("prompts"));
        assert_eq!(choice_heading(Setting::ClaudeMode).0, "Permission mode");
        assert!(
            choice_heading(Setting::ClaudeMode)
                .1
                .contains("Unset normally bypasses")
        );
        assert!(
            choice_heading(Setting::ClaudeMode)
                .1
                .contains("Explicit Default")
        );

        let (env_title, env_note) = choice_heading(Setting::Environment);
        assert_eq!(env_title, "ACP environment inheritance");
        assert!(env_note.contains("server secrets") && env_note.contains("discovery"));
        assert!(env_note.contains("PATH") && env_note.contains("registration"));

        let (trace_title, trace_note) = choice_heading(Setting::Trace);
        assert_eq!(trace_title, "Agent trace flag");
        assert!(trace_note.contains("Separate from the Codex protocol log"));
        assert!(trace_note.contains("does not write an agent trace"));

        assert_eq!(choice_btn_label("Default", true), "✓ Default");
        assert_eq!(choice_btn_label("Default", false), "Default");
        assert_eq!(
            choice_a11y("Unset", "Normally bypasses permissions.", true),
            "Unset, selected. Normally bypasses permissions."
        );
        assert_eq!(
            choice_a11y("Default", "Uses CLI rules.", false),
            "Default. Uses CLI rules."
        );
    }

    #[gpui::test]
    fn overrides_stand_out_from_current_values(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                let c = ui::colors(cx);
                assert_eq!(
                    active_color(&c, "Environment override · Default"),
                    c.warning
                );
                assert_eq!(active_color(&c, "CLI override · Off"), c.warning);
                assert_eq!(active_color(&c, "In use · /path/to/override"), c.muted);
                assert_eq!(active_color(&c, "Resolved · On"), c.muted);
            }
        });
    }
}
