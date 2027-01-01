//! Shared native and Wasm Add-project folder browser panel.

use crate::ui::{colored_heading, colored_note};
use gpui::{AnyElement, SharedString};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};

use super::*;

// Paths belong to the server, which may use a different OS from this client.
// Keep original prefixes, including a drive or UNC share, for navigation.
// ponytail: verbatim roots are not parsed; add if long Windows paths need root crumbs.
fn breadcrumbs(path: &str) -> Vec<(&str, &str)> {
    let unc = path.starts_with(r"\\") || path.starts_with("//");
    let windows = unc || !path.starts_with('/');
    let separator = |c| c == '/' || windows && c == '\\';
    let root = if unc {
        let end = path[2..]
            .match_indices(separator)
            .nth(1)
            .map_or(path.len(), |(i, _)| i + 2);
        &path[..end]
    } else if windows {
        &path[..3]
    } else {
        "/"
    };
    let mut crumbs = vec![(root, root)];
    let mut end = root.len();
    for part in path[end..].split_inclusive(separator) {
        end += part.len();
        let label = part.trim_end_matches(separator);
        if !label.is_empty() {
            crumbs.push((label, path[..end].trim_end_matches(separator)));
        }
    }
    crumbs
}

fn entry_a11y(name: &str, path: &str) -> String {
    if browse::exact(path) {
        format!("Open folder {name} ({path})")
    } else {
        name.into()
    }
}

fn select_a11y(current: Option<&str>, notice: Option<&str>) -> String {
    match (current, notice) {
        (Some(path), None) => format!("Select this folder: {path}"),
        (Some(path), Some(msg)) => format!("Select this folder ({path}): {msg}"),
        (None, Some(msg)) => format!("Select this folder: {msg}"),
        (None, None) => "Select this folder".into(),
    }
}

impl Spark {
    pub(super) fn browse_panel(&self, browser: &browse::Browser, cx: &Context<Self>) -> AnyElement {
        let c = ui::colors(cx);
        let epoch = browser.epoch;
        let dir = browser.directory.as_ref();
        let current = dir.map(|d| d.current_path.as_str());
        let busy = browser.submitting;
        let typed = self.path.read(cx).value();
        let notice = self.browse_notice(cx);
        let go_disabled = busy || !browse::absolute(&typed) || !browse::exact(&typed);
        let select_disabled = busy || notice.is_some();
        let on_browse = |target: Option<String>| {
            cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                if e.click_count() == 1 {
                    v.browse_to(epoch, target.clone(), w, cx);
                }
            })
        };

        // GPUI's default accessible click hits the center of a row even
        // when it has scrolled behind another control.
        let folder = |id: SharedString, path: &str| {
            let open = on_browse(Some(path.to_owned()));
            let disabled = busy || !browse::exact(path);
            gpui_base::Button::new(id)
                .max_w_full()
                .text_xs()
                .line_height(gpui::relative(1.25))
                .px_1()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(|b| b.border_color(c.accent))
                .hover(|b| b.bg(c.border))
                .disabled(disabled)
                .when(disabled, |b| b.text_color(c.muted))
                .when(!disabled, |b| {
                    b.cursor_pointer()
                        // Moving focus out of the path field can drop mouse-up in the browser.
                        .on_any_mouse_down(|_, w, _| w.prevent_default())
                        .on_click(on_browse(Some(path.to_owned())))
                        .on_a11y_action(gpui::AccessibleAction::Click, move |_, w, cx| {
                            open(&gpui::ClickEvent::default(), w, cx)
                        })
                })
        };

        let mut body = v_flex().w_full().min_w_0().gap_2p5();
        if let Some(dir) = dir {
            let mut trail = h_flex().flex_wrap().w_full().gap_1();
            for (ix, (label, path)) in breadcrumbs(&dir.current_path).into_iter().enumerate() {
                if ix > 0 {
                    trail = trail.child(colored_note(c.muted, "›"));
                }
                trail = trail.child(
                    folder(format!("browse-crumb:{ix}").into(), path)
                        .debug_selector(move || format!("browse-crumb:{ix}"))
                        .when(path == dir.current_path, |b| {
                            b.bg(c.border).text_color(c.accent)
                        })
                        .child(div().min_w_0().whitespace_normal().child(label.to_owned()))
                        .map(|b| ui::base_button(b, format!("Browse folder {path}"))),
                );
            }
            body = body
                .child(colored_heading("Current folder", c.muted))
                .child(trail);
            if dir.parent_path.is_some() || !dir.roots.is_empty() {
                let mut nav = h_flex().flex_wrap().w_full().min_w_0().gap_1();
                if let Some(parent) = &dir.parent_path {
                    nav = nav.child(
                        folder("browse-parent".into(), parent)
                            .child("Parent")
                            .map(|b| ui::base_button(b, format!("Open parent folder {parent}"))),
                    );
                }
                for (ix, root) in dir.roots.iter().enumerate() {
                    let btn = folder(format!("browse-root:{ix}").into(), root)
                        .child(div().min_w_0().whitespace_normal().child(root.clone()))
                        .map(|b| ui::base_button(b, format!("Open root folder {root}")))
                        .when(root == &dir.current_path, |b| {
                            b.bg(c.border).text_color(c.accent)
                        });
                    nav = nav.child(btn);
                }
                body = body.child(nav);
            }

            if dir.entries.is_empty() {
                body = body.child(c.section(
                    "Folders",
                    vec!["No subdirectories in this location.".into()],
                ));
            } else {
                body = body.child(colored_heading("Folders", c.muted));
                let mut list = c.card().p_1p5().gap_1();
                for (ix, entry) in dir.entries.iter().enumerate() {
                    let name = if browse::exact(&entry.path) {
                        entry.name.clone()
                    } else {
                        format!("Unavailable · {:?}", entry.name)
                    };
                    // Index IDs keep symlink and folder entries distinct when paths match.
                    list = list.child(
                        folder(format!("browse-entry:{ix}").into(), &entry.path)
                            .w_full()
                            .px_2()
                            .py_1p5()
                            .justify_start()
                            .map(|b| ui::base_button(b, entry_a11y(&name, &entry.path)))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_sm()
                                    .text_left()
                                    .whitespace_normal()
                                    .child(name),
                            ),
                    );
                }
                body = body.child(list);
            }
        }

        v_flex()
            .id("browse-panel")
            .bg(c.workspace)
            .text_color(c.fg)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_3()
            .gap_2p5()
            .child(
                h_flex()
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
                            .child("Add a project"),
                    )
                    .child(
                        Button::new("browse-cancel")
                            .ghost()
                            .xsmall()
                            .label(if busy { "Close" } else { "Cancel" })
                            .accessibility_label(if busy {
                                "Close while adding a project"
                            } else {
                                "Cancel adding a project"
                            })
                            .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                                if e.click_count() == 1 {
                                    v.cancel_browse(epoch, w, cx);
                                }
                            })),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .key_context("BrowsePath")
                            .capture_key_down(cx.listener(
                                move |v, e: &gpui::KeyDownEvent, w, cx| {
                                    if e.keystroke.key == "enter" && !v.path.read(cx).is_composing()
                                    {
                                        if !e.is_held && v.keys.first_enter(cx) {
                                            v.browse_to(epoch, None, w, cx);
                                        }
                                        w.prevent_default();
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                            .child(
                                Input::new(&self.path)
                                    .aria_label("Folder path")
                                    .readonly(busy),
                            ),
                    )
                    .child(
                        Button::new("browse-go")
                            .ghost()
                            .small()
                            .label("Go")
                            .accessibility_label("Browse typed folder path")
                            .disabled(go_disabled)
                            .when(go_disabled, |b| b.text_color(c.muted))
                            .on_click(on_browse(None)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(body)
                    .overflow_y_scrollbar()
                    .id(("browse-scroll", epoch)),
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
                    .child(div().flex_1().min_w_0().child(colored_note(
                        if notice.is_some() { c.warning } else { c.muted },
                        notice.unwrap_or("Browse folders on the Spark server."),
                    )))
                    .child(
                        Button::new("browse-select")
                            .primary()
                            .small()
                            .label(if busy {
                                "Adding…"
                            } else {
                                "Select this folder"
                            })
                            .accessibility_label(select_a11y(current, notice))
                            .disabled(select_disabled)
                            .when(select_disabled, |b| b.bg(c.file).text_color(c.muted))
                            .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                                if e.click_count() == 1 {
                                    v.register(epoch, w, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breadcrumbs_keep_server_roots_and_exact_ancestor_paths() {
        assert_eq!(
            breadcrumbs(r"/home/翠/a\b"),
            [
                ("/", "/"),
                ("home", "/home"),
                ("翠", "/home/翠"),
                (r"a\b", r"/home/翠/a\b")
            ]
        );
        assert_eq!(
            breadcrumbs(r"C:\work\app"),
            [
                (r"C:\", r"C:\"),
                ("work", r"C:\work"),
                ("app", r"C:\work\app")
            ]
        );
        assert_eq!(
            breadcrumbs(r"\\host\share\app"),
            [
                (r"\\host\share", r"\\host\share"),
                ("app", r"\\host\share\app")
            ]
        );
        assert_eq!(breadcrumbs("//host/share").len(), 1);
        assert_eq!(breadcrumbs("/"), [("/", "/")]);
    }

    #[test]
    fn symlink_entries_and_select_labels_remain_distinct_with_full_paths() {
        let target = "/tmp/fictional/atlas";
        assert_eq!(entry_a11y("Unavailable", "/Atlas "), "Unavailable");
        assert_ne!(entry_a11y("Atlas", target), entry_a11y("Trail", target));
        assert_eq!(
            entry_a11y("Trail", target),
            format!("Open folder Trail ({target})")
        );
        assert_eq!(
            select_a11y(Some(target), None),
            format!("Select this folder: {target}")
        );
        assert_eq!(
            select_a11y(Some(target), Some("Already registered.")),
            format!("Select this folder ({target}): Already registered.")
        );
    }
}
