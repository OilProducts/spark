#![forbid(unsafe_code)]

//! Spark Workspace services: projects, conversations, triggers
//! and settings, behind the HTTP routes.

pub mod attachments;
pub mod board;
pub mod conversations;
pub mod environments;
pub mod errors;
pub mod live;
pub mod models;
pub mod projects;
pub mod settings;
pub mod triggers;
pub mod utility;

pub use conversations::{
    ConversationDeleteResponse, ConversationRequestUserInputAnswerRequest,
    ConversationSettingsUpdate, ConversationSummary, ConversationTurnRequest,
    PreparedConversationTurn, WorkspaceConversationService,
};
pub use errors::{WorkspaceError, WorkspaceResult};
pub use live::{LiveCursor, LiveEnvelope, LiveQuery, LiveResource, RawLiveQuery};
pub use models::chat_models;
pub use projects::{
    BrowseEntry, BrowseResponse, ProjectMetadata, ProjectRegistrationRequest, ProjectStateUpdate,
    WorkspaceProjectService,
};
pub use settings::workspace_settings;
pub use spark_triggers::{
    DuePollTrigger, DueTriggerTick, SerializedTrigger, TriggerActivationOutcome,
    TriggerCreateRequest, TriggerDeleteResponse, TriggerUpdateRequest, WebhookDispatchOutcome,
    WebhookHandleRequest, WebhookHandleResponse,
};
pub use triggers::WorkspaceTriggerService;
pub mod inbox;
