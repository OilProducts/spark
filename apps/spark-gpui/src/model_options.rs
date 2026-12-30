//! Compact "More options" disclosure for native secondary controls, ACP
//! session controls, and read-only legacy harness modes.

use super::*;

const SESSION_NOTE: &str = "Session controls · changes apply from the next turn";

pub(super) fn unavailable_value(control: &Control) -> Option<&str> {
    let selected = control.selected.as_deref()?;
    (!control.choices.iter().any(|(id, _)| id == selected)).then_some(selected)
}

fn unavailable_count(controls: &[Control]) -> usize {
    controls
        .iter()
        .filter(|control| unavailable_value(control).is_some())
        .count()
}

fn more_options_open(override_open: Option<bool>, controls: &[Control]) -> bool {
    override_open.unwrap_or_else(|| unavailable_count(controls) > 0)
}

fn option_button_id(key: &OptionKey, value: Option<&str>) -> String {
    format!("model-more-{key:?}-{value:?}")
}

fn choice_a11y(label: &str, display: &str, selected: bool) -> String {
    let suffix = if selected { " (selected)" } else { "" };
    format!("{label}: {display}{suffix}")
}

fn active_items(controls: &[Control]) -> Vec<String> {
    controls
        .iter()
        .filter_map(|control| {
            let selected = control.selected.as_deref()?;
            let display = control
                .choices
                .iter()
                .find(|(id, _)| id == selected)
                .map(|(_, label)| label.as_str());
            Some(match display {
                Some(label) => format!("{}: {label}", control.label),
                None => format!("{}: {selected} (not offered now)", control.label),
            })
        })
        .collect()
}

fn toggle_copy(controls: &[Control], open: bool) -> (String, String) {
    let arrow = if open { "▾" } else { "▸" };
    let state = if open { "expanded" } else { "collapsed" };
    let unavailable = unavailable_count(controls);
    let active = active_items(controls);

    let caption_summary = if unavailable > 0 {
        Some(format!("{unavailable} unavailable"))
    } else if !open && !active.is_empty() {
        Some(active.join(" · "))
    } else {
        None
    };
    let caption = match caption_summary {
        Some(summary) => format!("{arrow} More options · {summary}"),
        None => format!("{arrow} More options"),
    };

    let a11y = if unavailable > 0 {
        format!(
            "More options, {state}. {unavailable} unavailable: {}",
            active.join(" · ")
        )
    } else if !active.is_empty() {
        format!("More options, {state}. {}", active.join(" · "))
    } else {
        format!("More options, {state}")
    };
    (caption, a11y)
}

fn unavailable_warning(control: &Control, saved: &str) -> String {
    format!(
        "Current: {saved} (not offered now). Choose {} to clear.",
        control.default_label
    )
}

fn legacy_modes_note(modes: &[String]) -> String {
    format!("Harness modes (set by the harness): {}", modes.join(", "))
}

impl Spark {
    pub(super) fn more_options(
        &self,
        picker: &ModelPicker,
        controls: Vec<Control>,
        modes: Vec<String>,
        disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let c = ui::colors(cx);
        let open = more_options_open(picker.more, &controls);
        let has_unavailable = unavailable_count(&controls) > 0;
        let (toggle_caption, toggle_a11y) = toggle_copy(&controls, open);

        let toggle = c.action_button(
            "model-more-options".into(),
            toggle_caption,
            toggle_a11y,
            open || has_unavailable,
            self.model_saving(),
            cx.listener(move |view, _, _, cx| {
                if let Some(p) = view.picker.as_mut() {
                    p.more = Some(!open);
                }
                cx.notify();
            }),
        );

        let mut section = v_flex()
            .id("model-more-options-section")
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(c.border)
            .child(h_flex().flex_wrap().child(toggle.aria_expanded(open)));

        if open {
            let mut content = v_flex().gap_2();
            let mut shown_session_note = false;

            for control in controls {
                if matches!(control.key, OptionKey::Session(_)) && !shown_session_note {
                    shown_session_note = true;
                    content = content.child(note_line(c.muted, SESSION_NOTE));
                }

                let mut row = h_flex().flex_wrap().gap_1p5();
                let choices = control
                    .choices
                    .iter()
                    .map(|(id, name)| (Some(id.as_str()), name.as_str()));
                for (id, display) in std::iter::once((None, control.default_label)).chain(choices) {
                    let selected = control.selected.as_deref() == id;
                    let key = control.key.clone();
                    let value = id.map(str::to_owned);
                    row = row.child(c.choice_button(
                        option_button_id(&key, id),
                        if selected {
                            format!("✓ {display}")
                        } else {
                            display.to_owned()
                        },
                        choice_a11y(&control.label, display, selected),
                        selected,
                        disabled,
                        cx.listener(move |view, _, w, cx| {
                            view.choose_option(&key, value.as_deref(), w, cx)
                        }),
                    ));
                }

                let mut block = v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.muted)
                            .whitespace_normal()
                            .child(control.label.clone()),
                    )
                    .child(row);

                if let Some(saved) = unavailable_value(&control) {
                    block = block.child(note_line(c.warning, unavailable_warning(&control, saved)));
                }
                content = content.child(block);
            }

            if !modes.is_empty() {
                content = content.child(note_line(c.muted, legacy_modes_note(&modes)));
            }

            section = section.child(content);
        }

        section.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(
        key: OptionKey,
        label: &str,
        default_label: &'static str,
        choices: &[(&str, &str)],
        selected: Option<&str>,
    ) -> Control {
        Control {
            key,
            label: label.into(),
            default_label,
            choices: choices
                .iter()
                .map(|(id, name)| ((*id).into(), (*name).into()))
                .collect(),
            selected: selected.map(Into::into),
        }
    }

    #[test]
    fn auto_expands_on_unavailable_selection_and_honors_explicit_toggle() {
        let offered = vec![control(
            OptionKey::Summary,
            "Summary",
            "Default",
            &[("concise", "Concise"), ("detailed", "Detailed")],
            Some("detailed"),
        )];
        assert_eq!(unavailable_count(&offered), 0);
        assert!(!more_options_open(None, &offered));
        assert!(more_options_open(Some(true), &offered));

        let stale = vec![control(
            OptionKey::Session("Mode/ID".into()),
            "Approval (Mode/ID)",
            "Harness default",
            &[("Ask", "Manual · Ask first")],
            Some("gone"),
        )];
        assert_eq!(unavailable_count(&stale), 1);
        assert!(more_options_open(None, &stale));
        assert!(!more_options_open(Some(false), &stale));
        assert_eq!(
            unavailable_warning(&stale[0], "gone"),
            "Current: gone (not offered now). Choose Harness default to clear."
        );
    }

    #[test]
    fn toggle_copy_shows_active_or_unavailable_summary() {
        let long_label = "Automatic · Very Long Group Option Description With A Long Name";
        let controls = vec![
            control(
                OptionKey::Tier,
                "Service tier",
                "Standard",
                &[("fast", "Fast")],
                Some("fast"),
            ),
            control(
                OptionKey::Session("Mode/ID".into()),
                "Approval (Mode/ID)",
                "Harness default",
                &[("Auto/Edit", long_label)],
                Some("Auto/Edit"),
            ),
        ];
        let (caption, a11y) = toggle_copy(&controls, false);
        assert!(caption.starts_with("▸ More options · "));
        assert!(caption.contains(long_label));
        assert!(a11y.contains("More options, collapsed."));
        assert!(a11y.contains("Service tier: Fast"));
        assert!(a11y.contains(long_label));

        let stale = vec![control(
            OptionKey::Tier,
            "Service tier",
            "Standard",
            &[("fast", "Fast")],
            Some("ultrafast"),
        )];
        let (stale_caption, stale_a11y) = toggle_copy(&stale, true);
        assert_eq!(stale_caption, "▾ More options · 1 unavailable");
        assert!(stale_a11y.contains("1 unavailable: Service tier: ultrafast (not offered now)"));
    }

    #[test]
    fn button_ids_are_stable_and_collision_free_and_a11y_exposes_names_and_ids() {
        let ids = [
            option_button_id(&OptionKey::Summary, None),
            option_button_id(&OptionKey::Session("summary".into()), None),
            option_button_id(&OptionKey::Session("a-b".into()), Some("c")),
            option_button_id(&OptionKey::Session("a".into()), Some("b-c")),
            option_button_id(&OptionKey::Session("Mode/ID".into()), None),
            option_button_id(&OptionKey::Session("Mode/ID".into()), Some("")),
        ];
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());

        assert_eq!(
            choice_a11y("Service tier", "Fast", true),
            "Service tier: Fast (selected)"
        );
        assert_eq!(
            choice_a11y(
                "Approval (Mode/ID)",
                "Automatic · Auto edit (Auto/Edit)",
                false
            ),
            "Approval (Mode/ID): Automatic · Auto edit (Auto/Edit)"
        );
        assert_eq!(
            legacy_modes_note(&["Plan".into(), "Code".into()]),
            "Harness modes (set by the harness): Plan, Code"
        );
    }
}
