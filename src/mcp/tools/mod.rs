//! Canonical MCP tool implementations, transport-neutral.
//!
//! Tool functions in this module tree return [`ToolError`]; the RMCP
//! server adapter (`crate::mcp::server`) maps it to `rmcp::ErrorData`
//! with identical codes/messages, and in-process callers (the Ask agent)
//! call [`ChatTools::call`] directly without any transport. Media
//! content assembly (`chat.get_media`) intentionally stays transport
//! level in [`media`] and is excluded from the in-process dispatch.

pub mod catalog;
pub mod chat;
pub mod db;
pub mod media;
pub mod semantic;
pub mod youtube_subtitles;

use std::sync::Arc;

use rmcp::ErrorData;
use serde_json::Value;

use crate::features::chat_read_api::{ChatReadApi, query};

use self::youtube_subtitles::YoutubeSubtitlesService;

/// Transport-neutral tool error. Messages are the exact strings the RMCP
/// adapter historically produced via `invalid_params`/`internal_error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    InvalidParams(String),
    Internal(String),
}

impl ToolError {
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::InvalidParams(message.into())
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    pub fn code(&self) -> rmcp::model::ErrorCode {
        match self {
            Self::InvalidParams(_) => rmcp::model::ErrorCode::INVALID_PARAMS,
            Self::Internal(_) => rmcp::model::ErrorCode::INTERNAL_ERROR,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::InvalidParams(message) | Self::Internal(message) => message,
        }
    }

    /// Map to the RMCP wire error with the historical code/message pair.
    pub fn to_error_data(self) -> ErrorData {
        match self {
            Self::InvalidParams(message) => ErrorData::invalid_params(message, None),
            Self::Internal(message) => ErrorData::internal_error(message, None),
        }
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ToolError {}

/// Legacy RMCP-typed helpers: used only by the transport-level media
/// assembly in [`media`], which returns `CallToolResult`/`ErrorData`.
pub(crate) fn invalid_arguments(message: impl Into<String>) -> ErrorData {
    ErrorData::invalid_params(message.into(), None)
}

/// Legacy RMCP-typed helpers: used only by the transport-level media
/// assembly in [`media`], which returns `CallToolResult`/`ErrorData`.
pub(crate) fn read_error(message: &'static str) -> ErrorData {
    ErrorData::internal_error(message, None)
}

pub(crate) fn invalid_params(message: impl Into<String>) -> ToolError {
    ToolError::InvalidParams(message.into())
}

pub(crate) fn internal_error(message: impl Into<String>) -> ToolError {
    ToolError::Internal(message.into())
}

pub type ToolResult<T> = Result<T, ToolError>;

/// Tool names dispatchable in-process: every server tool except
/// `chat.get_media`, whose result is transport content assembly.
/// Pinned against the RMCP tool list by test in `crate::mcp::server`.
pub const CHAT_TOOL_NAMES: &[&str] = &[
    "ask.list_runs",
    "chat.count_messages",
    "chat.count_word_occurrences",
    "chat.get_message",
    "chat.get_message_context",
    "chat.get_recent_messages",
    "chat.get_reply_thread",
    "chat.get_user_interactions",
    "chat.get_user_profile",
    "chat.resolve_user",
    "chat.search_messages",
    "chat.search_messages_batch",
    "db.aggregate",
    "db.count",
    "db.describe_table",
    "db.fetch_row",
    "db.list_tables",
    "db.read_text",
    "db.search_text",
    "db.select",
    "llm.list_generations",
    "memory.list_notes",
    "moderation.list_spammers",
    "notes.list_chat",
    "notes.list_user",
    "search.list_runs",
    "voice.list_transcripts",
    "youtube.get_subtitles",
];

fn deserialize<T: serde::de::DeserializeOwned>(arguments: &Value) -> ToolResult<T> {
    serde_json::from_value(arguments.clone())
        .map_err(|error| ToolError::InvalidParams(format!("invalid arguments: {error}")))
}

fn serialize<T: serde::Serialize>(output: T) -> ToolResult<Value> {
    serde_json::to_value(output)
        .map_err(|_| ToolError::Internal("tool result serialization failed".to_owned()))
}

/// Canonical scoped tools over the reviewed read model. Holds no pool of
/// its own beyond the read-model's. The RMCP server delegates to the same
/// free functions (and, for the view-list tools, to `call` below); the
/// name set of this dispatch is pinned against the server tool list by
/// test, so the two surfaces cannot drift apart silently.
#[derive(Clone)]
pub struct ChatTools {
    pub api: Arc<ChatReadApi>,
    pub youtube_subtitles: Option<Arc<YoutubeSubtitlesService>>,
    pub telegram_media: Option<media::TelegramMediaConfig>,
}

impl ChatTools {
    pub fn new(api: Arc<ChatReadApi>) -> Self {
        Self {
            api,
            youtube_subtitles: None,
            telegram_media: None,
        }
    }

    pub fn with_youtube_subtitles(
        mut self,
        config: Option<youtube_subtitles::YoutubeSubtitlesConfig>,
    ) -> Self {
        self.youtube_subtitles =
            config.map(|config| Arc::new(YoutubeSubtitlesService::new(config)));
        self
    }

    pub fn with_telegram_media(mut self, config: Option<media::TelegramMediaConfig>) -> Self {
        self.telegram_media = config;
        self
    }

    /// Call a canonical tool by its MCP name with a JSON arguments object.
    /// Returns the same structured value the RMCP adapter would wrap.
    pub async fn call(&self, name: &str, arguments: &Value) -> ToolResult<Value> {
        // Scope gate (defense in depth): construction already enforced
        // catalog==scope, but every in-process call re-decides fail-closed
        // so a future constructor bypass cannot widen the surface.
        let decision = crate::features::permissions::decide(
            crate::features::permissions::AuthenticatedSubject::McpAnonymous {
                surface: crate::features::permissions::McpSurface::InProcessAsk,
            },
            crate::features::permissions::Action::McpReadTool,
            &crate::features::permissions::Resource::McpReadModel,
            &crate::features::permissions::Scope::DiscussionChat {
                chat_id: self.api.scope().discussion_chat_id,
            },
            &crate::features::permissions::PolicyFacts {
                mcp_scope_matches: self.api.scope_matches_catalog(),
                ..crate::features::permissions::PolicyFacts::default()
            },
        );
        if !decision.is_allow() {
            return Err(ToolError::Internal("mcp scope mismatch".to_owned()));
        }
        match name {
            "db.list_tables" => {
                let _input: catalog::ListTablesInput = deserialize(arguments)?;
                serialize(catalog::list_tables(&self.api))
            }
            "db.describe_table" => {
                serialize(catalog::describe_table(&self.api, deserialize(arguments)?)?)
            }
            "db.select" => db::select(&self.api, deserialize(arguments)?).await,
            "db.read_text" => db::read_text(&self.api, deserialize(arguments)?).await,
            "db.fetch_row" => db::fetch_row(&self.api, deserialize(arguments)?).await,
            "db.count" => db::count(&self.api, deserialize(arguments)?).await,
            "db.aggregate" => db::aggregate(&self.api, deserialize(arguments)?).await,
            "db.search_text" => db::search_text(&self.api, deserialize(arguments)?).await,
            "chat.search_messages" => {
                chat::search_messages(&self.api, deserialize(arguments)?).await
            }
            "chat.count_messages" => chat::count_messages(&self.api, deserialize(arguments)?).await,
            "chat.count_word_occurrences" => {
                chat::count_word_occurrences(&self.api, deserialize(arguments)?).await
            }
            "chat.search_messages_batch" => {
                chat::search_messages_batch(&self.api, deserialize(arguments)?).await
            }
            "chat.get_recent_messages" => {
                chat::recent_messages(&self.api, deserialize(arguments)?).await
            }
            "chat.get_message" => chat::get_message(&self.api, deserialize(arguments)?).await,
            "chat.get_message_context" => {
                chat::message_context(&self.api, deserialize(arguments)?).await
            }
            "chat.get_reply_thread" => chat::reply_thread(&self.api, deserialize(arguments)?).await,
            "chat.get_user_interactions" => {
                chat::user_interactions(&self.api, deserialize(arguments)?).await
            }
            "chat.get_user_profile" => chat::user_profile(&self.api, deserialize(arguments)?).await,
            "chat.resolve_user" => semantic::resolve_user(&self.api, deserialize(arguments)?).await,
            "notes.list_chat" => {
                semantic::list_chat_notes(&self.api, deserialize(arguments)?).await
            }
            "notes.list_user" => {
                semantic::list_user_notes(&self.api, deserialize(arguments)?).await
            }
            "moderation.list_spammers" => {
                let _input: semantic::EmptyInput = deserialize(arguments)?;
                semantic::list_view(
                    &self.api,
                    "telegram_chat_users",
                    "spam_score",
                    vec![query::Filter {
                        column: "is_spammer".into(),
                        op: query::FilterOp::Eq,
                        value: Some(Value::Bool(true)),
                        values: vec![],
                        case_sensitive: false,
                    }],
                )
                .await
            }
            "ask.list_runs" => {
                let _input: semantic::EmptyInput = deserialize(arguments)?;
                semantic::list_view(&self.api, "ask_runs", "created_at", vec![]).await
            }
            "voice.list_transcripts" => {
                semantic::list_content(
                    &self.api,
                    "voice_transcription_jobs",
                    "raw_transcript",
                    deserialize(arguments)?,
                )
                .await
            }
            "memory.list_notes" => {
                semantic::list_content(
                    &self.api,
                    "post_history_entries",
                    "summary",
                    deserialize(arguments)?,
                )
                .await
            }
            "search.list_runs" => {
                let _input: semantic::EmptyInput = deserialize(arguments)?;
                semantic::list_view(&self.api, "search_runs", "created_at", vec![]).await
            }
            "llm.list_generations" => {
                let _input: semantic::EmptyInput = deserialize(arguments)?;
                semantic::list_view(&self.api, "llm_generations", "created_at", vec![]).await
            }
            "youtube.get_subtitles" => {
                let output = youtube_subtitles::get_subtitles(
                    self.youtube_subtitles.as_deref(),
                    deserialize(arguments)?,
                )
                .await?;
                serialize(output)
            }
            "chat.get_media" => Err(ToolError::InvalidParams(
                "chat.get_media is transport-only and not available in-process".to_owned(),
            )),
            other => Err(ToolError::InvalidParams(format!("unknown tool: {other}"))),
        }
    }
}
