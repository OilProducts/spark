//! Typed conversation record model, the app-owned SQLite store, and the
//! single commit boundary.
//!
//! Every conversation entity is a row in the home's conversation database,
//! the only authority for conversation state; attachment bytes are immutable
//! blobs it references. Services change a conversation
//! only through the typed operations on [`crate::ConversationRepository`]
//! (see [`operations`]); each reads, validates and writes current rows in
//! one transaction.

mod attachments;
mod commit;
mod database;
#[cfg(test)]
mod database_tests;
mod execution;
pub mod operations;
mod projection;
mod records;
mod runtime_session;
mod store;
mod tool_output;
mod transient;

pub(crate) use commit::{
    completed_replies, derived_title, parse_json, parse_meta, payload, payloads, Open,
};
pub(crate) use store::remove_dir_if_exists;
pub(crate) use store::{open_executions, EVENT_LOG_COLLECTION};
pub(crate) use tool_output::{
    externalize_segment_tool_output, externalize_tool_output, is_safe_segment_file_id,
};

pub use attachments::{turn_attachment_ids, ConversationAttachment, ATTACHMENTS_DIR_NAME};
pub use commit::{title_from_first_message, ConversationCommit};
pub(crate) use database::open_state_database;
pub use database::{
    CatchUp, ChangeBatch, ChangeScope, CheckpointFault, CheckpointedView, ConversationDatabase,
    ConversationScope, EntityKind, EntityRow, PageCursor, PageRead, ProjectDeletionMarker,
    ReadTransaction, ResetReason, StoredConversation, TurnPage, CATCH_UP_MAX_BYTES,
    CATCH_UP_MAX_ROWS, STATE_DATABASE_FILE_NAME, STATE_DATABASE_SCHEMA_VERSION,
};
pub use execution::ExecutionState;
pub use operations::{
    Accepted, Admission, Answer, AnsweredQuestion, ArtifactChange, ArtifactOutcome,
    ConversationMetadataPatch, Delivery, EventOutcome, ExecutionOutcome, FlowRequestApproval,
    InboxAdmission, InboxEvent, InboxRun, MessageInput, NewInboxEvent, Settlement,
    TERMINAL_RUN_STATUSES,
};
pub use projection::{record_from_snapshot, snapshot_from_record};
pub use records::{
    ArtifactCollection, BoundaryMeta, ConversationArtifacts, ConversationMeta, ConversationRecord,
    Transcript, TranscriptSegment, TranscriptTurn, ORDER_UNASSIGNED,
};
pub use runtime_session::{RuntimeSession, RUNTIME_SESSION_SCHEMA_VERSION};
pub use store::{CommitListener, CommitNotice, ConversationStore, SERVER_LOCK_FILE_NAME};
pub use tool_output::{truncate_utf8, TOOL_OUTPUT_INLINE_LIMIT_BYTES};
pub use transient::{TransientStreamBody, TransientStreamEvent, TRANSIENT_STREAM_EVENT_TYPE};
