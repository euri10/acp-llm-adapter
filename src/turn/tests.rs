#![allow(clippy::indexing_slicing)]
use super::{
    ModelRequestSettings, PromptInput, StopReason as DomainStop, StreamContext, TurnEvent,
};
use crate::acp::{
    PermissionRequester, ReadTextFileRequester, TerminalRequester, ToolCallRequester,
    WriteTextFileRequester, handle_delete_session_request, handle_list_sessions_request,
    handle_load_session_request, handle_new_session_request,
    handle_set_session_config_option_request,
};
use crate::session::{
    DEFAULT_MAX_TURN_REQUESTS, ReasoningEffort, SESSION_CONFIG_MODE_ID, SessionBehavior,
    SessionRecord,
};
use crate::session_store::FilesystemSessionStore;
use crate::test_utils::{FakePermissionRequester, select_current_value};
use crate::tools::{
    AdapterToolRegistry, EmptyToolRegistry, ToolContext, ToolEdit, ToolExecution, ToolExecutor,
    ToolKind, ToolRegistry,
};
use crate::{SessionStore, test_store};
use acp_llm_adapter::error::AdapterError;
use acp_llm_adapter::llm::{
    ChatError, ChatMessage, ChatRequest, FinishReason, LlmClient, MessageRole, StreamEvent,
    ToolCall as ChatToolCall, ToolCallDelta, ToolDefinition, UsageData,
};
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, DeleteSessionRequest, ListSessionsRequest,
    LoadSessionRequest, NewSessionRequest, PromptRequest, RequestPermissionRequest,
    RequestPermissionResponse, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    StopReason, ToolCallContent, ToolCallStatus,
};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, BoxStream};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

fn domain_store() -> Result<SessionStore, AdapterError> {
    let store = test_store();
    store.insert_session(
        "domain".into(),
        SessionRecord {
            selected_content: None,
            selected_content_used: false,
            cwd: PathBuf::from("/workspace"),
            additional_directories: Vec::new(),
            history: Vec::new(),
            active_turn: None,
            mode: SessionBehavior::Ask,
            model: "mock".into(),
            reasoning_effort: ReasoningEffort::Default,
            max_tokens: None,
            permission_allow_always: std::collections::HashSet::new(),
            permission_reject_always: std::collections::HashSet::new(),
            title: String::new(),
            updated_at: String::new(),
            cost_micros: 0,
        },
    )?;

    Ok(store)
}

// The whole harness lifecycle is exercised using domain inputs/events only.
// No ACP handshake, schema value, filesystem, socket or editor is constructed.
#[test_log::test(tokio::test)]
async fn domain_turn_pairs_tool_history_and_cancels_remaining_calls() -> Result<(), AdapterError> {
    let store = domain_store()?;
    let call = |index, id: &str| {
        FakeStreamStep::Event(Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
            index,
            Some(id.into()),
            Some("echo".into()),
            Some("{}".into()),
        ))))
    };
    let finished = |reason| FakeStreamStep::Event(Ok(StreamEvent::Finished(reason)));
    let client = FakeLlmClient::with_streams(vec![
        vec![call(0, "first"), finished(FinishReason::ToolCalls)],
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::Message("done".into()))),
            finished(FinishReason::EndTurn),
        ],
        vec![
            call(0, "second"),
            call(1, "third"),
            finished(FinishReason::ToolCalls),
        ],
    ]);
    let tools = FakeToolRegistry::new();
    let mut events = Vec::new();
    let result = super::handle_prompt_request(
        &store,
        &client,
        &tools,
        None,
        PromptInput {
            session_id: "domain".into(),
            text: "start".into(),
            title: Some("start".into()),
        },
        DEFAULT_MAX_TURN_REQUESTS,
        |event| {
            events.push(event);
            Ok(())
        },
    )
    .await?;
    assert_eq!(result.stop_reason, DomainStop::EndTurn);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TurnEvent::ToolCall { call, .. } if call.id() == "first"))
    );
    assert!(events.iter().any(
        |event| matches!(event, TurnEvent::Message { text, thought: false, .. } if text == "done")
    ));
    {
        let requests = client
            .requests
            .lock()
            .map_err(|e| AdapterError::Internal(e.to_string()))?;
        assert_eq!(requests.len(), 2);
        let feedback = requests[1]
            .messages()
            .last()
            .ok_or_else(|| AdapterError::Internal("missing feedback".into()))?;
        assert_eq!(feedback.role(), MessageRole::Tool);
        assert_eq!(feedback.tool_call_id(), Some("first"));
        assert_eq!(feedback.content(), "tool says hi");
    }
    let result = super::handle_prompt_request(
        &store,
        &client,
        &tools,
        None,
        PromptInput {
            session_id: "domain".into(),
            text: "continue".into(),
            title: None,
        },
        DEFAULT_MAX_TURN_REQUESTS,
        |event| {
            if matches!(event, TurnEvent::ToolResult { .. }) {
                store.cancel_active_turn("domain")?;
            }
            Ok(())
        },
    )
    .await?;
    assert_eq!(result.stop_reason, DomainStop::Cancelled);
    let calls = tools
        .calls
        .lock()
        .map_err(|e| AdapterError::Internal(e.to_string()))?;
    assert_eq!(calls.len(), 2);
    store.with_session("domain", |record| {
        assert!(record.active_turn.is_none());
        assert_eq!(record.history.len(), 8);
        assert_eq!(record.history[6].tool_call_id(), Some("second"));
        assert_eq!(record.history[6].tool_success(), Some(true));
        assert_eq!(record.history[7].tool_call_id(), Some("third"));
        assert_eq!(record.history[7].tool_success(), Some(false));
        assert!(record.history[7].content().contains("cancelled"));
        Ok(())
    })?;
    Ok(())
}

fn domain_prompt(text: &str) -> PromptInput {
    PromptInput {
        session_id: "domain".into(),
        text: text.into(),
        title: None,
    }
}

// Prompt admission: the size check passed, the session is claimed and the user
// message is persisted, all before any provider work.
#[test_log::test(tokio::test)]
async fn admission_is_reported_once_before_provider_work() -> Result<(), AdapterError> {
    let store = domain_store()?;
    let reply = |text: &str| {
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::Message(text.into()))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::EndTurn))),
        ]
    };
    let client = FakeLlmClient::with_streams(vec![reply("one"), reply("two")]);
    let requests = client.requests();
    // (prompt, user message index in history, provider requests made before it)
    for (prompt, expected_index, earlier_requests) in [("first", 0, 0), ("second", 2, 1)] {
        let mut events = Vec::new();
        let mut provider_requests_at_admission = None;
        super::handle_prompt_request(
            &store,
            &client,
            &EmptyToolRegistry,
            None,
            domain_prompt(prompt),
            DEFAULT_MAX_TURN_REQUESTS,
            |event| {
                if matches!(event, TurnEvent::Admitted { .. }) {
                    provider_requests_at_admission = Some(
                        requests
                            .lock()
                            .map_err(|e| AdapterError::Internal(e.to_string()))?
                            .len(),
                    );
                }
                events.push(event);
                Ok(())
            },
        )
        .await?;

        let admitted: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                TurnEvent::Admitted { history_index } => Some(*history_index),
                _ => None,
            })
            .collect();
        assert_eq!(admitted, vec![expected_index], "{prompt}");
        assert!(
            matches!(events.first(), Some(TurnEvent::Admitted { .. })),
            "{prompt}: admission must precede every other event"
        );
        assert_eq!(
            provider_requests_at_admission,
            Some(earlier_requests),
            "{prompt}: admitted after provider work started"
        );
        store.with_session("domain", |record| {
            let message = record.history.get(expected_index);
            assert_eq!(message.map(ChatMessage::content), Some(prompt), "{prompt}");
            Ok(())
        })?;
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn admission_is_not_reported_for_refused_prompts() -> Result<(), Box<dyn std::error::Error>> {
    let mut admitted = 0;
    let mut count = |event: TurnEvent| {
        if matches!(event, TurnEvent::Admitted { .. }) {
            admitted += 1;
        }
        Ok(())
    };
    let client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);

    // Oversized input fails the size check before the session is claimed.
    let store = domain_store()?;
    let oversized = "x".repeat(super::MAX_MESSAGE_BYTES + 1);
    let refused = super::handle_prompt_request(
        &store,
        &client,
        &EmptyToolRegistry,
        None,
        domain_prompt(&oversized),
        DEFAULT_MAX_TURN_REQUESTS,
        &mut count,
    )
    .await;
    assert!(refused.is_err(), "oversized prompt was admitted");

    // A session with an active turn cannot be claimed.
    store.begin_turn(
        "domain",
        CancellationToken::new(),
        ChatMessage::user("busy"),
        None,
    )?;
    let refused = super::handle_prompt_request(
        &store,
        &client,
        &EmptyToolRegistry,
        None,
        domain_prompt("while busy"),
        DEFAULT_MAX_TURN_REQUESTS,
        &mut count,
    )
    .await;
    assert!(refused.is_err(), "busy session was admitted");

    // An unpersisted prompt is not admitted.
    let root = std::env::temp_dir().join(format!("acp-admission-disk-{}", uuid::Uuid::new_v4()));
    std::fs::write(&root, b"not a directory")?;
    let store =
        test_store().with_persistence(crate::session_store::FilesystemSessionStore::new(&root));
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let refused = super::handle_prompt_request(
        &store,
        &client,
        &EmptyToolRegistry,
        None,
        PromptInput {
            session_id: session.session_id.0.to_string(),
            text: "persist first".into(),
            title: None,
        },
        DEFAULT_MAX_TURN_REQUESTS,
        &mut count,
    )
    .await;
    assert!(refused.is_err(), "unpersisted prompt was admitted");
    std::fs::remove_file(root)?;

    assert_eq!(admitted, 0);
    assert!(
        client
            .requests()
            .lock()
            .map_err(|e| e.to_string())?
            .is_empty()
    );
    Ok(())
}

async fn handle_prompt_request(
    store: &SessionStore,
    client: &dyn LlmClient,
    tools: &dyn ToolRegistry,
    connection: Option<&dyn ToolCallRequester>,
    request: PromptRequest,
    limit: std::num::NonZeroUsize,
    mut notify: impl FnMut(SessionNotification) -> Result<(), agent_client_protocol::Error>,
) -> Result<agent_client_protocol::v1::schema::PromptResponse, AdapterError> {
    let input = crate::acp::translate_prompt(
        &request,
        store
            .selected_content_limits(&request.session_id.0)?
            .is_some(),
    )?;
    let executor = crate::acp::EditorTools(connection, None);
    super::handle_prompt_request(
        store,
        client,
        tools,
        Some(&executor),
        input,
        limit,
        |event| {
            crate::acp::turn_events::encode_event(store, &request.session_id, event, &mut notify)
        },
    )
    .await
    .map(crate::acp::turn_events::encode_result)
}

async fn stream_model_turn(
    context: StreamContext<'_>,
    settings: ModelRequestSettings<'_>,
    cancellation: CancellationToken,
    session_id: &agent_client_protocol::v1::schema::SessionId,
    notify: &mut impl FnMut(SessionNotification) -> Result<(), agent_client_protocol::Error>,
) -> Result<super::ModelTurn, AdapterError> {
    let temporary = test_store();
    let store = context.store.unwrap_or(&temporary);
    super::stream_model_turn(
        context,
        settings,
        cancellation,
        &session_id.0,
        &mut |event| crate::acp::turn_events::encode_event(store, session_id, event, notify),
    )
    .await
}

struct FakeLlmClient {
    requests: Arc<Mutex<Vec<ChatRequest>>>,
    streams: Mutex<VecDeque<Vec<FakeStreamStep>>>,
}

impl FakeLlmClient {
    fn new(events: Vec<Result<StreamEvent, ChatError>>) -> Self {
        Self::with_steps(events.into_iter().map(FakeStreamStep::Event).collect())
    }

    fn with_steps(steps: Vec<FakeStreamStep>) -> Self {
        Self::with_streams(vec![steps])
    }

    fn with_streams(streams: Vec<Vec<FakeStreamStep>>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            streams: Mutex::new(VecDeque::from(streams)),
        }
    }

    fn requests(&self) -> Arc<Mutex<Vec<ChatRequest>>> {
        Arc::clone(&self.requests)
    }
}

impl LlmClient for FakeLlmClient {
    fn stream_chat(
        &self,
        request: ChatRequest,
        cancellation_token: CancellationToken,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ChatError>>, ChatError> {
        self.requests
            .lock()
            .map_err(|error| ChatError::InvalidResponse(error.to_string()))?
            .push(request);
        let steps = self
            .streams
            .lock()
            .map_err(|error| ChatError::InvalidResponse(error.to_string()))?
            .pop_front()
            .ok_or_else(|| {
                ChatError::InvalidResponse(
                    "fake client stream was requested too many times".to_string(),
                )
            })?;

        Ok(Box::pin(stream::unfold(
            (VecDeque::from(steps), cancellation_token),
            |(mut steps, cancellation_token)| async move {
                let step = steps.pop_front()?;
                match step {
                    FakeStreamStep::Event(event) => Some((event, (steps, cancellation_token))),
                    FakeStreamStep::WaitForCancel => {
                        cancellation_token.cancelled().await;
                        None
                    }
                }
            },
        )))
    }
}

enum FakeStreamStep {
    Event(Result<StreamEvent, ChatError>),
    WaitForCancel,
}

// Selected-content isolation is an opt-in creation contract, not Plan/YOLO mode.
fn selected_request() -> NewSessionRequest {
    NewSessionRequest::new("/tmp").meta(serde_json::Map::from_iter([(
        "io.github.euri10.louiselm.selectedContent".to_string(),
        serde_json::json!({"version":1,"input_bytes":1024,"output_bytes":128,
            "max_tokens":64,"timeout_ms":1000}),
    )]))
}

#[test_log::test(tokio::test)]
async fn selected_content_is_one_attempt_with_unknown_usage_and_no_persisted_payload()
-> Result<(), AdapterError> {
    let directory = std::env::temp_dir().join(format!("selected-content-{}", uuid::Uuid::new_v4()));
    let persistence = FilesystemSessionStore::new(&directory);
    let store = test_store().with_persistence(persistence);
    let session = handle_new_session_request(&store, &selected_request())?;
    let client = FakeLlmClient::new(vec![
        Ok(StreamEvent::Message("bounded answer".to_string())),
        Ok(StreamEvent::Finished(FinishReason::EndTurn)),
    ]);
    let response = handle_prompt_request(
        &store,
        &client,
        &AdapterToolRegistry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("private selected snapshot")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;
    assert!(
        response.usage.is_none(),
        "absence of a usage event is unknown, not zero"
    );
    {
        let requests = client.requests();
        let requests = requests
            .lock()
            .map_err(|error| AdapterError::Internal(error.to_string()))?;
        assert_eq!(requests[0].max_tokens(), Some(64));
        assert!(!requests[0].retries_allowed());
    }
    assert!(!directory.join(session.session_id.0.as_ref()).exists());
    let repeated = handle_prompt_request(
        &store,
        &client,
        &AdapterToolRegistry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("again")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await;
    assert!(
        matches!(repeated, Err(AdapterError::InvalidRequest(ref message))
        if message == "selected-content Sessions allow one attempt")
    );
    Ok(())
}

#[test_log::test(tokio::test)]
async fn selected_content_denies_every_tool_and_never_requests_a_followup()
-> Result<(), AdapterError> {
    for tool in [
        "read_file",
        "glob",
        "run_command",
        "write_file",
        "update_plan",
        "mcp__server__tool",
    ] {
        let store = test_store();
        let session = handle_new_session_request(&store, &selected_request())?;
        store.set_mode(&session.session_id.0, SessionBehavior::Yolo)?;
        let direct = AdapterToolRegistry
            .execute(
                &ChatToolCall::new("direct", tool, "{}"),
                &ToolContext {
                    session_id: session.session_id.0.to_string(),
                    cwd: "/tmp".into(),
                    additional_directories: Vec::new(),
                    client_capabilities: None,
                },
                &store,
                None,
                CancellationToken::new(),
            )
            .await;
        assert!(!direct.success);
        assert_eq!(
            direct.content,
            "selected-content Sessions refuse all tool calls"
        );
        let client = FakeLlmClient::new(vec![
            Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
                0,
                Some("call-1".to_string()),
                Some(tool.to_string()),
                Some("{}".to_string()),
            ))),
            Ok(StreamEvent::Finished(FinishReason::ToolCalls)),
        ]);
        let result = handle_prompt_request(
            &store,
            &client,
            &AdapterToolRegistry,
            None,
            PromptRequest::new(
                session.session_id.clone(),
                vec![ContentBlock::from("selected source")],
            ),
            DEFAULT_MAX_TURN_REQUESTS,
            |_| Ok(()),
        )
        .await;
        assert!(
            matches!(result, Err(AdapterError::InvalidRequest(ref message))
            if message == "selected-content Sessions refuse all tool calls"),
            "{result:?}"
        );
        let requests = client.requests();
        let requests = requests
            .lock()
            .map_err(|error| AdapterError::Internal(error.to_string()))?;
        assert_eq!(requests.len(), 1);
        assert!(requests[0].tools().is_empty());
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn selected_content_checks_input_and_streamed_answer_and_thought_caps()
-> Result<(), AdapterError> {
    let store = test_store();
    let session = handle_new_session_request(&store, &selected_request())?;
    let client = FakeLlmClient::new(Vec::new());
    let oversized = handle_prompt_request(
        &store,
        &client,
        &AdapterToolRegistry,
        None,
        PromptRequest::new(
            session.session_id,
            vec![ContentBlock::from("x".repeat(1025))],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await;
    assert!(
        matches!(oversized, Err(AdapterError::InvalidParams(ref message))
        if message == "selected-content input byte limit exceeded")
    );
    assert!(
        client
            .requests()
            .lock()
            .map_err(|error| AdapterError::Internal(error.to_string()))?
            .is_empty()
    );

    for event in [
        StreamEvent::Message("x".repeat(129)),
        StreamEvent::Thought("x".repeat(129)),
    ] {
        let session = handle_new_session_request(&store, &selected_request())?;
        let client = FakeLlmClient::new(vec![Ok(event)]);
        let mut published = 0;
        let result = handle_prompt_request(
            &store,
            &client,
            &AdapterToolRegistry,
            None,
            PromptRequest::new(session.session_id, vec![ContentBlock::from("selected")]),
            DEFAULT_MAX_TURN_REQUESTS,
            |notification| {
                if matches!(
                    notification.update,
                    SessionUpdate::AgentMessageChunk(_) | SessionUpdate::AgentThoughtChunk(_)
                ) {
                    published += 1;
                }
                Ok(())
            },
        )
        .await;
        assert!(
            matches!(result, Err(AdapterError::InvalidRequest(ref message))
            if message == "selected-content output byte limit exceeded")
        );
        assert_eq!(published, 0);
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn selected_content_deadline_ends_an_unresponsive_stream() -> Result<(), AdapterError> {
    let store = test_store();
    let mut request = selected_request();
    if let Some(meta) = &mut request.meta {
        meta[crate::selected_content::META_KEY]["timeout_ms"] = serde_json::json!(10);
    }
    let session = handle_new_session_request(&store, &request)?;
    let client = FakeLlmClient::with_steps(vec![FakeStreamStep::WaitForCancel]);
    let result = handle_prompt_request(
        &store,
        &client,
        &AdapterToolRegistry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("selected")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await;
    assert!(
        matches!(result, Err(AdapterError::InvalidRequest(ref message))
        if message == "selected-content deadline exceeded")
    );
    assert!(store.with_session(&session.session_id.0, |record| Ok(
        record.active_turn.is_none()
    ))?);
    Ok(())
}

struct PendingLlmClient {
    started: Arc<Notify>,
}

impl PendingLlmClient {
    fn new(started: Arc<Notify>) -> Self {
        Self { started }
    }
}

impl LlmClient for PendingLlmClient {
    fn stream_chat(
        &self,
        _request: ChatRequest,
        _cancellation_token: CancellationToken,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ChatError>>, ChatError> {
        self.started.notify_one();
        Ok(Box::pin(stream::pending::<Result<StreamEvent, ChatError>>()))
    }
}

struct TransitionRequester {
    permission: FakePermissionRequester,
}

impl TransitionRequester {
    fn new(responses: Vec<RequestPermissionResponse>) -> Self {
        Self {
            permission: FakePermissionRequester::new(responses),
        }
    }

    fn requests(&self) -> Arc<Mutex<Vec<RequestPermissionRequest>>> {
        self.permission.requests()
    }
}

impl PermissionRequester for TransitionRequester {
    fn request_permission(
        &self,
        request: RequestPermissionRequest,
        tool_name: &str,
        cwd: &std::path::Path,
    ) -> BoxFuture<'_, Result<RequestPermissionResponse, agent_client_protocol::Error>> {
        self.permission.request_permission(request, tool_name, cwd)
    }
}

impl ReadTextFileRequester for TransitionRequester {
    fn read_text_file(
        &self,
        _request: agent_client_protocol::v1::schema::ReadTextFileRequest,
    ) -> BoxFuture<
        '_,
        Result<
            agent_client_protocol::v1::schema::ReadTextFileResponse,
            agent_client_protocol::Error,
        >,
    > {
        Box::pin(async move {
            Err(agent_client_protocol::Error::internal_error()
                .data("unexpected read_text_file request"))
        })
    }
}

impl WriteTextFileRequester for TransitionRequester {
    fn write_text_file(
        &self,
        _request: agent_client_protocol::v1::schema::WriteTextFileRequest,
    ) -> BoxFuture<
        '_,
        Result<
            agent_client_protocol::v1::schema::WriteTextFileResponse,
            agent_client_protocol::Error,
        >,
    > {
        Box::pin(async move {
            Err(agent_client_protocol::Error::internal_error()
                .data("unexpected write_text_file request"))
        })
    }
}

impl crate::ToolProgressReporter for TransitionRequester {
    fn report_in_progress(
        &self,
        _session_id: &agent_client_protocol::v1::schema::SessionId,
        _tool_call_id: &str,
    ) {
    }
}

impl TerminalRequester for TransitionRequester {
    fn create_terminal(
        &self,
        _request: agent_client_protocol::v1::schema::CreateTerminalRequest,
    ) -> BoxFuture<
        '_,
        Result<
            agent_client_protocol::v1::schema::CreateTerminalResponse,
            agent_client_protocol::Error,
        >,
    > {
        Box::pin(async move {
            Err(agent_client_protocol::Error::internal_error()
                .data("unexpected create_terminal request"))
        })
    }

    fn terminal_output(
        &self,
        _request: agent_client_protocol::v1::schema::TerminalOutputRequest,
    ) -> BoxFuture<
        '_,
        Result<
            agent_client_protocol::v1::schema::TerminalOutputResponse,
            agent_client_protocol::Error,
        >,
    > {
        Box::pin(async move {
            Err(agent_client_protocol::Error::internal_error()
                .data("unexpected terminal_output request"))
        })
    }

    fn wait_for_terminal_exit(
        &self,
        _request: agent_client_protocol::v1::schema::WaitForTerminalExitRequest,
    ) -> BoxFuture<
        '_,
        Result<
            agent_client_protocol::v1::schema::WaitForTerminalExitResponse,
            agent_client_protocol::Error,
        >,
    > {
        Box::pin(async move {
            Err(agent_client_protocol::Error::internal_error()
                .data("unexpected wait_for_terminal_exit request"))
        })
    }

    fn release_terminal(
        &self,
        _request: agent_client_protocol::v1::schema::ReleaseTerminalRequest,
    ) -> BoxFuture<
        '_,
        Result<
            agent_client_protocol::v1::schema::ReleaseTerminalResponse,
            agent_client_protocol::Error,
        >,
    > {
        Box::pin(async move {
            Err(agent_client_protocol::Error::internal_error()
                .data("unexpected release_terminal request"))
        })
    }

    fn kill_terminal(
        &self,
        _request: agent_client_protocol::v1::schema::KillTerminalRequest,
    ) -> BoxFuture<
        '_,
        Result<
            agent_client_protocol::v1::schema::KillTerminalResponse,
            agent_client_protocol::Error,
        >,
    > {
        Box::pin(async move {
            Err(agent_client_protocol::Error::internal_error()
                .data("unexpected kill_terminal request"))
        })
    }
}

fn assert_normal_request(request: &ChatRequest) {
    assert_eq!(request.messages()[0].role(), MessageRole::System);
    assert!(request.messages()[0].content().contains("coding assistant"));
    assert!(!request.messages()[0].content().contains("Plan mode"));
    assert!(
        request
            .tools()
            .iter()
            .any(|tool| tool.name() == "write_file")
    );
    assert!(
        request
            .tools()
            .iter()
            .any(|tool| tool.name() == "run_command")
    );
    assert!(
        request
            .tools()
            .iter()
            .any(|tool| tool.name() == "update_plan")
    );
}

fn assert_plan_mode_exit_notifications(notifications: &[SessionNotification]) {
    assert!(notifications.iter().any(|notification| matches!(
        notification.update,
        SessionUpdate::CurrentModeUpdate(ref update)
            if update.current_mode_id.0.as_ref() == "accept-edits"
    )));
    assert!(notifications.iter().any(|notification| matches!(
        notification.update,
        SessionUpdate::ConfigOptionUpdate(ref update)
            if select_current_value(&update.config_options, SESSION_CONFIG_MODE_ID)
                .is_ok_and(|value| value == "accept-edits")
    )));
}

fn assert_plan_exit_permission(
    requests: &Arc<Mutex<Vec<RequestPermissionRequest>>>,
) -> Result<(), agent_client_protocol::Error> {
    let request_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard.len(), 1);
    assert_eq!(
        request_guard[0].tool_call.fields.title.as_deref(),
        Some("Approve plan and switch to Accept Edits")
    );
    assert_eq!(request_guard[0].options.len(), 2);
    Ok(())
}

struct FakeToolRegistry {
    definitions: Vec<ToolDefinition>,
    result: ToolExecution,
    calls: Arc<Mutex<Vec<ChatToolCall>>>,
}

struct PlanModeToolRegistry {
    definitions: Vec<ToolDefinition>,
    calls: Arc<Mutex<Vec<ChatToolCall>>>,
}

struct ExitBatchRegistry {
    calls: Arc<Mutex<Vec<String>>>,
}

impl ToolRegistry for ExitBatchRegistry {
    fn definitions(
        &self,
        _context: &ToolContext,
        _store: &SessionStore,
    ) -> Result<Vec<ToolDefinition>, AdapterError> {
        Ok([
            "exit_plan_mode",
            "read_file",
            "write_file",
            "mcp__server__tool",
        ]
        .into_iter()
        .map(|name| ToolDefinition::new(name, name, serde_json::json!({"type":"object"})))
        .collect())
    }

    fn kind(&self, name: &str) -> ToolKind {
        match name {
            "exit_plan_mode" => ToolKind::Think,
            "read_file" => ToolKind::Read,
            "write_file" => ToolKind::Edit,
            _ => crate::mcp_tool_kind(),
        }
    }

    fn execute<'a>(
        &'a self,
        call: &'a ChatToolCall,
        context: &'a ToolContext,
        store: &'a SessionStore,
        _executor: Option<&'a dyn ToolExecutor>,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'a, ToolExecution> {
        Box::pin(async move {
            if let Ok(mut calls) = self.calls.lock() {
                calls.push(call.name().to_owned());
            }
            if call.name() == "exit_plan_mode" {
                if let Err(error) =
                    store.set_mode(&context.session_id, SessionBehavior::AcceptEdits)
                {
                    return ToolExecution::failed(error.to_string());
                }
                ToolExecution::completed("approved", serde_json::json!({"mode_id":"accept-edits"}))
            } else {
                ToolExecution::completed("executed", serde_json::json!({}))
            }
        })
    }
}

fn exit_batch_client(names: &[&str]) -> FakeLlmClient {
    let mut events = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
                index,
                Some(format!("call-{index}")),
                Some((*name).to_owned()),
                Some("{}".into()),
            )))
        })
        .collect::<Vec<_>>();
    events.push(Ok(StreamEvent::Finished(FinishReason::ToolCalls)));
    FakeLlmClient::new(events)
}

#[test_log::test(tokio::test)]
async fn plan_exit_batch_refuses_unadvertised_and_later_calls() -> Result<(), AdapterError> {
    let store = domain_store()?;
    store.set_mode("domain", SessionBehavior::Plan)?;
    let client = exit_batch_client(&[
        "exit_plan_mode",
        "write_file",
        "mcp__server__tool",
        "read_file",
    ]);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let registry = ExitBatchRegistry {
        calls: Arc::clone(&calls),
    };
    let mut results = Vec::new();
    super::handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        domain_prompt("plan"),
        std::num::NonZeroUsize::MIN,
        |event| {
            if let TurnEvent::ToolResult { call, result } = event {
                results.push((call.name().to_owned(), result));
            }
            Ok(())
        },
    )
    .await?;
    let requests = client.requests();
    let requests = requests
        .lock()
        .map_err(|e| AdapterError::Internal(e.to_string()))?;
    let advertised: Vec<_> = requests[0]
        .tools()
        .iter()
        .map(ToolDefinition::name)
        .collect();
    let executed = calls
        .lock()
        .map_err(|e| AdapterError::Internal(e.to_string()))?;
    assert_eq!(
        *executed,
        ["exit_plan_mode"],
        "advertised={advertised:?}, results={results:?}"
    );
    for (name, result) in &results[1..] {
        assert!(
            !result.success,
            "advertised={advertised:?}, refused={name}: {result:?}"
        );
    }
    store.with_session("domain", |record| {
        for message in record
            .history
            .iter()
            .filter(|m| m.tool_call_id().is_some_and(|id| id != "call-0"))
        {
            assert_eq!(
                message.tool_success(),
                Some(false),
                "advertised={advertised:?}, result={message:?}"
            );
        }
        Ok(())
    })?;
    Ok(())
}

#[test_log::test(tokio::test)]
async fn cancelled_plan_exit_announces_the_stored_mode() -> Result<(), AdapterError> {
    let store = domain_store()?;
    store.set_mode("domain", SessionBehavior::Plan)?;
    let client = exit_batch_client(&["exit_plan_mode"]);
    let registry = ExitBatchRegistry {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let mut modes = Vec::new();
    let response = super::handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        domain_prompt("plan"),
        std::num::NonZeroUsize::MIN,
        |event| {
            match event {
                TurnEvent::ToolResult { .. } => store.cancel_active_turn("domain")?,
                TurnEvent::ModeChanged(mode) => modes.push(mode),
                _ => {}
            }
            Ok(())
        },
    )
    .await?;
    assert_eq!(response.stop_reason, DomainStop::Cancelled);
    assert_eq!(modes, [store.session_behavior("domain")?]);
    assert_eq!(modes, [SessionBehavior::AcceptEdits]);
    Ok(())
}

#[test_log::test(tokio::test)]
async fn plan_request_refuses_unadvertised_mcp_after_editor_changes_mode()
-> Result<(), AdapterError> {
    let store = domain_store()?;
    store.set_mode("domain", SessionBehavior::Plan)?;
    let client = exit_batch_client(&["mcp__server__tool"]);
    let registry = PlanModeToolRegistry::new();
    let calls = registry.calls();
    let mut results = Vec::new();
    super::handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        domain_prompt("plan"),
        std::num::NonZeroUsize::MIN,
        |event| {
            match event {
                TurnEvent::ToolCall { .. } => {
                    store.set_mode("domain", SessionBehavior::AcceptEdits)?;
                }
                TurnEvent::ToolResult { call, result } => {
                    results.push((call.name().to_owned(), result));
                }
                _ => {}
            }
            Ok(())
        },
    )
    .await?;
    let requests = client.requests();
    let requests = requests
        .lock()
        .map_err(|e| AdapterError::Internal(e.to_string()))?;
    let advertised: Vec<_> = requests[0]
        .tools()
        .iter()
        .map(ToolDefinition::name)
        .collect();
    assert!(!advertised.contains(&"mcp__server__tool"), "{advertised:?}");
    assert!(
        calls
            .lock()
            .map_err(|e| AdapterError::Internal(e.to_string()))?
            .is_empty(),
        "advertised={advertised:?}, refused calls={results:?}"
    );
    assert_eq!(
        results[0].1.content,
        "tool was not advertised for this request"
    );
    store.with_session("domain", |record| {
        let result = record
            .history
            .last()
            .ok_or_else(|| AdapterError::Internal("missing result".into()))?;
        assert_eq!(result.tool_success(), Some(false));
        Ok(())
    })?;
    Ok(())
}

impl PlanModeToolRegistry {
    fn new() -> Self {
        let definitions = vec![
            ToolDefinition::new(
                "read_file",
                "Read a text file",
                serde_json::json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"],
                    "additionalProperties": false,
                }),
            ),
            ToolDefinition::new(
                "update_plan",
                "Update the current plan",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "entries": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "content": { "type": "string" },
                                    "priority": { "type": "string" },
                                    "status": { "type": "string" },
                                },
                                "required": ["content", "priority", "status"],
                                "additionalProperties": false,
                            },
                        },
                    },
                    "required": ["entries"],
                    "additionalProperties": false,
                }),
            ),
            ToolDefinition::new(
                "write_file",
                "Write a text file",
                serde_json::json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"],
                    "additionalProperties": false,
                }),
            ),
            ToolDefinition::new(
                "run_command",
                "Run a shell command",
                serde_json::json!({
                    "type": "object",
                    "properties": { "command": { "type": "string" } },
                    "required": ["command"],
                    "additionalProperties": false,
                }),
            ),
            ToolDefinition::new(
                "mcp__server__tool",
                "MCP tool",
                serde_json::json!({
                    "type": "object",
                    "properties": { "input": { "type": "string" } },
                    "required": ["input"],
                    "additionalProperties": false,
                }),
            ),
        ];

        Self {
            definitions,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn calls(&self) -> Arc<Mutex<Vec<ChatToolCall>>> {
        Arc::clone(&self.calls)
    }
}

impl ToolRegistry for PlanModeToolRegistry {
    fn definitions(
        &self,
        _context: &ToolContext,
        _store: &SessionStore,
    ) -> Result<Vec<ToolDefinition>, AdapterError> {
        Ok(self.definitions.clone())
    }

    fn kind(&self, name: &str) -> ToolKind {
        match name {
            "read_file" => ToolKind::Read,
            "update_plan" => ToolKind::Think,
            "write_file" => ToolKind::Edit,
            "run_command" => ToolKind::Execute,
            name if crate::is_mcp_tool_name(name) => crate::mcp_tool_kind(),
            _ => ToolKind::Other,
        }
    }

    fn execute<'a>(
        &'a self,
        call: &'a ChatToolCall,
        _context: &'a ToolContext,
        _store: &'a SessionStore,
        _connection: Option<&'a dyn ToolExecutor>,
        _cancellation_token: CancellationToken,
    ) -> BoxFuture<'a, ToolExecution> {
        Box::pin(async move {
            self.calls
                .lock()
                .map(|mut calls| calls.push(call.clone()))
                .ok();
            ToolExecution::failed("unexpected tool execution in plan mode")
        })
    }
}

impl FakeToolRegistry {
    fn new() -> Self {
        Self {
            definitions: vec![ToolDefinition::new(
                "echo",
                "Echo a message",
                serde_json::json!({
                    "type": "object",
                    "properties": { "message": { "type": "string" } },
                }),
            )],
            result: ToolExecution::completed(
                "tool says hi",
                serde_json::json!({ "message": "tool says hi" }),
            ),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn calls(&self) -> Arc<Mutex<Vec<ChatToolCall>>> {
        Arc::clone(&self.calls)
    }
}

impl ToolRegistry for FakeToolRegistry {
    fn definitions(
        &self,
        _context: &ToolContext,
        _store: &SessionStore,
    ) -> Result<Vec<ToolDefinition>, AdapterError> {
        Ok(self.definitions.clone())
    }

    fn kind(&self, _name: &str) -> ToolKind {
        ToolKind::Other
    }

    fn execute<'a>(
        &'a self,
        call: &'a ChatToolCall,
        _context: &'a ToolContext,
        _store: &'a SessionStore,
        _connection: Option<&'a dyn ToolExecutor>,
        _cancellation_token: CancellationToken,
    ) -> BoxFuture<'a, ToolExecution> {
        Box::pin(async move {
            self.calls
                .lock()
                .map(|mut calls| calls.push(call.clone()))
                .ok();
            self.result.clone()
        })
    }
}

fn assert_diff_tool_update(
    notification: &SessionNotification,
) -> Result<(), agent_client_protocol::Error> {
    let SessionUpdate::ToolCallUpdate(update) = &notification.update else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected tool call update")
        );
    };
    let Some(content) = &update.fields.content else {
        return Err(
            agent_client_protocol::Error::internal_error().data("missing tool call update content")
        );
    };
    let Some(ToolCallContent::Diff(diff)) = content.first() else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected diff tool call content")
        );
    };
    assert_eq!(diff.path, PathBuf::from("src/lib.rs"));
    assert_eq!(diff.old_text, Some("old text".to_string()));
    assert_eq!(diff.new_text, "new text");

    let Some(locations) = &update.fields.locations else {
        return Err(agent_client_protocol::Error::internal_error()
            .data("missing tool call update locations"));
    };
    let Some(location) = locations.first() else {
        return Err(
            agent_client_protocol::Error::internal_error().data("missing tool call location")
        );
    };
    assert_eq!(location.path, PathBuf::from("src/lib.rs"));
    assert_eq!(location.line, Some(7));

    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_uses_updated_session_model_and_reasoning()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    handle_set_session_config_option_request(
        &store,
        &SetSessionConfigOptionRequest::new(
            session.session_id.clone(),
            crate::SESSION_CONFIG_MODEL_ID,
            "deepseek-v4-flash",
        ),
    )?;
    handle_set_session_config_option_request(
        &store,
        &SetSessionConfigOptionRequest::new(
            session.session_id.clone(),
            crate::SESSION_CONFIG_REASONING_EFFORT_ID,
            "max",
        ),
    )?;

    let client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);
    let requests = client.requests();

    let response = handle_prompt_request(
        &store,
        &client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(session.session_id, vec![ContentBlock::from("hi")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    let request_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard.len(), 1);
    assert_eq!(request_guard[0].model(), Some("deepseek-v4-flash"));
    assert_eq!(request_guard[0].reasoning_effort(), Some("max"));

    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_uses_updated_session_max_tokens() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    handle_set_session_config_option_request(
        &store,
        &SetSessionConfigOptionRequest::new(
            session.session_id.clone(),
            crate::SESSION_CONFIG_MAX_TOKENS_ID,
            "8192",
        ),
    )?;

    let client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);
    let requests = client.requests();

    handle_prompt_request(
        &store,
        &client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(session.session_id, vec![ContentBlock::from("hi")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    let request_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard[0].max_tokens(), Some(8_192));

    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_omits_max_tokens_by_default() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;

    let client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);
    let requests = client.requests();

    handle_prompt_request(
        &store,
        &client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(session.session_id, vec![ContentBlock::from("hi")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    let request_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard[0].max_tokens(), None);

    Ok(())
}

#[test_log::test(tokio::test)]
async fn live_mode_changes_control_dispatch_and_next_request() -> Result<(), AdapterError> {
    for (before, after) in [
        (SessionBehavior::Ask, SessionBehavior::Plan),
        (SessionBehavior::Plan, SessionBehavior::Ask),
    ] {
        let store = domain_store()?;
        store.set_mode("domain", before)?;
        let client = FakeLlmClient::with_streams(vec![
            vec![
                FakeStreamStep::Event(Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
                    0,
                    Some("call".into()),
                    Some("run_command".into()),
                    Some("{}".into()),
                )))),
                FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::ToolCalls))),
            ],
            vec![FakeStreamStep::Event(Ok(StreamEvent::Finished(
                FinishReason::EndTurn,
            )))],
        ]);
        let registry = PlanModeToolRegistry::new();
        super::handle_prompt_request(
            &store,
            &client,
            &registry,
            None,
            PromptInput {
                session_id: "domain".into(),
                text: "work".into(),
                title: None,
            },
            DEFAULT_MAX_TURN_REQUESTS,
            |event| {
                if matches!(event, TurnEvent::ToolCall { .. }) {
                    store.set_mode("domain", after)?;
                }
                Ok(())
            },
        )
        .await?;
        let calls = registry
            .calls
            .lock()
            .map_err(|error| AdapterError::Internal(error.to_string()))?;
        assert!(
            calls.is_empty(),
            "the call must satisfy both the advertised set and the live mode"
        );
        let requests = client
            .requests
            .lock()
            .map_err(|error| AdapterError::Internal(error.to_string()))?;
        assert_eq!(requests.len(), 2);
        let result = requests[1]
            .messages()
            .last()
            .ok_or_else(|| AdapterError::Internal("missing rejected tool result".into()))?;
        assert_eq!(result.tool_success(), Some(false));
        assert_eq!(
            result.content(),
            if before == SessionBehavior::Plan {
                "tool was not advertised for this request"
            } else {
                "plan mode refuses run_command tool calls"
            }
        );
        for (request, behavior) in requests.iter().zip([before, after]) {
            assert_eq!(
                request.messages()[0].content().contains("Plan mode"),
                behavior == SessionBehavior::Plan
            );
            assert_eq!(
                request
                    .tools()
                    .iter()
                    .any(|tool| tool.name() == "run_command"),
                behavior != SessionBehavior::Plan
            );
        }
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn plan_mode_injects_instructions_and_filters_mutating_tools()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    store.set_mode(&session.session_id.0, SessionBehavior::Plan)?;

    let client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);
    let requests = client.requests();
    let registry = PlanModeToolRegistry::new();

    handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("make a plan")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    let request_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard.len(), 1);
    let request = &request_guard[0];
    assert_eq!(request.messages().len(), 2);
    assert_eq!(request.messages()[0].role(), MessageRole::System);
    assert!(request.messages()[0].content().contains("Plan mode"));
    assert!(request.messages()[0].content().contains("update_plan"));
    assert_eq!(request.messages()[1].role(), MessageRole::User);
    assert_eq!(request.messages()[1].content(), "make a plan");

    let tool_names = request
        .tools()
        .iter()
        .map(|tool| tool.name().to_string())
        .collect::<Vec<_>>();
    assert_eq!(tool_names, vec!["read_file", "update_plan"]);

    let state_guard = store
        .state
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let stored = state_guard
        .sessions
        .get(session.session_id.0.as_ref())
        .ok_or_else(|| {
            agent_client_protocol::Error::internal_error().data("missing stored session")
        })?;
    assert_eq!(stored.mode, SessionBehavior::Plan);
    assert_eq!(stored.history.len(), 2);
    assert_eq!(stored.history[0].role(), MessageRole::User);
    assert_eq!(stored.history[1].role(), MessageRole::Assistant);

    Ok(())
}

#[test_log::test(tokio::test)]
async fn plan_mode_refuses_disallowed_tool_calls_before_execution()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    store.set_mode(&session.session_id.0, SessionBehavior::Plan)?;

    let client = FakeLlmClient::with_streams(vec![
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
                0,
                Some("call-1".to_string()),
                Some("run_command".to_string()),
                Some(serde_json::json!({ "command": "echo hi" }).to_string()),
            )))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::ToolCalls))),
        ],
        vec![FakeStreamStep::Event(Ok(StreamEvent::Finished(
            FinishReason::EndTurn,
        )))],
    ]);
    let registry = PlanModeToolRegistry::new();
    let calls = registry.calls();

    let response = handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("make a plan")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    let calls_guard = calls
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert!(calls_guard.is_empty());

    Ok(())
}

#[test_log::test(tokio::test)]
async fn leaving_plan_mode_restores_normal_request_assembly()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let client = FakeLlmClient::with_streams(vec![
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::Message("plan complete".to_string()))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::EndTurn))),
        ],
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::Message("work complete".to_string()))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::EndTurn))),
        ],
    ]);
    let requests = client.requests();
    let registry = PlanModeToolRegistry::new();

    store.set_mode(&session.session_id.0, SessionBehavior::Plan)?;
    handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("make a plan")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    store.set_mode(&session.session_id.0, SessionBehavior::Ask)?;
    handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        PromptRequest::new(session.session_id, vec![ContentBlock::from("do the work")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    let request_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard.len(), 2);
    assert_eq!(request_guard[0].messages().len(), 2);
    assert_eq!(request_guard[0].messages()[0].role(), MessageRole::System);
    assert!(
        request_guard[1]
            .messages()
            .iter()
            .all(|message| !message.content().contains("Plan mode"))
    );
    assert_eq!(
        request_guard[1].messages().last().map(ChatMessage::content),
        Some("do the work")
    );
    let tool_names = request_guard[1]
        .tools()
        .iter()
        .map(|tool| tool.name().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        tool_names,
        vec![
            "read_file".to_string(),
            "update_plan".to_string(),
            "write_file".to_string(),
            "run_command".to_string(),
            "mcp__server__tool".to_string(),
        ]
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn plan_mode_exit_transition_updates_mode_and_restores_normal_behavior()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    store.set_mode(&session.session_id.0, SessionBehavior::Plan)?;

    let client = FakeLlmClient::with_streams(vec![
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
                0,
                Some("call-exit".to_string()),
                Some("exit_plan_mode".to_string()),
                Some("{}".to_string()),
            )))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::ToolCalls))),
        ],
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::Message("work complete".to_string()))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::EndTurn))),
        ],
    ]);
    let requests = client.requests();
    let requester = TransitionRequester::new(vec![RequestPermissionResponse::new(
        agent_client_protocol::v1::schema::RequestPermissionOutcome::Selected(
            agent_client_protocol::v1::schema::SelectedPermissionOutcome::new("allow_once"),
        ),
    )]);
    let requester_requests = requester.requests();
    let registry = AdapterToolRegistry;
    let mut notifications = Vec::new();

    let response = handle_prompt_request(
        &store,
        &client,
        &registry,
        Some(&requester as &dyn ToolCallRequester),
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("make a plan")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |notification| {
            notifications.push(notification);
            Ok(())
        },
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_plan_mode_exit_notifications(&notifications);

    {
        let request_guard = requests
            .lock()
            .map_err(agent_client_protocol::Error::into_internal_error)?;
        assert_eq!(request_guard.len(), 1);
        assert!(
            request_guard[0]
                .tools()
                .iter()
                .any(|tool| tool.name() == "exit_plan_mode")
        );
    }

    assert_plan_exit_permission(&requester_requests)?;

    {
        let state_guard = store
            .state
            .lock()
            .map_err(agent_client_protocol::Error::into_internal_error)?;
        let stored = state_guard
            .sessions
            .get(session.session_id.0.as_ref())
            .ok_or_else(|| {
                agent_client_protocol::Error::internal_error()
                    .data("missing stored session after transition")
            })?;
        assert_eq!(stored.mode, SessionBehavior::AcceptEdits);
    }

    handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        PromptRequest::new(session.session_id, vec![ContentBlock::from("do the work")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    {
        let request_guard = requests
            .lock()
            .map_err(agent_client_protocol::Error::into_internal_error)?;
        assert_eq!(request_guard.len(), 2);
        assert_normal_request(&request_guard[1]);
    }

    Ok(())
}

#[test_log::test(tokio::test)]
async fn failed_first_prompt_survives_restart_and_resume() -> Result<(), Box<dyn std::error::Error>>
{
    let root = std::env::temp_dir().join(format!("acp-failed-prompt-{}", uuid::Uuid::new_v4()));
    let persistence = FilesystemSessionStore::new(&root);
    let store = test_store().with_persistence(persistence.clone());
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    // Observed in session-7801c332-5e18-4a3b-a144-da8d49082c22/log.jsonl:4:
    // the first provider request fails before any assistant output (louiselm-xd0sn).
    let client = FakeLlmClient::new(vec![Err(ChatError::Transport(Box::new(
        std::io::Error::other("unexpected HTTP status code: 402 Payment Required"),
    )))]);
    let Err(error) = handle_prompt_request(
        &store,
        &client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("original request")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await
    else {
        return Err("provider failure must remain an error".into());
    };
    assert!(error.to_string().contains("402 Payment Required"));
    drop(store);

    let restarted = test_store().with_persistence(persistence.clone());
    let listed = handle_list_sessions_request(&restarted, &ListSessionsRequest::new())?;
    assert_eq!(
        listed.sessions.len(),
        1,
        "failed prompt must remain discoverable"
    );
    assert_eq!(listed.sessions[0].session_id, session.session_id);
    let mut replay = Vec::new();
    handle_load_session_request(
        &restarted,
        &LoadSessionRequest::new(session.session_id.clone(), "/tmp"),
        |notification| {
            replay.push(notification);
            Ok(())
        },
    )
    .await?;
    assert!(replay.iter().any(|notification| matches!(&notification.update,
        SessionUpdate::UserMessageChunk(chunk) if chunk.content == ContentBlock::from("original request"))));

    let client = FakeLlmClient::new(vec![
        Ok(StreamEvent::Message("recovered".to_string())),
        Ok(StreamEvent::Finished(FinishReason::EndTurn)),
    ]);
    handle_prompt_request(
        &restarted,
        &client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("continue")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;
    assert_eq!(
        persistence
            .load_record(session.session_id.0.as_ref())?
            .history,
        vec![
            ChatMessage::user("original request"),
            ChatMessage::user("continue"),
            ChatMessage::assistant("recovered"),
        ]
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_persistence_failure_prevents_provider_work_and_releases_turn()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("acp-prompt-disk-{}", uuid::Uuid::new_v4()));
    std::fs::write(&root, b"not a directory")?;
    let store =
        test_store().with_persistence(crate::session_store::FilesystemSessionStore::new(&root));
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);
    for _ in 0..2 {
        let Err(error) = handle_prompt_request(
            &store,
            &client,
            &EmptyToolRegistry,
            None,
            PromptRequest::new(
                session.session_id.clone(),
                vec![ContentBlock::from("persist first")],
            ),
            DEFAULT_MAX_TURN_REQUESTS,
            |_| Ok(()),
        )
        .await
        else {
            return Err("unwritable store must fail the prompt".into());
        };
        assert!(error.to_string().contains("Not a directory"), "{error}");
        assert!(
            client
                .requests()
                .lock()
                .map_err(|e| e.to_string())?
                .is_empty()
        );
    }
    std::fs::remove_file(root)?;
    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_streams_updates_and_stores_history() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let client = FakeLlmClient::new(vec![
        Ok(StreamEvent::Thought("thinking".to_string())),
        Ok(StreamEvent::Message("hello".to_string())),
        Ok(StreamEvent::Message(" world".to_string())),
        Ok(StreamEvent::Finished(FinishReason::EndTurn)),
    ]);
    let requests = client.requests();
    let mut notifications = Vec::new();

    let response = handle_prompt_request(
        &store,
        &client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(session.session_id.clone(), vec![ContentBlock::from("hi")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |notification| {
            notifications.push(notification);
            Ok(())
        },
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(notifications.len(), 4);
    let SessionUpdate::SessionInfoUpdate(session_info_update) = &notifications[0].update else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected session info update")
        );
    };
    assert!(session_info_update.title.is_value());
    assert!(session_info_update.updated_at.is_value());
    let SessionUpdate::AgentThoughtChunk(thought_chunk) = &notifications[1].update else {
        return Err(agent_client_protocol::Error::internal_error().data("expected thought chunk"));
    };
    let SessionUpdate::AgentMessageChunk(first_message_chunk) = &notifications[2].update else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected first message chunk")
        );
    };
    let SessionUpdate::AgentMessageChunk(second_message_chunk) = &notifications[3].update else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected second message chunk")
        );
    };
    assert!(thought_chunk.message_id.is_some());
    assert!(first_message_chunk.message_id.is_some());
    assert_eq!(
        first_message_chunk.message_id,
        second_message_chunk.message_id
    );
    assert_ne!(thought_chunk.message_id, first_message_chunk.message_id);

    let request_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard.len(), 1);
    assert_eq!(request_guard[0].messages()[1].content(), "hi");
    drop(request_guard);

    let state_guard = store
        .state
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let stored = state_guard
        .sessions
        .get(session.session_id.0.as_ref())
        .ok_or_else(|| {
            agent_client_protocol::Error::internal_error().data("missing stored session")
        })?;
    assert_eq!(stored.history.len(), 2);
    assert_eq!(stored.history[0].content(), "hi");
    assert_eq!(stored.history[1].content(), "hello world");

    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_does_not_emit_plan_from_plain_text() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);
    let mut notifications = Vec::new();

    let response = handle_prompt_request(
        &store,
        &client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(
            session.session_id,
            vec![ContentBlock::from(
                "first sentence. second sentence. third sentence.",
            )],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |notification| {
            notifications.push(notification);
            Ok(())
        },
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(notifications.len(), 1);
    assert!(
        !notifications
            .iter()
            .any(|notification| matches!(notification.update, SessionUpdate::Plan(_)))
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_emits_explicit_plan_update_from_tool_call()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let client = FakeLlmClient::with_streams(vec![
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
                0,
                Some("call-plan".to_string()),
                Some("update_plan".to_string()),
                Some(
                    serde_json::json!({
                        "entries": [
                            {
                                "content": "Inspect the failing tests",
                                "priority": "high",
                                "status": "in_progress",
                            },
                            {
                                "content": "Land the fix",
                                "priority": "medium",
                                "status": "pending",
                            },
                        ]
                    })
                    .to_string(),
                ),
            )))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::ToolCalls))),
        ],
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::Message("plan updated".to_string()))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::EndTurn))),
        ],
    ]);
    let mut notifications = Vec::new();

    let response = handle_prompt_request(
        &store,
        &client,
        &AdapterToolRegistry,
        None,
        PromptRequest::new(session.session_id, vec![ContentBlock::from("make a plan")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |notification| {
            notifications.push(notification);
            Ok(())
        },
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert!(matches!(
        notifications[0].update,
        SessionUpdate::SessionInfoUpdate(_)
    ));
    assert!(matches!(
        notifications[1].update,
        SessionUpdate::ToolCall(_)
    ));
    assert!(matches!(
        notifications[2].update,
        SessionUpdate::ToolCallUpdate(_)
    ));
    let SessionUpdate::Plan(plan) = &notifications[3].update else {
        return Err(agent_client_protocol::Error::internal_error().data("expected plan update"));
    };
    assert_eq!(plan.entries.len(), 2);
    assert_eq!(plan.entries[0].content, "Inspect the failing tests");
    assert_eq!(
        plan.entries[0].priority,
        agent_client_protocol::v1::schema::PlanEntryPriority::High
    );
    assert_eq!(
        plan.entries[0].status,
        agent_client_protocol::v1::schema::PlanEntryStatus::InProgress
    );
    assert_eq!(plan.entries[1].content, "Land the fix");
    assert_eq!(
        plan.entries[1].priority,
        agent_client_protocol::v1::schema::PlanEntryPriority::Medium
    );
    assert_eq!(
        plan.entries[1].status,
        agent_client_protocol::v1::schema::PlanEntryStatus::Pending
    );
    assert!(matches!(
        notifications[4].update,
        SessionUpdate::AgentMessageChunk(_)
    ));
    assert!(
        notifications
            .iter()
            .any(|notification| matches!(notification.update, SessionUpdate::Plan(_)))
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_omits_unchanged_title_in_session_info_update()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;

    let first_client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);
    handle_prompt_request(
        &store,
        &first_client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("first prompt")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    let second_client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);
    let mut notifications = Vec::new();
    let response = handle_prompt_request(
        &store,
        &second_client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(
            session.session_id,
            vec![ContentBlock::from("second prompt")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |notification| {
            notifications.push(notification);
            Ok(())
        },
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(notifications.len(), 1);
    let SessionUpdate::SessionInfoUpdate(session_info_update) = &notifications[0].update else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected session info update")
        );
    };
    assert!(session_info_update.title.is_undefined());
    assert!(session_info_update.updated_at.is_value());

    Ok(())
}

#[test_log::test(tokio::test)]
async fn cancel_notification_stops_active_prompt() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let session_id = session.session_id.clone();
    let client = Arc::new(FakeLlmClient::with_steps(vec![
        FakeStreamStep::Event(Ok(StreamEvent::Message("partial".to_string()))),
        FakeStreamStep::WaitForCancel,
    ]));
    let (notification_tx, mut notification_rx) =
        tokio::sync::mpsc::unbounded_channel::<SessionNotification>();

    let prompt_store = store.clone();
    let prompt_session_id = session_id.clone();
    let prompt_client = Arc::clone(&client);
    let prompt_task = tokio::spawn(async move {
        handle_prompt_request(
            &prompt_store,
            prompt_client.as_ref(),
            &EmptyToolRegistry,
            None,
            PromptRequest::new(prompt_session_id, vec![ContentBlock::from("cancel me")]),
            DEFAULT_MAX_TURN_REQUESTS,
            |notification| {
                notification_tx
                    .send(notification)
                    .map_err(agent_client_protocol::Error::into_internal_error)?;
                Ok(())
            },
        )
        .await
    });

    let plan_notification = notification_rx.recv().await.ok_or_else(|| {
        agent_client_protocol::Error::internal_error().data("missing session info update")
    })?;
    let SessionUpdate::SessionInfoUpdate(session_info_update) = &plan_notification.update else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected session info update")
        );
    };
    assert!(session_info_update.title.is_value());
    assert!(session_info_update.updated_at.is_value());

    let notification = notification_rx
        .recv()
        .await
        .ok_or_else(|| agent_client_protocol::Error::internal_error().data("missing update"))?;
    let SessionUpdate::AgentMessageChunk(chunk) = notification.update else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected agent message chunk")
        );
    };
    let ContentBlock::Text(text) = chunk.content else {
        return Err(agent_client_protocol::Error::internal_error().data("expected text chunk"));
    };
    assert_eq!(text.text, "partial");

    store.cancel_active_turn(&CancelNotification::new(session_id.clone()).session_id.0)?;
    let response = prompt_task
        .await
        .map_err(agent_client_protocol::Error::into_internal_error)??;

    assert_eq!(response.stop_reason, StopReason::Cancelled);
    let guard = store
        .state
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let session = guard
        .sessions
        .get(session_id.0.as_ref())
        .ok_or_else(|| agent_client_protocol::Error::internal_error().data("missing session"))?;
    assert!(session.active_turn.is_none());
    // Cancellation retains the accepted prompt, but not an incomplete assistant reply.
    assert_eq!(session.history, vec![ChatMessage::user("cancel me")]);

    Ok(())
}

#[test_log::test(tokio::test)]
async fn delete_session_cancels_prompt_without_failing_cleanup()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let session_id = session.session_id.clone();
    let started = Arc::new(Notify::new());
    let client = Arc::new(PendingLlmClient::new(Arc::clone(&started)));

    let prompt_store = store.clone();
    let prompt_session_id = session_id.clone();
    let prompt_client = Arc::clone(&client);
    let prompt_task = tokio::spawn(async move {
        handle_prompt_request(
            &prompt_store,
            prompt_client.as_ref(),
            &EmptyToolRegistry,
            None,
            PromptRequest::new(prompt_session_id, vec![ContentBlock::from("delete me")]),
            DEFAULT_MAX_TURN_REQUESTS,
            |_| Ok(()),
        )
        .await
    });

    started.notified().await;
    let delete_response =
        handle_delete_session_request(&store, &DeleteSessionRequest::new(session_id.clone()))?;
    assert_eq!(
        serde_json::to_value(&delete_response)
            .map_err(agent_client_protocol::Error::into_internal_error)?,
        serde_json::json!({})
    );

    let response = tokio::time::timeout(std::time::Duration::from_secs(1), prompt_task)
        .await
        .map_err(|error| agent_client_protocol::Error::internal_error().data(error.to_string()))?
        .map_err(agent_client_protocol::Error::into_internal_error)??;

    assert_eq!(response.stop_reason, StopReason::Cancelled);

    let guard = store
        .state
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert!(!guard.sessions.contains_key(session_id.0.as_ref()));

    Ok(())
}

#[test_log::test(tokio::test)]
async fn cancelled_stream_discards_pending_tools_and_retains_usage() -> Result<(), AdapterError> {
    let fragments = [
        ToolCallDelta::new(0, Some("partial".into()), None, None),
        ToolCallDelta::new(0, None, Some("echo".into()), None),
        ToolCallDelta::new(
            0,
            Some("partial".into()),
            Some("echo".into()),
            Some("{".into()),
        ),
    ];
    for fragment in fragments {
        for terminal in [
            None,
            Some(FakeStreamStep::WaitForCancel),
            Some(FakeStreamStep::Event(Err(ChatError::InvalidResponse(
                "provider error ready alongside cancellation".into(),
            )))),
        ] {
            let token = CancellationToken::new();
            let mut steps = vec![
                FakeStreamStep::Event(Ok(StreamEvent::ToolCallDelta(fragment.clone()))),
                FakeStreamStep::Event(Ok(StreamEvent::Usage(UsageData {
                    input_tokens: 2,
                    output_tokens: 1,
                    context_length: 100,
                    total_tokens: None,
                    thought_tokens: None,
                    cached_read_tokens: None,
                    cached_write_tokens: None,
                }))),
                FakeStreamStep::Event(Ok(StreamEvent::Message("partial".into()))),
            ];
            if let Some(terminal) = terminal {
                steps.push(terminal);
            }
            let client = FakeLlmClient::with_steps(steps);
            let mut totals = super::UsageTotals::default();
            let mut events = Vec::new();
            let turn = super::stream_model_turn(
                StreamContext {
                    llm_client: &client,
                    store: None,
                    messages: &[],
                    tool_definitions: &[],
                    usage_totals: &mut totals,
                },
                ModelRequestSettings {
                    model: "mock",
                    reasoning_effort: None,
                    max_tokens: None,
                },
                token.clone(),
                "cancel-fragment",
                &mut |event| {
                    if matches!(event, TurnEvent::Message { .. }) {
                        token.cancel();
                    }
                    events.push(event);
                    Ok(())
                },
            )
            .await?;
            assert_eq!(turn.stop_reason, DomainStop::Cancelled);
            assert!(turn.tool_calls.is_empty());
            assert_eq!(turn.assistant_text, "partial");
            assert_eq!(totals.total_tokens, 3);
            assert!(matches!(
                events.as_slice(),
                [TurnEvent::Message { .. }, TurnEvent::Usage { used: 3, .. }]
            ));
        }
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn incomplete_uncancelled_tool_metadata_still_fails() -> Result<(), AdapterError> {
    for fragment in [
        ToolCallDelta::new(0, Some("partial".into()), None, None),
        ToolCallDelta::new(0, None, Some("echo".into()), None),
    ] {
        let client = FakeLlmClient::new(vec![
            Ok(StreamEvent::ToolCallDelta(fragment)),
            Ok(StreamEvent::Finished(FinishReason::ToolCalls)),
        ]);
        let result = super::stream_model_turn(
            StreamContext {
                llm_client: &client,
                store: None,
                messages: &[],
                tool_definitions: &[],
                usage_totals: &mut super::UsageTotals::default(),
            },
            ModelRequestSettings {
                model: "mock",
                reasoning_effort: None,
                max_tokens: None,
            },
            CancellationToken::new(),
            "invalid-fragment",
            &mut |_| Ok(()),
        )
        .await;
        assert!(matches!(result, Err(AdapterError::InvalidParams(_))));
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn stream_model_turn_respects_cancellation_token() -> Result<(), agent_client_protocol::Error>
{
    let started = Arc::new(Notify::new());
    let client = PendingLlmClient::new(Arc::clone(&started));
    let cancellation_token = CancellationToken::new();
    let task_token = cancellation_token.clone();
    let session_id = agent_client_protocol::v1::schema::SessionId::new("session-cancel");
    let messages: Vec<ChatMessage> = Vec::new();
    let tool_definitions: Vec<ToolDefinition> = Vec::new();

    let turn_task = tokio::spawn(async move {
        let mut notify = |_| Ok(());
        stream_model_turn(
            StreamContext {
                llm_client: &client,
                store: None,
                messages: &messages,
                tool_definitions: &tool_definitions,
                usage_totals: &mut super::UsageTotals::default(),
            },
            ModelRequestSettings {
                model: "deepseek-v4-pro",
                reasoning_effort: Some(ReasoningEffort::High),
                max_tokens: None,
            },
            task_token,
            &session_id,
            &mut notify,
        )
        .await
    });

    started.notified().await;
    cancellation_token.cancel();

    let turn = tokio::time::timeout(std::time::Duration::from_secs(1), turn_task)
        .await
        .map_err(|error| agent_client_protocol::Error::internal_error().data(error.to_string()))?
        .map_err(agent_client_protocol::Error::into_internal_error)??;

    assert_eq!(turn.stop_reason, super::StopReason::Cancelled);
    assert_eq!(turn.assistant_text, "");
    assert!(turn.tool_calls.is_empty());

    Ok(())
}

#[test_log::test(tokio::test)]
async fn stream_model_turn_fills_missing_context_window_from_model_table()
-> Result<(), agent_client_protocol::Error> {
    let client = FakeLlmClient::new(vec![
        Ok(StreamEvent::Usage(UsageData {
            input_tokens: 3,
            output_tokens: 4,
            context_length: 0,
            total_tokens: Some(10),
            thought_tokens: None,
            cached_read_tokens: None,
            cached_write_tokens: None,
        })),
        Ok(StreamEvent::Finished(FinishReason::EndTurn)),
    ]);
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let session_id = session.session_id;
    let messages: Vec<ChatMessage> = Vec::new();
    let tool_definitions: Vec<ToolDefinition> = Vec::new();
    let mut notifications = Vec::new();

    let mut usage_totals = super::UsageTotals::default();
    stream_model_turn(
        StreamContext {
            llm_client: &client,
            store: Some(&store),
            messages: &messages,
            tool_definitions: &tool_definitions,
            usage_totals: &mut usage_totals,
        },
        ModelRequestSettings {
            model: "deepseek-v4-pro",
            reasoning_effort: None,
            max_tokens: None,
        },
        CancellationToken::new(),
        &session_id,
        &mut |notification| {
            notifications.push(notification);
            Ok(())
        },
    )
    .await?;

    assert_eq!(
        usage_totals
            .into_usage()
            .map(crate::acp::turn_events::encode_usage),
        Some(agent_client_protocol::v1::schema::Usage::new(10, 3, 4))
    );

    let usage_updates: Vec<&SessionUpdate> = notifications
        .iter()
        .filter_map(|notification| match &notification.update {
            SessionUpdate::UsageUpdate(_) => Some(&notification.update),
            _ => None,
        })
        .collect();
    assert_eq!(usage_updates.len(), 1);
    let SessionUpdate::UsageUpdate(update) = usage_updates[0] else {
        return Err(agent_client_protocol::Error::internal_error()
            .data("expected usage_update notification"));
    };
    assert_eq!(update.used, 10);
    assert_eq!(update.size, 1_000_000);
    // Exact prices vary with response time; this test checks context and currency.
    assert_eq!(
        update.cost.as_ref().map(|cost| cost.currency.as_str()),
        Some("USD")
    );

    Ok(())
}

#[test_log::test]
fn session_cost_overflow_leaves_previous_total_unchanged() -> Result<(), AdapterError> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    assert_eq!(
        store.add_cost_micros(&session.session_id.0, u64::MAX)?,
        u64::MAX
    );
    assert!(matches!(
        store.add_cost_micros(&session.session_id.0, 1),
        Err(AdapterError::Llm(ChatError::InvalidResponse(_)))
    ));
    assert_eq!(store.add_cost_micros(&session.session_id.0, 0)?, u64::MAX);
    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_rejects_invalid_usage_before_state_changes() -> Result<(), AdapterError> {
    for model in ["deepseek-v4-pro", "unknown-model"] {
        let store = test_store();
        let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
        store.set_model(&session.session_id.0, model.to_string())?;
        let client = FakeLlmClient::new(vec![
            Ok(StreamEvent::Usage(UsageData {
                input_tokens: 3,
                output_tokens: 4,
                context_length: 0,
                total_tokens: Some(6),
                thought_tokens: None,
                cached_read_tokens: None,
                cached_write_tokens: None,
            })),
            Ok(StreamEvent::Message("invalid answer".to_string())),
            Ok(StreamEvent::Finished(FinishReason::EndTurn)),
        ]);
        let mut updates = Vec::new();
        let result = handle_prompt_request(
            &store,
            &client,
            &EmptyToolRegistry,
            None,
            PromptRequest::new(session.session_id.clone(), vec![ContentBlock::from("hi")]),
            DEFAULT_MAX_TURN_REQUESTS,
            |notification| {
                updates.push(notification.update);
                Ok(())
            },
        )
        .await;
        assert!(matches!(
            result,
            Err(AdapterError::Llm(ChatError::InvalidResponse(_)))
        ));
        assert!(
            !updates
                .iter()
                .any(|update| matches!(update, SessionUpdate::UsageUpdate(_)))
        );
        store.with_session(&session.session_id.0, |record| {
            assert_eq!(record.history, vec![ChatMessage::user("hi")]);
            assert_eq!(record.cost_micros, 0);
            assert!(record.active_turn.is_none());
            Ok(())
        })?;
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_cumulative_usage_overflow_precedes_updates_and_tools() -> Result<(), AdapterError> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    store.set_model(&session.session_id.0, "unknown-model".to_string())?;
    let client = FakeLlmClient::with_streams(
        [u64::MAX, 1]
            .into_iter()
            .map(|input_tokens| {
                vec![
                    StreamEvent::Usage(UsageData {
                        input_tokens,
                        output_tokens: 0,
                        context_length: 4096,
                        total_tokens: Some(input_tokens),
                        thought_tokens: None,
                        cached_read_tokens: None,
                        cached_write_tokens: None,
                    }),
                    StreamEvent::ToolCallDelta(ToolCallDelta::new(
                        0,
                        Some(format!("call-{input_tokens}")),
                        Some("echo".to_string()),
                        Some(r#"{"message":"hi"}"#.to_string()),
                    )),
                    StreamEvent::Finished(FinishReason::ToolCalls),
                ]
                .into_iter()
                .map(|event| FakeStreamStep::Event(Ok(event)))
                .collect()
            })
            .collect(),
    );
    let registry = FakeToolRegistry::new();
    let mut updates = Vec::new();
    let result = handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        PromptRequest::new(session.session_id.clone(), vec![ContentBlock::from("hi")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |notification| {
            updates.push(notification.update);
            Ok(())
        },
    )
    .await;
    assert!(matches!(
        result,
        Err(AdapterError::Llm(ChatError::InvalidResponse(_)))
    ));
    assert_eq!(
        updates
            .iter()
            .filter(|update| matches!(update, SessionUpdate::UsageUpdate(_)))
            .count(),
        1
    );
    let calls = registry.calls();
    assert_eq!(
        calls
            .lock()
            .map_err(|error| AdapterError::Internal(error.to_string()))?
            .len(),
        1
    );
    store.with_session(&session.session_id.0, |record| {
        assert_eq!(record.history.len(), 3);
        assert_eq!(record.cost_micros, 0);
        assert!(record.active_turn.is_none());
        Ok(())
    })?;
    Ok(())
}

#[test_log::test]
fn cumulative_usage_failure_leaves_all_counters_unchanged() -> Result<(), ChatError> {
    let first = UsageData {
        input_tokens: u64::MAX - 2,
        output_tokens: 1,
        context_length: 0,
        total_tokens: None,
        thought_tokens: Some(1),
        cached_read_tokens: Some(u64::MAX - 2),
        cached_write_tokens: Some(0),
    };
    let mut totals = super::UsageTotals::default();
    totals.add(&first)?;
    let before = totals;
    // Input and output additions fit individually; the combined total does not.
    assert!(matches!(
        totals.add(&UsageData {
            input_tokens: 1,
            cached_read_tokens: Some(1),
            ..first
        }),
        Err(ChatError::InvalidResponse(_))
    ));
    assert_eq!(totals, before);
    Ok(())
}

#[test_log::test]
fn usage_totals_preserve_provider_total_and_sum_optional_fields() -> Result<(), ChatError> {
    let mut totals = super::UsageTotals::default();
    totals.add(&UsageData {
        input_tokens: 100,
        output_tokens: 20,
        context_length: 1_000_000,
        total_tokens: Some(200),
        thought_tokens: Some(12),
        cached_read_tokens: Some(80),
        cached_write_tokens: Some(8),
    })?;
    totals.add(&UsageData {
        input_tokens: 30,
        output_tokens: 10,
        context_length: 1_000_000,
        total_tokens: None,
        thought_tokens: Some(3),
        cached_read_tokens: None,
        cached_write_tokens: Some(2),
    })?;

    let usage = totals.into_usage();
    assert!(usage.is_some());
    let Some(usage) = usage else {
        return Ok(());
    };
    assert_eq!(usage.total_tokens, 240);
    assert_eq!(usage.input_tokens, 130);
    assert_eq!(usage.output_tokens, 30);
    assert_eq!(usage.thought_tokens, Some(15));
    assert_eq!(usage.cached_read_tokens, Some(80));
    assert_eq!(usage.cached_write_tokens, Some(10));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn discovered_windows_follow_selected_model_and_usage_precedence()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    store.set_model_catalog(acp_llm_adapter::llm::ModelCatalog {
        ids: vec!["new-model".into(), "deepseek-v4-pro".into()],
        context_windows: [
            ("new-model".into(), 123_456),
            ("deepseek-v4-pro".into(), 654_321),
        ]
        .into(),
    })?;
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    for (model, streamed_window, expected) in [
        ("new-model", 0, 123_456),
        ("deepseek-v4-pro", 0, 654_321),
        ("new-model", 999, 999),
    ] {
        let client = FakeLlmClient::new(vec![
            Ok(StreamEvent::Usage(UsageData {
                input_tokens: 3,
                output_tokens: 4,
                context_length: streamed_window,
                total_tokens: None,
                thought_tokens: None,
                cached_read_tokens: None,
                cached_write_tokens: None,
            })),
            Ok(StreamEvent::Finished(FinishReason::EndTurn)),
        ]);
        let mut sizes = Vec::new();
        stream_model_turn(
            StreamContext {
                llm_client: &client,
                store: Some(&store),
                messages: &[],
                tool_definitions: &[],
                usage_totals: &mut super::UsageTotals::default(),
            },
            ModelRequestSettings {
                model,
                reasoning_effort: None,
                max_tokens: None,
            },
            CancellationToken::new(),
            &session.session_id,
            &mut |notification| {
                if let SessionUpdate::UsageUpdate(update) = notification.update {
                    sizes.push(update.size);
                }
                Ok(())
            },
        )
        .await?;
        assert_eq!(sizes, vec![expected], "model: {model}");
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn stream_model_turn_skips_usage_update_for_unknown_model()
-> Result<(), agent_client_protocol::Error> {
    let client = FakeLlmClient::new(vec![
        Ok(StreamEvent::Usage(UsageData {
            input_tokens: 3,
            output_tokens: 4,
            context_length: 0,
            total_tokens: None,
            thought_tokens: None,
            cached_read_tokens: None,
            cached_write_tokens: None,
        })),
        Ok(StreamEvent::Finished(FinishReason::EndTurn)),
    ]);
    let session_id = agent_client_protocol::v1::schema::SessionId::new("session-usage-unknown");
    let messages: Vec<ChatMessage> = Vec::new();
    let tool_definitions: Vec<ToolDefinition> = Vec::new();
    let mut notifications = Vec::new();

    let mut usage_totals = super::UsageTotals::default();
    stream_model_turn(
        StreamContext {
            llm_client: &client,
            store: None,
            messages: &messages,
            tool_definitions: &tool_definitions,
            usage_totals: &mut usage_totals,
        },
        ModelRequestSettings {
            model: "mock-model",
            reasoning_effort: None,
            max_tokens: None,
        },
        CancellationToken::new(),
        &session_id,
        &mut |notification| {
            notifications.push(notification);
            Ok(())
        },
    )
    .await?;

    assert_eq!(
        usage_totals
            .into_usage()
            .map(crate::acp::turn_events::encode_usage),
        Some(agent_client_protocol::v1::schema::Usage::new(7, 3, 4))
    );
    assert!(
        notifications
            .iter()
            .all(|notification| !matches!(notification.update, SessionUpdate::UsageUpdate(_))),
        "usage_update must not be emitted for a model with an unknown context window"
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_executes_tool_calls_and_replays_results() -> Result<(), agent_client_protocol::Error>
{
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let client = FakeLlmClient::with_streams(vec![
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
                0,
                Some("call-1".to_string()),
                Some("echo".to_string()),
                Some("{\"message\":\"".to_string()),
            )))),
            FakeStreamStep::Event(Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
                0,
                None,
                None,
                Some("hi\"}".to_string()),
            )))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::ToolCalls))),
        ],
        vec![
            FakeStreamStep::Event(Ok(StreamEvent::Message("done".to_string()))),
            FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::EndTurn))),
        ],
    ]);
    let requests = client.requests();
    let mut registry = FakeToolRegistry::new();
    registry.result.edit = Some(ToolEdit {
        path: PathBuf::from("src/lib.rs"),
        old_text: Some("old text".to_string()),
        new_text: "new text".to_string(),
        line: 7,
    });
    let tool_calls = registry.calls();
    let mut notifications = Vec::new();

    let response = handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("use tool")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |notification| {
            notifications.push(notification);
            Ok(())
        },
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    let SessionUpdate::SessionInfoUpdate(session_info_update) = &notifications[0].update else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected session info update")
        );
    };
    assert!(session_info_update.title.is_value());
    assert!(session_info_update.updated_at.is_value());
    assert!(matches!(
        notifications[1].update,
        SessionUpdate::ToolCall(_)
    ));
    assert!(matches!(
        notifications[2].update,
        SessionUpdate::ToolCallUpdate(_)
    ));
    assert_diff_tool_update(&notifications[2])?;
    assert!(matches!(
        notifications[3].update,
        SessionUpdate::AgentMessageChunk(_)
    ));

    let tool_call_guard = tool_calls
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(tool_call_guard.len(), 1);
    assert_eq!(tool_call_guard[0].id(), "call-1");
    assert_eq!(tool_call_guard[0].name(), "echo");
    assert_eq!(tool_call_guard[0].arguments(), "{\"message\":\"hi\"}");
    drop(tool_call_guard);

    let request_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard.len(), 2);
    assert_eq!(request_guard[0].tools().len(), 1);
    assert_eq!(request_guard[1].messages()[0].role(), MessageRole::System);
    let replayed = &request_guard[1].messages()[1..];
    assert_eq!(replayed.len(), 3);
    assert_eq!(replayed[0].content(), "use tool");
    assert_eq!(replayed[1].tool_calls()[0].id(), "call-1");
    assert_eq!(replayed[2].role(), acp_llm_adapter::llm::MessageRole::Tool);
    assert_eq!(replayed[2].tool_call_id(), Some("call-1"));
    assert_eq!(replayed[2].content(), "tool says hi");

    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_tool_loop_stops_at_max_turn_requests() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let limit = DEFAULT_MAX_TURN_REQUESTS.get();
    let mut streams = (0..limit)
        .map(|index| {
            vec![
                FakeStreamStep::Event(Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
                    0,
                    Some(format!("call-{index}")),
                    Some("echo".to_string()),
                    Some("{}".to_string()),
                )))),
                FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::ToolCalls))),
            ]
        })
        .collect::<Vec<_>>();
    streams.push(vec![
        FakeStreamStep::Event(Ok(StreamEvent::Message("done".to_string()))),
        FakeStreamStep::Event(Ok(StreamEvent::Finished(FinishReason::EndTurn))),
    ]);
    let client = FakeLlmClient::with_streams(streams);
    let requests = client.requests();
    let registry = FakeToolRegistry::new();

    let response = handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        PromptRequest::new(session.session_id.clone(), vec![ContentBlock::from("loop")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::MaxTurnRequests);
    let request_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard.len(), limit);
    drop(request_guard);

    let guard = store
        .state
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let record = guard
        .sessions
        .get(session.session_id.0.as_ref())
        .ok_or_else(|| agent_client_protocol::Error::internal_error().data("missing session"))?;
    assert_eq!(record.history.len(), 1 + (limit * 2));

    Ok(())
}

#[test_log::test(tokio::test)]
async fn cancellation_between_batched_tools_stops_execution_on_the_last_cycle()
-> Result<(), AdapterError> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let client = FakeLlmClient::new(vec![
        Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
            0,
            Some("first".into()),
            Some("echo".into()),
            Some("{}".into()),
        ))),
        Ok(StreamEvent::ToolCallDelta(ToolCallDelta::new(
            1,
            Some("second".into()),
            Some("echo".into()),
            Some("{}".into()),
        ))),
        Ok(StreamEvent::Finished(FinishReason::ToolCalls)),
    ]);
    let registry = FakeToolRegistry::new();
    let response = handle_prompt_request(
        &store,
        &client,
        &registry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("two calls")],
        ),
        std::num::NonZeroUsize::MIN,
        |notification| {
            if matches!(notification.update, SessionUpdate::ToolCallUpdate(_)) {
                store.cancel_active_turn(&session.session_id.0)?;
            }
            Ok(())
        },
    )
    .await?;
    assert_eq!(response.stop_reason, StopReason::Cancelled);
    assert_eq!(
        registry
            .calls()
            .lock()
            .map_err(|error| AdapterError::Internal(error.to_string()))?
            .len(),
        1
    );
    let state = store
        .state
        .lock()
        .map_err(|error| AdapterError::Internal(error.to_string()))?;
    let record = state
        .sessions
        .get(session.session_id.0.as_ref())
        .ok_or_else(|| AdapterError::Internal("missing session".into()))?;
    assert!(record.active_turn.is_none());
    assert_eq!(
        record.history.len(),
        4,
        "every advertised call retains a paired result"
    );
    assert_eq!(record.history[3].tool_call_id(), Some("second"));
    assert!(record.history[3].content().contains("cancelled"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn prompt_replays_history_on_next_turn() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(
        &store,
        &agent_client_protocol::v1::schema::NewSessionRequest::new("/tmp"),
    )?;
    let first_client = FakeLlmClient::new(vec![
        Ok(StreamEvent::Message("first answer".to_string())),
        Ok(StreamEvent::Finished(FinishReason::EndTurn)),
    ]);
    handle_prompt_request(
        &store,
        &first_client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(
            session.session_id.clone(),
            vec![ContentBlock::from("first")],
        ),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    let second_client =
        FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::MaxTokens))]);
    let second_requests = second_client.requests();
    let response = handle_prompt_request(
        &store,
        &second_client,
        &EmptyToolRegistry,
        None,
        PromptRequest::new(session.session_id, vec![ContentBlock::from("second")]),
        DEFAULT_MAX_TURN_REQUESTS,
        |_| Ok(()),
    )
    .await?;

    assert_eq!(response.stop_reason, StopReason::MaxTokens);
    let request_guard = second_requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    assert_eq!(request_guard[0].messages()[0].role(), MessageRole::System);
    let messages = &request_guard[0].messages()[1..];
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].content(), "first");
    assert_eq!(messages[1].content(), "first answer");
    assert_eq!(messages[2].content(), "second");

    Ok(())
}

#[test_log::test(tokio::test)]
async fn report_tool_call_generates_correct_notification()
-> Result<(), agent_client_protocol::Error> {
    let session_id = agent_client_protocol::v1::schema::SessionId::new("report-test");
    let call = ChatToolCall::new(
        "call-rtc",
        "write_file",
        serde_json::json!({"path": "f"}).to_string(),
    );
    let mut notifications = Vec::new();
    crate::acp::turn_events::report_tool_call(
        &session_id,
        &mut |n| {
            notifications.push(n);
            Ok(())
        },
        &call,
        ToolKind::Edit.into(),
    )?;
    assert_eq!(notifications.len(), 1);
    let SessionUpdate::ToolCall(ref tc) = notifications[0].update else {
        return Err(agent_client_protocol::Error::internal_error().data("expected ToolCall"));
    };
    assert_eq!(tc.tool_call_id.0.as_ref(), "call-rtc");
    assert_eq!(tc.status, ToolCallStatus::Pending);
    Ok(())
}

#[test_log::test(tokio::test)]
async fn report_tool_result_with_edit_generates_diff_and_location()
-> Result<(), agent_client_protocol::Error> {
    let session_id = agent_client_protocol::v1::schema::SessionId::new("report-result");
    let call = ChatToolCall::new("call-rt", "write_file", "{}");
    let exec = ToolExecution {
        content: "ok".to_string(),
        raw_output: serde_json::json!({"x": 1}),
        success: true,
        edit: Some(ToolEdit {
            path: std::path::PathBuf::from("/tmp/f.txt"),
            old_text: Some("prev".to_string()),
            new_text: "next".to_string(),
            line: 3,
        }),
    };
    let mut notifications = Vec::new();
    crate::acp::turn_events::report_tool_result(
        &session_id,
        &mut |n| {
            notifications.push(n);
            Ok(())
        },
        &call,
        &exec,
    )?;
    assert_eq!(notifications.len(), 1);
    let SessionUpdate::ToolCallUpdate(ref update) = notifications[0].update else {
        return Err(agent_client_protocol::Error::internal_error().data("expected ToolCallUpdate"));
    };
    assert_eq!(update.tool_call_id.0.as_ref(), "call-rt");
    assert_eq!(update.fields.status, Some(ToolCallStatus::Completed));
    assert!(update.fields.locations.is_some());
    let Some(ref locations) = update.fields.locations else {
        return Err(agent_client_protocol::Error::internal_error().data("missing locations"));
    };
    assert_eq!(locations[0].path, std::path::PathBuf::from("/tmp/f.txt"));
    assert_eq!(locations[0].line, Some(3));
    // Diff content
    let Some(ref content) = update.fields.content else {
        return Err(agent_client_protocol::Error::internal_error().data("missing content"));
    };
    let Some(ToolCallContent::Diff(diff)) = content.first() else {
        return Err(agent_client_protocol::Error::internal_error().data("expected Diff"));
    };
    assert_eq!(diff.new_text, "next");
    assert_eq!(diff.old_text, Some("prev".to_string()));
    Ok(())
}

#[test]
fn helper_raw_input_and_finish_reason_cover_branches() {
    use acp_llm_adapter::llm::FinishReason;

    let valid_raw_input = ChatToolCall::new(
        "valid-raw-input",
        "echo",
        serde_json::json!({ "a": 1 }).to_string(),
    );
    assert_eq!(
        super::tool_raw_input(&valid_raw_input),
        serde_json::json!({ "a": 1 })
    );
    let invalid_raw_input = ChatToolCall::new("invalid-raw-input", "echo", "not json");
    assert_eq!(
        super::tool_raw_input(&invalid_raw_input),
        serde_json::json!("not json")
    );

    assert_eq!(
        super::stop_reason_from_finish(&FinishReason::EndTurn),
        DomainStop::EndTurn
    );
    assert_eq!(
        super::stop_reason_from_finish(&FinishReason::ToolCalls),
        DomainStop::EndTurn
    );
    assert_eq!(
        super::stop_reason_from_finish(&FinishReason::Other("rate_limit".to_string())),
        DomainStop::EndTurn
    );
    assert_eq!(
        super::stop_reason_from_finish(&FinishReason::MaxTokens),
        DomainStop::MaxTokens
    );
    assert_eq!(
        super::stop_reason_from_finish(&FinishReason::Refusal),
        DomainStop::Refusal
    );
}

#[test]
fn tool_call_title_read_file() {
    let call = ChatToolCall::new("c1", "read_file", r#"{"path":"src/lib.rs"}"#);
    assert_eq!(super::tool_call_title(&call), "Read: src/lib.rs");
}

#[test]
fn tool_call_title_write_file() {
    let call = ChatToolCall::new("c2", "write_file", r#"{"path":"Cargo.toml"}"#);
    assert_eq!(super::tool_call_title(&call), "Write: Cargo.toml");
}

#[test]
fn tool_call_title_edit_file() {
    let call = ChatToolCall::new("c3", "edit_file", r#"{"path":"src/main.rs"}"#);
    assert_eq!(super::tool_call_title(&call), "Edit: src/main.rs");
}

#[test]
fn tool_call_title_list_dir() {
    let call = ChatToolCall::new("c4", "list_dir", r#"{"path":"src/"}"#);
    assert_eq!(super::tool_call_title(&call), "List: src/");
}

#[test]
fn tool_call_title_grep() {
    let call = ChatToolCall::new("c5", "grep", r#"{"pattern":"fn main"}"#);
    assert_eq!(super::tool_call_title(&call), "Search: fn main");
}

#[test]
fn tool_call_title_glob() {
    let call = ChatToolCall::new("c6", "glob", r#"{"pattern":"*.rs"}"#);
    assert_eq!(super::tool_call_title(&call), "Glob: *.rs");
}

#[test]
fn tool_call_title_run_command() {
    let call = ChatToolCall::new("c7", "run_command", r#"{"command":"ls -la"}"#);
    assert_eq!(super::tool_call_title(&call), "ls -la");
}

#[test]
fn tool_call_title_run_command_complex() {
    let call = ChatToolCall::new(
        "c8",
        "run_command",
        r#"{"command":"pwd && sed -n '1,220p' /home/user/file.txt"}"#,
    );
    assert_eq!(
        super::tool_call_title(&call),
        "pwd && sed -n '1,220p' /home/user/file.txt"
    );
}

#[test]
fn tool_call_title_fallback_to_name_when_no_known_args() {
    let call = ChatToolCall::new("c9", "custom_tool", r#"{"foo":"bar"}"#);
    assert_eq!(super::tool_call_title(&call), "custom_tool");
}

#[test]
fn tool_call_title_fallback_to_name_when_invalid_json() {
    let call = ChatToolCall::new("c10", "some_tool", "not json at all");
    assert_eq!(super::tool_call_title(&call), "some_tool");
}

#[test]
fn tool_call_title_prefers_command_over_path() {
    // Args with both command and path should use command (higher priority).
    let call = ChatToolCall::new(
        "c11",
        "run_command",
        r#"{"command":"cargo build","path":"src/"}"#,
    );
    assert_eq!(super::tool_call_title(&call), "cargo build");
}

#[test]
fn tool_call_title_empty_string_filtered_out() {
    let call = ChatToolCall::new("c12", "run_command", r#"{"command":""}"#);
    assert_eq!(super::tool_call_title(&call), "run_command");
}

#[test]
fn filter_messages_by_size_returns_unchanged_when_under_budget() -> Result<(), AdapterError> {
    let messages = vec![
        ChatMessage::user("first"),
        ChatMessage::user("second"),
        ChatMessage::user("third"),
    ];
    assert_eq!(super::filter_messages_by_size(&messages, 1_000)?, messages);
    Ok(())
}

#[test_log::test(tokio::test)]
async fn provider_request_drops_oversized_historical_tool_arguments_with_their_results()
-> Result<(), AdapterError> {
    for argument_bytes in [1024, 300_000] {
        let client = FakeLlmClient::new(vec![Ok(StreamEvent::Finished(FinishReason::EndTurn))]);
        let messages = vec![
            ChatMessage::system("instruction"),
            ChatMessage::user("write a file"),
            ChatMessage::assistant_with_tool_calls(
                "",
                vec![ChatToolCall::new(
                    "call",
                    "write_file",
                    serde_json::json!({"path":"saved.txt","content":"x".repeat(argument_bytes)})
                        .to_string(),
                )],
            ),
            ChatMessage::tool_result("call", "saved", true),
            ChatMessage::user("CURRENT-PROMPT"),
        ];
        super::stream_model_turn(
            StreamContext {
                llm_client: &client,
                store: None,
                messages: &messages,
                tool_definitions: &[],
                usage_totals: &mut super::UsageTotals::default(),
            },
            ModelRequestSettings {
                model: "mock",
                reasoning_effort: None,
                max_tokens: None,
            },
            CancellationToken::new(),
            "domain",
            &mut |_| Ok(()),
        )
        .await?;
        let requests = client.requests();
        let requests = requests
            .lock()
            .map_err(|error| AdapterError::Internal(error.to_string()))?;
        let sent = requests[0].messages();
        let actual_bytes = serde_json::to_vec(sent).map_err(ChatError::from)?.len();
        assert!(
            actual_bytes <= super::MAX_MESSAGE_BYTES,
            "provider received {actual_bytes} message bytes despite the 256 KiB budget"
        );
        assert_eq!(sent.first(), messages.first());
        assert!(
            sent.iter()
                .any(|message| message.content().ends_with("CURRENT-PROMPT"))
        );
        if argument_bytes < super::MAX_MESSAGE_BYTES {
            assert_eq!(sent, messages);
        } else {
            assert_eq!(sent.len(), 2);
            assert!(sent.iter().all(|message| message.tool_calls().is_empty()));
            assert!(
                sent.iter()
                    .all(|message| message.role() != MessageRole::Tool)
            );
        }
    }
    Ok(())
}

#[test]
fn size_filter_requires_both_current_prompt_and_latest_tool_round() -> Result<(), AdapterError> {
    let system = ChatMessage::system("instruction");
    let prompt = ChatMessage::user("CURRENT-USER-PROMPT");
    let call =
        ChatMessage::assistant_with_tool_calls("", vec![ChatToolCall::new("call", "echo", "{}")]);
    let result = ChatMessage::tool_result("call", "result", true);
    let budget = [&system, &call, &result]
        .into_iter()
        .map(super::estimate_message_size)
        .sum();
    let messages = [system, prompt, call, result];
    assert!(matches!(
        super::filter_messages_by_size(&messages, budget),
        Err(AdapterError::InvalidRequest(_))
    ));
    let exact = messages.iter().map(super::estimate_message_size).sum();
    assert_eq!(super::filter_messages_by_size(&messages, exact)?, messages);
    Ok(())
}

#[test]
fn reasoning_counts_toward_the_size_budget_and_keeps_tool_pairs_whole() -> Result<(), AdapterError>
{
    let assistant =
        ChatMessage::assistant_with_tool_calls("", vec![ChatToolCall::new("call", "echo", "{}")])
            .with_reasoning_content("x".repeat(1000));
    let messages = vec![
        ChatMessage::user("first"),
        assistant,
        ChatMessage::tool_result("call", "done", true),
    ];
    assert!(matches!(
        super::filter_messages_by_size(&messages, 500),
        Err(AdapterError::InvalidRequest(_))
    ));
    assert_eq!(super::filter_messages_by_size(&messages, 2000)?, messages);
    Ok(())
}

#[test]
fn sanitization_preserves_complete_reasoning_without_coalescing_assistant_turns() {
    let messages = vec![
        ChatMessage::user("start"),
        ChatMessage::assistant("").with_reasoning_content("first reasoning"),
        ChatMessage::assistant("answer").with_reasoning_content("second reasoning"),
        ChatMessage::assistant("last"),
        ChatMessage::user("continue"),
    ];
    assert_eq!(super::sanitize_conversation(messages.clone()), messages);
}

#[test]
fn filter_messages_by_size_keeps_older_message_past_an_oversized_recent_one()
-> Result<(), AdapterError> {
    // Regression test for daa-wx1: a single oversized *recent* message must not
    // stop the walk-back before smaller, older messages get a chance to fit.
    let first = ChatMessage::user("first");
    let older_small = ChatMessage::user("keep me");
    let newest_huge = ChatMessage::user("x".repeat(1_000));
    let current = ChatMessage::user("current");
    let messages = vec![
        first.clone(),
        older_small.clone(),
        newest_huge,
        current.clone(),
    ];

    let filtered = super::filter_messages_by_size(&messages, 100)?;

    assert_eq!(filtered, vec![first, older_small, current]);
    Ok(())
}

#[test]
fn filter_messages_by_size_drops_oversized_tool_call_unit_as_a_whole() -> Result<(), AdapterError> {
    // An assistant message requesting tool calls and the tool results that
    // answer it must be dropped or kept together - never split, which would
    // otherwise produce a dangling tool call or an orphaned tool result.
    let first = ChatMessage::user("first");
    let older_small = ChatMessage::user("keep me");
    let assistant_call = ChatMessage::assistant_with_tool_calls(
        "checking",
        vec![ChatToolCall::new("call-1", "read_file", r#"{"path":"a"}"#)],
    );
    let tool_result = ChatMessage::tool_result("call-1", "x".repeat(2_000), true);
    let current = ChatMessage::user("continue");
    let messages = vec![
        first.clone(),
        older_small.clone(),
        assistant_call,
        tool_result,
        current.clone(),
    ];

    let filtered = super::filter_messages_by_size(&messages, 200)?;

    assert_eq!(filtered, vec![first, older_small, current]);
    assert!(filtered.iter().all(|m| m.tool_calls().is_empty()));
    assert!(filtered.iter().all(|m| m.role() != MessageRole::Tool));
    Ok(())
}

#[test]
fn filter_messages_by_size_keeps_tool_call_unit_together_when_it_fits() -> Result<(), AdapterError>
{
    let first = ChatMessage::user("first");
    let assistant_call = ChatMessage::assistant_with_tool_calls(
        "checking",
        vec![ChatToolCall::new("call-1", "read_file", r#"{"path":"a"}"#)],
    );
    let tool_result = ChatMessage::tool_result("call-1", "small result", true);
    let padding = ChatMessage::user("x".repeat(500));
    let current = ChatMessage::user("current");
    let messages = vec![
        first.clone(),
        padding,
        current.clone(),
        assistant_call.clone(),
        tool_result.clone(),
    ];

    let filtered = super::filter_messages_by_size(&messages, 250)?;

    assert_eq!(filtered, vec![first, current, assistant_call, tool_result]);
    Ok(())
}

#[test]
fn validate_tool_results_drops_orphaned_tool_result() {
    let messages = vec![
        ChatMessage::user("hello"),
        ChatMessage::tool_result("missing-call", "orphaned", true),
    ];

    let validated = super::validate_tool_results(&messages);

    assert_eq!(validated, vec![messages[0].clone()]);
}

#[test]
fn sanitize_conversation_merges_consecutive_users() {
    // Regression test for daa-rts: truncation drops the assistant turns between
    // user messages, leaving a run of consecutive users that DeepSeek 400s on.
    let messages = vec![
        ChatMessage::user("first"),
        ChatMessage::user("ok"),
        ChatMessage::user("continue"),
    ];

    let sanitized = super::sanitize_conversation(messages);

    assert_eq!(
        sanitized,
        vec![ChatMessage::user("first\n\nok\n\ncontinue")]
    );
}

#[test]
fn sanitize_conversation_drops_empty_assistant_and_merges_around_it() {
    // Regression test for daa-rts: an empty assistant message serializes to
    // `{"role":"assistant"}` (no content, no tool calls) and is rejected. After
    // dropping it, the two surrounding users must also coalesce.
    let messages = vec![
        ChatMessage::user("before"),
        ChatMessage::assistant(""),
        ChatMessage::user("after"),
    ];

    let sanitized = super::sanitize_conversation(messages);

    assert_eq!(sanitized, vec![ChatMessage::user("before\n\nafter")]);
}

#[test]
fn sanitize_conversation_preserves_tool_calls_and_results() {
    // Tool messages and assistant-with-tool-calls must never be merged or
    // dropped, so tool-call/result pairing stays intact. Parallel tool results
    // (consecutive tool messages) are a valid shape and left untouched.
    let assistant_call = ChatMessage::assistant_with_tool_calls(
        "checking",
        vec![
            ChatToolCall::new("call-1", "read_file", r#"{"path":"a"}"#),
            ChatToolCall::new("call-2", "read_file", r#"{"path":"b"}"#),
        ],
    );
    let messages = vec![
        ChatMessage::user("go"),
        assistant_call.clone(),
        ChatMessage::tool_result("call-1", "content a", true),
        ChatMessage::tool_result("call-2", "content b", true),
    ];

    let sanitized = super::sanitize_conversation(messages.clone());

    assert_eq!(sanitized, messages);
}

#[test]
fn sanitize_conversation_leaves_valid_alternation_unchanged() {
    let messages = vec![
        ChatMessage::user("hi"),
        ChatMessage::assistant("hello"),
        ChatMessage::user("bye"),
    ];

    let sanitized = super::sanitize_conversation(messages.clone());

    assert_eq!(sanitized, messages);
}
