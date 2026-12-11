//! Legacy semantic contracts implemented through `ChatReadApi`.

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{internal_error, invalid_params};
use crate::features::chat_read_api::{ChatReadApi, query};

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveUserInput {
    pub query: Option<String>,
    pub telegram_user_id: Option<i64>,
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotesListInput {
    /// Максимум 20 заметок на страницу. По умолчанию возвращается 20.
    pub limit: Option<i64>,
    /// Курсор из `next_cursor` предыдущей страницы.
    pub cursor: Option<String>,
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserNotesInput {
    pub telegram_user_id: i64,
    /// Максимум 20 заметок на страницу. По умолчанию возвращается 20.
    pub limit: Option<i64>,
    /// Курсор из `next_cursor` предыдущей страницы.
    pub cursor: Option<String>,
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmptyInput {}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContentListInput {
    /// Подстрока текста расшифровки или summary RAG-карточки.
    pub query: Option<String>,
    /// Только для голосовых: message_id оригинального сообщения.
    pub message_id: Option<i64>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

pub async fn list_content(
    api: &ChatReadApi,
    table: &'static str,
    text_column: &'static str,
    input: ContentListInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let filters =
        content_list_filters(table, text_column, input.query.as_deref(), input.message_id)?;
    let (limit, offset) = content_page(input.limit, input.cursor.as_deref())?;
    let request = query::SelectRequest {
        table: table.into(),
        columns: list_view_columns(api, table, "created_at")?,
        filters,
        order_by: vec![query::OrderBy {
            column: "created_at".into(),
            direction: query::OrderDirection::Desc,
        }],
        limit: Some(limit),
        offset,
    };
    query::validate_select(api.catalog(), &request)
        .map_err(|error| invalid_params(error.to_string()))?;
    let page = api
        .select_public(request)
        .await
        .map_err(|_| internal_error("public content list failed"))?;
    Ok(query::page_json(page))
}

fn content_list_filters(
    table: &str,
    text_column: &str,
    text: Option<&str>,
    message_id: Option<i64>,
) -> Result<Vec<query::Filter>, crate::mcp::tools::ToolError> {
    let mut filters = Vec::new();
    if let Some(text) = text {
        if text.trim().is_empty() || text.chars().count() > 256 {
            return Err(invalid_params("query must contain 1..=256 characters"));
        }
        filters.push(query::Filter {
            column: text_column.into(),
            op: query::FilterOp::Contains,
            value: Some(json!(text)),
            values: vec![],
            case_sensitive: false,
        });
    }
    if let Some(message_id) = message_id {
        if table != "voice_transcription_jobs" || message_id <= 0 {
            return Err(invalid_params(
                "message_id is only supported for voice transcripts",
            ));
        }
        filters.push(query::Filter {
            column: "message_id".into(),
            op: query::FilterOp::Eq,
            value: Some(json!(message_id)),
            values: vec![],
            case_sensitive: false,
        });
    }
    Ok(filters)
}

fn content_page(
    limit: Option<i64>,
    cursor: Option<&str>,
) -> Result<(i64, i64), crate::mcp::tools::ToolError> {
    let limit = limit.unwrap_or(10);
    if !(1..=query::MAX_LIMIT).contains(&limit) {
        return Err(invalid_params("limit must be between 1 and 200"));
    }
    let offset = query::decode_cursor(cursor).map_err(|error| invalid_params(error.to_string()))?;
    Ok((limit, offset))
}

pub async fn resolve_user(
    api: &ChatReadApi,
    input: ResolveUserInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    validate_resolve_user(&input)?;
    let users = api
        .resolve_users(input.telegram_user_id, input.query.as_deref())
        .await
        .map_err(|_| internal_error("user resolution failed"))?;
    Ok(
        json!({"users": users.into_iter().map(|user| json!({"telegram_user_id":user.telegram_user_id,"username":user.username,"display_name":user.display_name,"author_url":public_username_url(user.username.as_deref()),"message_count":user.message_count,"match":user.match_kind,"recommended":user.recommended})).collect::<Vec<_>>() }),
    )
}

fn validate_resolve_user(input: &ResolveUserInput) -> Result<(), crate::mcp::tools::ToolError> {
    if input.telegram_user_id.is_none()
        && input
            .query
            .as_deref()
            .is_none_or(|query| query.trim().is_empty())
    {
        return Err(invalid_params("query or telegram_user_id is required"));
    }
    Ok(())
}
pub async fn list_chat_notes(
    api: &ChatReadApi,
    input: NotesListInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let (limit, offset) = note_page_request(input.limit, input.cursor.as_deref())?;
    let page = api
        .chat_notes(limit, offset)
        .await
        .map_err(|_| internal_error("chat notes lookup failed"))?;
    Ok(json!({"notes": page.notes, "has_more": page.has_more, "next_cursor": page.next_cursor}))
}
pub async fn list_user_notes(
    api: &ChatReadApi,
    input: UserNotesInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let (limit, offset) = note_page_request(input.limit, input.cursor.as_deref())?;
    let page = api
        .user_notes(input.telegram_user_id, limit, offset)
        .await
        .map_err(|_| internal_error("user notes lookup failed"))?;
    Ok(json!({"notes": page.notes, "has_more": page.has_more, "next_cursor": page.next_cursor}))
}

fn note_page_request(
    limit: Option<i64>,
    cursor: Option<&str>,
) -> Result<(i64, i64), crate::mcp::tools::ToolError> {
    let limit = limit.unwrap_or(crate::features::chat_read_api::semantic::MAX_NOTE_PAGE_SIZE);
    if !(1..=crate::features::chat_read_api::semantic::MAX_NOTE_PAGE_SIZE).contains(&limit) {
        return Err(invalid_params("limit must be between 1 and 20"));
    }
    let offset =
        query::decode_cursor(cursor).map_err(|_| invalid_params("invalid notes cursor"))?;
    Ok((limit, offset))
}

pub async fn list_view(
    api: &ChatReadApi,
    table: &'static str,
    order_column: &'static str,
    filters: Vec<query::Filter>,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let columns = list_view_columns(api, table, order_column)?;
    let page = api
        .select_public(query::SelectRequest {
            table: table.into(),
            columns,
            filters,
            order_by: vec![query::OrderBy {
                column: order_column.into(),
                direction: query::OrderDirection::Desc,
            }],
            limit: Some(100),
            offset: 0,
        })
        .await
        .map_err(|_| internal_error("public list failed"))?;
    Ok(query::page_json(page))
}

fn list_view_columns(
    api: &ChatReadApi,
    table_name: &str,
    order_column: &str,
) -> Result<Vec<String>, crate::mcp::tools::ToolError> {
    let table = api
        .catalog()
        .tables
        .get(table_name)
        .ok_or_else(|| internal_error("invalid public list catalog"))?;
    let mut columns = table.primary_key.clone();
    if !columns.iter().any(|column| column == order_column) {
        columns.push(order_column.to_owned());
    }
    for column in table.columns.keys() {
        if columns.len() == query::MAX_COLUMNS {
            break;
        }
        if !columns.iter().any(|selected| selected == column) {
            columns.push(column.clone());
        }
    }
    Ok(columns)
}

fn public_username_url(username: Option<&str>) -> Option<String> {
    let username = username?.trim();
    ((5..=32).contains(&username.len())
        && username
            .bytes()
            .all(|character| character.is_ascii_alphanumeric() || character == b'_'))
    .then(|| format!("https://t.me/{username}"))
}

#[cfg(feature = "mcp-http-fuzz")]
pub mod fuzz_support {
    use super::*;

    pub fn note_page(
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> Result<(i64, i64), crate::mcp::tools::ToolError> {
        note_page_request(limit, cursor)
    }

    pub fn content(
        is_voice: bool,
        input: &ContentListInput,
    ) -> Result<(usize, i64, i64), crate::mcp::tools::ToolError> {
        let (table, text_column) = if is_voice {
            ("voice_transcription_jobs", "raw_transcript")
        } else {
            ("post_history_entries", "summary")
        };
        let filters =
            content_list_filters(table, text_column, input.query.as_deref(), input.message_id)?;
        let (limit, offset) = content_page(input.limit, input.cursor.as_deref())?;
        Ok((filters.len(), limit, offset))
    }

    pub fn resolve_user(input: &ResolveUserInput) -> Result<(), crate::mcp::tools::ToolError> {
        validate_resolve_user(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn note_pages_validate_bounds_and_decode_cursors() {
        assert_eq!(note_page_request(None, None).unwrap(), (20, 0));
        assert_eq!(
            note_page_request(Some(1), Some(&query::encode_cursor(7))).unwrap(),
            (1, 7)
        );
        assert!(note_page_request(Some(0), None).is_err());
        assert!(note_page_request(Some(21), None).is_err());
        assert!(note_page_request(Some(20), Some("invalid")).is_err());
    }

    #[test]
    fn content_list_inputs_accept_exact_query_and_page_boundaries_only() {
        assert_eq!(content_page(None, None).unwrap(), (10, 0));
        assert_eq!(content_page(Some(1), None).unwrap(), (1, 0));
        assert_eq!(
            content_page(Some(query::MAX_LIMIT), Some(&query::encode_cursor(7))).unwrap(),
            (query::MAX_LIMIT, 7)
        );
        for limit in [Some(0), Some(query::MAX_LIMIT + 1), Some(i64::MAX)] {
            assert!(content_page(limit, None).is_err());
        }
        assert!(content_page(None, Some("invalid")).is_err());

        for query_text in ["x".to_owned(), "🧪".repeat(256)] {
            assert!(
                content_list_filters(
                    "voice_transcription_jobs",
                    "raw_transcript",
                    Some(&query_text),
                    None
                )
                .is_ok()
            );
        }
        for query_text in ["".to_owned(), " \n ".to_owned(), "x".repeat(257)] {
            assert!(
                content_list_filters(
                    "voice_transcription_jobs",
                    "raw_transcript",
                    Some(&query_text),
                    None
                )
                .is_err()
            );
        }

        let filters = content_list_filters(
            "voice_transcription_jobs",
            "raw_transcript",
            None,
            Some(i64::MAX),
        )
        .unwrap();
        assert_eq!(filters.len(), 1);
        assert!(
            content_list_filters("voice_transcription_jobs", "raw_transcript", None, Some(0))
                .is_err()
        );
        assert!(
            content_list_filters("voice_transcription_jobs", "raw_transcript", None, Some(-1))
                .is_err()
        );
        assert!(content_list_filters("chat_notes", "summary", None, Some(1)).is_err());
    }
    #[test]
    fn resolve_input_rejects_unknown_fields() {
        assert!(
            serde_json::from_value::<ResolveUserInput>(json!({"query":"alice","extra":true}))
                .is_err()
        );
    }
    #[test]
    fn username_url_requires_telegram_safe_label() {
        assert_eq!(public_username_url(Some("bad name")), None);
    }
}
