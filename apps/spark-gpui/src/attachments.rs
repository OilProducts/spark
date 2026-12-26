//! Draft uploads use the workspace API on both platforms. Only picking a file
//! and reading its bytes needs platform-specific code.
use super::*;
use anyhow::Context as _;

// Mirror spark_workspace::attachments for early feedback. The server enforces these.
const MAX_FILES: usize = 10;
const MAX_FILE: usize = 20 * 1024 * 1024;
const MAX_TOTAL: usize = 50 * 1024 * 1024;

#[derive(Deserialize)]
struct Attachment {
    id: String,
    filename: String,
    media_type: String,
    size_bytes: usize,
}

#[derive(Default)]
pub(super) struct Attachments {
    files: Vec<Attachment>,
    // One operation per draft. Switching chats keeps it alive, deleting the draft cancels it.
    operation: Option<Task<()>>,
    error: Option<String>,
}

impl Attachments {
    fn start(
        &mut self,
        id: String,
        action: impl Future<Output = Result<Option<Attachment>>> + 'static,
        cx: &mut Context<Spark>,
    ) {
        self.operation = Some(cx.spawn(async move |this, cx| {
            let result = action.await;
            let _ = this.update(cx, |view, cx| {
                if let Some(draft) = view.drafts.get_mut(&id) {
                    let files = &mut draft.attachments;
                    files.operation = None;
                    match result {
                        Ok(Some(file)) => files.files.push(file),
                        Ok(None) => {}
                        Err(err) => files.error = Some(err.to_string()),
                    }
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub fn can_send(&self, text: &str) -> bool {
        self.operation.is_none()
            && self.error.is_none()
            && (!text.trim().is_empty() || !self.files.is_empty())
    }

    pub fn add_to(&self, body: &mut Value) {
        if !self.files.is_empty() {
            body["attachment_ids"] = self.files.iter().map(|a| json!(a.id)).collect();
        }
    }
}

impl Spark {
    fn change_files(&mut self, remove: Option<&str>, cx: &mut Context<Self>) {
        let Some((id, chat)) = self.selected() else {
            return;
        };
        let (id, project) = (id.to_owned(), chat.project_path.clone());
        let Some(draft) = self.drafts.get_mut(&id) else {
            return;
        };
        let files = &mut draft.attachments;
        if self.sending || files.operation.is_some() {
            return;
        }

        if let Some(key) = remove {
            let Some(index) = files.files.iter().position(|a| a.id == key) else {
                return;
            };
            let file = files.files.remove(index);
            let request = self.api.delete_attachment(&id, &project, &file.id);
            files.start(
                id,
                async move {
                    api::json(request).await.map_err(|err| {
                        anyhow::anyhow!(
                            "Removed from draft. Server cleanup failed for {}. {err}",
                            file.filename
                        )
                    })?;
                    Ok(None)
                },
                cx,
            );
        } else if files.error.is_none() && files.files.len() < MAX_FILES {
            let api = self.api.clone();
            let total: usize = files.files.iter().map(|a| a.size_bytes).sum();
            // Start the browser picker inside the click's user activation.
            let selection = pick(cx);
            files.start(
                id.clone(),
                async move {
                    let Some((name, bytes)) = selection.await? else {
                        return Ok(None);
                    };
                    let size = bytes.len();
                    ensure!(size <= MAX_FILE, "Files must be 20 MiB or smaller.");
                    ensure!(
                        total + size <= MAX_TOTAL,
                        "Files exceed the 50 MiB message limit."
                    );
                    let data = api::json(api.upload(&id, &project, &name, bytes))
                        .await
                        .map_err(|err| anyhow::anyhow!("Could not upload {name}. {err}"))?;
                    let file: Attachment =
                        serde_json::from_value(data).context("Invalid upload response")?;
                    ensure!(
                        !file.id.is_empty() && !file.filename.is_empty() && file.size_bytes == size,
                        "Unconfirmed attachment upload."
                    );
                    Ok(Some(file))
                },
                cx,
            );
        }
    }

    pub(super) fn attach_button(&self, draft: &Draft, cx: &Context<Self>) -> Button {
        let files = &draft.attachments;
        Button::new("attach")
            .small()
            .ghost()
            .label(if files.operation.is_some() {
                "Working…"
            } else if files.files.len() >= MAX_FILES {
                "10 files max"
            } else {
                "Attach"
            })
            .accessibility_label("Attach a file")
            .disabled(
                self.sending
                    || files.operation.is_some()
                    || files.error.is_some()
                    || files.files.len() >= MAX_FILES,
            )
            .on_click(cx.listener(|view, _, _, cx| view.change_files(None, cx)))
    }

    pub(super) fn file_rows(&self, draft: &Draft, cx: &Context<Self>) -> impl IntoElement + use<> {
        let files = &draft.attachments;
        let rows =
            div()
                .id("draft-files")
                .max_h(px(130.))
                .overflow_y_scroll()
                .children(files.files.iter().map(|file| {
                    let key = file.id.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .mb_1()
                        .px_2()
                        .rounded_md()
                        .bg(rgb(0x32353e))
                        .text_sm()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(file.filename.clone()),
                        )
                        .child(div().text_xs().text_color(rgb(0xbbc1cf)).child(format!(
                            "Uploaded · {} · {} B",
                            file.media_type, file.size_bytes
                        )))
                        .child(
                            Button::new(format!("remove-{key}"))
                                .ghost()
                                .small()
                                .label("Remove")
                                .accessibility_label(format!("Remove {}", file.filename))
                                .disabled(self.sending || files.operation.is_some())
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.change_files(Some(&key), cx)
                                })),
                        )
                }));
        div()
            .child(rows)
            .when_some(files.error.clone(), |rows, error| {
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
                                .text_sm()
                                .text_color(rgb(0xffab99))
                                .child(error),
                        )
                        .child(
                            Button::new("dismiss-file-error")
                                .small()
                                .label("Dismiss")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(draft) =
                                        view.active.as_ref().and_then(|id| view.drafts.get_mut(id))
                                    {
                                        draft.attachments.error = None;
                                        cx.notify();
                                    }
                                })),
                        ),
                )
            })
    }
}

type Selection = Result<Option<(String, Vec<u8>)>>;

#[cfg(not(target_family = "wasm"))]
fn pick(cx: &App) -> impl Future<Output = Selection> + use<> {
    use std::io::Read;
    let dialog = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Attach".into()),
    });
    async move {
        let Some(path) = dialog.await??.and_then(|mut paths| paths.pop()) else {
            return Ok(None);
        };
        tokio::task::spawn_blocking(move || {
            let name = path
                .file_name()
                .context("Choose a file.")?
                .to_string_lossy()
                .into_owned();
            let meta = path.metadata()?;
            ensure!(meta.is_file(), "Choose a regular file.");
            ensure!(
                meta.len() <= MAX_FILE as u64,
                "Files must be 20 MiB or smaller."
            );
            let mut data = Vec::new();
            std::fs::File::open(path)?
                .take(MAX_FILE as u64 + 1)
                .read_to_end(&mut data)?;
            Ok(Some((name, data)))
        })
        .await?
    }
}

#[cfg(target_family = "wasm")]
fn pick(_: &App) -> impl Future<Output = Selection> + use<> {
    use wasm_bindgen::{JsCast, prelude::wasm_bindgen};
    use wasm_bindgen_futures::JsFuture;

    #[wasm_bindgen(inline_js = "
        export function chooseFile() {
            return new Promise(resolve => {
                const input = document.createElement('input')
                input.type = 'file'
                input.onchange = () => resolve(input.files[0])
                input.oncancel = () => resolve(null)
                input.click()
            })
        }
    ")]
    extern "C" {
        #[wasm_bindgen(js_name = chooseFile)]
        fn choose_file() -> js_sys::Promise;
    }
    let choice = choose_file();
    async move {
        let value = JsFuture::from(choice)
            .await
            .map_err(|_| anyhow::anyhow!("Could not open the file picker."))?;
        if value.is_null() || value.is_undefined() {
            return Ok(None);
        }
        let file = value
            .dyn_into::<web_sys::File>()
            .map_err(|_| anyhow::anyhow!("Choose a file."))?;
        ensure!(
            file.size() <= MAX_FILE as f64,
            "Files must be 20 MiB or smaller."
        );
        let buffer = JsFuture::from(file.array_buffer())
            .await
            .map_err(|_| anyhow::anyhow!("Could not read {}.", file.name()))?;
        Ok(Some((
            file.name(),
            js_sys::Uint8Array::new(&buffer).to_vec(),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sending_requires_confirmed_files_and_retries_the_exact_set() {
        let mut draft = Draft::default();
        assert!(!draft.attachments.can_send(" "));
        draft.attachments.operation = Some(Task::ready(()));
        assert!(!draft.attachments.can_send("Caption"));
        draft.attachments.operation = None;
        draft.attachments.error = Some("Failed to upload".into());
        assert!(!draft.attachments.can_send("Caption"));
        draft.attachments.error = None;
        for id in ["waypoints", "notes"] {
            draft.attachments.files.push(Attachment {
                id: id.into(),
                filename: id.into(),
                media_type: "text/plain".into(),
                size_bytes: 4,
            });
        }
        assert!(draft.attachments.can_send(""));
        let first = draft.turn("/atlas", "");
        assert_eq!(first.0["attachment_ids"], json!(["waypoints", "notes"]));
        draft.retry = Some(first.clone());
        assert_eq!(draft.turn("/atlas", ""), first);
        assert_ne!(draft.turn("/atlas", "Caption").1, first.1);
        draft.attachments.files.remove(0);
        let (changed, id) = draft.turn("/atlas", "");
        assert_ne!(id, first.1);
        assert_eq!(changed["attachment_ids"], json!(["notes"]));
        draft.attachments.files.clear();
        assert!(
            draft
                .turn("/atlas", "Caption")
                .0
                .get("attachment_ids")
                .is_none()
        );
    }
}
