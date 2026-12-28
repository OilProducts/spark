//! Shared palette, layout helpers, and direct-accessibility buttons reused
//! across GPUI panels.

use std::rc::Rc;

use gpui::{AnyElement, Hsla, Role, SharedString};
use gpui_base::A11yDisabledExt as _;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::v_flex;

use super::*;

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
}

pub(super) fn colors(cx: &App) -> Colors {
    let theme = Theme::global(cx);
    let color = |dark, light| {
        if theme.is_dark() {
            rgb(dark).into()
        } else {
            light
        }
    };
    Colors {
        workspace: color(WORKSPACE, theme.background),
        divider: color(0x33353d, theme.border),
        composer: color(SURFACE, theme.background),
        fg: color(TEXT, theme.foreground),
        border: color(BORDER, theme.border),
        // Theme muted text is too faint on tinted rows in light mode.
        muted: color(MUTED, gpui_component::neutral_600()),
        accent: color(ACCENT, gpui_component::blue_800()),
        on_accent: color(0x10131a, theme.background),
        warning: color(WARNING, gpui_component::amber_800()),
        error: color(0xffab99, gpui_component::red_800()),
        file: color(0x32353e, theme.muted),
        selected: color(0x2d3345, gpui_component::blue_100()),
        hover: color(0x272a34, theme.accent),
        // The transparent text area still paints its own placeholder during a drag.
        drag: color(0x2d374b, rgb(0xf7fbff).into()),
    }
}

pub(super) fn note(color: u32, text: impl Into<SharedString>) -> impl IntoElement {
    colored_note(rgb(color).into(), text)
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

pub(super) fn heading(title: impl Into<SharedString>, color: u32) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(title.into())
}

pub(super) fn card() -> gpui::Div {
    v_flex()
        .w_full()
        .gap_1p5()
        .p_3()
        .rounded_xl()
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(BORDER))
}

// Plain text below the fold must also be reachable without a pointer.
pub(super) fn section(title: &'static str, lines: Vec<String>) -> impl IntoElement {
    card()
        .id(title)
        .role(Role::Group)
        .aria_label(format!("{title} · {}", lines.join(" · ")))
        .tab_index(0)
        .focus_visible(|s| s.border_color(rgb(ACCENT)))
        .child(heading(title, MUTED))
        .children(lines.into_iter().map(|line| note(MUTED, line)))
        // Use the same control root as GPUI buttons to reveal Tab focus in the scroll area.
        .a11y_disabled(false)
}

pub(super) fn card_btn(id: String, focused: bool) -> Button {
    Button::new(SharedString::from(id))
        .ghost()
        .w_full()
        .h_auto()
        .p_3()
        .rounded_xl()
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(if focused { ACCENT } else { BORDER }))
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

pub(super) fn action(
    id: String,
    label: impl Into<SharedString>,
    a11y: impl Into<SharedString>,
    selected: bool,
    disabled: bool,
    run: impl Fn(&(), &mut Window, &mut App) + 'static,
) -> AnyElement {
    action_button(id, label, a11y, selected, disabled, run).into_any_element()
}

pub(super) fn action_button(
    id: String,
    label: impl Into<SharedString>,
    a11y: impl Into<SharedString>,
    selected: bool,
    disabled: bool,
    run: impl Fn(&(), &mut Window, &mut App) + 'static,
) -> gpui_base::Button {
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
}

pub(super) fn action_card(
    id: String,
    a11y: impl Into<SharedString>,
    selected: bool,
    disabled: bool,
    child: impl IntoElement,
    run: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let run = Rc::new(run);
    let a11y_run = run.clone();
    // Avoid AT-SPI click-through or clipped coordinates on scrolled card rows.
    gpui_base::Button::new(SharedString::from(id))
        .w_full()
        .p_2p5()
        .rounded_xl()
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(if selected { ACCENT } else { BORDER }))
        .focus_visible(|b| b.bg(rgb(0x2a3244)).border_color(rgb(0xffffff)))
        .hover(|b| b.border_color(rgb(0xffffff)))
        .accessibility_label(a11y.into())
        .disabled(disabled)
        .when(disabled, |b| b.text_color(rgb(MUTED)))
        .when(!disabled, |b| {
            b.cursor_pointer()
                .text_color(rgb(TEXT))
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
        .into_any_element()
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
fn workspace_and_composer_contrast_through_theme_changes(cx: &mut gpui::TestAppContext) {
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
            for fg in [c.fg, theme.foreground, c.accent, c.error, c.muted] {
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
            }
            check(c.accent, c.on_accent);
            check(c.border, c.fg);
        }
    });
}
