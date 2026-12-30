//! Shared native and Wasm read-only local Usage, Chat status, and Bundled skills panels
//! with Tab-accessible sections at 650×420+.

use crate::ui::{Colors, colored_heading, colored_note};
use crate::usage::{Limit, Plan, Provider, Usage};
use gpui::{AnyElement, Hsla, Role, SharedString, relative};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};

use super::*;

const SKILLS_HINT: &str = "Ask the agent to use a skill by name in a normal message (for example, \"Use the verify skill to check this change\").";

const BUNDLED_SKILLS: &[(&str, &str)] = &[
    (
        "audit-remediation",
        "Triage and resolve findings from an audit in batches.",
    ),
    (
        "bug-report",
        "Reproduce a defect, fix the cause and check the repair.",
    ),
    (
        "catch-up",
        "Recover decisions and commitments after an interruption.",
    ),
    (
        "coordinator",
        "Direct other chats and check their work without editing files yourself.",
    ),
    ("council", "Compare independent judgments on a decision."),
    (
        "delegate",
        "Give another conversation a specific contribution to own.",
    ),
    (
        "focused-pr",
        "Deliver a single focused pull request with independent review.",
    ),
    (
        "pr-evidence",
        "Capture and review screenshots, video and test results for a pull request.",
    ),
    (
        "pr-pipeline",
        "Coordinate a multi-PR effort across parallel branches and worktrees.",
    ),
    (
        "research-and-evaluation",
        "Compare options and test the recommendation against evidence.",
    ),
    (
        "simplicity-audit",
        "Check whether findings or a codebase area have a simpler design.",
    ),
    ("takeover", "Transfer responsibility between conversations."),
    ("triage", "Sort incoming messages and requests by priority."),
    ("verify", "Check a result before relying on it."),
];

fn meter_track(c: &Colors, cx: &App) -> Hsla {
    if Theme::global(cx).is_dark() {
        rgb(0x353944).into()
    } else {
        c.border
    }
}

fn meter_color(c: &Colors, percent: f64) -> Hsla {
    if percent >= 90.0 {
        c.error
    } else if percent >= 70.0 {
        c.warning
    } else {
        c.accent
    }
}

fn countdown(seconds: i64) -> Option<String> {
    let minutes = (seconds + 30) / 60;
    match seconds {
        ..=0 => None,
        1..60 => Some("<1m".into()),
        _ if minutes >= 1440 => Some(format!("{}d {}h", minutes / 1440, minutes % 1440 / 60)),
        _ if minutes >= 60 => Some(format!("{}h {}m", minutes / 60, minutes % 60)),
        _ => Some(format!("{minutes}m")),
    }
}

fn limit_detail(limit: &Limit) -> String {
    let pct = limit.used_percent.round() as u8;
    match limit.reset.as_deref().and_then(|s| triggers::utc(s).ok()) {
        Some(reset) => format!("{pct}% used · reset {reset}"),
        None => format!("{pct}% used"),
    }
}

fn relative_detail(limit: &Limit) -> String {
    #[cfg(target_family = "wasm")]
    let now = (js_sys::Date::now() / 1000.) as i64;
    #[cfg(not(target_family = "wasm"))]
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if let Some(reset) = &limit.reset
        && let Ok(at) =
            time::OffsetDateTime::parse(reset, &time::format_description::well_known::Rfc3339)
        && let Some(left) = countdown(at.unix_timestamp() - now)
    {
        return format!(
            "{}% used · resets in {left}",
            limit.used_percent.round() as u8
        );
    }
    limit_detail(limit)
}

const REFRESHING_NOTE: &str = "Last reported · refreshing…";

fn plan_message(c: &Colors, plan: &Plan, refreshing: bool) -> Option<(Hsla, &'static str)> {
    match plan {
        Plan::Checking => Some((c.muted, "Checking plan limits…")),
        Plan::Unavailable => Some((c.muted, "Plan limits unavailable.")),
        Plan::Failed => Some((c.error, "Could not check plan limits. Refresh to retry.")),
        Plan::Reported(limits) if limits.is_empty() && refreshing => Some((
            c.muted,
            "No subscription plan limits reported. Last reported · refreshing…",
        )),
        Plan::Reported(limits) if limits.is_empty() => {
            Some((c.muted, "No subscription plan limits reported."))
        }
        Plan::Reported(_) => None,
    }
}

fn provider_status_a11y(name: &str, message: &str) -> String {
    format!("{name} · {message}")
}

fn window_a11y(provider_name: &str, limit: &Limit, refreshing: bool) -> String {
    if refreshing {
        format!(
            "{provider_name} · {}: {} · {REFRESHING_NOTE}",
            limit.label,
            limit_detail(limit)
        )
    } else {
        format!("{provider_name} · {}: {}", limit.label, limit_detail(limit))
    }
}

fn provider_card(c: &Colors, track: Hsla, ix: usize, provider: &Provider) -> AnyElement {
    if let Some((color, message)) = plan_message(c, &provider.plan, provider.refreshing) {
        return c
            .card()
            .id(SharedString::from(format!("usage-provider:{ix}")))
            .role(Role::Group)
            .aria_label(provider_status_a11y(&provider.name, message))
            .tab_index(0)
            .focus_visible(|s| s.border_color(c.accent))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(provider.name.clone()),
            )
            .child(colored_note(color, message))
            .map(ui::group)
            .into_any_element();
    }

    let Plan::Reported(limits) = &provider.plan else {
        unreachable!();
    };
    let mut col = c.card();
    if provider.refreshing {
        col = col.child(colored_note(c.muted, REFRESHING_NOTE));
    }
    for (win_ix, limit) in limits.iter().enumerate() {
        // Focus each window row individually so Tab reveals every window at 650×420.
        col = col.child(
            v_flex()
                .id(SharedString::from(format!("usage-win:{ix}:{win_ix}")))
                .role(Role::Group)
                .aria_label(window_a11y(&provider.name, limit, provider.refreshing))
                .tab_index(0)
                .rounded_md()
                .p_1()
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(|s| s.border_color(c.accent))
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .flex_wrap()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .text_xs()
                                .whitespace_normal()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("{} · {}", provider.name, limit.label)),
                        )
                        .child(colored_note(c.muted, relative_detail(limit))),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.))
                        .rounded_full()
                        .bg(track)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative((limit.used_percent / 100.0) as f32))
                                .rounded_full()
                                .bg(meter_color(c, limit.used_percent)),
                        ),
                )
                .map(ui::group),
        );
    }
    col.into_any_element()
}

impl Spark {
    pub(super) fn usage_panel(&self, cx: &Context<Self>) -> AnyElement {
        let Some(usage) = self.usage.as_ref() else {
            return div().into_any_element();
        };
        let c = ui::colors(cx);
        let title = match usage {
            Usage::Limits { .. } => "Usage",
            Usage::Status { .. } => "Chat status",
            Usage::Skills => "Bundled skills",
        };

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
                    .child(title),
            )
            .child(
                h_flex()
                    .gap_1()
                    .when(self.showing_limits(), |row| {
                        row.child(
                            Button::new("usage-refresh")
                                .ghost()
                                .xsmall()
                                .label("Refresh")
                                .accessibility_label("Refresh usage")
                                .disabled(self.disconnected)
                                .on_click(cx.listener(|v, event: &gpui::ClickEvent, w, cx| {
                                    if event.click_count() == 1 {
                                        v.picker_focus.focus(w, cx);
                                        v.refresh_usage(cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("usage-close")
                            .ghost()
                            .xsmall()
                            .label("Close")
                            .accessibility_label(format!("Close {}", title.to_lowercase()))
                            .on_click(cx.listener(|v, event: &gpui::ClickEvent, w, cx| {
                                if event.click_count() == 1 {
                                    v.close_usage(w, cx);
                                }
                            })),
                    ),
            );

        let mut body = v_flex().w_full().gap_2p5();
        match usage {
            Usage::Limits { providers, .. } => {
                for (title, lines) in self.usage_lines() {
                    body = body.child(c.section(title, lines));
                }
                body = body.child(colored_heading("Plan limits", c.muted));
                let track = meter_track(&c, cx);
                for (ix, provider) in providers.iter().enumerate() {
                    body = body.child(provider_card(&c, track, ix, provider));
                }
            }
            Usage::Status { .. } => {
                for (title, lines) in self.status_lines(cx) {
                    body = body.child(c.section(title, lines));
                }
            }
            Usage::Skills => {
                body = body.child(c.section("How to use", vec![SKILLS_HINT.to_owned()]));
                for &(name, summary) in BUNDLED_SKILLS {
                    body = body.child(c.section(name, vec![summary.to_owned()]));
                }
            }
        }

        v_flex()
            .id(title)
            .bg(c.workspace)
            .text_color(c.fg)
            .flex_initial()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            .child(header)
            .child(
                div()
                    .flex_initial()
                    .min_h_0()
                    .min_w_0()
                    .child(body)
                    .overflow_y_scrollbar()
                    .id("usage-scroll"),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn meters_and_plan_messages_follow_the_theme(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                let c = &ui::colors(cx);
                let track = ui::luminance(meter_track(c, cx));
                for (percent, expected) in [
                    (69.9, c.accent),
                    (70.0, c.warning),
                    (89.9, c.warning),
                    (90.0, c.error),
                ] {
                    let fill = meter_color(c, percent);
                    assert_eq!(fill, expected);
                    let bar = ui::luminance(fill);
                    assert!((bar.max(track) + 0.05) / (bar.min(track) + 0.05) >= 3.0);
                }
                check_plan_messages(c);
            }
        });
    }

    fn check_plan_messages(c: &Colors) {
        let (checking_color, checking) = plan_message(c, &Plan::Checking, false).unwrap();
        assert_eq!(checking_color, c.muted);
        assert_eq!(
            provider_status_a11y("Codex", checking),
            "Codex · Checking plan limits…"
        );
        let (_, unavailable) = plan_message(c, &Plan::Unavailable, false).unwrap();
        assert_eq!(
            provider_status_a11y("Claude Code", unavailable),
            "Claude Code · Plan limits unavailable."
        );
        let (fail_color, failed) = plan_message(c, &Plan::Failed, false).unwrap();
        assert_eq!(fail_color, c.error);
        assert_eq!(
            provider_status_a11y("Codex", failed),
            "Codex · Could not check plan limits. Refresh to retry."
        );
        let (_, empty) = plan_message(c, &Plan::Reported(Vec::new()), false).unwrap();
        assert_eq!(
            provider_status_a11y("Codex", empty),
            "Codex · No subscription plan limits reported."
        );
        let (_, empty_refreshing) = plan_message(c, &Plan::Reported(Vec::new()), true).unwrap();
        assert!(empty_refreshing.contains(REFRESHING_NOTE));
    }

    #[test]
    fn reset_countdown() {
        assert_eq!(countdown(-1), None);
        for (seconds, expected) in [
            (59, "<1m"),
            (2700, "45m"),
            (7500, "2h 5m"),
            (273600, "3d 4h"),
        ] {
            assert_eq!(countdown(seconds).as_deref(), Some(expected));
        }
    }

    #[test]
    fn window_labels_include_usage_reset_and_refresh_state() {
        let with_reset = Limit {
            label: "5-hour window".into(),
            used_percent: 72.4,
            reset: Some("2026-12-27T05:00:00Z".into()),
        };
        let without_reset = Limit {
            label: "Weekly window".into(),
            used_percent: 18.6,
            reset: None,
        };
        assert_eq!(
            window_a11y("Claude Code", &with_reset, false),
            "Claude Code · 5-hour window: 72% used · reset 2026-12-27 05:00:00 UTC"
        );
        assert_eq!(
            window_a11y("Claude Code", &without_reset, false),
            "Claude Code · Weekly window: 19% used"
        );
        assert_eq!(
            window_a11y("Claude Code", &without_reset, true),
            "Claude Code · Weekly window: 19% used · Last reported · refreshing…"
        );
    }

    #[test]
    fn lists_all_bundled_skills_once() {
        assert_eq!(BUNDLED_SKILLS.len(), 14);
        let names: std::collections::BTreeSet<&str> =
            BUNDLED_SKILLS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names.len(), 14);
        assert!(!names.contains("How to use"));
        assert!(
            BUNDLED_SKILLS
                .iter()
                .all(|(n, d)| !n.is_empty() && !d.is_empty())
        );
        assert!(SKILLS_HINT.contains("skill by name"));
    }
}
