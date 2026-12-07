//! Tool-output externalization.
//!
//! Durable transcripts store a bounded tool-output preview. Oversized tool
//! outputs live in the `tool_outputs` table in `state.sqlite3`, written in the
//! same transaction as the segment.

use serde_json::{json, Value};

use super::records::TranscriptSegment;

/// Largest tool output stored inline in the durable transcript. Larger outputs
/// are externalized and the inline value becomes a preview of this size.
pub const TOOL_OUTPUT_INLINE_LIMIT_BYTES: usize = 8 * 1024;

/// Truncate an oversized tool output on `segment` for inline storage, returning
/// the full output to store in `tool_outputs`.
///
/// Returns `None` when the segment has no string output, the output fits
/// inline, or the output is already a preview (`output_truncated: true`).
pub(crate) fn take_oversized_tool_output(segment: &mut TranscriptSegment) -> Option<String> {
    let tool_call = segment.tool_call.as_mut().and_then(Value::as_object_mut)?;
    if tool_call.get("output_truncated").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let output = tool_call.get("output").and_then(Value::as_str)?;
    if output.len() <= TOOL_OUTPUT_INLINE_LIMIT_BYTES {
        return None;
    }
    let full = output.to_string();
    let (preview, _) = truncate_utf8(&full, TOOL_OUTPUT_INLINE_LIMIT_BYTES);
    tool_call.insert("output".to_string(), json!(preview));
    tool_call.insert("output_size".to_string(), json!(full.len()));
    tool_call.insert("output_truncated".to_string(), json!(true));
    tool_call.remove("output_artifact");
    Some(full)
}

/// Guard sidecar file names against path traversal. Segment ids are generated
/// from safe alphabets today; anything else stays inline.
pub(crate) fn is_safe_segment_file_id(segment_id: &str) -> bool {
    !segment_id.is_empty()
        && !segment_id.starts_with('.')
        && !segment_id.contains("..")
        && segment_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// Truncate to a UTF-8-safe prefix of at most `byte_limit` bytes. Returns the
/// prefix and whether truncation occurred.
pub fn truncate_utf8(value: &str, byte_limit: usize) -> (String, bool) {
    if value.len() <= byte_limit {
        return (value.to_string(), false);
    }
    let mut end = 0;
    for (index, ch) in value.char_indices() {
        let next = index + ch.len_utf8();
        if next > byte_limit {
            break;
        }
        end = next;
    }
    (value[..end].to_string(), true)
}
