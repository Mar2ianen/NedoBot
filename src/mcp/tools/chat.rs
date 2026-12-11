//! Typed semantic chat tools backed by `ChatReadApi`.

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use sqlx::types::chrono::{DateTime, Utc};

use crate::features::chat_read_api::{
    ChatReadApi,
    service::{MAX_RESULT_LIMIT, MAX_SEARCH_OFFSET},
    types::{MessageMatch, MessageSearchRequest, MessageSort, RecentMessagesRequest},
};

use super::{internal_error, invalid_params};

const DEFAULT_SEARCH_LIMIT: i64 = 10;
const DEFAULT_RECENT_LIMIT: i64 = 20;
const DEFAULT_CONTEXT_WINDOW: i64 = 3;
const MAX_BATCH_QUERIES: usize = 6;
const MAX_BATCH_LIMIT: i64 = 5;
const MAX_RICH_MESSAGE_LIMIT: i64 =
    crate::telegram::rich_content::PUBLIC_RICH_PAGE_MAX_BLOCKS as i64;

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    Hybrid,
    FullText,
    AnyTerms,
    Literal,
    WholeWord,
}

impl From<MatchMode> for MessageMatch {
    fn from(value: MatchMode) -> Self {
        match value {
            MatchMode::Hybrid => Self::Hybrid,
            MatchMode::FullText => Self::FullText,
            MatchMode::AnyTerms => Self::AnyTerms,
            MatchMode::Literal => Self::Literal,
            MatchMode::WholeWord => Self::WholeWord,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    Relevance,
    Newest,
    Oldest,
}

impl From<Sort> for MessageSort {
    fn from(value: Sort) -> Self {
        match value {
            Sort::Relevance => Self::Relevance,
            Sort::Newest => Self::Newest,
            Sort::Oldest => Self::Oldest,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchMessagesInput {
    pub query: String,
    pub user_id: Option<i64>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub reply_to_message_id: Option<i32>,
    pub is_automatic_forward: Option<bool>,
    /// Filters all Telegram forwards, including manual user forwards. Set
    /// include_forwards=true when requesting forwarded rows explicitly.
    pub is_forwarded: Option<bool>,
    pub has_reply: Option<bool>,
    pub has_links: Option<bool>,
    pub has_media: Option<bool>,
    pub has_photo: Option<bool>,
    pub has_video: Option<bool>,
    pub has_document: Option<bool>,
    pub has_audio: Option<bool>,
    pub has_voice: Option<bool>,
    pub has_sticker: Option<bool>,
    pub has_animation: Option<bool>,
    pub has_video_note: Option<bool>,
    pub has_live_photo: Option<bool>,
    pub match_mode: Option<MatchMode>,
    pub sort: Option<Sort>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    #[serde(default)]
    pub include_forwards: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchMessagesBatchInput {
    pub queries: Vec<String>,
    pub user_id: Option<i64>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub is_automatic_forward: Option<bool>,
    /// Filters all Telegram forwards, including manual user forwards. Set
    /// include_forwards=true when requesting forwarded rows explicitly.
    pub is_forwarded: Option<bool>,
    pub has_reply: Option<bool>,
    pub has_links: Option<bool>,
    pub has_media: Option<bool>,
    pub has_photo: Option<bool>,
    pub has_video: Option<bool>,
    pub has_document: Option<bool>,
    pub has_audio: Option<bool>,
    pub has_voice: Option<bool>,
    pub has_sticker: Option<bool>,
    pub has_animation: Option<bool>,
    pub has_video_note: Option<bool>,
    pub has_live_photo: Option<bool>,
    pub match_mode: Option<MatchMode>,
    pub sort: Option<Sort>,
    pub limit_per_query: Option<i64>,
    pub offset: Option<i64>,
    #[serde(default)]
    pub include_forwards: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CountMessagesInput {
    /// Optional text predicate. Omit it to count all messages matching the
    /// structural filters, for example all messages of one user.
    pub query: Option<String>,
    pub user_id: Option<i64>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub reply_to_message_id: Option<i32>,
    pub is_automatic_forward: Option<bool>,
    /// Filters all Telegram forwards, including manual user forwards. Set
    /// include_forwards=true when requesting forwarded rows explicitly.
    pub is_forwarded: Option<bool>,
    pub has_reply: Option<bool>,
    pub has_links: Option<bool>,
    pub has_media: Option<bool>,
    pub has_photo: Option<bool>,
    pub has_video: Option<bool>,
    pub has_document: Option<bool>,
    pub has_audio: Option<bool>,
    pub has_voice: Option<bool>,
    pub has_sticker: Option<bool>,
    pub has_animation: Option<bool>,
    pub has_video_note: Option<bool>,
    pub has_live_photo: Option<bool>,
    pub match_mode: Option<MatchMode>,
    #[serde(default)]
    pub include_forwards: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecentMessagesInput {
    pub user_id: Option<i64>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub is_automatic_forward: Option<bool>,
    /// Filters all Telegram forwards, including manual user forwards. Set
    /// include_forwards=true when requesting forwarded rows explicitly.
    pub is_forwarded: Option<bool>,
    pub has_reply: Option<bool>,
    pub has_links: Option<bool>,
    pub has_media: Option<bool>,
    pub has_photo: Option<bool>,
    pub has_video: Option<bool>,
    pub has_document: Option<bool>,
    pub has_audio: Option<bool>,
    pub has_voice: Option<bool>,
    pub has_sticker: Option<bool>,
    pub has_animation: Option<bool>,
    pub has_video_note: Option<bool>,
    pub has_live_photo: Option<bool>,
    pub sort: Option<Sort>,
    pub limit: Option<i64>,
    #[serde(default)]
    pub include_forwards: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageIdInput {
    pub message_id: i32,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetMessageInput {
    pub message_id: i32,
    /// Zero-based offset into a RichMessage's top-level blocks.
    pub rich_message_offset: Option<i64>,
    /// Number of RichMessage blocks to return, between 1 and 20.
    pub rich_message_limit: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageContextInput {
    pub message_id: i32,
    pub before: Option<i64>,
    pub after: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserInteractionsInput {
    pub first_user_id: i64,
    pub second_user_id: i64,
    pub limit: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserProfileInput {
    pub telegram_user_id: i64,
}

#[derive(Serialize, JsonSchema)]
pub struct BatchSearchResult {
    pub query: String,
    pub messages: serde_json::Value,
    pub total_count: i64,
    pub has_more: bool,
    pub next_offset: Option<i64>,
    pub scan_limit_reached: bool,
}

#[derive(Clone, Copy)]
enum DateBoundary {
    Start,
    End,
}

fn parse_timestamp(
    value: Option<String>,
    boundary: DateBoundary,
) -> Result<Option<DateTime<Utc>>, crate::mcp::tools::ToolError> {
    value
        .map(|value| parse_timestamp_value(&value, boundary))
        .transpose()
}

fn parse_timestamp_value(
    value: &str,
    boundary: DateBoundary,
) -> Result<DateTime<Utc>, crate::mcp::tools::ToolError> {
    if let Ok(value) = DateTime::parse_from_rfc3339(value) {
        return Ok(value.with_timezone(&Utc));
    }

    let date = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map_err(|_| invalid_params("timestamps must be RFC 3339 or YYYY-MM-DD"))?;
    let time = match boundary {
        DateBoundary::Start => chrono::NaiveTime::MIN,
        DateBoundary::End => chrono::NaiveTime::from_hms_micro_opt(23, 59, 59, 999_999)
            .expect("valid end-of-day time"),
    };
    Ok(DateTime::<Utc>::from_naive_utc_and_offset(
        date.and_time(time),
        Utc,
    ))
}

fn search_request(
    input: SearchMessagesInput,
) -> Result<MessageSearchRequest, crate::mcp::tools::ToolError> {
    if input.query.trim().is_empty() {
        return Err(invalid_params("query must not be empty"));
    }
    let offset = parse_offset(input.offset)?;
    Ok(MessageSearchRequest {
        query: input.query,
        user_id: input.user_id,
        date_from: parse_timestamp(input.date_from, DateBoundary::Start)?,
        date_to: parse_timestamp(input.date_to, DateBoundary::End)?,
        reply_to_message_id: input.reply_to_message_id,
        is_automatic_forward: input.is_automatic_forward,
        is_forwarded: input.is_forwarded,
        has_reply: input.has_reply,
        has_links: input.has_links,
        has_media: input.has_media,
        has_photo: input.has_photo,
        has_video: input.has_video,
        has_document: input.has_document,
        has_audio: input.has_audio,
        has_voice: input.has_voice,
        has_sticker: input.has_sticker,
        has_animation: input.has_animation,
        has_video_note: input.has_video_note,
        has_live_photo: input.has_live_photo,
        match_mode: input.match_mode.unwrap_or(MatchMode::Hybrid).into(),
        sort: input.sort.unwrap_or(Sort::Relevance).into(),
        limit: search_limit(input.limit),
        offset,
        include_forwards: input.include_forwards,
    })
}

fn parse_offset(value: Option<i64>) -> Result<i64, crate::mcp::tools::ToolError> {
    let offset = value.unwrap_or(0);
    if !(0..=MAX_SEARCH_OFFSET).contains(&offset) {
        return Err(invalid_params("offset must be between 0 and 10000"));
    }
    Ok(offset)
}

fn search_limit(value: Option<i64>) -> i64 {
    value
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_RESULT_LIMIT)
}

pub async fn search_messages(
    api: &ChatReadApi,
    input: SearchMessagesInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let page = api
        .search_messages(&search_request(input)?)
        .await
        .map_err(|_| internal_error("chat search failed"))?;
    serde_json::to_value(page).map_err(|_| internal_error("cannot encode chat result"))
}

pub async fn count_messages(
    api: &ChatReadApi,
    input: CountMessagesInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let request = count_request(input)?;
    let count = api
        .count_messages(&request)
        .await
        .map_err(|_| internal_error("chat message count failed"))?;
    Ok(serde_json::json!({"count": count, "unit": "messages"}))
}

fn count_request(
    input: CountMessagesInput,
) -> Result<MessageSearchRequest, crate::mcp::tools::ToolError> {
    Ok(MessageSearchRequest {
        query: input.query.unwrap_or_default(),
        user_id: input.user_id,
        date_from: parse_timestamp(input.date_from, DateBoundary::Start)?,
        date_to: parse_timestamp(input.date_to, DateBoundary::End)?,
        reply_to_message_id: input.reply_to_message_id,
        is_automatic_forward: input.is_automatic_forward,
        is_forwarded: input.is_forwarded,
        has_reply: input.has_reply,
        has_links: input.has_links,
        has_media: input.has_media,
        has_photo: input.has_photo,
        has_video: input.has_video,
        has_document: input.has_document,
        has_audio: input.has_audio,
        has_voice: input.has_voice,
        has_sticker: input.has_sticker,
        has_animation: input.has_animation,
        has_video_note: input.has_video_note,
        has_live_photo: input.has_live_photo,
        match_mode: input.match_mode.unwrap_or(MatchMode::Hybrid).into(),
        sort: MessageSort::Relevance,
        limit: 1,
        offset: 0,
        include_forwards: input.include_forwards,
    })
}

fn word_count_request(
    input: CountMessagesInput,
) -> Result<MessageSearchRequest, crate::mcp::tools::ToolError> {
    let mut request = count_request(input)?;
    if request.query.trim().is_empty() {
        return Err(invalid_params(
            "query must contain the exact word or phrase",
        ));
    }
    request.match_mode = MessageMatch::WholeWord;
    Ok(request)
}

pub async fn count_word_occurrences(
    api: &ChatReadApi,
    input: CountMessagesInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let request = word_count_request(input)?;
    let (messages, occurrences) = api
        .count_word_occurrences(&request)
        .await
        .map_err(|_| internal_error("word occurrence count failed"))?;
    Ok(
        serde_json::json!({"count": occurrences, "matching_messages": messages, "unit": "word_occurrences"}),
    )
}

pub async fn search_messages_batch(
    api: &ChatReadApi,
    input: SearchMessagesBatchInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let plan = batch_search_plan(input)?;
    let mut results = Vec::new();
    for query in plan.queries {
        let messages = api
            .search_messages(&MessageSearchRequest {
                query: query.clone(),
                user_id: plan.user_id,
                date_from: plan.date_from,
                date_to: plan.date_to,
                reply_to_message_id: None,
                is_automatic_forward: plan.is_automatic_forward,
                is_forwarded: plan.is_forwarded,
                has_reply: plan.has_reply,
                has_links: plan.has_links,
                has_media: plan.has_media,
                has_photo: plan.has_photo,
                has_video: plan.has_video,
                has_document: plan.has_document,
                has_audio: plan.has_audio,
                has_voice: plan.has_voice,
                has_sticker: plan.has_sticker,
                has_animation: plan.has_animation,
                has_video_note: plan.has_video_note,
                has_live_photo: plan.has_live_photo,
                match_mode: plan.match_mode.clone(),
                sort: plan.sort.clone(),
                limit: plan.limit,
                offset: plan.offset,
                include_forwards: plan.include_forwards,
            })
            .await
            .map_err(|_| internal_error("chat batch search failed"))?;
        results.push(BatchSearchResult {
            query,
            total_count: messages.total_count,
            has_more: messages.has_more,
            next_offset: messages.next_offset,
            scan_limit_reached: messages.scan_limit_reached,
            messages: serde_json::to_value(messages.messages)
                .map_err(|_| internal_error("cannot encode chat result"))?,
        });
    }
    Ok(serde_json::json!({"results": results}))
}

struct BatchSearchPlan {
    queries: Vec<String>,
    user_id: Option<i64>,
    date_from: Option<DateTime<Utc>>,
    date_to: Option<DateTime<Utc>>,
    is_automatic_forward: Option<bool>,
    is_forwarded: Option<bool>,
    has_reply: Option<bool>,
    has_links: Option<bool>,
    has_media: Option<bool>,
    has_photo: Option<bool>,
    has_video: Option<bool>,
    has_document: Option<bool>,
    has_audio: Option<bool>,
    has_voice: Option<bool>,
    has_sticker: Option<bool>,
    has_animation: Option<bool>,
    has_video_note: Option<bool>,
    has_live_photo: Option<bool>,
    match_mode: MessageMatch,
    sort: MessageSort,
    limit: i64,
    offset: i64,
    include_forwards: bool,
}

fn batch_search_plan(
    input: SearchMessagesBatchInput,
) -> Result<BatchSearchPlan, crate::mcp::tools::ToolError> {
    Ok(BatchSearchPlan {
        queries: normalize_batch_queries(input.queries)?,
        user_id: input.user_id,
        date_from: parse_timestamp(input.date_from, DateBoundary::Start)?,
        date_to: parse_timestamp(input.date_to, DateBoundary::End)?,
        is_automatic_forward: input.is_automatic_forward,
        is_forwarded: input.is_forwarded,
        has_reply: input.has_reply,
        has_links: input.has_links,
        has_media: input.has_media,
        has_photo: input.has_photo,
        has_video: input.has_video,
        has_document: input.has_document,
        has_audio: input.has_audio,
        has_voice: input.has_voice,
        has_sticker: input.has_sticker,
        has_animation: input.has_animation,
        has_video_note: input.has_video_note,
        has_live_photo: input.has_live_photo,
        match_mode: input.match_mode.unwrap_or(MatchMode::Hybrid).into(),
        sort: input.sort.unwrap_or(Sort::Relevance).into(),
        limit: batch_search_limit(input.limit_per_query),
        offset: parse_offset(input.offset)?,
        include_forwards: input.include_forwards,
    })
}

fn normalize_batch_queries(
    queries: Vec<String>,
) -> Result<Vec<String>, crate::mcp::tools::ToolError> {
    if queries.is_empty() {
        return Err(invalid_params("queries must not be empty"));
    }
    if queries.len() > MAX_BATCH_QUERIES {
        return Err(invalid_params("queries must contain at most six items"));
    }

    let mut normalized = Vec::with_capacity(queries.len());
    for query in queries {
        let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
        if query.is_empty() {
            return Err(invalid_params("queries must not contain empty items"));
        }
        if normalized
            .iter()
            .any(|existing: &String| existing.to_lowercase() == query.to_lowercase())
        {
            return Err(invalid_params("queries must not contain duplicates"));
        }
        normalized.push(query);
    }
    Ok(normalized)
}

fn batch_search_limit(value: Option<i64>) -> i64 {
    value
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_BATCH_LIMIT)
}

pub async fn recent_messages(
    api: &ChatReadApi,
    input: RecentMessagesInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let request = recent_request(input)?;
    let messages = api
        .recent_messages(&request)
        .await
        .map_err(|_| internal_error("recent message lookup failed"))?;
    messages_output("messages", messages)
}

fn recent_limit(value: Option<i64>) -> i64 {
    value
        .unwrap_or(DEFAULT_RECENT_LIMIT)
        .clamp(1, MAX_RESULT_LIMIT)
}

fn recent_request(
    input: RecentMessagesInput,
) -> Result<RecentMessagesRequest, crate::mcp::tools::ToolError> {
    Ok(RecentMessagesRequest {
        user_id: input.user_id,
        date_from: parse_timestamp(input.date_from, DateBoundary::Start)?,
        date_to: parse_timestamp(input.date_to, DateBoundary::End)?,
        is_automatic_forward: input.is_automatic_forward,
        is_forwarded: input.is_forwarded,
        has_reply: input.has_reply,
        has_links: input.has_links,
        has_media: input.has_media,
        has_photo: input.has_photo,
        has_video: input.has_video,
        has_document: input.has_document,
        has_audio: input.has_audio,
        has_voice: input.has_voice,
        has_sticker: input.has_sticker,
        has_animation: input.has_animation,
        has_video_note: input.has_video_note,
        has_live_photo: input.has_live_photo,
        limit: recent_limit(input.limit),
        sort: input.sort.unwrap_or(Sort::Newest).into(),
        include_forwards: input.include_forwards,
    })
}

fn rich_message_page(
    input: &GetMessageInput,
) -> Result<(usize, usize), crate::mcp::tools::ToolError> {
    let offset = input.rich_message_offset.unwrap_or(0);
    let limit = input.rich_message_limit.unwrap_or(MAX_RICH_MESSAGE_LIMIT);
    if !(0..=1_000_000).contains(&offset) {
        return Err(invalid_params(
            "rich_message_offset must be between 0 and 1000000",
        ));
    }
    if !(1..=MAX_RICH_MESSAGE_LIMIT).contains(&limit) {
        return Err(invalid_params(format!(
            "rich_message_limit must be between 1 and {MAX_RICH_MESSAGE_LIMIT}"
        )));
    }
    Ok((offset as usize, limit as usize))
}

pub async fn get_message(
    api: &ChatReadApi,
    input: GetMessageInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let (offset, limit) = rich_message_page(&input)?;
    let messages = context_messages(api, input.message_id, 0, 0).await?;
    let mut message = messages
        .as_array()
        .and_then(|messages| messages.first())
        .cloned();
    if let Some(message) = message.as_mut().and_then(serde_json::Value::as_object_mut) {
        // The direct getter has its own caller-controlled top-level RichMessage
        // page; avoid serializing a duplicate default page inside `message`.
        message.remove("rich_message");
    }
    let rich_message = if message.is_some() {
        api.rich_message_projection(input.message_id, offset, limit)
            .await
            .map_err(|_| internal_error("RichMessage lookup failed"))?
    } else {
        None
    };
    Ok(
        serde_json::json!({"found": message.is_some(), "message": message, "rich_message": rich_message}),
    )
}

pub async fn message_context(
    api: &ChatReadApi,
    input: MessageContextInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let context = context_messages(
        api,
        input.message_id,
        input.before.unwrap_or(DEFAULT_CONTEXT_WINDOW),
        input.after.unwrap_or(DEFAULT_CONTEXT_WINDOW),
    )
    .await?;
    Ok(serde_json::json!({"context": context}))
}

async fn context_messages(
    api: &ChatReadApi,
    message_id: i32,
    before: i64,
    after: i64,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let messages = api
        .message_context(message_id, before, after)
        .await
        .map_err(|_| internal_error("message context lookup failed"))?;
    serde_json::to_value(messages).map_err(|_| internal_error("cannot encode chat result"))
}

pub async fn reply_thread(
    api: &ChatReadApi,
    input: MessageIdInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let messages = api
        .reply_thread(input.message_id)
        .await
        .map_err(|_| internal_error("reply thread lookup failed"))?;
    Ok(serde_json::json!({
        "root_message_id": input.message_id,
        "thread": messages,
    }))
}

pub async fn user_interactions(
    api: &ChatReadApi,
    input: UserInteractionsInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let limit = interaction_limit(input.first_user_id, input.second_user_id, input.limit)?;
    let interactions = api
        .user_interactions(input.first_user_id, input.second_user_id, limit)
        .await
        .map_err(|_| internal_error("user interaction lookup failed"))?;
    messages_output("interactions", interactions)
}

fn interaction_limit(
    first_user_id: i64,
    second_user_id: i64,
    limit: Option<i64>,
) -> Result<i64, crate::mcp::tools::ToolError> {
    if first_user_id == second_user_id {
        return Err(invalid_params("users must be different"));
    }
    Ok(recent_limit(limit))
}

fn messages_output(
    field: &'static str,
    values: impl serde::Serialize,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let values =
        serde_json::to_value(values).map_err(|_| internal_error("cannot encode chat result"))?;
    Ok(serde_json::json!({field: values}))
}

pub async fn user_profile(
    api: &ChatReadApi,
    input: UserProfileInput,
) -> Result<serde_json::Value, crate::mcp::tools::ToolError> {
    let profile = api
        .user_profile(input.telegram_user_id)
        .await
        .map_err(|_| internal_error("user profile lookup failed"))?;
    Ok(serde_json::json!({"found": profile.is_some(), "profile": profile}))
}

#[cfg(feature = "mcp-http-fuzz")]
pub mod fuzz_support {
    use super::*;

    pub fn search(
        input: SearchMessagesInput,
    ) -> Result<MessageSearchRequest, crate::mcp::tools::ToolError> {
        search_request(input)
    }

    pub fn count(
        input: CountMessagesInput,
    ) -> Result<MessageSearchRequest, crate::mcp::tools::ToolError> {
        count_request(input)
    }

    pub fn word_count(
        input: CountMessagesInput,
    ) -> Result<MessageSearchRequest, crate::mcp::tools::ToolError> {
        word_count_request(input)
    }

    pub fn recent(
        input: RecentMessagesInput,
    ) -> Result<RecentMessagesRequest, crate::mcp::tools::ToolError> {
        recent_request(input)
    }

    pub fn batch(
        input: SearchMessagesBatchInput,
    ) -> Result<(usize, i64, i64), crate::mcp::tools::ToolError> {
        let plan = batch_search_plan(input)?;
        Ok((plan.queries.len(), plan.limit, plan.offset))
    }

    pub fn rich_page(
        input: &GetMessageInput,
    ) -> Result<(usize, usize), crate::mcp::tools::ToolError> {
        rich_message_page(input)
    }

    pub fn context_window(input: &MessageContextInput) -> (i32, i32) {
        (
            crate::features::chat_read_api::service::fuzz_bounded_context_window(
                input.before.unwrap_or(DEFAULT_CONTEXT_WINDOW),
            ),
            crate::features::chat_read_api::service::fuzz_bounded_context_window(
                input.after.unwrap_or(DEFAULT_CONTEXT_WINDOW),
            ),
        )
    }

    pub fn interactions(
        input: &UserInteractionsInput,
    ) -> Result<i64, crate::mcp::tools::ToolError> {
        interaction_limit(input.first_user_id, input.second_user_id, input.limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_results_have_an_object_root() {
        let result =
            messages_output("messages", vec![serde_json::json!({"message_id": 1})]).unwrap();
        assert_eq!(result, serde_json::json!({"messages": [{"message_id": 1}]}));
        assert!(result.is_object());
    }

    #[test]
    fn message_id_input_rejects_context_window_fields() {
        assert!(
            serde_json::from_value::<MessageIdInput>(serde_json::json!({
                "message_id": 1,
                "before": 3,
            }))
            .is_err()
        );
    }

    #[test]
    fn user_id_inputs_preserve_exact_i64_values_beyond_javascript_safe_integer() {
        for id in [9_007_199_254_740_993_i64, i64::MIN, i64::MAX] {
            let input: UserProfileInput =
                serde_json::from_str(&format!(r#"{{"telegram_user_id":{id}}}"#)).unwrap();
            assert_eq!(input.telegram_user_id, id);
        }
    }

    #[test]
    fn search_input_rejects_unknown_fields() {
        assert!(
            serde_json::from_value::<SearchMessagesInput>(serde_json::json!({
                "query": "rust",
                "unexpected": true,
            }))
            .is_err()
        );
    }

    #[test]
    fn batch_search_rejects_more_than_six_queries_before_database_access() {
        let maximum = (0..MAX_BATCH_QUERIES)
            .map(|index| format!("query-{index}"))
            .collect::<Vec<_>>();
        assert_eq!(
            normalize_batch_queries(maximum).unwrap().len(),
            MAX_BATCH_QUERIES
        );
        let queries = (0..=MAX_BATCH_QUERIES)
            .map(|index| format!("query-{index}"))
            .collect::<Vec<_>>();
        let error = normalize_batch_queries(queries).unwrap_err();
        assert_eq!(error.message(), "queries must contain at most six items");
    }

    #[test]
    fn batch_search_page_limit_clamps_at_each_boundary() {
        assert_eq!(batch_search_limit(None), MAX_BATCH_LIMIT);
        for (input, expected) in [
            (i64::MIN, 1),
            (0, 1),
            (1, 1),
            (MAX_BATCH_LIMIT - 1, MAX_BATCH_LIMIT - 1),
            (MAX_BATCH_LIMIT, MAX_BATCH_LIMIT),
            (MAX_BATCH_LIMIT + 1, MAX_BATCH_LIMIT),
            (i64::MAX, MAX_BATCH_LIMIT),
        ] {
            assert_eq!(batch_search_limit(Some(input)), expected);
        }
    }

    #[test]
    fn recent_and_interaction_limits_are_bounded_before_dispatch() {
        for (input, expected) in [
            (i64::MIN, 1),
            (0, 1),
            (1, 1),
            (MAX_RESULT_LIMIT, MAX_RESULT_LIMIT),
            (i64::MAX, MAX_RESULT_LIMIT),
        ] {
            let recent =
                serde_json::from_value::<RecentMessagesInput>(serde_json::json!({"limit": input}))
                    .unwrap();
            assert_eq!(recent_request(recent).unwrap().limit, expected);
            assert_eq!(interaction_limit(1, 2, Some(input)).unwrap(), expected);
        }
        assert_eq!(
            interaction_limit(42, 42, Some(1)).unwrap_err().message(),
            "users must be different"
        );
    }

    #[test]
    fn rich_message_page_validation_accepts_only_documented_bounds() {
        let page = |offset, limit| {
            serde_json::from_value::<GetMessageInput>(serde_json::json!({
                "message_id": 1,
                "rich_message_offset": offset,
                "rich_message_limit": limit,
            }))
            .unwrap()
        };
        assert_eq!(rich_message_page(&page(0, 1)).unwrap(), (0, 1));
        assert_eq!(
            rich_message_page(&page(1_000_000, MAX_RICH_MESSAGE_LIMIT)).unwrap(),
            (1_000_000, MAX_RICH_MESSAGE_LIMIT as usize)
        );
        for (offset, limit) in [
            (-1, 1),
            (1_000_001, 1),
            (0, 0),
            (0, MAX_RICH_MESSAGE_LIMIT + 1),
        ] {
            assert_eq!(
                rich_message_page(&page(offset, limit)).unwrap_err().code(),
                rmcp::model::ErrorCode::INVALID_PARAMS
            );
        }
    }

    #[test]
    fn batch_search_normalizes_and_rejects_empty_or_duplicate_queries() {
        assert_eq!(
            normalize_batch_queries(vec!["  один   запрос ".into(), "другой".into()]).unwrap(),
            vec!["один запрос", "другой"]
        );
        assert_eq!(
            normalize_batch_queries(vec![" ".into()])
                .unwrap_err()
                .message(),
            "queries must not contain empty items"
        );
        assert_eq!(
            normalize_batch_queries(vec!["один запрос".into(), " Один   Запрос ".into()])
                .unwrap_err()
                .message(),
            "queries must not contain duplicates"
        );
    }

    #[test]
    fn invalid_search_is_a_tool_error_before_database_access() {
        let error = search_request(SearchMessagesInput {
            query: "  ".into(),
            user_id: None,
            date_from: None,
            date_to: None,
            reply_to_message_id: None,
            is_automatic_forward: None,
            is_forwarded: None,
            has_reply: None,
            has_links: None,
            has_media: None,
            has_photo: None,
            has_video: None,
            has_document: None,
            has_audio: None,
            has_voice: None,
            has_sticker: None,
            has_animation: None,
            has_video_note: None,
            has_live_photo: None,
            match_mode: None,
            sort: None,
            limit: None,
            offset: None,
            include_forwards: false,
        })
        .unwrap_err();
        assert_eq!(error.message(), "query must not be empty");
    }

    #[test]
    fn count_input_allows_filter_only_requests() {
        let input = serde_json::from_value::<CountMessagesInput>(serde_json::json!({
            "user_id": 42,
        }))
        .expect("count_messages must allow structural filters without a query");
        assert!(input.query.is_none());
    }

    #[test]
    fn date_only_filters_cover_the_requested_local_day_in_utc() {
        let start = parse_timestamp_value("2026-03-25", DateBoundary::Start).unwrap();
        let end = parse_timestamp_value("2026-03-25", DateBoundary::End).unwrap();
        assert_eq!(start.to_rfc3339(), "2026-03-25T00:00:00+00:00");
        assert_eq!(end.to_rfc3339(), "2026-03-25T23:59:59.999999+00:00");
        assert_eq!(
            parse_timestamp_value("25.03.2026", DateBoundary::Start)
                .unwrap_err()
                .message(),
            "timestamps must be RFC 3339 or YYYY-MM-DD"
        );
    }

    #[test]
    fn default_search_mode_is_hybrid() {
        let request = search_request(SearchMessagesInput {
            query: "броня".into(),
            user_id: None,
            date_from: None,
            date_to: None,
            reply_to_message_id: None,
            is_automatic_forward: None,
            is_forwarded: None,
            has_reply: None,
            has_links: None,
            has_media: None,
            has_photo: None,
            has_video: None,
            has_document: None,
            has_audio: None,
            has_voice: None,
            has_sticker: None,
            has_animation: None,
            has_video_note: None,
            has_live_photo: None,
            match_mode: None,
            sort: None,
            limit: None,
            offset: None,
            include_forwards: false,
        })
        .unwrap();
        assert_eq!(request.match_mode, MessageMatch::Hybrid);
        assert_eq!(request.offset, 0);
        assert!(!request.include_forwards);
    }

    #[test]
    fn search_offset_is_bounded() {
        let error = parse_offset(Some(-1)).unwrap_err();
        assert_eq!(error.message(), "offset must be between 0 and 10000");
        assert!(parse_offset(Some(MAX_SEARCH_OFFSET)).is_ok());
        assert!(parse_offset(Some(MAX_SEARCH_OFFSET + 1)).is_err());
    }

    #[test]
    fn search_page_limit_clamps_at_each_boundary() {
        assert_eq!(search_limit(None), DEFAULT_SEARCH_LIMIT);
        for (input, expected) in [
            (i64::MIN, 1),
            (0, 1),
            (1, 1),
            (MAX_RESULT_LIMIT - 1, MAX_RESULT_LIMIT - 1),
            (MAX_RESULT_LIMIT, MAX_RESULT_LIMIT),
            (MAX_RESULT_LIMIT + 1, MAX_RESULT_LIMIT),
            (i64::MAX, MAX_RESULT_LIMIT),
        ] {
            assert_eq!(search_limit(Some(input)), expected);
        }
    }
}
