use rand::RngCore;
use serde_json::{Map, Value};
use spark_common::iso_now;
use spark_storage::{
    normalize_trigger_action_payload, normalize_trigger_source_payload, TriggerDefinition,
};

use crate::error::{TriggerError, TriggerResult};
use crate::models::{TriggerCreateRequest, TriggerUpdateRequest, SOURCE_WEBHOOK};

/// The definition a create request describes; the caller places it in
/// `request.project_path` and writes `enabled` and webhook credentials to
/// runtime state.
pub fn normalize_trigger_create(request: TriggerCreateRequest) -> TriggerResult<TriggerDefinition> {
    validate_trigger_definition_payload(
        None,
        request.name,
        false,
        request.source_type,
        request.action,
        request.source,
        None,
        None,
    )
}

/// The definition an update request makes of `existing`, keeping its
/// project and revision. `enabled` and webhook secrets are runtime state,
/// left to the caller.
pub fn normalize_trigger_update(
    existing: TriggerDefinition,
    request: TriggerUpdateRequest,
) -> TriggerResult<TriggerDefinition> {
    // A retired target has no fields that a new conversation should inherit.
    let next_action = if let Some(error) = existing.retired_error() {
        if existing.source_type == "flow_event" {
            return Err(validation(error));
        }
        request.action.clone().ok_or_else(|| validation(error))?
    } else {
        existing.action.merged_payload(request.action.as_ref())
    };
    if existing.protected {
        if request.source.is_some() {
            return Err(validation(
                "Protected triggers do not allow source changes.",
            ));
        }
        if request.action.is_some() {
            let next_action = normalize_trigger_action_payload(&next_action)?;
            if next_action.mode != existing.action.mode {
                return Err(validation(
                    "Protected triggers do not allow action mode changes.",
                ));
            }
            if next_action.conversation_id != existing.action.conversation_id
                || next_action.message != existing.action.message
            {
                return Err(validation(
                    "Protected triggers do not allow conversation target or message changes.",
                ));
            }
            if next_action.static_context != existing.action.static_context {
                return Err(validation(
                    "Protected triggers do not allow static context changes.",
                ));
            }
        }
        if request.regenerate_webhook_secret {
            return Err(validation(
                "Protected triggers do not support webhook secret regeneration.",
            ));
        }
    }

    if request.regenerate_webhook_secret && existing.source_type != SOURCE_WEBHOOK {
        return Err(validation(
            "Only webhook triggers can regenerate webhook secrets.",
        ));
    }
    let mut definition = validate_trigger_definition_payload(
        Some(existing.id),
        request.name.unwrap_or(existing.name),
        existing.protected,
        existing.source_type,
        next_action,
        request.source.unwrap_or(existing.source),
        Some(existing.created_at),
        Some(iso_now()),
    )?;
    if existing.action.retired_error().is_some() && definition.action.conversation_id.is_none() {
        return Err(validation(
            "Choose a conversation to replace the retired target.",
        ));
    }
    definition.revision = existing.revision;
    definition.project_path = existing.project_path;
    Ok(definition)
}

fn validate_trigger_definition_payload(
    trigger_id: Option<String>,
    name: String,
    protected: bool,
    source_type: String,
    action: Map<String, Value>,
    source: Map<String, Value>,
    created_at: Option<String>,
    updated_at: Option<String>,
) -> TriggerResult<TriggerDefinition> {
    let id = trigger_id.unwrap_or_else(generate_trigger_id);
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(validation("Trigger name is required."));
    }
    let source_type = source_type.trim().to_string();
    let source = normalize_trigger_source_payload(&source_type, &source)?;
    let action = normalize_trigger_action_payload(&action)?;
    let now = iso_now();
    Ok(TriggerDefinition {
        revision: String::new(),
        project_path: String::new(),
        id,
        name,
        protected,
        source_type,
        action,
        source,
        created_at: created_at.unwrap_or_else(|| now.clone()),
        updated_at: updated_at.unwrap_or(now),
    })
}

fn generate_trigger_id() -> String {
    let mut bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!(
        "trigger-{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

fn validation(message: impl Into<String>) -> TriggerError {
    TriggerError::Validation(message.into())
}
