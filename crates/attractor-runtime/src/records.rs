use attractor_core::RunRecord;

pub fn normalize_run_status(status: &str) -> String {
    match status {
        "success" => "completed".to_string(),
        "fail" => "failed".to_string(),
        "aborted" => "canceled".to_string(),
        "abort_requested" => "cancel_requested".to_string(),
        "cancelled" => "canceled".to_string(),
        _ => status.to_string(),
    }
}

pub fn normalize_record(record: &mut RunRecord) {
    record.status = normalize_run_status(record.status.trim());
    // A terminal child cannot own or wait for its parent's execution lock.
    if record.parent_run_id.is_some()
        && matches!(record.status.as_str(), "completed" | "failed" | "canceled")
    {
        if let Some(lock) = record.execution_lock.as_mut() {
            if matches!(lock.state.as_str(), "holding" | "queued" | "inherited") {
                lock.state = "released".to_string();
                lock.queue_position = None;
            }
        }
    }
    if record.llm_provider.trim().is_empty() && !record.provider.trim().is_empty() {
        record.llm_provider = record.provider.trim().to_string();
    }
    if record.provider.trim().is_empty() && !record.llm_provider.trim().is_empty() {
        record.provider = record.llm_provider.trim().to_string();
    }
}

pub fn normalize_record_for_write(record: &mut RunRecord) {
    normalize_record(record);
    let provider = record
        .llm_provider
        .trim()
        .to_string()
        .if_empty_then(record.provider.trim().to_string());
    record.provider = provider.clone();
    record.llm_provider = provider;
}

pub fn mark_record_retry_started(record: &mut RunRecord) {
    // The time it sat stopped, from its end to this retry, is not run time.
    let stopped_ms = record
        .ended_at
        .as_deref()
        .and_then(|ended| {
            time::OffsetDateTime::parse(ended, &time::format_description::well_known::Rfc3339).ok()
        })
        .map(|ended| {
            u64::try_from((time::OffsetDateTime::now_utc() - ended).whole_milliseconds())
                .unwrap_or(0)
        });
    if let Some(stopped_ms) = stopped_ms {
        record.idle_ms = Some(record.idle_ms.unwrap_or(0) + stopped_ms);
    }
    record.status = "running".to_string();
    record.outcome = None;
    record.outcome_reason_code = None;
    record.outcome_reason_message = None;
    record.ended_at = None;
    record.last_error.clear();
}

/// A run blocked on a human gate: still alive, surfaced as needs-input.
pub fn mark_record_waiting(record: &mut RunRecord) {
    record.status = "waiting".to_string();
    record.ended_at = None;
    record.last_error.clear();
}

pub fn mark_record_running_after_wait(record: &mut RunRecord) {
    record.status = "running".to_string();
    record.ended_at = None;
}

pub fn mark_record_paused(record: &mut RunRecord) {
    record.status = "paused".to_string();
    record.ended_at = Some(crate::events::utc_timestamp());
    record.last_error.clear();
}

pub fn mark_record_cancel_requested(record: &mut RunRecord) {
    record.status = "cancel_requested".to_string();
    record.outcome = None;
    record.outcome_reason_code = None;
    record.outcome_reason_message = None;
    record.last_error = "cancel_requested_by_user".to_string();
}

pub fn mark_record_canceled(record: &mut RunRecord, last_error: impl Into<String>) {
    record.status = "canceled".to_string();
    record.outcome = None;
    record.outcome_reason_code = None;
    record.outcome_reason_message = None;
    record.failure_kind = None;
    record.ended_at = Some(crate::events::utc_timestamp());
    record.last_error = last_error.into();
}

trait EmptyStringFallback {
    fn if_empty_then(self, fallback: String) -> String;
}

impl EmptyStringFallback for String {
    fn if_empty_then(self, fallback: String) -> String {
        if self.trim().is_empty() {
            fallback
        } else {
            self
        }
    }
}
