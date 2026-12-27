//! Shared native and Wasm built-in Codex and Claude Code settings fields.

use crate::auth::Provider;
use crate::graph_view::{MUTED, WARNING, note};
use crate::harnesses_view::action;
use crate::native_settings::{Editor, choices};
use crate::triggers_view::{card, heading};
use gpui::AnyElement;
use gpui_component::{h_flex, v_flex};

use super::*;

const TEXT: u32 = 0xeaeaf0;
const PROGRAM_NOTE: &str = "Blank uses PATH. Spark runs this program directly on the server. Use only trusted executables.";
const PATH_NOTE: &str = "Blank restores the default. Changes require restarting Spark’s server.";
const CODEX_LOG_NOTE: &str = "Logs can contain private prompts, paths and outputs.";
const CLAUDE_MODE_NOTE: &str = "Unset normally bypasses permissions. Explicit Default uses CLI rules. Spark auto-allows ordinary tool requests. Chat Plan mode overrides this choice.";

fn field_note(index: usize) -> &'static str {
    if index == 0 { PROGRAM_NOTE } else { PATH_NOTE }
}

fn choice_heading(provider: Provider) -> (&'static str, &'static str) {
    match provider {
        Provider::Codex => ("Codex protocol log", CODEX_LOG_NOTE),
        Provider::Claude => ("Permission mode", CLAUDE_MODE_NOTE),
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

fn active_color(status: &str) -> u32 {
    if status.starts_with("Environment override ·") || status.starts_with("CLI override ·") {
        WARNING
    } else {
        MUTED
    }
}

impl Spark {
    pub(super) fn native_fields(&self, ed: &Editor, epoch: u64, cx: &Context<Self>) -> AnyElement {
        let saving = self.sending;
        let mut list = v_flex()
            .id("native-fields")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&ed.scroll)
            .gap_2();

        for (ix, field) in ed.fields.iter().enumerate() {
            let active = self.native_status(field.key);
            let item = card()
                .flex_shrink_0()
                .child(heading(field.label, MUTED))
                .child(
                    Input::new(&field.input)
                        .aria_label(format!("{}. {} {}", field.label, field_note(ix), active))
                        .readonly(saving),
                )
                .child(note(if ix == 0 { WARNING } else { MUTED }, field_note(ix)));
            list = list.child(item.child(note(active_color(active), active.to_owned())));
        }
        let active = self.native_status(ed.choice_key);
        let (title, summary) = choice_heading(ed.provider);
        let options = choices(ed.provider);
        let mut buttons = h_flex().flex_wrap().w_full().min_w_0().gap_1p5();
        for (ix, &(label, detail, _)) in options.iter().enumerate() {
            let selected = ed.choice == ix;
            buttons = buttons.child(action(
                format!("native-choice:{epoch}:{ix}"),
                choice_btn_label(label, selected),
                format!(
                    "{title}. {} {summary} {}",
                    choice_a11y(label, detail, selected),
                    active
                ),
                selected,
                saving,
                cx.listener(move |v, _: &(), _, cx| v.choose_native(epoch, ix, cx)),
            ));
        }

        let choice_card = card()
            .flex_shrink_0()
            .child(heading(title, MUTED))
            .child(note(MUTED, summary))
            .child(buttons)
            .child(note(TEXT, options[ed.choice].1))
            .child(note(active_color(active), active.to_owned()));
        list.child(choice_card).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_guidance_and_choice_labels_distinguish_selected_and_overrides() {
        assert!(field_note(0).contains("directly on the server"));
        assert!(field_note(0).contains("PATH"));
        assert!(field_note(1).contains("restarting Spark"));

        assert_eq!(choice_heading(Provider::Codex).0, "Codex protocol log");
        assert!(choice_heading(Provider::Codex).1.contains("prompts"));
        assert_eq!(choice_heading(Provider::Claude).0, "Permission mode");
        assert!(
            choice_heading(Provider::Claude)
                .1
                .contains("Unset normally bypasses")
        );
        assert!(
            choice_heading(Provider::Claude)
                .1
                .contains("Explicit Default")
        );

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

        assert_eq!(active_color("Environment override · Default"), WARNING);
        assert_eq!(active_color("In use · /path/to/override"), MUTED);
    }
}
