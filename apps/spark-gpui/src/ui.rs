//! Shared palette, layout helpers, and direct-accessibility buttons reused
//! across GPUI panels.

use std::rc::Rc;

use gpui::{AnyElement, Role, SharedString};
use gpui_base::A11yDisabledExt as _;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::v_flex;

use super::*;

pub(super) const TEXT: u32 = 0xeaeaf0;
pub(super) const MUTED: u32 = 0xa0a4b2;
pub(super) const ACCENT: u32 = 0xa6c4ff;
pub(super) const WARNING: u32 = 0xf5b96b;
pub(super) const SURFACE: u32 = 0x26282f;
pub(super) const BORDER: u32 = 0x424653;

pub(super) fn note(color: u32, text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .min_w_0()
        .max_w_full()
        .text_xs()
        .whitespace_normal()
        .text_color(rgb(color))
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
