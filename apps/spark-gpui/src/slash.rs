//! Completion only inserts text. Submission routes local commands before any turn.
use super::*;
use gpui::{KeyBinding, NoAction, ScrollHandle, Subscription};
use mode::Mode;

pub(super) struct Command {
    pub name: &'static str,
    pub usage: &'static str,
    pub description: &'static str,
}

// Match the order and argument conventions of slashCommands.ts.
macro_rules! command {
    ($name:literal, $arg:literal, $help:literal) => {
        Command {
            name: $name,
            usage: concat!($name, $arg),
            description: $help,
        }
    };
}

const COMMANDS: &[Command] = &[
    command!(
        "/swarm",
        " <goal>",
        "Split work among chats and check the result."
    ),
    command!("/council", " <question>", "Compare independent opinions."),
    command!("/solo", " <task>", "Ask this agent to work alone."),
    command!(
        "/research",
        " <question>",
        "Investigate a question and cite evidence."
    ),
    command!("/review", " [target]", "Request an independent review."),
    command!("/verify", " [claim]", "Check a result against the goal."),
    command!("/hillclimb", " <goal>", "Score, improve and recheck work."),
    command!("/plan", " [message]", "Ask for a plan before edits."),
    command!("/chat", " [message]", "Return to Chat mode."),
    command!("/new", "", "Start a new chat in this project."),
    command!("/fork", "", "Copy messages and settings, without files."),
    command!(
        "/handoff",
        " [instructions]",
        "Ask another chat to take over."
    ),
    command!("/recap", " [focus]", "Summarize progress and next steps."),
    command!("/compact", "", "Create a checkpoint for future turns."),
    command!("/rename", " <title>", "Change the title of this chat."),
    command!(
        "/model",
        " [name]",
        "Choose a model or open the model picker."
    ),
    command!(
        "/effort",
        " <level>",
        "Set a supported effort or use default."
    ),
    command!("/instructions", "", "Edit pinned instructions."),
    command!("/context", "", "Check the context window in Usage."),
    command!("/usage", "", "Inspect token counts and plan limits."),
    command!("/help", "", "Browse all commands."),
    command!("/skills", "", "Find bundled skills to ask for by name."),
    command!("/agents", "", "Open the agent graph for this chat."),
    command!(
        "/status",
        "",
        "Check this chat, activity, model and context."
    ),
];

#[derive(Debug, PartialEq)]
pub(super) enum Intent<'a> {
    Local(&'static str),
    Setting(&'static str, &'a str),
    Rename(&'a str),
    Fork,
    New,
    Send(Option<Mode>, &'a str),
}

// Match the JS composer's trim and token boundaries, including the BOM.
pub(super) fn space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

// Match crates/spark-storage/src/conversation/operations.rs::set_conversation_title.
fn validate_title(title: &str) -> Result<&str, &'static str> {
    if title.contains(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']) {
        return Err("A title must fit on one line.");
    }
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 160 || title.contains(char::is_control) {
        return Err("A title must contain 1 to 160 printable characters.");
    }
    Ok(title)
}

pub(super) fn valid_title(title: &str) -> bool {
    validate_title(title).is_ok()
}

pub(super) fn parse(text: &str) -> Result<Intent<'_>, &'static str> {
    use Intent::*;
    let text = text.trim_matches(space);
    if text == "/" {
        return Ok(Local("/help"));
    }
    let (first, rest) = text.split_once(space).unwrap_or((text, ""));
    let Some(cmd) = COMMANDS.iter().find(|cmd| cmd.name == first) else {
        return Ok(Send(None, text));
    };
    let arg = rest.trim_start_matches(space);
    if arg.is_empty() && cmd.usage.contains('<') || !arg.is_empty() && cmd.usage == cmd.name {
        return Err(cmd.usage);
    }
    match cmd.name {
        "/model" | "/effort" if !arg.is_empty() => Ok(Setting(cmd.name, arg)),
        "/fork" => Ok(Fork),
        "/rename" => validate_title(arg).map(Rename),
        "/new" => Ok(New),
        "/help" | "/instructions" | "/agents" | "/usage" | "/context" | "/model" | "/skills"
        | "/status" => Ok(Local(cmd.name)),
        "/plan" | "/chat" => {
            let nested = arg.split(space).next().unwrap_or("");
            if COMMANDS.iter().any(|c| c.name == nested) {
                return Err("Switch modes first, then send the other command separately.");
            }
            let mode = if first == "/plan" {
                Mode::Plan
            } else {
                Mode::Chat
            };
            Ok(Send(Some(mode), arg))
        }
        // The server owns task instructions and compaction, including retries.
        _ => Ok(Send(None, text)),
    }
}

// Input actions run before raw key events. Keep normal editing bindings
// (including Shift+Enter) everywhere outside these composer shortcuts.
pub(super) fn bind_keys(cx: &mut App) {
    let secondary = if cx.platform_info().is_mac() {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    cx.bind_keys(
        ["enter", secondary].map(|key| KeyBinding::new(key, NoAction, Some("Composer > Input"))),
    );
    cx.bind_keys(
        ["up", "down", "escape", "tab"]
            .map(|key| KeyBinding::new(key, NoAction, Some("Suggestions > Input"))),
    );
}

// A shortcut can start on another control and repeat into the composer.
#[cfg(not(target_family = "wasm"))]
pub(super) fn guard_paste(window: &mut Window, cx: &mut Context<Spark>) {
    cx.observe_keystrokes(|view, event, _, cx| {
        let stroke = &event.keystroke;
        match stroke.key.as_str() {
            "v" if stroke.modifiers.control || stroke.modifiers.platform => {
                view.slash.hold("v", cx)
            }
            "insert" if stroke.modifiers.shift => view.slash.hold("insert", cx),
            _ => {}
        }
    })
    .detach();
    cx.observe_window_activation(window, |v, w, cx| {
        // Key-up can land in another window. X11 reports stale modifiers on
        // return, so check once before allowing a possible repeat to paste.
        let held = &v.slash.held;
        if !w.is_window_active() || !(held.contains_key("v") || held.contains_key("insert")) {
            return;
        }
        #[cfg(target_os = "linux")]
        if cx.compositor_name() == "X11" {
            use x11rb::protocol::xproto::KeyButMask as Mask;
            let mask = x11_modifiers();
            for (key, modifier) in [("v", Mask::CONTROL | Mask::MOD4), ("insert", Mask::SHIFT)] {
                if v.slash.held.remove(key).is_some() && mask.is_none_or(|m| m.intersects(modifier))
                {
                    // A fresh unmodified letter must still reach the editor.
                    v.slash.block(key, true, cx);
                }
            }
            return;
        }
        v.slash.release("v");
        v.slash.release("insert");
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

#[derive(Default)]
pub(super) struct Picker {
    held: HashMap<&'static str, Subscription>,
    pub epoch: u64,
    pub open: bool,
    pub index: usize,
    pub scroll: ScrollHandle,
}

impl Picker {
    // X11 repeats arrive as fresh presses. Suppress them until key-up,
    // even if completion moved focus into a different chat or editor.
    pub(super) fn hold(&mut self, key: &'static str, cx: &mut App) {
        self.block(key, false, cx)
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

    pub fn release(&mut self, key: &str) {
        self.held.remove(key);
    }

    pub fn reset(&mut self, open: bool) {
        self.epoch += 1;
        self.open = open;
        self.index = 0;
        self.scroll.scroll_to_item(0);
    }
}

impl Spark {
    pub(super) fn slash_matches(&self, cx: &App) -> Vec<&'static Command> {
        let text = self.composer.read(cx).value();
        COMMANDS
            .iter()
            .filter(|c| text.starts_with('/') && c.name.starts_with(text.as_ref()))
            .collect()
    }

    pub(super) fn slash_enabled(&self, cx: &App) -> bool {
        let input = self.composer.read(cx);
        !self.sending
            && !self.action_pending
            && self.chat_visible()
            && self.history.loaded()
            && self.selected().is_some_and(|(id, c)| {
                (c.local() || c.registration.is_some())
                    && self
                        .drafts
                        .get(id)
                        .is_some_and(|d| !d.questions.is_pending())
            })
            && !input.is_composing()
            && (input.value().is_empty() || !self.slash_matches(cx).is_empty())
    }

    fn write_command(&mut self, text: String, w: &mut Window, cx: &mut Context<Self>) {
        self.slash.reset(text == "/");
        self.composer.update(cx, |input, cx| {
            let end = text.len();
            input.set_value(text, w, cx);
            input.set_selected_range(end..end, cx);
            input.focus(w, cx);
        });
        self.track_draft_mode(cx);
        cx.notify();
    }

    pub(super) fn toggle_slash(&mut self, epoch: u64, w: &mut Window, cx: &mut Context<Self>) {
        if self.slash.epoch != epoch || !self.slash_enabled(cx) {
            return;
        }
        if self.composer.read(cx).value().is_empty() {
            self.write_command("/".into(), w, cx);
        } else {
            self.slash.reset(!self.slash.open);
            self.composer.update(cx, |s, cx| s.focus(w, cx));
            cx.notify();
        }
    }

    pub(super) fn insert_slash(
        &mut self,
        epoch: u64,
        cmd: &'static Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.slash.epoch == epoch
            && self.slash.open
            && self.slash_enabled(cx)
            && self.slash_matches(cx).iter().any(|c| c.name == cmd.name)
        {
            let suffix = if cmd.usage == cmd.name { "" } else { " " };
            self.write_command(format!("{}{suffix}", cmd.name), w, cx);
        }
    }

    pub(super) fn completion(&self, cx: &App) -> Option<&'static Command> {
        if !self.slash.open {
            return None;
        }
        let cmd = *self.slash_matches(cx).get(self.slash.index)?;
        (cmd.name != self.composer.read(cx).value().as_ref() || cmd.usage.contains('<'))
            .then_some(cmd)
    }

    pub(super) fn composer_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        if mods.shift || mods.alt || self.composer.read(cx).is_composing() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                if !event.is_held && self.slash.first_enter(cx) {
                    self.send(w, cx);
                }
            }
            _ if mods.modified() => return,
            "escape" if self.slash.open => self.slash.reset(false),
            key @ ("up" | "down" | "tab") if self.slash.open => {
                let options = self.slash_matches(cx);
                let len = options.len();
                let Some(cmd) = options.get(self.slash.index) else {
                    return;
                };
                if key == "tab" {
                    if !event.is_held && !self.slash.held.contains_key("tab") {
                        self.slash.hold("tab", cx);
                        self.insert_slash(self.slash.epoch, cmd, w, cx);
                    }
                } else {
                    self.slash.index =
                        (self.slash.index + if key == "up" { len - 1 } else { 1 }) % len;
                    self.slash.scroll.scroll_to_item(self.slash.index);
                }
            }
            _ => return,
        }
        w.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn run_shortcut(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) {
        if name == "/help" {
            self.write_command("/".into(), w, cx);
            return;
        }
        let Some((id, c)) = self.selected() else {
            return;
        };
        match name {
            "/instructions" => self.open_instructions(w, cx),
            "/agents" => self.open_graph(Some((id.into(), c.project_path.clone())), w, cx),
            "/usage" | "/context" => {
                self.picker_focus.focus(w, cx);
                self.refresh_usage(cx);
            }
            "/model" => self.open_models(PickerScope::Chat, w, cx),
            "/skills" | "/status" => {
                self.usage = Some(if name == "/skills" {
                    usage::Usage::Skills
                } else {
                    usage::Usage::Status
                });
                self.picker_focus.focus(w, cx);
                cx.notify();
            }
            _ => return,
        }
        if !self.chat_visible() {
            self.composer.update(cx, |s, cx| s.set_value("", w, cx));
            self.track_draft_mode(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Intent::*;

    #[test]
    fn tasks_keep_the_original_text_and_local_commands_never_fall_through() {
        for text in [
            "/swarm map",
            "/council\nwhich path?",
            "/solo map",
            "/research\ttrails",
            "/review",
            "/verify",
            "/hillclimb improve",
            "/handoff",
            "/recap",
            "/compact",
            "/review/files",
            "/Review",
            "/reviewed",
            "ordinary /usage",
        ] {
            assert_eq!(parse(text), Ok(Send(None, text)));
        }
        for cmd in COMMANDS {
            assert!(parse(&format!("/chat {}", cmd.name)).is_err());
            if cmd.usage.contains('<') {
                assert!(parse(cmd.name).is_err());
            }
            if cmd.usage == cmd.name {
                assert!(parse(&format!("{} extra", cmd.name)).is_err());
            }
        }
        for text in [
            "/status",
            "/skills",
            "/usage",
            "/instructions",
            "/model",
            "/agents",
            "/context",
            "/help",
        ] {
            assert_eq!(parse(text), Ok(Local(text)));
        }
        assert_eq!(parse("/"), Ok(Local("/help")));
        assert_eq!(
            parse(" /model  Codex Test "),
            Ok(Setting("/model", "Codex Test"))
        );
        assert_eq!(
            parse("/effort\tDeep Think"),
            Ok(Setting("/effort", "Deep Think"))
        );
    }

    #[test]
    fn rename_and_fork_parse_valid_inputs_and_enforce_storage_title_rules() {
        assert_eq!(parse("/fork"), Ok(Fork));
        assert_eq!(parse("  /fork  "), Ok(Fork));
        assert_eq!(parse("/fork extra"), Err("/fork"));

        assert_eq!(parse("/rename Trail Notes"), Ok(Rename("Trail Notes")));
        assert_eq!(parse(" /rename   Trail Notes  "), Ok(Rename("Trail Notes")));
        assert_eq!(parse("/rename\tTrail Notes"), Ok(Rename("Trail Notes")));
        assert_eq!(parse("/rename"), Err("/rename <title>"));
        assert_eq!(parse("/rename   "), Err("/rename <title>"));

        for text in [
            "/rename/notes",
            "/Rename Trail",
            "/renamed Trail",
            "/fork/branch",
            "/Fork",
            "/forked",
            "ordinary /fork",
        ] {
            assert_eq!(parse(text), Ok(Send(None, text)));
        }
        assert!(parse("/plan /fork").is_err());
        assert!(parse("/chat /rename Trail").is_err());

        let max = "é".repeat(160);
        let over = "é".repeat(161);
        assert_eq!(parse(&format!("/rename {max}")), Ok(Rename(max.as_str())));
        assert!(valid_title(&max));
        assert_eq!(
            parse(&format!("/rename {over}")),
            Err("A title must contain 1 to 160 printable characters.")
        );
        assert!(!valid_title(&over));

        for sep in ['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}'] {
            let multi = format!("Line one{sep}Line two");
            assert_eq!(
                parse(&format!("/rename {multi}")),
                Err("A title must fit on one line.")
            );
            assert!(!valid_title(&multi));
        }
        assert!(!valid_title("Trail\n"));

        for bad in ["Trail\tnotes", "Trail\u{0000}notes", "Trail\u{007f}notes"] {
            assert_eq!(
                parse(&format!("/rename {bad}")),
                Err("A title must contain 1 to 160 printable characters.")
            );
            assert!(!valid_title(bad));
        }
        assert!(!valid_title(""));
        assert!(!valid_title("   "));
        assert!(valid_title("  Trail Notes  "));
    }

    #[test]
    fn new_parses_bare_trimmed_only_and_keeps_lookalikes_and_mode_guards() {
        assert_eq!(parse("/new"), Ok(New));
        assert_eq!(parse(" \u{feff}/new\t "), Ok(New));
        assert_eq!(parse("/new extra"), Err("/new"));
        assert_eq!(parse("/new\nextra"), Err("/new"));

        for text in ["/New", "/newest", "/new/chat", "ordinary /new"] {
            assert_eq!(parse(text), Ok(Send(None, text)));
        }
        for text in ["/plan /new", "/chat /new"] {
            assert_eq!(
                parse(text),
                Err("Switch modes first, then send the other command separately.")
            );
        }
    }

    #[gpui::test]
    fn composer_shortcuts_consume_repeats_until_key_up(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(bind_keys);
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
                            chat_mode: Some(Mode::Chat),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
                s.drafts.entry("chat".into()).or_default();
                s.history.generation = Some("1".into());
                s.write_command("/he".into(), w, cx);
                s.slash.reset(true);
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
        let up = || gpui::KeyUpEvent {
            keystroke: down("enter").keystroke,
        };
        let text =
            |cx: &gpui::VisualTestContext| view.read_with(cx, |s, cx| s.composer.read(cx).value());
        cx.simulate_event(down("enter"));
        cx.simulate_event(down("enter"));
        assert_eq!(text(&cx), "/help");
        cx.simulate_event(up());
        cx.simulate_event(down("shift-enter"));
        cx.simulate_event(down("enter"));
        assert_eq!(text(&cx), "/help\n");
        cx.simulate_event(up());
        cx.simulate_event(down("enter"));
        assert_eq!(text(&cx), "/");
        cx.simulate_event(up());
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("note".into())));
        let paste = if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        };
        cx.simulate_event(down(paste));
        cx.simulate_event(down(paste));
        assert_eq!(text(&cx), "/note");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: down(paste).keystroke,
        });
        cx.simulate_event(down(paste));
        assert_eq!(text(&cx), "/notenote");
        view.update(&mut cx, |s, cx| s.slash.hold("space", cx));
        cx.simulate_keystrokes("space");
        assert_eq!(text(&cx), "/notenote ");
    }
}
