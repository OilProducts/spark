#![forbid(unsafe_code)]

//! Spark's direct-API LLM client.
//!
//! [`Client`] routes requests and streams to native provider adapters
//! (OpenAI, Anthropic, Gemini) and OpenAI-compatible adapters (OpenRouter,
//! LiteLLM, custom endpoints) configured from the environment and LLM
//! profiles. The crate also owns the request/response DTOs, the model
//! catalog, provider model discovery, retry and timeout policy, and the HTTP
//! transport those adapters use.

pub mod catalog;
pub mod client;
pub mod env;
pub mod errors;
pub mod events;
pub mod http_transport;
pub mod model_discovery;
pub mod native;
pub mod profiles;
pub mod provider_utils;
pub mod request;
pub mod resolution;
pub mod retry;
pub mod structured;
pub mod timeouts;
pub mod tools;
pub mod usage;

pub use catalog::{
    get_latest_model, get_model_info, list_models, with_thread_catalog, ModelCatalog, ModelInfo,
};
pub use client::{Client, LlmProfileRoute, ProviderAdapter};
pub use env::{ProviderConfig, ProviderEnvironment};
pub use errors::{
    classify_grpc_code, classify_http_status_code, classify_provider_error_message,
    error_from_grpc_code, error_from_status_code, retry_after_from_headers, AdapterError,
    AdapterErrorKind, ProviderError, SDKError, SDKErrorKind,
};
pub use events::{
    managed_stream, stream_events, StreamAccumulator, StreamEvent, StreamEventStream,
    StreamEventType, StreamEvents,
};
pub use http_transport::NativeHttpTransport;
pub use native::openai_compatible::{
    build_openai_compatible_chat_request, build_openai_compatible_chat_stream_request,
    translate_chat_completions_response, translate_chat_completions_response_with_headers,
    translate_chat_completions_stream_response, LiteLLMAdapter, OpenAICompatibleAdapter,
    OpenAICompatibleRequestConfig, OpenRouterAdapter,
};
pub use native::{
    NativeCompleteRequest, NativeCompleteResponse, NativeCompleteTransport, NativeProviderAdapter,
    NativeRequestConfig, NativeStreamBody, NativeStreamChunkResponse, NativeStreamResponse,
};
pub use profiles::{
    get_llm_profile, load_llm_profiles, public_llm_profiles, public_llm_profiles_with_env,
    LlmProfile, LlmProfileConfigurationError, LlmProfileEnvironment, ProcessLlmProfileEnvironment,
    PROFILE_CONFIG_FILE,
};
pub use provider_utils::{
    parse_sse_stream, provider_json_event_name, ProviderStreamPayloadError, ProviderStreamRecord,
    SseParser,
};
pub use request::{
    AudioData, ContentKind, ContentPart, DocumentData, FinishReason, FinishReasonKind, ImageData,
    LlmRequest, LlmResponse, Message, MessageRole, RateLimitInfo, Request, Response,
    ResponseFormat, Role, ThinkingData, ToolCall, ToolCallData, ToolResult, ToolResultData,
    Warning,
};
pub use resolution::{
    resolve_high_level_provider_and_model, ActiveLlmProfile, HighLevelLlmResolutionInputs,
    ModelCapabilities, ResolvedLlmModel, RUNTIME_LAUNCH_MODEL_KEY, RUNTIME_LAUNCH_PROFILE_KEY,
    RUNTIME_LAUNCH_PROVIDER_KEY, RUNTIME_LAUNCH_REASONING_EFFORT_KEY,
};
pub use retry::{
    calculate_retry_delay, is_retryable_error, retry, retry_stream_before_first_event,
    retry_stream_before_first_event_with_hooks, retry_with_hooks, RetryCallback, RetryPolicy,
};
pub use structured::{structured_response_text, STRUCTURED_OUTPUT_TOOL_NAME};
pub use timeouts::{
    abort_error, check_abort, timeout_error, AbortController, AbortSignal, AdapterTimeout,
    IntoAbortReason, TimeoutConfig, DEFAULT_CONNECT_TIMEOUT_SECONDS,
    DEFAULT_REQUEST_TIMEOUT_SECONDS, DEFAULT_STREAM_READ_TIMEOUT_SECONDS,
};
pub use tools::{Tool, ToolChoice, ToolExecuteHandler, ToolInvocation};
pub use usage::Usage;
