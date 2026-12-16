//! ACP v1 only. The editor owns disclosure and the approved helper route.
use agent_client_protocol::{JsonRpcRequest, JsonRpcResponse};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

use crate::tools::execution::{FILE_OUTPUT_LIMIT, TOOL_OUTPUT_LIMIT};
use crate::tools::{ToolContext, ToolExecution};
use acp_llm_adapter::llm::ToolCall;
use tokio_util::sync::CancellationToken;

pub(super) const KEY: &str = "io.github.euri10.louiselm.bulkRead";

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Policy {
    version: u8,
    turn_id: String,
    paths: Vec<String>,
    min_bytes: usize,
}

impl Policy {
    pub(super) fn parse(
        meta: Option<&serde_json::Map<String, Value>>,
    ) -> Result<Option<Self>, agent_client_protocol::Error> {
        let Some(value) = meta.and_then(|m| m.get(KEY)) else {
            return Ok(None);
        };
        let policy: Self = serde_json::from_value(value.clone())
            .map_err(|_| agent_client_protocol::Error::invalid_params())?;
        if policy.version != 1
            || !valid(&policy.turn_id, 256)
            || !(1..=64).contains(&policy.paths.len())
            || policy
                .paths
                .iter()
                .any(|p| !valid(p, 512) || !std::path::Path::new(p).is_absolute())
            || !(1..=131_072).contains(&policy.min_bytes)
        {
            return Err(agent_client_protocol::Error::invalid_params());
        }
        Ok(Some(policy))
    }
}

fn valid(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.contains('\0')
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_louiselm/bulkRead", response = Reply)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Read {
    session_id: String,
    turn_id: String,
    path: String,
    question: String,
    content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Reply {
    Direct {
        reason: String,
    },
    Answer {
        answer: String,
        references: Vec<Lines>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lines {
    first: usize,
    last: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    path: String,
    question: String,
}

impl Policy {
    fn select(
        &self,
        call: &ToolCall,
        context: &ToolContext,
        result: &ToolExecution,
    ) -> Option<Read> {
        if call.name() != "read_file"
            || !result.success
            || result.raw_output.get("source")? != "local"
            || result.content.len() < self.min_bytes
            || result.content.len() > 131_072
            || result.content.contains(['\0', '\r'])
            || result.content.chars().count() > FILE_OUTPUT_LIMIT
            || result.content.split('\n').count() >= TOOL_OUTPUT_LIMIT
        {
            return None;
        }
        // Any explicit range or unknown argument stays direct. Use only the resolved
        // path from the successful built-in read, never a path from the reply.
        let intent: Intent = serde_json::from_str(call.arguments()).ok()?;
        let path = result.raw_output.get("path")?.as_str()?;
        let requested = std::path::Path::new(&intent.path);
        if !valid(&intent.question, 4096)
            || !self.paths.iter().any(|p| p == path)
            || context.cwd.join(requested) != std::path::Path::new(path)
            || matches!(
                requested
                    .file_name()?
                    .to_str()?
                    .to_ascii_lowercase()
                    .as_str(),
                "agents.md" | "claude.md" | "skill.md" | "gemini.md"
            )
        {
            return None;
        }
        Some(Read {
            session_id: context.session_id.clone(),
            turn_id: self.turn_id.clone(),
            path: path.to_owned(),
            question: intent.question,
            content: result.content.clone(),
        })
    }
}

pub(super) async fn apply(
    policy: &Policy,
    peer: &dyn super::ToolCallRequester,
    call: &ToolCall,
    context: &ToolContext,
    result: &mut ToolExecution,
    cancel: CancellationToken,
) {
    let Some(read) = policy.select(call, context, result) else {
        return;
    };
    let reply = tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        reply = tokio::time::timeout(Duration::from_secs(31), peer.bulk_read(read)) => reply,
    };
    // A worker can take seconds. Re-open only the original local read via
    // normal access checks, never a path from an answer or a mutating tool.
    let current = tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        current = crate::tools::execution::read_file_tool_execution(call, context, None) => current,
    };
    if !current.success || current.raw_output != result.raw_output {
        *result = ToolExecution::failed("original read unavailable after delegation");
        mark(result, "source_unavailable".into());
        return;
    }
    if current.content != result.content {
        *result = current;
        mark(result, "source_changed".into());
        return;
    }
    let lines = result.content.split('\n').count();
    let reason = match reply {
        Ok(Ok(Reply::Answer { answer, references }))
            if valid(&answer, 65536)
                && (1..=64).contains(&references.len())
                && references
                    .iter()
                    .all(|r| r.first > 0 && r.first <= r.last && r.last <= lines) =>
        {
            result.content = json!({
                "reader_answer": answer,
                "path": result.raw_output.get("path"),
                "references": references,
            })
            .to_string();
            "answered".to_owned()
        }
        Ok(Ok(Reply::Direct { reason }))
            if valid(&reason, 64)
                && reason.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') =>
        {
            reason
        }
        Err(_) => "deadline".to_owned(),
        Ok(Err(_)) => "bridge_failed".to_owned(),
        Ok(Ok(_)) => "invalid_answer".to_owned(),
    };
    mark(result, reason);
}

fn mark(result: &mut ToolExecution, reason: String) {
    if let Some(output) = result.raw_output.as_object_mut() {
        output.insert("reader".to_owned(), Value::String(reason));
    }
}
