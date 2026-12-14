#![allow(clippy::indexing_slicing)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use serde_json::json;
use sse_reqwest_client::{RequestBuilderExt as _, SseErrorEvent, SseEvent};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::client::{ChatClient, LlmClient};
use super::config::ChatConfig;
use super::stream::{parse_chat_completion_chunk, run_stream_attempt};
use super::{
    ChatError, ChatMessage, ChatRequest, FinishReason, MessageRole, StreamEvent, ToolCall,
    ToolCallDelta, ToolDefinition,
};

/// Spawn a simple HTTP server on a random local port that returns a single
/// JSON response to a GET request, then shuts down.
async fn spawn_http_json_server(
    status_line: String,
    json_body: String,
) -> Result<(String, tokio::task::JoinHandle<Result<(), String>>), ChatError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?;
    let address = listener
        .local_addr()
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?;
    let url = format!("http://{address}");

    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut socket = BufReader::new(socket);
        // Closing with unread request bytes can reset the connection before the
        // client receives the response. Consume the complete, bodyless GET.
        let mut line = String::new();
        loop {
            line.clear();
            if socket
                .read_line(&mut line)
                .await
                .map_err(|e| e.to_string())?
                == 0
            {
                return Err("connection closed before request headers completed".to_string());
            }
            if line == "\r\n" {
                break;
            }
        }

        let response = format!(
            "{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            status_line,
            json_body.len(),
            json_body,
        );

        socket
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        socket
            .get_mut()
            .shutdown()
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(())
    });

    Ok((url, server))
}

async fn spawn_sse_server(
    response_body: String,
    captured_request_body: Arc<Mutex<Option<String>>>,
) -> Result<(String, tokio::task::JoinHandle<Result<(), String>>), ChatError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?;
    let address = listener
        .local_addr()
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?;

    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.map_err(|error| error.to_string())?;
        let mut request = Vec::new();
        let mut buffer = [0_u8; 4096];

        let header_end = loop {
            let read = socket
                .read(&mut buffer)
                .await
                .map_err(|error| error.to_string())?;
            if read == 0 {
                return Err("connection closed before request completed".to_string());
            }
            request.extend_from_slice(&buffer[..read]);
            if let Some(index) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                break index + 4;
            }
        };

        let headers =
            String::from_utf8(request[..header_end].to_vec()).map_err(|error| error.to_string())?;
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .ok_or_else(|| "missing Content-Length header".to_string())?;

        let mut body = request[header_end..].to_vec();
        while body.len() < content_length {
            let read = socket
                .read(&mut buffer)
                .await
                .map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read]);
        }
        body.truncate(content_length);

        let body_text = String::from_utf8(body).map_err(|error| error.to_string())?;
        {
            let mut guard = captured_request_body
                .lock()
                .map_err(|error| error.to_string())?;
            *guard = Some(body_text);
        }

        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        socket
            .write_all(response.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        socket.shutdown().await.map_err(|error| error.to_string())?;
        Ok(())
    });

    Ok((format!("http://{address}"), server))
}

#[test_log::test]
fn config_uses_defaults_and_requires_key() -> Result<(), ChatError> {
    let config = ChatConfig::from_env_fn(|key| match key {
        "LLM_API_KEY" => Some("secret".to_string()),
        _ => None,
    })?;

    assert_eq!(config.base_url(), ChatConfig::DEFAULT_BASE_URL);
    assert_eq!(config.model(), ChatConfig::DEFAULT_MODEL);

    let Err(error) = ChatConfig::from_env_fn(|_| None) else {
        return Err(ChatError::InvalidResponse(
            "expected missing API key to fail".to_string(),
        ));
    };

    assert!(matches!(error, ChatError::MissingApiKey));
    assert_eq!(error.to_string(), "LLM_API_KEY is not set");

    Ok(())
}

#[test_log::test]
fn config_trims_values_and_defaults_blank_entries() -> Result<(), ChatError> {
    let config = ChatConfig::from_env_fn(|key| match key {
        "LLM_API_KEY" => Some("  secret-token  ".to_string()),
        "LLM_BASE_URL" => Some("   ".to_string()),
        "LLM_MODEL" => Some("  custom-model  ".to_string()),
        _ => None,
    })?;

    assert_eq!(config.base_url(), ChatConfig::DEFAULT_BASE_URL);
    assert_eq!(config.model(), "custom-model");

    Ok(())
}

#[test_log::test]
fn parses_reasoning_and_text_chunks_in_order() -> Result<(), ChatError> {
    let fixture = r#"
    {
      "choices": [
        {
          "delta": {
            "reasoning_content": "thinking",
            "content": "answer"
          },
          "finish_reason": "stop"
        }
      ]
    }
    "#;

    let updates = parse_chat_completion_chunk(fixture)?;

    assert_eq!(
        updates,
        vec![
            StreamEvent::Thought("thinking".to_string()),
            StreamEvent::Message("answer".to_string()),
            StreamEvent::Finished(FinishReason::EndTurn),
        ]
    );

    Ok(())
}

#[test_log::test]
fn parses_empty_chunks_and_unknown_finish_reasons() -> Result<(), ChatError> {
    let fixture = r#"
    {
      "choices": [
        {
          "delta": {
            "reasoning_content": "",
            "content": ""
          },
          "finish_reason": "rate_limit"
        }
      ]
    }
    "#;

    let updates = parse_chat_completion_chunk(fixture)?;

    assert_eq!(
        updates,
        vec![StreamEvent::Finished(FinishReason::Other(
            "rate_limit".to_string()
        ))]
    );

    Ok(())
}

#[test_log::test]
fn parses_deepseek_usage_details() -> Result<(), ChatError> {
    let fixture = r#"
    {
      "choices": [{"delta": {}, "finish_reason": "stop"}],
      "usage": {
        "prompt_tokens": 3196,
        "completion_tokens": 269,
        "total_tokens": 3465,
        "context_window": 1000000,
        "prompt_tokens_details": {"cached_tokens": 3072},
        "completion_tokens_details": {"reasoning_tokens": 173},
        "prompt_cache_hit_tokens": 3072,
        "prompt_cache_miss_tokens": 124
      }
    }
    "#;

    let updates = parse_chat_completion_chunk(fixture)?;
    assert_eq!(
        updates,
        vec![
            StreamEvent::Finished(FinishReason::EndTurn),
            StreamEvent::Usage(super::UsageData {
                input_tokens: 3196,
                output_tokens: 269,
                context_length: 1_000_000,
                total_tokens: Some(3465),
                thought_tokens: Some(173),
                cached_read_tokens: Some(3072),
                cached_write_tokens: Some(124),
            }),
        ]
    );

    Ok(())
}

#[test_log::test]
fn normalizes_usage_only_and_groq_envelopes() -> Result<(), ChatError> {
    let usage = json!({
        "prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7,
        "context_window": 4096,
        "prompt_tokens_details": {"cached_tokens": 1},
        "prompt_cache_miss_tokens": 2,
        "completion_tokens_details": {"reasoning_tokens": 2}
    });
    let expected = super::UsageData {
        input_tokens: 3,
        output_tokens: 4,
        total_tokens: Some(7),
        context_length: 4096,
        thought_tokens: Some(2),
        cached_read_tokens: Some(1),
        cached_write_tokens: Some(2),
    };
    for payload in [
        json!({"choices": [], "usage": usage}),
        json!({"choices": [], "usage": null, "x_groq": {"usage": usage, "future": true}}),
        json!({"choices": [], "usage": usage, "x_groq": {"usage": usage}}),
        // Optional details can be supplied in either envelope, without counting twice.
        json!({"choices": [], "usage": usage, "x_groq": {
            "usage": {"prompt_tokens": 3, "completion_tokens": 4}
        }}),
    ] {
        assert_eq!(
            parse_chat_completion_chunk(&payload.to_string())?,
            vec![StreamEvent::Usage(expected)]
        );
    }
    let inline = json!({
        "choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}],
        "x_groq": {"id": "fixture", "usage": usage}, "future_metadata": {}
    });
    assert_eq!(
        parse_chat_completion_chunk(&inline.to_string())?,
        vec![
            StreamEvent::Message("ok".into()),
            StreamEvent::Finished(FinishReason::EndTurn),
            StreamEvent::Usage(expected)
        ]
    );
    Ok(())
}

#[test_log::test]
fn usage_details_may_be_null_but_conflicting_cache_aliases_are_invalid() -> Result<(), ChatError> {
    let payload = json!({"choices": [], "x_groq": {"usage": {
        "prompt_tokens": 0, "completion_tokens": 0,
        "prompt_tokens_details": null, "completion_tokens_details": null
    }}});
    let updates = parse_chat_completion_chunk(&payload.to_string())?;
    assert!(
        matches!(updates.as_slice(), [StreamEvent::Usage(usage)] if usage.input_tokens == 0 && usage.output_tokens == 0 && usage.thought_tokens.is_none() && usage.cached_read_tokens.is_none())
    );
    let payload = json!({"choices": [], "usage": {
        "prompt_tokens": 3, "completion_tokens": 4,
        "prompt_tokens_details": {"cached_tokens": 1}, "prompt_cache_hit_tokens": 2
    }});
    assert!(matches!(
        parse_chat_completion_chunk(&payload.to_string()),
        Err(ChatError::InvalidResponse(_))
    ));
    Ok(())
}

#[test_log::test]
fn rejects_empty_or_conflicting_accounting_envelopes() -> Result<(), ChatError> {
    let usage = json!({"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7});
    for payload in [
        json!({"choices": [], "usage": null, "x_groq": null}),
        json!({"choices": [], "usage": {}, "x_groq": {"id": "fixture"}}),
        json!({"choices": [], "x_groq": {"usage": {"new_metadata": 7}}}),
        json!({"choices": [], "usage": {"total_tokens": 7}}),
        json!({"choices": [{"delta": {}}], "usage": usage,
            "x_groq": {"usage": {"prompt_tokens": 4, "completion_tokens": 4, "total_tokens": 8}}}),
        json!({"choices": [], "usage": usage,
            "x_groq": {"usage": {"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 8}}}),
        json!({"choices": [], "x_groq": {"usage": {"prompt_tokens": u64::MAX, "completion_tokens": 1}}}),
    ] {
        assert!(
            matches!(
                parse_chat_completion_chunk(&payload.to_string()),
                Err(ChatError::InvalidResponse(_))
            ),
            "accepted {payload}"
        );
    }
    for payload in [
        json!({"choices": [{"delta": {}}], "usage": null, "x_groq": null}),
        json!({"choices": [{"delta": {}}], "x_groq": {"id": "fixture", "future": true}}),
    ] {
        assert!(parse_chat_completion_chunk(&payload.to_string())?.is_empty());
    }
    for (field, left, right) in [
        ("context_length", json!(4096), json!(8192)),
        (
            "prompt_tokens_details",
            json!({"cached_tokens": 1}),
            json!({"cached_tokens": 2}),
        ),
        (
            "completion_tokens_details",
            json!({"reasoning_tokens": 1}),
            json!({"reasoning_tokens": 2}),
        ),
        ("prompt_cache_miss_tokens", json!(1), json!(2)),
    ] {
        let mut top = usage.clone();
        let mut nested = usage.clone();
        top[field] = left;
        nested[field] = right;
        let payload = json!({"choices": [], "usage": top, "x_groq": {"usage": nested}});
        assert!(matches!(
            parse_chat_completion_chunk(&payload.to_string()),
            Err(ChatError::InvalidResponse(_))
        ));
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn usage_only_frames_do_not_complete_a_truncated_stream() -> Result<(), ChatError> {
    let body = concat!(
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n",
        "data: [DONE]\n\n"
    );
    let (base_url, server) = spawn_sse_server(body.into(), Arc::new(Mutex::new(None))).await?;
    let client = ChatClient::new(ChatConfig::new("fixture-key", base_url, "fixture-model"));
    let mut stream = client.stream_chat(
        ChatRequest::new(vec![ChatMessage::user("hello")]),
        CancellationToken::new(),
    )?;
    assert!(matches!(
        stream.next().await,
        Some(Ok(StreamEvent::Usage(_)))
    ));
    let result = stream.next().await;
    assert!(
        matches!(result, Some(Err(ChatError::InvalidResponse(ref reason))) if reason == "stream ended before a finish reason was received")
    );
    server
        .await
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?
        .map_err(ChatError::InvalidResponse)?;
    Ok(())
}

#[test_log::test]
fn rejects_invalid_usage_counters() {
    for usage in [
        json!({"prompt_tokens": u64::MAX, "completion_tokens": 1}),
        json!({"prompt_tokens": u64::MAX, "completion_tokens": 1, "total_tokens": u64::MAX}),
        json!({"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 6}),
        json!({"prompt_tokens": 3, "prompt_cache_hit_tokens": 4}),
        json!({"prompt_tokens": 3, "prompt_cache_miss_tokens": 4}),
        json!({"prompt_tokens": 3, "prompt_cache_hit_tokens": 2, "prompt_cache_miss_tokens": 2}),
        json!({"prompt_tokens": u64::MAX, "prompt_cache_hit_tokens": u64::MAX, "prompt_cache_miss_tokens": 1}),
        json!({"completion_tokens": 4, "completion_tokens_details": {"reasoning_tokens": 5}}),
    ] {
        let payload = json!({
            "choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}],
            "usage": usage,
        });
        assert!(
            matches!(
                parse_chat_completion_chunk(&payload.to_string()),
                Err(ChatError::InvalidResponse(_))
            ),
            "invalid usage was accepted: {usage}"
        );
    }
}

#[test_log::test]
fn parses_tool_call_deltas() -> Result<(), ChatError> {
    let fixture = r#"
    {
      "choices": [
        {
          "delta": {
            "tool_calls": [
              {
                "index": 0,
                "id": "call-1",
                "function": {
                  "name": "read_file",
                  "arguments": "{\"path\":\"Cargo.toml\"}"
                }
              }
            ]
          },
          "finish_reason": "tool_calls"
        }
      ]
    }
    "#;

    let updates = parse_chat_completion_chunk(fixture)?;

    let StreamEvent::ToolCallDelta(delta) = &updates[0] else {
        return Err(ChatError::InvalidResponse(
            "expected tool call delta".to_string(),
        ));
    };
    assert_eq!(delta.index(), 0);
    assert_eq!(delta.id(), Some("call-1"));
    assert_eq!(delta.name(), Some("read_file"));
    assert_eq!(delta.arguments(), Some(r#"{"path":"Cargo.toml"}"#));
    assert_eq!(updates[1], StreamEvent::Finished(FinishReason::ToolCalls));

    Ok(())
}

#[test_log::test]
fn rejects_chunks_without_choices() -> Result<(), ChatError> {
    let fixture = r#"{ "choices": [] }"#;

    let Err(error) = parse_chat_completion_chunk(fixture) else {
        return Err(ChatError::InvalidResponse(
            "expected empty choice list to fail".to_string(),
        ));
    };

    assert!(matches!(error, ChatError::InvalidResponse(_)));
    assert_eq!(
        error.to_string(),
        "invalid LLM response: chat completion chunk did not include any choices"
    );

    Ok(())
}

#[test_log::test]
fn message_role_round_trips_to_wire_variant() {
    let message = ChatMessage::assistant("hi");

    assert_eq!(message.role(), MessageRole::Assistant);
    assert_eq!(message.content(), "hi");
}

#[test_log::test]
fn client_rejects_empty_api_key() -> Result<(), ChatError> {
    let client = ChatClient::new(ChatConfig::new(
        "",
        "https://api.deepseek.com",
        "deepseek-v4-pro",
    ));
    let request = ChatRequest::new(vec![ChatMessage::user("hello")]);

    let Err(error) = client.stream_chat(request, CancellationToken::new()) else {
        return Err(ChatError::InvalidResponse(
            "expected empty API key to be rejected".to_string(),
        ));
    };

    assert!(matches!(error, ChatError::MissingApiKey));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn deepseek_client_stream_chat_serializes_request_and_parses_events() -> Result<(), ChatError>
{
    let captured_request_body = Arc::new(Mutex::new(None::<String>));
    let response_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking\",\"content\":\"answer\",\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"echo\",\"arguments\":\"{\\\"value\\\":1}\"}}]},\"finish_reason\":\"content_filter\"}]}\n\n",
        "data: [DONE]\n\n"
    )
    .to_string();
    let (base_url, server) =
        spawn_sse_server(response_body, Arc::clone(&captured_request_body)).await?;
    let expected_base_url = base_url.clone();
    let client = ChatClient::new(ChatConfig::new("secret", base_url, "mock-model"));
    let config = client.config();
    assert_eq!(config.base_url(), expected_base_url);
    assert_eq!(config.model(), "mock-model");

    let tool_definition = ToolDefinition::new(
        "echo",
        "Echo a value",
        serde_json::json!({
            "type": "object",
            "properties": {
                "value": { "type": "integer" }
            }
        }),
    );
    let request = ChatRequest::new(vec![
        ChatMessage::system("system prompt"),
        ChatMessage::user("hello"),
        ChatMessage::assistant_with_tool_calls(
            "assistant",
            vec![ToolCall::new("call-1", "echo", r#"{"value":1}"#)],
        ),
        ChatMessage::tool_result("call-1", "tool output", true),
    ])
    .with_tools(vec![tool_definition.clone()])
    .with_model("request-model")
    .with_reasoning_effort("max")
    .with_max_tokens(4_096);

    assert_eq!(request.messages().len(), 4);
    assert_eq!(request.tools().len(), 1);
    assert_eq!(request.model(), Some("request-model"));
    assert_eq!(request.reasoning_effort(), Some("max"));
    assert_eq!(request.max_tokens(), Some(4_096));

    let mut stream = client.stream_chat(request, CancellationToken::new())?;
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item?);
    }

    assert_eq!(
        events,
        vec![
            StreamEvent::Thought("thinking".to_string()),
            StreamEvent::Message("answer".to_string()),
            StreamEvent::ToolCallDelta(ToolCallDelta::new(
                0,
                Some("call-1".to_string()),
                Some("echo".to_string()),
                Some(r#"{"value":1}"#.to_string()),
            )),
            StreamEvent::Finished(FinishReason::Refusal),
        ]
    );

    server
        .await
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?
        .map_err(ChatError::InvalidResponse)?;

    let request_guard = captured_request_body
        .lock()
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?;
    let request_body = request_guard
        .as_ref()
        .ok_or_else(|| ChatError::InvalidResponse("missing request body".to_string()))?;
    let request_json: serde_json::Value = serde_json::from_str(request_body)?;

    assert_eq!(request_json["model"], "request-model");
    assert_eq!(request_json["reasoning_effort"], "max");
    assert_eq!(request_json["max_tokens"], serde_json::json!(4_096));
    assert_eq!(request_json["stream"], serde_json::json!(true));
    assert_eq!(request_json["messages"][0]["role"], "system");
    assert_eq!(request_json["messages"][1]["role"], "user");
    assert_eq!(
        request_json["messages"][2]["tool_calls"][0]["function"]["name"],
        "echo"
    );
    assert_eq!(request_json["messages"][3]["role"], "tool");
    assert_eq!(request_json["messages"][3]["tool_call_id"], "call-1");
    assert_eq!(request_json["tools"][0]["type"], "function");
    assert_eq!(request_json["tools"][0]["function"]["name"], "echo");

    Ok(())
}

#[test_log::test(tokio::test)]
async fn deepseek_client_reports_stream_end_without_finish_reason() -> Result<(), ChatError> {
    let captured_request_body = Arc::new(Mutex::new(None::<String>));
    let response_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        "data: [DONE]\n\n"
    )
    .to_string();
    let (base_url, server) =
        spawn_sse_server(response_body, Arc::clone(&captured_request_body)).await?;
    let client = ChatClient::new(ChatConfig::new("secret", base_url, "mock-model"));
    let mut stream = client.stream_chat(
        ChatRequest::new(vec![ChatMessage::user("hello")]),
        CancellationToken::new(),
    )?;

    let first_event = stream.next().await.ok_or_else(|| {
        ChatError::InvalidResponse("expected message event before stream error".to_string())
    })??;
    assert_eq!(first_event, StreamEvent::Message("partial".to_string()));

    let Err(error) = stream
        .next()
        .await
        .ok_or_else(|| ChatError::InvalidResponse("expected stream error".to_string()))?
    else {
        return Err(ChatError::InvalidResponse(
            "expected missing finish reason to fail".to_string(),
        ));
    };
    assert!(matches!(error, ChatError::InvalidResponse(_)));
    assert_eq!(
        error.to_string(),
        "invalid LLM response: stream ended before a finish reason was received"
    );

    server
        .await
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?
        .map_err(ChatError::InvalidResponse)?;

    let request_guard = captured_request_body
        .lock()
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?;
    assert!(request_guard.as_ref().is_some());

    Ok(())
}

#[test_log::test]
fn event_source_error_uses_transport_variant() {
    let error = ChatError::from(sse_reqwest_client::Error::UncloneableRequest);

    assert!(matches!(error, ChatError::Transport(_)));
    assert!(
        error
            .to_string()
            .contains("LLM SSE transport error: request builder could not be cloned")
    );
}

#[test_log::test(tokio::test)]
async fn retries_stream_on_connection_drop_before_events() -> Result<(), ChatError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| ChatError::InvalidResponse(e.to_string()))?;
    let addr = listener
        .local_addr()
        .map_err(|e| ChatError::InvalidResponse(e.to_string()))?;

    let response_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    )
    .to_string();

    let server = tokio::spawn(async move {
        let _ = listener.accept().await.map_err(|e| e.to_string())?;

        let (mut socket, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut buf = [0_u8; 4096];
        let mut received = Vec::new();
        loop {
            let n = socket.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            received.extend_from_slice(&buf[..n]);
            if received.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        socket
            .write_all(response.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        socket.shutdown().await.map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    });

    let client = ChatClient::new(ChatConfig::new(
        "secret",
        format!("http://{addr}"),
        "mock-model",
    ));
    let mut stream = client.stream_chat(
        ChatRequest::new(vec![ChatMessage::user("hello")]),
        CancellationToken::new(),
    )?;

    let event = stream
        .next()
        .await
        .ok_or_else(|| ChatError::InvalidResponse("expected message event".to_string()))??;
    assert_eq!(event, StreamEvent::Message("hello".to_string()));

    let event = stream
        .next()
        .await
        .ok_or_else(|| ChatError::InvalidResponse("expected finish event".to_string()))??;
    assert_eq!(event, StreamEvent::Finished(FinishReason::EndTurn));

    server
        .await
        .map_err(|e| ChatError::InvalidResponse(e.to_string()))?
        .map_err(ChatError::InvalidResponse)?;

    Ok(())
}

#[test_log::test(tokio::test)]
async fn long_connections_cannot_reset_the_completion_retry_budget()
-> Result<(), Box<dyn std::error::Error>> {
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&attempts);
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(move || {
            let attempt = count.fetch_add(1, Ordering::SeqCst);
            async move {
                let body = if attempt < 4 { "" } else { "data: [DONE]\n\n" };
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    body,
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let mut server = tokio::task::JoinSet::new();
    server.spawn(async move { axum::serve(listener, app).await });
    // Force the SSE library to count every open connection as successful.
    let policy = sse_reqwest_client::SseRetryConfig::new()
        .with_successful_connection_ms(0)
        .with_min_sleep_ms(1)
        .with_max_backoff_ms(1);
    let source = reqwest::Client::new()
        .get(url)
        .into_event_source_builder()
        .retry_config(policy)
        .build();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    run_stream_attempt(source, &tx, &CancellationToken::new()).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 4);
    assert!(matches!(rx.try_recv(), Ok(Err(ChatError::Transport(_)))));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn cancellation_or_consumer_drop_stops_a_pending_reconnect()
-> Result<(), Box<dyn std::error::Error>> {
    for cancel in [false, true] {
        let (url, server) =
            spawn_sse_server("retry: 30000\n\n".into(), Arc::new(Mutex::new(None))).await?;
        let mut source = reqwest::Client::new()
            .post(url)
            .json(&serde_json::json!({"messages":[]}))
            .into_event_source();
        // Poll the source into backoff explicitly, rather than guessing at its
        // state from elapsed time or the server's request counter.
        assert!(matches!(source.next().await, Some(Ok(SseEvent::Open))));
        assert!(matches!(
            source.next().await,
            Some(Ok(SseEvent::Error(SseErrorEvent::Eof)))
        ));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let token = CancellationToken::new();
        if cancel {
            token.cancel();
        } else {
            drop(rx);
        }
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            run_stream_attempt(source, &tx, &token),
        )
        .await?;
        server.await??;
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn lost_sse_events_fail_before_and_after_finish() -> Result<(), Box<dyn std::error::Error>> {
    let finish = json!({"choices":[{"delta":{},"finish_reason":"stop"}]});
    let oversized_chunks = [
        json!({"choices":[{"delta":{"content":"x".repeat(1024)}}]}),
        json!({"choices":[{"delta":{"reasoning_content":"x".repeat(1024)}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"x".repeat(1024)}}]}}]}),
        json!({"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":2},"extra":"x".repeat(1024)}),
    ];
    for lost in oversized_chunks {
        for after_finish in [false, true] {
            for fatal_decoder in [false, true] {
                let [first, second] = if after_finish {
                    [&finish, &lost]
                } else {
                    [&lost, &finish]
                };
                let body = format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n");
                let (url, server) = spawn_sse_server(body, Arc::new(Mutex::new(None))).await?;
                let source = reqwest::Client::new()
                    .post(url)
                    .json(&json!({}))
                    .into_event_source_builder()
                    .max_payload_size(std::num::NonZeroUsize::new(256).ok_or("zero size")?)
                    .fail_on_oversized_event(fatal_decoder)
                    .build();
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                run_stream_attempt(source, &tx, &CancellationToken::new()).await;
                drop(tx);
                let mut failed = false;
                while let Some(event) = rx.recv().await {
                    match event {
                        Err(ChatError::Transport(_)) => failed = true,
                        Ok(StreamEvent::Finished(_)) if after_finish => {}
                        other => {
                            return Err(
                                format!("unexpected event from lossy stream: {other:?}").into()
                            );
                        }
                    }
                }
                server.await??;
                assert!(
                    failed,
                    "lost event accepted: after_finish={after_finish}, fatal_decoder={fatal_decoder}"
                );
            }
        }
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn network_failure_after_finish_is_not_clean_eof() -> Result<(), Box<dyn std::error::Error>> {
    for single_send in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = socket.read(&mut buffer).await?;
                if count == 0 {
                    return Err(std::io::Error::other("request ended before headers"));
                }
                request.extend_from_slice(&buffer[..count]);
            }
            let body = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
            // Claim more body bytes than are sent: reqwest must report a body
            // transport failure, even though a complete finish event arrived.
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len() + 100).as_bytes()).await?;
            socket.shutdown().await
        });
        let mut builder = reqwest::Client::new().get(url).into_event_source_builder();
        if single_send {
            builder = builder.retry_config(sse_reqwest_client::SseRetryConfig::disabled());
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        run_stream_attempt(builder.build(), &tx, &CancellationToken::new()).await;
        drop(tx);
        assert!(matches!(
            rx.recv().await,
            Some(Ok(StreamEvent::Finished(_)))
        ));
        assert!(
            matches!(rx.recv().await, Some(Err(ChatError::Transport(_)))),
            "truncated HTTP body after finish was accepted: single_send={single_send}"
        );
        server.await??;
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn rejects_generation_events_after_finish() -> Result<(), Box<dyn std::error::Error>> {
    let finish = json!({"choices":[{"delta":{},"finish_reason":"stop"}]});
    let trailing_chunks = [
        json!({"choices":[{"delta":{"content":"too late"}}]}),
        json!({"choices":[{"delta":{"reasoning_content":"too late"}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"late-call",
            "function":{"name":"run_command","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}),
        finish.clone(),
        json!({"choices":[{"delta":{},"finish_reason":"length"}]}),
    ];
    for single_send in [false, true] {
        for trailing in &trailing_chunks {
            let body = format!("data: {finish}\n\ndata: {trailing}\n\ndata: [DONE]\n\n");
            let (url, server) = spawn_sse_server(body, Arc::new(Mutex::new(None))).await?;
            let client = ChatClient::new(ChatConfig::new("fixture-key", url, "fixture-model"));
            let mut request = ChatRequest::new(vec![ChatMessage::user("hello")]);
            if single_send {
                request = request.without_retries();
            }
            let mut response = client.stream_chat(request, CancellationToken::new())?;
            assert!(matches!(
                response.next().await,
                Some(Ok(StreamEvent::Finished(FinishReason::EndTurn)))
            ));
            assert!(
                matches!(
                    response.next().await,
                    Some(Err(ChatError::InvalidResponse(_)))
                ),
                "generation event accepted after finish: {trailing}, single_send={single_send}"
            );
            assert!(response.next().await.is_none());
            server.await??;
        }
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn final_chunk_output_and_trailing_usage_remain_valid()
-> Result<(), Box<dyn std::error::Error>> {
    let final_chunk = json!({"choices":[{"delta":{"content":"answer","reasoning_content":"thought"},
        "finish_reason":"stop","future_field":true}],"future_metadata":{"value":1}});
    let accounting = json!({"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":2},
        "future_metadata":{"value":2}});
    for done in ["", "data: [DONE]\n\n"] {
        let body = format!("data: {final_chunk}\n\ndata: {accounting}\n\n{done}");
        let (url, server) = spawn_sse_server(body, Arc::new(Mutex::new(None))).await?;
        let client = ChatClient::new(ChatConfig::new("fixture-key", url, "fixture-model"));
        let mut response =
            client.stream_chat(ChatRequest::new(vec![]), CancellationToken::new())?;
        assert!(
            matches!(response.next().await, Some(Ok(StreamEvent::Thought(text))) if text == "thought")
        );
        assert!(
            matches!(response.next().await, Some(Ok(StreamEvent::Message(text))) if text == "answer")
        );
        assert!(matches!(
            response.next().await,
            Some(Ok(StreamEvent::Finished(FinishReason::EndTurn)))
        ));
        assert!(
            matches!(response.next().await, Some(Ok(StreamEvent::Usage(data))) if data.input_tokens == 5 && data.output_tokens == 2)
        );
        assert!(response.next().await.is_none());
        server.await??;
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn trailing_usage_is_validated_after_finish_without_done()
-> Result<(), Box<dyn std::error::Error>> {
    for single_send in [false, true] {
        for malformed in [false, true] {
            let usage = if malformed {
                json!({"prompt_tokens":5})
            } else {
                json!({"prompt_tokens":5,"completion_tokens":2})
            };
            let finish = json!({"choices":[{"delta":{},"finish_reason":"stop"}]});
            let accounting = json!({"choices":[],"usage":usage});
            let (url, server) = spawn_sse_server(
                format!("data: {finish}\n\ndata: {accounting}\n\n"),
                Arc::new(Mutex::new(None)),
            )
            .await?;
            let client = ChatClient::new(ChatConfig::new("fixture-key", url, "fixture-model"));
            let mut request = ChatRequest::new(vec![ChatMessage::user("hello")]);
            if single_send {
                request = request.without_retries();
            }
            let mut response = client.stream_chat(request, CancellationToken::new())?;
            assert!(matches!(
                response.next().await,
                Some(Ok(StreamEvent::Finished(_)))
            ));
            match response.next().await {
                Some(Err(ChatError::InvalidResponse(_))) if malformed => {}
                Some(Ok(StreamEvent::Usage(data))) if !malformed => {
                    assert_eq!(data.input_tokens, 5);
                    assert_eq!(data.output_tokens, 2);
                }
                other => return Err(format!("unexpected trailing usage event: {other:?}").into()),
            }
            assert!(response.next().await.is_none());
            server.await??;
        }
    }
    Ok(())
}

#[test_log::test]
fn deepseek_config_rejects_blank_api_key_from_environment() {
    assert!(matches!(
        ChatConfig::from_env_fn(|key| match key {
            "LLM_API_KEY" => Some("   ".to_string()),
            _ => None,
        }),
        Err(ChatError::MissingApiKey)
    ));
}

#[test_log::test]
fn finish_reason_length_maps_to_max_tokens() {
    assert_eq!(FinishReason::from_api("length"), FinishReason::MaxTokens);
}

#[test_log::test]
fn finish_reason_tool_calls_maps_to_tool_calls() {
    assert_eq!(
        FinishReason::from_api("tool_calls"),
        FinishReason::ToolCalls
    );
}

#[test_log::test]
fn finish_reason_content_filter_maps_to_refusal() {
    assert_eq!(
        FinishReason::from_api("content_filter"),
        FinishReason::Refusal
    );
}

#[test_log::test]
fn finish_reason_stop_maps_to_end_turn() {
    assert_eq!(FinishReason::from_api("stop"), FinishReason::EndTurn);
}

#[test_log::test]
fn finish_reason_unknown_maps_to_other() {
    assert!(matches!(
        FinishReason::from_api("some_unknown_reason"),
        FinishReason::Other(_)
    ));
}

#[test_log::test]
fn parse_chunk_with_invalid_json_fails() {
    assert!(matches!(
        parse_chat_completion_chunk("not json"),
        Err(ChatError::Json(_))
    ));
}

#[test_log::test]
fn chat_request_model_and_reasoning_effort_accessors() {
    let request = ChatRequest::new(vec![ChatMessage::user("hello")])
        .with_model("custom-model")
        .with_reasoning_effort("medium")
        .with_max_tokens(2_048);

    assert_eq!(request.model(), Some("custom-model"));
    assert_eq!(request.reasoning_effort(), Some("medium"));
    assert_eq!(request.max_tokens(), Some(2_048));
}

#[test_log::test]
fn chat_request_max_tokens_defaults_to_none() {
    let request = ChatRequest::new(vec![ChatMessage::user("hello")]);
    assert_eq!(request.max_tokens(), None);
}

#[test_log::test]
fn chat_request_tool_call_id_accessor() {
    let result = ChatMessage::tool_result("call-42", "done", true);

    assert_eq!(result.tool_call_id(), Some("call-42"));
    assert_eq!(result.role(), MessageRole::Tool);
    assert_eq!(result.content(), "done");
}

#[test_log::test]
fn parse_chunk_with_tool_call_no_function() -> Result<(), ChatError> {
    let fixture = r#"
    {
      "choices": [
        {
          "delta": {
            "tool_calls": [
              {
                "index": 1,
                "id": "call-2"
              }
            ]
          },
          "finish_reason": "tool_calls"
        }
      ]
    }
    "#;

    let updates = parse_chat_completion_chunk(fixture)?;
    let StreamEvent::ToolCallDelta(delta) = &updates[0] else {
        return Err(ChatError::InvalidResponse(
            "expected tool call delta".to_string(),
        ));
    };
    assert_eq!(delta.index(), 1);
    assert_eq!(delta.id(), Some("call-2"));
    assert_eq!(delta.name(), None);
    assert_eq!(delta.arguments(), None);
    assert_eq!(updates[1], StreamEvent::Finished(FinishReason::ToolCalls));
    Ok(())
}

#[test_log::test]
fn parse_chunk_with_no_tool_calls_and_empty_delta() -> Result<(), ChatError> {
    let fixture = r#"
    {
      "choices": [
        {
          "delta": {},
          "finish_reason": "stop"
        }
      ]
    }
    "#;

    let updates = parse_chat_completion_chunk(fixture)?;
    assert_eq!(updates, vec![StreamEvent::Finished(FinishReason::EndTurn)]);
    Ok(())
}

#[test_log::test]
fn tool_call_accessors_expose_fields() {
    let tool_call = ToolCall::new("call-1", "read_file", r#"{"path":"src/lib.rs"}"#);

    assert_eq!(tool_call.id(), "call-1");
    assert_eq!(tool_call.name(), "read_file");
    assert_eq!(tool_call.arguments(), r#"{"path":"src/lib.rs"}"#);
}

#[test_log::test]
fn tool_call_delta_constructs_and_accessors() {
    let delta = ToolCallDelta::new(
        0,
        Some("call-1".to_string()),
        Some("read_file".to_string()),
        Some(r#"{"path":"file"}"#.to_string()),
    );

    assert_eq!(delta.index(), 0);
    assert_eq!(delta.id(), Some("call-1"));
    assert_eq!(delta.name(), Some("read_file"));
    assert_eq!(delta.arguments(), Some(r#"{"path":"file"}"#));
}

#[test_log::test]
fn tool_call_delta_with_empty_fields() {
    let delta = ToolCallDelta::new(0, None, None, None);

    assert_eq!(delta.index(), 0);
    assert_eq!(delta.id(), None);
    assert_eq!(delta.name(), None);
    assert_eq!(delta.arguments(), None);
}

#[test_log::test]
fn chat_message_content_and_tool_calls_accessors() {
    let tool_calls = vec![ToolCall::new("c1", "n", "{}")];
    let assistant = ChatMessage::assistant_with_tool_calls("text", tool_calls);

    assert!(!assistant.tool_calls().is_empty());
    assert_eq!(assistant.tool_calls()[0].name(), "n");
    assert_eq!(assistant.tool_call_id(), None);
}

#[test]
fn assistant_reasoning_roundtrips_separately_and_only_reaches_supported_wire_formats()
-> Result<(), serde_json::Error> {
    let message =
        ChatMessage::assistant_with_tool_calls("", vec![ToolCall::new("call", "echo", "{}")])
            .with_reasoning_content("opaque provider reasoning");
    let persisted = serde_json::to_value(&message)?;
    assert_eq!(serde_json::from_value::<ChatMessage>(persisted)?, message);
    assert_eq!(message.content(), "");
    for model in ["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-flash"] {
        let wire = serde_json::to_value(super::types::WireMessage::for_model(&message, model))?;
        assert_eq!(wire["reasoning_content"], "opaque provider reasoning");
        assert_eq!(wire["content"], "");
    }
    for model in ["openai/gpt-oss-120b", "glm-4.6", "unknown-model"] {
        let wire = serde_json::to_value(super::types::WireMessage::for_model(&message, model))?;
        assert!(wire.get("reasoning_content").is_none());
        assert!(wire.get("content").is_none());
    }
    for message in [
        ChatMessage::assistant("without reasoning"),
        ChatMessage::user("user").with_reasoning_content("not an assistant"),
    ] {
        let wire = serde_json::to_value(super::types::WireMessage::for_model(
            &message,
            "deepseek-v4-pro",
        ))?;
        assert!(wire.get("reasoning_content").is_none());
    }
    Ok(())
}

#[test_log::test]
fn tool_outcomes_roundtrip_without_entering_provider_requests() -> Result<(), serde_json::Error> {
    for success in [true, false] {
        // Identical text must not determine whether the tool succeeded.
        let message = ChatMessage::tool_result("call", "run_command cancelled", success);
        let persisted = serde_json::to_value(&message)?;
        assert_eq!(persisted["tool_success"], success);
        let restored = serde_json::from_value::<ChatMessage>(persisted)?;
        assert_eq!(restored.tool_success(), Some(success));
        for model in ["deepseek-v4-pro", "glm-4.6", "unknown-model"] {
            let wire =
                serde_json::to_value(super::types::WireMessage::for_model(&restored, model))?;
            assert_eq!(
                wire,
                json!({
                    "role": "tool", "content": "run_command cancelled", "tool_call_id": "call"
                })
            );
        }
    }
    for message in [ChatMessage::user("user"), ChatMessage::assistant("answer")] {
        assert_eq!(message.tool_success(), None);
        assert!(serde_json::to_value(message)?.get("tool_success").is_none());
    }
    Ok(())
}

#[test_log::test]
fn chat_message_role_system_and_user() {
    assert_eq!(ChatMessage::system("s").role(), MessageRole::System);
    assert_eq!(ChatMessage::user("u").role(), MessageRole::User);
}

#[test_log::test]
fn chat_request_empty_by_default() {
    let request = ChatRequest::new(vec![]);

    assert!(request.messages().is_empty());
    assert!(request.tools().is_empty());
    assert_eq!(request.model(), None);
    assert_eq!(request.reasoning_effort(), None);
    assert!(request.retries_allowed());
    assert!(!request.without_retries().retries_allowed());
}

#[test_log::test]
fn tool_definition_accessors_expose_fields() {
    let definition = ToolDefinition::new(
        "echo",
        "Echo a value",
        serde_json::json!({
            "type": "object",
            "properties": {
                "value": { "type": "integer" }
            }
        }),
    );

    assert_eq!(definition.name(), "echo");
    assert_eq!(definition.description(), "Echo a value");
    assert_eq!(
        definition.parameters(),
        &serde_json::json!({
            "type": "object",
            "properties": {
                "value": { "type": "integer" }
            }
        })
    );
}

#[test_log::test(tokio::test)]
async fn deepseek_client_reports_parse_errors_from_sse_payloads() -> Result<(), ChatError> {
    let captured_request_body = Arc::new(Mutex::new(None::<String>));
    let response_body = "data: not-json\n\n".to_string();
    let (base_url, server) =
        spawn_sse_server(response_body, Arc::clone(&captured_request_body)).await?;
    let client = ChatClient::new(ChatConfig::new("secret", base_url, "mock-model"));
    let mut stream = client.stream_chat(
        ChatRequest::new(vec![ChatMessage::user("hello")]),
        CancellationToken::new(),
    )?;

    let Err(error) = stream
        .next()
        .await
        .ok_or_else(|| ChatError::InvalidResponse("expected parse error".to_string()))?
    else {
        return Err(ChatError::InvalidResponse(
            "expected invalid JSON to fail".to_string(),
        ));
    };
    assert!(matches!(error, ChatError::Json(_)));

    server
        .await
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?
        .map_err(ChatError::InvalidResponse)?;

    let request_guard = captured_request_body
        .lock()
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?;
    assert!(request_guard.as_ref().is_some());

    Ok(())
}

#[test_log::test(tokio::test)]
async fn fetch_available_models_parses_openai_model_list() -> Result<(), ChatError> {
    let json_body = serde_json::json!({
        "object": "list",
        "data": [
            {"id": "deepseek-v4-pro", "object": "model", "created": 1, "owned_by": "deepseek"},
            {"id": "glm-4.6", "object": "model", "created": 2, "owned_by": "zai"},
            {"id": "deepseek-v4-flash", "object": "model", "created": 3, "owned_by": "deepseek"},
            {"id": "abc-alpha", "object": "model", "created": 4, "owned_by": "org"}
        ]
    })
    .to_string();

    let (base_url, server) =
        spawn_http_json_server("HTTP/1.1 200 OK".to_string(), json_body).await?;
    let client = ChatClient::new(ChatConfig::new("test-key", base_url, "glm-4.6"));

    let catalog = client.fetch_available_models("glm-4.6").await;
    server
        .await
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?
        .map_err(ChatError::InvalidResponse)?;

    assert_eq!(
        catalog.ids,
        vec![
            "glm-4.6",
            "abc-alpha",
            "deepseek-v4-flash",
            "deepseek-v4-pro",
        ]
    );
    Ok(())
}

/// Providers that report `context_window` per model make the static table
/// unnecessary for them; capture it instead of discarding it (daa-models-context-window-9cr3).
#[test_log::test(tokio::test)]
async fn fetch_available_models_captures_reported_context_windows() -> Result<(), ChatError> {
    let json_body = serde_json::json!({
        "object": "list",
        "data": [
            {"id": "openai/gpt-oss-120b", "context_window": 131_072},
            {"id": "qwen/qwen3.8-27b", "context_window": 131_042},
            {"id": "model-without-a-window"},
            {"id": "zero", "context_window": 0},
            {"id": "negative", "context_window": -1},
            {"id": "string", "context_window": "123"},
            {"id": "fraction", "context_window": 1.5},
            {"id": "overflow", "context_window": 1e30},
            {"context_window": 123}
        ]
    })
    .to_string();

    let (base_url, server) =
        spawn_http_json_server("HTTP/1.1 200 OK".to_string(), json_body).await?;
    let client = ChatClient::new(ChatConfig::new("test-key", base_url, "openai/gpt-oss-120b"));

    let catalog = client.fetch_available_models("openai/gpt-oss-120b").await;
    server
        .await
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?
        .map_err(ChatError::InvalidResponse)?;

    assert_eq!(
        catalog.context_window("openai/gpt-oss-120b"),
        Some(131_072),
        "the provider's own figure must be captured verbatim"
    );
    assert_eq!(catalog.context_window("qwen/qwen3.8-27b"), Some(131_042));
    for model in ["zero", "negative", "string", "fraction", "overflow"] {
        assert!(catalog.ids.iter().any(|id| id == model));
        assert_eq!(catalog.context_window(model), None);
    }
    assert_eq!(
        catalog.context_window("model-without-a-window"),
        None,
        "a model the provider reported no window for stays unknown"
    );
    Ok(())
}

#[test_log::test(tokio::test)]
async fn fetch_available_models_falls_back_on_http_error() -> Result<(), ChatError> {
    let json_body = r#"{"error": "internal server error"}"#;
    let (base_url, server) = spawn_http_json_server(
        "HTTP/1.1 500 Internal Server Error".to_string(),
        json_body.to_string(),
    )
    .await?;
    let client = ChatClient::new(ChatConfig::new("test-key", base_url, "my-model"));

    let catalog = client.fetch_available_models("my-model").await;
    server
        .await
        .map_err(|error| ChatError::InvalidResponse(error.to_string()))?
        .map_err(ChatError::InvalidResponse)?;

    assert_eq!(catalog.ids, vec!["my-model"]);
    assert_eq!(
        catalog.context_window("my-model"),
        None,
        "a failed fetch reports no window, leaving the static table to answer"
    );
    Ok(())
}
