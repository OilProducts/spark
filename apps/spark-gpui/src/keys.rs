//! Window-level held-key guards shared across composer shortcuts, buttons, and
//! focus-moving controls.

use std::collections::HashMap;

use gpui::{App, Subscription};

#[cfg(not(target_family = "wasm"))]
use super::*;

pub(super) fn composing(w: &mut gpui::Window, cx: &mut App) -> bool {
    use gpui_component::{WindowExt as _, input::AnyInputState};
    match w.focused_input(cx) {
        Some(AnyInputState::Input(s)) => s.read(cx).is_composing(),
        Some(AnyInputState::Textarea(s)) => s.read(cx).is_composing(),
        _ => false,
    }
}

// Input normally unmarks and propagates the same Escape to the panel.
// End the composition before navigation or dictation can consume the key.
pub(super) fn escape_composition(
    _: &gpui_component::input::Escape,
    w: &mut gpui::Window,
    cx: &mut App,
) {
    use gpui::EntityInputHandler as _;
    use gpui_component::{WindowExt as _, input::AnyInputState};
    match w.focused_input(cx) {
        Some(AnyInputState::Input(s)) if s.read(cx).is_composing() => {
            s.update(cx, |s, cx| s.unmark_text(w, cx))
        }
        Some(AnyInputState::Textarea(s)) if s.read(cx).is_composing() => {
            s.update(cx, |s, cx| s.unmark_text(w, cx))
        }
        _ => return,
    }
    cx.stop_propagation();
}

#[derive(Default)]
pub(super) struct HeldKeys {
    held: HashMap<&'static str, Subscription>,
}

impl HeldKeys {
    pub(super) fn is_held(&self, key: &str) -> bool {
        self.held.contains_key(key)
    }

    // X11 repeats arrive as fresh presses. Suppress them until key-up,
    // even if completion moved focus into a different chat or editor.
    pub(super) fn hold(&mut self, key: &'static str, cx: &mut App) {
        self.block(key, false, cx);
    }

    pub(super) fn block(&mut self, key: &'static str, modified_only: bool, cx: &mut App) {
        let guard = cx.intercept_keystrokes(move |e, w, cx| {
            // Space activates buttons but is ordinary text in an editor.
            // The key-up may have gone to another window.
            if e.keystroke.key == key
                && (!modified_only || e.keystroke.modifiers.modified())
                && !(key == "space" && e.context_stack.iter().any(|k| k.contains("Input")))
            {
                w.prevent_default();
                cx.stop_propagation();
            }
        });
        self.held.insert(key, guard);
    }

    pub(super) fn first_enter(&mut self, cx: &mut App) -> bool {
        if self.held.contains_key("enter") {
            return false;
        }
        self.hold("enter", cx);
        true
    }

    pub(super) fn release(&mut self, key: &str) -> bool {
        self.held.remove(key).is_some()
    }
}

// A shortcut can start on another control and repeat into the composer.
#[cfg(not(target_family = "wasm"))]
pub(super) fn guard_paste(window: &mut Window, cx: &mut Context<Spark>) {
    cx.observe_keystrokes(|view, event, _, cx| {
        let stroke = &event.keystroke;
        match stroke.key.as_str() {
            "v" if stroke.modifiers.control || stroke.modifiers.platform => {
                view.keys.hold("v", cx);
            }
            "insert" if stroke.modifiers.shift => view.keys.hold("insert", cx),
            _ => {}
        }
    })
    .detach();
    cx.observe_window_activation(window, |v, w, cx| {
        // Key-up can land in another window. X11 reports stale modifiers on
        // return, so check once before allowing a possible repeat to paste.
        if !w.is_window_active() || !(v.keys.is_held("v") || v.keys.is_held("insert")) {
            return;
        }
        #[cfg(target_os = "linux")]
        if cx.compositor_name() == "X11" {
            use x11rb::protocol::xproto::KeyButMask as Mask;
            let mask = x11_modifiers();
            for (key, modifier) in [("v", Mask::CONTROL | Mask::MOD4), ("insert", Mask::SHIFT)] {
                if v.keys.release(key) && mask.is_none_or(|m| m.intersects(modifier)) {
                    // A fresh unmodified letter must still reach the editor.
                    v.keys.block(key, true, cx);
                }
            }
            return;
        }
        v.keys.release("v");
        v.keys.release("insert");
    })
    .detach();
}

#[cfg(target_os = "linux")]
fn x11_modifiers() -> Option<x11rb::protocol::xproto::KeyButMask> {
    use x11rb::{connection::Connection, protocol::xproto::ConnectionExt};
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    Some(conn.query_pointer(root).ok()?.reply().ok()?.mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn held_keys_suppress_across_focus_changes_and_recover_from_missed_key_up(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        cx.update(slash::bind_keys);
        let mut view = None;
        let window = cx.add_window(|w, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            spark.update(cx, |s, cx| {
                s.live = None;
                s.page = BasePage::Chat;
                s.active = Some("chat".into());
                s.chats.insert(
                    "chat".into(),
                    Chat {
                        scope: "workspace".into(),
                        metadata: ChatMetadata {
                            revision: 1,
                            settings_revision: Some(0),
                            chat_mode: Some(mode::Mode::Chat),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
                s.drafts.entry("chat".into()).or_default();
                s.history.generation = Some("1".into());
                s.composer.update(cx, |input, cx| input.focus(w, cx));
            });
            view = Some(spark.clone());
            Root::new(spark, w, cx)
        });
        let view = view.unwrap();
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let down = |key| gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        let up = |key| gpui::KeyUpEvent {
            keystroke: down(key).keystroke,
        };
        let text =
            |cx: &gpui::VisualTestContext| view.read_with(cx, |s, cx| s.composer.read(cx).value());

        // 1. Holding Enter from another control keeps suppressing Enter even after focus moves
        // into the composer, until the key-up arrives.
        view.update(&mut cx, |s, cx| {
            assert!(s.keys.first_enter(cx));
            assert!(!s.keys.first_enter(cx));
        });
        cx.simulate_event(down("shift-enter"));
        assert!(text(&cx).is_empty());
        cx.simulate_event(up("enter"));
        view.read_with(&cx, |s, _| assert!(!s.keys.is_held("enter")));
        cx.simulate_event(down("shift-enter"));
        assert_eq!(text(&cx), "\n");
        cx.simulate_event(up("enter"));

        // 2. Missed key-up on Space after a button press still lets Space type into Input.
        view.update(&mut cx, |s, cx| s.keys.hold("space", cx));
        cx.simulate_keystrokes("space");
        assert_eq!(text(&cx), "\n ");
        cx.simulate_event(up("space"));
        view.read_with(&cx, |s, _| assert!(!s.keys.is_held("space")));

        // 3. Missed key-up on paste downgraded to modified-only block keeps blocking repeat
        // paste while letting plain 'v' reach the composer, and key-up restores paste.
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("clip".into())));
        let paste = if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        };
        view.update(&mut cx, |s, cx| s.keys.block("v", true, cx));
        cx.simulate_event(down(paste));
        assert_eq!(text(&cx), "\n ");
        cx.simulate_keystrokes("v");
        assert_eq!(text(&cx), "\n v");
        cx.simulate_event(up(paste));
        cx.simulate_event(down(paste));
        assert_eq!(text(&cx), "\n vclip");
    }
}
