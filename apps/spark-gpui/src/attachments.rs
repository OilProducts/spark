//! Draft uploads and on-demand access to files on saved messages.
use super::*;
use anyhow::Context as _;
use image::{ImageDecoder, ImageFormat};
use std::sync::Arc;

// Mirror spark_workspace::attachments for early feedback. The server enforces these.
const MAX_FILES: usize = 10;
const MAX_FILE: usize = 20 * 1024 * 1024;
const MAX_TOTAL: usize = 50 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(super) struct Attachment {
    pub id: String,
    pub filename: String,
    pub media_type: String,
    pub size_bytes: usize,
}

#[derive(Copy, Clone, PartialEq)]
pub(super) enum FileAction {
    Preview,
    Hide,
    Save,
}

pub(super) struct FileEvent {
    pub epoch: u64,
    pub turn: String,
    pub file: Attachment,
    pub action: FileAction,
}

#[derive(Clone)]
pub(super) struct Sent {
    pub turn: String,
    pub file: Attachment,
    pub image: Option<Arc<gpui::RenderImage>>,
    pub notice: Option<&'static str>,
    pub busy: bool,
}

impl Attachment {
    pub fn valid(&self) -> bool {
        self.size_bytes <= MAX_FILE
            && !self.id.is_empty()
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && !self.media_type.trim().is_empty()
            && !matches!(self.filename.trim(), "" | "." | "..")
            && !self.filename.contains(['/', '\\'])
            && !self.filename.contains(char::is_control)
    }

    fn format(&self) -> Option<ImageFormat> {
        match self.media_type.as_str() {
            "image/png" => Some(ImageFormat::Png),
            "image/jpeg" => Some(ImageFormat::Jpeg),
            "image/gif" => Some(ImageFormat::Gif),
            "image/webp" => Some(ImageFormat::WebP),
            _ => None,
        }
    }

    pub fn previewable(&self) -> bool {
        self.format().is_some()
    }

    async fn read(&self, request: reqwest::RequestBuilder) -> Result<Vec<u8>> {
        use futures_util::StreamExt;
        use reqwest::header::CONTENT_TYPE;
        ensure!(self.valid());
        let (client, request) = request
            .timeout(std::time::Duration::from_secs(30))
            .build_split();
        let request = request?;
        let url = request.url().clone();
        let response = client.execute(request).await?;
        let mime = if self.previewable() {
            self.media_type.as_str()
        } else {
            "application/octet-stream"
        };
        ensure!(response.status() == reqwest::StatusCode::OK && response.url() == &url);
        ensure!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .is_some_and(|v| v == mime)
        );
        let mut data = Vec::with_capacity(self.size_bytes);
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            ensure!(chunk.len() <= self.size_bytes - data.len());
            data.extend_from_slice(&chunk);
        }
        ensure!(data.len() == self.size_bytes);
        Ok(data)
    }
}

fn decode(bytes: &[u8], format: ImageFormat) -> Result<gpui::RenderImage> {
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    let (w, h) = decoder.dimensions();
    ensure!(w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 4 * 1024 * 1024);
    // Only decode the first frame. GPUI expects a BGRA buffer.
    let mut image = image::DynamicImage::from_decoder(decoder)?;
    if w > 720 || h > 360 {
        image = image.thumbnail(720, 360);
    }
    let mut rgba = image.into_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(gpui::RenderImage::new([image::Frame::new(rgba)]))
}

async fn preview(bytes: Vec<u8>, format: ImageFormat) -> Result<gpui::RenderImage> {
    #[cfg(not(target_family = "wasm"))]
    {
        // A cancelled window task cannot stop an already running decoder.
        static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let permit = SLOT.acquire().await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            decode(&bytes, format)
        })
        .await?
    }
    #[cfg(target_family = "wasm")]
    decode(&bytes, format)
}

#[cfg(not(target_family = "wasm"))]
fn write_new(path: &std::path::Path, bytes: &[u8]) -> Result<&'static str, &'static str> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = options.open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => "File exists. Choose a new name.",
        _ => "Could not create the file. Choose another location.",
    })?;
    out.write_all(bytes)
        .map_err(|_| "Save failed. The new file may be incomplete.")?;
    Ok("Saved.")
}

#[cfg(target_family = "wasm")]
fn download(name: &str, bytes: &[u8]) -> Result<&'static str, &'static str> {
    use wasm_bindgen::prelude::*;
    #[wasm_bindgen(inline_js = "
        export function downloadOriginal(name, bytes) {
            const url = URL.createObjectURL(new Blob([bytes], {type: 'application/octet-stream'}))
            try {
                const link = document.createElement('a')
                link.download = name
                link.href = url
                link.click()
            } finally {
                setTimeout(() => URL.revokeObjectURL(url), 1000)
            }
        }
    ")]
    extern "C" {
        #[wasm_bindgen(catch, js_name=downloadOriginal)]
        fn download_original(name: &str, bytes: &[u8]) -> Result<(), JsValue>;
    }
    download_original(name, bytes).map_err(|_| "Could not start the download.")?;
    Ok("Download requested.")
}

impl Spark {
    fn file_current(&self, epoch: u64, chat: &str, project: &str, sent: &Sent, cx: &App) -> bool {
        self.chat_visible()
            && !self.disconnected
            && self.transcript.read(cx).epoch == epoch
            && self
                .selected()
                .is_some_and(|(id, c)| id == chat && c.project_path == project)
            && self.history.has_file(&sent.turn, &sent.file)
    }

    pub(super) fn clear_sent(&mut self, cx: &mut Context<Self>) {
        self.sent_task = None;
        if self.transcript.read(cx).sent.is_some() {
            self.transcript.update(cx, |t, cx| t.set_sent(None, cx));
        }
    }

    pub(super) fn file_action(&mut self, event: &FileEvent, cx: &mut Context<Self>) {
        let Some((id, chat)) = self.selected() else {
            return;
        };
        let (id, path) = (id.to_owned(), chat.project_path.clone());
        let FileEvent { epoch, action, .. } = *event;
        let mut sent = Sent {
            turn: event.turn.clone(),
            file: event.file.clone(),
            busy: true,
            image: None,
            notice: None,
        };
        if self.sent_task.is_some()
            || !sent.file.valid()
            || !self.file_current(epoch, &id, &path, &sent, cx)
        {
            return;
        }
        if action == FileAction::Hide {
            self.clear_sent(cx);
            return;
        }
        if action == FileAction::Save
            && let Some(previous) = &self.transcript.read(cx).sent
            && previous.turn == sent.turn
            && previous.file == sent.file
        {
            sent.image.clone_from(&previous.image);
        }
        let request = self
            .api
            .attachment(reqwest::Method::GET, &id, &path, &sent.file.id);
        sent.notice = Some(if action == FileAction::Preview {
            "Loading preview…"
        } else {
            "Saving…"
        });
        self.transcript
            .update(cx, |t, cx| t.set_sent(Some(sent.clone()), cx));
        self.sent_task = Some(cx.spawn(async move |this, cx| {
            let result: Result<_, &'static str> = async {
                let read = sent.file.read(request);
                let read_error = "Could not read this attachment. Try again.";
                if action == FileAction::Preview {
                    let format = sent.file.format().ok_or("Preview unavailable.")?;
                    let bytes = read.await.map_err(|_| read_error)?;
                    let image = preview(bytes, format).await.map_err(
                        |_| "Preview failed. Damaged or oversized image. You can still save it.",
                    )?;
                    sent.image = Some(Arc::new(image));
                    return Ok(None);
                }
                #[cfg(not(target_family = "wasm"))]
                let destination = {
                    let home = std::env::home_dir().unwrap_or_default();
                    let dialog =
                        cx.update(|cx| cx.prompt_for_new_path(&home, Some(&sent.file.filename)));
                    let Some(path) = dialog
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .ok_or("Could not open the save dialog.")?
                    else {
                        return Ok(Some("Save cancelled."));
                    };
                    path
                };
                let bytes = read.await.map_err(|_| read_error)?;
                // Check again immediately before handing the original to the OS or browser.
                let current =
                    this.read_with(cx, |v, cx| v.file_current(epoch, &id, &path, &sent, cx));
                if !current.unwrap_or(false) {
                    return Ok(None);
                }
                #[cfg(not(target_family = "wasm"))]
                let notice = tokio::task::spawn_blocking(move || write_new(&destination, &bytes))
                    .await
                    .map_err(|_| "Save failed.")??;
                #[cfg(target_family = "wasm")]
                let notice = download(&sent.file.filename, &bytes)?;
                Ok(Some(notice))
            }
            .await;
            let _ = this.update(cx, |v, cx| {
                v.sent_task = None;
                sent.busy = false;
                sent.notice = result.unwrap_or_else(Some);
                let current = v.file_current(epoch, &id, &path, &sent, cx);
                v.transcript
                    .update(cx, |t, cx| t.set_sent(current.then_some(sent), cx));
            });
        }));
    }
}

#[derive(Default)]
pub(super) struct Attachments {
    files: Vec<Attachment>,
    // One operation per draft. Switching chats keeps it alive, deleting the draft cancels it.
    operation: Option<Task<()>>,
    error: Option<String>,
}

impl Attachments {
    pub fn has_files(&self) -> bool {
        !self.files.is_empty()
    }
    pub fn pending(&self) -> bool {
        self.operation.is_some()
    }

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
                    if view.active.as_ref() == Some(&id) {
                        view.track_draft_mode(cx);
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
        if !self.draft_available(chat) {
            return;
        }
        let registration = chat.registration.clone();
        let mode = chat.metadata.chat_mode;
        let this = cx.weak_entity();
        let app = cx.to_async();
        let check = async move |api: &Api, id: &str, project: &str| -> Result<()> {
            if let Some(stamp) = registration {
                api.check_project(project, &stamp).await?;
                // A chooser may finish after navigation or a project replacement.
                ensure!(
                    this.read_with(&app, |v, _| v.blank_current(id, &stamp))?,
                    "Draft project changed. Check the registration."
                );
            }
            Ok(())
        };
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
            let api = self.api.clone();
            let request = self
                .api
                .attachment(reqwest::Method::DELETE, &id, &project, &file.id);
            files.start(
                id.clone(),
                async move {
                    check(&api, &id, &project).await?;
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
            draft.composed_in = draft.composed_in.or(mode);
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
                    check(&api, &id, &project).await?;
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
                    || draft
                        .blank
                        .as_ref()
                        .is_some_and(|chat| !self.draft_available(chat))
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
                .max_h(px(if self.slash.open { 34. } else { 130. }))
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
                                .disabled(
                                    self.sending
                                        || files.operation.is_some()
                                        || draft
                                            .blank
                                            .as_ref()
                                            .is_some_and(|c| !self.draft_available(c)),
                                )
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
    fn saved_files_use_metadata_instead_of_filename_extensions() {
        let mut file = Attachment {
            id: "att-a".into(),
            filename: "Ridge.png".into(),
            media_type: "text/html".into(),
            size_bytes: 0,
        };
        for mime in [
            "text/html",
            "image/svg+xml",
            "text/plain",
            "application/octet-stream",
        ] {
            file.media_type = mime.into();
            assert!(file.valid() && !file.previewable());
        }
        file.filename = "../Ridge.png".into();
        assert!(!file.valid());
        file.filename = "Ridge.png".into();
        file.size_bytes = MAX_FILE + 1;
        assert!(!file.valid());
        file.size_bytes = MAX_FILE;
        file.id = "..".into();
        assert!(!file.valid());
    }

    #[test]
    fn previews_are_bounded_stills_and_corrupt_files_fail() {
        use image::DynamicImage;
        use std::io::Cursor;
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
        ] {
            let mut bytes = Cursor::new(Vec::new());
            DynamicImage::new_rgb8(800, 16)
                .write_to(&mut bytes, format)
                .unwrap();
            let preview = decode(bytes.get_ref(), format).unwrap();
            assert_eq!(preview.frame_count(), 1);
            assert_eq!(preview.size(0).width.0, 720);
            assert!(decode(&bytes.get_ref()[..12], format).is_err());
        }
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(4097, 1)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        assert!(decode(bytes.get_ref(), ImageFormat::Png).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn saving_never_replaces_a_file_or_follows_a_symlink() {
        use std::{
            fs,
            os::unix::fs::{DirBuilderExt, symlink},
        };
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let original = dir.join("original");
        let link = dir.join("link");
        write_new(&original, b"one").unwrap();
        symlink(&original, &link).unwrap();
        assert!(write_new(&original, b"two").is_err());
        assert!(write_new(&link, b"two").is_err());
        assert!(link.is_symlink());
        assert_eq!(fs::read(&original).unwrap(), b"one");
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn background_cancel_clears_mode_only_for_empty_drafts(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let window = cx.add_empty_window();
        let view = window.update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |v, cx| {
                v.live = None;
                v.active = Some("away".into());
                for (id, text) in [("empty", ""), ("written", "Keep me")] {
                    let draft = v.drafts.entry(id.into()).or_default();
                    draft.text = text.into();
                    draft.composed_in = Some(mode::Mode::Chat);
                    draft.attachments.start(id.into(), async { Ok(None) }, cx);
                }
            });
            view
        });
        window.run_until_parked();
        window.update(|w, cx| {
            view.update(cx, |v, cx| {
                for id in ["empty", "written"] {
                    assert!(!v.drafts[id].attachments.pending());
                    v.chats.entry(id.into()).or_default().metadata.chat_mode =
                        Some(mode::Mode::Plan);
                    v.select(id.into(), w, cx);
                    v.live = None;
                }
                assert_eq!(v.drafts["empty"].composed_in, None);
                assert_eq!(v.drafts["written"].composed_in, Some(mode::Mode::Chat));
                assert_eq!(v.composer.read(cx).value(), "Keep me");
            })
        });
    }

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
        let first = draft.turn("/atlas", "", None);
        assert_eq!(first.0["attachment_ids"], json!(["waypoints", "notes"]));
        draft.retry = Some(first.clone());
        assert_eq!(draft.turn("/atlas", "", None), first);
        assert_ne!(draft.turn("/atlas", "Caption", None).1, first.1);
        draft.attachments.files.remove(0);
        let (changed, id, _) = draft.turn("/atlas", "", None);
        assert_ne!(id, first.1);
        assert_eq!(changed["attachment_ids"], json!(["notes"]));
        draft.attachments.files.clear();
        assert!(
            draft
                .turn("/atlas", "Caption", None)
                .0
                .get("attachment_ids")
                .is_none()
        );
    }
}
