#![forbid(unsafe_code)]

//! Shared Spark primitives.
//!
//! This foundation crate owns runtime paths, settings, source checkout
//! guards, project identity, logging, and turn event boundaries.

pub mod agent_settings;
pub mod debug;
pub mod error;
pub mod events;
pub mod forms;
pub mod logging;
pub mod paths;
pub mod project;
pub mod provider_settings;
pub mod segments;
pub mod settings;
pub mod source_checkout;

pub use error::{Result, SparkCommonError};

/// The current UTC time as RFC 3339 with whole seconds, such as
/// `2030-01-01T10:00:00Z`.
pub fn iso_now() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}
