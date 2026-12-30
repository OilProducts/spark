//! Immediate chat choices and staged workspace or utility model settings.

use std::collections::{BTreeMap, HashMap};

use gpui::{AnyElement, Hsla, SharedString};
use gpui_component::{h_flex, v_flex};
use spark_common::agent_settings::{HarnessIdentity, is_acp_harness_default_model};

use super::*;

#[path = "model_list.rs"]
mod model_list;
#[path = "model_options.rs"]
mod model_options;

// Small, fast models for the first native provider available: Codex, then Claude Code.
const UTILITY_DEFAULTS: [(&str, &str); 2] = [
    ("codex", "gpt-5.6-luna"),
    ("claude-code", "claude-sonnet-5-5"),
];
const UTILITY_PRIVACY_NOTE: &str = "For automatic titles, Spark can send the first message and reply to this provider. Off by default. No chat model fallback.";
const UTILITY_STALE_NOTE: &str = "Settings changed. Cancel and reopen.";

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum PickerScope {
    Chat,
    Workspace,
    Utility,
}

pub(super) struct ModelPicker {
    pub(super) scope: PickerScope,
    pub(super) original: ModelSettingsView,
    pub(super) draft: Option<ModelSettings>,
    pub(super) search: Option<Entity<InputState>>,
    pub(super) scroll: gpui::ScrollHandle,
    pub(super) reveal: std::cell::Cell<Option<(String, String)>>,
    pub(super) highlight: usize,
    pub(super) effort_only: bool,
    custom: bool,
    more: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum OptionKey {
    Summary,
    Tier,
    Session(String),
}

impl OptionKey {
    fn value<'a>(&self, settings: &'a ModelSettings) -> Option<&'a str> {
        match self {
            Self::Summary => settings.reasoning_summary.as_deref(),
            Self::Tier => settings
                .service_tier
                .as_deref()
                .filter(|v| *v != "standard"),
            Self::Session(key) => settings.session_config.get(key).map(String::as_str),
        }
    }
}

struct Control {
    key: OptionKey,
    label: String,
    default_label: &'static str,
    choices: Vec<(String, String)>,
    selected: Option<String>,
}

fn option_id(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
}

// Both thought level and other ACP selects can contain groups.
fn select_values(option: &Value) -> impl Iterator<Item = (&str, &str, Option<&str>)> {
    option["options"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| {
            let (values, group) = match entry["options"].as_array() {
                Some(list) => (
                    list.as_slice(),
                    option_id(&entry["name"]).or_else(|| option_id(&entry["group"])),
                ),
                None => (std::slice::from_ref(entry), None),
            };
            values.iter().filter_map(move |v| {
                let id = option_id(&v["value"])?;
                Some((id, option_id(&v["name"]).unwrap_or(id), group))
            })
        })
}

impl ModelPicker {
    fn controls(&self, discovery: Option<&ModelDiscovery>) -> (Vec<Control>, Vec<String>) {
        let mut controls = Vec::new();
        let mut modes = Vec::new();
        let (Some(current), Some(disc)) = (self.effective(), discovery) else {
            return (controls, modes);
        };
        let provider = canonical_provider(current.provider.as_deref().unwrap_or_default());
        let provider = provider.as_str();
        let acp = HarnessIdentity::is_acp(provider);
        let status = disc.providers.get(provider);
        if status.is_some_and(|s| s["status"] == "checking")
            || self.scope == PickerScope::Utility && !is_native_provider(provider)
        {
            return (controls, modes);
        }
        let model = disc.find(current);
        // Keep a cleared choice mounted and focused even if no longer advertised.
        let base = self.base().filter(|b| {
            matches_settings(
                Some(b),
                provider,
                stored_model(Some(current)).unwrap_or_default(),
            )
        });
        for (key, label, default_label) in [
            (OptionKey::Summary, "Summary", "Default"),
            (OptionKey::Tier, "Service tier", "Standard"),
        ] {
            let offered = match (&key, provider, model) {
                (OptionKey::Summary, "codex", Some(m)) => &m.supported_reasoning_summaries[..],
                (OptionKey::Tier, "codex" | "claude-code", Some(m)) => {
                    &m.supported_service_tiers[..]
                }
                _ => &[],
            };
            let mut choices = Vec::new();
            for value in offered {
                use spark_common::settings::validate_reasoning_controls;
                let valid = if key == OptionKey::Summary {
                    validate_reasoning_controls(Some(value), None).is_ok()
                } else {
                    validate_reasoning_controls(None, Some(value)).is_ok()
                        && value != "standard"
                        && (provider != "claude-code" || value == "fast")
                };
                if valid && !choices.iter().any(|(id, _)| id == value) {
                    choices.push((value.clone(), format_effort(value, &HashMap::new())));
                }
            }
            let selected = key.value(current).map(str::to_owned);
            if !choices.is_empty()
                || selected.is_some()
                || base.and_then(|b| key.value(b)).is_some()
            {
                controls.push(Control {
                    key,
                    label: label.into(),
                    default_label,
                    choices,
                    selected,
                });
            }
        }
        if !acp {
            return (controls, modes);
        }
        let options = status
            .and_then(|s| s["config_options"].as_array())
            .map_or(&[][..], Vec::as_slice);
        if options.is_empty()
            && let Some(entries) = status.and_then(|s| s["modes"]["availableModes"].as_array())
        {
            modes.extend(
                entries
                    .iter()
                    .filter_map(|m| option_id(&m["name"]).or_else(|| option_id(&m["id"])))
                    .map(str::to_owned),
            );
        }
        let mut mapped_model = false;
        let mut mapped_effort = false;
        for opt in options.iter().filter(|o| o["type"] == "select") {
            // The first selector of each mapped category is already on the main picker.
            match opt["category"].as_str() {
                Some("model") if !mapped_model => {
                    mapped_model = true;
                    continue;
                }
                Some("thought_level") if !mapped_effort => {
                    mapped_effort = true;
                    continue;
                }
                _ => {}
            }
            let Some(id) = option_id(&opt["id"]) else {
                continue;
            };
            if options.iter().filter(|o| o["id"] == id).count() != 1 {
                continue;
            }
            let label = match option_id(&opt["name"]) {
                Some(name) if name != id => format!("{name} ({id})"),
                _ => id.to_owned(),
            };
            let mut choices = Vec::new();
            if model.is_some() {
                for (value, name, group) in select_values(opt) {
                    if choices.iter().any(|(v, _)| v == value) {
                        continue;
                    }
                    let name = group.map_or_else(|| name.to_owned(), |g| format!("{g} · {name}"));
                    let label = if name == value && name != "Harness default" {
                        name
                    } else {
                        format!("{name} ({value})")
                    };
                    choices.push((value.to_owned(), label));
                }
            }
            if !choices.is_empty() {
                controls.push(Control {
                    key: OptionKey::Session(id.into()),
                    label,
                    default_label: "Harness default",
                    choices,
                    selected: current.session_config.get(id).cloned(),
                });
            }
        }
        for id in current
            .session_config
            .keys()
            .chain(base.into_iter().flat_map(|b| b.session_config.keys()))
        {
            let key = OptionKey::Session(id.clone());
            if !controls.iter().any(|c| c.key == key) {
                controls.push(Control {
                    key,
                    label: id.clone(),
                    default_label: "Harness default",
                    choices: vec![],
                    selected: current.session_config.get(id).cloned(),
                });
            }
        }
        (controls, modes)
    }

    fn set_option(
        &mut self,
        key: &OptionKey,
        value: Option<&str>,
        discovery: Option<&ModelDiscovery>,
    ) {
        let Some(mut draft) = self.effective().cloned() else {
            return;
        };
        let Some(control) = self
            .controls(discovery)
            .0
            .into_iter()
            .find(|c| &c.key == key)
        else {
            return;
        };
        if value.is_some_and(|v| !control.choices.iter().any(|(id, _)| id == v)) {
            return;
        }
        if let Some(model) = discovery.and_then(|d| d.find(&draft)) {
            draft.provider = Some(model.provider.clone());
            draft.model = (!model.id.is_empty()).then(|| model.id.clone());
        }
        match key {
            OptionKey::Summary => draft.reasoning_summary = value.map(str::to_owned),
            OptionKey::Tier => draft.service_tier = value.map(str::to_owned),
            OptionKey::Session(id) => {
                if let Some(value) = value {
                    draft.session_config.insert(id.clone(), value.into());
                } else {
                    draft.session_config.remove(id);
                }
            }
        }
        self.more = Some(true);
        self.draft = Some(draft);
    }

    // Unrelated edits must retain opaque saved settings. A staged option
    // withdrawn by a refresh, however, needs a fresh choice before Save.
    fn options_current(&self, draft: &ModelSettings, discovery: &ModelDiscovery) -> bool {
        self.controls(Some(discovery)).0.iter().all(|control| {
            let Some(selected) = model_options::unavailable_value(control) else {
                return true;
            };
            self.base().is_some_and(|base| {
                matches_settings(
                    Some(base),
                    &canonical_provider(draft.provider.as_deref().unwrap_or_default()),
                    stored_model(Some(draft)).unwrap_or_default(),
                ) && control.key.value(base) == Some(selected)
            })
        })
    }
}

impl ModelDiscovery {
    fn match_model(&self, query: &str) -> Result<&Model, &'static str> {
        let query = query.to_lowercase();
        let mut exact = Vec::new();
        let mut partial = Vec::new();
        for model in &self.models {
            let provider = &model.provider;
            if self
                .providers
                .get(provider)
                .is_none_or(|s| s["status"] != "available")
            {
                continue;
            }
            let label = provider_label(Some(self), provider);
            let names = [&model.id, &model.display];
            let keys = names.into_iter().flat_map(|name| {
                [
                    name.to_lowercase(),
                    format!("{provider}/{name}").to_lowercase(),
                    format!("{label}/{name}").to_lowercase(),
                ]
            });
            let mut contains = false;
            for key in keys {
                if key.trim() == query {
                    exact.push(model);
                    contains = false;
                    break;
                }
                contains |= key.contains(&query);
            }
            if contains {
                partial.push(model);
            }
        }
        let matches = if exact.is_empty() { partial } else { exact };
        let first = matches.first().ok_or("No available match. Check /model.")?;
        if matches
            .iter()
            .any(|m| m.id != first.id || m.provider != first.provider)
        {
            return Err("Multiple matches. Specify provider/model or open /model.");
        }
        Ok(first)
    }

    // Use the picker's selection rules, but require explicit review of losses.
    pub(super) fn command(
        &self,
        current: &ModelSettingsView,
        command: &str,
        arg: &str,
    ) -> Result<ModelSettings, &'static str> {
        let mut picker = ModelPicker::new(PickerScope::Chat, current);
        match command {
            "/model" => {
                let model = self.match_model(arg)?;
                picker.select_model(&model.provider, &model.id, Some(self));
                if cleared_hidden_note(picker.base(), picker.draft.as_ref()).is_some() {
                    return Err("This removes other settings. Review the change in /model.");
                }
            }
            "/effort" => {
                let model = picker
                    .effective()
                    .and_then(|m| self.find(m))
                    .ok_or("Choose an available model with /model first.")?;
                let level = if arg.eq_ignore_ascii_case("default") {
                    None
                } else {
                    let names = effort_display_names(self.providers.get(&model.provider));
                    let arg = arg.to_lowercase();
                    let mut matches = model.supported_reasoning_efforts.iter().filter(|e| {
                        e.to_lowercase() == arg
                            || names.get(*e).is_some_and(|n| n.to_lowercase() == arg)
                    });
                    let level = matches
                        .next()
                        .ok_or("Unsupported effort. Check /model or use /effort default.")?;
                    if matches.any(|other| other != level) {
                        return Err("Ambiguous effort. Choose a level in /model.");
                    }
                    Some(level.clone())
                };
                picker.select_effort(level, Some(self));
            }
            _ => return Err("Unknown model command."),
        }
        picker
            .draft
            .filter(|m| m.validate().is_ok() && self.supports(m))
            .ok_or("Selection unavailable. Review it in /model.")
    }
}

impl ModelPicker {
    pub(super) fn new(scope: PickerScope, view: &ModelSettingsView) -> Self {
        Self {
            scope,
            original: view.clone(),
            draft: view.stored.clone(),
            search: None,
            scroll: Default::default(),
            reveal: Default::default(),
            highlight: 0,
            effort_only: false,
            custom: false,
            more: None,
        }
    }

    fn effective(&self) -> Option<&ModelSettings> {
        if self.scope == PickerScope::Utility {
            self.draft.as_ref()
        } else {
            self.draft.as_ref().or(self.original.effective.as_ref())
        }
    }

    fn base(&self) -> Option<&ModelSettings> {
        if self.scope == PickerScope::Utility {
            self.original.stored.as_ref()
        } else {
            self.original
                .stored
                .as_ref()
                .or(self.original.effective.as_ref())
        }
    }

    fn is_inheriting(&self) -> bool {
        self.scope == PickerScope::Chat && self.draft.is_none()
    }

    fn set_utility_enabled(&mut self, enabled: bool, discovery: Option<&ModelDiscovery>) {
        if self.scope != PickerScope::Utility {
            return;
        }
        if !enabled {
            self.custom = false;
            self.draft = None;
        } else if self.draft.is_none() {
            self.draft = Some(utility_default(discovery));
        }
    }

    fn select_model(&mut self, provider: &str, model_id: &str, discovery: Option<&ModelDiscovery>) {
        let next_provider = canonical_provider(provider);
        if self.scope == PickerScope::Utility
            && (!is_native_provider(&next_provider)
                || model_id.trim().is_empty()
                || is_acp_harness_default_model(model_id))
        {
            return;
        }
        self.stage_model(next_provider, model_id, discovery, false);
    }

    fn select_custom_model(
        &mut self,
        provider: &str,
        model_id: &str,
        discovery: Option<&ModelDiscovery>,
    ) {
        if custom_candidates(self.scope, discovery, model_id)
            .iter()
            .any(|(p, _)| *p == provider)
        {
            self.stage_model(provider.to_owned(), model_id.trim(), discovery, true);
        }
    }

    fn stage_model(
        &mut self,
        next_provider: String,
        model_id: &str,
        discovery: Option<&ModelDiscovery>,
        custom: bool,
    ) {
        let model = (!model_id.is_empty()).then(|| model_id.to_owned());
        let from = self.effective();
        let same_provider = from
            .and_then(|s| s.provider.as_deref())
            .is_some_and(|p| canonical_provider(p) == next_provider);
        let same_model = same_provider && stored_model(from) == model.as_deref();
        let probe = ModelSettings {
            provider: Some(next_provider.clone()),
            model: model.clone(),
            ..Default::default()
        };
        let meta = discovery.and_then(|d| d.find(&probe));
        let keep = |value: Option<&String>, offered: Option<&[String]>| -> Option<String> {
            let value = value?;
            (same_model || offered.is_some_and(|list| list.iter().any(|x| x == value)))
                .then(|| value.clone())
        };
        let effort = from.and_then(|s| s.reasoning_effort.as_ref());
        let reasoning_effort = if custom {
            effort.cloned()
        } else {
            keep(
                effort,
                meta.map(|m| m.supported_reasoning_efforts.as_slice()),
            )
        };
        let draft = ModelSettings {
            provider: Some(next_provider),
            model,
            reasoning_effort,
            reasoning_summary: keep(
                from.and_then(|s| s.reasoning_summary.as_ref()),
                meta.map(|m| m.supported_reasoning_summaries.as_slice()),
            ),
            service_tier: keep(
                from.and_then(|s| s.service_tier.as_ref()),
                meta.map(|m| m.supported_service_tiers.as_slice()),
            ),
            session_config: if same_provider && self.scope != PickerScope::Utility {
                from.map(|s| s.session_config.clone()).unwrap_or_default()
            } else {
                BTreeMap::new()
            },
        };
        self.custom = custom;
        self.draft = Some(draft);
    }

    fn select_effort(&mut self, effort: Option<String>, discovery: Option<&ModelDiscovery>) {
        let Some(mut next) = self.effective().cloned() else {
            return;
        };
        if self.scope == PickerScope::Utility
            && !next.provider.as_deref().is_some_and(is_native_provider)
        {
            return;
        }
        if let Some(model) = discovery.and_then(|d| d.find(&next)) {
            next.provider = Some(model.provider.clone());
            next.model = (!model.id.is_empty()).then(|| model.id.clone());
            self.custom = false;
        } else if effort.is_some() {
            // Never set an unoffered effort level on an unlisted or unavailable model.
            return;
        }
        next.reasoning_effort = effort;
        self.draft = Some(next);
    }

    fn allows_unlisted_custom(&self, draft: &ModelSettings, disc: &ModelDiscovery) -> bool {
        let clearing_saved_option = self.base().is_some_and(|orig| {
            orig.provider == draft.provider
                && orig.model == draft.model
                && (orig.reasoning_effort.is_some() && draft.reasoning_effort.is_none()
                    || orig.reasoning_summary.is_some() && draft.reasoning_summary.is_none()
                    || orig.service_tier.is_some() && draft.service_tier.is_none())
        });
        (self.custom || clearing_saved_option) && disc.supports_custom(draft)
    }

    pub(super) fn repairing(&self) -> bool {
        self.original.needs_reset(self.scope)
    }

    pub(super) fn can_save(&self, discovery: Option<&ModelDiscovery>) -> bool {
        if self.repairing() {
            return self.draft.is_none();
        }
        if self.draft == self.original.stored {
            return false;
        }
        let Some(draft) = &self.draft else {
            return self.scope == PickerScope::Utility;
        };
        let Some(disc) =
            discovery.filter(|d| draft.validate().is_ok() && self.options_current(draft, d))
        else {
            return false;
        };
        if self.scope != PickerScope::Utility {
            return disc.supports(draft) || self.allows_unlisted_custom(draft, disc);
        }
        let (Some(provider), Some(model)) = (draft.provider.as_deref(), draft.model.as_deref())
        else {
            return false;
        };
        if !is_native_provider(provider) || is_acp_harness_default_model(model) {
            return false;
        }
        disc.supports(draft)
            || (is_utility_default(provider, model)
                && draft.reasoning_effort.is_none()
                && disc.supports_custom(draft))
            || self.allows_unlisted_custom(draft, disc)
    }

    fn can_reset(&self) -> bool {
        self.scope != PickerScope::Utility
            && (self.original.stored.is_some()
                || (self.scope == PickerScope::Chat && !self.original.validation_errors.is_empty()))
    }
}

fn note_line(color: Hsla, text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_xs()
        .whitespace_normal()
        .text_color(color)
        .child(text.into())
}

fn model_status(id: &'static str, color: Hsla, text: impl Into<SharedString>) -> impl IntoElement {
    ui::status(id, text)
        .text_xs()
        .whitespace_normal()
        .text_color(color)
}

impl Spark {
    // Only explicit actions on current catalog rows update local model history.
    pub(super) fn choose_listed(
        &mut self,
        scope: PickerScope,
        provider: &str,
        id: &str,
        pin: Option<bool>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model_saving() || self.disconnected || self.catalog_failed {
            return;
        }
        let (Some(picker), Some(disc)) = (&mut self.picker, &self.discovery) else {
            return;
        };
        if picker.scope != scope
            || (scope == PickerScope::Utility && picker.draft.is_none())
            || !available_models(scope, disc).any(|m| m.provider == provider && m.id == id)
        {
            return;
        }
        if pin.is_none() {
            picker.select_model(provider, id, Some(disc));
        }
        self.remember_model((provider.into(), id.into()), pin, cx);
        if pin.is_none() {
            self.apply_chat_choice(w, cx);
        }
        cx.notify();
    }

    fn navigate_models(
        &mut self,
        event: &gpui::KeyDownEvent,
        choices: &[(String, String)],
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = &mut self.picker else { return };
        let len = choices.len();
        match event.keystroke.key.as_str() {
            "up" => p.highlight = (p.highlight + len - 1) % len,
            "down" => p.highlight = (p.highlight + 1) % len,
            _ => {
                if !event.is_held
                    && let Some((provider, id)) = choices.get(p.highlight)
                {
                    self.choose_listed(PickerScope::Chat, provider, id, None, w, cx);
                }
                return;
            }
        }
        p.reveal.set(Some(choices[p.highlight].clone()));
        cx.notify();
    }

    fn apply_chat_choice(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self
            .picker
            .as_ref()
            .filter(|p| p.scope == PickerScope::Chat)
        else {
            return;
        };
        if picker.draft == picker.original.stored {
            self.cancel_models(w, cx);
        } else if self.model_draft_ready(picker) {
            self.save_model(picker.draft.clone(), w, cx);
        } else {
            self.error =
                Some("This choice is unavailable. Refresh the model list and try again.".into());
            self.cancel_models(w, cx);
        }
    }

    fn choose_option(
        &mut self,
        key: &OptionKey,
        value: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.model_saving()
            && !self.catalog_failed
            && let Some(picker) = &mut self.picker
        {
            picker.set_option(key, value, self.discovery.as_ref());
            self.apply_chat_choice(w, cx);
            cx.notify();
        }
    }

    pub(super) fn cancel_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_models(cx);
        self.return_from_panel(window, cx);
    }

    pub(super) fn effort_button(&self, cx: &Context<Self>) -> Option<Button> {
        let choice = self.chat_model.as_ref()?.effective.as_ref()?;
        let catalog = self.discovery.as_ref()?;
        let model = catalog.find(choice)?;
        if model.supported_reasoning_efforts.is_empty() {
            return None;
        }
        let names = effort_display_names(catalog.providers.get(&model.provider));
        let label = choice
            .reasoning_effort
            .as_ref()
            .or(model.default_reasoning_effort.as_ref())
            .map(|e| format_effort(e, &names))
            .unwrap_or_else(|| "Default".into());
        let open = self.picker.as_ref().is_some_and(|p| p.effort_only);
        Some(
            Button::new(if open {
                "close-effort"
            } else {
                "choose-effort"
            })
            .small()
            .ghost()
            .aria_expanded(open)
            .accessibility_label(format!("Reasoning effort: {label}"))
            .child(
                div()
                    .max_w(px(128.))
                    .min_w_0()
                    .truncate()
                    .child(format!("{label} ⌄")),
            )
            .disabled(
                self.models_locked(PickerScope::Chat)
                    || self.catalog_failed
                    || self.model_list.is_some(),
            )
            .on_click(cx.listener(move |v, _, w, cx| {
                if open {
                    v.cancel_models(w, cx);
                    return;
                }
                if v.chat_picker_open() {
                    v.close_models(cx);
                }
                if !v.models_locked(PickerScope::Chat)
                    && let Some(settings) = &v.chat_model
                {
                    let mut picker = ModelPicker::new(PickerScope::Chat, settings);
                    picker.effort_only = true;
                    v.picker = Some(picker);
                    v.picker_focus.focus(w, cx);
                    cx.notify();
                }
            })),
        )
    }

    fn model_choices(
        &self,
        picker: &ModelPicker,
        stale: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let c = ui::colors(cx);
        let discovery = self.discovery.as_ref();
        let loading = self.model_list.is_some();
        let chat = picker.scope == PickerScope::Chat;
        let busy = self.model_saving()
            || self.disconnected
            || (chat && (loading || self.model_busy(picker.scope)));
        let utility = picker.scope == PickerScope::Utility;
        let scope_title = match picker.scope {
            PickerScope::Chat => "This chat’s model",
            PickerScope::Workspace => "Workspace chat default",
            PickerScope::Utility => "Utility model",
        };
        let effective = picker.effective();
        let utility_supported_provider = effective
            .and_then(|s| s.provider.as_deref())
            .is_some_and(is_native_provider);
        let eff_meta = effective
            .filter(|_| !utility || utility_supported_provider)
            .and_then(|s| discovery?.find(s));
        let eff_status = effective
            .and_then(|s| s.provider.as_deref())
            .and_then(|p| provider_status(discovery, p));
        let effort_names = effort_display_names(eff_status);

        let summary = summarize_selection(picker, discovery, eff_meta, &effort_names);
        let mut body = v_flex()
            .gap_2p5()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(scope_title),
                    )
                    .child(c.action_button(
                        "model-refresh".into(),
                        if loading { "Checking…" } else { "Refresh" },
                        "Refresh available models",
                        false,
                        loading || busy,
                        cx.listener(|view, _, _, cx| view.load_models(true, cx)),
                    )),
            )
            .when(utility, |b| {
                b.child(note_line(c.warning, UTILITY_PRIVACY_NOTE))
            })
            .child(model_status("model-summary", c.muted, summary));

        if utility {
            let enabled = picker.draft.is_some();
            let mut row = h_flex().items_center().gap_1p5();
            for (id, label, next) in [("utility-off", "Off", false), ("utility-on", "On", true)] {
                let active = enabled == next;
                let state = label.to_lowercase();
                let mut a11y = if active {
                    format!("Utility model {state} (selected)")
                } else {
                    format!("Turn utility model {state}")
                };
                if next {
                    a11y.push_str(". ");
                    a11y.push_str(UTILITY_PRIVACY_NOTE);
                }
                let title = if active {
                    format!("✓ {label}")
                } else {
                    label.to_owned()
                };
                row = row.child(c.choice_button(
                    id.into(),
                    title,
                    a11y,
                    active,
                    busy || (next && loading && !enabled),
                    cx.listener(move |view, _, _, cx| {
                        if let Some(p) = &mut view.picker {
                            p.set_utility_enabled(next, view.discovery.as_ref());
                        }
                        cx.notify();
                    }),
                ));
            }
            body = body.child(row);
        }

        if picker.draft == picker.original.stored && !picker.original.validation_errors.is_empty() {
            body = body.child(model_status(
                "model-warning",
                c.error,
                "Spark can’t use the saved model right now. Choose another or check its provider.",
            ));
        } else if let Some(warn) = selection_warning(picker, discovery, eff_meta) {
            body = body.child(model_status("model-warning", c.warning, warn));
        }
        // Search, provider/model list, and deliberate custom native entry (hidden while Utility is Off).
        if !picker.effort_only && (!utility || picker.draft.is_some()) {
            let raw_query = picker
                .search
                .as_ref()
                .map(|s| s.read(cx).value().to_string())
                .unwrap_or_default();
            let trimmed_query = raw_query.trim();
            let (list, choices) = self.listed_models(
                picker,
                trimmed_query,
                loading,
                busy || self.catalog_failed,
                cx,
            );

            if let Some(search) = &picker.search {
                let esc_input = search.clone();
                let query = raw_query.clone();
                let clear_input = search.clone();
                body = body.child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "model-search".into())
                                .block_mouse_except_scroll()
                                .capture_key_down(cx.listener(
                                    move |view, event: &gpui::KeyDownEvent, w, cx| {
                                        if esc_input.read(cx).is_composing() {
                                            return;
                                        }
                                        if event.keystroke.key == "escape" {
                                            w.prevent_default();
                                            cx.stop_propagation();
                                            view.cancel_models(w, cx);
                                        } else if matches!(
                                            event.keystroke.key.as_str(),
                                            "enter" | "up" | "down"
                                        ) && chat
                                            && !event.keystroke.modifiers.modified()
                                        {
                                            w.prevent_default();
                                            cx.stop_propagation();
                                            // Only listed rows participate. Never accept a custom ID on Enter.
                                            if busy
                                                || choices.is_empty()
                                                || esc_input.read(cx).value().as_ref() != query
                                            {
                                                return;
                                            }
                                            view.navigate_models(event, &choices, w, cx);
                                        } else if event.keystroke.key == "enter" {
                                            w.prevent_default();
                                            cx.stop_propagation();
                                        }
                                    },
                                ))
                                .child(
                                    Input::new(search)
                                        .small()
                                        .aria_label("Search models or enter custom model ID")
                                        .readonly(busy),
                                ),
                        )
                        .when(!raw_query.is_empty(), |row| {
                            row.child(c.action_button(
                                "model-search-clear".into(),
                                "Clear",
                                "Clear model search",
                                false,
                                busy,
                                cx.listener(move |_, _, w, cx| {
                                    clear_input.update(cx, |s, cx| {
                                        s.set_value("", w, cx);
                                        s.focus(w, cx);
                                    });
                                    cx.notify();
                                }),
                            ))
                        }),
                );
            }

            if self.favorites.session_only {
                let (color, notice) = if self.api.remote.is_some() {
                    (c.muted, "Pins and recent models stay in this window.")
                } else {
                    (
                        c.warning,
                        "Local storage unavailable. Pins and recent models stay in this window only.",
                    )
                };
                body = body.child(model_status("model-storage-notice", color, notice));
            }
            body = body.child(list);
        }

        // Reasoning effort controls (only offered efforts, never invented; hidden for Utility Off or unsupported ACP).
        let supported_efforts = eff_meta
            .map(|m| m.supported_reasoning_efforts.as_slice())
            .unwrap_or(&[]);
        let saved_effort = effective.and_then(|s| s.reasoning_effort.as_deref());
        let can_edit_effort = !busy
            && (eff_meta.is_some()
                || effective.is_some_and(|s| discovery.is_some_and(|d| d.supports_custom(s))));

        // Keep Default mounted (and focused) after clearing an unverified effort.
        let cleared = picker.draft.as_ref().is_some_and(|draft| {
            draft.reasoning_effort.is_none()
                && discovery.is_some_and(|d| picker.allows_unlisted_custom(draft, d))
        });
        if (!chat
            || picker.effort_only
            || saved_effort.is_some_and(|saved| !supported_efforts.iter().any(|e| e == saved)))
            && discovery.is_some()
            && eff_status.is_none_or(|s| s["status"] != "checking")
            && (!utility || (picker.draft.is_some() && utility_supported_provider))
            && (!supported_efforts.is_empty() || saved_effort.is_some() || cleared)
        {
            let default_caption = eff_meta
                .and_then(|m| m.default_reasoning_effort.as_deref())
                .map(|e| format!("Default ({})", format_effort(e, &effort_names)))
                .unwrap_or_else(|| "Default".into());
            let mut effort_row = h_flex().flex_wrap().gap_1p5();
            for effort in std::iter::once(None).chain(supported_efforts.iter().map(Some)) {
                let caption = effort
                    .map(|e| format_effort(e, &effort_names))
                    .unwrap_or_else(|| default_caption.clone());
                let value = effort.cloned();
                effort_row = effort_row.child(c.choice_button(
                    format!("model-effort-{value:?}"),
                    caption.clone(),
                    format!("Reasoning effort: {caption}"),
                    saved_effort == value.as_deref(),
                    !can_edit_effort,
                    cx.listener(move |view, _, w, cx| {
                        if let Some(p) = &mut view.picker {
                            p.select_effort(value.clone(), view.discovery.as_ref());
                            view.apply_chat_choice(w, cx);
                        }
                        cx.notify();
                    }),
                ));
            }
            if let Some(saved) = saved_effort
                && !supported_efforts.iter().any(|e| e == saved)
            {
                let reason = if eff_meta.is_none() {
                    "unverified"
                } else {
                    "not offered by this model"
                };
                effort_row = effort_row.child(note_line(
                    c.warning,
                    format!(
                        "Current: {} ({reason})",
                        format_effort(saved, &effort_names)
                    ),
                ));
            }
            let mut effort_block = v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.muted)
                        .child("Reasoning effort"),
                )
                .child(effort_row);
            if eff_meta.is_some_and(|m| m.reasoning_unverified) {
                effort_block = effort_block.child(note_line(
                    c.muted,
                    "Reasoning support for this provider is unverified.",
                ));
            }
            if picker.effort_only {
                return effort_block;
            }
            body = body.child(effort_block);
        }

        if picker.effort_only {
            return v_flex().child(model_status(
                "model-warning",
                c.warning,
                "Reasoning effort is no longer available for this model.",
            ));
        }
        let (controls, modes) = picker.controls(discovery);
        if !controls.is_empty() || !modes.is_empty() {
            body = body.child(self.more_options(
                picker,
                controls,
                modes,
                busy || self.catalog_failed || stale,
                cx,
            ));
        }

        if picker.draft != picker.original.stored
            && let Some(cleared) = cleared_hidden_note(picker.base(), picker.draft.as_ref())
        {
            body = body.child(note_line(c.warning, cleared));
        }

        body
    }

    pub(super) fn model_panel(
        &self,
        picker: &ModelPicker,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = ui::colors(cx);
        let busy = self.model_busy(picker.scope) || self.disconnected;
        let utility = picker.scope == PickerScope::Utility;
        let stale = utility
            && !self.model_saving()
            && self.utility_model.as_ref() != Some(&picker.original);
        let can_save = !busy && !stale && self.model_draft_ready(picker);
        let can_reset = !busy && picker.can_reset();
        let reset_label = match picker.scope {
            PickerScope::Chat if !picker.effort_only && picker.can_reset() => {
                Some("Use workspace default")
            }
            PickerScope::Workspace if !picker.repairing() => Some("Clear default"),
            _ => None,
        };

        let mut body = if picker.repairing() {
            let (title, note) = if utility {
                (
                    "Reset utility model?",
                    "The saved choice is invalid. Saving removes the entire utility model section and turns automatic titles off. Chat models stay unchanged.",
                )
            } else {
                (
                    "Reset workspace default?",
                    "The saved choice is invalid. Saving removes the entire workspace model section. Chats without an override will need a model. Existing overrides stay unchanged.",
                )
            };
            v_flex()
                .gap_2p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(model_status("model-summary", c.warning, note))
        } else {
            self.model_choices(picker, stale, cx)
        };
        if stale {
            body = body.child(model_status("model-stale", c.error, UTILITY_STALE_NOTE));
        }

        let chat = picker.scope == PickerScope::Chat;
        let actions = (!chat).then(|| {
            let draft_to_save = picker.draft.clone();
            let save_label = if picker.repairing() {
                if utility {
                    "Save utility model reset"
                } else {
                    "Save workspace default reset"
                }
            } else if !utility {
                "Save model"
            } else if picker.draft.is_none() {
                "Save utility model off"
            } else {
                "Save utility model"
            };
            h_flex()
                .gap_2()
                .child(c.action_button(
                    "model-cancel".into(),
                    if self.model_saving() {
                        "Close"
                    } else {
                        "Cancel"
                    },
                    if self.model_saving() {
                        "Close model picker while saving"
                    } else if utility {
                        "Cancel utility model changes"
                    } else {
                        "Cancel model changes"
                    },
                    false,
                    false,
                    cx.listener(|view, _, w, cx| view.cancel_models(w, cx)),
                ))
                .child(c.action_button(
                    "model-save".into(),
                    if self.model_saving() {
                        "Saving…"
                    } else if picker.repairing() {
                        "Save reset"
                    } else {
                        "Save"
                    },
                    save_label,
                    can_save,
                    !can_save,
                    cx.listener(move |view, _, window, cx| {
                        view.save_model(draft_to_save.clone(), window, cx)
                    }),
                ))
        });
        if actions.is_some() || reset_label.is_some() {
            body = body.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .justify_end()
                    .when_some(reset_label, |row, label| {
                        row.justify_between().child(c.action_button(
                            "model-reset".into(),
                            label,
                            label,
                            false,
                            !can_reset,
                            cx.listener(|view, _, window, cx| view.save_model(None, window, cx)),
                        ))
                    })
                    .children(actions),
            );
        }
        let card = div()
            .id("model-panel")
            .when(chat && !picker.effort_only, |panel| {
                // Moving focus out of search on pointer down can lose the release on Web.
                panel.capture_any_mouse_down(|_, w, _| w.prevent_default())
            })
            .key_context("ModelPicker")
            .track_focus(&self.picker_focus)
            .flex_shrink_0()
            .when(!chat, |el| {
                el.mx_6()
                    .mb_3()
                    .rounded_xl()
                    .bg(c.composer)
                    .border_1()
                    .border_color(c.border)
            })
            .p_4()
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                // GPUI Web maps the browser's default Enter line break back
                // to an extra press and release, including on key repeat.
                if event.keystroke.key == "enter" {
                    cx.stop_propagation();
                }
            }))
            .child(body);
        let panel = div()
            .relative()
            .min_h_0()
            .text_color(c.fg)
            .child(
                div()
                    .id("choose-settings")
                    .min_h_0()
                    .when(!chat, |el| el.size_full().py_4())
                    .overflow_y_scroll()
                    .track_scroll(&picker.scroll)
                    .child(card),
            )
            .vertical_scrollbar(&picker.scroll);
        if !chat {
            return panel.flex_1().bg(c.workspace).into_any_element();
        }
        // ponytail: Fixed offsets keep the trigger and scrollable controls reachable.
        // The card can overlap the composer with desktop dictation, long drafts,
        // attachments or short windows. Short windows can also hide a wrapped
        // header row or error banner behind the card.
        div()
            .absolute()
            .top(px(12.))
            .bottom(px(if window.viewport_size().height < px(590.) {
                78.
            } else if window.viewport_size().width < px(600.) {
                198.
            } else {
                166.
            }))
            .left_0()
            .right_0()
            .mx_auto()
            .max_w(px(840.))
            .px_4()
            .flex()
            .flex_col()
            .justify_end()
            .child(
                panel
                    .id("model-popover")
                    .w_full()
                    .max_w(px(if picker.effort_only { 360. } else { 480. }))
                    .when(picker.effort_only, |panel| panel.mx_auto())
                    .role(gpui::Role::Dialog)
                    .aria_label(if picker.effort_only {
                        "Reasoning effort"
                    } else {
                        "This chat’s model"
                    })
                    .tab_group()
                    .occlude()
                    .flex()
                    .flex_col()
                    .max_h(px(480.))
                    .rounded_xl()
                    .bg(c.composer)
                    .border_1()
                    .border_color(c.border)
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|view, _, w, cx| view.cancel_models(w, cx))),
            )
            .into_any_element()
    }
}

fn is_native_provider(provider: &str) -> bool {
    matches!(provider, "codex" | "claude-code")
}

fn is_eligible_model(scope: PickerScope, model: &Model) -> bool {
    crate::favorites::valid(&model.provider, &model.id)
        && (scope != PickerScope::Utility || is_native_provider(&model.provider))
}

fn available_models(scope: PickerScope, disc: &ModelDiscovery) -> impl Iterator<Item = &Model> {
    disc.models.iter().filter(move |m| {
        is_eligible_model(scope, m)
            && disc
                .providers
                .get(&m.provider)
                .is_some_and(|s| s["status"] == "available")
    })
}

fn provider_matches_query(provider: &str, label: &str, query: &str) -> bool {
    query.is_empty()
        || provider.to_lowercase().contains(query)
        || label.to_lowercase().contains(query)
}

fn model_matches_query(label: &str, model: &Model, query: &str) -> bool {
    provider_matches_query(&model.provider, label, query)
        || model.id.to_lowercase().contains(query)
        || model.display.to_lowercase().contains(query)
}

fn is_exact_listed_match(scope: PickerScope, disc: &ModelDiscovery, query: &str) -> bool {
    let lower = query.to_lowercase();
    available_models(scope, disc)
        .any(|m| m.id.to_lowercase() == lower || m.display.to_lowercase() == lower)
}

fn custom_candidates(
    scope: PickerScope,
    discovery: Option<&ModelDiscovery>,
    query: &str,
) -> Vec<(&'static str, String)> {
    let trimmed = query.trim();
    let Some(disc) = discovery.filter(|_| !trimmed.is_empty()) else {
        return Vec::new();
    };
    if is_exact_listed_match(scope, disc, trimmed) {
        return Vec::new();
    }
    ["codex", "claude-code"]
        .into_iter()
        .filter_map(|provider| {
            let probe = ModelSettings {
                provider: Some(provider.into()),
                model: Some(trimmed.to_owned()),
                ..Default::default()
            };
            disc.supports_custom(&probe)
                .then(|| (provider, trimmed.to_owned()))
        })
        .collect()
}

fn search_status(matched: usize, custom: usize) -> String {
    match matched {
        0 if custom > 0 => "No listed matches.".into(),
        0 => "No matching models.".into(),
        1 => "1 matching model".into(),
        n => format!("{n} matching models"),
    }
}

fn is_utility_default(provider: &str, model: &str) -> bool {
    UTILITY_DEFAULTS.contains(&(provider, model))
}

fn utility_default(discovery: Option<&ModelDiscovery>) -> ModelSettings {
    let Some(disc) = discovery else {
        return ModelSettings::default();
    };
    for (provider, model) in UTILITY_DEFAULTS {
        if disc
            .providers
            .get(provider)
            .is_some_and(|s| s["status"] == "available")
        {
            return ModelSettings {
                provider: Some(provider.into()),
                model: Some(model.into()),
                ..Default::default()
            };
        }
    }
    ModelSettings::default()
}

fn canonical_provider(provider: &str) -> String {
    match HarnessIdentity::parse(provider) {
        Ok(Some(identity)) => identity.selector(),
        _ => provider.trim().to_ascii_lowercase(),
    }
}

fn stored_model(settings: Option<&ModelSettings>) -> Option<&str> {
    settings?
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty() && !is_acp_harness_default_model(m))
}

fn provider_status<'a>(discovery: Option<&'a ModelDiscovery>, provider: &str) -> Option<&'a Value> {
    let disc = discovery?;
    disc.providers
        .get(provider)
        .or_else(|| disc.providers.get(&canonical_provider(provider)))
}

fn provider_label(discovery: Option<&ModelDiscovery>, provider: &str) -> String {
    provider_status(discovery, provider)
        .and_then(|s| s["label"].as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(provider)
        .to_owned()
}

fn matches_settings(settings: Option<&ModelSettings>, provider: &str, model_id: &str) -> bool {
    settings
        .and_then(|s| s.provider.as_deref())
        .is_some_and(|p| canonical_provider(p) == provider)
        && stored_model(settings).unwrap_or("") == model_id
}

fn effort_display_names(status: Option<&Value>) -> HashMap<String, String> {
    status
        .and_then(|s| s["config_options"].as_array())
        .and_then(|opts| {
            opts.iter()
                .find(|o| o["category"] == "thought_level" && o["type"] == "select")
        })
        .into_iter()
        .flat_map(select_values)
        .map(|(id, name, _)| (id.to_owned(), name.to_owned()))
        .collect()
}

fn format_effort(effort: &str, names: &HashMap<String, String>) -> String {
    if let Some(name) = names.get(effort) {
        return name.clone();
    }
    if effort.eq_ignore_ascii_case("xhigh") {
        return "XHigh".into();
    }
    let mut chars = effort.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn summarize_selection(
    picker: &ModelPicker,
    discovery: Option<&ModelDiscovery>,
    meta: Option<&Model>,
    effort_names: &HashMap<String, String>,
) -> String {
    if picker.scope == PickerScope::Utility && picker.draft.is_none() {
        return "Utility model · Off".into();
    }
    let prefix = match picker.scope {
        PickerScope::Workspace => "Workspace default",
        PickerScope::Utility => "Utility model · On",
        PickerScope::Chat if picker.is_inheriting() => "Inheriting workspace default",
        PickerScope::Chat => "Explicit for this chat",
    };
    let Some(eff) = picker.effective() else {
        return format!("{prefix}: none selected");
    };
    let Some(provider) = eff.provider.as_deref() else {
        return if picker.scope == PickerScope::Utility {
            format!("{prefix} · none selected")
        } else {
            format!("{prefix}: none selected")
        };
    };
    let prov_label = provider_label(discovery, provider);
    let model_name = meta
        .map(|m| m.display.as_str())
        .or_else(|| stored_model(Some(eff)))
        .unwrap_or(if HarnessIdentity::is_acp(provider) {
            "Harness default"
        } else {
            "No model selected"
        });
    let eff_effort = eff
        .reasoning_effort
        .as_deref()
        .or_else(|| meta.and_then(|m| m.default_reasoning_effort.as_deref()));
    let sep = if picker.scope == PickerScope::Utility {
        " · "
    } else {
        ": "
    };
    match eff_effort {
        Some(e) => format!(
            "{prefix}{sep}{prov_label} · {model_name} · {}",
            format_effort(e, effort_names)
        ),
        None => format!("{prefix}{sep}{prov_label} · {model_name}"),
    }
}

fn selection_warning(
    picker: &ModelPicker,
    discovery: Option<&ModelDiscovery>,
    meta: Option<&Model>,
) -> Option<String> {
    let eff = picker.effective()?;
    if picker.custom && meta.is_none() && discovery?.supports_custom(eff) {
        return Some("This custom model is unlisted. It may not work.".into());
    }
    if picker.scope == PickerScope::Utility {
        let Some(provider) = eff.provider.as_deref() else {
            if utility_default(discovery).provider.is_some() {
                return Some("Choose a model, or turn Off and On for a suggestion.".into());
            }
            let checking = discovery.is_some_and(|d| {
                UTILITY_DEFAULTS.iter().any(|(p, _)| {
                    provider_status(Some(d), p).and_then(|s| s["status"].as_str())
                        == Some("checking")
                })
            });
            return Some(if checking {
                "Codex or Claude Code is still being checked.".into()
            } else {
                "Neither Codex nor Claude Code is available. Turn Utility model off or refresh after signing in.".into()
            });
        };
        if !is_native_provider(provider) {
            return Some(if canonical_provider(provider).starts_with("acp:") {
                "ACP harnesses are not supported for the utility model. Choose Codex or Claude Code, or turn Utility model off.".into()
            } else {
                "Utility model supports Codex or Claude Code only. Choose an available model or turn Utility model off.".into()
            });
        }
        let label = provider_label(discovery, provider);
        let state = provider_status(discovery, provider).and_then(|s| s["status"].as_str());
        return match state {
            Some("checking") => Some(format!("{label} is still being checked.")),
            Some("available") if meta.is_none() => Some(match stored_model(Some(eff)) {
                Some(id)
                    if is_utility_default(provider, id)
                        && picker.draft != picker.original.stored
                        && !picker.custom =>
                {
                    format!(
                        "Default suggestion “{id}” is missing from {label}’s list. It may not work."
                    )
                }
                Some(id) => {
                    format!("Saved model “{id}” is missing from {label}’s list. It may not work.")
                }
                None => format!("Choose a model for {label} before saving."),
            }),
            Some("available") => None,
            _ if discovery.is_some() => Some(format!(
                "{label} is unavailable. Choose an available model or turn Utility model off."
            )),
            _ => None,
        };
    }
    let provider = eff.provider.as_deref()?;
    let label = provider_label(discovery, provider);
    let state = provider_status(discovery, provider).and_then(|s| s["status"].as_str());
    match state {
        Some("unavailable") => Some(format!(
            "{label} is unavailable. Pick an available model or reset this selection."
        )),
        Some("checking") => Some(format!("{label} is still being checked.")),
        _ if discovery.is_some() && meta.is_none() => Some(match stored_model(Some(eff)) {
            Some(id) if discovery?.supports_custom(eff) => {
                format!("Saved model “{id}” is unlisted for {label}. It may not work.")
            }
            Some(id) => format!("Model “{id}” is unavailable. Choose another or reset."),
            None => "Choose a model for this provider before saving.".into(),
        }),
        _ => None,
    }
}

fn cleared_hidden_note(
    before: Option<&ModelSettings>,
    after: Option<&ModelSettings>,
) -> Option<String> {
    let before = before?;
    let mut cleared = Vec::new();
    if let Some(summary) = before.reasoning_summary.as_deref()
        && after.is_none_or(|s| s.reasoning_summary.is_none())
    {
        cleared.push(format!("summary ({summary})"));
    }
    if let Some(tier) = OptionKey::Tier.value(before)
        && after.is_none_or(|s| OptionKey::Tier.value(s).is_none())
    {
        cleared.push(format!("service tier ({tier})"));
    }
    let removed: Vec<_> = before
        .session_config
        .keys()
        .filter(|k| {
            after.is_none_or(|s| {
                s.provider.as_deref().map(canonical_provider)
                    != before.provider.as_deref().map(canonical_provider)
                    || !s.session_config.contains_key(*k)
            })
        })
        .map(String::as_str)
        .collect();
    if !removed.is_empty() {
        cleared.push(format!("ACP session controls ({})", removed.join(", ")));
    }
    (!cleared.is_empty()).then(|| format!("Saving will remove {}.", cleared.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn sample_discovery() -> ModelDiscovery {
        let m = |provider: &str, id: &str, display: &str| Model {
            provider: provider.into(),
            id: id.into(),
            display: display.into(),
            ..Default::default()
        };
        ModelDiscovery {
            models: vec![
                Model {
                    supported_reasoning_efforts: vec!["low".into(), "high".into(), "xhigh".into()],
                    supported_reasoning_summaries: vec!["concise".into(), "detailed".into()],
                    supported_service_tiers: vec!["fast".into()],
                    default_reasoning_effort: Some("high".into()),
                    ..m("codex", "gpt-5", "GPT-5")
                },
                Model {
                    supported_reasoning_efforts: vec!["low".into()],
                    ..m("codex", "gpt-5-mini", "GPT-5 Mini")
                },
                m("claude-code", "claude-sonnet", "Claude Sonnet"),
                Model {
                    supported_reasoning_efforts: vec!["deep".into()],
                    ..m("acp:plain", "", "Harness default")
                },
                m("acp:choosy", "alpha", "Alpha"),
            ],
            providers: HashMap::from([
                (
                    "codex".into(),
                    json!({"status": "available", "label": "Codex"}),
                ),
                (
                    "claude-code".into(),
                    json!({"status": "available", "label": "Claude Code"}),
                ),
                (
                    "acp:plain".into(),
                    json!({
                        "status": "available",
                        "label": "Plain ACP",
                        "config_options": [{
                            "id": "thought",
                            "type": "select",
                            "category": "thought_level",
                            "options": [{"value": "deep", "name": "Deep Think"}]
                        }]
                    }),
                ),
                (
                    "acp:choosy".into(),
                    json!({"status": "available", "label": "Choosy ACP"}),
                ),
                (
                    "acp:offline".into(),
                    json!({"status": "unavailable", "label": "Offline ACP", "error": "/private/path missing"}),
                ),
                (
                    "acp:slow".into(),
                    json!({"status": "checking", "label": "Slow ACP"}),
                ),
            ]),
        }
    }

    fn view_of(
        stored: Option<ModelSettings>,
        effective: Option<ModelSettings>,
        source: &str,
    ) -> ModelSettingsView {
        ModelSettingsView {
            revision: "rev-1".into(),
            stored,
            effective,
            validation_errors: Vec::new(),
            source: source.into(),
        }
    }

    #[gpui::test]
    fn only_current_list_actions_change_local_history(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.add_empty_window().update(|w, cx| {
            let app = cx.new(|cx| Spark::new(Api::offline(), w, cx));
            app.update(cx, |v, cx| {
                let scope = PickerScope::Workspace;
                v.disconnected = false;
                v.discovery = Some(sample_discovery());
                let settings = view_of(None, None, "workspace");
                v.picker = Some(ModelPicker::new(scope, &settings));
                v.choose_listed(scope, "acp:plain", "", Some(true), w, cx);
                assert!(v.favorites.session_only);
                assert_eq!(v.favorites.pinned, [("acp:plain".into(), String::new())]);
                assert!(v.favorites.recent.is_empty());
                assert!(v.picker.as_ref().unwrap().draft.is_none());

                // A refresh cannot eat an explicit selection from the current list.
                v.model_list = Some(Task::ready(()));
                v.choose_listed(scope, "codex", "gpt-5", None, w, cx);
                assert_eq!(
                    stored_model(v.picker.as_ref().unwrap().effective()),
                    Some("gpt-5")
                );
                assert!(v.saving_workspace_model.is_none());
                v.close_models(cx);
                let mut utility = ModelPicker::new(PickerScope::Utility, &settings);
                utility.draft = Some(ModelSettings::default());
                v.picker = Some(utility);
                v.discovery = Some(sample_discovery());
                v.choose_listed(PickerScope::Utility, "codex", "gpt-5", None, w, cx);
                assert!(v.saving_workspace_model.is_none());
                assert_eq!(
                    stored_model(v.picker.as_ref().unwrap().effective()),
                    Some("gpt-5")
                );
                v.picker.as_mut().unwrap().draft = Some(ModelSettings::default());
                let mut disc = sample_discovery();
                disc.providers.get_mut("codex").unwrap()["status"] = json!("checking");
                v.discovery = Some(disc);
                for (s, p, id) in [
                    (scope, "claude-code", "claude-sonnet"),
                    (PickerScope::Utility, "acp:plain", ""),
                    (PickerScope::Utility, "codex", "gpt-5-mini"),
                    (PickerScope::Utility, "claude-code", "custom"),
                ] {
                    v.choose_listed(s, p, id, None, w, cx);
                    v.choose_listed(s, p, id, Some(false), w, cx);
                }
                assert_eq!(v.favorites.recent, [("codex".into(), "gpt-5".into())]);
                assert_eq!(v.favorites.pinned.len(), 1);
                assert_eq!(
                    v.picker.as_ref().unwrap().draft,
                    Some(ModelSettings::default())
                );
            });
        });
    }

    #[test]
    fn picker_options_pin_inheritance_and_check_new_choices_against_latest_discovery() {
        let mut disc = sample_discovery();
        let saved = ModelSettings {
            provider: Some("codex".into()),
            model: Some("gpt-5".into()),
            reasoning_effort: Some("low".into()),
            service_tier: Some("standard".into()),
            ..Default::default()
        };
        let mut picker = ModelPicker::new(
            PickerScope::Chat,
            &view_of(None, Some(saved.clone()), "workspace"),
        );
        assert!(picker.controls(Some(&disc)).0[1].selected.is_none());
        picker.set_option(&OptionKey::Summary, Some("unlisted"), Some(&disc));
        assert!(picker.is_inheriting());
        picker.set_option(&OptionKey::Summary, Some("detailed"), Some(&disc));
        assert_eq!(
            picker.draft,
            Some(ModelSettings {
                reasoning_summary: Some("detailed".into()),
                ..saved.clone()
            })
        );
        picker.set_option(&OptionKey::Tier, Some("fast"), Some(&disc));
        assert!(picker.can_save(Some(&disc)));
        disc.models[0].supported_service_tiers.clear();
        assert!(!picker.can_save(Some(&disc)));
        picker.set_option(&OptionKey::Tier, None, Some(&disc));
        assert!(picker.can_save(Some(&disc)));
        picker.set_option(&OptionKey::Summary, None, Some(&disc));
        assert_eq!(
            picker.draft,
            Some(ModelSettings {
                service_tier: None,
                ..saved
            })
        );
    }

    #[test]
    fn pending_discovery_does_not_offer_to_clear_saved_options() {
        let mut disc = sample_discovery();
        let saved = ModelSettings {
            provider: Some("acp:slow".into()),
            session_config: BTreeMap::from([("detail".into(), "Full.V2".into())]),
            ..Default::default()
        };
        let mut picker = ModelPicker::new(
            PickerScope::Workspace,
            &view_of(Some(saved.clone()), None, "workspace"),
        );
        let key = OptionKey::Session("detail".into());
        disc.providers.get_mut("acp:slow").unwrap()["config_options"] = json!([]);
        for pending in [None, Some(&disc)] {
            assert!(picker.controls(pending).0.is_empty());
            picker.set_option(&key, None, pending);
            assert_eq!(picker.draft.as_ref(), Some(&saved));
        }
        // After the check, a genuinely missing option can be cleared.
        disc.providers.get_mut("acp:slow").unwrap()["status"] = json!("available");
        picker.set_option(&key, None, Some(&disc));
        assert!(picker.draft.unwrap().session_config.is_empty());
    }

    #[test]
    fn unlisted_utility_can_clear_saved_options_without_inventing_new_ones() {
        let disc = sample_discovery();
        let custom = ModelSettings {
            provider: Some("codex".into()),
            model: Some("Cedar".into()),
            reasoning_summary: Some("concise".into()),
            service_tier: Some("fast".into()),
            ..Default::default()
        };
        let mut p = ModelPicker::new(
            PickerScope::Utility,
            &view_of(Some(custom.clone()), None, "workspace"),
        );
        assert!(
            p.controls(Some(&disc))
                .0
                .iter()
                .all(|c| c.choices.is_empty())
        );
        p.set_option(&OptionKey::Summary, Some("detailed"), Some(&disc));
        assert_eq!(p.draft, Some(custom.clone()));
        p.set_option(&OptionKey::Summary, None, Some(&disc));
        assert!(p.can_save(Some(&disc)));
        assert_eq!(
            p.draft,
            Some(ModelSettings {
                reasoning_summary: None,
                ..custom
            })
        );
        p.set_utility_enabled(false, Some(&disc));
        assert!(p.controls(Some(&disc)).0.is_empty());
    }

    #[test]
    fn acp_options_use_exact_ids_preserve_other_keys_and_do_not_remap_selectors() {
        let mut disc = sample_discovery();
        let status = &mut disc.providers.get_mut("acp:plain").unwrap()["config_options"];
        *status = json!([
            {"type":"select","id":"main","category":"model","options":[{"value":"a"}]},
            {"type":"select","id":"thought","category":"thought_level","options":[{"value":"deep"}]},
            {"type":"boolean","id":"flag"},
            {"type":"select","id":"Path/ID","options":[
                {"group":"West","options":[{"name":"Ridge","value":"West/Trail"}]},
                {"name":"East","options":[{"name":"Ridge","value":"East/Trail"}]}
            ]},
            {"type":"select","id":"extra","category":"model","options":[{"value":"Map"}]}
        ]);
        let original = ModelSettings {
            provider: Some("acp:plain".into()),
            reasoning_effort: Some("deep".into()),
            session_config: BTreeMap::from([("Old".into(), "MiX".into())]),
            ..Default::default()
        };
        let mut p = ModelPicker::new(
            PickerScope::Workspace,
            &view_of(Some(original.clone()), None, "workspace"),
        );
        let (options, _) = p.controls(Some(&disc));
        assert_eq!(options.len(), 3);
        assert_eq!(
            options[0].choices[1],
            ("East/Trail".into(), "East · Ridge (East/Trail)".into())
        );
        assert_eq!(options[1].key, OptionKey::Session("extra".into()));
        let route = &options[0].key;
        p.set_option(route, Some("east/trail"), Some(&disc));
        assert_eq!(p.draft, Some(original.clone()));
        p.set_option(route, Some("East/Trail"), Some(&disc));
        assert!(p.can_save(Some(&disc)));
        assert!(cleared_hidden_note(p.base(), p.effective()).is_none());
        let updated = p.draft.as_ref().unwrap();
        assert_eq!(updated.session_config["Old"], "MiX");
        assert_eq!(updated.session_config["Path/ID"], "East/Trail");
        assert_eq!(updated.reasoning_effort, original.reasoning_effort);
        assert!(updated.model.is_none());
        disc.providers.insert(
            "acp:plain".into(),
            json!({"status":"available","modes":{"availableModes":[{"name":"Travel"}]}}),
        );
        assert_eq!(p.controls(Some(&disc)).1, ["Travel"]);
        assert!(!p.can_save(Some(&disc)));
        p.set_option(route, None, Some(&disc));
        p.set_option(&options[2].key, None, Some(&disc));
        assert!(p.can_save(Some(&disc)));
        assert!(p.draft.unwrap().session_config.is_empty());
    }

    #[test]
    fn named_choices_require_one_available_match_and_explicit_review_of_losses() {
        let mut disc = sample_discovery();
        let empty = view_of(None, None, "workspace");
        let pick = |query| {
            disc.command(&empty, "/model", query)
                .unwrap()
                .model
                .unwrap()
        };
        assert_eq!(pick("gPt-5"), "gpt-5");
        assert_eq!(pick("5 MiNi"), "gpt-5-mini");
        assert_eq!(pick("claude-CODE/CLAUDE-sonnet"), "claude-sonnet");
        assert_eq!(pick("Claude Code/Claude Sonnet"), "claude-sonnet");
        assert!(disc.command(&empty, "/model", "gpt").is_err());
        assert!(disc.command(&empty, "/effort", "high").is_err());
        let inherited = view_of(
            None,
            Some(ModelSettings {
                provider: Some("codex".into()),
                model: Some("gpt-5".into()),
                service_tier: Some("fast".into()),
                ..Default::default()
            }),
            "workspace",
        );
        assert!(disc.command(&inherited, "/model", "mini").is_err());
        let choice = disc.command(&inherited, "/effort", "HIGH").unwrap();
        assert_eq!(choice.service_tier.as_deref(), Some("fast"));
        assert_eq!(choice.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(choice.model.as_deref(), Some("gpt-5"));
        assert!(!inherited.confirms(&choice));
        disc.providers.get_mut("codex").unwrap()["status"] = json!("unavailable");
        assert!(disc.command(&empty, "/model", "gpt-5").is_err());
    }

    #[test]
    fn effort_uses_advertised_names_and_pins_the_harness_default() {
        let disc = sample_discovery();
        let empty = view_of(None, None, "workspace");
        let base = disc
            .command(&empty, "/model", "Plain ACP/Harness default")
            .unwrap();
        let inherited = view_of(None, Some(base.clone()), "workspace");
        let deep = disc.command(&inherited, "/effort", "dEeP tHiNk").unwrap();
        assert_eq!(deep.reasoning_effort.as_deref(), Some("deep"));
        assert!(disc.command(&inherited, "/effort", "high").is_err());
        let saved = view_of(Some(deep.clone()), Some(deep.clone()), "conversation");
        assert!(saved.confirms(&deep));
        assert_eq!(disc.command(&saved, "/effort", "DEFAULT").unwrap(), base);
    }

    #[test]
    fn distinguishes_inheritance_pins_effort_and_warns_when_clearing_hidden_options() {
        let disc = sample_discovery();
        let ws_default = ModelSettings {
            provider: Some("codex".into()),
            model: Some("gpt-5".into()),
            reasoning_effort: Some("high".into()),
            reasoning_summary: Some("detailed".into()),
            service_tier: Some("fast".into()),
            session_config: BTreeMap::new(),
        };
        let mut picker = ModelPicker::new(
            PickerScope::Chat,
            &view_of(None, Some(ws_default), "workspace"),
        );
        assert!(picker.is_inheriting());
        assert!(!picker.can_save(Some(&disc)));
        assert!(!picker.can_reset());

        // Editing effort while inheriting pins the inherited model and preserves secondary controls.
        picker.select_effort(Some("xhigh".into()), Some(&disc));
        assert!(!picker.is_inheriting());
        assert!(picker.can_save(Some(&disc)));
        assert!(cleared_hidden_note(picker.base(), picker.draft.as_ref()).is_none());
        assert_eq!(
            picker.draft.as_ref().unwrap().model.as_deref(),
            Some("gpt-5")
        );
        assert_eq!(
            picker.draft.as_ref().unwrap().reasoning_effort.as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            picker.draft.as_ref().unwrap().reasoning_summary.as_deref(),
            Some("detailed")
        );

        // Switching to a model that does not support `xhigh`, `detailed`, or `fast` clears them and warns explicitly.
        picker.select_model("codex", "gpt-5-mini", Some(&disc));
        let draft = picker.draft.as_ref().unwrap();
        assert_eq!(draft.model.as_deref(), Some("gpt-5-mini"));
        assert_eq!(draft.reasoning_effort, None);
        assert_eq!(draft.reasoning_summary, None);
        assert_eq!(draft.service_tier, None);
        let note = cleared_hidden_note(picker.base(), picker.draft.as_ref()).unwrap();
        assert!(note.contains("summary (detailed)") && note.contains("service tier (fast)"));

        // Compatible effort carries over; switching provider clears unsupported effort.
        picker.select_effort(Some("low".into()), Some(&disc));
        picker.select_model("codex", "gpt-5", Some(&disc));
        assert_eq!(
            picker.draft.as_ref().unwrap().reasoning_effort.as_deref(),
            Some("low")
        );
        picker.select_model("claude-code", "claude-sonnet", Some(&disc));
        assert_eq!(picker.draft.as_ref().unwrap().reasoning_effort, None);
    }

    #[test]
    fn handles_acp_harness_default_session_config_and_effort_names() {
        let disc = sample_discovery();
        let acp_saved = ModelSettings {
            provider: Some("ACP:plain".into()),
            model: Some("Harness Default".into()),
            session_config: BTreeMap::from([("mode".into(), "plan".into())]),
            ..Default::default()
        };
        assert!(matches_settings(Some(&acp_saved), "acp:plain", ""));
        assert!(disc.find(&acp_saved).is_some());
        assert!(
            disc.find(&ModelSettings {
                provider: Some("acp:choosy".into()),
                ..Default::default()
            })
            .is_none()
        );
        assert!(
            disc.find(&ModelSettings {
                provider: Some("acp:slow".into()),
                ..Default::default()
            })
            .is_none()
        );

        let mut picker = ModelPicker::new(
            PickerScope::Workspace,
            &view_of(Some(acp_saved.clone()), Some(acp_saved), "workspace"),
        );
        assert_eq!(
            picker.controls(Some(&disc)).0[0].selected.as_deref(),
            Some("plan")
        );
        picker.select_effort(Some("deep".into()), Some(&disc));
        assert!(picker.can_save(Some(&disc)));
        assert_eq!(
            picker.draft.as_ref().unwrap().provider.as_deref(),
            Some("acp:plain")
        );
        assert_eq!(picker.draft.as_ref().unwrap().model, None);
        assert_eq!(
            picker
                .draft
                .as_ref()
                .unwrap()
                .session_config
                .get("mode")
                .map(String::as_str),
            Some("plan")
        );
        // Unsupported reasoning effort blocks Save.
        picker.select_effort(Some("unsupported-effort".into()), Some(&disc));
        assert!(!picker.can_save(Some(&disc)));

        let names = effort_display_names(provider_status(Some(&disc), "acp:plain"));
        assert_eq!(format_effort("deep", &names), "Deep Think");
        assert_eq!(format_effort("xhigh", &names), "XHigh");

        // Switching away from ACP clears `session_config` and reports the pending removal clearly.
        picker.select_model("codex", "gpt-5", Some(&disc));
        assert!(picker.draft.as_ref().unwrap().session_config.is_empty());
        assert!(picker.can_save(Some(&disc)));
        assert!(
            cleared_hidden_note(picker.base(), picker.draft.as_ref())
                .unwrap()
                .contains("ACP session controls (mode)")
        );
    }

    #[test]
    fn unavailable_checking_and_stale_choices_block_save_without_rewriting_and_allow_reset() {
        let disc = sample_discovery();
        for (choice, expect_word) in [
            (
                ModelSettings {
                    provider: Some("acp:offline".into()),
                    model: Some("stale".into()),
                    ..Default::default()
                },
                "unavailable",
            ),
            (
                ModelSettings {
                    provider: Some("acp:slow".into()),
                    model: Some("any".into()),
                    ..Default::default()
                },
                "checked",
            ),
            (
                ModelSettings {
                    provider: Some("codex".into()),
                    model: Some("removed-model".into()),
                    ..Default::default()
                },
                "unlisted",
            ),
        ] {
            let mut picker = ModelPicker::new(
                PickerScope::Chat,
                &view_of(Some(choice.clone()), Some(choice.clone()), "conversation"),
            );
            assert_eq!(picker.draft.as_ref(), Some(&choice));
            assert!(!picker.can_save(Some(&disc)));
            assert!(picker.can_reset());
            let warn = selection_warning(&picker, Some(&disc), disc.find(&choice)).unwrap();
            assert!(warn.contains(expect_word), "{warn}");
            assert!(!warn.contains("/private/path"));
            // Even after changing effort, a stale/unavailable/checking choice cannot be saved.
            picker.select_effort(Some("low".into()), Some(&disc));
            assert!(!picker.can_save(Some(&disc)));
        }
    }

    #[test]
    fn utility_starts_off_never_inherits_and_uses_shipping_defaults_when_enabled() {
        let mut disc = sample_discovery();
        disc.providers
            .insert("acp:codex".into(), json!({"status":"available"}));
        let mut picker = ModelPicker::new(
            PickerScope::Utility,
            &view_of(None, Some(ModelSettings::default()), "workspace"),
        );
        assert!(!picker.is_inheriting() && !picker.can_reset());
        assert_eq!(picker.effective(), None);
        assert!(!picker.can_save(Some(&disc)));

        for (provider, model) in [
            ("codex", "gpt-5.6-luna"),
            ("claude-code", "claude-sonnet-5-5"),
        ] {
            picker.set_utility_enabled(true, Some(&disc));
            let draft = picker.draft.as_ref().unwrap();
            assert_eq!(draft.provider.as_deref(), Some(provider));
            assert_eq!(draft.model.as_deref(), Some(model));
            assert!(picker.can_save(Some(&disc)));
            let warning = |p: &ModelPicker| selection_warning(p, Some(&disc), None).unwrap();
            assert!(warning(&picker).contains("Default suggestion"));
            let reopened = ModelPicker::new(
                PickerScope::Utility,
                &view_of(picker.draft.clone(), None, "workspace"),
            );
            assert!(warning(&reopened).contains("Saved model"));
            assert!(!reopened.can_save(Some(&disc)));
            disc.providers.get_mut(provider).unwrap()["status"] = json!("unavailable");
            picker.set_utility_enabled(false, Some(&disc));
        }
        picker.set_utility_enabled(true, Some(&disc));
        assert!(!picker.can_save(Some(&disc)));
        assert!(
            selection_warning(&picker, Some(&disc), None)
                .unwrap()
                .contains("Neither Codex")
        );
        disc.providers.get_mut("codex").unwrap()["status"] = json!("available");
        assert!(
            selection_warning(&picker, Some(&disc), None)
                .unwrap()
                .contains("Choose a model")
        );
        assert!(!picker.can_save(Some(&disc)));
    }

    #[test]
    fn utility_rejects_acp_and_blank_native_models_and_allows_off_or_replacement() {
        let mut disc = sample_discovery();
        disc.providers.insert(
            "acp:codex".into(),
            json!({"status": "available", "label": "ACP Codex"}),
        );
        disc.models.push(Model {
            provider: "acp:codex".into(),
            id: "alpha".into(),
            display: "Alpha".into(),
            supported_reasoning_efforts: vec!["deep".into()],
            ..Default::default()
        });
        // Real discovery can include a blank native Claude row that the adapter rejects.
        disc.models.push(Model {
            provider: "claude-code".into(),
            id: String::new(),
            display: "Default".into(),
            ..Default::default()
        });
        for scope in [
            PickerScope::Chat,
            PickerScope::Workspace,
            PickerScope::Utility,
        ] {
            assert!(!is_eligible_model(scope, disc.models.last().unwrap()));
        }
        assert!(!disc.supports(&ModelSettings {
            provider: Some("claude-code".into()),
            ..Default::default()
        }));

        let acp_saved = ModelSettings {
            provider: Some("acp:codex".into()),
            model: Some("alpha".into()),
            reasoning_effort: Some("deep".into()),
            session_config: BTreeMap::from([("mode".into(), "plan".into())]),
            ..Default::default()
        };
        let mut picker = ModelPicker::new(
            PickerScope::Utility,
            &view_of(Some(acp_saved.clone()), None, "workspace"),
        );
        assert!(!picker.can_save(Some(&disc)));
        assert!(
            selection_warning(&picker, Some(&disc), None)
                .unwrap()
                .contains("ACP harnesses are not supported")
        );
        // No effort edits or ACP/blank model selections are permitted for Utility.
        picker.select_effort(None, Some(&disc));
        assert_eq!(picker.draft.as_ref(), Some(&acp_saved));
        picker.select_model("acp:codex", "alpha", Some(&disc));
        assert_eq!(picker.draft.as_ref(), Some(&acp_saved));
        picker.select_model("claude-code", "", Some(&disc));
        assert_eq!(picker.draft.as_ref(), Some(&acp_saved));

        // Toggling Off warns about hidden ACP session controls and can be saved even without discovery.
        picker.set_utility_enabled(false, Some(&disc));
        assert!(picker.can_save(None));
        assert!(
            cleared_hidden_note(picker.base(), picker.draft.as_ref())
                .unwrap()
                .contains("ACP session controls (mode)")
        );

        // Replacing with a valid native model clears ACP session controls and can be saved.
        picker.select_model("codex", "gpt-5", Some(&disc));
        assert!(picker.can_save(Some(&disc)));
        assert!(picker.draft.as_ref().unwrap().session_config.is_empty());
        assert!(
            cleared_hidden_note(picker.base(), picker.draft.as_ref())
                .unwrap()
                .contains("ACP session controls (mode)")
        );

        // A blank native model in draft cannot be saved even if discovery lists `id == ""`.
        picker.draft = Some(ModelSettings {
            provider: Some("claude-code".into()),
            model: None,
            ..Default::default()
        });
        assert!(!picker.can_save(Some(&disc)));
    }

    #[test]
    fn utility_preserves_custom_and_hidden_options_and_warns_including_off_then_on() {
        let disc = sample_discovery();
        let custom = ModelSettings {
            provider: Some("codex".into()),
            model: Some("custom-unlisted".into()),
            ..Default::default()
        };
        let mut custom_picker = ModelPicker::new(
            PickerScope::Utility,
            &view_of(Some(custom.clone()), None, "workspace"),
        );
        assert_eq!(custom_picker.draft.as_ref(), Some(&custom));
        assert!(!custom_picker.can_save(Some(&disc)));
        assert!(
            selection_warning(&custom_picker, Some(&disc), None)
                .unwrap()
                .contains("Saved model “custom-unlisted”")
        );
        custom_picker.set_utility_enabled(false, Some(&disc));
        assert!(custom_picker.can_save(Some(&disc)));

        // Saved native model with hidden summary and service tier.
        let saved = ModelSettings {
            provider: Some("codex".into()),
            model: Some("gpt-5".into()),
            reasoning_effort: Some("high".into()),
            reasoning_summary: Some("detailed".into()),
            service_tier: Some("fast".into()),
            session_config: BTreeMap::new(),
        };
        let mut picker = ModelPicker::new(
            PickerScope::Utility,
            &view_of(Some(saved), None, "workspace"),
        );
        // Editing effort preserves hidden fields with no removal warning.
        picker.select_effort(Some("low".into()), Some(&disc));
        assert!(picker.can_save(Some(&disc)));
        assert!(cleared_hidden_note(picker.base(), picker.draft.as_ref()).is_none());

        // Switching to a model without those options clears them and warns.
        picker.select_model("codex", "gpt-5-mini", Some(&disc));
        let warn = cleared_hidden_note(picker.base(), picker.draft.as_ref()).unwrap();
        assert!(warn.contains("summary (detailed)") && warn.contains("service tier (fast)"));

        // Toggling Off warns and allows saving Off.
        picker.set_utility_enabled(false, Some(&disc));
        assert!(picker.can_save(Some(&disc)));
        let off_warn = cleared_hidden_note(picker.base(), picker.draft.as_ref()).unwrap();
        assert!(
            off_warn.contains("summary (detailed)") && off_warn.contains("service tier (fast)")
        );

        // Toggling Off then On still warns against the saved hidden options.
        picker.set_utility_enabled(true, Some(&disc));
        assert!(picker.can_save(Some(&disc)));
        let on_warn = cleared_hidden_note(picker.base(), picker.draft.as_ref()).unwrap();
        assert!(on_warn.contains("summary (detailed)") && on_warn.contains("service tier (fast)"));
    }

    #[test]
    fn search_filters_across_fields_and_offers_native_only_custom_candidates() {
        let mut disc = sample_discovery();
        disc.providers.insert(
            "acp:codex".into(),
            json!({"status": "available", "label": "ACP Codex"}),
        );
        let matches = |query: &str| -> Vec<&str> {
            disc.models
                .iter()
                .filter(|m| {
                    model_matches_query(
                        &provider_label(Some(&disc), &m.provider),
                        m,
                        &query.to_lowercase(),
                    )
                })
                .map(|m| m.id.as_str())
                .collect()
        };
        assert_eq!(matches("5-MINI"), vec!["gpt-5-mini"]);
        assert_eq!(matches("claude sonnet"), vec!["claude-sonnet"]);
        assert_eq!(matches("acp:plain"), vec![""]);
        assert_eq!(matches("Plain ACP"), vec![""]);

        // Empty, exact listed ID/display (case-insensitive), and ACP marker suppress custom buttons.
        for suppressed in ["", "   ", "GPT-5", "claude sonnet", "Harness Default"] {
            assert!(
                custom_candidates(PickerScope::Chat, Some(&disc), suppressed).is_empty(),
                "{suppressed:?}"
            );
        }

        // Mixed-case Unicode and internal spaces preserve exact trimmed spelling on available native providers only.
        for custom_id in [
            "  Café/Elm.v2  ",
            "Maple Peak",
            "Pine/北",
            "River View [1m]",
        ] {
            let expected = custom_id.trim().to_owned();
            assert_eq!(
                custom_candidates(PickerScope::Chat, Some(&disc), custom_id),
                vec![("codex", expected.clone()), ("claude-code", expected)]
            );
        }

        // `Alpha` is listed on `acp:choosy` (suppressed in Chat, not in Utility where ACP is ineligible).
        assert!(custom_candidates(PickerScope::Chat, Some(&disc), "alpha").is_empty());
        assert_eq!(
            custom_candidates(PickerScope::Utility, Some(&disc), "Alpha"),
            vec![("codex", "Alpha".into()), ("claude-code", "Alpha".into())]
        );

        // Unavailable native providers are excluded; `acp:codex` never qualifies.
        disc.providers.get_mut("codex").unwrap()["status"] = json!("unavailable");
        assert_eq!(
            custom_candidates(PickerScope::Workspace, Some(&disc), "Maple Peak"),
            vec![("claude-code", "Maple Peak".into())]
        );
        disc.providers.get_mut("claude-code").unwrap()["status"] = json!("unavailable");
        assert!(custom_candidates(PickerScope::Chat, Some(&disc), "Maple Peak").is_empty());
    }

    #[test]
    fn custom_staging_preserves_case_and_effort_allows_clearing_and_warns_hidden_loss() {
        let disc = sample_discovery();
        let saved = ModelSettings {
            provider: Some("codex".into()),
            model: Some("gpt-5".into()),
            reasoning_effort: Some("high".into()),
            reasoning_summary: Some("detailed".into()),
            service_tier: Some("fast".into()),
            session_config: BTreeMap::new(),
        };
        for scope in [
            PickerScope::Chat,
            PickerScope::Workspace,
            PickerScope::Utility,
        ] {
            let mut picker =
                ModelPicker::new(scope, &view_of(Some(saved.clone()), None, "workspace"));
            // ACP and exact listed display names cannot be staged as custom.
            picker.select_custom_model("acp:plain", "Maple Peak", Some(&disc));
            picker.select_custom_model("codex", "Claude Sonnet", Some(&disc));
            assert_eq!(picker.draft.as_ref(), Some(&saved));

            // Deliberate custom choice preserves exact trimmed case and prior effort, while warning on hidden loss.
            picker.select_custom_model("codex", "  Café/Elm.v2  ", Some(&disc));
            let draft = picker.draft.as_ref().unwrap();
            assert_eq!(draft.provider.as_deref(), Some("codex"));
            assert_eq!(draft.model.as_deref(), Some("Café/Elm.v2"));
            assert_eq!(draft.reasoning_effort.as_deref(), Some("high"));
            assert_eq!(draft.reasoning_summary, None);
            assert_eq!(draft.service_tier, None);
            assert!(picker.can_save(Some(&disc)));
            assert!(
                selection_warning(&picker, Some(&disc), None)
                    .unwrap()
                    .contains("custom model is unlisted")
            );
            let loss = cleared_hidden_note(picker.base(), picker.draft.as_ref()).unwrap();
            assert!(loss.contains("summary (detailed)") && loss.contains("service tier (fast)"));

            // Unlisted model rejects invented effort levels, but allows clearing effort to Default.
            picker.select_effort(Some("low".into()), Some(&disc));
            assert_eq!(
                picker.draft.as_ref().unwrap().reasoning_effort.as_deref(),
                Some("high")
            );
            picker.select_effort(None, Some(&disc));
            assert_eq!(picker.draft.as_ref().unwrap().reasoning_effort, None);
            assert!(picker.can_save(Some(&disc)));
        }

        // Reopening a saved or inherited unlisted custom choice with effort allows clearing to Default, not setting unoffered levels.
        let saved_custom = ModelSettings {
            provider: Some("claude-code".into()),
            model: Some("Maple Peak".into()),
            reasoning_effort: Some("high".into()),
            ..Default::default()
        };
        for view in [
            view_of(
                Some(saved_custom.clone()),
                Some(saved_custom.clone()),
                "conversation",
            ),
            view_of(None, Some(saved_custom), "workspace"),
        ] {
            let mut reopened = ModelPicker::new(PickerScope::Chat, &view);
            assert!(!reopened.can_save(Some(&disc)));
            reopened.select_effort(Some("low".into()), Some(&disc));
            assert!(!reopened.can_save(Some(&disc)));
            reopened.select_effort(None, Some(&disc));
            assert!(reopened.can_save(Some(&disc)));
        }
    }

    #[test]
    fn stale_listed_choice_after_refresh_is_not_treated_as_custom() {
        let mut disc = sample_discovery();
        let saved = ModelSettings {
            provider: Some("codex".into()),
            model: Some("gpt-5".into()),
            reasoning_effort: Some("high".into()),
            ..Default::default()
        };
        let mut picker = ModelPicker::new(
            PickerScope::Chat,
            &view_of(Some(saved.clone()), Some(saved), "conversation"),
        );
        picker.select_model("codex", "gpt-5-mini", Some(&disc));
        assert!(picker.can_save(Some(&disc)));

        // If refresh removes the previously listed model, it must not become a saveable custom choice.
        disc.models.retain(|m| m.id != "gpt-5-mini");
        assert!(!picker.can_save(Some(&disc)));

        // Deliberate custom model stays saveable while provider is available, but never bypasses newly listed efforts.
        picker.select_model("codex", "gpt-5", Some(&disc));
        picker.select_effort(Some("high".into()), Some(&disc));
        picker.select_custom_model("codex", "Maple Peak", Some(&disc));
        assert!(picker.can_save(Some(&disc)));
        disc.models.push(Model {
            provider: "codex".into(),
            id: "Maple Peak".into(),
            display: "Maple Peak".into(),
            supported_reasoning_efforts: vec!["low".into()],
            ..Default::default()
        });
        assert!(!picker.can_save(Some(&disc)));
    }
}
