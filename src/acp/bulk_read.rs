//! ACP v1 only. The editor owns disclosure and the approved helper route.
use agent_client_protocol::{JsonRpcRequest, JsonRpcResponse};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

use crate::tools::execution::{FILE_OUTPUT_LIMIT, ReadIdentity, TOOL_OUTPUT_LIMIT};
use crate::tools::{ToolContext, ToolExecution};
use acp_llm_adapter::llm::ToolCall;
use tokio_util::sync::CancellationToken;

pub(super) const KEY: &str = "io.github.euri10.louiselm.bulkRead";
pub(super) const VERSION: u8 = 4;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Policy {
    version: u8,
    turn_id: String,
    paths: Vec<String>,
    directories: Vec<String>,
    exclude: Vec<String>,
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
        let allows = policy.paths.len() + policy.directories.len();
        if policy.version != VERSION
            || !valid(&policy.turn_id, 256)
            || !(1..=64).contains(&allows)
            || policy.exclude.len() > 64
            || [&policy.paths, &policy.directories, &policy.exclude]
                .iter()
                .any(|paths| {
                    let mut seen = std::collections::HashSet::new();
                    paths.iter().any(|p| !valid_path(p) || !seen.insert(p))
                })
            || !(1..=131_072).contains(&policy.min_bytes)
        {
            return Err(agent_client_protocol::Error::invalid_params());
        }
        Ok(Some(policy))
    }
}

fn valid_path(path: &str) -> bool {
    path.len() <= 512
        && path.starts_with('/')
        && !path
            .bytes()
            .any(|b| b.is_ascii_control() || b"*?[]".contains(&b))
        && path
            .split('/')
            .skip(1)
            .all(|part| !matches!(part, "" | "." | ".."))
}

fn descendant(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|tail| tail.starts_with('/'))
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
    job_id: String,
    path: String,
    question: String,
    content: String,
    whole_file: bool,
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
    #[serde(default)]
    whole_file: bool,
}

impl Policy {
    fn select(
        &self,
        call: &ToolCall,
        context: &ToolContext,
        result: &mut ToolExecution,
        proof: &ReadIdentity,
    ) -> Result<Read, &'static str> {
        let intent: Intent = serde_json::from_str(call.arguments()).map_err(|_| "ordinary_read")?;
        if !valid(&intent.question, 4096) {
            return Err("ordinary_read");
        }
        if intent.whole_file {
            mark_incomplete(result, proof);
        }
        let path = result
            .raw_output
            .get("path")
            .and_then(Value::as_str)
            .ok_or("unverified_path")?;
        if !valid_path(path) || context.cwd.join(&intent.path).to_str() != Some(path) {
            return Err("unverified_path");
        }
        if matches!(
            path.rsplit('/')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str(),
            "agents.md" | "claude.md" | "skill.md" | "gemini.md"
        ) {
            return Err("instruction");
        }
        if self
            .exclude
            .iter()
            .any(|p| path == p || descendant(path, p))
        {
            return Err("excluded");
        }
        if !self.paths.iter().any(|p| p == path)
            && !self.directories.iter().any(|p| descendant(path, p))
        {
            return Err("outside_scope");
        }
        let snapshot = proof.snapshot.as_deref().ok_or("read_size")?;
        if snapshot.len() < self.min_bytes
            || snapshot.contains(['\0', '\r'])
            || (!intent.whole_file
                && (snapshot != result.content
                    || snapshot.split('\n').count() >= TOOL_OUTPUT_LIMIT))
        {
            return Err("read_size");
        }
        Ok(Read {
            session_id: context.session_id.clone(),
            turn_id: self.turn_id.clone(),
            job_id: uuid::Uuid::new_v4().simple().to_string(),
            path: path.to_owned(),
            question: intent.question,
            content: snapshot.to_owned(),
            whole_file: intent.whole_file,
        })
    }
}

pub(super) async fn apply(
    policy: &Policy,
    peer: &dyn super::ToolCallRequester,
    call: &ToolCall,
    context: &ToolContext,
    result: &mut ToolExecution,
    identity: Option<ReadIdentity>,
    cancel: CancellationToken,
) {
    if call.name() != "read_file" || !result.success {
        return;
    }
    if result.raw_output.get("source").and_then(Value::as_str) != Some("local") {
        return mark(result, "client_read".into());
    }
    let Some(identity) = identity else {
        return mark(result, "unverified_path".into());
    };
    let read = match policy.select(call, context, result, &identity) {
        Ok(read) => read,
        Err(reason) => return mark(result, reason.into()),
    };
    let lines = read.content.split('\n').count();
    let whole_file = read.whole_file;
    // Keep correlation outside Model messages, including on reopen failure.
    let job = read.job_id.clone();
    let reply = tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        reply = tokio::time::timeout(Duration::from_secs(31), peer.bulk_read(read)) => reply,
    };
    // A worker can take seconds. Re-open only the original local read via
    // normal access checks, never a path from an answer or a mutating tool.
    let mut reopened = None;
    let current = tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        current = crate::tools::execution::read_file_with_identity(call, context, None, Some(&mut reopened)) => current,
    };
    let Some(file) = reopened.filter(|file| {
        current.success && current.raw_output == result.raw_output && file.key == identity.key
    }) else {
        *result = ToolExecution::failed("original read unavailable after delegation");
        return settle(result, job, "source_unavailable".into());
    };
    if file.snapshot != identity.snapshot {
        *result = current;
        if whole_file {
            mark_incomplete(result, &file);
        }
        settle(result, job, "source_changed".into());
        return;
    }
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
    settle(result, job, reason);
}

fn settle(result: &mut ToolExecution, job: String, reason: String) {
    if let Some(output) = result.raw_output.as_object_mut() {
        output.insert("readerJobId".to_owned(), Value::String(job));
    }
    mark(result, reason);
}

fn mark_incomplete(result: &mut ToolExecution, proof: &ReadIdentity) {
    if proof.incomplete {
        const NOTE: &str = "[Incomplete read. Request targeted lines with line and limit.] ";
        result.content = NOTE
            .chars()
            .chain(result.content.chars())
            .take(FILE_OUTPUT_LIMIT)
            .collect();
    }
}

fn mark(result: &mut ToolExecution, reason: String) {
    if let Some(output) = result.raw_output.as_object_mut() {
        output.insert("reader".to_owned(), Value::String(reason));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_read_policy_requires_complete_bounded_scope() -> Result<(), &'static str> {
        let valid = json!({"version":VERSION,"turnId":"parent","paths":[],
            "directories":["/project/reports"],"exclude":[],"minBytes":1});
        let parse =
            |value| Policy::parse(Some(&serde_json::Map::from_iter([(KEY.to_owned(), value)])));
        assert!(matches!(Policy::parse(None), Ok(None)));
        assert!(matches!(parse(valid.clone()), Ok(Some(_))));
        let paths: Vec<_> = (0..64).map(|i| format!("/project/{i}")).collect();
        for (field, value) in [
            ("version", json!(1)),
            ("unknown", json!(true)),
            ("directories", json!([])),
            ("paths", json!(paths)),
            ("paths", json!(["/a", "/a"])),
            ("directories", json!(["/"])),
            ("exclude", json!(["relative"])),
            ("exclude", json!(["/docs/../x"])),
            ("exclude", json!(["/docs//x"])),
            ("exclude", json!(["/docs/*"])),
            ("exclude", json!(["/docs/"])),
            ("exclude", json!([format!("/{}", "x".repeat(512))])),
        ] {
            let mut input = valid.clone();
            input
                .as_object_mut()
                .ok_or("invalid fixture")?
                .insert(field.to_string(), value);
            assert!(
                matches!(parse(input), Err(e) if e.code == agent_client_protocol::Error::invalid_params().code),
                "{field}"
            );
        }
        Ok(())
    }
}
