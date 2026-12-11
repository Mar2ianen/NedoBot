use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use genai::chat::Tool as GenAiTool;
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, ContentBlock, Tool},
    service::RunningService,
    transport::TokioChildProcess,
};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;

use crate::config::Config;
use crate::features::ask::types::{AskFailureKind, AskFailureTag};
use crate::features::chat_read_api::types::{
    CHAT_EMBEDDING_MODEL_ENV, CHAT_EMBEDDING_QUERY_PREFIX_ENV, CHAT_EMBEDDING_TIMEOUT_ENV,
    CHAT_EMBEDDING_URL_ENV,
};
use crate::mcp::bootstrap::{DISCUSSION_CHAT_ID_ENV, INSTANCE_ID_ENV, SOURCE_CHANNEL_ID_ENV};

// Reserve space for the agent's untrusted-result envelope; never raw-truncate JSON there.
const MAX_TOOL_RESULT_CHARS: usize = 11_000;
const MAX_TOOL_CATALOG_CHARS: usize = 24_000;
const PROVIDER_TOOL_NAME_SEPARATOR: &str = "__";

pub const LOCAL_AGENT_TOOLS: &[&str] = &["notes.add_user", "web.search", "github.search"];
pub const RESERVED_LOCAL_AGENT_TOOLS: &[&str] = &[
    "notes.add_user",
    "web.search",
    "github.search",
    "sandbox.python",
];

pub fn compiled_agent_tool_names() -> Vec<String> {
    let mut names = ASK_MCP_TOOL_ALLOWLIST
        .iter()
        .chain(RESERVED_LOCAL_AGENT_TOOLS.iter())
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names
}
pub const ASK_MCP_TOOL_ALLOWLIST: &[&str] = &[
    "chat.resolve_user",
    "chat.get_user_profile",
    "chat.count_messages",
    "chat.count_word_occurrences",
    "chat.search_messages",
    "chat.search_messages_batch",
    "chat.get_recent_messages",
    "chat.get_message",
    "chat.get_message_context",
    "chat.get_reply_thread",
    "chat.get_user_interactions",
    "notes.list_chat",
    "notes.list_user",
    "youtube.get_subtitles",
    "voice.list_transcripts",
    "memory.list_notes",
];

/// Full MCP value for policy, audit, and evidence processing plus a bounded,
/// syntactically valid JSON preview that is safe to give to the agent.
pub struct McpToolResult {
    pub value: Value,
    pub agent_preview: String,
}

/// Tool source behind the Ask MCP facade: the legacy stdio child process
/// or canonical in-process tools. Both expose the same catalog,
/// allowlist, timeouts and result preview contract to the agent;
/// in-process tool errors surface the `ToolError` message (without the
/// RMCP error code the stdio path would carry).
///
/// `TokioChildProcess` owns child cleanup: closing or dropping the running
/// service closes the transport and kills an unresponsive child process.
/// The in-process source has no process to close (shared app lifecycle).
enum ToolSource {
    Stdio(RunningService<RoleClient, ()>),
    InProcess(Arc<crate::mcp::tools::ChatTools>),
}

/// RMCP client facade for the scoped chat read-model.
pub struct McpClient {
    source: ToolSource,
    tool_names: HashSet<String>,
    genai_tools: Vec<GenAiTool>,
    wire_to_canonical: HashMap<String, String>,
    timeout: Duration,
    subtitle_timeout: Duration,
}

impl McpClient {
    pub async fn start(config: &Config) -> anyhow::Result<Self> {
        Self::start_for_scope(config, config.discussion_chat_id).await
    }

    pub async fn start_for_scope(config: &Config, scope_chat_id: i64) -> anyhow::Result<Self> {
        let started = Instant::now();
        let result = Self::start_for_scope_inner(config, scope_chat_id).await;
        crate::features::health::observe("agent_mcp", result.is_ok(), started.elapsed());
        result
    }

    async fn start_for_scope_inner(config: &Config, scope_chat_id: i64) -> anyhow::Result<Self> {
        let scope = config.mcp_read_scope_for_chat(scope_chat_id)?;
        let timeout_duration = Duration::from_secs(config.ask_db_mcp_timeout_sec);
        if config.ask_db_mcp_command.is_none() {
            return Self::start_in_process(config, scope, timeout_duration).await;
        }
        let command = config.ask_db_mcp_command.as_deref().expect("checked above");
        let mut command = Command::new(command);
        command
            .args(&config.ask_db_mcp_args)
            .env_clear()
            .kill_on_drop(true);
        for name in &config.ask_db_mcp_env {
            if let Ok(value) = std::env::var(name) {
                command.env(name, value);
            }
        }
        configure_youtube_child(&mut command, config)?;
        command
            .env(INSTANCE_ID_ENV, &scope.instance_id)
            .env(DISCUSSION_CHAT_ID_ENV, scope.discussion_chat_id.to_string());
        if let Some(source_channel_id) = scope.source_channel_id {
            command.env(SOURCE_CHANNEL_ID_ENV, source_channel_id.to_string());
        }
        if config.chat_retrieval_embeddings_enabled {
            command
                .env(CHAT_EMBEDDING_URL_ENV, &config.chat_retrieval_embedding_url)
                .env(
                    CHAT_EMBEDDING_MODEL_ENV,
                    &config.chat_retrieval_embedding_model,
                )
                .env(
                    CHAT_EMBEDDING_TIMEOUT_ENV,
                    config.chat_retrieval_embedding_timeout_sec.to_string(),
                )
                .env(
                    CHAT_EMBEDDING_QUERY_PREFIX_ENV,
                    &config.chat_retrieval_embedding_query_prefix,
                );
        }

        let transport = TokioChildProcess::builder(command)
            .stderr(Stdio::null())
            .spawn()?
            .0;
        let service = timeout(timeout_duration, ().serve(transport))
            .await
            .map_err(|_| {
                AskFailureTag::wrap(
                    AskFailureKind::Timeout,
                    anyhow::anyhow!("chat DB MCP initialization timed out"),
                )
            })??;
        let mut tools = timeout(timeout_duration, service.list_all_tools())
            .await
            .map_err(|_| {
                AskFailureTag::wrap(
                    AskFailureKind::Timeout,
                    anyhow::anyhow!("chat DB MCP tools/list timed out"),
                )
            })??;
        if !config.youtube_subtitles_enabled {
            tools.retain(|tool| tool.name != "youtube.get_subtitles");
        }
        reject_local_tool_collisions(&tools)?;
        let catalog = format_tool_catalog(&tools)?;
        ensure_required_ask_tools(&catalog)?;
        anyhow::ensure!(
            !catalog.tool_names.is_empty(),
            "chat DB MCP did not advertise an ASK-policy tool"
        );

        Ok(Self {
            source: ToolSource::Stdio(service),
            tool_names: catalog.tool_names,
            genai_tools: catalog.genai_tools,
            wire_to_canonical: catalog.wire_to_canonical,
            timeout: timeout_duration,
            subtitle_timeout: Duration::from_secs(
                config
                    .youtube_subtitles_timeout_sec
                    .saturating_mul(config.youtube_subtitles_max_videos as u64)
                    .saturating_add(5),
            ),
        })
    }

    /// In-process start: build canonical tools directly from the same
    /// env contracts the stdio child used (`ASK_DATABASE_URL`,
    /// `MCP_MANIFEST`), with semantic/youtube configuration taken from
    /// `Config` (the values the child received via injected env).
    /// Telegram media stays disabled: `chat.get_media` is not in the Ask
    /// allowlist, and no bot token is read from the parent environment.
    async fn start_in_process(
        config: &Config,
        scope: crate::features::chat_read_api::types::ChatReadScope,
        timeout_duration: Duration,
    ) -> anyhow::Result<Self> {
        let database_url = std::env::var(crate::mcp::bootstrap::DATABASE_URL_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("ASK_DATABASE_URL is not configured"))?;
        let manifest_path = std::env::var(crate::mcp::bootstrap::MANIFEST_PATH_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("MCP_MANIFEST is not configured"))?;
        let chat_tools = timeout(
            timeout_duration,
            crate::mcp::bootstrap::build_chat_tools(
                &database_url,
                &manifest_path,
                scope,
                semantic_config(config),
                youtube_config(config)?,
                None,
            ),
        )
        .await
        .map_err(|_| {
            AskFailureTag::wrap(
                AskFailureKind::Timeout,
                anyhow::anyhow!("chat DB MCP initialization timed out"),
            )
        })??;
        let advertised = crate::mcp::server::ChatMcpServer::advertised_tools();
        Self::in_process(advertised, Arc::new(chat_tools), config)
    }

    /// Build an in-process client from the advertised RMCP tool list of
    /// the canonical server and the shared canonical tools. Applies the
    /// exact catalog policy of the stdio path (youtube retain, local
    /// collisions, allowlist, required tools, 24k catalog budget) and
    /// the same per-call timeouts derived from `config`.
    pub fn in_process(
        mut advertised_tools: Vec<Tool>,
        chat_tools: Arc<crate::mcp::tools::ChatTools>,
        config: &Config,
    ) -> anyhow::Result<Self> {
        if !config.youtube_subtitles_enabled {
            advertised_tools.retain(|tool| tool.name != "youtube.get_subtitles");
        }
        reject_local_tool_collisions(&advertised_tools)?;
        let catalog = format_tool_catalog(&advertised_tools)?;
        ensure_required_ask_tools(&catalog)?;
        anyhow::ensure!(
            !catalog.tool_names.is_empty(),
            "chat DB MCP did not advertise an ASK-policy tool"
        );
        anyhow::ensure!(
            !catalog.tool_names.contains("youtube.get_subtitles")
                || chat_tools.youtube_subtitles.is_some(),
            "in-process youtube.get_subtitles advertised without a subtitles service"
        );
        Ok(Self {
            source: ToolSource::InProcess(chat_tools),
            tool_names: catalog.tool_names,
            genai_tools: catalog.genai_tools,
            wire_to_canonical: catalog.wire_to_canonical,
            timeout: Duration::from_secs(config.ask_db_mcp_timeout_sec),
            subtitle_timeout: Duration::from_secs(
                config
                    .youtube_subtitles_timeout_sec
                    .saturating_mul(config.youtube_subtitles_max_videos as u64)
                    .saturating_add(5),
            ),
        })
    }

    pub fn has_tool(&self, tool: &str) -> bool {
        self.tool_names.contains(tool)
    }

    pub fn tool_names(&self) -> impl Iterator<Item = &str> {
        self.tool_names.iter().map(String::as_str)
    }

    pub fn genai_tools(&self) -> &[GenAiTool] {
        &self.genai_tools
    }

    pub fn canonical_tool_name(&self, wire_name: &str) -> Option<&str> {
        self.wire_to_canonical.get(wire_name).map(String::as_str)
    }

    pub async fn shutdown(self) {
        match self.source {
            ToolSource::Stdio(mut service) => {
                if let Err(err) = service.close_with_timeout(self.timeout).await {
                    tracing::warn!(%err, "failed to close chat DB MCP client");
                }
            }
            ToolSource::InProcess(_) => {}
        }
    }

    pub async fn call(&self, tool: &str, arguments: Value) -> anyhow::Result<McpToolResult> {
        let started = Instant::now();
        let result = self.call_inner(tool, arguments).await;
        crate::features::health::observe("mcp_tools", result.is_ok(), started.elapsed());
        result
    }

    async fn call_inner(&self, tool: &str, arguments: Value) -> anyhow::Result<McpToolResult> {
        anyhow::ensure!(
            self.has_tool(tool),
            "ask agent requested an unavailable MCP tool"
        );
        let arguments = arguments
            .as_object()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("MCP tool arguments must be an object"))?;
        let call_timeout = if tool == "youtube.get_subtitles" {
            self.subtitle_timeout
        } else {
            self.timeout
        };
        match &self.source {
            ToolSource::Stdio(service) => {
                let request = CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments);
                let result = timeout(call_timeout, service.call_tool(request))
                    .await
                    .map_err(|_| {
                        AskFailureTag::wrap(
                            AskFailureKind::Timeout,
                            anyhow::anyhow!("chat DB MCP tool call timed out"),
                        )
                    })??;
                parse_tool_result(result)
            }
            ToolSource::InProcess(chat_tools) => {
                let result = timeout(
                    call_timeout,
                    chat_tools.call(tool, &Value::Object(arguments)),
                )
                .await
                .map_err(|_| {
                    AskFailureTag::wrap(
                        AskFailureKind::Timeout,
                        anyhow::anyhow!("chat DB MCP tool call timed out"),
                    )
                })?;
                match result {
                    Ok(value) => finish_value(value),
                    Err(error) => Err(anyhow::anyhow!("{}", error.message())),
                }
            }
        }
    }
}

/// Resolve and canonicalize the yt-dlp executable exactly as the stdio
/// child path did: absolute paths pass through, bare names are searched
/// on PATH, and the result must exist as a file.
fn resolve_youtube_command(config: &Config) -> anyhow::Result<std::path::PathBuf> {
    let executable = config
        .youtube_subtitles_command
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("YouTube subtitles command is not configured"))?;
    let path = if std::path::Path::new(executable).is_absolute() {
        std::path::PathBuf::from(executable)
    } else {
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
            .map(|directory| directory.join(executable))
            .find(|path| path.is_file())
            .ok_or_else(|| anyhow::anyhow!("YouTube subtitles command was not found on PATH"))?
    };
    Ok(path.canonicalize()?)
}

/// Semantic-search configuration for the in-process path, built from
/// `Config` exactly as the stdio child received it via injected env.
fn semantic_config(
    config: &Config,
) -> Option<crate::features::chat_read_api::types::SemanticSearchConfig> {
    config.chat_retrieval_embeddings_enabled.then(|| {
        crate::features::chat_read_api::types::SemanticSearchConfig {
            embedding_url: config.chat_retrieval_embedding_url.clone(),
            embedding_model: config.chat_retrieval_embedding_model.clone(),
            timeout_sec: config.chat_retrieval_embedding_timeout_sec,
            query_prefix: config.chat_retrieval_embedding_query_prefix.clone(),
        }
    })
}

/// YouTube subtitles configuration for the in-process path, mirroring
/// the values `configure_youtube_child` injected into the child env.
fn youtube_config(
    config: &Config,
) -> anyhow::Result<Option<crate::mcp::tools::youtube_subtitles::YoutubeSubtitlesConfig>> {
    if !config.youtube_subtitles_enabled {
        return Ok(None);
    }
    let languages = config.youtube_subtitles_languages.join(",");
    crate::mcp::tools::youtube_subtitles::validate_languages(&languages)?;
    Ok(Some(
        crate::mcp::tools::youtube_subtitles::YoutubeSubtitlesConfig {
            command: resolve_youtube_command(config)?
                .to_string_lossy()
                .into_owned(),
            languages,
            timeout: Duration::from_secs(config.youtube_subtitles_timeout_sec),
            max_chars: config.youtube_subtitles_max_chars,
            max_videos: config.youtube_subtitles_max_videos,
        },
    ))
}

fn configure_youtube_child(command: &mut Command, config: &Config) -> anyhow::Result<()> {
    use crate::mcp::tools::youtube_subtitles as yt;
    // Runtime feature gate авторитетнее случайно унаследованных MCP env.
    for name in [
        yt::ENABLED_ENV,
        yt::COMMAND_ENV,
        yt::LANGUAGES_ENV,
        yt::TIMEOUT_ENV,
        yt::MAX_CHARS_ENV,
        yt::MAX_VIDEOS_ENV,
    ] {
        command.env_remove(name);
    }
    command.env(
        yt::ENABLED_ENV,
        config.youtube_subtitles_enabled.to_string(),
    );
    if !config.youtube_subtitles_enabled {
        return Ok(());
    }
    let path = resolve_youtube_command(config)?;
    command
        .env(yt::COMMAND_ENV, path)
        .env(
            yt::LANGUAGES_ENV,
            config.youtube_subtitles_languages.join(","),
        )
        .env(
            yt::TIMEOUT_ENV,
            config.youtube_subtitles_timeout_sec.to_string(),
        )
        .env(
            yt::MAX_CHARS_ENV,
            config.youtube_subtitles_max_chars.to_string(),
        )
        .env(
            yt::MAX_VIDEOS_ENV,
            config.youtube_subtitles_max_videos.to_string(),
        );
    Ok(())
}

struct ToolCatalog {
    tool_names: HashSet<String>,
    genai_tools: Vec<GenAiTool>,
    wire_to_canonical: HashMap<String, String>,
}

fn ensure_required_ask_tools(catalog: &ToolCatalog) -> anyhow::Result<()> {
    for required in ["chat.search_messages", "chat.count_messages"] {
        anyhow::ensure!(
            catalog.tool_names.contains(required),
            "chat DB MCP is missing required ASK tool {required}"
        );
    }
    Ok(())
}

/// OpenAI-compatible function names do not accept the dotted MCP namespace.
/// Keep canonical names for policy/audit and use a reversible provider-safe wire name.
pub(crate) fn wire_tool_name(canonical_name: &str) -> String {
    canonical_name.replace('.', PROVIDER_TOOL_NAME_SEPARATOR)
}

fn reject_local_tool_collisions(tools: &[Tool]) -> anyhow::Result<()> {
    if let Some(tool) = tools
        .iter()
        .find(|tool| RESERVED_LOCAL_AGENT_TOOLS.contains(&tool.name.as_ref()))
    {
        anyhow::bail!(
            "chat DB MCP tool {:?} collides with a local ASK tool",
            tool.name
        );
    }
    Ok(())
}

fn format_tool_catalog(tools: &[Tool]) -> anyhow::Result<ToolCatalog> {
    let mut allowed_tools = tools
        .iter()
        .filter(|tool| ASK_MCP_TOOL_ALLOWLIST.contains(&tool.name.as_ref()))
        .collect::<Vec<_>>();
    allowed_tools.sort_unstable_by(|left, right| left.name.cmp(&right.name));

    let mut tool_names = HashSet::new();
    let mut genai_tools = Vec::new();
    let mut wire_to_canonical = HashMap::new();
    let mut rendered_chars = 0;
    for tool in allowed_tools {
        let entry = format_tool_catalog_entry(tool)?;
        if rendered_chars + entry.chars().count() > MAX_TOOL_CATALOG_CHARS {
            continue;
        }
        let canonical_name = tool.name.to_string();
        let wire_name = wire_tool_name(&canonical_name);
        if let Some(previous) = wire_to_canonical.insert(wire_name.clone(), canonical_name.clone())
        {
            anyhow::bail!(
                "MCP tools {:?} and {:?} collide after provider tool-name mapping",
                previous,
                canonical_name
            );
        }
        tool_names.insert(canonical_name);
        rendered_chars += entry.chars().count();
        let genai_tool = GenAiTool::new(wire_name)
            .with_description(
                tool.description
                    .as_deref()
                    .unwrap_or("описание отсутствует"),
            )
            .with_schema(Value::Object((*tool.input_schema).clone()));
        // MCP-схемы содержат optional-поля. Strict OpenAI-compatible tool schema
        // требует объявлять каждое поле обязательным, поэтому policy-проверка
        // остаётся локальной, а provider strict mode для MCP не включаем.
        genai_tools.push(genai_tool);
    }
    Ok(ToolCatalog {
        tool_names,
        genai_tools,
        wire_to_canonical,
    })
}

fn format_tool_catalog_entry(tool: &Tool) -> anyhow::Result<String> {
    let description = tool
        .description
        .as_deref()
        .unwrap_or("описание отсутствует");
    let input_schema = serde_json::to_string(&tool.input_schema)?;
    Ok(format!(
        "- {}: {description}\n  input_schema: {input_schema}\n",
        tool.name
    ))
}

fn parse_tool_result(result: rmcp::model::CallToolResult) -> anyhow::Result<McpToolResult> {
    anyhow::ensure!(
        result.is_error != Some(true),
        "chat DB MCP returned a tool-level error"
    );
    let value = if let Some(structured_content) = result.structured_content {
        structured_content
    } else {
        let content = result
            .content
            .iter()
            .filter_map(content_text)
            .collect::<Vec<_>>()
            .join("\n");
        anyhow::ensure!(!content.is_empty(), "chat DB MCP returned no text result");
        serde_json::from_str(&content).unwrap_or(Value::String(content))
    };
    finish_value(value)
}

fn finish_value(value: Value) -> anyhow::Result<McpToolResult> {
    Ok(McpToolResult {
        agent_preview: structured_preview(&value, MAX_TOOL_RESULT_CHARS)?,
        value,
    })
}

pub(crate) fn structured_preview(value: &Value, limit: usize) -> anyhow::Result<String> {
    let rendered = serde_json::to_string(value)?;
    if rendered.chars().count() <= limit {
        return Ok(rendered);
    }

    for (string_limit, collection_limit, depth_limit) in
        [(2_000, 32, 8), (800, 12, 5), (240, 4, 3), (80, 2, 2)]
    {
        let preview = truncate_value(value, string_limit, collection_limit, depth_limit, 0);
        let rendered = serde_json::to_string(&preview)?;
        if rendered.chars().count() <= limit {
            return Ok(rendered);
        }
    }

    Ok(
        json!({"_truncated": true, "summary": "результат MCP превышает лимит предпросмотра"})
            .to_string(),
    )
}

fn truncate_value(
    value: &Value,
    string_limit: usize,
    collection_limit: usize,
    depth_limit: usize,
    depth: usize,
) -> Value {
    if depth >= depth_limit {
        return json!({"_truncated": true});
    }
    match value {
        Value::String(value) => Value::String(truncate_string(value, string_limit)),
        Value::Array(items) => {
            let mut preview = items
                .iter()
                .take(collection_limit)
                .map(|item| {
                    truncate_value(item, string_limit, collection_limit, depth_limit, depth + 1)
                })
                .collect::<Vec<_>>();
            if items.len() > collection_limit {
                preview.push(json!({"_truncated_items": items.len() - collection_limit}));
            }
            Value::Array(preview)
        }
        Value::Object(items) => {
            let mut preview = serde_json::Map::new();
            for (key, item) in items.iter().take(collection_limit) {
                preview.insert(
                    truncate_string(key, string_limit),
                    truncate_value(item, string_limit, collection_limit, depth_limit, depth + 1),
                );
            }
            if items.len() > collection_limit {
                preview.insert(
                    "_truncated_fields".to_string(),
                    json!(items.len() - collection_limit),
                );
            }
            Value::Object(preview)
        }
        _ => value.clone(),
    }
}

fn truncate_string(value: &str, limit: usize) -> String {
    let mut chars = value.chars();
    let result = chars.by_ref().take(limit).collect::<String>();
    if chars.next().is_some() {
        format!("{result}…")
    } else {
        result
    }
}

fn content_text(content: &ContentBlock) -> Option<String> {
    match content {
        ContentBlock::Text(text) => Some(text.text.clone()),
        ContentBlock::Resource(resource) => Some(resource.get_text()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_truncates_json_structurally() {
        let preview =
            structured_preview(&json!({"messages": ["а".repeat(20_000)]}), 1_000).unwrap();
        let parsed: Value = serde_json::from_str(&preview).unwrap();
        assert!(parsed["messages"][0].as_str().unwrap().ends_with('…'));
        assert!(preview.chars().count() <= 1_000);
    }

    #[test]
    fn catalog_only_includes_policy_tools_as_whole_entries() {
        let tools = vec![
            Tool::new("chat.resolve_user", "schema", serde_json::Map::new()),
            Tool::new("db.select", "schema", serde_json::Map::new()),
        ];
        let catalog = format_tool_catalog(&tools).unwrap();
        assert!(catalog.tool_names.contains("chat.resolve_user"));
        assert!(!catalog.tool_names.contains("db.select"));
        assert_eq!(catalog.genai_tools.len(), 1);
        assert!(catalog.genai_tools[0].schema.is_some());
        assert_eq!(
            catalog.genai_tools[0].name.to_string(),
            "chat__resolve_user"
        );
        assert_eq!(catalog.genai_tools[0].strict, None);
        assert_eq!(
            catalog.wire_to_canonical.get("chat__resolve_user"),
            Some(&"chat.resolve_user".to_string())
        );
    }

    #[test]
    fn local_tool_collision_is_rejected() {
        let error = reject_local_tool_collisions(&[Tool::new(
            "web.search",
            "schema",
            serde_json::Map::new(),
        )])
        .unwrap_err()
        .to_string();
        assert!(error.contains("collides"));
    }

    fn lazy_chat_tools() -> std::sync::Arc<crate::mcp::tools::ChatTools> {
        use std::collections::BTreeMap;

        use crate::features::chat_read_api::{
            ChatReadApi,
            catalog::{CatalogColumn, CatalogScope, CatalogTable, PublicCatalog},
            types::ChatReadScope,
        };
        let catalog = PublicCatalog {
            version: 1,
            source_schema: "public".into(),
            public_schema: "mcp_public".into(),
            scope: CatalogScope {
                instance_id: Some("nedonews".into()),
                discussion_chat_id: -1001932061163,
                source_channel_id: Some(-1001575496091),
            },
            runtime_scope: Some(
                ChatReadScope::new("nedonews", -1001932061163, Some(-1001575496091)).unwrap(),
            ),
            tables: BTreeMap::from([(
                "telegram_messages".into(),
                CatalogTable {
                    description: "Public chat messages".into(),
                    primary_key: vec!["chat_id".into(), "message_id".into()],
                    approximate_rows: Some(1),
                    columns: BTreeMap::from([(
                        "message_id".into(),
                        CatalogColumn {
                            pg_type: "integer".into(),
                            nullable: false,
                        },
                    )]),
                },
            )]),
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@localhost/unused")
            .unwrap();
        let api = ChatReadApi::new(
            pool,
            ChatReadScope {
                instance_id: "nedonews".into(),
                discussion_chat_id: -1001932061163,
                source_channel_id: Some(-1001575496091),
            },
            catalog,
        )
        .unwrap();
        std::sync::Arc::new(crate::mcp::tools::ChatTools::new(std::sync::Arc::new(api)))
    }

    #[tokio::test]
    async fn in_process_client_applies_the_stdio_catalog_policy() {
        let mut config = crate::config::test_config();
        config.youtube_subtitles_enabled = false;
        let tools = vec![
            Tool::new("chat.search_messages", "search", serde_json::Map::new()),
            Tool::new("chat.count_messages", "count", serde_json::Map::new()),
            Tool::new("db.select", "select", serde_json::Map::new()),
            Tool::new("youtube.get_subtitles", "subs", serde_json::Map::new()),
        ];
        let client = McpClient::in_process(tools, lazy_chat_tools(), &config).unwrap();
        assert!(client.has_tool("chat.search_messages"));
        assert!(client.has_tool("chat.count_messages"));
        assert!(!client.has_tool("db.select"));
        assert!(!client.has_tool("youtube.get_subtitles"));
        assert_eq!(
            client.canonical_tool_name("chat__search_messages"),
            Some("chat.search_messages")
        );
        assert!(
            client
                .genai_tools()
                .iter()
                .any(|tool| tool.name.to_string() == "chat__count_messages")
        );
    }

    #[tokio::test]
    async fn in_process_call_validates_before_database_and_rejects_unavailable_tools() {
        let config = crate::config::test_config();
        let tools = vec![
            Tool::new("chat.search_messages", "search", serde_json::Map::new()),
            Tool::new("chat.count_messages", "count", serde_json::Map::new()),
        ];
        let client = McpClient::in_process(tools, lazy_chat_tools(), &config).unwrap();
        let unavailable = client
            .call("db.select", json!({}))
            .await
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(
            unavailable.contains("unavailable MCP tool"),
            "{unavailable}"
        );
        // Missing required fields fail deserialization before any database
        // access (the pool is lazy and unreachable in this test).
        let invalid = client
            .call("chat.search_messages", json!({}))
            .await
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(invalid.contains("invalid arguments"), "{invalid}");
    }

    #[test]
    fn semantic_config_mirrors_stdio_child_injection() {
        let mut config = crate::config::test_config();
        config.chat_retrieval_embeddings_enabled = false;
        assert!(semantic_config(&config).is_none());

        config.chat_retrieval_embeddings_enabled = true;
        config.chat_retrieval_embedding_url = "http://localhost:9/embed".to_string();
        config.chat_retrieval_embedding_model = "test-model".to_string();
        config.chat_retrieval_embedding_timeout_sec = 7;
        config.chat_retrieval_embedding_query_prefix = "query: ".to_string();
        let semantic = semantic_config(&config).expect("enabled semantic config");
        assert_eq!(semantic.embedding_url, "http://localhost:9/embed");
        assert_eq!(semantic.embedding_model, "test-model");
        assert_eq!(semantic.timeout_sec, 7);
        assert_eq!(semantic.query_prefix, "query: ");
    }

    #[test]
    fn youtube_config_mirrors_stdio_child_injection() {
        let mut config = crate::config::test_config();
        config.youtube_subtitles_enabled = false;
        assert!(youtube_config(&config).unwrap().is_none());

        config.youtube_subtitles_enabled = true;
        // The test binary itself is an existing absolute executable path.
        config.youtube_subtitles_command = Some(
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        config.youtube_subtitles_languages = vec!["ru".to_string(), "en".to_string()];
        config.youtube_subtitles_timeout_sec = 42;
        config.youtube_subtitles_max_chars = 1234;
        config.youtube_subtitles_max_videos = 3;
        let resolved = youtube_config(&config)
            .unwrap()
            .expect("enabled youtube config");
        assert!(std::path::Path::new(&resolved.command).is_absolute());
        assert_eq!(resolved.languages, "ru,en");
        assert_eq!(resolved.timeout, Duration::from_secs(42));
        assert_eq!(resolved.max_chars, 1234);
        assert_eq!(resolved.max_videos, 3);
    }

    #[test]
    fn ask_catalog_requires_search_and_count_tools() {
        let catalog = format_tool_catalog(&[Tool::new(
            "chat.search_messages",
            "schema",
            serde_json::Map::new(),
        )])
        .unwrap();
        let error = ensure_required_ask_tools(&catalog).unwrap_err().to_string();
        assert!(error.contains("chat.count_messages"));
    }
}
