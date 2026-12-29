#![allow(clippy::indexing_slicing)]
use super::*;
use crate::acp::handle_new_session_request;
use crate::session::{PERMISSION_ALLOW_ONCE_OPTION_ID, SessionBehavior};
use crate::test_store;
use crate::test_utils::{
    CancelTracker, CountingReadTextFileRequester, FailingWriteRequester, FakePermissionRequester,
    FakeTerminalRequester, RecordingWriteTextFileRequester, Utf8FailingReadTextFileRequester,
};
use crate::tools::registry::{AdapterToolRegistry, EmptyToolRegistry, ToolExecution, ToolRegistry};
use acp_llm_adapter::llm::ToolCall as ChatToolCall;
use agent_client_protocol::v1::schema::{
    ClientCapabilities, FileSystemCapabilities, NewSessionRequest, ReadTextFileRequest,
    ReadTextFileResponse, RequestPermissionOutcome, RequestPermissionResponse,
    SelectedPermissionOutcome,
};
use agent_client_protocol::{Agent, Channel, Client};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[test_log::test(tokio::test)]
async fn read_file_tool_defaults_line_and_limit() -> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-defaults-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let file_path = temp_root.join("sample.txt");
    std::fs::write(&file_path, "alpha\nbeta\ngamma\n")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-defaults")
            .to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new(
        "call-defaults",
        "read_file",
        serde_json::json!({"path": "sample.txt"}).to_string(),
    );
    let result = read_file_tool_execution(&call, &context, None).await;
    assert!(result.success);
    assert_eq!(result.content, "alpha\nbeta\ngamma");
    assert_eq!(result.raw_output["source"], "local");
    assert_eq!(result.raw_output["line"], 1);
    assert_eq!(result.raw_output["limit"], 200);
    Ok(())
}

#[test_log::test(tokio::test)]
async fn read_file_tool_error_paths_report_failures() -> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-tools-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("visible.txt"), "one\ntwo\nthree")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-tools").to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let r = read_file_tool_execution(
        &ChatToolCall::new("invalid-read", "read_file", "not json"),
        &context,
        None,
    )
    .await;
    assert!(!r.success);
    assert!(r.content.contains("invalid read_file arguments"));
    let r = read_file_tool_execution(
        &ChatToolCall::new(
            "zl",
            "read_file",
            serde_json::json!({"path":"visible.txt","line":0}).to_string(),
        ),
        &context,
        None,
    )
    .await;
    assert!(!r.success);
    assert!(r.content.contains("line must be at least 1"));
    let r = read_file_tool_execution(
        &ChatToolCall::new(
            "zl2",
            "read_file",
            serde_json::json!({"path":"visible.txt","limit":0}).to_string(),
        ),
        &context,
        None,
    )
    .await;
    assert!(!r.success);
    assert!(r.content.contains("limit must be at least 1"));
    let r = read_file_tool_execution(
        &ChatToolCall::new(
            "mf",
            "read_file",
            serde_json::json!({"path":"missing.txt"}).to_string(),
        ),
        &context,
        None,
    )
    .await;
    assert!(!r.success);
    assert!(!r.content.is_empty());
    Ok(())
}

#[test_log::test(tokio::test)]
async fn local_tool_error_paths_report_failures() -> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-tools-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-tools").to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    assert!(
        !list_dir_tool_execution(&ChatToolCall::new("il", "list_dir", "not json"), &context)
            .success
    );
    assert!(
        !list_dir_tool_execution(
            &ChatToolCall::new(
                "md",
                "list_dir",
                serde_json::json!({"path":"missing-dir"}).to_string()
            ),
            &context
        )
        .success
    );
    assert!(
        !glob_tool_execution(
            &ChatToolCall::new("ig", "glob", "not json"),
            &context,
            &CancellationToken::new()
        )
        .success
    );
    assert!(
        !glob_tool_execution(
            &ChatToolCall::new(
                "igp",
                "glob",
                serde_json::json!({"pattern":"["}).to_string()
            ),
            &context,
            &CancellationToken::new()
        )
        .success
    );
    assert!(
        !grep_tool_execution(
            &ChatToolCall::new("ig2", "grep", "not json"),
            &context,
            &CancellationToken::new()
        )
        .success
    );
    assert!(
        !grep_tool_execution(
            &ChatToolCall::new(
                "igr",
                "grep",
                serde_json::json!({"pattern":"("}).to_string()
            ),
            &context,
            &CancellationToken::new()
        )
        .success
    );
    Ok(())
}

#[test_log::test(tokio::test)]
async fn read_file_tool_uses_local_fallback() -> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-local-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let file_path = temp_root.join("sample.txt");
    std::fs::write(&file_path, "alpha\nbeta\ngamma\ndelta\n")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-local").to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new(
        "call-local",
        "read_file",
        serde_json::json!({
            "path": "sample.txt",
            "line": 2,
            "limit": 2,
        })
        .to_string(),
    );

    let result = read_file_tool_execution(&call, &context, None).await;

    assert!(result.success);
    assert_eq!(result.content, "beta\ngamma");
    assert_eq!(result.raw_output["source"], "local");
    assert_eq!(result.raw_output["line"], 2);
    assert_eq!(result.raw_output["limit"], 2);
    assert_eq!(result.raw_output["path"], serde_json::json!(file_path));

    Ok(())
}

#[test_log::test(tokio::test)]
async fn read_file_tool_routes_to_client_fs() -> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-client-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let observed_request = Arc::new(Mutex::new(None::<ReadTextFileRequest>));
    let observed_request_for_server = Arc::clone(&observed_request);
    let (client_transport, server_transport) = Channel::duplex();

    let server = tokio::spawn(async move {
        Agent
            .v1()
            .on_receive_request(
                async move |request: ReadTextFileRequest, responder, _cx| {
                    let mut guard = observed_request_for_server
                        .lock()
                        .map_err(agent_client_protocol::Error::into_internal_error)?;
                    *guard = Some(request.clone());
                    responder.respond(ReadTextFileResponse::new(
                        "buffered line two\nbuffered line three",
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(server_transport)
            .await
    });

    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-client").to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new().fs(FileSystemCapabilities::new()
                .read_text_file(true)
                .write_text_file(false)))
            .into(),
        ),
    };
    let call = ChatToolCall::new(
        "call-client",
        "read_file",
        serde_json::json!({
            "path": "buffer.txt",
            "line": 2,
            "limit": 2,
        })
        .to_string(),
    );

    let result = Client
        .v1()
        .connect_with(client_transport, move |connection| async move {
            let result = read_file_tool_execution(
                &call,
                &context,
                Some(&connection as &dyn crate::acp::ReadTextFileRequester),
            )
            .await;
            Ok(result)
        })
        .await?;

    assert!(result.success);
    assert_eq!(result.content, "buffered line two\nbuffered line three");
    assert_eq!(result.raw_output["source"], "client");
    assert_eq!(result.raw_output["line"], 2);
    assert_eq!(result.raw_output["limit"], 2);
    assert_eq!(
        result.raw_output["path"],
        serde_json::json!(temp_root.join("buffer.txt"))
    );

    let request_guard = observed_request
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let request = request_guard.as_ref().ok_or_else(|| {
        agent_client_protocol::Error::internal_error().data("missing read_text_file request")
    })?;
    assert_eq!(request.session_id.0.as_ref(), "session-client");
    assert_eq!(request.path, temp_root.join("buffer.txt"));
    assert_eq!(request.line, Some(2));
    assert_eq!(request.limit, Some(2));
    drop(request_guard);

    server.abort();

    Ok(())
}

#[test_log::test(tokio::test)]
async fn read_file_tool_rejects_local_non_utf8_before_client_fs()
-> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-non-utf8-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let file_path = temp_root.join("artifact.bin");
    std::fs::write(&file_path, [0xff, 0xfe, 0xfd])
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-non-utf8")
            .to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new().fs(FileSystemCapabilities::new().read_text_file(true)))
                .into(),
        ),
    };
    let call = ChatToolCall::new(
        "call-non-utf8",
        "read_file",
        serde_json::json!({ "path": "artifact.bin" }).to_string(),
    );
    let requester = CountingReadTextFileRequester::new();
    let calls = requester.calls();

    let result = read_file_tool_execution(
        &call,
        &context,
        Some(&requester as &dyn crate::acp::ReadTextFileRequester),
    )
    .await;

    assert!(!result.success);
    assert!(result.content.contains("only supports UTF-8 text files"));
    assert!(result.content.contains(&file_path.display().to_string()));
    assert_eq!(
        *calls
            .lock()
            .map_err(agent_client_protocol::Error::into_internal_error)?,
        0
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn read_file_tool_sanitizes_client_non_utf8_error() -> Result<(), agent_client_protocol::Error>
{
    let temp_root = std::env::temp_dir().join(format!(
        "acp-llm-adapter-client-utf8-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-client-utf8")
            .to_string(),
        cwd: temp_root,
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new().fs(FileSystemCapabilities::new().read_text_file(true)))
                .into(),
        ),
    };
    let call = ChatToolCall::new(
        "call-client-utf8",
        "read_file",
        serde_json::json!({ "path": "client-only.bin" }).to_string(),
    );

    let result = read_file_tool_execution(
        &call,
        &context,
        Some(&Utf8FailingReadTextFileRequester as &dyn crate::acp::ReadTextFileRequester),
    )
    .await;

    assert!(!result.success);
    assert!(result.content.contains("only supports UTF-8 text files"));
    assert!(!result.content.contains("Internal error"));
    assert!(
        !result
            .content
            .contains("stream did not contain valid UTF-8")
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn write_file_tool_routes_to_client_fs_write() -> Result<(), agent_client_protocol::Error> {
    let temp_root = std::env::temp_dir().join(format!(
        "acp-llm-adapter-write-client-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new().fs(FileSystemCapabilities::new().write_text_file(true)))
                .into(),
        ),
    };

    let permission_requester = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let write_requester = RecordingWriteTextFileRequester::new();
    let requests = write_requester.requests();
    let call = ChatToolCall::new(
        "write-client-call",
        "write_file",
        serde_json::json!({
            "path": "note.txt",
            "content": "alpha beta gamma",
        })
        .to_string(),
    );

    let result = write_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        Some(&write_requester as &dyn crate::acp::WriteTextFileRequester),
        Some(&permission_requester),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    assert!(result.success);
    assert_eq!(result.raw_output["source"], "client");
    assert!(!temp_root.join("note.txt").exists());

    let requests_guard = requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let request = requests_guard.first().ok_or_else(|| {
        agent_client_protocol::Error::internal_error().data("missing write_text_file request")
    })?;
    assert_eq!(request.session_id, session.session_id);
    assert_eq!(request.path, temp_root.join("note.txt"));
    assert_eq!(request.content, "alpha beta gamma");

    Ok(())
}

#[test_log::test(tokio::test)]
async fn edit_file_tool_routes_to_client_fs_read_and_write()
-> Result<(), agent_client_protocol::Error> {
    let temp_root = std::env::temp_dir().join(format!(
        "acp-llm-adapter-edit-client-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new().fs(FileSystemCapabilities::new()
                .read_text_file(true)
                .write_text_file(true)))
            .into(),
        ),
    };

    let permission_requester = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let read_requester = CountingReadTextFileRequester::new();
    let read_calls = read_requester.calls();
    let write_requester = RecordingWriteTextFileRequester::new();
    let write_requests = write_requester.requests();
    let call = ChatToolCall::new(
        "edit-client-call",
        "edit_file",
        serde_json::json!({
            "path": "note.txt",
            "old_text": "content",
            "new_text": "buffer",
        })
        .to_string(),
    );

    let result = edit_file_tool_execution(
        &store,
        &call,
        &context,
        Some(&read_requester as &dyn crate::acp::ReadTextFileRequester),
        Some(&write_requester as &dyn crate::acp::WriteTextFileRequester),
        Some(&permission_requester),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    assert!(result.success);
    assert_eq!(result.raw_output["read_source"], "client");
    assert_eq!(result.raw_output["write_source"], "client");
    assert!(!temp_root.join("note.txt").exists());
    assert_eq!(
        *read_calls
            .lock()
            .map_err(agent_client_protocol::Error::into_internal_error)?,
        2
    );

    let write_requests_guard = write_requests
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let request = write_requests_guard.first().ok_or_else(|| {
        agent_client_protocol::Error::internal_error().data("missing write_text_file request")
    })?;
    assert_eq!(request.session_id, session.session_id);
    assert_eq!(request.path, temp_root.join("note.txt"));
    assert_eq!(request.content, "client buffer");

    Ok(())
}

struct PreflightReadError {
    error: agent_client_protocol::Error,
    cancel: Option<CancellationToken>,
}

impl ReadTextFileRequester for PreflightReadError {
    fn read_text_file(
        &self,
        _request: ReadTextFileRequest,
    ) -> BoxFuture<'_, Result<ReadTextFileResponse, agent_client_protocol::Error>> {
        Box::pin(async move {
            if let Some(token) = &self.cancel {
                token.cancel();
            }
            Err(self.error.clone())
        })
    }
}

#[test_log::test(tokio::test)]
async fn write_file_client_preflight_only_accepts_missing_files()
-> Result<(), Box<dyn std::error::Error>> {
    for (error, cancel, allowed) in [
        (
            agent_client_protocol::Error::from(
                agent_client_protocol::v1::schema::Error::resource_not_found(None),
            ),
            false,
            true,
        ),
        (agent_client_protocol::Error::internal_error(), false, true),
        (
            agent_client_protocol::Error::from(
                agent_client_protocol::v1::schema::Error::resource_not_found(None),
            ),
            true,
            true,
        ),
        (
            agent_client_protocol::Error::from(
                agent_client_protocol::v1::schema::Error::resource_not_found(None),
            ),
            false,
            false,
        ),
    ] {
        let root =
            std::env::temp_dir().join(format!("acp-write-preflight-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let store = test_store();
        let session = handle_new_session_request(&store, &NewSessionRequest::new(&root))?;
        let context = ToolContext {
            session_id: session.session_id.0.to_string(),
            cwd: root.clone(),
            additional_directories: Vec::new(),
            client_capabilities: Some(
                (ClientCapabilities::new().fs(FileSystemCapabilities::new()
                    .read_text_file(true)
                    .write_text_file(true)))
                .into(),
            ),
        };
        let token = CancellationToken::new();
        let reader = PreflightReadError {
            error,
            cancel: cancel.then(|| token.clone()),
        };
        let writer = RecordingWriteTextFileRequester::new();
        let permission = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(if allowed {
                PERMISSION_ALLOW_ONCE_OPTION_ID
            } else {
                crate::session::PERMISSION_REJECT_ONCE_OPTION_ID
            })),
        )]);
        let call = ChatToolCall::new(
            "new-file",
            "write_file",
            serde_json::json!({
                "path":"new.txt", "content":"new content"
            })
            .to_string(),
        );
        let result = write_file_tool_execution(
            &store,
            &call,
            &context,
            Some(&reader),
            Some(&writer),
            Some(&permission),
            &token,
        )
        .await;
        let expected_success = reader.error.code
            == agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
            && !cancel
            && allowed;
        assert_eq!(result.success, expected_success, "{}", result.content);
        let requests = writer.requests();
        let requests = requests.lock().map_err(|error| error.to_string())?;
        assert_eq!(requests.len(), usize::from(expected_success));
        if expected_success {
            let request = requests.first().ok_or("missing client write")?;
            assert_eq!(request.path, root.join("new.txt"));
            assert_eq!(request.content, "new content");
            let edit = result.edit.ok_or("missing native diff")?;
            assert_eq!(edit.old_text, None);
            assert_eq!(edit.new_text, "new content");
        }
        assert!(!root.join("new.txt").exists(), "unexpected local fallback");
        std::fs::remove_dir_all(root)?;
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn write_and_edit_file_tools_modify_local_files_after_permission()
-> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-write-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };

    let write_requester = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let write_call = ChatToolCall::new(
        "write-call",
        "write_file",
        serde_json::json!({
            "path": "note.txt",
            "content": "alpha beta gamma",
        })
        .to_string(),
    );

    let write_result = write_file_tool_execution(
        &store,
        &write_call,
        &context,
        None,
        None,
        Some(&write_requester),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    assert!(write_result.success);
    assert_eq!(write_result.raw_output["source"], "local");
    let Some(write_edit) = &write_result.edit else {
        return Err(
            agent_client_protocol::Error::internal_error().data("missing write_file edit metadata")
        );
    };
    assert_eq!(write_edit.path, temp_root.join("note.txt"));
    assert_eq!(write_edit.old_text, None);
    assert_eq!(write_edit.new_text, "alpha beta gamma");
    assert_eq!(write_edit.line, 1);
    assert_eq!(
        std::fs::read_to_string(temp_root.join("note.txt"))
            .map_err(agent_client_protocol::Error::into_internal_error)?,
        "alpha beta gamma"
    );

    let edit_requester = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let edit_call = ChatToolCall::new(
        "edit-call",
        "edit_file",
        serde_json::json!({
            "path": "note.txt",
            "old_text": "beta",
            "new_text": "delta",
        })
        .to_string(),
    );

    let edit_result = edit_file_tool_execution(
        &store,
        &edit_call,
        &context,
        None,
        None,
        Some(&edit_requester),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;

    assert!(edit_result.success);
    assert_eq!(edit_result.raw_output["read_source"], "local");
    assert_eq!(edit_result.raw_output["write_source"], "local");
    let Some(edit_edit) = &edit_result.edit else {
        return Err(
            agent_client_protocol::Error::internal_error().data("missing edit_file edit metadata")
        );
    };
    assert_eq!(edit_edit.path, temp_root.join("note.txt"));
    assert_eq!(edit_edit.old_text, Some("alpha beta gamma".to_string()));
    assert_eq!(edit_edit.new_text, "alpha delta gamma");
    assert_eq!(edit_edit.line, 1);
    assert_eq!(
        std::fs::read_to_string(temp_root.join("note.txt"))
            .map_err(agent_client_protocol::Error::into_internal_error)?,
        "alpha delta gamma"
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn run_command_tool_executes_in_session_cwd_after_permission()
-> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-command-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root,
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    for (command, code, status) in [
        ("printf shell-ok", Some(0), "0"),
        ("printf shell-ok; exit 1", Some(1), "1"),
        #[cfg(unix)]
        ("printf shell-ok; kill -TERM $$", None, "signal"),
    ] {
        let requester = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                PERMISSION_ALLOW_ONCE_OPTION_ID,
            )),
        )]);
        let call = ChatToolCall::new(
            "command-call",
            "run_command",
            serde_json::json!({ "command": command }).to_string(),
        );
        let result = run_command_tool_execution(
            &store,
            &call,
            &context,
            Some(&requester),
            None,
            None,
            &CancellationToken::new(),
        )
        .await;
        assert_eq!(result.success, code == Some(0));
        assert_eq!(result.raw_output["exit_code"], serde_json::json!(code));
        assert!(
            result
                .content_for_model()
                .starts_with(&format!("command exited with status {status}\n"))
        );
        assert!(result.content.contains("stdout:\nshell-ok"));
    }

    Ok(())
}

#[test_log::test(tokio::test)]
async fn local_tools_list_dir_and_glob() -> Result<(), agent_client_protocol::Error> {
    let temp_root = std::env::temp_dir().join(format!(
        "acp-llm-adapter-local-tools-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(temp_root.join("src"))
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::create_dir_all(temp_root.join("ignored"))
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("README.md"), "read me")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("src/lib.rs"), "pub fn lib() {}")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("src/main.rs"), "fn main() {}")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("ignored/secret.rs"), "fn secret() {}")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join(".gitignore"), "ignored/\n")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let registry = AdapterToolRegistry;

    let list_result = registry
        .execute(
            &ChatToolCall::new(
                "call-list",
                "list_dir",
                serde_json::json!({ "path": "." }).to_string(),
            ),
            &context,
            &store,
            None,
            CancellationToken::new(),
        )
        .await;
    assert!(list_result.content.contains("README.md"));
    assert!(list_result.content.contains("src/"));
    assert_eq!(
        list_result.raw_output["truncated"],
        serde_json::json!(false)
    );

    let glob_result = registry
        .execute(
            &ChatToolCall::new(
                "call-glob",
                "glob",
                serde_json::json!({ "pattern": "**/*.rs" }).to_string(),
            ),
            &context,
            &store,
            None,
            CancellationToken::new(),
        )
        .await;
    assert!(glob_result.content.contains("src/lib.rs"));
    assert!(glob_result.content.contains("src/main.rs"));
    assert!(!glob_result.content.contains("ignored/secret.rs"));
    assert_eq!(
        glob_result.raw_output["truncated"],
        serde_json::json!(false)
    );

    Ok(())
}

#[test_log::test(tokio::test)]
async fn local_tools_grep_respects_gitignore_and_truncates()
-> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-grep-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(temp_root.join("ignored"))
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let visible = (1..=201).map(|_| "needle").collect::<Vec<_>>().join("\n");
    std::fs::write(temp_root.join("visible.rs"), format!("{visible}\n"))
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("ignored/secret.rs"), "needle\n")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join(".gitignore"), "ignored/\n")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let registry = AdapterToolRegistry;

    let result = registry
        .execute(
            &ChatToolCall::new(
                "call-grep",
                "grep",
                serde_json::json!({ "pattern": "needle" }).to_string(),
            ),
            &context,
            &store,
            None,
            CancellationToken::new(),
        )
        .await;

    assert!(result.content.contains("visible.rs:1:needle"));
    assert!(result.content.contains("visible.rs:200:needle"));
    assert!(result.content.contains("... truncated after 200 matches"));
    assert!(!result.content.contains("ignored/secret.rs"));
    assert_eq!(result.raw_output["truncated"], serde_json::json!(true));

    Ok(())
}

#[test_log::test(tokio::test)]
async fn registry_and_tool_execution_helpers_cover_error_branches()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };

    let empty_result = EmptyToolRegistry
        .execute(
            &ChatToolCall::new("empty", "anything", "{}"),
            &context,
            &store,
            None,
            CancellationToken::new(),
        )
        .await;
    assert!(!empty_result.success);
    assert!(empty_result.content.contains("unknown tool: anything"));

    let read_only_result = AdapterToolRegistry
        .execute(
            &ChatToolCall::new("read-only", "bogus", "{}"),
            &context,
            &store,
            None,
            CancellationToken::new(),
        )
        .await;
    assert!(!read_only_result.success);
    assert!(read_only_result.content.contains("unknown tool: bogus"));

    let failed = ToolExecution::failed("boom");
    assert!(!failed.success);
    assert_eq!(failed.content_for_model(), "boom");

    let succeeded = ToolExecution::completed("ok", serde_json::json!({ "value": 1 }));
    assert!(succeeded.success);
    assert_eq!(succeeded.content_for_model(), "ok");

    Ok(())
}

#[test]
fn render_command_output_includes_stderr_and_exit_code() {
    let output = render_command_output("stdout_line\n", "stderr_line\n", "1");
    assert!(output.starts_with("command exited with status 1\n"));
    assert!(output.contains("stdout:\nstdout_line"));
    assert!(output.contains("stderr:\nstderr_line"));
}

#[test]
fn render_command_output_adds_newline_when_stdout_missing_trailing() {
    let output = render_command_output("out", "", "0");
    assert_eq!(output, "command exited with status 0\nstdout:\nout\n");
}

#[test]
fn render_command_output_empty_uses_signal_label() {
    let output = render_command_output("", "", "signal");
    assert!(output.contains("command exited with status signal"));
}

#[test]
fn render_command_output_empty_uses_numeric_exit_code() {
    let output = render_command_output("", "", "42");
    assert!(output.contains("command exited with status 42"));
}

#[test]
fn truncate_tool_output_truncates_when_over_limit() {
    let long = "a".repeat(300);
    let (truncated, flag) = truncate_tool_output(&long, 200);
    assert!(flag);
    assert!(truncated.len() <= 300);
    assert!(truncated.contains("... truncated after 200 characters"));
}

#[test]
fn truncate_tool_output_passes_through_short_strings() {
    let short = "hello";
    let (output, flag) = truncate_tool_output(short, 200);
    assert!(!flag);
    assert_eq!(output, short);
}

#[test]
fn utf8_error_message_detects_all_variants() {
    assert!(is_utf8_error_message("stream did not contain valid UTF-8"));
    assert!(is_utf8_error_message("file is invalid utf-8 encoded"));
    assert!(is_utf8_error_message("non-utf-8 data detected"));
    assert!(is_utf8_error_message("some utf8 issue"));
    assert!(!is_utf8_error_message("file not found"));
}

#[test_log::test(tokio::test)]
async fn run_command_rejects_empty_command() {
    let store = test_store();
    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("empty-cmd").to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new(
        "empty-cmd-call",
        "run_command",
        serde_json::json!({ "command": "   " }).to_string(),
    );
    let result = run_command_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        None,
        &CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(result.content.contains("command must not be empty"));
}

#[test]
fn collect_directory_entries_reports_missing() -> Result<(), agent_client_protocol::Error> {
    let Err(error) = collect_directory_entries(&confined_test_path(std::path::Path::new(
        "/tmp/nonexistent-dir-for-test",
    ))?) else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected error for missing dir")
        );
    };
    assert!(error.contains("failed to read directory"));
    Ok(())
}

#[tokio::test]
async fn read_file_from_local_zero_line_defaults_to_start()
-> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-read-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("lines.txt"), "a\nb\nc\nd\ne\n")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let result = read_file_from_local(
        &confined_test_path(&temp_root.join("lines.txt"))?,
        10,
        1,
        None,
    )
    .await;
    assert_eq!(
        result.map_err(|e| agent_client_protocol::Error::internal_error().data(e))?,
        ""
    );
    Ok(())
}

#[tokio::test]
async fn read_file_from_local_line_past_end_returns_empty()
-> Result<(), agent_client_protocol::Error> {
    let temp_root = std::env::temp_dir().join(format!(
        "acp-llm-adapter-read-past-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("lines.txt"), "a\nb\nc\n")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let result = read_file_from_local(
        &confined_test_path(&temp_root.join("lines.txt"))?,
        10,
        5,
        None,
    )
    .await;
    assert_eq!(
        result.map_err(|e| agent_client_protocol::Error::internal_error().data(e))?,
        ""
    );
    Ok(())
}

#[test]
fn read_file_local_error_handles_invalid_data() -> Result<(), agent_client_protocol::Error> {
    let temp_root = std::env::temp_dir().join(format!(
        "acp-llm-adapter-local-err-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let bin_path = temp_root.join("artifact.bin");
    std::fs::write(&bin_path, [0xff, 0xfe, 0xfd])
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let Err(error) = std::fs::read_to_string(&bin_path) else {
        return Err(
            agent_client_protocol::Error::internal_error().data("expected non-UTF-8 read to fail")
        );
    };
    let msg = read_file_local_error(&bin_path, &error);
    assert!(msg.contains("UTF-8"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn glob_tool_execution_invalid_build_pattern() -> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-glob-err-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("glob-err").to_string(),
        cwd: temp_root,
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new(
        "glob-invalid",
        "glob",
        serde_json::json!({ "pattern": "[" }).to_string(),
    );

    let result = glob_tool_execution(&call, &context, &CancellationToken::new());
    assert!(!result.success);
    assert!(result.content.contains("invalid glob pattern"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn grep_tool_execution_invalid_regex() -> Result<(), agent_client_protocol::Error> {
    let temp_root = std::env::temp_dir().join(format!(
        "acp-llm-adapter-grep-regex-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("f.txt"), "test\n")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("grep-regex").to_string(),
        cwd: temp_root,
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new(
        "grep-regex",
        "grep",
        serde_json::json!({ "pattern": "(" }).to_string(),
    );

    let result = grep_tool_execution(&call, &context, &CancellationToken::new());
    assert!(!result.success);
    assert!(result.content.contains("invalid grep regex"));
    Ok(())
}

#[test]
fn render_command_output_adds_newline_to_stderr() {
    let output = render_command_output("", "err", "2");
    assert!(output.contains("stderr:\nerr\n"));
}

#[test_log::test(tokio::test)]
async fn adapter_registry_execute_write_without_permission()
-> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-conn-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root,
        additional_directories: Vec::new(),
        client_capabilities: None,
    };

    let registry = AdapterToolRegistry;
    let result = registry
        .execute(
            &ChatToolCall::new(
                "conn-write",
                "write_file",
                serde_json::json!({ "path": "out.txt", "content": "data" }).to_string(),
            ),
            &context,
            &store,
            None,
            CancellationToken::new(),
        )
        .await;
    assert!(!result.success);

    Ok(())
}

#[test_log::test(tokio::test)]
async fn write_file_with_client_capability_but_no_connection_errors()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new().fs(FileSystemCapabilities::new().write_text_file(true)))
                .into(),
        ),
    };
    let call = ChatToolCall::new(
        "w",
        "write_file",
        serde_json::json!({"path": "out.txt", "content": "hi"}).to_string(),
    );

    let permission = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let result = write_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        Some(&permission),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("write_file needs a client connection")
    );
    Ok(())
}

#[test_log::test(tokio::test)]
async fn edit_file_with_client_read_capability_but_no_connection_errors()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new().fs(FileSystemCapabilities::new().read_text_file(true)))
                .into(),
        ),
    };
    let call = ChatToolCall::new(
        "e",
        "edit_file",
        serde_json::json!({"path": "out.txt", "old_text": "a", "new_text": "b"}).to_string(),
    );

    let permission = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let result = edit_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        Some(&permission),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("edit_file needs a client connection for fs/read_text_file")
    );
    Ok(())
}

#[test_log::test(tokio::test)]
async fn edit_file_with_client_write_capability_but_no_connection_errors()
-> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-client-write-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("out.txt"), "hello world")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new().fs(FileSystemCapabilities::new().write_text_file(true)))
                .into(),
        ),
    };
    let call = ChatToolCall::new(
        "e",
        "edit_file",
        serde_json::json!({"path": "out.txt", "old_text": "hello", "new_text": "bye"}).to_string(),
    );

    let permission = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let result = edit_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        Some(&permission),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("edit_file needs a client connection for fs/write_text_file")
    );
    Ok(())
}

#[test_log::test(tokio::test)]
async fn read_file_with_client_capability_but_no_connection_errors()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new().fs(FileSystemCapabilities::new().read_text_file(true)))
                .into(),
        ),
    };
    let call = ChatToolCall::new(
        "r",
        "read_file",
        serde_json::json!({"path": "missing.txt"}).to_string(),
    );

    let result = read_file_tool_execution(&call, &context, None).await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("read_file needs a client connection")
    );
    Ok(())
}

fn confined_test_path(
    path: &std::path::Path,
) -> Result<ConfinedPath, agent_client_protocol::Error> {
    let parent = path
        .parent()
        .ok_or_else(agent_client_protocol::Error::internal_error)?;
    ConfinedPath::resolve(parent, &[], path)
        .map_err(agent_client_protocol::Error::into_internal_error)
}

#[tokio::test]
async fn helper_path_functions_cover_error_branches() -> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-path-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let alternate_directory = temp_root.join("alternate");
    std::fs::create_dir_all(&alternate_directory)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("found.txt"), "primary")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(alternate_directory.join("found.txt"), "found")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(alternate_directory.join("alternate-only.txt"), "found")
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-paths").to_string(),
        cwd: temp_root.clone(),
        additional_directories: vec![alternate_directory.clone()],
        client_capabilities: None,
    };
    assert_eq!(
        resolve_tool_path(&context, std::path::Path::new("found.txt"))
            .await
            .map_err(|error| agent_client_protocol::Error::internal_error().data(error))?
            .path,
        temp_root.join("found.txt")
    );
    assert_eq!(
        resolve_tool_path(&context, std::path::Path::new("alternate-only.txt"))
            .await
            .map_err(|error| agent_client_protocol::Error::internal_error().data(error))?
            .path,
        alternate_directory.join("alternate-only.txt")
    );
    assert!(
        resolve_tool_path(&context, std::path::Path::new("/abs/path"))
            .await
            .is_err()
    );
    assert_eq!(
        resolve_tool_path(&context, std::path::Path::new("missing.txt"))
            .await
            .map_err(|error| agent_client_protocol::Error::internal_error().data(error))?
            .path,
        temp_root.join("missing.txt")
    );
    assert!(
        collect_directory_entries(&confined_test_path(&temp_root.join("missing-dir"))?).is_err()
    );

    Ok(())
}

#[test]
fn non_utf8_file_message_includes_path() {
    let msg = non_utf8_file_message(std::path::Path::new("/tmp/binary.bin"));
    assert!(msg.contains("/tmp/binary.bin"));
    assert!(msg.contains("UTF-8"));
}

#[test]
fn read_file_client_error_with_non_utf8_message() {
    let msg = read_file_client_error(
        std::path::Path::new("/tmp/binary.bin"),
        "stream did not contain valid UTF-8",
    );
    assert!(msg.contains("UTF-8"));
    assert!(!msg.contains("stream did not contain valid UTF-8"));
}

#[test_log::test(tokio::test)]
async fn write_file_to_client_propagates_error() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session_id =
        handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?.session_id;
    let result = write_file_to_client(
        &FailingWriteRequester,
        &store,
        &session_id.0,
        &confined_test_path(std::path::Path::new("/tmp/note.txt"))?,
        "content",
        &CancellationToken::new(),
    )
    .await;
    let Err(error) = result else {
        return Err(agent_client_protocol::Error::internal_error().data("expected failure"));
    };
    assert!(error.contains("failed to write"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn run_command_via_terminal_success_path() {
    let session_id = agent_client_protocol::v1::schema::SessionId::new("terminal-test");
    let fake = FakeTerminalRequester {
        terminal_id: "term-1".to_string(),
        output: "command output".to_string(),
        exit_code: Some(0),
        truncated: false,
        create_error: None,
        wait_error: None,
        output_error: None,
        release_error: None,
    };

    let result = run_command_via_terminal(
        &session_id.0,
        "terminal-call",
        std::path::Path::new("/tmp"),
        "echo hi",
        Some(&fake as &dyn crate::acp::TerminalRequester),
        None,
        &CancellationToken::new(),
    )
    .await;

    assert!(result.success);
    assert!(result.content.contains("command output"));
    assert!(
        result
            .content_for_model()
            .starts_with("command exited with status 0\n")
    );
}

#[test_log::test(tokio::test)]
async fn run_command_via_terminal_preserves_status_before_truncation() {
    for (exit_code, status) in [
        (Some(1), "1"),
        (Some(u32::MAX), "4294967295"),
        (None, "unknown"),
    ] {
        let terminal = FakeTerminalRequester {
            terminal_id: "term-1".to_string(),
            output: "X".repeat(COMMAND_OUTPUT_LIMIT + 1),
            exit_code,
            truncated: false,
            create_error: None,
            wait_error: None,
            output_error: None,
            release_error: None,
        };
        let result = run_command_via_terminal(
            "terminal-test",
            "terminal-call",
            std::path::Path::new("/tmp"),
            "fixture",
            Some(&terminal),
            None,
            &CancellationToken::new(),
        )
        .await;
        assert!(!result.success);
        assert_eq!(result.raw_output["truncated"], true);
        assert!(
            result
                .content_for_model()
                .starts_with(&format!("command exited with status {status}\nstdout:\nX"))
        );
    }
}

#[test_log::test(tokio::test)]
async fn run_command_via_terminal_no_connection() {
    let session_id = agent_client_protocol::v1::schema::SessionId::new("terminal-no-conn");
    let result = run_command_via_terminal(
        &session_id.0,
        "terminal-call",
        std::path::Path::new("/tmp"),
        "echo hi",
        None,
        None,
        &CancellationToken::new(),
    )
    .await;

    assert!(!result.success);
    assert!(result.content.contains("no connection available"));
}

#[test_log::test(tokio::test)]
async fn run_command_via_terminal_create_error() {
    let session_id = agent_client_protocol::v1::schema::SessionId::new("terminal-create-err");
    let fake = FakeTerminalRequester {
        terminal_id: "term-err".to_string(),
        output: String::new(),
        exit_code: None,
        truncated: false,
        create_error: Some("create failed".to_string()),
        wait_error: None,
        output_error: None,
        release_error: None,
    };

    let result = run_command_via_terminal(
        &session_id.0,
        "terminal-call",
        std::path::Path::new("/tmp"),
        "echo hi",
        Some(&fake as &dyn crate::acp::TerminalRequester),
        None,
        &CancellationToken::new(),
    )
    .await;

    assert!(!result.success);
    assert!(result.content.contains("terminal/create failed"));
}

#[test_log::test(tokio::test)]
async fn run_command_via_terminal_wait_error() {
    let session_id = agent_client_protocol::v1::schema::SessionId::new("terminal-wait-err");
    let fake = FakeTerminalRequester {
        terminal_id: "term-wait".to_string(),
        output: String::new(),
        exit_code: None,
        truncated: false,
        create_error: None,
        wait_error: Some("wait failed".to_string()),
        output_error: None,
        release_error: None,
    };

    let result = run_command_via_terminal(
        &session_id.0,
        "terminal-call",
        std::path::Path::new("/tmp"),
        "echo hi",
        Some(&fake as &dyn crate::acp::TerminalRequester),
        None,
        &CancellationToken::new(),
    )
    .await;

    assert!(!result.success);
    assert!(result.content.contains("terminal/wait_for_exit failed"));
}

#[test_log::test(tokio::test)]
async fn run_command_via_terminal_output_error() {
    let session_id = agent_client_protocol::v1::schema::SessionId::new("terminal-output-err");
    let fake = FakeTerminalRequester {
        terminal_id: "term-out".to_string(),
        output: String::new(),
        exit_code: None,
        truncated: false,
        create_error: None,
        wait_error: None,
        output_error: Some("output failed".to_string()),
        release_error: None,
    };

    let result = run_command_via_terminal(
        &session_id.0,
        "terminal-call",
        std::path::Path::new("/tmp"),
        "echo hi",
        Some(&fake as &dyn crate::acp::TerminalRequester),
        None,
        &CancellationToken::new(),
    )
    .await;

    assert!(!result.success);
    assert!(result.content.contains("terminal/output failed"));
}

#[test_log::test(tokio::test)]
async fn run_command_via_terminal_release_error() {
    let session_id = agent_client_protocol::v1::schema::SessionId::new("terminal-release-err");
    let fake = FakeTerminalRequester {
        terminal_id: "term-rel".to_string(),
        output: "output".to_string(),
        exit_code: Some(0),
        truncated: false,
        create_error: None,
        wait_error: None,
        output_error: None,
        release_error: Some("release failed".to_string()),
    };

    let result = run_command_via_terminal(
        &session_id.0,
        "terminal-call",
        std::path::Path::new("/tmp"),
        "echo hi",
        Some(&fake as &dyn crate::acp::TerminalRequester),
        None,
        &CancellationToken::new(),
    )
    .await;

    assert!(!result.success);
    assert!(result.content.contains("terminal/release failed"));
}

#[test_log::test(tokio::test)]
async fn run_command_via_terminal_kills_on_cancellation() {
    let token = CancellationToken::new();
    let tracker = CancelTracker {
        cancel_on_wait: Some(token.clone()),
        ..CancelTracker::default()
    };

    let session_id = agent_client_protocol::v1::schema::SessionId::new("terminal-cancel");
    let result = run_command_via_terminal(
        &session_id.0,
        "terminal-call",
        std::path::Path::new("/tmp"),
        "sleep 100",
        Some(&tracker as &dyn crate::acp::TerminalRequester),
        None,
        &token,
    )
    .await;

    assert!(!result.success);
    assert!(result.content.contains("cancelled"));
    assert_eq!(tracker.creates.load(Ordering::SeqCst), 1);
    assert_eq!(tracker.kills.load(Ordering::SeqCst), 1);
    assert_eq!(tracker.releases.load(Ordering::SeqCst), 1);
}

#[test_log::test(tokio::test)]
async fn run_command_via_terminal_never_creates_after_cancellation() {
    let tracker = CancelTracker::default();
    let token = CancellationToken::new();
    token.cancel();
    let result = run_command_via_terminal(
        "cancelled-before-create",
        "call",
        Path::new("/tmp"),
        "echo fixture",
        Some(&tracker),
        None,
        &token,
    )
    .await;
    assert!(!result.success);
    assert_eq!(tracker.creates.load(Ordering::SeqCst), 0);
    assert_eq!(tracker.kills.load(Ordering::SeqCst), 0);
    assert_eq!(tracker.releases.load(Ordering::SeqCst), 0);
}

#[test_log::test(tokio::test)]
async fn edit_file_rejects_empty_old_text() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let temp_root = std::env::temp_dir().join(format!(
        "acp-llm-adapter-edit-empty-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("f.txt"), "content")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new(
        "edit-empty",
        "edit_file",
        serde_json::json!({
            "path": "f.txt",
            "old_text": "",
            "new_text": "replacement",
        })
        .to_string(),
    );

    let result = edit_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        None,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(result.content.contains("old_text must not be empty"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn edit_file_rejects_old_text_not_found() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-edit-nf-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("f.txt"), "content")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new(
        "edit-nf",
        "edit_file",
        serde_json::json!({
            "path": "f.txt",
            "old_text": "nonexistent",
            "new_text": "replacement",
        })
        .to_string(),
    );

    let result = edit_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        None,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(result.content.contains("could not find old_text"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn edit_file_rejects_multiple_matches() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let temp_root = std::env::temp_dir().join(format!(
        "acp-llm-adapter-edit-multi-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("f.txt"), "dup dup")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new(
        "edit-multi",
        "edit_file",
        serde_json::json!({
            "path": "f.txt",
            "old_text": "dup",
            "new_text": "replacement",
        })
        .to_string(),
    );

    let result = edit_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        None,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(result.content.contains("found old_text"));
    assert!(result.content.contains("2 times"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn write_file_rejects_invalid_arguments() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new("write-invalid", "write_file", "not json");

    let result = write_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        None,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(result.content.contains("invalid write_file arguments"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn run_command_rejects_invalid_arguments() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new("run-invalid", "run_command", "not json");

    let result = run_command_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        None,
        &CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(result.content.contains("invalid run_command arguments"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn edit_file_rejects_invalid_arguments() -> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new("edit-invalid", "edit_file", "not json");

    let result = edit_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        None,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(!result.success);
    assert!(result.content.contains("invalid edit_file arguments"));
    Ok(())
}

// ── Edge-case coverage for uncovered production code paths ────────

#[test_log::test(tokio::test)]
async fn require_tool_permission_propagates_request_error()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    // Use a permission requester that returns an error.
    // The FakePermissionRequester with empty responses signals exhaustion as an error.
    let requester = FakePermissionRequester::new(Vec::new());
    let call = ChatToolCall::new(
        "err-call",
        "write_file",
        "{\"path\": \"x\", \"content\": \"c\"}",
    );
    let err = require_tool_permission(
        &store,
        &context,
        &call,
        ToolKind::Edit,
        Some(&requester),
        None,
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(err.is_err());
    let msg = err.err().map_or(String::new(), |e| e);
    assert!(msg.contains("failed to request permission"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn write_file_tool_execution_read_existing_text_local_success()
-> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-write-existing-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    std::fs::write(temp_root.join("existing.txt"), "previous content")
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let permission = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let call = ChatToolCall::new(
        "write-existing",
        "write_file",
        serde_json::json!({"path": "existing.txt", "content": "new content"}).to_string(),
    );
    let result = write_file_tool_execution(
        &store,
        &call,
        &context,
        None,
        None,
        Some(&permission),
        &tokio_util::sync::CancellationToken::new(),
    )
    .await;
    assert!(result.success);
    // old_text should be Some with the previous content
    let Some(ref edit) = result.edit else {
        return Err(
            agent_client_protocol::Error::internal_error().data("missing edit in write result")
        );
    };
    assert_eq!(edit.old_text, Some("previous content".to_string()));
    assert_eq!(edit.new_text, "new content");
    Ok(())
}

#[test]
fn read_file_client_error_non_utf8_message() {
    let msg = read_file_client_error(
        std::path::Path::new("/tmp/generic.txt"),
        "permission denied",
    );
    // Not a UTF-8 error message → should use the generic format
    assert!(!msg.contains("only supports UTF-8 text files"));
    assert!(msg.contains("permission denied"));
}

#[test]
fn line_number_for_offset_returns_1_for_out_of_bounds() {
    let text = "alpha\nbeta";
    // offset beyond the string length triggers the `None` path
    assert_eq!(super::line_number_for_offset(text, 100), 1);
    // zero-length prefix is valid (offset == 0)
    assert_eq!(super::line_number_for_offset(text, 0), 1);
}

#[test_log::test(tokio::test)]
async fn run_command_tool_uses_terminal_when_capability_present()
-> Result<(), agent_client_protocol::Error> {
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-cmd-terminal-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new(&temp_root))?;
    let permission = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let terminal = FakeTerminalRequester {
        terminal_id: "term-caps".to_string(),
        output: "from terminal".to_string(),
        exit_code: Some(0),
        truncated: false,
        create_error: None,
        wait_error: None,
        output_error: None,
        release_error: None,
    };
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: temp_root,
        additional_directories: Vec::new(),
        client_capabilities: Some(
            (ClientCapabilities::new()
                .terminal(true)
                .fs(FileSystemCapabilities::new()))
            .into(),
        ),
    };
    let call = ChatToolCall::new(
        "cmd-terminal",
        "run_command",
        serde_json::json!({"command": "echo via-terminal"}).to_string(),
    );
    let result = run_command_tool_execution(
        &store,
        &call,
        &context,
        Some(&permission),
        Some(&terminal as &dyn crate::acp::TerminalRequester),
        None,
        &CancellationToken::new(),
    )
    .await;
    assert!(result.success);
    assert!(result.content.contains("from terminal"));
    Ok(())
}

#[test_log::test(tokio::test)]
async fn run_command_tool_execution_spawn_error_path() {
    let store = test_store();
    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("spawn-err").to_string(),
        cwd: std::path::PathBuf::from("/nonexistent-dir-that-does-not-exist-for-test"),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let permission = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )]);
    let call = ChatToolCall::new(
        "spawn-err",
        "run_command",
        serde_json::json!({"command": "echo ok"}).to_string(),
    );
    let result = run_command_tool_execution(
        &store,
        &call,
        &context,
        Some(&permission),
        None,
        None,
        &CancellationToken::new(),
    )
    .await;
    // On most systems this will fail to change to a nonexistent dir,
    // exercising the Ok(Err(_)) path.
    assert!(!result.success);
}

/// A context for a real registered session, so the permission gate resolves and
/// execution actually reaches the command.
fn cancellation_context(store: &SessionStore) -> Result<ToolContext, agent_client_protocol::Error> {
    let session = handle_new_session_request(store, &NewSessionRequest::new("/tmp"))?;
    Ok(ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        // No terminal capability: this is the branch that runs the command
        // in-process rather than delegating to the client.
        client_capabilities: None,
    })
}

fn allow_once() -> FakePermissionRequester {
    FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
            PERMISSION_ALLOW_ONCE_OPTION_ID,
        )),
    )])
}

#[test_log::test(tokio::test)]
async fn run_command_without_terminal_support_honours_an_already_cancelled_turn()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let context = cancellation_context(&store)?;
    let permission = allow_once();
    let call = ChatToolCall::new(
        "cancel-before",
        "run_command",
        serde_json::json!({"command": "sleep 30"}).to_string(),
    );
    let token = CancellationToken::new();
    token.cancel();

    // The bound is what the test is really about: without cancellation support
    // this call blocks for the command's full 30s, so a generous 5s ceiling
    // still fails loudly rather than hanging the suite.
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        run_command_tool_execution(
            &store,
            &call,
            &context,
            Some(&permission),
            None,
            None,
            &token,
        ),
    )
    .await;

    assert!(
        outcome.is_ok(),
        "run_command ignored the cancelled token and waited for the command"
    );
    let Ok(result) = outcome else {
        return Ok(());
    };
    assert!(!result.success);
    assert!(
        result.content.contains("cancelled"),
        "expected a cancellation result, got: {}",
        result.content
    );
    Ok(())
}

#[test_log::test(tokio::test)]
async fn run_command_without_terminal_support_stops_a_command_cancelled_mid_flight()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let context = cancellation_context(&store)?;
    let permission = allow_once();
    let call = ChatToolCall::new(
        "cancel-during",
        "run_command",
        serde_json::json!({"command": "sleep 30"}).to_string(),
    );
    let token = CancellationToken::new();

    let started = std::time::Instant::now();
    let (result, ()) = tokio::join!(
        run_command_tool_execution(
            &store,
            &call,
            &context,
            Some(&permission),
            None,
            None,
            &token
        ),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            token.cancel();
        }
    );
    let elapsed = started.elapsed();

    assert!(!result.success);
    assert!(
        result.content.contains("cancelled"),
        "expected a cancellation result, got: {}",
        result.content
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "cancellation took {elapsed:?}; the command ran to completion instead of being killed"
    );
    Ok(())
}

/// Whether `pid` names a process that has not exited.
///
/// Reads the state field rather than testing `/proc/<pid>` for existence: the
/// descendant is orphaned when its shell dies, so nothing is guaranteed to reap
/// it and an exited process keeps its directory indefinitely (daa-vh77).
#[cfg(target_os = "linux")]
fn descendant_alive(pid: &str) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return false;
    };
    !matches!(rest.split_whitespace().next(), None | Some("Z"))
}

/// Cancelling must dispose of work the command backgrounded, not just the shell.
///
/// Linux-only because it inspects `/proc` for the descendant's state; the fix it
/// guards applies to every unix.
#[cfg(target_os = "linux")]
#[test_log::test(tokio::test)]
async fn run_command_cancellation_stops_backgrounded_descendants()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let context = cancellation_context(&store)?;
    let permission = allow_once();

    let pid_file = std::env::temp_dir().join(format!(
        "acp-run-command-descendant-{}.pid",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&pid_file);
    // A shell that backgrounds work and waits on it. Signalling only the shell
    // leaves the sleep running with no owner.
    let call = ChatToolCall::new(
        "cancel-tree",
        "run_command",
        serde_json::json!({
            "command": format!("sleep 300 & echo $! > {}; wait", pid_file.display())
        })
        .to_string(),
    );
    let token = CancellationToken::new();

    let (result, ()) = tokio::join!(
        run_command_tool_execution(
            &store,
            &call,
            &context,
            Some(&permission),
            None,
            None,
            &token
        ),
        async {
            // Cancel only once the descendant exists, so the test exercises the
            // signal rather than a race against process startup.
            for _ in 0..100u32 {
                if pid_file.exists() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            token.cancel();
        }
    );

    assert!(!result.success);
    let recorded = std::fs::read_to_string(&pid_file)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let _ = std::fs::remove_file(&pid_file);
    assert!(
        !recorded.is_empty(),
        "the command never recorded a descendant"
    );

    let mut survived = true;
    for _ in 0..100u32 {
        if !descendant_alive(&recorded) {
            survived = false;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        !survived,
        "backgrounded descendant {recorded} outlived the cancelled turn"
    );
    Ok(())
}

#[test]
fn update_plan_tool_definition_exposes_structured_entries() {
    let definition = update_plan_tool_definition();

    assert_eq!(definition.name(), "update_plan");
    assert_eq!(
        definition.description(),
        "Update the current plan with structured steps."
    );
    assert!(definition.parameters()["properties"]["entries"].is_object());
}

#[test]
fn update_plan_tool_execution_parses_entries() {
    let call = ChatToolCall::new(
        "plan-call",
        "update_plan",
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
    );

    let result = update_plan_tool_execution(&call);

    assert!(result.success);
    assert_eq!(result.content, "updated plan with 2 entries");
    assert_eq!(
        result.raw_output["entries"]
            .as_array()
            .map(std::vec::Vec::len),
        Some(2)
    );
    assert_eq!(
        result.raw_output["entries"][0]["content"],
        "Inspect the failing tests"
    );
    assert_eq!(result.raw_output["entries"][0]["priority"], "high");
    assert_eq!(result.raw_output["entries"][0]["status"], "in_progress");
}

#[test]
fn update_plan_tool_execution_rejects_invalid_json() {
    let call = ChatToolCall::new("plan-bad", "update_plan", "not json");
    let result = update_plan_tool_execution(&call);

    assert!(!result.success);
    assert!(result.content.contains("invalid update_plan arguments"));
}

#[test_log::test(tokio::test)]
async fn exit_plan_mode_tool_execution_requires_explicit_approval()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    store.set_mode(&session.session_id.0, SessionBehavior::Plan)?;

    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: std::path::PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new("exit-plan", "exit_plan_mode", "{}");

    let requester = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("allow_once")),
    )]);
    let result = exit_plan_mode_tool_execution(
        &store,
        &call,
        &context,
        Some(&requester),
        &CancellationToken::new(),
    )
    .await;

    assert!(result.success);
    assert_eq!(result.content, "plan approved for Accept edits mode");
    assert_eq!(result.raw_output["mode_id"], "accept-edits");
    assert_eq!(result.raw_output["mode_name"], "Accept edits");

    let guard = store
        .state
        .lock()
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let stored = guard
        .sessions
        .get(session.session_id.0.as_ref())
        .ok_or_else(|| {
            agent_client_protocol::Error::internal_error().data("missing stored session")
        })?;
    // The turn owns the transition after the entire provider batch is paired.
    assert_eq!(stored.mode, SessionBehavior::Plan);

    Ok(())
}

struct CancelOnApproval(CancellationToken);

impl PermissionRequester for CancelOnApproval {
    fn request_permission(
        &self,
        _request: RequestPermissionRequest,
        _tool_name: &str,
        _cwd: &std::path::Path,
    ) -> BoxFuture<'_, Result<RequestPermissionResponse, agent_client_protocol::Error>> {
        Box::pin(async move {
            self.0.cancel();
            Ok(RequestPermissionResponse::new(
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                    PERMISSION_ALLOW_ONCE_OPTION_ID,
                )),
            ))
        })
    }
}

#[test_log::test(tokio::test)]
async fn exit_plan_mode_refuses_rejection_cancellation_and_missing_editor()
-> Result<(), agent_client_protocol::Error> {
    let store = test_store();
    let session = handle_new_session_request(&store, &NewSessionRequest::new("/tmp"))?;
    store.set_mode(&session.session_id.0, SessionBehavior::Plan)?;
    let context = ToolContext {
        session_id: session.session_id.0.to_string(),
        cwd: "/tmp".into(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new("exit-plan", "exit_plan_mode", "{}");
    let requester = FakePermissionRequester::new(vec![RequestPermissionResponse::new(
        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("reject_once")),
    )]);
    let token = CancellationToken::new();
    assert!(
        !exit_plan_mode_tool_execution(&store, &call, &context, Some(&requester), &token)
            .await
            .success
    );
    assert!(
        !exit_plan_mode_tool_execution(&store, &call, &context, None, &token)
            .await
            .success
    );
    token.cancel();
    assert!(
        !exit_plan_mode_tool_execution(&store, &call, &context, Some(&requester), &token)
            .await
            .success
    );
    assert_eq!(
        store.session_behavior(&session.session_id.0)?,
        SessionBehavior::Plan
    );
    assert_eq!(
        requester
            .requests()
            .lock()
            .map_err(agent_client_protocol::Error::into_internal_error)?
            .len(),
        1
    );
    let racing_token = CancellationToken::new();
    let racing_requester = CancelOnApproval(racing_token.clone());
    assert!(
        !exit_plan_mode_tool_execution(
            &store,
            &call,
            &context,
            Some(&racing_requester),
            &racing_token,
        )
        .await
        .success
    );
    assert_eq!(
        store.session_behavior(&session.session_id.0)?,
        SessionBehavior::Plan
    );
    Ok(())
}

#[test]
fn collect_directory_entries_inner_read_error_path() -> Result<(), agent_client_protocol::Error> {
    // On Linux, /proc/1/fd is a directory whose entries cannot be stat'd by
    // non-root — exercises the entry-level error path.
    // When /proc is absent the test is a no-op; the path is already validated
    // by the existing `collect_directory_entries_reports_missing` test.
    if std::path::Path::new("/proc/1/fd").is_dir() {
        let result =
            collect_directory_entries(&confined_test_path(std::path::Path::new("/proc/1/fd"))?);
        let _ = result;
    }
    Ok(())
}

#[test_log::test(tokio::test)]
async fn read_file_tool_byte_caps_pathological_wide_line()
-> Result<(), agent_client_protocol::Error> {
    // Regression test for daa-8q1: a minified-style file is few lines but each
    // line is huge. The line-count cap alone lets a single line add a multi-MB
    // tool result to history; FILE_OUTPUT_LIMIT must bound it.
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-widecap-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let huge_line = "x".repeat(FILE_OUTPUT_LIMIT * 4);
    std::fs::write(temp_root.join("min.js"), format!("{huge_line}\n"))
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-widecap")
            .to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };
    let call = ChatToolCall::new(
        "call-widecap",
        "read_file",
        serde_json::json!({ "path": "min.js" }).to_string(),
    );

    let result = read_file_tool_execution(&call, &context, None).await;

    assert!(result.success);
    assert!(result.content.chars().count() <= FILE_OUTPUT_LIMIT + 64);
    assert!(result.content.contains("... truncated after"));

    Ok(())
}

#[test_log::test(tokio::test)]
async fn grep_tool_byte_caps_wide_matches() -> Result<(), agent_client_protocol::Error> {
    // Regression test for daa-8q1: grep emits full match lines. Matching in a
    // minified file yields enormous per-line matches; FILE_OUTPUT_LIMIT bounds
    // the content that reaches the model and history.
    let temp_root =
        std::env::temp_dir().join(format!("acp-llm-adapter-grepcap-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp_root)
        .map_err(agent_client_protocol::Error::into_internal_error)?;
    let huge_line = format!("needle{}", "x".repeat(FILE_OUTPUT_LIMIT * 4));
    std::fs::write(temp_root.join("min.js"), format!("{huge_line}\n"))
        .map_err(agent_client_protocol::Error::into_internal_error)?;

    let context = ToolContext {
        session_id: agent_client_protocol::v1::schema::SessionId::new("session-grepcap")
            .to_string(),
        cwd: temp_root.clone(),
        additional_directories: Vec::new(),
        client_capabilities: None,
    };

    let result = grep_tool_execution(
        &ChatToolCall::new(
            "call-grepcap",
            "grep",
            serde_json::json!({ "pattern": "needle" }).to_string(),
        ),
        &context,
        &CancellationToken::new(),
    );

    assert!(result.success);
    assert!(result.content.chars().count() <= FILE_OUTPUT_LIMIT + 64);
    assert!(result.content.contains("... truncated after"));

    Ok(())
}
