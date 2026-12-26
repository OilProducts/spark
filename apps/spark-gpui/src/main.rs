#![cfg_attr(target_family = "wasm", no_main)]

mod api;
mod history;
#[cfg(not(target_family = "wasm"))]
mod native;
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
    input::{InputEvent, Textarea, TextareaState},
};
use history::{Batch, History};
use serde::Deserialize;
use serde_json::Value;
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

#[derive(Deserialize)]
struct Chat {
    title: String,
    handle: String,
    project_path: String,
    updated_at: String,
    running: bool,
}

#[derive(Default)]
struct Draft {
    text: String,
    // A lost HTTP reply can follow a committed send. Reuse its ID on retry.
    retry: Option<(String, String)>,
}

struct Spark {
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
        let mut this = Self {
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
        if let Some(previous) = self.active.replace(id.clone()) {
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
            Some("conversations.snapshot" | "conversations.changes") => {
                let batch: Batch = serde_json::from_value(payload)?;
                if frame["type"] == "conversations.snapshot" {
                    self.chats.clear();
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
                if self.chats.is_empty() && self.active.take().is_some() {
                    self.connect(cx);
                } else if self.selected().is_none()
                    && let Some((id, _)) = self.recent().first()
                {
                    self.select((*id).clone(), window, cx);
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

    fn show(&self, reset: bool, cx: &mut Context<Self>) {
        let (turns, segments) = self.history.ordered();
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
            && !self.disconnected
            && self.history.loaded()
            && self.selected().is_some()
            && !self.composer.read(cx).value().trim().is_empty()
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) {
            return;
        }
        let (id, chat) = self.selected().unwrap();
        let id = id.to_owned();
        let message = self.composer.read(cx).value().trim().to_owned();
        let turn = self
            .drafts
            .get(&id)
            .and_then(|draft| draft.retry.as_ref())
            .filter(|(text, _)| text == &message)
            .map(|(_, turn)| turn.clone())
            .unwrap_or_else(|| format!("turn-{}", uuid::Uuid::new_v4().simple()));
        let request = self.api.send(&id, &chat.project_path, &message, &turn);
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
                let draft = view.drafts.entry(id).or_default();
                match result {
                    Ok(()) => {
                        draft.retry = None;
                        view.composer.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                            input.focus(window, cx);
                        });
                    }
                    Err(error) => {
                        draft.retry = Some((message, turn));
                        view.error = Some(format!("Send not confirmed. {error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn recent(&self) -> Vec<(&String, &Chat)> {
        let mut chats: Vec<_> = self.chats.iter().collect();
        chats.sort_unstable_by_key(|(id, chat)| (std::cmp::Reverse(&chat.updated_at), *id));
        chats
    }
}

impl Render for Spark {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = rgb(0xa0a4b2);
        let border = rgb(0x33353d);
        let accent = rgb(0xa6c4ff);
        let sidebar = div()
            .flex()
            .flex_col()
            .w(px(238.))
            .flex_shrink_0()
            .bg(rgb(0x16171c))
            .border_r_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .h_16()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(gpui::img(self.icon.clone()).size_7())
                    .child("Spark"),
            )
            .child(
                div()
                    .px_5()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child("Conversations"),
            )
            .child(
                div()
                    .id("conversations")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .children(self.recent().into_iter().map(|(id, chat)| {
                        let active = self.active.as_ref() == Some(id);
                        let id = id.clone();
                        let project = chat
                            .project_path
                            .rsplit(['/', '\\'])
                            .next()
                            .unwrap_or_default();
                        let detail = if chat.running {
                            format!("{project}  ·  Working")
                        } else {
                            format!("{project}  ·  {}", chat.handle)
                        };
                        Button::new(id.clone())
                            .accessibility_label(chat.title.clone())
                            .aria_selected(active)
                            .ghost()
                            .disabled(self.sending)
                            .w_full()
                            .h(px(58.))
                            .px_3()
                            .mb_1()
                            .when(active, |b| b.bg(rgb(0x2a3244)))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .w_full()
                                    .min_w_0()
                                    .child(div().truncate().text_sm().child(chat.title.clone()))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(if active || chat.running {
                                                accent
                                            } else {
                                                muted
                                            })
                                            .child(detail),
                                    ),
                            )
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.select(id.clone(), window, cx)
                            }))
                    })),
            );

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
        if self.selected().is_some() && self.history.loaded() {
            panel = panel.child(self.transcript.clone()).child(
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
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Enter to send   ·   Shift+Enter for a new line"),
                            )
                            .child(
                                Button::new("send")
                                    .primary()
                                    .label(if self.sending { "Sending…" } else { "Send" })
                                    .disabled(!self.can_send(cx))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.send(window, cx)),
                                    ),
                            ),
                    ),
            );
        } else {
            panel = panel.child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_color(muted)
                    .child(if self.disconnected {
                        "Disconnected"
                    } else if self.active.is_some() {
                        "Loading conversation…"
                    } else {
                        "Open a conversation or start one in Spark."
                    }),
            );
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
