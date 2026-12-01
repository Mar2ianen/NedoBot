use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::model::CallToolRequestParams;
use serde_json::Value;
use serde_json::json;
use std::path::PathBuf;
use tg_ai_bot_teloxide::config::Config;
use tg_ai_bot_teloxide::features::ask::mcp_client::McpClient;

pub(crate) fn manifest_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/mcp_db_manifest.toml")
}

pub(crate) async fn call_object(client: &McpClient, tool: &str, arguments: Value) -> Result<Value> {
    let result = client.call(tool, arguments).await?;
    ensure!(
        result.value.is_object(),
        "{tool} must return an object root"
    );
    serde_json::from_str::<Value>(&result.agent_preview)
        .with_context(|| format!("{tool} preview must remain valid JSON"))?;
    Ok(result.value)
}

pub(crate) async fn raw_mcp_call(
    client: &mut rmcp::service::RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    arguments: Value,
) -> Result<Value> {
    let arguments = arguments
        .as_object()
        .context("MCP tool arguments must be an object")?
        .clone();
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments))
        .await?;
    ensure!(
        !result.is_error.unwrap_or(false),
        "{tool} returned an MCP error"
    );
    let text = result
        .content
        .first()
        .and_then(|content| content.as_text())
        .context("MCP tool result must contain a JSON text block")?;
    Ok(serde_json::from_str(&text.text)?)
}

pub(crate) async fn assert_raw_tool_scope_rejects_without_echo(
    client: &mut rmcp::service::RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    arguments: Value,
    secret: &str,
) -> Result<()> {
    let arguments = arguments
        .as_object()
        .context("scope-rejection arguments must be an object")?
        .clone();
    let response = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments))
        .await;
    match response {
        Err(error) => {
            let message = error.to_string();
            ensure!(
                message.contains("outside the configured instance scope"),
                "{tool} rejected the scope request with an unexpected error"
            );
            ensure!(
                !message.contains(secret),
                "{tool} scope error must not echo a forbidden value"
            );
        }
        Ok(result) => {
            ensure!(
                result.is_error == Some(true),
                "{tool} unexpectedly returned data for a forbidden scope"
            );
            let detail = result
                .content
                .iter()
                .filter_map(|block| block.as_text().map(|text| text.text.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            ensure!(
                detail.contains("outside the configured instance scope"),
                "{tool} returned an unexpected error for a forbidden scope"
            );
            ensure!(
                !detail.contains(secret),
                "{tool} error must not echo a forbidden value"
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) async fn assert_youtube_child(config: &mut Config) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir()?;
    let text = "Полная расшифровка через настоящий MCP 🦀. ".repeat(1000);
    std::fs::write(
        temp.path().join("source.vtt"),
        format!("WEBVTT\n\n00:00:00.000 --> 01:40:00.000\n{text}\n"),
    )?;
    let command = temp.path().join("fixture-yt-dlp");
    std::fs::write(
        &command,
        r##"#!/bin/sh
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--output" ]; then shift; output="$1"; fi
  shift
done
printf x >> "$root/calls"
cp "$root/source.vtt" "$(dirname -- "$output")/fixture.ru.vtt"
"##,
    )?;
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755))?;
    config.youtube_subtitles_enabled = true;
    config.youtube_subtitles_command = Some(command.to_str().unwrap().to_owned());
    config.youtube_subtitles_languages = vec!["ru".into()];
    config.youtube_subtitles_timeout_sec = 5;
    config.youtube_subtitles_max_chars = 12000;
    config.youtube_subtitles_max_videos = 2;
    let client = McpClient::start(config).await?;
    ensure!(client.has_tool("youtube.get_subtitles"));
    ensure!(client.has_tool("voice.list_transcripts"));
    ensure!(client.has_tool("memory.list_notes"));
    // Generic DB tools остаются вне ASK allowlist даже после расширения MCP.
    ensure!(!client.has_tool("db.read_text"));
    let mut offset = 0;
    let mut version = Value::Null;
    let mut recovered = String::new();
    loop {
        let value = call_object(&client,"youtube.get_subtitles",json!({"urls":["https://youtu.be/abcdefghijk"],"offset":offset,"max_chars":3000,"transcript_id":version})).await?;
        let page = &value["videos"][0];
        recovered.push_str(
            page["transcript"]
                .as_str()
                .context("subtitle page required")?,
        );
        ensure!(page["subtitle_end_seconds"] == 6000.0);
        version = page["transcript_id"].clone();
        if page["has_more"] == false {
            break;
        }
        offset = page["next_offset"]
            .as_u64()
            .context("continuation required")?;
    }
    ensure!(recovered == text.trim());
    ensure!(std::fs::read_to_string(temp.path().join("calls"))? == "x");
    client.shutdown().await;
    Ok(())
}
