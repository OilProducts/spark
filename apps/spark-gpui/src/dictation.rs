//! The window owns one cancellable draft operation. Only the worker owns audio.
#[path = "../../spark-desktop/src/dictation/capture.rs"]
mod capture;
#[path = "../../spark-desktop/src/dictation/model.rs"]
mod model;

use super::*;
use std::path::Path;
use std::sync::{Mutex, mpsc};
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) enum State {
    #[default]
    Idle,
    Offer,
    Installing {
        _task: Task<()>,
    },
    Ready,
    Failed(String),
    Active {
        identity: Option<history::HistoryIdentity>,
        phase: Phase,
        _task: Task<()>,
    },
}

pub(super) enum Phase {
    Starting,
    Recording {
        stop: mpsc::Sender<()>,
        _timer: Task<()>,
    },
    Transcribing,
}

impl State {
    pub fn active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    // Dropping the task discards late results. Dropping the sender releases
    // the worker without requesting recognition. Installation belongs to home.
    pub fn cancel(&mut self) {
        if !matches!(self, Self::Installing { .. }) {
            *self = Self::Idle;
        }
    }

    fn stop(&mut self) {
        if let Self::Active { phase, .. } = self
            && let Phase::Recording { stop, .. } = phase
        {
            // A disconnected worker will report its failure through the task.
            let _ = stop.send(());
            *phase = Phase::Transcribing;
        }
    }
}

pub(super) fn watch(window: &mut Window, cx: &mut Context<Spark>) {
    cx.observe_self(|v, _| {
        if !matches!(v.dictation, State::Idle) && !v.can_dictate() {
            v.dictation.cancel();
        }
    })
    .detach();
    cx.observe_window_visibility(window, |v, visibility, _, _| {
        if !visibility.is_visible() {
            v.dictation.cancel();
        }
    })
    .detach();
}

// A cancelled inference may still be winding down. Never queue a fresh
// microphone start behind it or load two copies of the model at once.
fn record(
    dir: &Path,
    started: oneshot::Sender<mpsc::Sender<()>>,
) -> Result<Option<String>, String> {
    static WORKER: Mutex<()> = Mutex::new(());
    let _guard = WORKER
        .try_lock()
        .map_err(|_| "Dictation is busy. Try again shortly.")?;
    if !model::ready(dir) {
        return Ok(None);
    }
    let (stop, command) = mpsc::channel();
    let cancelled = "Dictation cancelled.";
    if started.is_closed() {
        return Err(cancelled.into());
    }
    let recording = capture::Recording::start()
        .map_err(|_| "Cannot start dictation. Check your microphone and permissions.")?;
    started.send(stop).map_err(|_| cancelled)?;
    // Release independently of the UI's 60-second stop, even if it stalls.
    command
        .recv_timeout(Duration::from_secs(capture::MAX_SECONDS + 5))
        .map_err(|_| "Dictation ended. Please try again.")?;
    let audio = recording.finish().map_err(|_| "Microphone input failed.")?;
    model::transcribe(dir, audio.rate, &audio.samples).map(Some)
}

impl Spark {
    fn can_dictate(&self) -> bool {
        let Some((id, draft)) = self.composer_draft() else {
            return false;
        };
        self.chat_visible()
            && self.history_ready()
            && !self.disconnected
            && !self.awaiting_live_sync
            && !draft.questions.is_pending()
            && !self.draft_locked(draft)
            && !matches!(&self.dictation, State::Active { identity, .. } if *identity != self.history_identity(id))
    }

    fn start_dictation(&mut self, download: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(home) = &self.api.home else { return };
        if !w.is_visible() || !self.can_dictate() || self.composer.read(cx).is_composing() {
            return;
        }
        let dir = home.join("models").join(model::NAME);
        self.dictation = match (download, &self.dictation) {
            (true, State::Offer) => State::Installing {
                _task: cx.spawn(async move |this, cx| {
                    let installed =
                        tokio::task::spawn_blocking(move || model::install(&dir).is_ok()).await;
                    let _ = this.update(cx, |v, cx| {
                        v.dictation = if matches!(installed, Ok(true)) {
                            State::Ready
                        } else {
                            State::Failed(
                                "Download failed. Check your connection and disk space.".into(),
                            )
                        };
                        cx.notify();
                    });
                }),
            },
            (false, State::Idle | State::Ready) => {
                self.slash.reset(false);
                State::Active {
                    identity: self.history_identity(self.active.as_ref().unwrap()),
                    phase: Phase::Starting,
                    _task: cx.spawn_in(w, async move |this, cx| {
                        let (started, ready) = oneshot::channel();
                        let worker = tokio::task::spawn_blocking(move || record(&dir, started));
                        if let Ok(stop) = ready.await {
                            let _ = this.update_in(cx, |v, w, cx| v.recording_started(stop, w, cx));
                        }
                        let result = worker
                            .await
                            .unwrap_or_else(|_| Err("Dictation failed.".into()));
                        let _ = this.update_in(cx, |v, w, cx| v.finish_dictation(result, w, cx));
                    }),
                }
            }
            _ => return,
        };
        self.composer.update(cx, |s, cx| s.focus(w, cx));
        cx.notify();
    }

    fn recording_started(&mut self, stop: mpsc::Sender<()>, w: &Window, cx: &mut Context<Self>) {
        if !w.is_visible() || !self.can_dictate() {
            self.dictation.cancel();
        } else if let State::Active { phase, .. } = &mut self.dictation {
            *phase = Phase::Recording {
                stop,
                _timer: cx.spawn(async |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(capture::MAX_SECONDS))
                        .await;
                    let _ = this.update(cx, |v, cx| {
                        v.dictation.stop();
                        cx.notify();
                    });
                }),
            };
        }
        cx.notify();
    }

    fn finish_dictation(
        &mut self,
        result: Result<Option<String>, String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dictating() {
            return;
        }
        self.dictation = if !w.is_visible() || !self.can_dictate() {
            State::Idle
        } else {
            match result {
                Ok(None) => State::Offer,
                Err(error) => State::Failed(error),
                Ok(Some(_)) if self.composer.read(cx).is_composing() => {
                    State::Failed("Text not inserted. Finish composing and try again.".into())
                }
                Ok(Some(_)) if self.composer.read(cx).selections().len() != 1 => {
                    State::Failed("Text not inserted. Use a single selection and try again.".into())
                }
                Ok(Some(mut text)) => {
                    self.composer.update(cx, |s, cx| {
                        let draft = s.value();
                        let range = s.selected_range();
                        if draft[..range.start].ends_with(|c: char| !c.is_whitespace())
                            && !text.starts_with(['.', ',', '!', '?'])
                        {
                            text.insert(0, ' ');
                        }
                        if draft[range.end..].starts_with(char::is_alphanumeric) {
                            text.push(' ');
                        }
                        s.replace(text, w, cx);
                    });
                    self.track_draft_mode(cx);
                    self.slash.reset(false);
                    State::Idle
                }
            }
        };
        cx.notify();
    }

    pub(super) fn dictation_key(
        &mut self,
        e: &gpui::KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let controls = w.context_stack().iter().any(|k| k.contains("Dictation"));
        match e.keystroke.key.as_str() {
            "enter" if controls || self.dictating() => self.keys.hold("enter", cx),
            "space" if controls => self.keys.hold("space", cx),
            "escape"
                if !e.keystroke.modifiers.modified()
                    && !e.is_held
                    && !matches!(self.dictation, State::Idle | State::Installing { .. }) =>
            {
                self.dictation.cancel();
                if controls && !self.composer.read(cx).is_composing() {
                    self.composer.update(cx, |s, cx| s.focus(w, cx));
                }
                w.prevent_default();
                cx.stop_propagation();
                cx.notify();
            }
            _ => {}
        }
    }

    pub(super) fn dictation_row(&self, cx: &Context<Self>) -> impl IntoElement {
        use Phase::*;
        use State::*;
        let (label, status) = match &self.dictation {
            Idle => (Some("Start dictation"), "Offline on this device"),
            Offer => (Some("Download 466 MiB"), "NVIDIA Parakeet v3"),
            Installing { .. } => (None, "Downloading NVIDIA Parakeet…"),
            Ready => (Some("Start dictation"), "Model installed"),
            Failed(error) => (None, error.as_str()),
            Active {
                phase: Starting, ..
            } => (None, "Starting dictation…"),
            Active {
                phase: Recording { .. },
                ..
            } => (Some("Stop"), "Recording locally · 60 s limit"),
            Active {
                phase: Transcribing,
                ..
            } => (None, "Transcribing locally…"),
        };
        let epoch = self.chat_epoch;
        let download = matches!(self.dictation, Offer);
        let stop = self.dictating();
        gpui_component::h_flex()
            .key_context("Dictation")
            .gap_2()
            .pb_1()
            .flex_wrap()
            .text_xs()
            .when_some(label, |row, label| {
                row.child(
                    Button::new((label, epoch))
                        .xsmall()
                        .label(label)
                        .disabled(
                            !self.can_dictate()
                                || (!self.dictating() && self.composer.read(cx).is_composing()),
                        )
                        .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                            if e.click_count() != 1 || v.chat_epoch != epoch {
                                return;
                            }
                            if stop {
                                v.dictation.stop();
                                if !v.composer.read(cx).is_composing() {
                                    v.composer.update(cx, |s, cx| s.focus(w, cx));
                                }
                                cx.notify();
                            } else {
                                v.start_dictation(download, w, cx);
                            }
                        })),
                )
            })
            .child(
                div()
                    .id("dictation-status")
                    .role(gpui::Role::Status)
                    .aria_label(status.to_owned())
                    .child(status.to_owned()),
            )
            .when(
                !matches!(self.dictation, Idle | Ready | Installing { .. }),
                |row| {
                    row.child(
                        Button::new(("dictation-cancel", epoch))
                            .xsmall()
                            .label(if self.dictating() {
                                "Cancel (Esc)"
                            } else {
                                "Dismiss"
                            })
                            .on_click(cx.listener(move |v, _, w, cx| {
                                if v.chat_epoch == epoch {
                                    v.dictation.cancel();
                                    v.composer.update(cx, |s, cx| s.focus(w, cx));
                                    cx.notify();
                                }
                            })),
                    )
                },
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{EntityInputHandler, TestAppContext, VisualTestContext};

    // No runtime, model, network or microphone. Drive the real UI side of
    // the worker channel and deliver transcripts under test control.
    fn composer(cx: &mut TestAppContext) -> (Entity<Spark>, VisualTestContext) {
        cx.update(gpui_component::init);
        cx.update(slash::bind_keys);
        let mut view = None;
        let window = cx.add_window(|w, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            spark.update(cx, |v, cx| {
                v.live = None;
                v.page = BasePage::Chat;
                v.active = Some("a".into());
                v.chats.insert(
                    "a".into(),
                    Chat {
                        scope: "workspace".into(),
                        handle: "trail".into(),
                        metadata: ChatMetadata {
                            revision: 1,
                            settings_revision: Some(0),
                            chat_mode: Some(mode::Mode::Chat),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
                v.drafts.entry("a".into()).or_default();
                v.history.generation = Some("db".into());
                v.summary_generation = Some("db".into());
                v.composer.update(cx, |s, cx| s.focus(w, cx));
            });
            view = Some(spark.clone());
            Root::new(spark, w, cx)
        });
        (
            view.unwrap(),
            VisualTestContext::from_window(window.into(), cx),
        )
    }

    fn recording(view: &Entity<Spark>, cx: &mut VisualTestContext) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                assert!(v.can_dictate());
                v.dictation = State::Active {
                    identity: v.history_identity("a"),
                    phase: Phase::Starting,
                    _task: Task::ready(()),
                };
                v.recording_started(tx, w, cx);
                assert!(v.dictating());
            })
        });
        cx.run_until_parked();
        rx
    }

    #[gpui::test]
    fn stop_inserts_once_at_the_current_selection_and_respects_ime(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let clip = recording(&view, &mut cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.dictation.stop();
                v.dictation.stop();
                assert_eq!(clip.try_iter().count(), 1);
                v.composer.update(cx, |s, cx| {
                    s.set_value("🌲old林", w, cx);
                    s.set_selected_range(4..7, cx);
                });
                v.finish_dictation(Ok(Some("map".into())), w, cx);
                assert_eq!(v.composer.read(cx).value(), "🌲 map 林");
                assert_eq!(v.composer.read(cx).selected_range(), 9..9);
                assert!(!v.send_pending("a"));
                assert!(v.drafts["a"].composed_in.is_some());
            })
        });
        let _clip = recording(&view, &mut cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.dictation.stop();
                v.composer.update(cx, |s, cx| {
                    s.replace_and_mark_text_in_range(None, "漢", None, w, cx)
                });
                let original = v.composer.read(cx).value();
                v.finish_dictation(Ok(Some("late".into())), w, cx);
                assert!(matches!(v.dictation, State::Failed(_)));
                assert!(v.composer.read(cx).is_composing());
                assert_eq!(v.composer.read(cx).value(), original);
            })
        });
    }

    #[gpui::test]
    fn enter_and_slash_cannot_submit_or_insert_until_a_new_press(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let clip = recording(&view, &mut cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.composer.update(cx, |s, cx| s.set_value("/he", w, cx));
                v.slash.reset(true);
                assert!(v.completion(cx).is_some());
                v.send(w, cx);
                assert_eq!(v.composer.read(cx).value(), "/he");
                v.slash.reset(false);
                v.composer.update(cx, |s, cx| s.set_value("/help", w, cx));
                v.send(w, cx);
                assert_eq!(v.composer.read(cx).value(), "/help");
            })
        });
        let enter = || gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        cx.simulate_event(enter());
        cx.simulate_keystrokes("escape");
        assert_eq!(clip.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        cx.simulate_event(enter());
        view.read_with(&cx, |v, cx| {
            assert_eq!(v.composer.read(cx).value(), "/help")
        });
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: enter().keystroke,
        });
        cx.simulate_event(enter());
        view.read_with(&cx, |v, cx| assert_eq!(v.composer.read(cx).value(), "/"));
    }

    #[gpui::test]
    fn a_round_trip_drops_the_old_recognition_even_with_a_new_recording(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let (done, result) = oneshot::channel();
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.composer
                    .update(cx, |s, cx| s.set_value("original", w, cx));
                v.dictation = State::Active {
                    identity: v.history_identity("a"),
                    phase: Phase::Transcribing,
                    _task: cx.spawn_in(w, async move |this, cx| {
                        let text = result.await.unwrap();
                        this.update_in(cx, |v, w, cx| v.finish_dictation(Ok(Some(text)), w, cx))
                            .unwrap();
                    }),
                };
                v.select("b".into(), w, cx);
                v.select("a".into(), w, cx);
                v.live = None;
                v.history.generation = Some("db".into());
                v.awaiting_live_sync = false;
                assert!(!v.dictating());
            })
        });
        let clip = recording(&view, &mut cx);
        assert!(done.send("obsolete".into()).is_err());
        view.read_with(&cx, |v, cx| {
            assert_eq!(v.composer.read(cx).value(), "original")
        });
        assert_eq!(clip.try_recv(), Err(mpsc::TryRecvError::Empty));
    }

    #[gpui::test]
    fn leaving_discards_audio_and_obsolete_timers(cx: &mut TestAppContext) {
        let executor = cx.executor();
        let (view, mut cx) = composer(cx);
        let first = recording(&view, &mut cx);
        executor.advance_clock(Duration::from_secs(1));
        cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
        assert_eq!(first.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
        let second = recording(&view, &mut cx);
        executor.advance_clock(Duration::from_secs(59));
        cx.run_until_parked();
        assert_eq!(second.try_recv(), Err(mpsc::TryRecvError::Empty));
        executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(second.try_recv(), Ok(()));
        view.update(&mut cx, |v, cx| {
            v.overlay = Some(Overlay::Instructions);
            cx.notify();
        });
        view.update(&mut cx, |v, _| {
            assert!(!v.dictating());
            v.overlay = None;
        });
        let third = recording(&view, &mut cx);
        view.update(&mut cx, |v, cx| {
            v.drafts.get_mut("a").unwrap().sync_questions(
                &[&json!({"id":"q","request_user_input":{"request_id":"1","status":"pending"}})],
                None,
            );
            cx.notify();
        });
        assert_eq!(third.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        view.update(&mut cx, |v, _| {
            v.drafts.get_mut("a").unwrap().sync_questions(&[], None)
        });
        let fourth = recording(&view, &mut cx);
        view.update(&mut cx, |v, cx| {
            v.disconnected = true;
            cx.notify();
        });
        assert_eq!(fourth.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }
}
