//! Edit only stored built-in settings. Startup paths and overrides are display-only.
use super::*;
use auth::Provider;
use harness_editor::Draft;
use spark_common::agent_settings::{NativeAgentSettings, SessionConfig};

#[derive(PartialEq)]
pub(super) struct Settings {
    pub stored: SessionConfig,
    labels: HashMap<String, String>,
}

impl Settings {
    pub fn parse(view: &Value) -> Option<Self> {
        let stored: SessionConfig = serde_json::from_value(view["stored"].clone()).ok()?;
        let effective: SessionConfig = serde_json::from_value(view["effective"].clone()).ok()?;
        stored.validate().ok()?;
        effective.validate().ok()?;
        let sources = &view["sources"];
        let active = &view["effective"]["native"];
        if view["scope"] != "workspace"
            || view["validation_errors"] != json!([])
            || !stored.acp_harnesses.is_empty()
            || !effective.acp_harnesses.is_empty()
            || effective.native.claude_permission_mode.is_none()
            || effective.native.codex_jsonrpc_trace.is_none()
            || json!(stored) != view["stored"]
            || json!(effective) != view["effective"]
            || ["codex_runtime_root", "codex_seed_dir", "claude_config_dir"]
                .iter()
                .any(|key| view["active_startup"].get(key) != active.get(key))
        {
            return None;
        }
        let mut labels = HashMap::new();
        for (key, value) in view["stored"]["native"].as_object()? {
            let source = sources[format!("native.{key}")].as_str()?;
            if [value, &active[key]]
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s.contains(char::is_control)))
            {
                return None;
            }
            let label = if source.starts_with("environment:") {
                "Environment override"
            } else if source.starts_with("CLI override") {
                "CLI override"
            } else {
                "In use"
            };
            let used = match key.as_str() {
                "claude_permission_mode" => {
                    choices(Provider::Claude)[selection(Provider::Claude, &effective.native)?].0
                }
                "codex_jsonrpc_trace" => {
                    choices(Provider::Codex)[selection(Provider::Codex, &effective.native)?].0
                }
                "codex_binary" => active[key].as_str().unwrap_or("codex on PATH"),
                "claude_binary" => active[key].as_str().unwrap_or("claude on PATH"),
                "claude_config_dir" => active[key].as_str().unwrap_or("Spark runtime directory"),
                _ => active[key].as_str().unwrap_or("Platform default"),
            };
            labels.insert(key.clone(), format!("{label} · {used}"));
        }
        Some(Self { stored, labels })
    }
}

// Display label, consequence and stored Claude CLI mode (empty means unset).
pub(super) fn choices(provider: Provider) -> &'static [(&'static str, &'static str, &'static str)] {
    match provider {
        Provider::Codex => &[
            ("Unset", "Logging is normally off.", ""),
            ("Off", "Disable protocol logging.", ""),
            ("On", "Save protocol traffic on the server.", ""),
        ],
        Provider::Claude => &[
            ("Unset", "Spark normally passes bypassPermissions.", ""),
            (
                "Default",
                "Use the CLI’s default permission rules.",
                "default",
            ),
            (
                "Accept edits",
                "Let the CLI accept edits automatically.",
                "acceptEdits",
            ),
            (
                "Bypass permissions",
                "Skip normal CLI permission checks.",
                "bypassPermissions",
            ),
            ("Plan", "Ask the CLI to plan before editing.", "plan"),
            (
                "Do not ask",
                "Deny CLI requests that would require a prompt.",
                "dontAsk",
            ),
            (
                "Automatic",
                "Let the CLI decide which actions to allow.",
                "auto",
            ),
        ],
    }
}

fn selection(provider: Provider, n: &NativeAgentSettings) -> Option<usize> {
    match provider {
        Provider::Codex => Some(n.codex_jsonrpc_trace.map_or(0, |b| 1 + usize::from(b))),
        Provider::Claude => choices(provider)
            .iter()
            .position(|c| c.2 == n.claude_permission_mode.as_deref().unwrap_or_default()),
    }
}

pub(super) struct Field {
    pub label: &'static str,
    pub input: Entity<InputState>,
    pub key: &'static str,
}

pub(super) struct Editor {
    revision: String,
    original: SessionConfig,
    pub provider: Provider,
    pub fields: Vec<Field>,
    pub choice: usize,
    pub choice_key: &'static str,
    pub discard: bool,
    pub scroll: gpui::ScrollHandle,
}

impl Editor {
    fn value(&self, cx: &App) -> Result<SessionConfig, &'static str> {
        let mut config = self.original.clone();
        let n = &mut config.native;
        let update = |i: usize, target: &mut Option<String>| -> Result<(), &'static str> {
            let text = self.fields[i].input.read(cx).value();
            if text.as_ref() != target.as_deref().unwrap_or_default() {
                // A trimmed name could launch a different executable.
                if text.contains(char::is_control) || text.trim() != text.as_ref() {
                    return Err("Remove control characters and leading or trailing spaces.");
                }
                *target = (!text.is_empty()).then(|| text.to_string());
            }
            Ok(())
        };
        match self.provider {
            Provider::Codex => {
                update(0, &mut n.codex_binary)?;
                update(1, &mut n.codex_runtime_root)?;
                update(2, &mut n.codex_seed_dir)?;
                n.codex_jsonrpc_trace = [None, Some(false), Some(true)][self.choice];
            }
            Provider::Claude => {
                update(0, &mut n.claude_binary)?;
                update(1, &mut n.claude_config_dir)?;
                n.claude_permission_mode =
                    (self.choice != 0).then(|| choices(self.provider)[self.choice].2.into());
            }
        }
        n.validate().map_err(|_| "Check the settings.")?;
        Ok(config)
    }

    pub fn dirty(&self, cx: &App) -> bool {
        self.value(cx).as_ref() != Ok(&self.original)
    }

    pub fn change(&self, a: &harnesses::Agents, cx: &App) -> Result<SessionConfig, &'static str> {
        if a.revision != self.revision
            || a.native.as_ref().map(|s| &s.stored) != Some(&self.original)
        {
            return Err("Settings changed. Discard and reopen.");
        }
        let value = self.value(cx)?;
        if value == self.original {
            return Err("No changes.");
        }
        Ok(value)
    }
}

impl Spark {
    pub(super) fn native_status(&self, key: &str) -> &str {
        self.harnesses
            .as_ref()
            .and_then(|p| p.agents.as_ref())
            .and_then(|a| a.native.as_ref())
            .and_then(|s| s.labels.get(key))
            .map_or("Current setting unavailable.", String::as_str)
    }

    pub(super) fn open_native(
        &mut self,
        epoch: u64,
        provider: Provider,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.harnesses.as_mut().filter(|p| {
            p.epoch == epoch
                && !p.loading()
                && p.review.is_none()
                && !p.login
                && !self.sending
                && self.harness_editor.is_none()
        }) else {
            return;
        };
        let Some(a) = &p.agents else { return };
        let Some(s) = &a.native else {
            p.notice = Some(
                "Cannot safely edit built-in settings. Check the server configuration and recheck.",
            );
            cx.notify();
            return;
        };
        let n = &s.stored.native;
        let Some(choice) = selection(provider, n) else {
            p.notice = Some("Unsupported permission mode. Check the server configuration.");
            cx.notify();
            return;
        };
        let mut field = |label, key, text: &Option<String>| Field {
            label,
            key,
            input: harness_editor::input(text.as_deref().unwrap_or_default(), false, w, cx),
        };
        let (fields, choice_key) = match provider {
            Provider::Codex => (
                vec![
                    field("Program", "codex_binary", &n.codex_binary),
                    field(
                        "Codex runtime root",
                        "codex_runtime_root",
                        &n.codex_runtime_root,
                    ),
                    field("Codex seed directory", "codex_seed_dir", &n.codex_seed_dir),
                ],
                "codex_jsonrpc_trace",
            ),
            Provider::Claude => (
                vec![
                    field("Program", "claude_binary", &n.claude_binary),
                    field(
                        "Claude configuration directory",
                        "claude_config_dir",
                        &n.claude_config_dir,
                    ),
                ],
                "claude_permission_mode",
            ),
        };
        self.harness_editor = Some(Draft::Native(Editor {
            revision: a.revision.clone(),
            original: s.stored.clone(),
            provider,
            fields,
            choice,
            choice_key,
            discard: false,
            scroll: Default::default(),
        }));
        p.notice = None;
        p.epoch += 1;
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn choose_native(&mut self, epoch: u64, index: usize, cx: &mut Context<Self>) {
        if let Some(Draft::Native(ed)) = &mut self.harness_editor
            && !ed.discard
            && !self.sending
            && index < choices(ed.provider).len()
            && self
                .harnesses
                .as_ref()
                .is_some_and(|p| p.epoch == epoch && !p.login)
        {
            ed.choice = index;
            ed.scroll.scroll_to_bottom();
            cx.notify();
        }
    }
}
