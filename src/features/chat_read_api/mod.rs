//! Transport-neutral, reviewed read-model for the NedoNews public chat.

use anyhow::{Context, bail};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeMap;
use tokio::sync::Mutex;

pub mod catalog;
pub mod policy;
pub mod query;
pub mod semantic;
pub mod service;
pub mod types;

use catalog::PublicCatalog;
use types::{
    ChatInteraction, ChatMediaAttachment, ChatMediaPage, ChatMessage, ChatReadScope,
    ChatUserProfile, MessageSearchPage, MessageSearchRequest, RecentMessagesRequest,
    SemanticSearchConfig,
};

/// One scoped read-model shared by every MCP transport.
pub struct ChatReadApi {
    pool: PgPool,
    scope: ChatReadScope,
    catalog: PublicCatalog,
    semantic_search: Option<SemanticSearchConfig>,
    scope_lease: Mutex<Option<PgConnection>>,
}

impl ChatReadApi {
    pub fn new(pool: PgPool, scope: ChatReadScope, catalog: PublicCatalog) -> anyhow::Result<Self> {
        Self::new_with_semantic_search(pool, scope, catalog, None)
    }

    pub fn new_with_semantic_search(
        pool: PgPool,
        scope: ChatReadScope,
        catalog: PublicCatalog,
        semantic_search: Option<SemanticSearchConfig>,
    ) -> anyhow::Result<Self> {
        if catalog.scope() != scope {
            bail!("chat read scope does not match reviewed public catalog");
        }
        Ok(Self {
            pool,
            scope,
            catalog,
            semantic_search,
            scope_lease: Mutex::new(None),
        })
    }

    pub async fn validate(&self) -> anyhow::Result<()> {
        let mut lease = self.scope_lease.lock().await;
        if lease.is_none() {
            let mut connection = self.pool.acquire().await?;
            let lease_application_name = format!("nedobot-mcp-scope-lease-{}", std::process::id());
            sqlx::query("select set_config('application_name', $1, false)")
                .bind(lease_application_name)
                .execute(&mut *connection)
                .await
                .context("cannot label MCP scope lease connection")?;
            sqlx::query("select pg_advisory_lock_shared($1)")
                .bind(types::MCP_INSTANCE_SCOPE_LOCK_KEY)
                .execute(&mut *connection)
                .await
                .context("cannot acquire MCP database scope lease")?;
            *lease = Some(connection.detach());
        }
        self.catalog.validate_instance_scope(&self.pool).await?;
        self.catalog.validate_views(&self.pool).await
    }

    /// Whether the reviewed catalog scope still equals this API's
    /// runtime scope. Construction already enforces it; the call-time
    /// recheck in the permission policy is defense in depth against
    /// future constructors that bypass `new_with_semantic_search`.
    pub fn scope_matches_catalog(&self) -> bool {
        self.catalog.scope() == self.scope
    }

    pub fn scope(&self) -> ChatReadScope {
        self.scope.clone()
    }

    pub fn catalog(&self) -> &PublicCatalog {
        &self.catalog
    }

    /// Lists only views reviewed in the public MCP manifest.
    pub fn list_public_tables(&self) -> Vec<serde_json::Value> {
        self.catalog.list_tables()
    }

    /// Describes one reviewed public view, if it is in the manifest.
    pub fn describe_public_table(&self, table: &str) -> Option<serde_json::Value> {
        self.catalog.describe_table(table)
    }

    pub async fn search_messages(
        &self,
        request: &MessageSearchRequest,
    ) -> anyhow::Result<MessageSearchPage> {
        let mut page = service::search_messages_with_semantic(
            &self.pool,
            self.scope.discussion_chat_id,
            request,
            self.semantic_search.as_ref(),
        )
        .await?;
        self.enrich_messages(&mut page.messages).await?;
        Ok(page)
    }

    pub async fn count_messages(&self, request: &MessageSearchRequest) -> anyhow::Result<i64> {
        service::count_messages(&self.pool, self.scope.discussion_chat_id, request).await
    }

    pub async fn count_word_occurrences(
        &self,
        request: &MessageSearchRequest,
    ) -> anyhow::Result<(i64, i64)> {
        service::count_word_occurrences(&self.pool, self.scope.discussion_chat_id, request).await
    }

    /// Retrieves only the attachment metadata needed to deliver supported media.
    pub async fn message_media(&self, message_id: i32) -> anyhow::Result<Vec<ChatMediaAttachment>> {
        service::message_media(&self.pool, self.scope.discussion_chat_id, message_id).await
    }

    /// Retrieves a bounded page of attachment metadata for one public message/album.
    pub async fn message_media_page(
        &self,
        message_id: i32,
        offset: i64,
        limit: i64,
    ) -> anyhow::Result<ChatMediaPage> {
        service::message_media_page(
            &self.pool,
            self.scope.discussion_chat_id,
            message_id,
            offset,
            limit,
        )
        .await
    }

    pub async fn recent_messages(
        &self,
        request: &RecentMessagesRequest,
    ) -> anyhow::Result<Vec<ChatMessage>> {
        let mut messages =
            service::recent_messages(&self.pool, self.scope.discussion_chat_id, request).await?;
        self.enrich_messages(&mut messages).await?;
        Ok(messages)
    }

    pub async fn message_context(
        &self,
        message_id: i32,
        before: i64,
        after: i64,
    ) -> anyhow::Result<Vec<ChatMessage>> {
        let mut messages = service::message_context(
            &self.pool,
            self.scope.discussion_chat_id,
            message_id,
            before,
            after,
        )
        .await?;
        self.enrich_messages(&mut messages).await?;
        Ok(messages)
    }

    /// Returns an explicitly sanitized, paged RichMessage block tree.
    pub async fn rich_message_projection(
        &self,
        message_id: i32,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        Ok(self
            .rich_message_projections(&[message_id], offset, limit)
            .await?
            .remove(&message_id))
    }

    pub async fn reply_thread(&self, message_id: i32) -> anyhow::Result<Vec<ChatMessage>> {
        let mut messages =
            service::reply_thread(&self.pool, self.scope.discussion_chat_id, message_id).await?;
        self.enrich_messages(&mut messages).await?;
        Ok(messages)
    }

    pub async fn user_interactions(
        &self,
        first_user_id: i64,
        second_user_id: i64,
        limit: i64,
    ) -> anyhow::Result<Vec<ChatInteraction>> {
        let mut interactions = service::user_interactions(
            &self.pool,
            self.scope.discussion_chat_id,
            first_user_id,
            second_user_id,
            limit,
        )
        .await?;
        let mut ids = Vec::with_capacity(interactions.len().saturating_mul(2));
        for interaction in &interactions {
            ids.push(interaction.message.message_id);
            if let Some(replied_to) = &interaction.replied_to {
                ids.push(replied_to.message_id);
            }
        }
        let projections = self
            .rich_message_projections(
                &ids,
                0,
                crate::telegram::rich_content::PUBLIC_RICH_PAGE_MAX_BLOCKS,
            )
            .await?;
        for interaction in &mut interactions {
            interaction.message.rich_message =
                projections.get(&interaction.message.message_id).cloned();
            if let Some(replied_to) = &mut interaction.replied_to {
                replied_to.rich_message = projections.get(&replied_to.message_id).cloned();
            }
        }
        Ok(interactions)
    }

    async fn enrich_messages(&self, messages: &mut [ChatMessage]) -> anyhow::Result<()> {
        let ids = messages
            .iter()
            .map(|message| message.message_id)
            .collect::<Vec<_>>();
        let projections = self
            .rich_message_projections(
                &ids,
                0,
                crate::telegram::rich_content::PUBLIC_RICH_PAGE_MAX_BLOCKS,
            )
            .await?;
        for message in messages {
            message.rich_message = projections.get(&message.message_id).cloned();
        }
        Ok(())
    }

    async fn rich_message_projections(
        &self,
        message_ids: &[i32],
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<BTreeMap<i32, serde_json::Value>> {
        let mut message_ids = message_ids.to_vec();
        message_ids.sort_unstable();
        message_ids.dedup();
        if message_ids.is_empty() {
            return Ok(BTreeMap::new());
        }

        let rows = sqlx::query_as::<_, (i32, serde_json::Value)>(
            "select message_id, rich_message from mcp_private.telegram_rich_messages where chat_id = $1 and message_id = any($2)",
        )
        .bind(self.scope.discussion_chat_id)
        .bind(&message_ids)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(message_id, raw)| {
                let rich: teloxide::types::RichMessage = serde_json::from_value(raw)
                    .context("stored RichMessage does not match the pinned Telegram schema")?;
                Ok((
                    message_id,
                    crate::telegram::rich_content::public_projection(&rich, offset, limit),
                ))
            })
            .collect()
    }

    pub async fn user_profile(
        &self,
        telegram_user_id: i64,
    ) -> anyhow::Result<Option<ChatUserProfile>> {
        service::user_profile(&self.pool, self.scope.discussion_chat_id, telegram_user_id).await
    }

    pub async fn resolve_users(
        &self,
        telegram_user_id: Option<i64>,
        query: Option<&str>,
    ) -> anyhow::Result<Vec<semantic::ResolvedUser>> {
        semantic::resolve_users(
            &self.pool,
            self.scope.discussion_chat_id,
            telegram_user_id,
            query,
        )
        .await
    }

    pub async fn chat_notes(&self, limit: i64, offset: i64) -> anyhow::Result<semantic::NotePage> {
        semantic::chat_notes(&self.pool, self.scope.discussion_chat_id, limit, offset).await
    }

    pub async fn user_notes(
        &self,
        telegram_user_id: i64,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<semantic::NotePage> {
        semantic::user_notes(
            &self.pool,
            self.scope.discussion_chat_id,
            telegram_user_id,
            limit,
            offset,
        )
        .await
    }

    pub async fn select_public(
        &self,
        request: query::SelectRequest,
    ) -> anyhow::Result<query::Page> {
        query::select(&self.pool, &self.catalog, request).await
    }

    pub async fn read_public_text(
        &self,
        request: query::TextReadRequest,
    ) -> anyhow::Result<serde_json::Value> {
        query::read_text(&self.pool, &self.catalog, request).await
    }

    pub async fn count_public(
        &self,
        table: String,
        filters: Vec<query::Filter>,
    ) -> anyhow::Result<i64> {
        query::count(&self.pool, &self.catalog, table, filters).await
    }

    pub async fn aggregate_public(
        &self,
        request: query::AggregateRequest,
    ) -> anyhow::Result<Vec<serde_json::Value>> {
        query::aggregate(&self.pool, &self.catalog, request).await
    }
}
