use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Segment `order` sentinel meaning "allocate at the commit boundary".
pub const ORDER_UNASSIGNED: i64 = -1;

/// Stable conversation metadata. Mirrors the core key whitelist persisted in
/// `state.json`; transcript arrays and artifact records are separate
/// authorities.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationMeta {
    pub schema_version: i64,
    #[serde(default)]
    pub settings_schema_version: i64,
    pub revision: i64,
    /// The revision of the last settings change, compared by settings writes.
    #[serde(default)]
    pub settings_revision: i64,
    pub conversation_id: String,
    #[serde(default)]
    pub conversation_handle: String,
    #[serde(default)]
    pub inbox_paused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by_conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by_run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by_environment_id: Option<String>,
    pub project_path: String,
    #[serde(default = "default_chat_mode")]
    pub chat_mode: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub model_settings: Option<spark_common::settings::ModelSettings>,
    #[serde(default = "default_title")]
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual_title: bool,
    /// Chat creation or the last direct user send, independent of background writes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_user_activity_at: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

fn default_chat_mode() -> String {
    "chat".to_string()
}

fn default_title() -> String {
    "New thread".to_string()
}

impl ConversationMeta {
    pub fn new(conversation_id: &str, project_path: &str) -> Self {
        Self {
            schema_version: crate::CONVERSATION_STATE_SCHEMA_VERSION,
            settings_schema_version: 1,
            revision: 0,
            settings_revision: 0,
            conversation_id: conversation_id.to_string(),
            conversation_handle: String::new(),
            inbox_paused: false,
            instructions: None,
            created_by_conversation_id: None,
            created_by_run_id: None,
            created_by_environment_id: None,

            project_path: project_path.to_string(),
            chat_mode: default_chat_mode(),
            provider: String::new(),
            model: None,
            reasoning_effort: None,
            model_settings: None,
            title: default_title(),
            manual_title: false,
            last_user_activity_at: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }
}

/// One conversation or run transcript turn. Unknown persisted fields are
/// preserved through `extra` so records never lose data on rewrite.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TranscriptTurn {
    pub id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_turn_id: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl TranscriptTurn {
    pub fn turn_kind(&self) -> &str {
        self.kind.as_deref().unwrap_or("message")
    }
}

/// One coalesced transcript segment. The core contract is shared between
/// project chat and run/LLM-node transcripts; scope-specific metadata stays
/// outside these fields (`extra` today, typed boundary metadata for runs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub id: String,
    pub turn_id: String,
    #[serde(default = "unassigned_order")]
    pub order: i64,
    pub kind: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_user_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
    /// The subagent call this segment's agent runs under; absent for the
    /// turn's own agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_call_id: Option<String>,
    /// Run-scope boundary metadata; present only on `boundary` segments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<BoundaryMeta>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn unassigned_order() -> i64 {
    ORDER_UNASSIGNED
}

impl TranscriptSegment {
    pub fn has_unassigned_order(&self) -> bool {
        self.order < 0
    }
}

/// Run-only workflow boundary metadata, quarantined outside the shared
/// segment core.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BoundaryMeta {
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub stage_index: Option<u64>,
    #[serde(default)]
    pub attempt: Option<u64>,
    #[serde(default)]
    pub source_scope: String,
    #[serde(default)]
    pub source_parent_node_id: Option<String>,
    #[serde(default)]
    pub source_flow_name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub ended_at: Option<String>,
    #[serde(default)]
    pub summary: String,
}

/// The canonical durable render state: ordered turns and segments.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    #[serde(default)]
    pub turns: Vec<TranscriptTurn>,
    #[serde(default)]
    pub segments: Vec<TranscriptSegment>,
}

impl Transcript {
    pub fn find_segment(&self, segment_id: &str) -> Option<&TranscriptSegment> {
        self.segments
            .iter()
            .find(|segment| segment.id == segment_id)
    }

    /// A queued message moves to the end whenever it is written, so it
    /// starts, and stays queued, behind the turns that ran before it.
    pub fn upsert_turn(&mut self, turn: TranscriptTurn) {
        match self
            .turns
            .iter()
            .position(|existing| existing.id == turn.id)
        {
            Some(index) if self.turns[index].status == "queued" => {
                self.turns.remove(index);
                self.turns.push(turn);
            }
            Some(index) => self.turns[index] = turn,
            None => self.turns.push(turn),
        }
    }

    pub fn upsert_segment(&mut self, segment: TranscriptSegment) {
        if let Some(existing) = self
            .segments
            .iter_mut()
            .find(|existing| existing.id == segment.id)
        {
            *existing = segment;
        } else {
            self.segments.push(segment);
        }
    }

    /// Next `order` within a turn, matching the historical allocation rule
    /// (max existing order + 1, starting at 1).
    pub fn next_segment_order(&self, turn_id: &str) -> i64 {
        self.segments
            .iter()
            .filter(|segment| segment.turn_id == turn_id)
            .map(|segment| segment.order)
            .max()
            .unwrap_or(0)
            + 1
    }
}

/// Durable artifact records anchored from the transcript by id and kind.
/// Individual artifacts stay schemaless (`Value`) until their own records are
/// typed; the collections are the authority boundary.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConversationArtifacts {
    #[serde(default)]
    pub event_log: Vec<Value>,
    #[serde(default)]
    pub flow_run_requests: Vec<Value>,
    #[serde(default)]
    pub flow_launches: Vec<Value>,
    #[serde(default)]
    pub run_recoveries: Vec<Value>,
}

impl ConversationArtifacts {
    pub fn collection(&self, collection: ArtifactCollection) -> &Vec<Value> {
        match collection {
            ArtifactCollection::FlowRunRequests => &self.flow_run_requests,
            ArtifactCollection::FlowLaunches => &self.flow_launches,
            ArtifactCollection::RunRecoveries => &self.run_recoveries,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactCollection {
    FlowRunRequests,
    FlowLaunches,
    RunRecoveries,
}

impl ArtifactCollection {
    pub fn key(&self) -> &'static str {
        match self {
            Self::FlowRunRequests => "flow_run_requests",
            Self::FlowLaunches => "flow_launches",
            Self::RunRecoveries => "run_recoveries",
        }
    }
}

/// A complete typed view of one conversation's durable state.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationRecord {
    pub meta: ConversationMeta,
    pub transcript: Transcript,
    pub artifacts: ConversationArtifacts,
}

impl ConversationRecord {
    pub fn new(conversation_id: &str, project_path: &str) -> Self {
        Self {
            meta: ConversationMeta::new(conversation_id, project_path),
            transcript: Transcript::default(),
            artifacts: ConversationArtifacts::default(),
        }
    }
}
