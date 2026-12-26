#![cfg_attr(target_family = "wasm", no_main)]

mod api;
mod attachments;
mod history;
#[cfg(not(target_family = "wasm"))]
mod native;
mod questions;
mod sidebar;
mod transcript;

use anyhow::{Result, ensure};
use api::Api;
use gpui::{
    App, Bounds, Context, Entity, FontWeight, Task, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};
use gpui_component::{
    Disableable, Root, Sizable, Theme, ThemeMode,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
};
use history::{Batch, History};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use transcript::Transcript;

#[cfg(not(target_family = "wasm"))]
fn main() -> Result<()> {
    native::run()
}

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn launch(sans: Vec<u8>, bold: Vec<u8>, mono: Vec<u8>) {
    gpui_platform::web_init();
    run(
        gpui_platform::application_with_web_backend(gpui_platform::WebBackendPreference::WebGl),
        Api::browser(),
        vec![sans, bold, mono],
    );
}

fn run(app: gpui::Application, api: Api, fonts: Vec<Vec<u8>>) {
    app.run(move |cx| {
        gpui_component::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        if !fonts.is_empty() {
            cx.text_system()
                .add_fonts(fonts.into_iter().map(Into::into).collect())
                .expect("Load browser fonts");
            Theme::global_mut(cx).font_family = "DejaVu Sans".into();
            Theme::global_mut(cx).mono_font_family = "DejaVu Sans Mono".into();
        }
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        let bounds = Bounds::centered(None, size(px(1100.), px(780.)), cx);
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Spark".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(650.), px(420.))),
                app_id: Some("spark-gpui".into()),
                ..Default::default()
            },
            move |window, cx| {
                let view = cx.new(|cx| Spark::new(api, window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[derive(Default, Deserialize)]
struct Project {
    project_path: String,
    display_name: String,
    created_at: String,
    is_default: bool,
    is_favorite: bool,
    folder_exists: bool,
}

#[derive(Default, Deserialize)]
struct ChatMetadata {
    last_user_activity_at: Option<String>,
    created_by_conversation_id: Option<String>,
    created_by_environment_id: Option<String>,
    model: Option<String>,
}

#[derive(Default, Deserialize)]
struct Chat {
    metadata: ChatMetadata,
    created_at: String,
    needs_attention: bool,
    preview: String,
    title: String,
    handle: String,
    project_path: String,
    updated_at: String,
    running: bool,
}

#[derive(Default)]
struct Draft {
    attachments: attachments::Attachments,
    questions: questions::Questions,
    text: String,
    model: Option<Model>,
    // A lost HTTP reply can follow a committed send. Reuse its ID on retry.
    retry: Option<(Value, String)>,
}

impl Draft {
    fn turn(&self, project: &str, message: &str) -> (Value, String) {
        let mut body = json!({"message":message, "project_path":project});
        self.attachments.add_to(&mut body);
        if let Some(model) = &self.model {
            body["provider"] = json!(model.provider);
            body["model"] = json!(model.id);
        }
        let turn = self
            .retry
            .as_ref()
            .filter(|(previous, _)| previous == &body)
            .map(|(_, turn)| turn.clone())
            .unwrap_or_else(|| format!("turn-{}", uuid::Uuid::new_v4().simple()));
        (body, turn)
    }
}

#[derive(Clone, Deserialize)]
struct Model {
    provider: String,
    id: String,
    display: String,
}

const NEED_MODEL: &str = "Use “Choose model” below, then send your message again.";

struct Spark {
    sidebar: sidebar::SidebarState,
    projects: Vec<Project>,
    project_list: Option<Task<()>>,
    path: Entity<InputState>,
    adding: bool,
    models: Option<Vec<Model>>,
    model_list: Option<Task<()>>,
    icon: std::sync::Arc<gpui::Image>,
    api: Api,
    chats: HashMap<String, Chat>,
    active: Option<String>,
    drafts: HashMap<String, Draft>,
    composer: Entity<TextareaState>,
    transcript: Entity<Transcript>,
    history: History,
    live: Option<Task<()>>,
    older: Option<Task<()>>,
    sending: bool,
    error: Option<String>,
    disconnected: bool,
}

impl Spark {
    fn new(api: Api, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Message Spark")
                .auto_grow(2, 7)
                .submit_on_enter(true)
        });
        cx.subscribe_in(
            &composer,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        )
        .detach();
        let path =
            cx.new(|cx| InputState::new(window, cx).placeholder("Absolute project folder path"));
        cx.subscribe_in(&path, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.register(window, cx);
            }
        })
        .detach();
        let mut this = Self {
            sidebar: Default::default(),
            projects: Vec::new(),
            project_list: None,
            path,
            adding: false,
            models: None,
            model_list: None,
            icon: gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                include_bytes!("../../spark-desktop/icons/32x32.png").to_vec(),
            )
            .into(),
            api,
            composer,
            chats: HashMap::new(),
            drafts: HashMap::new(),
            active: None,
            transcript: cx.new(Transcript::new),
            history: History::default(),
            live: None,
            older: None,
            sending: false,
            error: None,
            disconnected: false,
        };
        // Cancel the live HTTP stream on the UI executor before stopping its loop.
        cx.on_release(|view, cx| {
            view.live = None;
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        })
        .detach();
        this.connect(cx);
        this
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending || self.active.as_ref() == Some(&id) {
            return;
        }
        self.adding = false;
        if let Some(previous) = self.active.replace(id.clone())
            && self.chats.contains_key(&previous)
        {
            self.drafts.entry(previous).or_default().text =
                self.composer.read(cx).value().to_string();
        }
        let text = std::mem::take(&mut self.drafts.entry(id).or_default().text);
        self.composer.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        self.connect(cx);
    }

    fn selected(&self) -> Option<(&str, &Chat)> {
        let id = self.active.as_deref()?;
        Some((id, self.chats.get(id)?))
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.disconnected = false;
        self.history = History::default();
        self.models = None;
        self.model_list = None;
        self.older = None;
        let request = self.api.live(
            self.selected()
                .map(|(id, chat)| (id, chat.project_path.as_str())),
        );
        let scope = self.active.clone();
        // Replacing the task closes the old subscription and its in-flight page.
        self.live = Some(cx.spawn(async move |this, cx| {
            let result = api::listen(request, |frame| {
                this.update_in(cx, |view, window, cx| {
                    if view.active != scope {
                        return Ok(());
                    }
                    view.receive(frame, window, cx)
                })?
            })
            .await;
            if let Err(error) = result {
                let _ = this.update(cx, |view, cx| {
                    if view.active == scope {
                        view.error = Some(error.to_string());
                        view.disconnected = true;
                        cx.notify();
                    }
                });
            }
        }));
        cx.notify();
    }

    fn receive(
        &mut self,
        mut frame: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let Some(payload) = frame.get_mut("payload").map(Value::take) else {
            anyhow::bail!("Missing event payload")
        };
        match frame["type"].as_str() {
            Some("projects.changed") => self.load_projects(cx),
            Some("resync_required") if frame["resource"]["kind"] == "projects" => {
                self.load_projects(cx)
            }
            Some("harness.checked") if self.models.is_some() => self.load_models(cx),
            Some("conversations.snapshot" | "conversations.changes") => {
                let batch: Batch = serde_json::from_value(payload)?;
                if frame["type"] == "conversations.snapshot" {
                    self.chats.clear();
                    self.load_projects(cx);
                } else if batch.rows.is_empty() {
                    return Ok(());
                }
                for row in batch.rows {
                    if row.deleted {
                        self.chats.remove(&row.id);
                    } else {
                        self.chats
                            .insert(row.id, serde_json::from_value(row.payload)?);
                    }
                }
                self.drafts.retain(|id, _| self.chats.contains_key(id));
                if self.chats.is_empty() && self.active.take().is_some() {
                    self.connect(cx);
                } else if self.selected().is_none()
                    && let Some(id) = self.first_chat()
                {
                    self.select(id, window, cx);
                }
                cx.notify();
            }
            Some("conversation.reset" | "conversations.reset") => {
                anyhow::bail!("Conversation data was reset")
            }
            Some("conversation.window" | "conversation.changes" | "conversation.stream_delta") => {
                let Some(id) = self.active.as_deref() else {
                    return Ok(());
                };
                if frame["resource"]["id"] != id {
                    return Ok(());
                }
                let reset = frame["type"] == "conversation.window";
                if frame["type"] == "conversation.stream_delta" {
                    if !self.history.delta(&payload) {
                        return Ok(());
                    }
                } else {
                    let batch: Batch = serde_json::from_value(payload)?;
                    // Spark emits the window or tombstone before the summary frame.
                    // Let that frame select the next chat, even after the last one disappears.
                    if batch.rows.is_empty()
                        || batch
                            .rows
                            .iter()
                            .any(|r| r.kind == "conversation" && r.deleted)
                    {
                        return Ok(());
                    }
                    self.history.merge(id, batch, reset)?;
                    cx.notify();
                }
                self.show(reset, cx);
            }
            _ => {}
        }
        Ok(())
    }

    fn show(&mut self, reset: bool, cx: &mut Context<Self>) {
        let (turns, segments) = self.history.ordered();
        if let Some(draft) = self.active.as_ref().and_then(|id| self.drafts.get_mut(id)) {
            draft.questions.sync(&segments);
        }
        self.transcript
            .update(cx, |view, cx| view.set(&turns, &segments, reset, cx));
    }

    fn earlier(&mut self, cx: &mut Context<Self>) {
        let (Some((id, chat)), Some(before)) = (self.selected(), &self.history.before) else {
            return;
        };
        let request = self.api.older(id, &chat.project_path, before);
        let id = id.to_owned();
        self.older = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request)
                .await
                .and_then(|page| Ok(serde_json::from_value(page)?));
            let _ = this.update(cx, |view, cx| {
                view.older = None;
                match result.and_then(|page| view.history.merge(&id, page, true)) {
                    Ok(()) => view.show(false, cx),
                    Err(error) => view.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn can_send(&self, cx: &App) -> bool {
        !self.sending
            && self.models.is_none()
            && !self.disconnected
            && self.history.loaded()
            && self
                .selected()
                .and_then(|(id, _)| self.drafts.get(id))
                .is_some_and(|draft| {
                    !draft.questions.is_pending()
                        && draft.attachments.can_send(&self.composer.read(cx).value())
                })
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) {
            return;
        }
        let (id, chat) = self.selected().unwrap();
        let id = id.to_owned();
        let message = self.composer.read(cx).value().trim().to_owned();
        let Some(draft) = self.drafts.get(&id) else {
            return;
        };
        let (body, turn) = draft.turn(&chat.project_path, &message);
        let mut payload = body.clone();
        payload["client_turn_id"] = json!(turn);
        let request = self.api.post(&id, &["turns"], payload);
        self.sending = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = api::json(request).await.and_then(|ack| {
                ensure!(ack["client_turn_id"] == turn, "Unconfirmed message");
                Ok(())
            });
            let _ = this.update_in(cx, |view, window, cx| {
                view.sending = false;
                let Some(draft) = view.drafts.get_mut(&id) else {
                    // The conversation was deleted while the send was in flight.
                    if let Some(next) = view.first_chat() {
                        view.select(next, window, cx);
                    }
                    cx.notify();
                    return;
                };
                match result {
                    Ok(()) => {
                        draft.retry = None;
                        draft.attachments = Default::default();
                        draft.model = None;
                        view.composer.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                            input.focus(window, cx);
                        });
                    }
                    Err(error) => {
                        draft.retry = Some((body, turn));
                        // Spark's no-model response otherwise points to the React settings page.
                        let detail = error.to_string();
                        view.error = Some(if detail == "400 Bad Request No model is selected. Choose a model in Settings." {
                            NEED_MODEL.to_owned()
                        } else {
                            format!("Send not confirmed. {error}")
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_projects(&mut self, cx: &mut Context<Self>) {
        let request = self.api.projects();
        self.project_list = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request)
                .await
                .and_then(|data| Ok(serde_json::from_value(data)?));
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(projects) => view.projects = projects,
                    Err(error) => view.error = Some(format!("Could not list projects. {error}")),
                }
                cx.notify();
            });
        }));
    }

    fn load_models(&mut self, cx: &mut Context<Self>) {
        let Some((_, chat)) = self.selected() else {
            return;
        };
        let request = self.api.models(&chat.project_path);
        self.model_list = Some(cx.spawn(async move |this, cx| {
            let result = api::json(request)
                .await
                .and_then(|mut data| Ok(serde_json::from_value(data["models"].take())?));
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(models) => view.models = Some(models),
                    Err(error) => view.error = Some(format!("Could not list models. {error}")),
                }
                view.model_list = None;
                cx.notify();
            });
        }));
    }

    fn submit(
        &mut self,
        request: reqwest::RequestBuilder,
        window: &mut Window,
        cx: &mut Context<Self>,
        apply: impl FnOnce(&mut Self, Value, &mut Window, &mut Context<Self>) -> Result<()> + 'static,
    ) {
        if self.sending {
            return;
        }
        self.error = None;
        self.sending = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = api::json(request).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.sending = false;
                if let Err(error) = result.and_then(|data| apply(view, data, window, cx)) {
                    view.error = Some(error.to_string());
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn new_chat(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(
            self.api.create(&path),
            window,
            cx,
            move |view, data, window, cx| {
                let Some(id) = data["conversation_id"].as_str() else {
                    anyhow::bail!("Missing conversation ID")
                };
                ensure!(
                    data["project_path"] == path,
                    "Unexpected conversation project"
                );
                // The POST may finish before the summary stream reports the new chat.
                view.chats.entry(id.to_owned()).or_insert_with(|| Chat {
                    title: "New chat".into(),
                    project_path: path,
                    ..Default::default()
                });
                view.select(id.to_owned(), window, cx);
                Ok(())
            },
        );
    }

    fn add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding = true;
        self.path.update(cx, |path, cx| path.focus(window, cx));
        cx.notify();
    }

    fn register(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.path.read(cx).value().trim().to_owned();
        if path.is_empty() {
            self.error = Some("Enter an absolute path to an existing project folder.".into());
            cx.notify();
            return;
        }
        self.submit(
            self.api.register(&path),
            window,
            cx,
            |view, data, window, cx| {
                let _: Project = serde_json::from_value(data)?;
                view.load_projects(cx);
                view.adding = false;
                view.path
                    .update(cx, |input, cx| input.set_value("", window, cx));
                Ok(())
            },
        );
    }

    fn interrupt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, chat)) = self.selected() else {
            return;
        };
        let request = self.api.post(
            id,
            &["interrupt"],
            json!({"project_path":chat.project_path}),
        );
        self.submit(request, window, cx, |_, ack, _, _| {
            ensure!(
                ack["interrupted"] == true,
                "No running turn was interrupted."
            );
            Ok(())
        });
    }
}

impl Render for Spark {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = rgb(0xa0a4b2);
        let border = rgb(0x33353d);
        let accent = rgb(0xa6c4ff);
        let sidebar = self.sidebar(cx).into_any_element();

        let mut panel = div().flex().flex_col().flex_1().min_w_0().min_h_0();
        if let Some((_, chat)) = self.selected() {
            panel = panel.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_4()
                    .h_16()
                    .px_6()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(chat.title.clone()),
                    )
                    .when(chat.running, |row| {
                        row.child(div().text_sm().text_color(accent).child("Working…"))
                            .child(
                                Button::new("interrupt")
                                    .small()
                                    .label("Stop")
                                    .accessibility_label("Interrupt this turn")
                                    .disabled(self.sending)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.interrupt(window, cx)
                                    })),
                            )
                    })
                    .when(self.history.before.is_some(), |row| {
                        row.child(
                            Button::new("older")
                                .small()
                                .label("Load earlier")
                                .disabled(self.older.is_some() || self.disconnected)
                                .on_click(cx.listener(|view, _, _, cx| view.earlier(cx))),
                        )
                    }),
            );
        }
        if self.adding {
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_6()
                    .py_3()
                    .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" && !view.sending {
                            view.adding = false;
                            cx.notify();
                        }
                    }))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.path)
                                .aria_label("Project folder")
                                .readonly(self.sending),
                        ),
                    )
                    .child(
                        Button::new("register")
                            .label("Add")
                            .primary()
                            .disabled(self.sending)
                            .on_click(cx.listener(|view, _, window, cx| view.register(window, cx))),
                    )
                    .child(
                        Button::new("cancel-path")
                            .label("Cancel")
                            .ghost()
                            .disabled(self.sending)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.adding = false;
                                cx.notify();
                            })),
                    ),
            );
        }
        if let Some(error) = &self.error {
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_6()
                    .py_2()
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(rgb(0xffab99))
                            .child(error.clone()),
                    )
                    .child(
                        Button::new("reload")
                            .small()
                            .label("Reload")
                            .disabled(self.sending)
                            .on_click(cx.listener(|view, _, _, cx| view.connect(cx))),
                    ),
            );
        }
        if let Some(questions) = self.question_panel(window, cx) {
            panel = panel.child(self.transcript.clone()).child(questions);
        } else if let Some((id, chat)) = self.selected()
            && self.history.loaded()
            && let Some(draft) = self.drafts.get(id)
        {
            let chosen = draft
                .model
                .as_ref()
                .map(|m| m.display.as_str())
                .or(chat.metadata.model.as_deref())
                .unwrap_or("Choose model");
            panel = panel.child(self.transcript.clone());
            if let Some(models) = &self.models {
                panel = panel.child(
                    div()
                        .id("models")
                        .mx_6()
                        .mb_2()
                        .flex_shrink_0()
                        .bg(rgb(0x26282f))
                        .rounded_lg()
                        .p_2()
                        .child(
                            div()
                                .text_xs()
                                .px_2()
                                .py_1()
                                .text_color(muted)
                                .child("Select a model for this chat"),
                        )
                        .max_h(px(170.))
                        .overflow_y_scroll()
                        .when(models.is_empty(), |list| {
                            list.child(if self.model_list.is_some() {
                                "Checking available models…"
                            } else {
                                "No models available yet. Check your provider and try again."
                            })
                        })
                        .children(models.iter().map(|model| {
                            let model = model.clone();
                            Button::new(format!("{}:{}", model.provider, model.id))
                                .ghost()
                                .small()
                                .w_full()
                                .justify_start()
                                .disabled(self.sending)
                                .label(format!("{} · {}", model.provider, model.display))
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    if let Some(id) = &view.active {
                                        view.drafts.entry(id.clone()).or_default().model =
                                            Some(model.clone());
                                    }
                                    if view.error.as_deref() == Some(NEED_MODEL) {
                                        view.error = None;
                                    }
                                    view.models = None;
                                    view.model_list = None;
                                    view.composer
                                        .update(cx, |input, cx| input.focus(window, cx));
                                    cx.notify();
                                }))
                        })),
                );
            }
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .mx_6()
                    .mb_5()
                    .p_3()
                    .rounded_xl()
                    .bg(rgb(0x26282f))
                    .border_1()
                    .border_color(rgb(0x424653))
                    .child(self.file_rows(draft, cx))
                    .child(
                        Textarea::new(&self.composer)
                            .aria_label("Message Spark")
                            .appearance(false)
                            .bordered(false)
                            .readonly(self.sending),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .mt_2()
                            .gap_2()
                            .child(self.attach_button(draft, cx))
                            .child(
                                Button::new("choose-model")
                                    .small()
                                    .ghost()
                                    .label(
                                        if self.models.is_some() {
                                            "Close models"
                                        } else {
                                            chosen
                                        }
                                        .to_string(),
                                    )
                                    .disabled(self.sending || chat.running)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if view.models.take().is_some() {
                                            view.model_list = None;
                                        } else {
                                            view.models = Some(Vec::new());
                                            view.load_models(cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_center()
                                    .child("Enter to send   ·   Shift+Enter for a new line"),
                            )
                            .child(
                                Button::new("send")
                                    .primary()
                                    .label("Send")
                                    .disabled(!self.can_send(cx))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.send(window, cx)),
                                    ),
                            ),
                    ),
            );
        } else {
            let mut empty = div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_4()
                .text_color(muted);
            if self.disconnected {
                empty = empty.child("Disconnected");
            } else if self.active.is_some() {
                empty = empty.child("Loading conversation…");
            } else if let Some(home) = self.projects.iter().find(|p| p.is_default) {
                let path = home.project_path.clone();
                empty = empty
                    .child(gpui::img(self.icon.clone()).size_10())
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xeaeaf0))
                            .child("Start a conversation"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("new-home")
                                    .primary()
                                    .label("New chat in Home")
                                    .disabled(self.sending || !home.folder_exists)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.new_chat(path.clone(), w, cx)
                                    })),
                            )
                            .child(
                                Button::new("add-folder")
                                    .label("Add project")
                                    .disabled(self.sending)
                                    .on_click(cx.listener(|v, _, w, cx| v.add_project(w, cx))),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .child("Use + New beside a project to chat in that folder."),
                    );
            }
            panel = panel.child(empty);
        }
        div()
            .size_full()
            .flex()
            .text_color(rgb(0xeaeaf0))
            .bg(rgb(0x1d1e24))
            .child(sidebar)
            .child(panel)
    }
}
