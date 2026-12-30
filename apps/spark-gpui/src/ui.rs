//! Shared palette, layout helpers, and direct-accessibility buttons reused
//! across GPUI panels.

use std::rc::Rc;

use gpui::{AnyElement, Hsla, Role, SharedString};
use gpui_base::A11yDisabledExt as _;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::v_flex;

use super::*;

pub(super) fn relative_time(raw: &str) -> String {
    match raw.parse() {
        Ok(stamp) => relative_time_at(stamp, &jiff::Zoned::now()),
        Err(_) => raw.to_owned(),
    }
}

pub(super) fn relative_time_at(stamp: jiff::Timestamp, now: &jiff::Zoned) -> String {
    let delta = stamp.duration_since(now.timestamp()).as_secs();
    let seconds = delta.abs();
    let span = match seconds {
        0..60 => return if delta > 0 { "in <1m" } else { "just now" }.into(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        86400..604800 => format!("{}d", seconds / 86400),
        _ => {
            let local = stamp.to_zoned(now.time_zone().clone());
            let format = if local.year() == now.year() {
                "%b %-d"
            } else {
                "%b %-d, %Y"
            };
            return local.strftime(format).to_string();
        }
    };
    if delta > 0 {
        format!("in {span}")
    } else {
        format!("{span} ago")
    }
}

#[test]
fn relative_times_use_elapsed_time_and_local_calendar_dates() {
    let now = "2026-06-10T12:00:00-04:00[-04:00]".parse().unwrap();
    for (stamp, expected) in [
        ("2026-06-10T15:59:45Z", "just now"),
        ("2026-06-10T11:56:00-04:00", "4m ago"),
        ("2026-06-10T14:00:00Z", "2h ago"),
        ("2026-06-07T16:00:00Z", "3d ago"),
        ("2026-06-10T16:00:30Z", "in <1m"),
        ("2026-06-10T16:15:00Z", "in 15m"),
        ("2026-06-10T19:00:00Z", "in 3h"),
        ("2026-05-21T01:00:00Z", "May 20"),
        ("2026-01-01T01:00:00Z", "Dec 31, 2025"),
    ] {
        assert_eq!(relative_time_at(stamp.parse().unwrap(), &now), expected);
    }
    assert_eq!(relative_time("unknown"), "unknown");
    assert_eq!(relative_time(""), "");
}

pub(super) fn chat_button(
    button: Button,
    name: impl Into<SharedString>,
    disabled: bool,
) -> AnyElement {
    button
        .accessibility_label(name)
        .disabled(disabled)
        .into_any_element()
}

#[cfg(target_family = "wasm")]
type BaseButton = browser::Control<gpui_base::Button>;
#[cfg(not(target_family = "wasm"))]
type BaseButton = gpui_base::Button;

pub(super) fn base_button(button: gpui_base::Button, label: impl Into<SharedString>) -> BaseButton {
    #[cfg(target_family = "wasm")]
    return browser::Control {
        disabled: button.is_disabled(),
        item: button,
        label: label.into(),
        kind: browser::Kind::Button,
        row: None,
        reading: None,
        track: gpui_base::Button::track_focus,
    };
    #[cfg(not(target_family = "wasm"))]
    button.accessibility_label(label)
}

pub(super) fn status(id: &'static str, text: impl Into<SharedString>) -> impl IntoElement + Styled {
    #[cfg(not(target_family = "wasm"))]
    return gpui_component::live_region::LiveRegion::new(id, text);
    #[cfg(target_family = "wasm")]
    {
        let label = text.into();
        browser::Control {
            item: div().id(id).child(label.clone()),
            label,
            kind: browser::Kind::Status,
            disabled: false,
            row: None,
            reading: None,
            track: |item, _| item,
        }
    }
}

pub(super) fn group(item: gpui::Stateful<gpui::Div>) -> impl IntoElement {
    let item = item.a11y_disabled(false);
    #[cfg(target_family = "wasm")]
    {
        let mut info = gpui::accesskit::Node::new(Role::Group);
        gpui::Element::write_a11y_info(&item, &mut info);
        if let Some(label) = info.label() {
            return browser::Control {
                item,
                label: label.to_owned().into(),
                disabled: false,
                kind: browser::Kind::Message,
                row: None,
                reading: None,
                track: InteractiveElement::track_focus,
            }
            .into_any_element();
        }
    }
    item.into_any_element()
}

pub(super) const TEXT: u32 = 0xeaeaf0;
pub(super) const MUTED: u32 = 0xa0a4b2;
pub(super) const ACCENT: u32 = 0xa6c4ff;
pub(super) const WARNING: u32 = 0xf5b96b;
pub(super) const WORKSPACE: u32 = 0x1d1e24;
pub(super) const SURFACE: u32 = 0x26282f;
pub(super) const BORDER: u32 = 0x424653;

pub(super) struct Colors {
    pub workspace: Hsla,
    pub divider: Hsla,
    pub composer: Hsla,
    pub fg: Hsla,
    pub border: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub warning: Hsla,
    pub error: Hsla,
    pub file: Hsla,
    pub selected: Hsla,
    pub hover: Hsla,
    pub drag: Hsla,
    primary: Hsla,
    focus: Hsla,
    on_focus: Hsla,
    outline: Hsla,
}

fn dark() -> Colors {
    Colors {
        workspace: rgb(WORKSPACE).into(),
        divider: rgb(0x33353d).into(),
        composer: rgb(SURFACE).into(),
        fg: rgb(TEXT).into(),
        border: rgb(BORDER).into(),
        muted: rgb(MUTED).into(),
        accent: rgb(ACCENT).into(),
        on_accent: rgb(0x10131a).into(),
        warning: rgb(WARNING).into(),
        error: rgb(0xffab99).into(),
        file: rgb(0x32353e).into(),
        selected: rgb(0x2d3345).into(),
        hover: rgb(0x272a34).into(),
        drag: rgb(0x2d374b).into(),
        primary: rgb(0x2a3244).into(),
        focus: rgb(0xffdf9e).into(),
        on_focus: rgb(0x15181e).into(),
        outline: rgb(0xffffff).into(),
    }
}

pub(super) fn colors(cx: &App) -> Colors {
    let theme = Theme::global(cx);
    if theme.is_dark() {
        return dark();
    }
    Colors {
        workspace: theme.background,
        divider: theme.border,
        composer: theme.background,
        fg: theme.foreground,
        border: theme.border,
        // Theme muted text is too faint on tinted rows in light mode.
        muted: gpui_component::neutral_600(),
        accent: gpui_component::blue_800(),
        on_accent: theme.background,
        warning: gpui_component::amber_800(),
        error: gpui_component::red_800(),
        file: theme.muted,
        selected: gpui_component::blue_100(),
        hover: theme.accent,
        // The transparent text area still paints its own placeholder during a drag.
        drag: rgb(0xf7fbff).into(),
        primary: gpui_component::blue_100(),
        focus: gpui_component::blue_800(),
        on_focus: theme.background,
        outline: theme.foreground,
    }
}

pub(super) fn colored_note(color: Hsla, text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .min_w_0()
        .max_w_full()
        .text_xs()
        .whitespace_normal()
        .text_color(color)
        .child(text.into())
}

pub(super) fn colored_heading(title: impl Into<SharedString>, color: Hsla) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(title.into())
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

impl Colors {
    pub(super) fn panel_button(&self, id: &'static str, disabled: bool) -> Button {
        // The component otherwise halves the opacity of already muted labels.
        Button::new(id)
            .disabled(disabled)
            .when(disabled, |b| b.bg(self.file).text_color(self.muted))
    }

    pub(super) fn card_btn(&self, id: String, focused: bool) -> Button {
        Button::new(SharedString::from(id))
            .ghost()
            .w_full()
            .h_auto()
            .p_3()
            .rounded_xl()
            .bg(self.composer)
            .border_1()
            .border_color(if focused { self.accent } else { self.border })
    }

    pub(super) fn card(&self) -> gpui::Div {
        v_flex()
            .w_full()
            .gap_1p5()
            .p_3()
            .rounded_xl()
            .bg(self.composer)
            .border_1()
            .border_color(self.border)
    }

    // Plain text below the fold must also be reachable without a pointer.
    pub(super) fn section(
        &self,
        title: &'static str,
        lines: Vec<String>,
    ) -> impl IntoElement + use<> {
        self.card()
            .id(title)
            .role(Role::Group)
            .aria_label(format!("{title} · {}", lines.join(" · ")))
            .tab_index(0)
            .focus_visible(|s| s.border_color(self.accent))
            .child(colored_heading(title, self.muted))
            .children(lines.into_iter().map(|line| colored_note(self.muted, line)))
            // Use the same control root as GPUI buttons to reveal Tab focus in the scroll area.
            .map(group)
    }

    pub(super) fn workspace_button(
        &self,
        id: String,
        label: impl Into<SharedString>,
        name: impl Into<SharedString>,
        disabled: bool,
        run: impl Fn(&(), &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        self.action_button(id, label, name, false, disabled, run)
            .into_any_element()
    }

    pub(super) fn choice_button(
        &self,
        id: String,
        label: impl Into<SharedString>,
        a11y: impl Into<SharedString>,
        selected: bool,
        disabled: bool,
        run: impl Fn(&(), &mut Window, &mut App) + 'static,
    ) -> BaseButton {
        self.action_button(id, label, a11y, selected, disabled, run)
            .aria_selected(selected)
    }

    pub(super) fn action_button(
        &self,
        id: String,
        label: impl Into<SharedString>,
        a11y: impl Into<SharedString>,
        selected: bool,
        disabled: bool,
        run: impl Fn(&(), &mut Window, &mut App) + 'static,
    ) -> BaseButton {
        let run = Rc::new(run);
        let a11y_run = run.clone();
        // Avoid AT-SPI click-through when rows scroll behind pinned controls.
        gpui_base::Button::new(SharedString::from(id))
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .text_xs()
            .border_color(if selected { self.accent } else { self.border })
            .when(selected, |b| b.bg(self.primary))
            // A selected policy or primary action already has an accent border.
            .focus_visible(|b| {
                b.bg(self.focus)
                    .border_color(self.outline)
                    .text_color(self.on_focus)
            })
            .hover(|b| b.border_color(self.outline))
            .disabled(disabled)
            .when(disabled, |b| b.text_color(self.muted))
            .when(!disabled, |b| {
                b.cursor_pointer()
                    .text_color(if selected { self.accent } else { self.fg })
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
            .map(|button| base_button(button, a11y))
    }

    pub(super) fn action_card(
        &self,
        id: String,
        a11y: impl Into<SharedString>,
        pressed: Option<bool>,
        disabled: bool,
        child: impl IntoElement,
        run: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let run = Rc::new(run);
        let a11y_run = run.clone();
        let selected = pressed.unwrap_or(false);
        // Avoid AT-SPI click-through or clipped coordinates on scrolled card rows.
        gpui_base::Button::new(SharedString::from(id))
            .w_full()
            .p_2p5()
            .rounded_xl()
            .bg(self.composer)
            .border_1()
            .border_color(if selected { self.accent } else { self.border })
            // Keep focus inside the scroll clip and independent of selection and hover.
            .focus_visible(|b| {
                b.shadow(vec![
                    gpui::BoxShadow::new(px(0.), px(0.), self.outline)
                        .spread_radius(px(3.))
                        .inset(),
                ])
            })
            .hover(|b| b.bg(self.hover).border_color(self.outline))
            .disabled(disabled)
            .when(disabled, |b| b.text_color(self.muted))
            .when(!disabled, |b| {
                b.cursor_pointer()
                    .text_color(self.fg)
                    .on_click(move |e, w, cx| {
                        if e.click_count() == 1 {
                            run(e.is_keyboard(), w, cx);
                        }
                    })
                    .on_a11y_action(gpui::AccessibleAction::Click, move |_, w, cx| {
                        a11y_run(false, w, cx);
                    })
            })
            .child(child)
            .map(|button| base_button(button, a11y))
            .when_some(pressed, |button, pressed| button.aria_selected(pressed))
            .into_any_element()
    }
}

#[cfg(test)]
pub(super) fn luminance(color: Hsla) -> f32 {
    let linear = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let rgb = color.to_rgb();
    0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
}

#[cfg(test)]
#[gpui::test]
fn workspace_composer_and_panel_contrast_through_theme_changes(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        configure_focus_rings(Theme::global_mut(cx));
        for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Dark] {
            Theme::change(mode, None, cx);
            let theme = Theme::global(cx);
            let c = colors(cx);
            assert_eq!(luminance(c.composer) < 0.5, mode.is_dark());
            assert_ne!(c.selected, c.composer);
            assert_eq!(luminance(c.workspace) < 0.5, mode.is_dark());
            assert_ne!(c.workspace, c.divider);
            let check_contrast = |bg, fg, minimum| {
                let (a, b) = (luminance(bg), luminance(fg));
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(
                    ratio >= minimum,
                    "{mode:?}: {fg:?} on {bg:?} has contrast {ratio:.2}"
                );
            };
            check_contrast(c.workspace, c.workspace.blend(theme.ring.opacity(0.5)), 3.0);
            let check = |bg, fg| check_contrast(bg, fg, 4.5);
            for fg in [
                c.fg,
                theme.foreground,
                c.accent,
                c.error,
                c.warning,
                c.muted,
            ] {
                check(c.workspace, fg);
            }
            for bg in [c.composer, c.drag] {
                for fg in [
                    theme.foreground,
                    theme.muted_foreground,
                    theme.secondary_foreground,
                    c.muted,
                    c.warning,
                    c.error,
                ] {
                    check(bg, fg);
                }
            }
            for bg in [c.composer, c.file, c.hover, c.selected] {
                check(bg, c.fg);
                check(bg, c.muted);
                check(bg, c.accent);
                check(bg, c.warning);
                check_contrast(bg, c.outline, 3.0);
            }
            check(c.primary, c.accent);
            check(c.primary, c.muted);
            check(c.focus, c.on_focus);
            check(
                c.composer.blend(theme.input_background()),
                theme.muted_foreground,
            );
            if mode == ThemeMode::Light {
                let edge = theme.background.blend(theme.input);
                check_contrast(theme.background, edge, 3.0);
                check_contrast(edge, theme.ring, 3.0);
                let pressed = theme.sidebar.blend(theme.button_active);
                for fg in [c.muted, c.accent, c.warning, c.error] {
                    check(pressed, fg);
                }
            }
            for bg in [c.workspace, c.composer, c.primary] {
                check_contrast(bg, c.focus, 3.0);
                check_contrast(bg, c.outline, 3.0);
            }
            check_contrast(c.composer, c.composer.blend(theme.ring.opacity(0.5)), 3.0);
            check(c.accent, c.on_accent);
            check(c.border, c.fg);
            check(c.border, c.accent);
        }
    });
}
