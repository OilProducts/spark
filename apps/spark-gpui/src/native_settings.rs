//! Edit the stored agent settings. Startup paths and overrides are display-only.
use super::*;
use auth::Provider;
use harness_editor::Draft;
use spark_common::agent_settings::{EnvironmentInheritancePolicy as Policy, SessionConfig};

#[derive(Clone, PartialEq)]
pub(super) struct Settings {
    pub value: SessionConfig,
    pub repair: Option<Setting>,
    labels: HashMap<String, String>,
}

impl Settings {
    fn repair(view: &Value) -> Option<Self> {
        let stored = &view["stored"];
        let [error] = view["validation_errors"].as_array()?.as_slice() else {
            return None;
        };
        if view["scope"] != "workspace"
            || error.as_str()?.trim().is_empty()
            || !view.get("effective")?.is_null()
            || view["sources"] != json!({})
            || view["restart_fields"] != json!([])
            || ["codex_runtime_root", "codex_seed_dir", "claude_config_dir"]
                .iter()
                .any(|key| {
                    !matches!(
                        view["active_startup"].get(key),
                        Some(Value::Null | Value::String(_))
                    )
                })
            || !stored.is_object()
            || stored.get("acp_harnesses").is_some()
            || stored.get("native").is_some_and(|n| !n.is_object())
            || stored
                .get("environment_inheritance")
                .is_some_and(|p| p.is_object() || p.is_null())
        {
            return None;
        }
        let native = &stored["native"];
        match serde_json::from_value::<SessionConfig>(stored.clone()) {
            // A failed override can produce exactly the same error. Require
            // a domain error in the fully decoded stored settings themselves.
            Ok(config) => {
                if json!(config) != *stored
                    || error.as_str()? != config.validate().err()?.to_string()
                {
                    return None;
                }
            }
            Err(_) => {
                // On decode failure the server returns raw TOML without ACP.
                // An empty registry could hide a non-table that Save would drop.
                // A raw null could be a non-finite number, not an unset option.
                if view["acp_harnesses"].as_object()?.is_empty()
                    || native
                        .as_object()
                        .is_some_and(|n| n.values().any(Value::is_null))
                {
                    return None;
                }
            }
        }

        // The server resets native as a unit. Replace just one invalid
        // choice in the stored section and require every sibling to validate.
        for (setting, reset) in [
            (Setting::Environment, json!(Policy::InheritCoreOnly)),
            (Setting::ClaudeMode, json!("default")),
            (Setting::CodexLog, json!(false)),
            (Setting::Trace, json!(false)),
        ] {
            let mut candidate = stored.clone();
            // Save makes omitted inheritance explicit, so client and server defaults must agree.
            let mut defaults = json!(SessionConfig::default());
            let target = if setting == Setting::Environment {
                if let Some(n) = stored.get("native") {
                    defaults["native"] = n.clone();
                }
                &mut candidate
            } else {
                if let Some(p) = stored.get("environment_inheritance") {
                    defaults["environment_inheritance"] = p.clone();
                }
                &mut candidate["native"]
            };
            let Some(value) = target.get_mut(setting.key()) else {
                continue;
            };
            if defaults != view["repair_defaults"] || value.is_array() || value.is_object() {
                continue;
            }
            *value = reset;
            if let Ok(config) = serde_json::from_value::<SessionConfig>(candidate)
                && config.validate().is_ok()
                && !native.as_object().is_some_and(|n| {
                    n.values()
                        .any(|v| v.as_str().is_some_and(|s| s.contains(char::is_control)))
                })
            {
                return Some(Self {
                    value: config,
                    repair: Some(setting),
                    labels: HashMap::new(),
                });
            }
        }
        None
    }

    pub fn parse(view: &Value) -> Option<Self> {
        if view["validation_errors"] != json!([]) {
            return Self::repair(view);
        }
        let stored: SessionConfig = serde_json::from_value(view["stored"].clone()).ok()?;
        let effective: SessionConfig = serde_json::from_value(view["effective"].clone()).ok()?;
        stored.validate().ok()?;
        effective.validate().ok()?;
        let sources = &view["sources"];
        let active = &view["effective"]["native"];
        if view["scope"] != "workspace"
            || !stored.acp_harnesses.is_empty()
            || !effective.acp_harnesses.is_empty()
            || effective.native.claude_permission_mode.is_none()
            || effective.native.codex_jsonrpc_trace.is_none()
            || effective.native.agent_trace.is_none()
            || effective.environment_inheritance != stored.environment_inheritance
            || json!(stored) != view["stored"]
            || json!(effective) != view["effective"]
            || ["codex_runtime_root", "codex_seed_dir", "claude_config_dir"]
                .iter()
                .any(|key| view["active_startup"].get(key) != active.get(key))
        {
            return None;
        }
        let label_for = |setting| Some(choices(setting)[selection(setting, &effective)?].0);
        let mut labels = HashMap::new();
        labels.insert(
            Setting::Environment.key().into(),
            format!("In use · {}", label_for(Setting::Environment)?),
        );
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
            } else if key == "agent_trace" {
                if effective.native.agent_trace != Some(stored.native.agent_trace.unwrap_or(false))
                {
                    return None;
                }
                "Resolved"
            } else {
                "In use"
            };
            let used = match key.as_str() {
                "claude_permission_mode" => label_for(Setting::ClaudeMode)?,
                "codex_jsonrpc_trace" => label_for(Setting::CodexLog)?,
                "agent_trace" => label_for(Setting::Trace)?,
                "codex_binary" => active[key].as_str().unwrap_or("codex on PATH"),
                "claude_binary" => active[key].as_str().unwrap_or("claude on PATH"),
                "claude_config_dir" => active[key].as_str().unwrap_or("Spark runtime directory"),
                _ => active[key].as_str().unwrap_or("Platform default"),
            };
            labels.insert(key.clone(), format!("{label} · {used}"));
        }
        Some(Self {
            value: stored,
            repair: None,
            labels,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Setting {
    CodexLog,
    ClaudeMode,
    Environment,
    Trace,
}

impl Setting {
    pub fn key(self) -> &'static str {
        match self {
            Self::CodexLog => "codex_jsonrpc_trace",
            Self::ClaudeMode => "claude_permission_mode",
            Self::Environment => "environment_inheritance",
            Self::Trace => "agent_trace",
        }
    }
}

const POLICIES: [Policy; 3] = [
    Policy::InheritCoreOnly,
    Policy::InheritAll,
    Policy::InheritNone,
];
const FLAGS: [Option<bool>; 3] = [None, Some(false), Some(true)];

// Display label, consequence and stored Claude CLI mode (empty means unset).
pub(super) fn choices(setting: Setting) -> &'static [(&'static str, &'static str, &'static str)] {
    match setting {
        Setting::Environment => &[
            (
                "Core only",
                "Pass core variables such as HOME and PATH.",
                "",
            ),
            ("All", "Inherit all server variables.", ""),
            ("None", "Omit inherited server variables.", ""),
        ],
        Setting::Trace => &[
            ("Unset", "The flag defaults to off.", ""),
            ("Off", "Explicitly disable the flag.", ""),
            ("On", "Explicitly enable the flag.", ""),
        ],
        Setting::CodexLog => &[
            ("Unset", "Logging is normally off.", ""),
            ("Off", "Disable protocol logging.", ""),
            ("On", "Save protocol traffic on the server.", ""),
        ],
        Setting::ClaudeMode => &[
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

fn selection(setting: Setting, config: &SessionConfig) -> Option<usize> {
    let n = &config.native;
    match setting {
        Setting::CodexLog => FLAGS.iter().position(|f| *f == n.codex_jsonrpc_trace),
        Setting::Trace => FLAGS.iter().position(|f| *f == n.agent_trace),
        Setting::Environment => POLICIES
            .iter()
            .position(|p| *p == config.environment_inheritance),
        Setting::ClaudeMode => choices(setting)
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
    pub original: Settings,
    pub provider: Option<Provider>,
    pub fields: Vec<Field>,
    pub groups: Vec<(Setting, usize)>,
    pub discard: bool,
    pub scroll: gpui::ScrollHandle,
}

impl Editor {
    fn value(&self, cx: &App) -> Result<SessionConfig, &'static str> {
        let mut config = self.original.value.clone();
        if self.original.repair.is_some() {
            return Ok(config);
        }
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
            Some(Provider::Codex) => {
                update(0, &mut n.codex_binary)?;
                update(1, &mut n.codex_runtime_root)?;
                update(2, &mut n.codex_seed_dir)?;
            }
            Some(Provider::Claude) => {
                update(0, &mut n.claude_binary)?;
                update(1, &mut n.claude_config_dir)?;
            }
            None => {}
        }
        for &(setting, index) in &self.groups {
            match setting {
                Setting::CodexLog => n.codex_jsonrpc_trace = FLAGS[index],
                Setting::ClaudeMode => {
                    n.claude_permission_mode =
                        (index != 0).then(|| choices(setting)[index].2.into())
                }
                Setting::Environment => config.environment_inheritance = POLICIES[index],
                Setting::Trace => n.agent_trace = FLAGS[index],
            }
        }
        n.validate().map_err(|_| "Check the settings.")?;
        Ok(config)
    }

    pub fn dirty(&self, cx: &App) -> bool {
        self.value(cx).as_ref() != Ok(&self.original.value)
    }

    pub fn change(&self, a: &harnesses::Agents, cx: &App) -> Result<SessionConfig, &'static str> {
        if a.revision != self.revision || a.native.as_ref() != Some(&self.original) {
            return Err(if self.original.repair.is_some() {
                "Cancel and reopen to review the latest settings."
            } else {
                "Settings changed. Discard and reopen."
            });
        }
        let value = self.value(cx)?;
        if self.original.repair.is_none() && value == self.original.value {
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
        provider: Option<Provider>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saving = self.harness_saving();
        let Some(p) = self.harnesses.as_mut().filter(|p| {
            p.epoch == epoch
                && !p.loading()
                && p.review.is_none()
                && !p.login
                && !saving
                && self.harness_editor.is_none()
        }) else {
            return;
        };
        let Some(a) = &p.agents else { return };
        let Some(s) = &a.native else {
            p.notice = Some(
                "Cannot safely edit. Check [agents], ACP registrations and overrides on the server, then recheck.",
            );
            cx.notify();
            return;
        };
        let n = &s.value.native;
        let mut field = |label, key, text: &Option<String>| Field {
            label,
            key,
            input: harness_editor::input(text.as_deref().unwrap_or_default(), false, w, cx),
        };
        let (fields, settings): (_, &[Setting]) = match provider {
            _ if s.repair.is_some() => (
                vec![],
                &[
                    Setting::Environment,
                    Setting::ClaudeMode,
                    Setting::CodexLog,
                    Setting::Trace,
                ],
            ),
            Some(Provider::Codex) => (
                vec![
                    field("Program", "codex_binary", &n.codex_binary),
                    field(
                        "Codex runtime root",
                        "codex_runtime_root",
                        &n.codex_runtime_root,
                    ),
                    field("Codex seed directory", "codex_seed_dir", &n.codex_seed_dir),
                ],
                &[Setting::CodexLog],
            ),
            Some(Provider::Claude) => (
                vec![
                    field("Program", "claude_binary", &n.claude_binary),
                    field(
                        "Claude configuration directory",
                        "claude_config_dir",
                        &n.claude_config_dir,
                    ),
                ],
                &[Setting::ClaudeMode],
            ),
            None => (vec![], &[Setting::Environment, Setting::Trace]),
        };
        let mut groups = Vec::new();
        for &setting in settings {
            let Some(index) = selection(setting, &s.value) else {
                p.notice = Some("Unsupported agent setting. Check the server configuration.");
                cx.notify();
                return;
            };
            groups.push((setting, index));
        }
        self.harness_editor = Some(Draft::Native(Editor {
            revision: a.revision.clone(),
            original: s.clone(),
            provider,
            fields,
            groups,
            discard: false,
            scroll: Default::default(),
        }));
        p.notice = None;
        p.epoch += 1;
        self.picker_focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn choose_native(
        &mut self,
        epoch: u64,
        group: usize,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if !self.harness_saving()
            && let Some(Draft::Native(ed)) = &mut self.harness_editor
            && ed.original.repair.is_none()
            && !ed.discard
            && let Some((setting, selected)) = ed.groups.get_mut(group)
            && index < choices(*setting).len()
            && self
                .harnesses
                .as_ref()
                .is_some_and(|p| p.epoch == epoch && !p.login)
        {
            *selected = index;
            ed.scroll.scroll_to_item(ed.fields.len() + group);
            cx.notify();
        }
    }
}
