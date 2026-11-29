use serde_json::Value;

use crate::request::{Response, ToolCall};

pub const STRUCTURED_OUTPUT_TOOL_NAME: &str = "structured_output";

/// The answer a response gave under a `json_schema` response format: the
/// structured-output tool call some providers answer through, or its text.
pub fn structured_response_text(response: &Response) -> String {
    response
        .tool_calls()
        .into_iter()
        .find(|tool_call| tool_call.name == STRUCTURED_OUTPUT_TOOL_NAME)
        .map(|tool_call| structured_output_tool_call_raw_text(&tool_call))
        .unwrap_or_else(|| response.text())
}

fn structured_output_tool_call_raw_text(tool_call: &ToolCall) -> String {
    if let Some(raw_arguments) = tool_call.raw_arguments.clone() {
        return raw_arguments;
    }
    if let Value::String(raw_arguments) = &tool_call.arguments {
        return raw_arguments.clone();
    }
    serde_json::to_string(&tool_call.arguments).unwrap_or_else(|_| "null".to_string())
}
