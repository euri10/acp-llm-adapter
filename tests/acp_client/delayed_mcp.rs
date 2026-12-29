//! Pause a real stdio server after the adapter has read the restore snapshot.

use serde_json::{Value, json};
use std::error::Error;
use std::path::Path;
use std::time::Duration;

pub(super) fn server(root: &Path) -> Result<Value, Box<dyn Error>> {
    let fixture = Path::new(env!("CARGO_BIN_EXE_acp-llm-adapter"))
        .parent()
        .ok_or("missing binary directory")?
        .join("examples/mcp_stdio_fixture");
    // The test removes the marker to continue. Removing the temporary directory
    // also releases the server if the test fails.
    Ok(json!({
        "type":"stdio", "name":"delayed", "command":fixture, "args":[],
        "env":[
            {"name":"ACP_LLM_ADAPTER_RUN_MCP_FIXTURE", "value":"1"},
            {"name":"MCP_FIXTURE_PAUSE_FILE", "value":root.join("connecting")}
        ]
    }))
}

pub(super) async fn wait(root: &Path) -> Result<(), Box<dyn Error>> {
    let marker = root.join("connecting");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !std::fs::read_to_string(&marker).is_ok_and(|text| text.ends_with('\n')) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}

pub(super) fn release(root: &Path) -> std::io::Result<()> {
    std::fs::remove_file(root.join("connecting"))
}
