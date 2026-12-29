//! Owner-only sign-in. Spark owns the provider process and credentials.
use super::*;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Provider {
    Codex,
    Claude,
}

impl Provider {
    fn key(self) -> &'static str {
        match self {
            Provider::Codex => "codex",
            Provider::Claude => "claude",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
        }
    }
}

pub(super) enum Action {
    Status,
    Browser,
    Device,
    Code(String),
    Cancel,
}

#[derive(Deserialize)]
pub(super) struct Connection {
    pub status: String,
    pub login_url: Option<String>,
    pub user_code: Option<String>,
}

pub(super) struct SignIn {
    pub provider: Provider,
    pub connection: Option<Connection>,
    pub busy: bool,
    pub error: Option<&'static str>,
    pub code: Option<Entity<InputState>>,
    task: Option<Task<()>>,
}

fn login_url(raw: &str) -> Option<String> {
    // URL parsers repair malformed authorities and strip some control characters.
    let (_, rest) = raw.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty()
        || authority.contains('@')
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

pub(super) fn valid_code(code: &str) -> bool {
    let code = code.trim();
    !code.is_empty() && !code.contains(['\r', '\n'])
}

impl SignIn {
    fn new(provider: Provider) -> Self {
        Self {
            provider,
            busy: false,
            error: None,
            connection: None,
            code: None,
            task: None,
        }
    }

    pub(super) fn pending(&self) -> Option<&Connection> {
        self.connection.as_ref().filter(|c| c.status == "pending")
    }

    fn allows(&self, action: &Action) -> bool {
        if self.busy {
            return false;
        }
        match action {
            Action::Status => true,
            Action::Browser => self.pending().is_none(),
            Action::Device => self.provider == Provider::Codex && self.pending().is_none(),
            Action::Cancel => self.pending().is_some(),
            Action::Code(code) => {
                self.provider == Provider::Claude
                    && self.pending().is_some_and(|c| c.login_url.is_some())
                    && valid_code(code)
            }
        }
    }

    fn apply(&mut self, response: Result<Value>) {
        self.busy = false;
        // Provider messages (including Claude stderr) and HTTP details can
        // contain a URL or a submitted code. Never render or log them.
        let data = response.ok();
        let reported = data
            .as_ref()
            .is_some_and(|d| d["message"].as_str().is_some_and(|s| !s.trim().is_empty()));
        let Some(mut next) = data
            .and_then(|d| serde_json::from_value::<Connection>(d).ok())
            .filter(|c| matches!(c.status.as_str(), "connected" | "disconnected" | "pending"))
        else {
            self.connection = None;
            self.code = None;
            self.error = Some(
                "Could not confirm the connection. Check that the CLI is installed and try again.",
            );
            return;
        };
        let pending = next.status == "pending";
        next.login_url = next
            .login_url
            .as_deref()
            .filter(|_| pending)
            .and_then(login_url);
        next.user_code = next.user_code.filter(|code| {
            self.provider == Provider::Codex
                && next.login_url.is_some()
                && !code.is_empty()
                && code.len() <= 64
                && code.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        });
        if !pending
            || self
                .pending()
                .is_none_or(|old| old.login_url != next.login_url)
        {
            self.code = None;
        }
        self.error = if pending && next.login_url.is_none() {
            Some("Spark blocked a missing or unsafe sign-in link.")
        } else if pending && reported {
            Some("The provider reported a problem. Check the code or restart sign-in.")
        } else if next.status == "disconnected" && reported {
            Some("Sign-in did not complete. Try again.")
        } else {
            None
        };
        self.connection = Some(next);
    }
}

impl Spark {
    pub(super) fn auth_button(&self, cx: &mut Context<Self>) -> Button {
        let disabled = self.picker.is_some() || self.auth.is_some() || self.disconnected;
        ui::colors(cx)
            .panel_button("provider-sign-in", disabled)
            .small()
            .ghost()
            .label("Provider sign-in")
            .on_click(cx.listener(|view, _, window, cx| {
                let group = view
                    .chat_model
                    .as_ref()
                    .or(view.workspace_model.as_ref())
                    .and_then(|m| m.effective.as_ref());
                let provider = match group.and_then(|m| m.provider.as_deref()) {
                    Some("claude-code" | "claude_code") => Provider::Claude,
                    _ => Provider::Codex,
                };
                view.open_auth(provider, window, cx)
            }))
    }

    pub(super) fn open_auth(
        &mut self,
        provider: Provider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.picker.is_some() || self.auth.as_ref().is_some_and(|a| a.provider == provider) {
            return;
        }
        self.leave_overlays(cx);
        self.invalidate_usage(Some(provider.key()));
        let mut auth = SignIn::new(provider);
        auth.busy = self.auth_writes.contains_key(&provider);
        self.auth = Some(auth);
        self.picker_focus.focus(window, cx);
        self.auth_action(Action::Status, cx);
        cx.notify();
    }

    pub(super) fn close_auth(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.auth = None;
        self.return_from_panel(window, cx);
    }

    pub(super) fn auth_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(auth) = &mut self.auth else { return };
        if self.disconnected || !auth.allows(&action) {
            return;
        }
        if matches!(action, Action::Cancel | Action::Code(_)) {
            auth.code = None;
        }
        auth.busy = true;
        auth.error = None;
        let provider = auth.provider;
        let api = self.api.clone();
        // Keep a submitted command alive across navigation. Status polls belong
        // to the open panel and never keep a sign-in URL or code alive on close.
        let writing = !matches!(action, Action::Status);
        auth.task = None;
        let key = provider.key();
        let task = cx.spawn(async move |this, cx| {
            let mut action = action;
            loop {
                let mut response = api::json(api.connection(provider, &action)).await;
                if matches!(action, Action::Cancel) && response.is_ok() {
                    // Cancellation doesn't sign out an already connected account.
                    response = api::json(api.connection(provider, &Action::Status)).await;
                }
                action = Action::Status;
                let poll = this.update(cx, |view, cx| {
                    let command = view.auth_writes.remove(&provider);
                    let visible = view.auth.as_ref().is_some_and(|a| a.provider == provider);
                    if command.is_some()
                        || !response
                            .as_ref()
                            .is_ok_and(|data| data["status"] == "connected")
                    {
                        view.usage_changed(Some(key), cx);
                    }
                    if !visible {
                        let mut result = SignIn::new(provider);
                        result.apply(response);
                        if let Some(reason) = result.error {
                            view.error = Some(format!("{} · {reason}", provider.label()));
                        }
                        cx.notify();
                        return false;
                    }
                    let auth = view.auth.as_mut().unwrap();
                    if command.is_some() {
                        auth.task = command;
                    }
                    auth.apply(response);
                    let pending = auth.pending().is_some_and(|c| c.login_url.is_some());
                    if auth
                        .connection
                        .as_ref()
                        .is_some_and(|c| c.status == "connected")
                    {
                        view.load_models(true, cx);
                    }
                    cx.notify();
                    pending
                });
                if !matches!(poll, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        });
        if writing {
            self.auth_writes.insert(provider, task);
            self.invalidate_usage(Some(key));
        } else {
            auth.task = Some(task);
        }
        cx.notify();
    }

    pub(super) fn open_login_url(&mut self, cx: &mut Context<Self>) {
        let Some(auth) = &mut self.auth else { return };
        let Some(link) = auth
            .pending()
            .filter(|_| !auth.busy && !self.disconnected)
            .and_then(|c| c.login_url.as_deref())
            .and_then(login_url)
        else {
            return;
        };
        #[cfg(not(target_family = "wasm"))]
        cx.open_url(&link);
        // GPUI's web opener logs the full URL on error.
        #[cfg(target_family = "wasm")]
        if web_sys::window()
            .unwrap()
            .open_with_url_and_target_and_features(&link, "_blank", "noopener,noreferrer")
            .is_err()
        {
            auth.error = Some("Could not open the sign-in page. Check your browser settings.");
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unsafe_links_and_never_echo_provider_details() {
        assert_eq!(
            login_url("https://example.test/login?state=abc").as_deref(),
            Some("https://example.test/login?state=abc")
        );
        for link in [
            "http://example.test",
            "file:///tmp/login",
            "javascript:alert(1)",
            "//example.test",
            "https:example.test",
            "https:///example.test",
            "https://@example.test",
            "https://user:pass@example.test",
            "https://example.test\\@other.test",
            "https://example.test/line\nbreak",
            "https://example.test/space here",
        ] {
            let mut auth = SignIn::new(Provider::Codex);
            auth.apply(Ok(
                json!({"status":"pending","login_url":link,"user_code":"ABC-123"}),
            ));
            let pending = auth.pending().unwrap();
            assert!(pending.login_url.is_none() && pending.user_code.is_none());
            assert!(auth.error.is_some() && auth.allows(&Action::Cancel));
        }
        let mut auth = SignIn::new(Provider::Claude);
        for response in [
            Ok(json!({"status":"disconnected","message":"private"})),
            Ok(json!({"status":"private"})),
            Err(anyhow::anyhow!("private")),
        ] {
            auth.apply(response);
            assert!(!auth.error.unwrap().contains("private"));
        }
    }

    #[test]
    fn only_accept_actions_for_the_pending_provider() {
        for provider in [Provider::Claude, Provider::Codex] {
            let mut auth = SignIn::new(provider);
            let code = Action::Code("test".into());
            assert!(!auth.allows(&code));
            assert_eq!(auth.allows(&Action::Device), provider == Provider::Codex);
            auth.busy = true;
            assert!(!auth.allows(&Action::Browser) && !auth.allows(&Action::Status));
            auth.apply(Ok(json!({"status":"pending","login_url":"https://example.test","user_code":"ABC-123"})));
            assert!(auth.allows(&Action::Cancel));
            assert!(!auth.allows(&Action::Browser) && !auth.allows(&Action::Device));
            assert_eq!(
                auth.pending().unwrap().user_code.is_some(),
                provider == Provider::Codex
            );
            assert_eq!(auth.allows(&code), provider == Provider::Claude);
            assert!(!auth.allows(&Action::Code("a\nb".into())));
            assert!(!auth.allows(&Action::Code(" ".into())));
            auth.apply(Ok(json!({"status":"disconnected"})));
            assert!(auth.error.is_none());
            assert!(!auth.allows(&code) && !auth.allows(&Action::Cancel));
        }
    }

    #[gpui::test]
    fn pending_device_code_is_announced_and_copied(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let window = cx.open_window(size(px(650.), px(500.)), |w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                let mut auth = SignIn::new(Provider::Codex);
                auth.apply(Ok(json!({
                    "status":"pending", "login_url":"https://example.test/",
                    "user_code":"ABC-123", "message":"private"
                })));
                v.auth = Some(auth);
                v.picker_focus.focus(w, cx);
            });
            Root::new(app, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(!tree.contains("private"));
        let tree: Value = serde_json::from_str(&tree).unwrap();
        for label in [
            "Waiting for Codex sign-in…",
            "Device code: ABC-123",
            "The provider reported a problem. Check the code or restart sign-in.",
        ] {
            assert!(
                tree["nodes"]
                    .as_object()
                    .unwrap()
                    .values()
                    .any(|n| n["aria"]["role"] == "Status" && n["aria"]["label"] == label),
                "{label}"
            );
        }
        cx.simulate_keystrokes("tab tab tab tab enter"); // Codex, Claude Code, Close, Copy code
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()))
                .as_deref(),
            Some("ABC-123")
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let tree = cx.update(|w, _| w.debug_a11y_tree_json().unwrap());
        assert!(!tree.contains("ABC-123") && !tree.contains("Copy code"));
    }

    #[gpui::test]
    fn tab_scrolls_short_sign_in_panel_both_ways(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (tx, rx) = std::sync::mpsc::channel();
        let _sub = cx.update(|cx| {
            cx.observe_new::<gpui::ScrollHandle>(move |s, _, _| tx.send(s.clone()).unwrap())
        });
        let viewport = size(px(650.), px(190.));
        let window = cx.open_window(viewport, |w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                v.live = None;
                let mut auth = SignIn::new(Provider::Claude);
                auth.apply(Ok(json!({
                    "status":"pending", "login_url":"https://example.test/", "message":"Retry"
                })));
                v.auth = Some(auth);
                v.picker_focus.focus(w, cx);
            });
            Root::new(app, w, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let panel = rx
            .try_iter()
            .find(|s| s.bounds().contains(&gpui::point(px(390.), px(60.))))
            .expect("sign-in scroll area");
        assert!(panel.bounds().bottom() <= viewport.height);

        cx.simulate_keystrokes("tab tab tab tab tab"); // Masked input
        let input_y = panel.offset().y;
        cx.simulate_keystrokes("tab tab"); // Cancel, Check again
        let actions_y = panel.offset().y;
        assert!(actions_y < input_y);
        for _ in 0..6 {
            cx.simulate_keystrokes("shift-tab");
        }
        assert!(panel.offset().y > actions_y);
    }

    #[gpui::test]
    fn pending_sign_in_masks_codes_and_blocks_composer_submission(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|window, cx| {
            let spark = cx.new(|cx| Spark::new(Api::offline(), window, cx));
            spark.update(cx, |view, cx| {
                // Use a loaded chat without running the network tasks.
                view.live = None;
                view.active = Some("chat".into());
                view.overview.summaries = true;
                view.chats.insert(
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
                view.drafts.entry("chat".into()).or_default();
                let page = json!({
                    "generation": "1",
                    "rows": [{
                        "kind": "conversation", "conversation_id": "chat", "revision": "1",
                        "id": "chat", "deleted": false, "payload": {}
                    }]
                });
                view.history
                    .merge("chat", serde_json::from_value(page).unwrap(), true)
                    .unwrap();
                let settings = json!({
                    "revision": "0", "source": "workspace",
                    "effective": {"provider":"codex", "model":"test"}
                });
                view.chat_model = Some(serde_json::from_value(settings).unwrap());
                view.discovery = Some(ModelDiscovery {
                    models: vec![Model {
                        provider: "codex".into(),
                        id: "test".into(),
                        ..Default::default()
                    }],
                    providers: [("codex".into(), json!({"status":"available"}))].into(),
                });
                view.composer
                    .update(cx, |s, cx| s.set_value("Draft", window, cx));
                assert!(view.overview_visible());
                view.send(window, cx);
                assert!(!view.send_pending("chat"));
                view.select("chat".into(), window, cx);
                assert!(view.can_send(cx));

                view.composer
                    .update(cx, |s, cx| s.set_value(" \u{feff}\n", window, cx));
                view.send(window, cx);
                assert!(!view.can_send(cx) && !view.send_pending("chat"));
                view.composer
                    .update(cx, |s, cx| s.set_value("/plan", window, cx));
                assert!(view.can_send(cx));
                view.chats.get_mut("chat").unwrap().running = true;
                assert!(!view.can_send(cx));
                view.chats.get_mut("chat").unwrap().running = false;
                view.composer
                    .update(cx, |s, cx| s.set_value("Draft", window, cx));
                view.drafts.get_mut("chat").unwrap().composed_in = Some(mode::Mode::Plan);
                assert!(!view.can_send(cx));
                assert!(view.mode_controls(cx).unwrap().can_chat);
                view.drafts.get_mut("chat").unwrap().composed_in = Some(mode::Mode::Chat);
                view.overlay = Some(Overlay::Instructions);
                view.send(window, cx);
                assert!(!view.send_pending("chat"));
                view.leave_overlays(cx);
                assert!(view.can_send(cx));
                view.refresh_usage(cx);
                view.send(window, cx);
                assert!(!view.send_pending("chat"));
                view.close_usage(window, cx);
                assert!(view.can_send(cx));
                view.open_graph(Some(("chat".into(), String::new())), window, cx);
                view.send(window, cx);
                assert!(!view.send_pending("chat"));
                view.open_agent("chat".into(), "/wrong".into(), window, cx);
                assert!(view.panel_is(Panel::Graph));
                view.close_graph(window, cx);
                assert!(view.can_send(cx));
                view.open_auth(Provider::Claude, window, cx);
                let pending = json!({"status":"pending","login_url":"https://example.test/"});
                view.auth.as_mut().unwrap().apply(Ok(pending.clone()));
                let _ = view.connect_panel(window, cx);
                let code = view.auth.as_ref().unwrap().code.clone().unwrap();
                assert!(code.read(cx).presentation().is_masked());
                code.update(cx, |s, cx| s.set_value("test", window, cx));
                view.send(window, cx);
                assert!(!view.send_pending("chat"));
                let auth = view.auth.as_mut().unwrap();
                auth.apply(Ok(pending));
                assert_eq!(
                    auth.code.as_ref().unwrap().read(cx).value().as_ref(),
                    "test"
                );
                auth.apply(Ok(
                    json!({"status":"pending","login_url":"https://example.test/new"}),
                ));
                assert!(auth.code.is_none());

                // A write outlives its panel. Reopening the same provider must
                // not dispatch a duplicate or reveal the old code.
                view.auth_action(Action::Cancel, cx);
                assert!(view.auth_writes.contains_key(&Provider::Claude));
                view.open_auth(Provider::Codex, window, cx);
                assert_eq!(view.auth.as_ref().unwrap().provider.label(), "Codex");
                view.open_auth(Provider::Claude, window, cx);
                let auth = view.auth.as_ref().unwrap();
                assert!(auth.busy && auth.task.is_none() && auth.code.is_none());
                view.close_auth(window, cx);
                assert!(view.auth_writes.contains_key(&Provider::Claude));
                view.close_auth(window, cx);
                assert!(view.can_send(cx));
                assert_eq!(view.composer.read(cx).value().as_ref(), "Draft");
            });
        });
    }
}
