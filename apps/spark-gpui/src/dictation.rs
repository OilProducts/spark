//! The window owns one cancellable draft operation. Only the worker owns audio.
mod capture;
mod model;

use super::*;
use std::path::Path;
use std::sync::mpsc;
use tokio::sync::{Mutex, oneshot};

// Only the local app knows the model location. Paired APIs have no home.
struct ModelDir(std::path::PathBuf);
impl gpui::Global for ModelDir {}

pub(super) fn init(home: &Path, cx: &mut App) {
    cx.set_global(ModelDir(home.join("models").join(model::NAME)));
}

#[derive(Default)]
pub(super) enum State {
    #[default]
    Idle,
    Offer,
    Installing {
        _task: Task<()>,
    },
    Ready,
    InstallFailed(&'static str),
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
    pub fn leave_draft(&mut self) {
        if matches!(self, Self::Offer | Self::Failed(_) | Self::Active { .. }) {
            *self = Self::Idle;
        }
    }

    fn dismissible(&self) -> bool {
        !matches!(self, Self::Idle | Self::Ready | Self::Installing { .. })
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

pub(super) fn shortcut(mods: gpui::Modifiers) -> bool {
    mods.shift && (mods.control || mods.platform) && !mods.alt
}

pub(super) fn watch(window: &mut Window, cx: &mut Context<Spark>) {
    cx.observe_self(|v, _| {
        if !matches!(v.dictation, State::Idle) && !v.can_dictate() {
            v.dictation.leave_draft();
        }
    })
    .detach();
    cx.observe_window_visibility(window, |v, visibility, _, _| {
        if !visibility.is_visible() {
            v.dictation.leave_draft();
        }
    })
    .detach();
}

// One device and model across all workspaces, including during setup.
static WORKER: Mutex<()> = Mutex::const_new(());
const BUSY: &str = "Dictation is busy. Try again shortly.";

// A cancelled inference may still be winding down. Never queue a fresh
// microphone start behind it or load two copies of the model at once.
fn record(
    dir: &Path,
    started: oneshot::Sender<mpsc::Sender<()>>,
) -> Result<Option<String>, String> {
    let _guard = WORKER.try_lock().map_err(|_| BUSY)?;
    if !model::ready(dir) {
        return Ok(None);
    }
    let (stop, command) = mpsc::channel();
    let cancelled = "Dictation cancelled.";
    if started.is_closed() {
        return Err(cancelled.into());
    }
    let recording = capture::Recording::start().map_err(
        |_| "Cannot start dictation. Check your input device and microphone permissions.",
    )?;
    started.send(stop).map_err(|_| cancelled)?;
    // Release independently of the UI's 60-second stop, even if it stalls.
    command
        .recv_timeout(Duration::from_secs(capture::MAX_SECONDS + 5))
        .map_err(|_| "Dictation ended. Please try again.")?;
    let audio = recording.finish().map_err(|_| "Microphone input failed.")?;
    model::transcribe(dir, audio.rate, &audio.samples).map(Some)
}

// Installer errors can include local paths and signed URLs.
fn install_error(error: &(dyn std::error::Error + 'static)) -> &'static str {
    match error.downcast_ref::<std::io::Error>() {
        Some(e) if e.kind() != std::io::ErrorKind::Other => {
            "Cannot save the model. Check disk space and permissions."
        }
        _ => "Download failed or could not be verified. Check your connection and try again.",
    }
}

impl Spark {
    fn can_dictate(&self) -> bool {
        let Some((id, draft)) = self.composer_draft() else {
            return false;
        };
        self.chat_visible()
            && self.overlay.is_none()
            && !self.sidebar.open
            && !self.chat_picker_open()
            && !self.choosing_project
            && self.history_ready()
            && !self.disconnected
            && !self.awaiting_live_sync
            && !draft.questions.is_pending()
            && !self.draft_locked(draft)
            && self
                .selected()
                .is_some_and(|(_, c)| c.local() || c.registration.is_some())
            && !matches!(&self.dictation, State::Active { identity, .. } if *identity != self.history_identity(id))
    }

    fn start_dictation(&mut self, download: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(model) = cx.try_global::<ModelDir>() else {
            return;
        };
        if !w.is_visible() || !self.can_dictate() || self.composer.read(cx).is_composing() {
            return;
        }
        let dir = model.0.clone();
        self.dictation = match (download, &self.dictation) {
            (true, State::Offer) => State::Installing {
                _task: cx.spawn(async move |this, cx| {
                    let installed = tokio::task::spawn_blocking(move || {
                        let _guard = WORKER.try_lock().map_err(|_| BUSY)?;
                        model::install(&dir).map_err(|e| install_error(e.as_ref()))
                    })
                    .await
                    .unwrap_or(Err("Dictation setup failed."));
                    let _ = this.update(cx, |v, cx| {
                        v.dictation = match installed {
                            Ok(()) => State::Ready,
                            Err(message) => State::InstallFailed(message),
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

    fn recording_started(
        &mut self,
        stop: mpsc::Sender<()>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !w.is_visible() || !self.can_dictate() {
            self.dictation.leave_draft();
        } else if let State::Active { phase, .. } = &mut self.dictation {
            *phase = Phase::Recording {
                stop,
                _timer: cx.spawn_in(w, async |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(capture::MAX_SECONDS))
                        .await;
                    let _ = this.update_in(cx, |v, w, cx| v.stop_dictation(w, cx));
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
        self.restore_dictation_focus(w, cx);
        cx.notify();
    }

    fn restore_dictation_focus(&self, w: &mut Window, cx: &mut Context<Self>) {
        if w.context_stack().iter().any(|k| k.contains("Dictation"))
            && !self.composer.read(cx).is_composing()
        {
            self.composer.update(cx, |s, cx| s.focus(w, cx));
        }
    }

    fn stop_dictation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.dictation.stop();
        self.restore_dictation_focus(w, cx);
        cx.notify();
    }

    fn dismiss_dictation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.dictation.dismissible() {
            self.dictation = State::Idle;
            self.restore_dictation_focus(w, cx);
            cx.notify();
        }
    }

    pub(super) fn dictation_key(
        &mut self,
        e: &gpui::KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer.read(cx).is_composing() {
            return;
        }
        let mods = e.keystroke.modifiers;
        match e.keystroke.key.as_str() {
            "escape" if !mods.modified() && !e.is_held && self.dictation.dismissible() => {
                self.dismiss_dictation(w, cx);
            }
            "m" if shortcut(mods) => {
                if !e.is_held {
                    if self.dictating() {
                        self.stop_dictation(w, cx);
                    } else {
                        self.start_dictation(false, w, cx);
                    }
                }
            }
            _ => return,
        }
        w.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn mic_button(&self, cx: &Context<Self>) -> Option<Button> {
        let epoch = self.chat_epoch;
        matches!(self.dictation, State::Idle | State::Ready).then(|| {
            Button::new(("mic", epoch))
                .small()
                .ghost()
                .label("Mic")
                .accessibility_label("Start dictation")
                .tooltip("Start dictation")
                .disabled(!self.can_dictate() || self.composer.read(cx).is_composing())
                .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                    if e.click_count() == 1 && epoch == v.chat_epoch {
                        v.start_dictation(false, w, cx);
                    }
                }))
        })
    }

    pub(super) fn dictation_row(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        use Phase::*;
        use State::*;
        let (label, status) = match &self.dictation {
            Idle | Ready => return None,
            Offer => (Some("Download 466 MiB"), "NVIDIA Parakeet v3"),
            Installing { .. } => (None, "Downloading NVIDIA Parakeet…"),
            InstallFailed(message) => (None, *message),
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
        let primary = label.map(|label| {
            Button::new((label, epoch))
                .xsmall()
                .label(label)
                .disabled(!self.can_dictate() || (!stop && self.composer.read(cx).is_composing()))
                .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                    if e.click_count() != 1 || v.chat_epoch != epoch {
                        return;
                    }
                    if stop {
                        v.stop_dictation(w, cx);
                    } else {
                        v.start_dictation(download, w, cx);
                    }
                }))
        });
        // Repeating Shift+Tab, Enter should stop recording or dismiss an offer.
        let (first, last) = if stop {
            (None, primary)
        } else {
            (primary, None)
        };
        Some(
            gpui_component::h_flex()
                .key_context("Dictation")
                .gap_2()
                .pb_1()
                .flex_wrap()
                .text_xs()
                .children(first)
                .child(
                    div()
                        .id("dictation-status")
                        .min_w_0()
                        .max_w_full()
                        .whitespace_normal()
                        .role(gpui::Role::Status)
                        .aria_label(status.to_owned())
                        .child(status.to_owned()),
                )
                .when(self.dictation.dismissible(), |row| {
                    row.child(
                        Button::new(("dictation-cancel", epoch))
                            .xsmall()
                            .label(if self.dictating() {
                                "Cancel (Esc)"
                            } else {
                                "Dismiss"
                            })
                            .on_click(cx.listener(move |v, e: &gpui::ClickEvent, w, cx| {
                                if e.click_count() == 1 && v.chat_epoch == epoch {
                                    v.dismiss_dictation(w, cx);
                                }
                            })),
                    )
                })
                .children(last)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{EntityInputHandler, Focusable, TestAppContext, VisualTestContext};

    // No runtime, model, network or microphone. Drive the real UI side of
    // the worker channel and deliver transcripts under test control.
    fn composer(cx: &mut TestAppContext) -> (Entity<Spark>, VisualTestContext) {
        composer_for(Api::offline(), cx)
    }

    fn composer_for(api: Api, cx: &mut TestAppContext) -> (Entity<Spark>, VisualTestContext) {
        cx.update(gpui_component::init);
        cx.update(slash::bind_keys);
        let mut view = None;
        let window = cx.add_window(|w, cx| {
            let spark = cx.new(|cx| Spark::new(api, w, cx));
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
    fn paired_composer_keeps_recording_and_results_local_to_the_draft(cx: &mut TestAppContext) {
        let link = serde_json::from_value(json!({
            "environment_id":"west","label":"Studio","origin":"https://example.test",
            "created_at":"2026-01-31T09:05:12Z","link_revision":"first"
        }))
        .unwrap();
        let api = Api::offline().workspace(&link, "db".into()).unwrap();
        let (view, mut cx) = composer_for(api, cx);
        cx.simulate_keystrokes("shift-m shift-m");
        cx.simulate_input(" notes");
        let clip = recording(&view, &mut cx);
        cx.simulate_keystrokes("ctrl-shift-m");
        assert_eq!(clip.try_recv(), Ok(()));
        cx.simulate_input(" edited");
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.finish_dictation(Ok(Some("today".into())), w, cx);
                assert_eq!(v.composer.read(cx).value(), "MM notes edited today");
                assert!(!v.send_pending("a"));
                assert!(v.api.home.is_none() && v.api.sharing.is_none());
            })
        });
        let next = recording(&view, &mut cx);
        cx.simulate_keystrokes("ctrl-shift-m");
        assert_eq!(next.try_recv(), Err(mpsc::TryRecvError::Empty));
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("ctrl-shift-m").unwrap(),
        });
        cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
        assert_eq!(next.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
        let clip = recording(&view, &mut cx);
        cx.simulate_keystrokes("ctrl-shift-m");
        assert_eq!(clip.try_recv(), Ok(()));
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.finish_dictation(Err("No speech detected. Try again.".into()), w, cx);
                assert!(matches!(v.dictation, State::Failed(_)));
                assert_eq!(v.composer.read(cx).value(), "MM notes edited today");
            })
        });
        cx.simulate_keystrokes("escape");
        let last = recording(&view, &mut cx);
        view.update(&mut cx, |v, cx| {
            v.chats.get_mut("a").unwrap().created_at = "later".into();
            cx.notify();
        });
        assert_eq!(last.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[gpui::test]
    fn stop_inserts_once_at_the_current_selection_and_respects_ime(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let clip = recording(&view, &mut cx);
        cx.simulate_keystrokes("shift-tab enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert_eq!(clip.try_recv(), Ok(()));
        // Tab back to Cancel before the transcript arrives.
        cx.simulate_keystrokes("shift-tab");
        cx.update(|w, _| assert!(w.context_stack().iter().any(|k| k.contains("Dictation"))));
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.dictation.stop();
                assert_eq!(clip.try_recv(), Err(mpsc::TryRecvError::Disconnected));
                v.composer.update(cx, |s, cx| {
                    s.set_value("🌲old林", w, cx);
                    s.set_selected_range(4..7, cx);
                });
                v.finish_dictation(Ok(Some("map".into())), w, cx);
                assert!(v.composer.focus_handle(cx).is_focused(w));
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
    fn a_transcript_cannot_overwrite_multiple_selections(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let _clip = recording(&view, &mut cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.dictation.stop();
                v.composer.update(cx, |s, cx| {
                    s.set_value("two words", w, cx);
                    s.set_selections(vec![(0..3, false), (4..9, false)], cx);
                });
                v.finish_dictation(Ok(Some("late".into())), w, cx);
                assert!(matches!(v.dictation, State::Failed(_)));
                assert_eq!(v.composer.read(cx).value(), "two words");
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
    fn losing_identity_or_workspace_scope_releases_the_recording(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let clip = recording(&view, &mut cx);
        view.update(&mut cx, |v, cx| {
            v.chats.get_mut("a").unwrap().handle = "other".into();
            cx.notify();
        });
        assert_eq!(clip.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        let clip = recording(&view, &mut cx);
        view.update(&mut cx, |v, cx| {
            v.chats.get_mut("a").unwrap().scope.clear();
            cx.notify();
        });
        assert_eq!(clip.try_recv(), Err(mpsc::TryRecvError::Disconnected));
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
        cx.simulate_keystrokes("shift-tab");
        cx.update(|w, _| assert!(w.context_stack().iter().any(|k| k.contains("Dictation"))));
        executor.advance_clock(Duration::from_secs(59));
        cx.run_until_parked();
        assert_eq!(second.try_recv(), Err(mpsc::TryRecvError::Empty));
        executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(second.try_recv(), Ok(()));
        cx.update(|w, cx| assert!(view.read(cx).composer.focus_handle(cx).is_focused(w)));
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

    #[gpui::test]
    fn escape_dismisses_suggestions_before_the_download_offer(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let _clip = recording(&view, &mut cx);
        cx.update(|w, cx| view.update(cx, |v, cx| v.finish_dictation(Ok(None), w, cx)));
        cx.simulate_input("/he");
        view.read_with(&cx, |v, _| assert!(v.slash.open));
        cx.simulate_keystrokes("escape");
        view.read_with(&cx, |v, _| {
            assert!(!v.slash.open);
            assert!(matches!(v.dictation, State::Offer));
        });
        cx.simulate_keystrokes("escape");
        view.read_with(&cx, |v, _| assert!(matches!(v.dictation, State::Idle)));
    }

    #[gpui::test]
    fn escape_during_composition_is_left_to_the_ime(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let _clip = recording(&view, &mut cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                v.composer.update(cx, |s, cx| {
                    s.replace_and_mark_text_in_range(None, "漢", None, w, cx)
                });
                assert!(v.composer.read(cx).is_composing());
            })
        });
        cx.simulate_keystrokes("escape");
        view.read_with(&cx, |v, cx| {
            assert!(v.dictating());
            assert!(!v.composer.read(cx).is_composing());
            assert_eq!(v.composer.read(cx).value(), "漢");
        });
    }

    #[gpui::test]
    fn recording_survives_the_machine_menu_until_switching(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let clip = recording(&view, &mut cx);
        view.update(&mut cx, |v, cx| {
            v.switcher.open = true;
            cx.notify();
        });
        cx.run_until_parked();
        view.read_with(&cx, |v, _| assert!(v.dictating()));
        // Switching to a linked machine suspends the current workspace.
        view.update(&mut cx, |v, cx| v.suspend(cx));
        view.read_with(&cx, |v, _| {
            assert!(!v.chat_visible() && !v.can_dictate() && !v.dictating())
        });
        assert_eq!(clip.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[gpui::test]
    fn opening_the_chats_drawer_cancels_dictation(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        cx.simulate_resize(size(px(720.), px(700.)));
        let _clip = recording(&view, &mut cx);
        cx.simulate_keystrokes("ctrl-alt-b");
        view.read_with(&cx, |v, _| {
            assert!(v.sidebar.open && !v.can_dictate() && !v.dictating());
        });
        cx.simulate_keystrokes("escape");
        view.read_with(&cx, |v, _| assert!(v.can_dictate() && !v.dictating()));
    }

    #[gpui::test]
    fn chat_model_picker_blocks_dictation(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                assert!(v.can_dictate());
                assert!(v.mic_button(cx).is_some() && v.dictation_row(cx).is_none());
                v.chat_model = Some(
                    serde_json::from_value(json!({"revision":"0","source":"conversation"}))
                        .unwrap(),
                );
                v.open_models(PickerScope::Chat, w, cx);
                assert!(v.chat_picker_open() && !v.can_dictate());
                v.picker.as_mut().unwrap().effort_only = true;
                assert!(!v.can_dictate());
                v.cancel_models(w, cx);
                v.choosing_project = true;
                assert!(!v.can_dictate());
                v.choosing_project = false;
                assert!(v.can_dictate());
            })
        });
    }

    #[gpui::test]
    fn download_and_start_are_not_interchangeable(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let home = tempfile::tempdir().unwrap();
        cx.update(|w, cx| {
            view.update(cx, |v, cx| {
                init(home.path(), cx);
                assert!(v.can_dictate());
                v.start_dictation(true, w, cx);
                assert!(matches!(v.dictation, State::Idle));
                v.dictation = State::Offer;
                v.start_dictation(false, w, cx);
                assert!(matches!(v.dictation, State::Offer));
                v.dictation = State::Ready;
                v.start_dictation(true, w, cx);
                assert!(matches!(v.dictation, State::Ready));
            })
        });
    }

    #[test]
    fn installation_errors_keep_paths_and_urls_private() {
        use std::io::{Error, ErrorKind};
        assert_eq!(
            install_error(&Error::new(ErrorKind::PermissionDenied, "/private/model")),
            "Cannot save the model. Check disk space and permissions."
        );
        assert_eq!(
            install_error(&Error::other(
                "verification failed at https://example.invalid/private"
            )),
            "Download failed or could not be verified. Check your connection and try again."
        );
    }

    #[gpui::test]
    fn installation_result_survives_leaving_the_chat(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        for result in [State::InstallFailed("failure"), State::Ready] {
            view.update(&mut cx, |v, cx| {
                v.page = BasePage::Overview;
                v.dictation = result;
                cx.notify();
            });
            cx.run_until_parked();
            view.update(&mut cx, |v, cx| {
                v.page = BasePage::Chat;
                cx.notify();
            });
            view.update(&mut cx, |v, cx| v.reset_chat_state(cx));
            view.read_with(&cx, |v, _| assert!(!matches!(v.dictation, State::Idle)));
        }
    }

    #[gpui::test]
    fn escape_in_the_mode_row_returns_to_the_editor(cx: &mut TestAppContext) {
        let (view, mut cx) = composer(cx);
        let _clip = recording(&view, &mut cx);
        cx.update(|w, cx| view.read(cx).mode_focus.clone().focus(w, cx));
        cx.simulate_keystrokes("escape");
        cx.update(|w, cx| {
            assert!(view.read(cx).dictating());
            assert!(view.read(cx).composer.focus_handle(cx).is_focused(w));
        });
    }
}

#[cfg(test)]
#[path = "../tests/contracts/dictation.rs"]
mod contracts;
