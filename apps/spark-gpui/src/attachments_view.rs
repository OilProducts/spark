//! Shared native and Wasm draft attachment rows, status, and Attach trigger.

use super::*;
use gpui_component::scroll::ScrollableElement as _;

fn remove_a11y(pos: usize, total: usize, file: &Attachment) -> String {
    format!(
        "Remove attachment {pos} of {total}: {}, {} B",
        file.filename, file.size_bytes
    )
}

impl Spark {
    fn draft_locked(&self, draft: &Draft) -> bool {
        draft.send.is_some()
            || self
                .active
                .as_ref()
                .is_some_and(|id| self.chat_action_pending(id))
            || draft
                .blank
                .as_ref()
                .is_some_and(|chat| !self.draft_available(chat))
    }

    pub(super) fn can_attach(&self, draft: &Draft) -> bool {
        let files = &draft.attachments;
        !self.draft_locked(draft)
            && !files.pending()
            && files.error.is_none()
            && files.files.len() < MAX_FILES
    }

    pub(crate) fn attach_button(&self, draft: &Draft, cx: &Context<Self>) -> Button {
        let epoch = self.slash.epoch;
        Button::new("attach")
            .small()
            .ghost()
            .label("Attach")
            .accessibility_label("Attach files")
            .disabled(!self.can_attach(draft))
            .on_click(cx.listener(move |v, e: &gpui::ClickEvent, _, cx| {
                if e.click_count() == 1 && epoch == v.slash.epoch {
                    v.change_files(None, None, cx);
                }
            }))
    }

    pub(crate) fn file_rows(
        &self,
        draft: &Draft,
        narrow: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let files = &draft.attachments;
        let colors = ui::composer_colors(cx);
        let locked = self.draft_locked(draft);
        let busy = files.pending();
        let epoch = self.slash.epoch;
        let total = files.files.len();
        let total_bytes: usize = files.files.iter().map(|f| f.size_bytes).sum();
        let mut root = div().flex().flex_col().w_full().min_w_0();
        if busy || total > 0 {
            let status = if let Some((i, n)) = files.progress {
                format!("Uploading {i} of {n}…")
            } else if busy {
                "Updating attachments…".into()
            } else {
                format!("{total}/{MAX_FILES} files · {total_bytes} B / 50 MiB")
            };
            root = root.child(
                div()
                    .mb_1()
                    .text_xs()
                    .text_color(colors.muted)
                    .child(status),
            );
        }
        if total > 0 {
            let compact = narrow || self.slash.open || files.error.is_some();
            let rows = div()
                .max_h(px(if compact { 56. } else { 156. }))
                .children(files.files.iter().enumerate().map(|(ix, file)| {
                    let pos = ix + 1;
                    let key = file.id.clone();
                    let meta = format!("{} · {} B", file.media_type, file.size_bytes);
                    let remove = |key: String| {
                        cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                            if e.click_count() == 1 && epoch == v.slash.epoch {
                                v.change_files(Some(&key), None, cx);
                                v.composer.update(cx, |s, cx| s.focus(w, cx));
                            }
                        })
                    };
                    let accessible_remove = remove(key.clone());
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_stretch()
                        .gap_1p5()
                        .mb_1()
                        .px_2()
                        .rounded_md()
                        .bg(colors.file)
                        .child(
                            div()
                                .flex_shrink_0()
                                .py_1()
                                .text_xs()
                                .text_color(colors.muted)
                                .child(format!("{pos}.")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .py_1()
                                .min_w_0()
                                .child(div().truncate().text_sm().child(file.filename.clone()))
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(colors.muted)
                                        .child(meta),
                                ),
                        )
                        .child(
                            gpui_base::Button::new(format!("remove-file:{key}"))
                                .text_xs()
                                .px_1()
                                .flex()
                                .items_center()
                                .rounded_md()
                                .border_1()
                                .border_color(gpui::transparent_black())
                                .focus_visible(|b| b.border_color(colors.accent))
                                .when(!locked && !busy, |b| b.hover(|b| b.bg(colors.border)))
                                .child("Remove")
                                .accessibility_label(remove_a11y(pos, total, file))
                                .disabled(locked || busy)
                                .when(locked || busy, |b| b.text_color(colors.muted))
                                .when(!locked && !busy, |b| {
                                    // An off-screen simulated click can land on Send.
                                    b.cursor_pointer().on_click(remove(key)).on_a11y_action(
                                        gpui::AccessibleAction::Click,
                                        move |_, w, cx| {
                                            accessible_remove(&gpui::ClickEvent::default(), w, cx)
                                        },
                                    )
                                }),
                        )
                }))
                .overflow_y_scrollbar()
                .id("draft-files");
            root = root.child(rows);
        }
        root.when_some(files.error.clone(), |rows, error| {
            rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .mb_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .whitespace_normal()
                            .text_color(colors.error)
                            .child(error),
                    )
                    .child(
                        Button::new("dismiss-file-error")
                            .ghost()
                            .xsmall()
                            .label("Dismiss")
                            .accessibility_label("Dismiss attachment error")
                            .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                                if e.click_count() == 1 && epoch == v.slash.epoch {
                                    v.dismiss_file_error(cx);
                                    v.composer.update(cx, |s, cx| s.focus(w, cx));
                                }
                            })),
                    ),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, filename: &str, size_bytes: usize) -> Attachment {
        Attachment {
            id: id.into(),
            filename: filename.into(),
            media_type: "text/plain".into(),
            size_bytes,
        }
    }

    #[test]
    fn duplicate_filenames_get_distinct_remove_labels() {
        let first = sample("att-1", "notes.txt", 120);
        let second = sample("att-2", "notes.txt", 2048);
        let first_label = remove_a11y(1, 2, &first);
        let second_label = remove_a11y(2, 2, &second);
        assert_eq!(first_label, "Remove attachment 1 of 2: notes.txt, 120 B");
        assert_eq!(second_label, "Remove attachment 2 of 2: notes.txt, 2048 B");
        assert_ne!(first_label, second_label);
    }
}
