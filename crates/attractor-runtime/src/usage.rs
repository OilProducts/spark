//! Run token-usage aggregation and cost estimation.
//!
//! A read-time projection of the journal, like transcripts: every codergen
//! backend journals a `*_request_completed` adapter event carrying the
//! resolved model and that request's token usage, so replaying those events
//! reproduces the run's usage deterministically. The executor refreshes the
//! run record from this projection at stage boundaries, which is what the
//! runs list, header strip, and Details tab render.

use std::collections::BTreeMap;

use attractor_core::JournalEntry;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TokenUsageBucket {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    /// The cost the backend reported (`cost_usd`), if any.
    pub cost_usd: Option<f64>,
}

impl TokenUsageBucket {
    fn add(&mut self, other: &TokenUsageBucket) {
        self.input_tokens += other.input_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.output_tokens += other.output_tokens;
        self.total_tokens += other.total_tokens;
        if let Some(cost) = other.cost_usd {
            self.cost_usd = Some(self.cost_usd.unwrap_or(0.0) + cost);
        }
    }

    fn has_any_usage(&self) -> bool {
        self.input_tokens > 0
            || self.cached_input_tokens > 0
            || self.output_tokens > 0
            || self.total_tokens > 0
            || self.cost_usd.is_some_and(|cost| cost > 0.0)
    }

    /// Lenient parse across the payload dialects backends emit: normalized
    /// `Usage` snake_case, codex camelCase, and codex `{total: {...}}`
    /// wrappers.
    pub fn from_value(value: &Value) -> Option<TokenUsageBucket> {
        let payload = value
            .get("total")
            .filter(|total| total.is_object())
            .unwrap_or(value);
        let read = |keys: &[&str]| -> u64 {
            for key in keys {
                if let Some(number) = payload.get(*key).and_then(value_as_u64) {
                    return number;
                }
            }
            0
        };
        let input_tokens = read(&["input_tokens", "inputTokens"]);
        let cached_input_tokens = read(&[
            "cached_input_tokens",
            "cachedInputTokens",
            "cache_read_tokens",
            "cachedReadTokens",
        ])
        .min(input_tokens);
        let output_tokens = read(&["output_tokens", "outputTokens"]);
        let reported_total = read(&["total_tokens", "totalTokens"]);
        let baseline_total = input_tokens + output_tokens;
        let total_tokens = reported_total.max(baseline_total);
        let bucket = TokenUsageBucket {
            input_tokens,
            cached_input_tokens,
            output_tokens,
            total_tokens,
            cost_usd: payload.get("cost_usd").and_then(Value::as_f64),
        };
        bucket.has_any_usage().then_some(bucket)
    }

    fn to_value(self) -> Value {
        let mut payload = json!({
            "input_tokens": self.input_tokens,
            "cached_input_tokens": self.cached_input_tokens,
            "output_tokens": self.output_tokens,
            "total_tokens": self.total_tokens,
        });
        if let Some(cost_usd) = self.cost_usd {
            payload["cost_usd"] = json!(cost_usd);
        }
        payload
    }
}

fn value_as_u64(value: &Value) -> Option<u64> {
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    if let Some(number) = value.as_f64() {
        if number >= 0.0 && number.fract() == 0.0 {
            return Some(number as u64);
        }
    }
    value.as_str().and_then(|text| text.trim().parse().ok())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenUsageBreakdown {
    pub totals: TokenUsageBucket,
    pub by_model: BTreeMap<String, TokenUsageBucket>,
    /// Harness prompts that reported no usage, so the totals are partial.
    pub requests_without_usage: u64,
}

/// Incremental run-usage projection. Completed requests are durable totals;
/// session events are cumulative snapshots replaced per node.
#[derive(Debug, Clone, Default)]
pub struct RunUsageAccumulator {
    fallback_model: String,
    completed: TokenUsageBreakdown,
    in_flight: BTreeMap<String, Vec<(String, TokenUsageBucket)>>,
}

impl RunUsageAccumulator {
    pub fn new(fallback_model: impl Into<String>) -> Self {
        Self {
            fallback_model: fallback_model.into(),
            ..Self::default()
        }
    }

    pub fn from_entries(entries: &[JournalEntry], fallback_model: &str) -> Self {
        let mut ordered: Vec<&JournalEntry> = entries.iter().collect();
        ordered.sort_by_key(|entry| entry.sequence);
        let mut accumulator = Self::new(fallback_model);
        for entry in ordered {
            accumulator.apply_entry(entry);
        }
        accumulator
    }

    pub fn apply(&mut self, entries: &[JournalEntry]) {
        for entry in entries {
            self.apply_entry(entry);
        }
    }

    pub fn breakdown(&self) -> Option<TokenUsageBreakdown> {
        let mut breakdown = self.completed.clone();
        for (model, bucket) in self.in_flight.values().flatten() {
            breakdown.add_for_model(model, bucket);
        }
        breakdown.has_any_usage().then_some(breakdown)
    }

    pub(crate) fn apply_entry(&mut self, entry: &JournalEntry) {
        if entry.raw_type != "CodergenAdapter" {
            return;
        }
        let event_type = entry
            .payload
            .get("adapter_event_type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let node_id = entry
            .payload
            .get("node_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let payload = entry.payload.get("payload");
        if SESSION_EVENT_TYPES.contains(&event_type) {
            let usage = usage_from_payload(payload, &self.fallback_model);
            if !usage.is_empty() {
                self.in_flight.insert(node_id.to_string(), usage);
            }
        } else if REQUEST_COMPLETED_EVENT_TYPES.contains(&event_type) {
            self.in_flight.remove(node_id);
            self.add_completed(payload, event_type == HARNESS_REQUEST_COMPLETED);
        }
    }

    fn add_completed(&mut self, payload: Option<&Value>, harness: bool) {
        let usage = if harness {
            harness_usage(payload)
        } else {
            usage_from_payload(payload, &self.fallback_model)
        };
        if harness && usage.is_empty() {
            self.completed.requests_without_usage += 1;
        }
        for (model, bucket) in usage {
            self.completed.add_for_model(&model, &bucket);
        }
    }
}

/// One harness prompt's own usage, when the harness reported it, under the
/// harness and the model chosen for it, if any. Never the run's model, and
/// never a catalog price: a harness's model IDs are its own.
fn harness_usage(payload: Option<&Value>) -> Vec<(String, TokenUsageBucket)> {
    let provider = payload
        .and_then(|payload| payload["provider"].as_str())
        .unwrap_or("harness");
    usage_from_payload(payload, "")
        .into_iter()
        .map(|(model, bucket)| match model.as_str() {
            "" => (provider.to_string(), bucket),
            model => (format!("{provider}/{model}"), bucket),
        })
        .collect()
}

/// A payload's usage per model: the backend's own `token_usage.by_model`
/// when it reports one (the models that actually ran), else the whole usage
/// under the requested model.
fn usage_from_payload(
    payload: Option<&Value>,
    fallback_model: &str,
) -> Vec<(String, TokenUsageBucket)> {
    let Some(payload) = payload else {
        return Vec::new();
    };
    let Some(token_usage) = payload.get("token_usage") else {
        return Vec::new();
    };
    if let Some(by_model) = token_usage
        .get("by_model")
        .and_then(Value::as_object)
        .filter(|by_model| !by_model.is_empty())
    {
        return by_model
            .iter()
            .filter_map(|(model, usage)| {
                Some((model.clone(), TokenUsageBucket::from_value(usage)?))
            })
            .collect();
    }
    let Some(bucket) = TokenUsageBucket::from_value(token_usage) else {
        return Vec::new();
    };
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.trim().is_empty())
        .unwrap_or(fallback_model);
    vec![(model.to_string(), bucket)]
}

impl TokenUsageBreakdown {
    pub fn add_for_model(&mut self, model: &str, delta: &TokenUsageBucket) {
        let model = model.trim();
        let model = if model.is_empty() { "unknown" } else { model };
        self.totals.add(delta);
        self.by_model
            .entry(model.to_string())
            .or_default()
            .add(delta);
    }

    pub fn merge(&mut self, other: &TokenUsageBreakdown) {
        self.totals.add(&other.totals);
        for (model, bucket) in &other.by_model {
            self.by_model.entry(model.clone()).or_default().add(bucket);
        }
        self.requests_without_usage += other.requests_without_usage;
    }

    pub fn has_any_usage(&self) -> bool {
        self.totals.has_any_usage() || !self.by_model.is_empty()
    }

    /// The wire shape the frontend renders (`token_usage_breakdown`).
    pub fn to_value(&self) -> Value {
        let mut payload = self.totals.to_value();
        payload["by_model"] = Value::Object(
            self.by_model
                .iter()
                .map(|(model, bucket)| (model.clone(), bucket.to_value()))
                .collect(),
        );
        if self.requests_without_usage > 0 {
            payload["coverage"] = json!("partial");
            payload["requests_without_usage"] = json!(self.requests_without_usage);
        }
        payload
    }

    /// Parse a persisted `token_usage_breakdown` JSON object back into a
    /// [`TokenUsageBreakdown`], preserving per-model buckets, reported costs,
    /// and partial-coverage counts.
    pub fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let mut by_model = BTreeMap::new();
        if let Some(models) = object.get("by_model").and_then(Value::as_object) {
            for (model, bucket_value) in models {
                if let Some(bucket) = TokenUsageBucket::from_value(bucket_value) {
                    by_model.insert(model.clone(), bucket);
                }
            }
        }
        let totals = TokenUsageBucket::from_value(value).unwrap_or_default();
        let requests_without_usage = object
            .get("requests_without_usage")
            .and_then(value_as_u64)
            .unwrap_or(0);
        let breakdown = Self {
            totals,
            by_model,
            requests_without_usage,
        };
        breakdown.has_any_usage().then_some(breakdown)
    }

    /// Parse a persisted `subtree_usage_json` object back into its
    /// [`TokenUsageBreakdown`].
    pub fn from_subtree_usage(value: &Value) -> Option<Self> {
        value
            .get("token_usage_breakdown")
            .and_then(Self::from_value)
    }
}

/// USD per million tokens: (input, cached input, output), for backends that
/// report no cost of their own.
/// OpenAI rates checked against the official OpenAI pricing page on
/// 2026-07-09 (gpt-6 family on 2026-11-17, short-context tier); Claude
/// rates against the Anthropic pricing page on 2026-10-17. Long-context
/// tiers (OpenAI >272K, Haiku 5.5 >100K input) are not modeled.
const MODEL_PRICING_CATALOG: &[(&str, (f64, f64, f64))] = &[
    ("codex-mini-latest", (1.50, 0.375, 6.00)),
    ("gpt-4.1", (2.00, 0.50, 8.00)),
    ("gpt-4.1-mini", (0.40, 0.10, 1.60)),
    ("gpt-4.1-nano", (0.10, 0.025, 0.40)),
    ("gpt-5", (1.25, 0.125, 10.00)),
    ("gpt-5-codex", (1.25, 0.125, 10.00)),
    ("gpt-5-mini", (0.25, 0.025, 2.00)),
    ("gpt-5-nano", (0.05, 0.005, 0.40)),
    ("gpt-5.1", (1.25, 0.125, 10.00)),
    ("gpt-5.1-codex", (1.25, 0.125, 10.00)),
    ("gpt-5.2", (1.75, 0.175, 14.00)),
    ("gpt-5.2-codex", (1.75, 0.175, 14.00)),
    ("gpt-5.3-codex", (1.75, 0.175, 14.00)),
    ("gpt-5.4", (2.50, 0.25, 15.00)),
    ("gpt-5.4-mini", (0.75, 0.075, 4.50)),
    ("gpt-5.4-nano", (0.20, 0.02, 1.25)),
    ("gpt-5.5", (5.00, 0.50, 30.00)),
    // No dedicated 5.5 codex model id is published (Codex uses gpt-5.5);
    // the alias covers clients that report one anyway.
    ("gpt-5.5-codex", (5.00, 0.50, 30.00)),
    ("gpt-5.6-sol", (5.00, 0.50, 30.00)),
    ("gpt-5.6-terra", (2.50, 0.25, 15.00)),
    ("gpt-5.6-luna", (1.00, 0.10, 6.00)),
    ("gpt-6-astra", (10.00, 1.00, 50.00)),
    ("gpt-6-sol", (2.00, 0.20, 10.00)),
    ("gpt-6.1-sol", (2.00, 0.10, 10.00)),
    ("gpt-6.2-astra", (8.00, 0.40, 40.00)),
    ("gpt-6.2-sol", (2.00, 0.10, 10.00)),
    ("gpt-6-luna", (0.10, 0.01, 0.50)),
    ("claude-fable-5-1", (10.00, 0.25, 50.00)),
    ("claude-mythos-5-1", (10.00, 0.25, 50.00)),
    ("claude-fable-5", (10.00, 1.00, 50.00)),
    ("claude-opus-5-5", (4.00, 0.20, 20.00)),
    ("claude-opus-5", (5.00, 0.50, 25.00)),
    ("claude-sonnet-5-5", (2.00, 0.10, 10.00)),
    ("claude-sonnet-5", (2.00, 0.20, 10.00)),
    ("claude-haiku-5-5", (0.10, 0.01, 0.50)),
];

fn pricing_for_model(model: &str) -> Option<(f64, f64, f64)> {
    MODEL_PRICING_CATALOG
        .iter()
        .find(|(candidate, _)| *candidate == model)
        .map(|(_, pricing)| *pricing)
}

fn round_usd(amount: f64) -> f64 {
    (amount * 1_000_000.0).round() / 1_000_000.0
}

/// The wire shape the frontend renders (`estimated_model_cost`).
pub fn estimate_model_cost(breakdown: &TokenUsageBreakdown) -> Option<Value> {
    if !breakdown.has_any_usage() {
        return None;
    }
    let mut subtotal = 0.0f64;
    let mut by_model = serde_json::Map::new();
    let mut unpriced_models: Vec<String> = Vec::new();
    for (model, usage) in &breakdown.by_model {
        if let Some(amount) = usage.cost_usd {
            subtotal += amount;
            by_model.insert(
                model.clone(),
                json!({"currency": "USD", "amount": round_usd(amount), "status": "estimated"}),
            );
            continue;
        }
        let Some((input_rate, cached_rate, output_rate)) = pricing_for_model(model) else {
            unpriced_models.push(model.clone());
            by_model.insert(
                model.clone(),
                json!({"currency": "USD", "amount": null, "status": "unpriced"}),
            );
            continue;
        };
        let uncached_input = usage.input_tokens.saturating_sub(usage.cached_input_tokens);
        let amount = (uncached_input as f64 * input_rate
            + usage.cached_input_tokens as f64 * cached_rate
            + usage.output_tokens as f64 * output_rate)
            / 1_000_000.0;
        subtotal += amount;
        by_model.insert(
            model.clone(),
            json!({"currency": "USD", "amount": round_usd(amount), "status": "estimated"}),
        );
    }
    let status = if unpriced_models.len() == breakdown.by_model.len() {
        "unpriced"
    } else if !unpriced_models.is_empty() {
        "partial_unpriced"
    } else {
        "estimated"
    };
    Some(json!({
        "currency": "USD",
        "amount": round_usd(subtotal),
        "status": status,
        "unpriced_models": unpriced_models,
        "by_model": Value::Object(by_model),
    }))
}

/// One per ACP harness prompt, primary or repair, from any harness.
const HARNESS_REQUEST_COMPLETED: &str = "agent_harness_request_completed";
const REQUEST_COMPLETED_EVENT_TYPES: &[&str] = &[
    "rust_llm_adapter_request_completed",
    "rust_agent_adapter_request_completed",
    "codex_app_server_request_completed",
    "claude_code_request_completed",
    HARNESS_REQUEST_COMPLETED,
];
const SESSION_EVENT_TYPES: &[&str] = &[
    "rust_agent_session_event",
    "codex_app_server_session_event",
    "claude_code_session_event",
];

/// Journal `adapter_event_type` for a live usage-bearing `TurnStreamEvent` on
/// `provider`, or `None` for ACP harnesses (whose mid-turn meters do not add
/// to run usage).
pub(crate) fn session_usage_event_type(provider: &str) -> Option<&'static str> {
    match spark_common::agent_settings::HarnessIdentity::parse(provider) {
        Ok(Some(spark_common::agent_settings::HarnessIdentity::Codex)) => {
            Some("codex_app_server_session_event")
        }
        Ok(Some(spark_common::agent_settings::HarnessIdentity::ClaudeCode)) => {
            Some("claude_code_session_event")
        }
        Ok(Some(spark_common::agent_settings::HarnessIdentity::Acp(_))) => None,
        _ => Some("codex_app_server_session_event"),
    }
}

/// Journal `adapter_event_type` for a `RequestCompleted` event on `provider`.
pub(crate) fn completed_usage_event_type(provider: &str) -> &'static str {
    match spark_common::agent_settings::HarnessIdentity::parse(provider) {
        Ok(Some(spark_common::agent_settings::HarnessIdentity::Codex)) => {
            "codex_app_server_request_completed"
        }
        Ok(Some(spark_common::agent_settings::HarnessIdentity::ClaudeCode)) => {
            "claude_code_request_completed"
        }
        Ok(Some(spark_common::agent_settings::HarnessIdentity::Acp(_))) => {
            HARNESS_REQUEST_COMPLETED
        }
        _ => "rust_llm_adapter_request_completed",
    }
}

/// Aggregate a run's token usage from its journal.
///
/// Each backend journals exactly one request-completed event per LLM request
/// (contract-repair retries are separate requests), carrying the resolved
/// model and that request's usage — so summing them is exact. Those arrive as
/// `CodergenAdapter` events.
pub fn project_run_usage(
    entries: &[JournalEntry],
    fallback_model: &str,
) -> Option<TokenUsageBreakdown> {
    RunUsageAccumulator::from_entries(entries, fallback_model).breakdown()
}
