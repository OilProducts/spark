//! `models --text`.

use std::fmt::Write as _;

use serde_json::Value;

pub(crate) fn models_text(payload: &Value) -> String {
    let mut text = String::new();
    if let Some(providers) = payload["providers"].as_object() {
        if !providers.is_empty() {
            writeln!(&mut text, "Providers:").expect("writing to String cannot fail");
            let mut entries = providers.iter().collect::<Vec<_>>();
            entries.sort_by_key(|(name, _)| name.as_str());
            for (name, info) in entries {
                let status = info["status"].as_str().unwrap_or("unknown");
                let label = info["label"]
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty() && *value != name);
                let setup = info["setup_status"]
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                let error = info["error"]
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                write!(&mut text, "- {name}").expect("writing to String cannot fail");
                if let Some(label) = label {
                    write!(&mut text, " ({label})").expect("writing to String cannot fail");
                }
                write!(&mut text, ": {status}").expect("writing to String cannot fail");
                if let Some(setup) = setup {
                    write!(&mut text, " [{setup}]").expect("writing to String cannot fail");
                }
                if let Some(error) = error {
                    write!(&mut text, " — {error}").expect("writing to String cannot fail");
                }
                text.push('\n');
            }
        }
    }

    let models = payload["models"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let (profiles, direct): (Vec<_>, Vec<_>) = models.iter().partition(|model| {
        model["llm_profile"]
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
    });

    if !direct.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        writeln!(&mut text, "Models:").expect("writing to String cannot fail");
        for model in direct {
            write_model_line(&mut text, model, false);
        }
    }

    if !profiles.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        writeln!(&mut text, "Profiles:").expect("writing to String cannot fail");
        for model in profiles {
            write_model_line(&mut text, model, true);
        }
    }

    if let Some(efforts) = payload["provider_reasoning_efforts"].as_object() {
        let mut entries = efforts
            .iter()
            .filter_map(|(provider, values)| {
                let levels = values
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                (!levels.is_empty()).then_some((provider.as_str(), levels))
            })
            .collect::<Vec<_>>();
        entries.sort_by_key(|(provider, _)| *provider);
        if !entries.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            writeln!(&mut text, "Reasoning efforts by provider:")
                .expect("writing to String cannot fail");
            for (provider, levels) in entries {
                writeln!(&mut text, "- {provider}: {}", levels.join(", "))
                    .expect("writing to String cannot fail");
            }
        }
    }

    if text.is_empty() {
        "No models or providers found.\n".to_string()
    } else {
        text
    }
}

fn write_model_line(text: &mut String, model: &Value, is_profile: bool) {
    let provider = model["provider"].as_str().unwrap_or_default().trim();
    let id = model["id"].as_str().unwrap_or_default().trim();
    let display = model["display"].as_str().unwrap_or_default().trim();
    let is_default = model["is_default"].as_bool().unwrap_or(false);
    let default_effort = model["default_reasoning_effort"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let efforts = model["supported_reasoning_efforts"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|effort| {
                    if default_effort == Some(effort) {
                        format!("{effort}*")
                    } else {
                        effort.to_string()
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let shown_id = if id.is_empty() { "(default)" } else { id };
    if is_profile {
        let profile = model["llm_profile"].as_str().unwrap_or_default().trim();
        write!(text, "- {profile} ({provider}) / {shown_id}")
            .expect("writing to String cannot fail");
    } else {
        write!(text, "- {provider} / {shown_id}").expect("writing to String cannot fail");
        if !display.is_empty() && display != id {
            write!(text, " ({display})").expect("writing to String cannot fail");
        }
    }
    if is_default {
        text.push_str(" [default]");
    }
    if !efforts.is_empty() {
        write!(text, " (efforts: {})", efforts.join(", ")).expect("writing to String cannot fail");
    }
    text.push('\n');
}
