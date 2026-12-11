//! Shared safe construction for RMCP chat read-model transports.

use std::{
    env,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Context, bail};
use sqlx::{PgPool, postgres::PgConnectOptions, postgres::PgPoolOptions};

use crate::{
    features::chat_read_api::{
        ChatReadApi,
        catalog::PublicCatalog,
        types::{
            CHAT_EMBEDDING_MODEL_ENV, CHAT_EMBEDDING_QUERY_PREFIX_ENV, CHAT_EMBEDDING_TIMEOUT_ENV,
            CHAT_EMBEDDING_URL_ENV, ChatReadScope, SemanticSearchConfig,
        },
    },
    mcp::server::ChatMcpServer,
    mcp::tools::{
        ChatTools, media::TelegramMediaConfig, youtube_subtitles::YoutubeSubtitlesConfig,
    },
};

pub const DATABASE_URL_ENV: &str = "ASK_DATABASE_URL";
pub const MANIFEST_PATH_ENV: &str = "MCP_MANIFEST";
pub const INSTANCE_ID_ENV: &str = "MCP_INSTANCE_ID";
pub const DISCUSSION_CHAT_ID_ENV: &str = "MCP_DISCUSSION_CHAT_ID";
pub const SOURCE_CHANNEL_ID_ENV: &str = "MCP_SOURCE_CHANNEL_ID";
static NEXT_READONLY_POOL_ID: AtomicUsize = AtomicUsize::new(1);

/// Required runtime configuration for the standalone RMCP stdio server.
pub struct RmcpStdioConfig {
    database_url: String,
    manifest_path: String,
    scope: ChatReadScope,
    semantic_search: Option<SemanticSearchConfig>,
    youtube_subtitles: Option<YoutubeSubtitlesConfig>,
    telegram_media: Option<TelegramMediaConfig>,
}

impl RmcpStdioConfig {
    /// Reads every child-process setting explicitly; this binary never loads `.env`.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::new(
            required_env(DATABASE_URL_ENV)?,
            required_env(MANIFEST_PATH_ENV)?,
            scope_from_env()?,
        )
    }

    /// Creates shared RMCP bootstrap settings after validating both required values.
    pub fn new(
        database_url: String,
        manifest_path: String,
        scope: ChatReadScope,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            database_url: required_value(DATABASE_URL_ENV, database_url)?,
            manifest_path: required_value(MANIFEST_PATH_ENV, manifest_path)?,
            scope,
            semantic_search: semantic_search_from_env()?,
            youtube_subtitles: YoutubeSubtitlesConfig::from_env()?,
            telegram_media: TelegramMediaConfig::from_env()?,
        })
    }
}

fn scope_from_env() -> anyhow::Result<ChatReadScope> {
    let instance_id = required_env(INSTANCE_ID_ENV)?;
    let discussion_chat_id = required_env(DISCUSSION_CHAT_ID_ENV)?
        .parse::<i64>()
        .with_context(|| format!("{DISCUSSION_CHAT_ID_ENV} must be an integer"))?;
    let source_channel_id = env::var(SOURCE_CHANNEL_ID_ENV)
        .ok()
        .map(|value| {
            value.parse::<i64>().with_context(|| {
                format!("{SOURCE_CHANNEL_ID_ENV} must be an integer when provided")
            })
        })
        .transpose()?;
    ChatReadScope::new(instance_id, discussion_chat_id, source_channel_id)
}

fn required_env(name: &str) -> anyhow::Result<String> {
    let value = env::var(name).with_context(|| format!("{name} is required"))?;
    required_value(name, value)
}

fn required_value(name: &str, value: String) -> anyhow::Result<String> {
    if value.trim().is_empty() {
        bail!("{name} must not be empty");
    }
    Ok(value)
}

fn semantic_search_from_env() -> anyhow::Result<Option<SemanticSearchConfig>> {
    let embedding_url = env::var(CHAT_EMBEDDING_URL_ENV).ok();
    let embedding_model = env::var(CHAT_EMBEDDING_MODEL_ENV).ok();
    let timeout = env::var(CHAT_EMBEDDING_TIMEOUT_ENV).ok();
    let query_prefix = env::var(CHAT_EMBEDDING_QUERY_PREFIX_ENV).ok();
    if embedding_url.is_none()
        && embedding_model.is_none()
        && timeout.is_none()
        && query_prefix.is_none()
    {
        return Ok(None);
    }

    let embedding_url = required_value(
        CHAT_EMBEDDING_URL_ENV,
        embedding_url.ok_or_else(|| anyhow::anyhow!("{CHAT_EMBEDDING_URL_ENV} is required"))?,
    )?;
    let parsed_url = reqwest::Url::parse(&embedding_url)
        .with_context(|| format!("{CHAT_EMBEDDING_URL_ENV} must be a valid URL"))?;
    anyhow::ensure!(
        matches!(parsed_url.scheme(), "http" | "https"),
        "{CHAT_EMBEDDING_URL_ENV} must use http or https"
    );
    let embedding_model = required_value(
        CHAT_EMBEDDING_MODEL_ENV,
        embedding_model.ok_or_else(|| anyhow::anyhow!("{CHAT_EMBEDDING_MODEL_ENV} is required"))?,
    )?;
    let timeout_sec = timeout
        .ok_or_else(|| anyhow::anyhow!("{CHAT_EMBEDDING_TIMEOUT_ENV} is required"))?
        .parse::<u64>()
        .with_context(|| format!("{CHAT_EMBEDDING_TIMEOUT_ENV} must be an integer"))?;
    anyhow::ensure!(
        timeout_sec > 0,
        "{CHAT_EMBEDDING_TIMEOUT_ENV} must be greater than zero"
    );
    let query_prefix = required_value(
        CHAT_EMBEDDING_QUERY_PREFIX_ENV,
        query_prefix
            .ok_or_else(|| anyhow::anyhow!("{CHAT_EMBEDDING_QUERY_PREFIX_ENV} is required"))?,
    )?;

    Ok(Some(SemanticSearchConfig {
        embedding_url,
        embedding_model,
        timeout_sec,
        query_prefix,
    }))
}

/// Builds a pool that rejects writes even when a tool implementation regresses.
pub async fn build_readonly_pool(database_url: &str) -> anyhow::Result<PgPool> {
    let pool_id = NEXT_READONLY_POOL_ID.fetch_add(1, Ordering::Relaxed);
    let connect_options = PgConnectOptions::from_str(database_url)
        .context("MCP database URL is invalid")?
        .application_name(&format!(
            "nedobot-mcp-readonly-{}-{pool_id}",
            std::process::id()
        ));
    PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::query("set default_transaction_read_only = on")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("set statement_timeout = '5s'")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("set lock_timeout = '1s'")
                    .execute(&mut *connection)
                    .await?;
                sqlx::query("set idle_in_transaction_session_timeout = '5s'")
                    .execute(&mut *connection)
                    .await?;
                Ok(())
            })
        })
        .connect_with(connect_options)
        .await
        .context("MCP database connection failed")
}

/// Builds canonical chat tools over a read-only pool and validates the
/// reviewed catalog/scope before exposing any tool. Shared by the stdio
/// and HTTP transports and by in-process Ask calls; the database URL is
/// the only credential material and always goes through
/// `build_readonly_pool`.
pub async fn build_chat_tools(
    database_url: &str,
    manifest_path: &str,
    scope: ChatReadScope,
    semantic_search: Option<SemanticSearchConfig>,
    youtube_subtitles: Option<YoutubeSubtitlesConfig>,
    telegram_media: Option<TelegramMediaConfig>,
) -> anyhow::Result<ChatTools> {
    let catalog = PublicCatalog::load(manifest_path, &scope)?;
    let pool = build_readonly_pool(database_url).await?;
    let api = ChatReadApi::new_with_semantic_search(pool, scope, catalog, semantic_search)?;
    api.validate().await?;
    Ok(ChatTools::new(Arc::new(api))
        .with_youtube_subtitles(youtube_subtitles)
        .with_telegram_media(telegram_media))
}

/// Loads and validates the reviewed catalog before exposing any MCP tool.
pub async fn build_chat_mcp_server(config: RmcpStdioConfig) -> anyhow::Result<ChatMcpServer> {
    let tools = build_chat_tools(
        &config.database_url,
        &config.manifest_path,
        config.scope,
        config.semantic_search,
        config.youtube_subtitles,
        config.telegram_media,
    )
    .await?;
    Ok(ChatMcpServer::from_chat_tools(tools))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_value_rejects_blank_value() {
        let error = required_value(MANIFEST_PATH_ENV, " \t".into())
            .expect_err("blank required variable must fail");
        assert_eq!(
            error.to_string(),
            format!("{MANIFEST_PATH_ENV} must not be empty")
        );
    }
}
