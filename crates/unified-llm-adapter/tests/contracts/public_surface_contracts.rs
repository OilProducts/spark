use std::collections::BTreeMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use unified_llm_adapter::{
    classify_grpc_code, classify_http_status_code, classify_provider_error_message,
    error_from_grpc_code, error_from_status_code, managed_stream, retry_after_from_headers,
    retry_stream_before_first_event_with_hooks, retry_with_hooks, stream_events,
    structured_response_text, AbortController, AdapterError, AdapterErrorKind, AdapterTimeout,
    AudioData, Client, ContentKind, ContentPart, DocumentData, FinishReason, FinishReasonKind,
    ImageData, Message, NativeRequestConfig, OpenAICompatibleRequestConfig, ProviderAdapter,
    Request, Response, ResponseFormat, RetryPolicy, Role, SDKError, SDKErrorKind, SseParser,
    StreamAccumulator, StreamEvent, StreamEventType, StreamEvents, ThinkingData, Tool, ToolCall,
    ToolCallData, ToolChoice, ToolInvocation, Usage, DEFAULT_CONNECT_TIMEOUT_SECONDS,
    DEFAULT_REQUEST_TIMEOUT_SECONDS, DEFAULT_STREAM_READ_TIMEOUT_SECONDS,
};

#[test]
fn sdk_error_preserves_wire_fields() {
    let canonical = SDKError {
        kind: SDKErrorKind::RateLimit,
        message: "slow down".to_string(),
        provider: Some("openai".to_string()),
        status_code: Some(429),
        error_code: Some("rate_limit".to_string()),
        retryable: true,
        retry_after: Some(7.0),
        raw: Some(json!({"error": {"message": "slow down", "code": "rate_limit"}})),
    };
    assert_eq!(
        serde_json::to_value(&canonical).unwrap(),
        json!({
            "kind": "rate_limit",
            "message": "slow down",
            "provider": "openai",
            "status_code": 429,
            "error_code": "rate_limit",
            "retryable": true,
            "retry_after": 7.0,
            "raw": {"error": {"message": "slow down", "code": "rate_limit"}},
        })
    );
    assert_eq!(
        serde_json::from_value::<AdapterError>(serde_json::to_value(&canonical).unwrap()).unwrap(),
        canonical
    );
}

#[test]
fn sdk_error_kinds_expose_spec_names_and_retry_defaults() {
    let cases = [
        (SDKErrorKind::Provider, "provider", "ProviderError", true),
        (
            SDKErrorKind::Authentication,
            "authentication",
            "AuthenticationError",
            false,
        ),
        (
            SDKErrorKind::AccessDenied,
            "access_denied",
            "AccessDeniedError",
            false,
        ),
        (SDKErrorKind::NotFound, "not_found", "NotFoundError", false),
        (
            SDKErrorKind::InvalidRequest,
            "invalid_request",
            "InvalidRequestError",
            false,
        ),
        (
            SDKErrorKind::RateLimit,
            "rate_limit",
            "RateLimitError",
            true,
        ),
        (SDKErrorKind::Server, "server", "ServerError", true),
        (
            SDKErrorKind::ContentFilter,
            "content_filter",
            "ContentFilterError",
            false,
        ),
        (
            SDKErrorKind::ContextLength,
            "context_length",
            "ContextLengthError",
            false,
        ),
        (
            SDKErrorKind::QuotaExceeded,
            "quota_exceeded",
            "QuotaExceededError",
            false,
        ),
        (
            SDKErrorKind::RequestTimeout,
            "request_timeout",
            "RequestTimeoutError",
            false,
        ),
        (SDKErrorKind::Abort, "abort", "AbortError", false),
        (SDKErrorKind::Network, "network", "NetworkError", true),
        (SDKErrorKind::Stream, "stream", "StreamError", true),
        (
            SDKErrorKind::InvalidToolCall,
            "invalid_tool_call",
            "InvalidToolCallError",
            false,
        ),
        (
            SDKErrorKind::UnsupportedToolChoice,
            "unsupported_tool_choice",
            "UnsupportedToolChoiceError",
            false,
        ),
        (
            SDKErrorKind::NoObjectGenerated,
            "no_object_generated",
            "NoObjectGeneratedError",
            false,
        ),
        (
            SDKErrorKind::Configuration,
            "configuration",
            "ConfigurationError",
            false,
        ),
    ];

    for (kind, wire_value, spec_name, retryable) in cases {
        assert_eq!(serde_json::to_value(kind).unwrap(), json!(wire_value));
        assert_eq!(kind.spec_error_name(), spec_name);
        assert_eq!(kind.default_retryable(), retryable);
        assert_eq!(SDKError::new(kind, "boom").retryable, retryable);
    }
}

#[test]
fn provider_error_classifiers_preserve_metadata_and_raw_payloads() {
    let message_cases = [
        ("model does not exist", None, SDKErrorKind::NotFound),
        ("invalid key provided", None, SDKErrorKind::Authentication),
        ("permission denied", None, SDKErrorKind::AccessDenied),
        (
            "too many tokens in prompt",
            None,
            SDKErrorKind::ContextLength,
        ),
        (
            "content filter safety block",
            None,
            SDKErrorKind::ContentFilter,
        ),
        ("quota exceeded", None, SDKErrorKind::QuotaExceeded),
        ("", Some("insufficient_quota"), SDKErrorKind::QuotaExceeded),
    ];
    for (message, error_code, expected) in message_cases {
        assert_eq!(
            classify_provider_error_message(Some(message), error_code),
            Some(expected)
        );
    }

    let http_cases = [
        (400, SDKErrorKind::InvalidRequest),
        (401, SDKErrorKind::Authentication),
        (403, SDKErrorKind::AccessDenied),
        (404, SDKErrorKind::NotFound),
        (408, SDKErrorKind::RequestTimeout),
        (413, SDKErrorKind::ContextLength),
        (422, SDKErrorKind::InvalidRequest),
        (429, SDKErrorKind::RateLimit),
        (500, SDKErrorKind::Server),
        (599, SDKErrorKind::Server),
    ];
    for (status_code, expected) in http_cases {
        assert_eq!(classify_http_status_code(Some(status_code)), expected);
    }

    let grpc_cases = [
        ("NOT_FOUND", SDKErrorKind::NotFound),
        ("INVALID_ARGUMENT", SDKErrorKind::InvalidRequest),
        ("UNAUTHENTICATED", SDKErrorKind::Authentication),
        ("PERMISSION_DENIED", SDKErrorKind::AccessDenied),
        ("RESOURCE_EXHAUSTED", SDKErrorKind::RateLimit),
        ("UNAVAILABLE", SDKErrorKind::Server),
        ("DEADLINE_EXCEEDED", SDKErrorKind::RequestTimeout),
        ("INTERNAL", SDKErrorKind::Server),
    ];
    for (grpc_code, expected) in grpc_cases {
        assert_eq!(classify_grpc_code(Some(grpc_code)), expected);
    }
    assert_eq!(
        classify_grpc_code(Some("google.rpc.Code.RESOURCE_EXHAUSTED")),
        SDKErrorKind::RateLimit
    );

    let headers = BTreeMap::from([("Retry-After".to_string(), "7".to_string())]);
    let raw = json!({
        "error": {
            "message": "slow down",
            "status": "RESOURCE_EXHAUSTED",
            "code": 429
        }
    });
    let error = error_from_status_code(
        Some(400),
        "",
        Some("gemini"),
        None,
        retry_after_from_headers(&headers),
        Some(raw.clone()),
    );
    assert_eq!(error.kind, SDKErrorKind::RateLimit);
    assert_eq!(error.message, "slow down");
    assert_eq!(error.provider.as_deref(), Some("gemini"));
    assert_eq!(error.status_code, Some(400));
    assert_eq!(error.error_code.as_deref(), Some("RESOURCE_EXHAUSTED"));
    assert_eq!(error.retry_after, Some(7.0));
    assert_eq!(error.raw, Some(raw));
    assert!(error.retryable);

    let content_filter = error_from_grpc_code(
        "INVALID_ARGUMENT",
        "content filter safety block",
        Some("gemini"),
        None,
        None,
    );
    assert_eq!(content_filter.kind, SDKErrorKind::ContentFilter);
    assert_eq!(
        content_filter.error_code.as_deref(),
        Some("INVALID_ARGUMENT")
    );
    assert!(!content_filter.retryable);

    let timeout = error_from_status_code(
        Some(408),
        "request timed out",
        Some("openai"),
        None,
        None,
        None,
    );
    assert_eq!(timeout.kind, SDKErrorKind::RequestTimeout);
    assert!(!timeout.retryable);

    let configuration = SDKError::new(SDKErrorKind::Configuration, "missing API key");
    assert!(!configuration.retryable);
}

#[test]
fn retry_policy_calculates_delays_and_invokes_observable_callbacks() {
    let callback_events = Arc::new(Mutex::new(Vec::new()));
    let policy = RetryPolicy {
        max_retries: 2,
        jitter: true,
        ..RetryPolicy::default()
    }
    .with_on_retry({
        let callback_events = Arc::clone(&callback_events);
        move |error, attempt, delay| {
            callback_events.lock().expect("callback events").push((
                error.kind,
                error.message.clone(),
                attempt,
                delay,
            ));
        }
    });
    let mut calls = 0;
    let mut sleep_durations = Vec::new();

    let result = retry_with_hooks(
        &policy,
        || {
            calls += 1;
            if calls < 3 {
                Err(retryable_rate_limit_error("slow down"))
            } else {
                Ok("ok")
            }
        },
        || 1.0,
        |delay| sleep_durations.push(delay),
    )
    .unwrap();

    assert_eq!(result, "ok");
    assert_eq!(calls, 3);
    assert_eq!(sleep_durations, vec![1.0, 2.0]);
    assert_eq!(
        callback_events.lock().expect("callback events").clone(),
        vec![
            (AdapterErrorKind::RateLimit, "slow down".to_string(), 0, 1.0),
            (AdapterErrorKind::RateLimit, "slow down".to_string(), 1, 2.0),
        ]
    );

    assert_eq!(
        RetryPolicy::default().calculate_delay(0, None, Some(0.1)),
        Some(0.5)
    );
    assert_eq!(
        RetryPolicy::default().calculate_delay(0, None, Some(2.0)),
        Some(1.5)
    );
    assert_eq!(
        RetryPolicy::default().calculate_delay(10, None, Some(1.0)),
        Some(60.0)
    );
}

#[test]
fn retry_policy_preserves_retry_after_cutoffs_and_zero_retry_budget() {
    let policy = RetryPolicy {
        jitter: false,
        ..RetryPolicy::default()
    };
    let mut short_retry_after = retryable_rate_limit_error("retry soon");
    short_retry_after.retry_after = Some(12.5);
    let mut long_retry_after = retryable_rate_limit_error("retry too late");
    long_retry_after.retry_after = Some(61.0);

    assert_eq!(
        policy.calculate_delay(0, Some(&short_retry_after), None),
        Some(12.5)
    );
    assert_eq!(
        policy.calculate_delay(0, Some(&long_retry_after), None),
        None
    );

    let mut cutoff_calls = 0;
    let cutoff_result: Result<(), AdapterError> = retry_with_hooks(
        &policy,
        || {
            cutoff_calls += 1;
            Err(long_retry_after.clone())
        },
        || 1.0,
        |_| panic!("Retry-After above max_delay must not sleep"),
    );
    let cutoff_error = cutoff_result.unwrap_err();
    assert_eq!(cutoff_calls, 1);
    assert_eq!(cutoff_error.retry_after, Some(61.0));

    let zero_budget = RetryPolicy {
        max_retries: 0,
        jitter: false,
        ..RetryPolicy::default()
    };
    let mut zero_budget_calls = 0;
    let zero_budget_result: Result<(), AdapterError> = retry_with_hooks(
        &zero_budget,
        || {
            zero_budget_calls += 1;
            Err(retryable_rate_limit_error("no retry"))
        },
        || 1.0,
        |_| panic!("max_retries=0 must not sleep"),
    );
    assert_eq!(zero_budget_calls, 1);
    assert_eq!(zero_budget_result.unwrap_err().message, "no retry");

    let timeout = AdapterError::new(AdapterErrorKind::RequestTimeout, "timed out");
    assert!(!timeout.retryable);
    let mut timeout_calls = 0;
    let timeout_result: Result<(), AdapterError> = retry_with_hooks(
        &RetryPolicy {
            max_retries: 1,
            jitter: false,
            ..RetryPolicy::default()
        },
        || {
            timeout_calls += 1;
            Err(timeout.clone())
        },
        || 1.0,
        |_| panic!("non-retryable timeout must not sleep"),
    );
    assert_eq!(timeout_calls, 1);
    assert_eq!(
        timeout_result.unwrap_err().kind,
        AdapterErrorKind::RequestTimeout
    );
}

#[test]
fn retry_stream_helper_only_reissues_before_first_yielded_event() {
    let opens = Arc::new(Mutex::new(0));
    let abandoned_closes = Arc::new(Mutex::new(0));
    let mut stream = retry_stream_before_first_event_with_hooks(
        RetryPolicy {
            max_retries: 1,
            jitter: false,
            ..RetryPolicy::default()
        },
        {
            let opens = Arc::clone(&opens);
            let abandoned_closes = Arc::clone(&abandoned_closes);
            move || {
                let mut opens = opens.lock().expect("open count");
                *opens += 1;
                if *opens == 1 {
                    let abandoned_closes = Arc::clone(&abandoned_closes);
                    Ok(managed_stream(
                        vec![Err(retryable_rate_limit_error("first event failed"))].into_iter(),
                        move || {
                            *abandoned_closes.lock().expect("abandoned close count") += 1;
                            Ok(())
                        },
                    ))
                } else {
                    Ok(stream_events(
                        vec![Ok(StreamEvent::text_delta("after retry"))].into_iter(),
                    ))
                }
            }
        },
        || 1.0,
        |_| {},
    )
    .unwrap();
    let events = stream.by_ref().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(events, vec![StreamEvent::text_delta("after retry")]);
    assert_eq!(*opens.lock().expect("open count"), 2);
    assert_eq!(*abandoned_closes.lock().expect("abandoned close count"), 1);

    let post_partial_opens = Arc::new(Mutex::new(0));
    let mut post_partial_stream = retry_stream_before_first_event_with_hooks(
        RetryPolicy {
            max_retries: 1,
            jitter: false,
            ..RetryPolicy::default()
        },
        {
            let post_partial_opens = Arc::clone(&post_partial_opens);
            move || {
                let mut opens = post_partial_opens.lock().expect("open count");
                *opens += 1;
                Ok(stream_events(
                    vec![
                        Ok(StreamEvent::text_delta("partial")),
                        Err(retryable_rate_limit_error("after partial")),
                    ]
                    .into_iter(),
                ))
            }
        },
        || 1.0,
        |_| panic!("post-partial stream errors must not be retried"),
    )
    .unwrap();

    assert_eq!(
        post_partial_stream.next().expect("partial event").unwrap(),
        StreamEvent::text_delta("partial")
    );
    let error = post_partial_stream
        .next()
        .expect("post-partial stream error")
        .unwrap_err();
    assert_eq!(error.message, "after partial");
    assert!(post_partial_stream.next().is_none());
    assert_eq!(*post_partial_opens.lock().expect("open count"), 1);
}

#[test]
fn response_defaults_are_required_in_public_serialization_contract() {
    let response = Response::default();
    assert_eq!(response.finish_reason, FinishReason::Other);
    assert_eq!(response.usage, Usage::default());

    let serialized = serde_json::to_value(&response).unwrap();
    assert!(serialized.get("finish_reason").is_some());
    assert!(serialized.get("usage").is_some());
    assert_eq!(serialized["finish_reason"]["reason"], "other");
    assert_eq!(serialized["usage"]["total_tokens"], 0);

    let deserialized: Response = serde_json::from_value(json!({
        "id": "resp-with-defaults",
        "message": {
            "role": "assistant",
            "content": []
        }
    }))
    .unwrap();
    assert_eq!(deserialized.finish_reason, FinishReason::Other);
    assert_eq!(deserialized.usage, Usage::default());
}

#[test]
fn stream_event_uses_canonical_wire_fields_and_preserves_custom_types() {
    let event = StreamEvent {
        r#type: StreamEventType::Custom("provider.chunk".to_string()),
        delta: Some("visible".to_string()),
        text_id: Some("text-1".to_string()),
        reasoning_delta: Some("private".to_string()),
        thinking: None,
        tool_call: Some(ToolCall {
            id: "call-1".to_string(),
            name: "lookup".to_string(),
            arguments: json!({"city": "NYC"}),
            raw_arguments: Some("{\"city\":\"NYC\"}".to_string()),
            r#type: "function".to_string(),
        }),
        finish_reason: Some(FinishReason::Stop),
        usage: Some(Usage {
            input_tokens: 3,
            output_tokens: 4,
            total_tokens: 7,
            ..Usage::default()
        }),
        response: Some(Response::from_text("done")),
        error: Some(unified_llm_adapter::AdapterError::new(
            unified_llm_adapter::AdapterErrorKind::Stream,
            "stream failed",
        )),
        raw: Some(json!({"provider": true})),
    };

    let serialized = serde_json::to_value(&event).unwrap();
    assert_eq!(serialized["type"], "provider.chunk");
    assert_eq!(serialized["delta"], "visible");
    assert_eq!(serialized["text_id"], "text-1");
    assert_eq!(serialized["reasoning_delta"], "private");
    assert_eq!(
        serialized["tool_call"],
        json!({
            "id": "call-1",
            "name": "lookup",
            "arguments": {"city": "NYC"},
            "raw_arguments": "{\"city\":\"NYC\"}",
            "type": "function"
        })
    );
    let parsed_arguments_call = ToolCall::new("call-2", "lookup", json!({"city": "NYC"}));
    assert_eq!(
        serde_json::to_value(parsed_arguments_call)
            .unwrap()
            .get("raw_arguments"),
        Some(&Value::Null)
    );
    assert_eq!(
        serde_json::to_value(unified_llm_adapter::ToolResult::success(
            "call-1",
            json!({"ok": true})
        ))
        .unwrap(),
        json!({"tool_call_id": "call-1", "content": {"ok": true}, "is_error": false})
    );
    assert!(serialized.get("event_type").is_none());
    assert!(serialized.get("text").is_none());
    assert!(serialized.get("reasoning").is_none());

    let round_tripped: StreamEvent = serde_json::from_value(serialized).unwrap();
    assert_eq!(round_tripped, event);
}

#[test]
fn shared_sse_parser_handles_split_chunks_and_provider_json_event_fields() {
    let mut parser = SseParser::default();
    let mut records = parser.push_str("event: sse.name\n");
    records.extend(parser.push_str("data: {\"event\":\"payload.name\","));
    records.extend(parser.push_str("\"ok\":true}\n\n"));
    records.extend(parser.finish());

    assert_eq!(records.len(), 1);
    assert_eq!(records[0].sse_event.as_deref(), Some("sse.name"));
    assert_eq!(records[0].json_event.as_deref(), Some("payload.name"));
    assert_eq!(records[0].event.as_deref(), Some("payload.name"));
    assert_eq!(records[0].payload.as_ref().unwrap()["ok"], json!(true));
}

#[test]
fn stream_accumulator_consumes_canonical_event_fields() {
    let tool_call = ToolCall {
        id: "call-1".to_string(),
        name: "weather".to_string(),
        arguments: json!({"city": "NYC"}),
        raw_arguments: None,
        r#type: "function".to_string(),
    };
    let mut tool_event = StreamEvent::new(StreamEventType::ToolCallEnd);
    tool_event.tool_call = Some(tool_call.clone());

    let mut accumulator = StreamAccumulator::default();
    accumulator.push(StreamEvent::provider_event(json!({"kind": "provider"})));
    accumulator.push(StreamEvent::text_delta("hello "));
    accumulator.push(StreamEvent::text_delta("world"));
    accumulator.push(StreamEvent::reasoning_delta("private "));
    accumulator.push(StreamEvent::reasoning_delta("plan"));
    accumulator.push(tool_event);
    accumulator.push(StreamEvent::finish(
        FinishReason::Stop,
        Some(Usage {
            input_tokens: 2,
            output_tokens: 5,
            ..Usage::default()
        }),
    ));

    assert_eq!(accumulator.final_text, "hello world");
    assert_eq!(accumulator.reasoning_text, "private plan");
    assert_eq!(accumulator.tool_calls, vec![tool_call]);
    assert_eq!(
        accumulator.raw_provider_events,
        vec![json!({"kind": "provider"})]
    );
    assert_eq!(accumulator.finish_reason, Some(FinishReason::Stop));
    assert_eq!(accumulator.usage.unwrap().total_tokens, 7);
}

#[test]
fn stream_accumulator_rebuilds_lifecycle_response_and_enriches_finish_event() {
    let tool_call = ToolCall {
        id: "call-weather".to_string(),
        name: "weather".to_string(),
        arguments: json!({"city": "Paris"}),
        raw_arguments: Some("{\"city\":\"Paris\"}".to_string()),
        r#type: "function".to_string(),
    };
    let events = vec![
        StreamEvent {
            r#type: StreamEventType::StreamStart,
            raw: Some(json!({"event": "start"})),
            ..StreamEvent::new(StreamEventType::StreamStart)
        },
        StreamEvent::new(StreamEventType::TextStart),
        StreamEvent::text_delta("Hel"),
        StreamEvent::text_delta("lo"),
        StreamEvent {
            r#type: StreamEventType::TextEnd,
            delta: Some("Hello".to_string()),
            ..StreamEvent::new(StreamEventType::TextEnd)
        },
        StreamEvent::new(StreamEventType::ReasoningStart),
        StreamEvent::reasoning_delta("private "),
        StreamEvent {
            r#type: StreamEventType::ReasoningEnd,
            reasoning_delta: Some("private plan".to_string()),
            ..StreamEvent::new(StreamEventType::ReasoningEnd)
        },
        StreamEvent {
            r#type: StreamEventType::ToolCallStart,
            tool_call: Some(tool_call.clone()),
            ..StreamEvent::new(StreamEventType::ToolCallStart)
        },
        StreamEvent {
            r#type: StreamEventType::ToolCallEnd,
            tool_call: Some(tool_call.clone()),
            ..StreamEvent::new(StreamEventType::ToolCallEnd)
        },
        StreamEvent {
            r#type: StreamEventType::ProviderEvent,
            raw: Some(json!({"event": "provider"})),
            ..StreamEvent::new(StreamEventType::ProviderEvent)
        },
        StreamEvent::finish(
            FinishReason::Stop,
            Some(Usage {
                input_tokens: 4,
                output_tokens: 2,
                ..Usage::default()
            }),
        ),
    ];

    let accumulator = StreamAccumulator::from_events(events.clone());

    assert_eq!(accumulator.final_text, "Hello");
    assert_eq!(accumulator.reasoning_text, "private plan");
    assert_eq!(accumulator.tool_calls, vec![tool_call.clone()]);
    assert_eq!(accumulator.finish_reason, Some(FinishReason::Stop));
    assert_eq!(accumulator.usage.as_ref().unwrap().total_tokens, 6);
    assert_eq!(accumulator.response.text(), "Hello");
    assert_eq!(
        accumulator.response.reasoning().as_deref(),
        Some("private plan")
    );
    assert_eq!(accumulator.response.tool_calls(), vec![tool_call]);
    assert_eq!(
        accumulator.raw_provider_events,
        vec![json!({"event": "start"}), json!({"event": "provider"})]
    );
    let finish_event = accumulator.finish_event.expect("finish event");
    assert_eq!(finish_event.r#type, StreamEventType::Finish);
    assert_eq!(
        finish_event.response.expect("finish response").text(),
        "Hello"
    );
    assert_eq!(finish_event.usage.expect("finish usage").total_tokens, 6);
}

#[test]
fn stream_accumulator_merges_split_response_usage_and_updates_stored_finish_event() {
    let events = vec![
        StreamEvent {
            r#type: StreamEventType::StreamStart,
            response: Some(Response {
                usage: Usage {
                    input_tokens: 4,
                    cache_read_tokens: Some(2),
                    ..Usage::default()
                },
                ..Response::default()
            }),
            ..StreamEvent::new(StreamEventType::StreamStart)
        },
        StreamEvent::text_delta("complete text"),
        StreamEvent {
            r#type: StreamEventType::Finish,
            finish_reason: Some(FinishReason::Stop),
            response: Some(Response {
                usage: Usage {
                    output_tokens: 7,
                    reasoning_tokens: Some(3),
                    ..Usage::default()
                },
                ..Response::default()
            }),
            ..StreamEvent::new(StreamEventType::Finish)
        },
    ];

    let accumulator = StreamAccumulator::from_events(events);
    let usage = accumulator.usage.as_ref().expect("merged usage");

    assert_eq!(usage.input_tokens, 4);
    assert_eq!(usage.output_tokens, 7);
    assert_eq!(usage.total_tokens, 11);
    assert_eq!(usage.cache_read_tokens, Some(2));
    assert_eq!(usage.reasoning_tokens, Some(3));
    assert_eq!(accumulator.response.usage, *usage);

    let finish_event = accumulator.finish_event.as_ref().expect("finish event");
    assert_eq!(finish_event.usage.as_ref(), Some(usage));
    assert_eq!(finish_event.response.as_ref().unwrap().usage, *usage);
    let stored_finish = accumulator.events.last().expect("stored finish event");
    assert_eq!(stored_finish.r#type, StreamEventType::Finish);
    assert_eq!(stored_finish.usage.as_ref(), Some(usage));
    assert_eq!(stored_finish.response.as_ref().unwrap().usage, *usage);
}

#[test]
fn stream_accumulator_correlates_interleaved_lifecycles_by_stable_ids() {
    let mut events = Vec::new();
    events.push(StreamEvent {
        r#type: StreamEventType::TextStart,
        text_id: Some("text-main".to_string()),
        ..StreamEvent::new(StreamEventType::TextStart)
    });
    events.push(StreamEvent {
        text_id: Some("text-main".to_string()),
        ..StreamEvent::text_delta("Hel")
    });
    events.push(StreamEvent {
        r#type: StreamEventType::ToolCallStart,
        tool_call: Some(ToolCall {
            id: "call-weather".to_string(),
            name: "weather".to_string(),
            arguments: json!(""),
            raw_arguments: Some(String::new()),
            r#type: "function".to_string(),
        }),
        ..StreamEvent::new(StreamEventType::ToolCallStart)
    });
    events.push(StreamEvent {
        r#type: StreamEventType::ToolCallStart,
        tool_call: Some(ToolCall {
            id: "call-search".to_string(),
            name: "search".to_string(),
            arguments: json!(""),
            raw_arguments: Some(String::new()),
            r#type: "function".to_string(),
        }),
        ..StreamEvent::new(StreamEventType::ToolCallStart)
    });
    events.push(StreamEvent {
        r#type: StreamEventType::ToolCallDelta,
        tool_call: Some(ToolCall {
            id: "call-weather".to_string(),
            name: String::new(),
            arguments: json!("{\"city\":"),
            raw_arguments: Some("{\"city\":".to_string()),
            r#type: "function".to_string(),
        }),
        ..StreamEvent::new(StreamEventType::ToolCallDelta)
    });
    events.push(StreamEvent {
        text_id: Some("text-main".to_string()),
        ..StreamEvent::text_delta("lo ")
    });
    events.push(StreamEvent {
        r#type: StreamEventType::ToolCallDelta,
        tool_call: Some(ToolCall {
            id: "call-search".to_string(),
            name: String::new(),
            arguments: json!("{\"query\":"),
            raw_arguments: Some("{\"query\":".to_string()),
            r#type: "function".to_string(),
        }),
        ..StreamEvent::new(StreamEventType::ToolCallDelta)
    });
    events.push(StreamEvent {
        r#type: StreamEventType::ToolCallDelta,
        tool_call: Some(ToolCall {
            id: "call-weather".to_string(),
            name: String::new(),
            arguments: json!("\"Paris\"}"),
            raw_arguments: Some("\"Paris\"}".to_string()),
            r#type: "function".to_string(),
        }),
        ..StreamEvent::new(StreamEventType::ToolCallDelta)
    });
    events.push(StreamEvent {
        text_id: Some("text-main".to_string()),
        ..StreamEvent::text_delta("world")
    });
    events.push(StreamEvent {
        r#type: StreamEventType::ToolCallEnd,
        tool_call: Some(ToolCall {
            id: "call-weather".to_string(),
            name: String::new(),
            arguments: json!(""),
            raw_arguments: Some(String::new()),
            r#type: "function".to_string(),
        }),
        ..StreamEvent::new(StreamEventType::ToolCallEnd)
    });
    events.push(StreamEvent {
        r#type: StreamEventType::ToolCallDelta,
        tool_call: Some(ToolCall {
            id: "call-search".to_string(),
            name: String::new(),
            arguments: json!("\"rust\"}"),
            raw_arguments: Some("\"rust\"}".to_string()),
            r#type: "function".to_string(),
        }),
        ..StreamEvent::new(StreamEventType::ToolCallDelta)
    });
    events.push(StreamEvent {
        r#type: StreamEventType::TextEnd,
        text_id: Some("text-main".to_string()),
        ..StreamEvent::new(StreamEventType::TextEnd)
    });
    events.push(StreamEvent {
        r#type: StreamEventType::ToolCallEnd,
        tool_call: Some(ToolCall {
            id: "call-search".to_string(),
            name: String::new(),
            arguments: json!(""),
            raw_arguments: Some(String::new()),
            r#type: "function".to_string(),
        }),
        ..StreamEvent::new(StreamEventType::ToolCallEnd)
    });
    events.push(StreamEvent::finish(FinishReason::ToolCalls, None));

    let accumulator = StreamAccumulator::from_events(events.clone());
    let only_text_deltas = events
        .iter()
        .filter(|event| event.r#type == StreamEventType::TextDelta)
        .filter_map(|event| event.delta.as_deref())
        .collect::<String>();

    assert_eq!(only_text_deltas, "Hello world");
    assert_eq!(accumulator.final_text, only_text_deltas);
    assert_eq!(accumulator.response.text(), "Hello world");
    assert_eq!(accumulator.tool_calls.len(), 2);
    assert_eq!(accumulator.tool_calls[0].id, "call-weather");
    assert_eq!(
        accumulator.tool_calls[0].raw_arguments.as_deref(),
        Some("{\"city\":\"Paris\"}")
    );
    assert_eq!(accumulator.tool_calls[1].id, "call-search");
    assert_eq!(
        accumulator.tool_calls[1].raw_arguments.as_deref(),
        Some("{\"query\":\"rust\"}")
    );
}

#[test]
fn stream_accumulator_reasoning_lifecycle_is_sequential_without_ids() {
    let events = vec![
        StreamEvent::new(StreamEventType::ReasoningStart),
        StreamEvent::reasoning_delta("first "),
        StreamEvent {
            r#type: StreamEventType::ReasoningEnd,
            reasoning_delta: Some("first thought".to_string()),
            ..StreamEvent::new(StreamEventType::ReasoningEnd)
        },
        StreamEvent::new(StreamEventType::ReasoningStart),
        StreamEvent::reasoning_delta(" second"),
        StreamEvent::new(StreamEventType::ReasoningEnd),
        StreamEvent::finish(FinishReason::Stop, None),
    ];

    let accumulator = StreamAccumulator::from_events(events);

    assert_eq!(accumulator.reasoning_text, "first thought second");
    assert_eq!(
        accumulator.response.reasoning().as_deref(),
        Some("first thought second")
    );
}

#[test]
fn managed_streams_can_be_explicitly_closed_or_closed_on_drop() {
    let explicit_close_calls = Arc::new(Mutex::new(0));
    let mut stream = managed_stream(std::iter::empty(), {
        let explicit_close_calls = Arc::clone(&explicit_close_calls);
        move || {
            *explicit_close_calls.lock().expect("close count") += 1;
            Ok(())
        }
    });

    stream.close().unwrap();
    drop(stream);
    assert_eq!(*explicit_close_calls.lock().expect("close count"), 1);

    let drop_close_calls = Arc::new(Mutex::new(0));
    {
        let _stream = managed_stream(std::iter::empty(), {
            let drop_close_calls = Arc::clone(&drop_close_calls);
            move || {
                *drop_close_calls.lock().expect("drop close count") += 1;
                Ok(())
            }
        });
    }
    assert_eq!(*drop_close_calls.lock().expect("drop close count"), 1);
}

#[test]
fn response_format_uses_spec_wire_values() {
    assert_eq!(
        serde_json::to_value(ResponseFormat::Text).unwrap(),
        json!({"type": "text"})
    );
    assert_eq!(
        serde_json::to_value(ResponseFormat::JsonObject).unwrap(),
        json!({"type": "json"})
    );
    let schema = json!({"name": "Decision", "schema": {"type": "object"}});
    let format = ResponseFormat::JsonSchema {
        json_schema: schema.clone(),
        strict: true,
    };
    let wire_format = json!({"type": "json_schema", "json_schema": schema, "strict": true});
    assert_eq!(serde_json::to_value(&format).unwrap(), wire_format);
    assert_eq!(
        serde_json::from_value::<ResponseFormat>(wire_format).unwrap(),
        format
    );

    assert_eq!(
        serde_json::from_value::<ResponseFormat>(json!({"type": "json"})).unwrap(),
        ResponseFormat::JsonObject
    );
    assert_eq!(
        serde_json::from_value::<ResponseFormat>(json!({"type": "json_object"})).unwrap(),
        ResponseFormat::JsonObject
    );
}

#[test]
fn provider_adapter_registration_uses_rust_trait_objects_and_lifecycle_hooks() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let default_adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("default", Arc::clone(&calls)));
    let explicit_adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("explicit", Arc::clone(&calls)));
    let client = Client::from_adapters(
        vec![Arc::clone(&default_adapter), Arc::clone(&explicit_adapter)],
        Some("DEFAULT"),
    )
    .unwrap();

    let names = client.provider_names().collect::<Vec<_>>();
    assert_eq!(names, vec!["default", "explicit"]);
    assert_eq!(
        call_log(&calls),
        vec!["initialize:default", "initialize:explicit"]
    );

    let response = client
        .complete(Request {
            model: "model-default".to_string(),
            messages: vec![Message::user("hello")],
            ..Request::default()
        })
        .unwrap();
    assert_eq!(response.provider, "default");
    assert_eq!(response.model, "model-default");
    assert_eq!(response.text(), "default complete");

    let stream = client
        .stream(Request {
            model: "model-explicit".to_string(),
            provider: Some("EXPLICIT".to_string()),
            messages: vec![Message::user("hello")],
            ..Request::default()
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(stream, vec![StreamEvent::text_delta("explicit stream")]);
    assert!(client
        .supports_tool_choice("auto", Some("explicit"))
        .unwrap());
    assert!(!client
        .supports_tool_choice("required", Some("explicit"))
        .unwrap());

    client.close().unwrap();
    assert_eq!(
        call_log(&calls),
        vec![
            "initialize:default",
            "initialize:explicit",
            "complete:default:model-default",
            "stream:explicit:model-explicit",
            "supports_tool_choice:explicit:auto",
            "supports_tool_choice:explicit:required",
            "close:explicit",
            "close:default",
        ]
    );
}

#[test]
fn low_level_client_rejects_malformed_named_tool_choice_but_defers_unsupported_modes() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("default", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], Some("default")).unwrap();

    let error = client
        .complete(Request {
            model: "tool-model".to_string(),
            messages: vec![Message::user("hello")],
            tools: vec![Tool::passive("lookup").unwrap()],
            tool_choice: Some(ToolChoice {
                mode: "named".to_string(),
                tool_name: None,
            }),
            ..Request::default()
        })
        .unwrap_err();

    assert_eq!(error.kind, AdapterErrorKind::InvalidRequest);
    assert!(error
        .message
        .contains("named tool_choice requires tool_name"));
    assert_eq!(call_log(&calls), vec!["initialize:default"]);

    let response = client
        .complete(Request {
            model: "tool-model".to_string(),
            messages: vec![Message::user("hello")],
            tool_choice: Some(ToolChoice {
                mode: "provider_native".to_string(),
                tool_name: None,
            }),
            ..Request::default()
        })
        .unwrap();

    assert_eq!(response.text(), "default complete");
    assert_eq!(
        call_log(&calls),
        vec!["initialize:default", "complete:default:tool-model"]
    );
}

#[test]
fn low_level_client_complete_and_stream_do_not_retry_retryable_adapter_errors() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(RetryableErrorAdapter {
        calls: Arc::clone(&calls),
    });
    let client = Client::from_adapters(vec![adapter], Some("retryable")).unwrap();
    let request = Request {
        model: "retry-model".to_string(),
        messages: vec![Message::user("hello")],
        ..Request::default()
    };

    let complete_error = client.complete(request.clone()).unwrap_err();
    let stream_error = match client.stream(request) {
        Ok(_) => panic!("low-level stream must surface the first adapter error"),
        Err(error) => error,
    };

    assert_eq!(complete_error.kind, AdapterErrorKind::RateLimit);
    assert_eq!(stream_error.kind, AdapterErrorKind::RateLimit);
    assert_eq!(
        call_log(&calls),
        vec![
            "complete:retryable:retry-model",
            "stream:retryable:retry-model"
        ]
    );
}

#[test]
fn adapter_timeout_defaults_are_observable_without_live_providers() {
    let adapter_timeout = AdapterTimeout::default();
    assert_eq!(adapter_timeout.connect, DEFAULT_CONNECT_TIMEOUT_SECONDS);
    assert_eq!(adapter_timeout.request, DEFAULT_REQUEST_TIMEOUT_SECONDS);
    assert_eq!(
        adapter_timeout.stream_read,
        DEFAULT_STREAM_READ_TIMEOUT_SECONDS
    );
    assert_eq!(NativeRequestConfig::default().timeout, adapter_timeout);
    assert_eq!(
        OpenAICompatibleRequestConfig::default().timeout,
        adapter_timeout
    );
}

#[test]
fn tool_invocation_carries_same_abort_signal_without_keyword_introspection() {
    let controller = AbortController::new();
    let signal = controller.signal();
    let tool_call = ToolCall {
        id: "call-1".to_string(),
        name: "lookup".to_string(),
        arguments: json!({"city": "Paris"}),
        raw_arguments: None,
        r#type: "function".to_string(),
    };
    let invocation = ToolInvocation::new(
        tool_call.clone(),
        vec![Message::user("weather?")],
        Some(signal.clone()),
    );

    assert_eq!(invocation.tool_call, tool_call);
    assert_eq!(invocation.tool_call_id, "call-1");
    assert_eq!(invocation.arguments, json!({"city": "Paris"}));
    assert_eq!(invocation.messages, vec![Message::user("weather?")]);
    assert_eq!(invocation.abort_signal, Some(signal));
    assert!(invocation.check_abort().is_ok());

    controller.abort("tool cancelled");
    let error = invocation.check_abort().unwrap_err();
    assert_eq!(error.kind, AdapterErrorKind::Abort);
    assert_eq!(error.message, "tool cancelled");
}

#[test]
fn client_from_env_map_registers_providers_in_fixed_order_and_selects_default() {
    let env = BTreeMap::from([
        ("ANTHROPIC_API_KEY".to_string(), "anthropic-key".to_string()),
        ("GEMINI_API_KEY".to_string(), "gemini-key".to_string()),
        (
            "LITELLM_BASE_URL".to_string(),
            "https://litellm.example".to_string(),
        ),
        ("OPENAI_API_KEY".to_string(), "openai-key".to_string()),
        (
            "OPENAI_COMPATIBLE_BASE_URL".to_string(),
            "https://compatible.example".to_string(),
        ),
        (
            "OPENROUTER_API_KEY".to_string(),
            "openrouter-key".to_string(),
        ),
    ]);

    let client = Client::from_env_map(&env, None).unwrap();
    assert_eq!(
        client.provider_names().collect::<Vec<_>>(),
        vec![
            "openai",
            "anthropic",
            "gemini",
            "openrouter",
            "litellm",
            "openai_compatible",
        ]
    );
    assert_eq!(client.default_provider(), Some("openai"));

    let explicit = Client::from_env_map(&env, Some("OpenRouter")).unwrap();
    assert_eq!(explicit.default_provider(), Some("openrouter"));

    let mut without_openai = env.clone();
    without_openai.remove("OPENAI_API_KEY");
    let without_openai = Client::from_env_map(&without_openai, None).unwrap();
    assert_eq!(
        without_openai.provider_names().collect::<Vec<_>>(),
        vec![
            "anthropic",
            "gemini",
            "openrouter",
            "litellm",
            "openai_compatible",
        ]
    );
    assert_eq!(without_openai.default_provider(), Some("anthropic"));

    let google_fallback = Client::from_env_map(
        &BTreeMap::from([("GOOGLE_API_KEY".to_string(), "google-key".to_string())]),
        None,
    )
    .unwrap();
    assert_eq!(
        google_fallback.provider_names().collect::<Vec<_>>(),
        vec!["gemini"]
    );
    assert_eq!(google_fallback.default_provider(), Some("gemini"));

    let error = match Client::from_env_map(&env, Some("missing")) {
        Ok(_) => panic!("missing default provider should fail"),
        Err(error) => error,
    };
    assert_eq!(
        error.kind,
        unified_llm_adapter::AdapterErrorKind::Configuration
    );
    assert!(error.message.contains("Unknown default provider"));
}

#[test]
fn client_errors_when_provider_cannot_resolve_without_model_inference() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("openai", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], None).unwrap();

    let error = client
        .complete(Request {
            model: "openai:gpt-5.2".to_string(),
            messages: vec![Message::user("hello")],
            ..Request::default()
        })
        .unwrap_err();

    assert_eq!(
        error.kind,
        unified_llm_adapter::AdapterErrorKind::Configuration
    );
    assert!(error.message.contains("No provider configured"));
    assert_eq!(call_log(&calls), vec!["initialize:openai"]);

    let error = client
        .complete(Request {
            model: "openai:gpt-5.2".to_string(),
            provider: Some("missing".to_string()),
            messages: vec![Message::user("hello")],
            ..Request::default()
        })
        .unwrap_err();
    assert_eq!(error.kind, AdapterErrorKind::Configuration);
    assert!(error.message.contains("Unknown provider"));
    assert_eq!(call_log(&calls), vec!["initialize:openai"]);

    let adapter: Arc<dyn ProviderAdapter> = Arc::new(EchoAdapter);
    let error = match Client::from_adapters(vec![adapter], Some("missing")) {
        Ok(_) => panic!("missing default provider should fail"),
        Err(error) => error,
    };
    assert_eq!(
        error.kind,
        unified_llm_adapter::AdapterErrorKind::Configuration
    );
    assert!(error.message.contains("Unknown default provider"));
}

#[test]
fn core_dtos_preserve_content_accessors_and_extensible_payloads() {
    let mixed = Message {
        role: Role::Assistant,
        content: vec![
            ContentPart::Text {
                text: "hello ".to_string(),
            },
            ContentPart::Thinking {
                thinking: ThinkingData {
                    text: "private plan".to_string(),
                    signature: Some("sig-1".to_string()),
                    redacted: false,
                    source_provider: Some("anthropic".to_string()),
                    source_model: Some("claude-sonnet-4-5".to_string()),
                },
            },
            ContentPart::Text {
                text: "world".to_string(),
            },
            ContentPart::ToolCall {
                tool_call: ToolCallData {
                    id: "call-1".to_string(),
                    name: "lookup".to_string(),
                    arguments: json!({"term": "rust"}),
                    raw_arguments: Some("{\"term\":\"rust\"}".to_string()),
                    r#type: "function".to_string(),
                },
            },
            ContentPart::Raw {
                kind: "anthropic_beta_block".to_string(),
                raw: json!({"provider": "anthropic", "payload": true}),
            },
        ],
        ..Message::default()
    };
    assert_eq!(mixed.text(), "hello world");
    assert_eq!(
        mixed.content[4].kind(),
        ContentKind::Custom("anthropic_beta_block".to_string())
    );
    mixed.validate().unwrap();

    let tool_message = Message::tool_result("call-1", json!({"ok": true}), false);
    assert_eq!(tool_message.role, Role::Tool);
    assert_eq!(tool_message.tool_call_id.as_deref(), Some("call-1"));
    tool_message.validate().unwrap();

    let response = Response {
        message: mixed,
        finish_reason: FinishReason::from_provider(FinishReasonKind::ToolCalls, "tool_use"),
        ..Response::default()
    };
    assert_eq!(response.text(), "hello world");
    assert_eq!(response.tool_calls().len(), 1);
    assert_eq!(response.reasoning().as_deref(), Some("private plan"));
    assert_eq!(response.finish_reason.raw.as_deref(), Some("tool_use"));

    let serialized = serde_json::to_value(ContentPart::Custom {
        kind: "provider/new_content".to_string(),
        raw: json!({"opaque": ["kept"]}),
    })
    .unwrap();
    assert_eq!(serialized["kind"], "provider/new_content");
    assert_eq!(serialized["raw"], json!({"opaque": ["kept"]}));
    assert_eq!(
        serde_json::from_value::<ContentPart>(serialized).unwrap(),
        ContentPart::Custom {
            kind: "provider/new_content".to_string(),
            raw: json!({"opaque": ["kept"]}),
        }
    );
}

#[test]
fn core_dto_validation_rejects_known_invalid_payload_boundaries() {
    let image = ContentPart::Image {
        image: ImageData {
            url: Some("https://example.test/image.png".to_string()),
            data: Some(vec![1, 2, 3]),
            media_type: Some("image/png".to_string()),
            detail: None,
        },
    };
    let image_error = Message {
        role: Role::User,
        content: vec![image],
        ..Message::default()
    }
    .validate()
    .unwrap_err();
    assert!(image_error.contains("exactly one of url or data"));

    let audio_error = Message {
        role: Role::Assistant,
        content: vec![ContentPart::Audio {
            audio: AudioData {
                url: Some("https://example.test/audio.wav".to_string()),
                data: None,
                media_type: Some("audio/wav".to_string()),
            },
        }],
        ..Message::default()
    }
    .validate()
    .unwrap_err();
    assert!(audio_error.contains("audio content is not allowed"));

    let document_error = Message {
        role: Role::Assistant,
        content: vec![ContentPart::Document {
            document: DocumentData {
                url: Some("https://example.test/file.pdf".to_string()),
                data: None,
                media_type: Some("application/pdf".to_string()),
                file_name: Some("file.pdf".to_string()),
            },
        }],
        ..Message::default()
    }
    .validate()
    .unwrap_err();
    assert!(document_error.contains("document content is not allowed"));

    let response_format_error = Request {
        model: "model".to_string(),
        messages: vec![Message::user("hello")],
        response_format: Some(ResponseFormat::JsonSchema {
            json_schema: json!("not a schema object"),
            strict: true,
        }),
        ..Request::default()
    }
    .validate_for_client()
    .unwrap_err();
    assert!(response_format_error.contains("root JSON Schema object"));
}

#[test]
fn low_level_client_rejects_empty_model_before_provider_call() {
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(EchoAdapter);
    let client =
        Client::from_providers(BTreeMap::from([("fake".to_string(), adapter)]), None).unwrap();

    let error = client
        .complete(Request {
            messages: vec![Message::user("hello")],
            provider: Some("fake".to_string()),
            ..Request::default()
        })
        .unwrap_err();

    assert_eq!(
        error.kind,
        unified_llm_adapter::AdapterErrorKind::InvalidRequest
    );
    assert!(error.message.contains("request model"));
}

#[test]
fn low_level_client_rejects_invalid_json_schema_response_format_before_provider_call() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let adapter: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("fake", Arc::clone(&calls)));
    let client = Client::from_adapters(vec![adapter], Some("fake")).unwrap();

    let error = client
        .complete(Request {
            model: "model".to_string(),
            messages: vec![Message::user("hello")],
            response_format: Some(ResponseFormat::JsonSchema {
                json_schema: json!(["not", "a", "schema", "object"]),
                strict: true,
            }),
            ..Request::default()
        })
        .unwrap_err();

    assert_eq!(error.kind, AdapterErrorKind::InvalidRequest);
    assert!(error.message.contains("root JSON Schema object"));
    assert!(!call_log(&calls)
        .iter()
        .any(|call| call.starts_with("complete:")));
}

#[test]
fn usage_addition_preserves_none_as_absent_for_optional_token_fields() {
    let empty_optional = Usage {
        input_tokens: 1,
        output_tokens: 2,
        total_tokens: 3,
        ..Usage::default()
    } + Usage {
        input_tokens: 4,
        output_tokens: 5,
        total_tokens: 9,
        ..Usage::default()
    };
    assert_eq!(empty_optional.reasoning_tokens, None);
    assert_eq!(empty_optional.cache_read_tokens, None);
    assert_eq!(empty_optional.cache_write_tokens, None);

    let populated_optional = empty_optional
        + Usage {
            input_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
            reasoning_tokens: Some(7),
            cache_read_tokens: Some(8),
            cache_write_tokens: Some(9),
            raw: Some(json!({"usage": "raw"})),
        };
    assert_eq!(populated_optional.reasoning_tokens, Some(7));
    assert_eq!(populated_optional.cache_read_tokens, Some(8));
    assert_eq!(populated_optional.cache_write_tokens, Some(9));
    assert_eq!(populated_optional.raw, Some(json!({"usage": "raw"})));
}

struct RetryableErrorAdapter {
    calls: Arc<Mutex<Vec<String>>>,
}

impl RetryableErrorAdapter {
    fn record(&self, call: impl Into<String>) {
        self.calls.lock().expect("call log lock").push(call.into());
    }
}

impl ProviderAdapter for RetryableErrorAdapter {
    fn name(&self) -> &str {
        "retryable"
    }

    fn complete(&self, request: Request) -> Result<Response, unified_llm_adapter::AdapterError> {
        self.record(format!(
            "complete:{}:{}",
            request.provider.as_deref().unwrap_or_default(),
            request.model
        ));
        Err(retryable_rate_limit_error("complete failed"))
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, unified_llm_adapter::AdapterError> {
        self.record(format!(
            "stream:{}:{}",
            request.provider.as_deref().unwrap_or_default(),
            request.model
        ));
        Err(retryable_rate_limit_error("stream failed"))
    }
}

struct EchoAdapter;

impl ProviderAdapter for EchoAdapter {
    fn name(&self) -> &str {
        "fake"
    }

    fn complete(&self, request: Request) -> Result<Response, unified_llm_adapter::AdapterError> {
        Ok(Response {
            message: Message::assistant(format!(
                "{}:{}",
                request.provider.unwrap_or_default(),
                request.model
            )),
            finish_reason: FinishReason::Stop,
            ..Response::default()
        })
    }

    fn stream(&self, _request: Request) -> Result<StreamEvents, unified_llm_adapter::AdapterError> {
        Ok(stream_events(
            vec![Ok(StreamEvent::text_delta("fake-stream"))].into_iter(),
        ))
    }

    fn supports_tool_choice(&self, mode: &str) -> bool {
        mode == "auto"
    }
}

#[test]
fn structured_response_text_prefers_structured_output_tool_over_mixed_text() {
    let mut response = Response {
        message: Message {
            role: Role::Assistant,
            content: vec![
                ContentPart::text("I found a valid object."),
                ContentPart::ToolCall {
                    tool_call: ToolCall::from_raw_arguments(
                        "call_structured",
                        unified_llm_adapter::STRUCTURED_OUTPUT_TOOL_NAME,
                        "{\"answer\":\"yes\"}",
                    ),
                },
            ],
            ..Message::default()
        },
        finish_reason: FinishReason::ToolCalls,
        ..Response::default()
    };
    assert_eq!(structured_response_text(&response), "{\"answer\":\"yes\"}");

    response.message.content.pop();
    assert_eq!(
        structured_response_text(&response),
        "I found a valid object."
    );
}

#[test]
fn client_complete_and_stream_overlap() {
    const GATE_TIMEOUT: Duration = Duration::from_secs(10);

    /// Holds `complete` open until the test releases it.
    struct GatedComplete {
        inner: RecordingAdapter,
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl ProviderAdapter for GatedComplete {
        fn name(&self) -> &str {
            self.inner.name()
        }

        fn initialize(&self) -> Result<(), AdapterError> {
            self.inner.initialize()
        }

        fn complete(&self, request: Request) -> Result<Response, AdapterError> {
            self.entered.send(()).expect("notify test");
            self.release
                .lock()
                .unwrap()
                .recv_timeout(GATE_TIMEOUT)
                .expect("stream finishes while complete is in flight");
            self.inner.complete(request)
        }

        fn stream(&self, request: Request) -> Result<StreamEvents, AdapterError> {
            self.inner.stream(request)
        }
    }

    let (entered, complete_entered) = mpsc::channel();
    let (stream_finished, release) = mpsc::channel();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let default: Arc<dyn ProviderAdapter> = Arc::new(GatedComplete {
        inner: RecordingAdapter::new("default", Arc::clone(&calls)),
        entered,
        release: Mutex::new(release),
    });
    let explicit: Arc<dyn ProviderAdapter> =
        Arc::new(RecordingAdapter::new("explicit", Arc::clone(&calls)));
    let client = Client::from_adapters([default, explicit], Some("default")).unwrap();

    std::thread::scope(|scope| {
        let complete = scope.spawn(|| {
            client.complete(Request::new("complete-model", vec![Message::user("hello")]))
        });
        complete_entered
            .recv_timeout(GATE_TIMEOUT)
            .expect("complete reaches the adapter");
        let stream = client
            .stream(Request {
                provider: Some("EXPLICIT".to_string()),
                ..Request::new("stream-model", vec![Message::user("hello")])
            })
            .and_then(|events| events.collect::<Result<Vec<_>, _>>());
        stream_finished.send(()).expect("release complete");

        let response = complete.join().unwrap().unwrap();
        assert_eq!(response.provider, "default");
        assert_eq!(response.model, "complete-model");
        assert_eq!(
            stream.unwrap(),
            [StreamEvent::text_delta("explicit stream")]
        );
    });
    assert_eq!(
        call_log(&calls),
        [
            "initialize:default",
            "initialize:explicit",
            "stream:explicit:stream-model",
            "complete:default:complete-model",
        ]
    );
}

struct RecordingAdapter {
    name: &'static str,
    calls: Arc<Mutex<Vec<String>>>,
}

impl RecordingAdapter {
    fn new(name: &'static str, calls: Arc<Mutex<Vec<String>>>) -> Self {
        Self { name, calls }
    }

    fn record(&self, call: impl Into<String>) {
        self.calls.lock().expect("call log lock").push(call.into());
    }
}

impl ProviderAdapter for RecordingAdapter {
    fn name(&self) -> &str {
        self.name
    }

    fn initialize(&self) -> Result<(), unified_llm_adapter::AdapterError> {
        self.record(format!("initialize:{}", self.name));
        Ok(())
    }

    fn complete(&self, request: Request) -> Result<Response, unified_llm_adapter::AdapterError> {
        self.record(format!(
            "complete:{}:{}",
            request.provider.as_deref().unwrap_or_default(),
            request.model
        ));
        Ok(Response {
            model: request.model,
            provider: request.provider.unwrap_or_default(),
            message: Message::assistant(format!("{} complete", self.name)),
            finish_reason: FinishReason::Stop,
            ..Response::default()
        })
    }

    fn stream(&self, request: Request) -> Result<StreamEvents, unified_llm_adapter::AdapterError> {
        self.record(format!(
            "stream:{}:{}",
            request.provider.as_deref().unwrap_or_default(),
            request.model
        ));
        Ok(stream_events(
            vec![Ok(StreamEvent::text_delta(format!("{} stream", self.name)))].into_iter(),
        ))
    }

    fn close(&self) -> Result<(), unified_llm_adapter::AdapterError> {
        self.record(format!("close:{}", self.name));
        Ok(())
    }

    fn supports_tool_choice(&self, mode: &str) -> bool {
        self.record(format!("supports_tool_choice:{}:{mode}", self.name));
        mode == "auto"
    }
}

fn call_log(calls: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    calls.lock().expect("call log lock").clone()
}

fn retryable_rate_limit_error(message: impl Into<String>) -> AdapterError {
    AdapterError::new(AdapterErrorKind::RateLimit, message)
}
