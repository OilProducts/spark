//! Draft uploads and on-demand access to files on saved messages.
use super::*;
use anyhow::Context as _;
use gpui::Focusable as _;
use image::{ImageDecoder, ImageFormat};
use std::sync::Arc;

#[path = "attachments_view.rs"]
mod view;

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

// Lives only as long as the virtual row. Leaving it cancels a pending read.
#[derive(Default)]
pub(super) struct Inline {
    pub expanded: bool,
    task: Option<Task<()>>,
    pub image: Option<Arc<gpui::RenderImage>>,
    pub error: Option<&'static str>,
}

pub(super) struct FileEvent {
    pub epoch: u64,
    pub turn: String,
    pub file: Attachment,
    pub preview: Option<gpui::WeakEntity<Inline>>,
}

#[derive(Clone)]
pub(super) struct Sent {
    pub turn: String,
    pub file: Attachment,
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

    pub fn previewable(&self) -> bool {
        image_format(&self.media_type).is_some()
    }

    async fn read(&self, request: reqwest::RequestBuilder) -> Result<Vec<u8>> {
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
        let data = read_bytes(response, self.size_bytes).await?;
        ensure!(data.len() == self.size_bytes);
        Ok(data)
    }
}

fn image_format(media_type: &str) -> Option<ImageFormat> {
    match media_type {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

async fn read_bytes(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    use futures_util::StreamExt;
    let mut data = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        ensure!(chunk.len() <= limit - data.len());
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

// Never use the workspace client here. It carries the owner's credentials.
pub(super) async fn web_image(url: reqwest::Url) -> Result<gpui::RenderImage> {
    let client = reqwest::Client::builder();
    #[cfg(not(target_family = "wasm"))]
    let client = client.redirect(reqwest::redirect::Policy::none());
    let request = client.build()?.get(url.clone());
    #[cfg(target_family = "wasm")]
    let request = request.fetch_credentials_omit();
    let response = request
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?;
    ensure!(response.status() == reqwest::StatusCode::OK && response.url() == &url);
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .context("missing type")?
        .to_str()?;
    let format = image_format(&mime.split(';').next().unwrap().trim().to_ascii_lowercase())
        .context("unsupported image")?;
    preview(read_bytes(response, MAX_FILE).await?, format, (720, 360)).await
}

fn decode(bytes: &[u8], format: ImageFormat, bounds: (u32, u32)) -> Result<gpui::RenderImage> {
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
    if w > bounds.0 || h > bounds.1 {
        image = image.thumbnail(bounds.0, bounds.1);
    }
    let mut rgba = image.into_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(gpui::RenderImage::new([image::Frame::new(rgba)]))
}

async fn preview(
    bytes: Vec<u8>,
    format: ImageFormat,
    bounds: (u32, u32),
) -> Result<gpui::RenderImage> {
    #[cfg(not(target_family = "wasm"))]
    {
        // A cancelled window task cannot stop an already running decoder.
        static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let permit = SLOT.acquire().await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            decode(&bytes, format, bounds)
        })
        .await?
    }
    #[cfg(target_family = "wasm")]
    decode(&bytes, format, bounds)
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
    fn file_current(
        &self,
        epoch: u64,
        chat: &str,
        project: &str,
        sent: &Sent,
        preview: bool,
        cx: &App,
    ) -> bool {
        let available = if preview {
            self.chat_rendered()
        } else {
            self.chat_visible()
        };
        available
            && !self.disconnected
            && !self.history_syncing
            && self.transcript.read(cx).epoch == epoch
            && self
                .selected()
                .is_some_and(|(id, c)| id == chat && c.project_path == project)
            && self.history.has_file(&sent.turn, &sent.file)
    }

    pub(super) fn clear_previews(&mut self, cx: &mut Context<Self>) {
        self.clear_sent(cx);
        self.transcript.update(cx, |t, cx| t.close_images(cx));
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
        let epoch = event.epoch;
        let mut sent = Sent {
            turn: event.turn.clone(),
            file: event.file.clone(),
            busy: true,
            notice: Some("Saving…"),
        };
        if !sent.file.valid()
            || !self.file_current(epoch, &id, &path, &sent, event.preview.is_some(), cx)
        {
            return;
        }
        let request = self
            .api
            .attachment(reqwest::Method::GET, &id, &path, &sent.file.id);
        if let Some(target) = &event.preview {
            let Some(format) = image_format(&sent.file.media_type) else {
                return;
            };
            let view = cx.weak_entity();
            let _ = target.update(cx, |inline, cx| {
                if inline.task.is_some() {
                    return;
                }
                inline.error = None;
                let owner = self.transcript.downgrade();
                inline.task = Some(cx.spawn(async move |this, cx| {
                    let result = async {
                        let bytes = sent
                            .file
                            .read(request)
                            .await
                            .map_err(|_| "Could not read this attachment.")?;
                        preview(bytes, format, (720, 360))
                            .await
                            .map_err(|_| "Damaged or oversized image. You can still save it.")
                    }
                    .await;
                    let _ = this.update(cx, |inline, cx| {
                        inline.task = None;
                        let current = view.read_with(cx, |v, cx| {
                            v.file_current(epoch, &id, &path, &sent, true, cx)
                        });
                        if !current.unwrap_or(false) {
                            return;
                        }
                        match result {
                            Ok(image) => inline.image = Some(Arc::new(image)),
                            Err(error) => inline.error = Some(error),
                        }
                        let _ = owner.update(cx, |t, cx| {
                            t.remeasure_key(&format!("user:{}", sent.turn), cx)
                        });
                        cx.notify();
                    });
                }));
                cx.notify();
            });
            return;
        }
        if self.sent_task.is_some() {
            return;
        }
        self.transcript
            .update(cx, |t, cx| t.set_sent(Some(sent.clone()), cx));
        self.sent_task = Some(cx.spawn(async move |this, cx| {
            let result: Result<_, &'static str> = async {
                let read = sent.file.read(request);
                let read_error = "Could not read this attachment. Try again.";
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
                let current = this.read_with(cx, |v, cx| {
                    v.file_current(epoch, &id, &path, &sent, false, cx)
                });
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
                let current = v.file_current(epoch, &id, &path, &sent, false, cx);
                v.transcript
                    .update(cx, |t, cx| t.set_sent(current.then_some(sent), cx));
            });
        }));
    }
}

pub(super) fn file_size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1048576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1048576.),
    }
}

struct DraftFile {
    file: Attachment,
    // Local IDs contain ':' and can never collide with a server ID.
    retry: Option<Vec<u8>>,
    thumbnail: Option<Entity<Arc<gpui::RenderImage>>>,
}

enum Edit<'a> {
    Remove(&'a str),
    Retry(&'a str),
}

#[derive(Default)]
pub(super) struct Attachments {
    files: Vec<DraftFile>,
    // One operation per draft. Switching chats keeps it alive, deleting the draft cancels it.
    operation: Option<Task<()>>,
    progress: Option<(usize, usize)>,
    uploading: Option<String>,
    error: Option<String>,
}

impl Attachments {
    pub fn has_files(&self) -> bool {
        !self.files.is_empty()
    }
    pub fn visible(&self) -> bool {
        self.has_files() || self.pending() || self.error.is_some()
    }
    pub fn pending(&self) -> bool {
        self.operation.is_some()
    }

    fn start(
        &mut self,
        id: String,
        action: impl AsyncFnOnce(gpui::WeakEntity<Spark>, &mut gpui::AsyncApp) -> Result<()> + 'static,
        cx: &mut Context<Spark>,
    ) {
        self.operation = Some(cx.spawn(async move |this, cx| {
            let result = action(this.clone(), cx).await;
            let _ = this.update(cx, |view, cx| {
                if let Some(draft) = view.drafts.get_mut(&id) {
                    let files = &mut draft.attachments;
                    files.operation = None;
                    files.progress = None;
                    files.uploading = None;
                    if let Err(err) = result {
                        files.error = Some(err.to_string());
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

    fn confirm(&mut self, key: &str, file: Attachment) -> Result<()> {
        ensure!(
            !self.files.iter().any(|old| old.file.id == file.id),
            "Duplicate upload ID. Check attachments."
        );
        let row = self
            .files
            .iter_mut()
            .find(|row| row.file.id == key)
            .context("Attachment removed.")?;
        row.file = file;
        row.retry = None;
        Ok(())
    }

    pub fn can_send(&self, text: &str) -> bool {
        self.operation.is_none()
            && self.error.is_none()
            && self.files.iter().all(|f| f.retry.is_none())
            && (!text.trim().is_empty() || !self.files.is_empty())
    }

    pub fn add_to(&self, body: &mut Value) {
        if !self.files.is_empty() && self.files.iter().all(|f| f.retry.is_none()) {
            body["attachment_ids"] = self.files.iter().map(|a| json!(a.file.id)).collect();
        }
    }
}

impl Spark {
    // After check_project, compare the original draft and the latest known
    // registration. Switching chats can have a separate list refresh in flight.
    fn upload_target(&self, id: &str, path: &str, stamp: Option<&str>, handle: &str) -> bool {
        match stamp {
            Some(stamp) => {
                self.drafts
                    .get(id)
                    .and_then(|d| d.blank.as_deref())
                    .is_some_and(|c| {
                        c.project_path == path && c.registration.as_deref() == Some(stamp)
                    })
                    && self.projects.iter().any(|p| p.matches(path, stamp))
            }
            None => self
                .chats
                .get(id)
                .is_some_and(|c| c.local() && c.handle == handle && c.project_path == path),
        }
    }

    fn dismiss_file_error(&mut self, cx: &mut Context<Self>) {
        if let Some(draft) = self.active.as_ref().and_then(|id| self.drafts.get_mut(id)) {
            draft.attachments.error = None;
            cx.notify();
        }
    }

    fn change_files(
        &mut self,
        edit: Option<Edit<'_>>,
        dropped: Option<Vec<Picked>>,
        cx: &mut Context<Self>,
    ) {
        let Some((id, chat)) = self.selected() else {
            return;
        };
        let (id, project) = (id.to_owned(), chat.project_path.clone());
        if !self.chat_visible()
            || !self.draft_available(chat)
            || self.chat_action_pending(&id)
            || self.send_pending(&id)
        {
            return;
        }
        let registration = chat.registration.clone();
        let mode = chat.metadata.chat_mode;
        let api = self.api.clone();
        let handle = chat.handle.clone();
        let created = chat.created_at.clone();
        let Some(draft) = self.drafts.get_mut(&id) else {
            return;
        };
        let files = &mut draft.attachments;
        if files.pending() || draft.questions.is_pending() {
            return;
        }

        let mut deleted = None;
        let mut retry = None;
        match edit {
            Some(Edit::Remove(key)) => {
                let Some(index) = files.files.iter().position(|a| a.file.id == key) else {
                    return;
                };
                let row = files.files.remove(index);
                if row.retry.is_some() {
                    self.track_draft_mode(cx);
                    cx.notify();
                    return;
                }
                deleted = Some(row.file);
            }
            Some(Edit::Retry(key)) => {
                let Some(row) = files.files.iter().find(|a| a.file.id == key) else {
                    return;
                };
                let Some(bytes) = &row.retry else { return };
                retry = Some((row.file.clone(), bytes.clone()));
            }
            None => {
                if files.error.is_some() || files.files.len() >= MAX_FILES {
                    return;
                }
                draft.composed_in = draft.composed_in.or(mode);
            }
        }
        // Open the browser picker within the activating click.
        let selection =
            (deleted.is_none() && retry.is_none() && dropped.is_none()).then(|| pick(cx));
        let mut total: usize = files.files.iter().map(|a| a.file.size_bytes).sum();
        let mut slots = MAX_FILES - files.files.len();
        files.start(
            id.clone(),
            async move |view, cx| {
                // A dialog or an earlier upload can outlive the selection. Check the
                // original draft, including its registration, before every write.
                let check = async |cx: &gpui::AsyncApp| -> Result<()> {
                    if let Some(stamp) = &registration {
                        api.check_project(&project, stamp)
                            .await
                            .context("Could not verify draft project.")?;
                    } else if let Some(remote) = &api.remote {
                        ensure!(
                            api.read_chat(&id, &project)
                                .await
                                .is_some_and(|(generation, chat)| {
                                    generation == remote.generation
                                        && chat.local()
                                        && chat.project_path == project
                                        && chat.handle == handle
                                        && chat.created_at == created
                                }),
                            "Remote chat changed. Check the draft."
                        );
                    }
                    ensure!(
                        view.read_with(cx, |v, _| v.upload_target(
                            &id,
                            &project,
                            registration.as_deref(),
                            &handle
                        ))?,
                        "Chat changed. Check the draft."
                    );
                    Ok(())
                };
                if let Some(file) = deleted {
                    check(cx).await?;
                    api::json(api.attachment(reqwest::Method::DELETE, &id, &project, &file.id))
                        .await
                        .context("Removed from draft. Server cleanup failed.")?;
                    return Ok(());
                }
                let upload = async |local: Attachment,
                                    bytes: Vec<u8>,
                                    cx: &mut gpui::AsyncApp|
                       -> Result<()> {
                    view.update(cx, |v, cx| -> Result<()> {
                        v.drafts
                            .get_mut(&id)
                            .context("Draft closed.")?
                            .attachments
                            .uploading = Some(local.id.clone());
                        cx.notify();
                        Ok(())
                    })??;
                    check(cx).await?;
                    let data = api::json(api.upload(&id, &project, &local.filename, bytes)).await;
                    let Some(file) = data
                        .ok()
                        .and_then(|value| serde_json::from_value::<Attachment>(value).ok())
                        .filter(|f| f.valid() && f.size_bytes == local.size_bytes)
                    else {
                        // The row keeps the bounded original for an explicit retry.
                        return Ok(());
                    };
                    view.update(cx, |v, cx| {
                        v.drafts
                            .get_mut(&id)
                            .context("Draft closed.")?
                            .attachments
                            .confirm(&local.id, file)?;
                        cx.notify();
                        Ok(())
                    })?
                };
                if let Some((file, bytes)) = retry {
                    return upload(file, bytes, cx).await;
                }
                let batch = match selection {
                    Some(pick) => pick.await?,
                    None => dropped.unwrap_or_default(),
                };
                let count = batch.len().min(MAX_FILES);
                let mut failures = Vec::new();
                // Read and upload one file at a time. Bound even a batch of rejected files.
                for (ix, picked) in batch.into_iter().enumerate() {
                    if slots == 0 || ix == MAX_FILES {
                        failures.push("remaining files. Limit 10.".to_string());
                        break;
                    }
                    view.update(cx, |v, cx| -> Result<()> {
                        let draft = v.drafts.get_mut(&id).context("Draft closed.")?;
                        draft.attachments.uploading = None;
                        draft.attachments.progress = Some((ix + 1, count));
                        cx.notify();
                        Ok(())
                    })??;
                    let (name, bytes) = match read_file(picked, MAX_TOTAL - total).await {
                        Ok(data) => data,
                        Err(err) => {
                            failures.push(format!("selection #{} · {err}", ix + 1));
                            continue;
                        }
                    };
                    let thumbnail = if let Ok(format) = image::guess_format(&bytes)
                        && matches!(
                            format,
                            ImageFormat::Png
                                | ImageFormat::Jpeg
                                | ImageFormat::Gif
                                | ImageFormat::WebP
                        ) {
                        preview(bytes.clone(), format, (96, 96)).await.ok()
                    } else {
                        None
                    };
                    let local = Attachment {
                        id: format!("local:{}", uuid::Uuid::new_v4()),
                        filename: name,
                        size_bytes: bytes.len(),
                        media_type: String::new(),
                    };
                    view.update(cx, |v, cx| -> Result<()> {
                        let files = &mut v
                            .drafts
                            .get_mut(&id)
                            .context("Draft closed.")?
                            .attachments
                            .files;
                        files.push(DraftFile {
                            file: local.clone(),
                            retry: Some(bytes.clone()),
                            thumbnail: thumbnail.map(|image| {
                                cx.new(|cx| {
                                    cx.on_release(|image: &mut Arc<gpui::RenderImage>, cx| {
                                        cx.drop_image(image.clone(), None)
                                    })
                                    .detach();
                                    Arc::new(image)
                                })
                            }),
                        });
                        cx.notify();
                        Ok(())
                    })??;
                    total += bytes.len();
                    slots -= 1;
                    upload(local, bytes, cx).await?;
                }
                if let Some(first) = failures.first() {
                    if failures.len() == 1 {
                        anyhow::bail!("Skipped {first}");
                    }
                    anyhow::bail!("Skipped {first} (+{} more)", failures.len() - 1);
                }
                Ok(())
            },
            cx,
        );
    }

    fn paste_focused(&self, w: &Window, cx: &App) -> bool {
        self.chat_visible() && self.composer.focus_handle(cx).is_focused(w)
    }

    #[cfg(not(target_family = "wasm"))]
    fn paste(&mut self, _: &gpui_component::input::Paste, w: &mut Window, cx: &mut Context<Self>) {
        if !self.paste_focused(w, cx) {
            return;
        }
        // Read once. ClipboardItem::text() would turn file entries into path text.
        cx.stop_propagation();
        if self
            .active
            .as_ref()
            .is_some_and(|id| !self.send_pending(id) && !self.deleting_chat(id))
            && self.composer.read(cx).is_editable()
            && let Some(item) = cx.read_from_clipboard()
        {
            let (text, files) = clipboard_paste::split(item);
            if !files.is_empty() {
                self.change_files(None, Some(files), cx);
            }
            if !text.is_empty() {
                self.composer.update(cx, |s, cx| s.replace(text, w, cx));
            }
        }
    }

    pub(super) fn file_target(
        &self,
        composer: gpui::Div,
        draft: &Draft,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let epoch = self.slash.epoch;
        #[cfg(not(target_family = "wasm"))]
        let composer = composer.capture_action(cx.listener(Self::paste));
        composer.when(self.can_attach(draft), |area| {
            // GPUI converts external drags to mouse moves after its modality check.
            // Replay the first move after typing so GPUI can hit-test this drop.
            area.on_drag_move::<gpui::ExternalPaths>(|drag, w, cx| {
                if w.last_input_was_keyboard() {
                    let event = drag.event.clone();
                    w.defer(cx, move |w, cx| {
                        w.dispatch_event(gpui::PlatformInput::MouseMove(event), cx);
                    });
                }
            })
            .drag_over::<gpui::ExternalPaths>(|s, _, _, cx| {
                let colors = ui::colors(cx);
                s.border_color(colors.accent).bg(colors.drag)
            })
            .on_drop(cx.listener(move |v, _paths: &gpui::ExternalPaths, _, cx| {
                if epoch != v.slash.epoch {
                    return;
                }
                #[cfg(not(target_family = "wasm"))]
                let batch: Vec<_> = _paths
                    .paths()
                    .iter()
                    .take(MAX_FILES + 1)
                    .cloned()
                    .map(Picked::Path)
                    .collect();
                #[cfg(target_family = "wasm")]
                let batch: Vec<_> = web::dropped(MAX_FILES + 1).iter().collect();
                if !batch.is_empty() {
                    v.change_files(None, Some(batch), cx);
                }
            }))
        })
    }
}

fn check_size(size: u64, remaining: usize) -> Result<()> {
    ensure!(size <= MAX_FILE as u64, "Over 20 MiB.");
    ensure!(size <= remaining as u64, "Exceeds 50 MiB total.");
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[path = "clipboard_paste.rs"]
mod clipboard_paste;

#[cfg(not(target_family = "wasm"))]
enum Picked {
    Path(std::path::PathBuf),
    Image(gpui::Image),
}

#[cfg(not(target_family = "wasm"))]
fn pick(cx: &App) -> impl Future<Output = Result<Vec<Picked>>> + use<> {
    let dialog = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some("Attach".into()),
    });
    async move {
        Ok(dialog
            .await
            .ok()
            .and_then(Result::ok)
            .context("Could not open file picker.")?
            .unwrap_or_default()
            .into_iter()
            .take(MAX_FILES + 1)
            .map(Picked::Path)
            .collect())
    }
}

#[cfg(not(target_family = "wasm"))]
async fn read_file(picked: Picked, remaining: usize) -> Result<(String, Vec<u8>)> {
    use std::io::Read;
    let path = match picked {
        Picked::Path(path) => path,
        Picked::Image(image) => {
            check_size(image.bytes.len() as u64, remaining)?;
            return Ok((format!("image.{}", image.format.extension()), image.bytes));
        }
    };
    tokio::task::spawn_blocking(move || {
        ensure!(path.is_absolute(), "Choose a local file.");
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Choose a file.")?
            .to_owned();
        let meta = path.metadata().context("Cannot read file.")?;
        ensure!(meta.is_file(), "Choose a regular file.");
        check_size(meta.len(), remaining)?;
        let mut data = Vec::new();
        std::fs::File::open(path)
            .context("Cannot open file.")?
            .take(meta.len() + 1)
            .read_to_end(&mut data)
            .context("Cannot read file.")?;
        ensure!(data.len() as u64 == meta.len(), "File changed.");
        Ok((name, data))
    })
    .await?
}

#[cfg(target_family = "wasm")]
use web::{Picked, pick, read_file};

#[cfg(target_family = "wasm")]
pub(super) mod web {
    use super::*;
    use wasm_bindgen::{JsCast, prelude::*};
    use wasm_bindgen_futures::JsFuture;
    pub(super) type Picked = JsValue;

    #[wasm_bindgen(inline_js = "
        export function chooseFiles(limit) {
            return new Promise(resolve => {
                const input = document.createElement('input')
                input.type = 'file'
                input.multiple = true
                input.onchange = () => resolve(Array.prototype.slice.call(input.files, 0, limit))
                input.oncancel = () => resolve([])
                input.click()
            })
        }
        let transfer
        export function dropped(limit) {
            return transfer ? Array.prototype.slice.call(transfer.files, 0, limit) : []
        }
        export function listen(dispatch, paste, masked, limit) {
            const input = document.querySelector('textarea')
            const canvas = document.querySelector('canvas')
            // GPUI reuses the textarea across fields and drafts. End composition
            // before its desktop pointer handler moves focus and refocuses it.
            let composing = false
            input.addEventListener('compositionstart', () => composing = true)
            input.addEventListener('compositionend', () => composing = false)
            canvas.addEventListener('pointerdown', e => {
                if (composing && e.pointerType !== 'touch') input.blur()
            }, true)
            // Chromium exposes uncommitted IME text in GPUI's shared textarea
            // even when the canvas shows dots. Compose in a masked input and
            // deliver only the commit to the same, still-focused field.
            input.addEventListener('compositionstart', e => {
                const owner = masked()
                if (!owner) return
                e.stopImmediatePropagation()
                const field = document.createElement('input')
                field.type = 'password'
                field.autocomplete = 'off'
                field.setAttribute('aria-label', input.getAttribute('aria-label'))
                field.style.cssText = input.style.cssText
                field.onblur = () => {
                    field.value = ''
                    field.remove()
                }
                field.addEventListener('compositionend', event => {
                    if (document.activeElement !== field) return
                    if (event.data) masked(owner, event.data)
                    input.focus({preventScroll:true})
                })
                document.body.append(field)
                field.focus({preventScroll:true})
            }, true)
            // Direct insertions can bypass both keydown and composition.
            input.addEventListener('beforeinput', e => {
                if (!e.cancelable || !e.data || !e.inputType.startsWith('insert')) return
                const owner = masked()
                if (!owner) return
                e.preventDefault()
                e.stopImmediatePropagation()
                masked(owner, e.data)
            }, true)
            // Let the browser deliver the paste event instead of requesting
            // clipboard-read permission through the editor's Paste action.
            input.addEventListener('keydown', e => {
                const shortcut = (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'v'
                    || e.shiftKey && e.key === 'Insert'
                if (shortcut && !e.altKey) {
                    if (e.repeat) e.preventDefault()
                    if (e.repeat || paste()) e.stopImmediatePropagation()
                } else if (composing || e.isComposing || e.keyCode === 229) {
                    // GPUI dispatches shortcuts before checking composition. The
                    // commit key can report only 229. A default line break also
                    // submits via beforeinput, and Tab would leave the textarea.
                    e.stopImmediatePropagation()
                    if (e.key === 'Enter' || e.key === 'Tab') e.preventDefault()
                }
            }, true)
            input.addEventListener('paste', e => {
                const data = e.clipboardData
                if (!data?.files.length) return
                // GPUI would otherwise await the image and deliver any accompanying
                // text to whichever input happens to have focus at that time.
                e.stopImmediatePropagation()
                e.preventDefault()
                if (document.activeElement !== input) return
                paste(Array.prototype.slice.call(data.files, 0, limit))
                const text = data.getData('text/plain')
                if (text) {
                    const plain = new DataTransfer()
                    plain.setData('text/plain', text)
                    input.dispatchEvent(new ClipboardEvent('paste', { clipboardData: plain }))
                }
            }, true)
            for (const type of ['dragover','dragleave','drop']) {
                canvas.addEventListener(type, event => {
                    if (!event.dataTransfer.types.includes('Files')) return
                    event.preventDefault()
                    transfer = type === 'drop' ? event.dataTransfer : null
                    try { dispatch(type, event.offsetX, event.offsetY) }
                    finally { transfer = null }
                })
            }
        }
    ")]
    extern "C" {
        #[wasm_bindgen(js_name=chooseFiles)]
        fn choose_files(limit: usize) -> js_sys::Promise;
        pub(super) fn dropped(limit: usize) -> js_sys::Array;
        fn listen(dispatch: JsValue, paste: JsValue, masked: JsValue, limit: usize);
    }

    // The browser owns a single input bridge for the entire window.
    fn current(home: &gpui::WeakEntity<Spark>, cx: &App) -> gpui::WeakEntity<Spark> {
        home.read_with(cx, |view, _| {
            view.mounted_workspace().map(Entity::downgrade)
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| home.clone())
    }

    // GPUI web suppresses navigation but does not forward file drags. Let GPUI
    // hit-test the composer. Only the synchronous drop handler reads real Files.
    pub(crate) fn watch(window: &Window, cx: &App, view: gpui::WeakEntity<Spark>) {
        use gpui::{FileDropEvent::*, PlatformInput::FileDrop};
        let mut ime = window.to_async(cx);
        let masked = Closure::new(move |owner: Option<u64>, data: Option<String>| {
            use gpui::EntityInputHandler;
            ime.update(|w, cx| {
                let field = w.focused_input(cx)?;
                let field = field.as_input()?;
                let presentation = field.read(cx).presentation();
                if !presentation.is_masked() || presentation.is_readonly() {
                    return None;
                }
                let id = field.entity_id().as_u64();
                if owner == Some(id)
                    && let Some(text) = data
                {
                    field.update(cx, |s, cx| s.replace_text_in_range(None, &text, w, cx));
                }
                Some(id)
            })
            .ok()
            .flatten()
        });
        let mut composer = window.to_async(cx);
        let paste = Closure::new(move |files: JsValue| {
            composer
                .update(|w, cx| {
                    current(&view, cx)
                        .update(cx, |v, cx| {
                            if !v.paste_focused(w, cx) {
                                // Actual files still belong only to the composer.
                                return files.is_undefined() && w.has_focused_input(cx);
                            }
                            if !files.is_undefined() {
                                v.change_files(
                                    None,
                                    Some(js_sys::Array::from(&files).iter().collect()),
                                    cx,
                                );
                            }
                            true
                        })
                        .unwrap_or(false)
                })
                .unwrap_or(false)
        });
        let mut window = window.to_async(cx);
        let cb = Closure::new(move |kind: String, x: f32, y: f32| {
            let position = gpui::point(px(x), px(y));
            let _ = window.update(|w, cx| {
                if kind == "dragleave" {
                    w.dispatch_event(FileDrop(Exited), cx);
                } else {
                    w.dispatch_event(
                        FileDrop(Entered {
                            position,
                            paths: Default::default(),
                        }),
                        cx,
                    );
                    if kind == "drop" {
                        w.dispatch_event(FileDrop(Submit { position }), cx);
                    }
                }
            });
        });
        listen(
            cb.into_js_value(),
            paste.into_js_value(),
            masked.into_js_value(),
            MAX_FILES + 1,
        );
    }
    pub(super) fn pick(_: &App) -> impl Future<Output = Result<Vec<Picked>>> + use<> {
        let choice = choose_files(MAX_FILES + 1);
        async move {
            let list = JsFuture::from(choice)
                .await
                .map_err(|_| anyhow::anyhow!("Could not open file picker."))?;
            Ok(js_sys::Array::from(&list).iter().collect())
        }
    }
    pub(super) async fn read_file(value: Picked, remaining: usize) -> Result<(String, Vec<u8>)> {
        let file = value
            .dyn_into::<web_sys::File>()
            .map_err(|_| anyhow::anyhow!("Choose a regular file."))?;
        check_size(file.size() as u64, remaining)?;
        let buffer = JsFuture::from(file.array_buffer())
            .await
            .map_err(|_| anyhow::anyhow!("Cannot read file."))?;
        let data = js_sys::Uint8Array::new(&buffer);
        ensure!(data.length() as f64 == file.size(), "File changed.");
        Ok((file.name(), data.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_attachment_sizes() {
        assert_eq!(file_size(511), "511 B");
        assert_eq!(file_size(4312), "4.2 KB");
        assert_eq!(file_size(1887437), "1.8 MB");
    }

    #[gpui::test]
    fn failed_thumbnail_stays_in_place_until_its_own_upload_is_confirmed(
        cx: &mut gpui::TestAppContext,
    ) {
        let (app, mut cx) = crate::nav_tests::composer_window(cx);
        app.update(&mut cx, |app, cx| {
            let files = &mut app.drafts.get_mut("a").unwrap().attachments;
            let image = gpui::RenderImage::new([image::Frame::new(image::RgbaImage::new(2, 2))]);
            let thumbnail = cx.new(|_| Arc::new(image));
            for id in ["ready", "local:failed"] {
                files.files.push(DraftFile {
                    file: Attachment {
                        id: id.into(),
                        filename: "map.png".into(),
                        media_type: "image/png".into(),
                        size_bytes: 4,
                    },
                    retry: (id != "ready").then(|| vec![1; 4]),
                    thumbnail: (id != "ready").then(|| thumbnail.clone()),
                });
            }
            assert!(!files.can_send("caption"));
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("draft-thumbnail").unwrap().size.width,
            px(44.)
        );
        assert!(
            cx.update(|w, _| w.debug_a11y_tree_json().unwrap())
                .contains("Retry uploading 2 of 2")
        );
        app.update(&mut cx, |app, _| {
            let files = &mut app.drafts.get_mut("a").unwrap().attachments;
            let mut saved = files.files[0].file.clone();
            assert!(files.confirm("local:failed", saved.clone()).is_err());
            saved.id = "retried".into();
            files.confirm("local:failed", saved).unwrap();
            assert!(files.can_send("caption"));
            let mut body = json!({});
            files.add_to(&mut body);
            assert_eq!(body["attachment_ids"], json!(["ready", "retried"]));
        });
    }

    #[gpui::test]
    fn rejected_file_preserves_last_attachment_slot(cx: &mut gpui::TestAppContext) {
        let (app, mut cx) = crate::nav_tests::composer_window(cx);
        app.update(&mut cx, |app, cx| {
            let files = &mut app.drafts.get_mut("a").unwrap().attachments;
            for i in 0..MAX_FILES - 1 {
                files.files.push(DraftFile {
                    file: Attachment {
                        id: i.to_string(),
                        filename: format!("note-{i}.txt"),
                        media_type: "text/plain".into(),
                        size_bytes: 1,
                    },
                    retry: None,
                    thumbnail: None,
                });
            }
            let image = |size| {
                Picked::Image(gpui::Image::from_bytes(
                    gpui::ImageFormat::Png,
                    vec![0; size],
                ))
            };
            app.change_files(None, Some(vec![image(MAX_FILE + 1), image(4)]), cx);
        });
        cx.run_until_parked();
        app.read_with(&cx, |app, _| {
            let files = &app.drafts["a"].attachments;
            assert!(files.error.as_deref().unwrap().contains("Over 20 MiB"));
            assert_eq!(files.files.len(), MAX_FILES);
            // The offline API leaves the accepted file available for Retry.
            assert_eq!(
                files.files.last().unwrap().retry.as_deref(),
                Some([0; 4].as_slice())
            );
        });
    }

    #[test]
    fn file_and_message_limits_include_exactly_the_last_byte() {
        assert!(check_size(MAX_FILE as u64, MAX_TOTAL).is_ok());
        assert!(check_size(MAX_FILE as u64 + 1, MAX_TOTAL).is_err());
        let left = MAX_TOTAL - 2 * MAX_FILE;
        assert!(check_size(left as u64, left).is_ok());
        assert!(check_size(left as u64 + 1, left).is_err());
    }

    #[gpui::test]
    fn typing_keeps_the_composer_a_drop_target(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let window = cx.add_window(|w, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            spark.update(cx, |s, cx| {
                s.live = None;
                s.page = BasePage::Chat;
                s.active = Some("chat".into());
                s.chats.insert("chat".into(), Chat::default());
                s.drafts.entry("chat".into()).or_default();
                s.history.generation = Some("1".into());
                s.composer.update(cx, |input, cx| input.focus(w, cx));
            });
            Root::new(spark, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        cx.simulate_keystrokes("a");
        cx.update(|w, _| assert!(w.last_input_was_keyboard()));
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position: gpui::point(px(20.), px(20.)),
            paths: Default::default(),
        });
        cx.run_until_parked();
        cx.update(|w, _| assert!(!w.last_input_was_keyboard()));
        cx.simulate_event(gpui::FileDropEvent::Exited);
    }

    #[gpui::test]
    fn background_upload_ignores_an_unrelated_refresh_but_not_replacement(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let view = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            view.update(cx, |s, _| {
                s.live = None;
                s.projects.push(Project {
                    project_path: "/east".into(),
                    created_at: "one".into(),
                    folder_exists: true,
                    ..Default::default()
                });
                s.drafts.entry("away".into()).or_default().blank = Some(Box::new(Chat {
                    project_path: "/east".into(),
                    registration: Some("one".into()),
                    ..Default::default()
                }));
                s.active = Some("here".into());
                s.project_list = Some(Task::ready(()));
                assert!(!s.registry_ready());
                assert!(s.upload_target("away", "/east", Some("one"), ""));
                assert!(!s.upload_target("here", "/east", Some("one"), ""));
                s.projects[0].created_at = "two".into();
                assert!(!s.upload_target("away", "/east", Some("one"), ""));
                s.drafts.clear();
                assert!(!s.upload_target("away", "/east", Some("two"), ""));
            });
        });
    }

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
            let preview = decode(bytes.get_ref(), format, (720, 360)).unwrap();
            assert_eq!(preview.frame_count(), 1);
            assert_eq!(preview.size(0).width.0, 720);
            assert!(decode(&bytes.get_ref()[..12], format, (720, 360)).is_err());
        }
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(4097, 1)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        assert!(decode(bytes.get_ref(), ImageFormat::Png, (720, 360)).is_err());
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
                    draft.attachments.start(id.into(), async |_, _| Ok(()), cx);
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
            draft.attachments.files.push(DraftFile {
                file: Attachment {
                    id: id.into(),
                    filename: id.into(),
                    media_type: "text/plain".into(),
                    size_bytes: 4,
                },
                thumbnail: None,
                retry: None,
            });
        }
        // A failed selection must not silently send only the successful files.
        draft.attachments.error = Some("Skipped selection #2".into());
        assert!(!draft.attachments.can_send("Caption"));
        assert!(!draft.attachments.can_send(""));
        draft.attachments.error = None;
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
