//! Staged model choices for the workspace, current chat, or utility model.

use std::collections::{BTreeMap, HashMap};

use gpui::{AnyElement, SharedString};
use gpui_component::{h_flex, v_flex};
use spark_common::agent_settings::{HarnessIdentity, is_acp_harness_default_model};

use super::*;
use crate::harnesses_view::action;

const MUTED: u32 = 0xa0a4b2;
const WARNING: u32 = 0xf5b96b;
const ERROR: u32 = 0xffab99;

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
            self.draft = None;
        } else if self.draft.is_none() {
            self.draft = Some(utility_default(discovery));
        }
    }

    fn select_model(&mut self, provider: &str, model_id: &str, discovery: Option<&ModelDiscovery>) {
        let next_provider = canonical_provider(provider);
        if self.scope == PickerScope::Utility
            && (!is_utility_provider(&next_provider)
                || model_id.trim().is_empty()
                || is_acp_harness_default_model(model_id))
        {
            return;
        }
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
        self.draft = Some(ModelSettings {
            provider: Some(next_provider),
            model,
            reasoning_effort: keep(
                from.and_then(|s| s.reasoning_effort.as_ref()),
                meta.map(|m| m.supported_reasoning_efforts.as_slice()),
            ),
            reasoning_summary: keep(
                from.and_then(|s| s.reasoning_summary.as_ref()),
                meta.map(|m| m.supported_reasoning_summaries.as_slice()),
            ),
            service_tier: keep(
                from.and_then(|s| s.service_tier.as_ref()),
                meta.map(|m| m.supported_service_tiers.as_slice()),
            ),
            session_config: if same_provider {
                from.map(|s| s.session_config.clone()).unwrap_or_default()
            } else {
                BTreeMap::new()
            },
        });
    }

    fn select_effort(&mut self, effort: Option<String>, discovery: Option<&ModelDiscovery>) {
        let Some(mut next) = self.effective().cloned() else {
            return;
        };
        if self.scope == PickerScope::Utility
            && !next.provider.as_deref().is_some_and(is_utility_provider)
        {
            return;
        }
        if let Some(model) = discovery.and_then(|d| d.find(&next)) {
            next.provider = Some(model.provider.clone());
            next.model = (!model.id.is_empty()).then(|| model.id.clone());
        }
        next.reasoning_effort = effort;
        self.draft = Some(next);
    }

    pub(super) fn can_save(&self, discovery: Option<&ModelDiscovery>) -> bool {
        if self.draft == self.original.stored {
            return false;
        }
        let Some(draft) = &self.draft else {
            return self.scope == PickerScope::Utility;
        };
        let Some(disc) = discovery.filter(|_| draft.validate().is_ok()) else {
            return false;
        };
        if self.scope != PickerScope::Utility {
            return disc.supports(draft);
        }
        let (Some(provider), Some(model)) = (draft.provider.as_deref(), draft.model.as_deref())
        else {
            return false;
        };
        is_utility_provider(provider)
            && !is_acp_harness_default_model(model)
            && (disc.supports(draft)
                || (is_utility_default(provider, model)
                    && draft.reasoning_effort.is_none()
                    && disc
                        .providers
                        .get(provider)
                        .is_some_and(|s| s["status"] == "available")))
    }

    fn can_reset(&self) -> bool {
        self.scope != PickerScope::Utility
            && (self.original.stored.is_some() || !self.original.validation_errors.is_empty())
    }
}

fn note_line(color: u32, text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_xs()
        .whitespace_normal()
        .text_color(rgb(color))
        .child(text.into())
}

impl Spark {
    fn cancel_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_models(cx);
        if self.chat_visible() && self.selected().is_some() {
            self.composer.update(cx, |s, cx| s.focus(window, cx));
        }
    }

    pub(super) fn model_panel(&self, picker: &ModelPicker, cx: &mut Context<Self>) -> AnyElement {
        let discovery = self.discovery.as_ref();
        let loading = self.model_list.is_some();
        let busy = self.sending || self.disconnected || self.settings_task.is_some();
        let utility = picker.scope == PickerScope::Utility;
        let stale =
            utility && !self.sending && self.utility_model.as_ref() != Some(&picker.original);
        let can_save = !busy && !loading && !stale && picker.can_save(discovery);
        let can_reset = !busy && picker.can_reset();
        let (scope_title, reset_label) = match picker.scope {
            PickerScope::Chat => ("This chat’s model", Some("Use workspace default")),
            PickerScope::Workspace => ("Workspace chat default", Some("Clear default")),
            PickerScope::Utility => ("Utility model", None),
        };

        let effective = picker.effective();
        let utility_supported_provider = effective
            .and_then(|s| s.provider.as_deref())
            .is_some_and(is_utility_provider);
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
                    .child(action(
                        "model-refresh".into(),
                        if loading { "Checking…" } else { "Refresh" },
                        "Refresh available models",
                        false,
                        loading || busy,
                        cx.listener(|view, _, _, cx| view.load_models(true, cx)),
                    )),
            )
            .when(utility, |b| {
                b.child(note_line(WARNING, UTILITY_PRIVACY_NOTE))
            })
            .child(
                div()
                    .id("model-summary")
                    .role(gpui::Role::Status)
                    .aria_label(summary.clone())
                    .child(note_line(MUTED, summary)),
            );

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
                row = row.child(action(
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

        for err in &picker.original.validation_errors {
            body = body.child(note_line(ERROR, err.clone()));
        }
        if stale {
            body = body.child(note_line(ERROR, UTILITY_STALE_NOTE));
        }
        if let Some(warn) = selection_warning(picker, discovery, eff_meta) {
            body = body.child(note_line(WARNING, warn));
        }
        if picker.draft != picker.original.stored
            && let Some(cleared) = cleared_hidden_note(picker.base(), picker.draft.as_ref())
        {
            body = body.child(note_line(WARNING, cleared));
        }
        if let Some(preserved) = effective.and_then(preserved_hidden_note) {
            body = body.child(note_line(MUTED, preserved));
        }

        // Provider and model list (hidden while Utility is staged Off).
        if !utility || picker.draft.is_some() {
            let mut list = v_flex()
                .id("model-list")
                .gap_2()
                .when(!utility, |list| list.max_h(px(210.)).overflow_y_scroll());

            let providers: Vec<_> = discovery
                .map(|disc| {
                    let mut entries: Vec<_> = disc
                        .providers
                        .iter()
                        .filter(|(id, _)| !utility || is_utility_provider(id))
                        .collect();
                    entries.sort_unstable_by_key(|(id, _)| *id);
                    entries
                })
                .unwrap_or_default();

            if let Some(disc) = discovery.filter(|_| !providers.is_empty()) {
                for (provider, status) in providers {
                    let label = provider_label(discovery, provider);
                    if status["status"] != "available" {
                        list = list.child(if status["status"] == "checking" {
                            note_line(WARNING, format!("{label} · Checking…"))
                        } else {
                            note_line(ERROR, format!("{label} · Unavailable"))
                        });
                        continue;
                    }
                    let mut group = h_flex().flex_wrap().gap_1p5();
                    let mut count = 0;
                    for model in disc.models.iter().filter(|m| {
                        &m.provider == provider
                            && (!utility
                                || (!m.id.trim().is_empty()
                                    && !is_acp_harness_default_model(&m.id)))
                    }) {
                        count += 1;
                        let selected = matches_settings(picker.effective(), provider, &model.id);
                        let caption = if selected && picker.is_inheriting() {
                            format!("{} (default)", model.display)
                        } else {
                            model.display.clone()
                        };
                        let (prov, mid) = (provider.clone(), model.id.clone());
                        group = group.child(action(
                            format!("model-opt-{provider}-{mid}"),
                            caption.clone(),
                            format!("{label}: {caption}"),
                            selected && !picker.is_inheriting(),
                            busy,
                            cx.listener(move |view, _, _, cx| {
                                if let Some(p) = &mut view.picker {
                                    p.select_model(&prov, &mid, view.discovery.as_ref());
                                }
                                cx.notify();
                            }),
                        ));
                    }
                    list = list.child(v_flex().gap_1().child(note_line(MUTED, label)).child(
                        if count == 0 && utility {
                            note_line(MUTED, "No listed models.").into_any_element()
                        } else {
                            group.into_any_element()
                        },
                    ));
                }
            } else {
                list = list.child(note_line(
                    MUTED,
                    if loading {
                        "Checking available models…"
                    } else if utility {
                        "No Codex or Claude Code models reported. Use Refresh to check again."
                    } else {
                        "No models reported. Use Refresh to check again."
                    },
                ));
            }
            body = body.child(list);
        }

        // Reasoning effort controls (only offered efforts, never invented; hidden for Utility Off or unsupported ACP).
        let supported_efforts = eff_meta
            .map(|m| m.supported_reasoning_efforts.as_slice())
            .unwrap_or(&[]);
        let saved_effort = effective.and_then(|s| s.reasoning_effort.as_deref());
        let can_edit_effort = !busy && (!picker.is_inheriting() || eff_meta.is_some());

        if (!utility || (picker.draft.is_some() && utility_supported_provider))
            && (!supported_efforts.is_empty() || saved_effort.is_some())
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
                effort_row = effort_row.child(action(
                    format!("model-effort-{value:?}"),
                    caption.clone(),
                    format!("Reasoning effort: {caption}"),
                    saved_effort == value.as_deref(),
                    !can_edit_effort,
                    cx.listener(move |view, _, _, cx| {
                        if let Some(p) = &mut view.picker {
                            p.select_effort(value.clone(), view.discovery.as_ref());
                        }
                        cx.notify();
                    }),
                ));
            }
            if let Some(saved) = saved_effort
                && !supported_efforts.iter().any(|e| e == saved)
            {
                effort_row = effort_row.child(note_line(
                    WARNING,
                    format!(
                        "Current: {} (not offered by this model)",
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
                        .text_color(rgb(MUTED))
                        .child("Reasoning effort"),
                )
                .child(effort_row);
            if eff_meta.is_some_and(|m| m.reasoning_unverified) {
                effort_block = effort_block.child(note_line(
                    MUTED,
                    "Reasoning support for this provider is unverified.",
                ));
            }
            body = body.child(effort_block);
        }

        // Explicit actions: optional Reset (Chat/Workspace), Cancel, Save.
        let draft_to_save = picker.draft.clone();
        let save_label = if !utility {
            "Save model"
        } else if picker.draft.is_none() {
            "Save utility model off"
        } else {
            "Save utility model"
        };
        let actions = h_flex()
            .gap_2()
            .child(action(
                "model-cancel".into(),
                "Cancel",
                if utility {
                    "Cancel utility model changes"
                } else {
                    "Cancel model changes"
                },
                false,
                self.sending,
                cx.listener(|view, _, w, cx| view.cancel_models(w, cx)),
            ))
            .child(action(
                "model-save".into(),
                if self.sending { "Saving…" } else { "Save" },
                save_label,
                can_save,
                !can_save,
                cx.listener(move |view, _, window, cx| {
                    view.save_model(draft_to_save.clone(), window, cx)
                }),
            ));
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .pt_1()
                .justify_end()
                .when_some(reset_label, |row, label| {
                    row.justify_between().child(action(
                        "model-reset".into(),
                        label,
                        label,
                        false,
                        !can_reset,
                        cx.listener(|view, _, window, cx| view.save_model(None, window, cx)),
                    ))
                })
                .child(actions),
        );

        div()
            .id("model-panel")
            .key_context("ModelPicker")
            .track_focus(&self.picker_focus)
            .flex_shrink_0()
            .mx_6()
            .mb_3()
            .p_4()
            .rounded_xl()
            .bg(rgb(0x26282f))
            .border_1()
            .border_color(rgb(0x424653))
            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, w, cx| {
                // GPUI Web maps the browser's default Enter line break back
                // to an extra press and release, including on key repeat.
                if event.keystroke.key == "enter" {
                    cx.stop_propagation();
                } else if event.keystroke.key == "escape" && !view.sending {
                    view.cancel_models(w, cx);
                }
            }))
            .child(body)
            .into_any_element()
    }
}

fn is_utility_provider(provider: &str) -> bool {
    matches!(provider, "codex" | "claude-code")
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
    let mut names = HashMap::new();
    let Some(items) = status
        .and_then(|s| s["config_options"].as_array())
        .and_then(|opts| {
            opts.iter()
                .find(|o| o["category"] == "thought_level" && o["type"] == "select")
        })
        .and_then(|t| t["options"].as_array())
    else {
        return names;
    };
    for item in items {
        let entries: &[Value] = item["options"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(item));
        for entry in entries {
            if let Some(val) = entry["value"].as_str() {
                let name = entry["name"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(val);
                names.insert(val.to_owned(), name.to_owned());
            }
        }
    }
    names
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
        if !is_utility_provider(provider) {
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
                        && picker.draft != picker.original.stored =>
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
    let state = provider_status(discovery, provider).and_then(|s| s["status"].as_str());
    match state {
        Some("unavailable") => Some(format!(
            "{} is unavailable. Pick an available model or reset this selection.",
            provider_label(discovery, provider)
        )),
        Some("checking") => Some(format!(
            "{} is still being checked.",
            provider_label(discovery, provider)
        )),
        _ if discovery.is_some() && meta.is_none() => Some(match stored_model(Some(eff)) {
            Some(id) => format!("Saved model “{id}” is not available in the current list."),
            None => "Choose a model for this provider before saving.".into(),
        }),
        _ => None,
    }
}

fn hidden_items(settings: &ModelSettings) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(summary) = settings.reasoning_summary.as_deref() {
        parts.push(format!("summary ({summary})"));
    }
    if let Some(tier) = settings.service_tier.as_deref() {
        parts.push(format!("service tier ({tier})"));
    }
    if !settings.session_config.is_empty() {
        let keys: Vec<&str> = settings.session_config.keys().map(String::as_str).collect();
        parts.push(format!("ACP session controls ({})", keys.join(", ")));
    }
    parts
}

fn preserved_hidden_note(settings: &ModelSettings) -> Option<String> {
    let parts = hidden_items(settings);
    (!parts.is_empty()).then(|| {
        format!(
            "Read-only preserved settings ({}) — edit in the regular Spark client.",
            parts.join(" · ")
        )
    })
}

fn cleared_hidden_note(
    before: Option<&ModelSettings>,
    after: Option<&ModelSettings>,
) -> Option<String> {
    let retained = after.map(hidden_items).unwrap_or_default();
    let cleared: Vec<_> = hidden_items(before?)
        .into_iter()
        .filter(|s| !retained.contains(s))
        .collect();
    (!cleared.is_empty()).then(|| format!("Saving will remove {}.", cleared.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_discovery() -> ModelDiscovery {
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
        assert!(preserved_hidden_note(picker.effective().unwrap()).is_some());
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
                "not available",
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
}
