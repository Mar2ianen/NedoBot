use crate::support::assertions::{
    safe_poll_entity_projection, safe_poll_media_attachment_count, safe_telegram_entity_projection,
};
use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_snapshot_timeout};
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use std::collections::BTreeSet;

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_poll_projection_exposes_only_safe_aggregate_data() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("public Telegram poll projection", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    query("set default_transaction_read_only = on")
                        .execute(&mut *connection)
                        .await?;
                    Ok(())
                })
            })
            .connect(&database_url)
            .await?;
        let read_only: bool = sqlx::query_scalar("select current_setting('default_transaction_read_only') = 'on'")
            .fetch_one(&pool)
            .await?;
        ensure!(read_only, "production snapshot oracle must stay read-only");
        let source_fingerprint: String = sqlx::query_scalar(
            "select md5(coalesce(string_agg(md5(raw_json::text), '' order by message_id), '')) from public.telegram_messages where chat_id = -1001932061163 and jsonb_typeof(raw_json -> 'poll') = 'object'",
        )
        .fetch_one(&pool)
        .await?;
        let projection_fingerprint: String = sqlx::query_scalar(
            "select md5(coalesce(string_agg(md5(concat_ws('|', chat_id, message_id, option_index, option_text, voter_count, option_text_entities)), '' order by chat_id, message_id, option_index), '')) from mcp_public.telegram_poll_options",
        )
        .fetch_one(&pool)
        .await?;
        let private_poll_media_count: i64 = sqlx::query_scalar(
            "select count(*) from mcp_private.telegram_media where media_kind = 'poll_photo'",
        )
        .fetch_one(&pool)
        .await?;
        ensure!(
            private_poll_media_count > 0,
            "snapshot Poll media photos must be available through the private retrieval projection"
        );
        let private_media_fingerprint: String = sqlx::query_scalar(
            "select md5(coalesce(string_agg(md5(concat_ws('|', chat_id, message_id, media_kind, file_id, file_size, mime_type)), '' order by chat_id, message_id, media_kind), '')) from mcp_private.telegram_media where media_kind like 'poll%photo'",
        )
        .fetch_one(&pool)
        .await?;
        let samples: Vec<(i64, i32, Value)> = sqlx::query_as(
            "select chat_id, message_id, raw_json from public.telegram_messages where chat_id = -1001932061163 and jsonb_typeof(raw_json -> 'poll') = 'object' and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false) and (user_id is not null or sender_chat_id is not null) order by message_id",
        )
        .fetch_all(&pool)
        .await?;
        ensure!(!samples.is_empty(), "snapshot must contain a public poll");
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;
        let mut current_shape_polls = 0usize;
        let mut legacy_shape_polls = 0usize;
        let mut poll_search_samples: Vec<(bool, i64, i32, String, String)> = Vec::new();

        for (chat_id, message_id, raw_json) in samples {
            let poll = &raw_json["poll"];
            let expected_poll_media_count = safe_poll_media_attachment_count(poll.get("media"))
                + poll["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|option| safe_poll_media_attachment_count(option.get("media")))
                .sum::<usize>();
            if expected_poll_media_count > 0 {
                let attachments = tg_ai_bot_teloxide::features::chat_read_api::service::message_media(
                    &pool, chat_id, message_id,
                )
                .await?;
                let poll_media_attachments = attachments
                    .iter()
                    .filter(|attachment| attachment.media_kind.starts_with("poll"))
                    .count();
                ensure!(
                    poll_media_attachments == expected_poll_media_count,
                    "MCP media lookup must return each allowed Poll and PollOption attachment for message {message_id}"
                );
            }
            let legacy_shape = poll.get("options").is_none();
            if legacy_shape {
                legacy_shape_polls += 1;
            } else {
                current_shape_polls += 1;
            }
            let total_voter_count = poll
                .get("total_voter_count")
                .or_else(|| poll.get("total_voters"));
            let is_closed = poll.get("is_closed").or_else(|| poll.get("closed"));
            let result = raw_mcp_call(
                &mut client,
                "db.fetch_row",
                json!({
                    "table": "telegram_messages",
                    "key": {"chat_id": chat_id, "message_id": message_id},
                    "columns": [
                        "chat_id", "message_id", "telegram_poll_question", "telegram_poll_type",
                        "telegram_poll_total_voter_count", "telegram_poll_is_closed",
                        "telegram_poll_is_anonymous", "telegram_poll_allows_multiple_answers",
                        "telegram_poll_allows_revoting", "telegram_poll_members_only", "telegram_poll_has_media",
                        "telegram_poll_question_entities", "telegram_poll_description", "telegram_poll_description_entities"
                    ]
                }),
            )
            .await?;
            let row = result["row"]
                .as_object()
                .context("MCP must return the selected public poll message")?;
            for (column, expected) in [
                ("telegram_poll_question", poll.get("question").cloned().unwrap_or(Value::Null)),
                ("telegram_poll_type", poll.get("type").cloned().unwrap_or(Value::Null)),
                (
                    "telegram_poll_total_voter_count",
                    total_voter_count.and_then(Value::as_u64).map(|v| json!(v)).unwrap_or(Value::Null),
                ),
                ("telegram_poll_is_closed", is_closed.cloned().unwrap_or(Value::Null)),
                ("telegram_poll_is_anonymous", poll.get("is_anonymous").cloned().unwrap_or(Value::Null)),
                (
                    "telegram_poll_allows_multiple_answers",
                    poll.get("allows_multiple_answers").cloned().unwrap_or(Value::Null),
                ),
                ("telegram_poll_allows_revoting", json!(poll["allows_revoting"].as_bool().unwrap_or(false))),
                ("telegram_poll_members_only", json!(poll["members_only"].as_bool().unwrap_or(false))),
                (
                    "telegram_poll_has_media",
                    json!(poll.get("media").is_some_and(Value::is_object)
                        || poll.get("explanation_media").is_some_and(Value::is_object)
                        || poll["options"].as_array().is_some_and(|options| options.iter().any(|option| option.get("media").is_some_and(Value::is_object)))),
                ),
                (
                    "telegram_poll_question_entities",
                    json!(safe_poll_entity_projection(poll.get("question_entities"))),
                ),
                (
                    "telegram_poll_description",
                    poll.get("description").cloned().unwrap_or(Value::Null),
                ),
                (
                    "telegram_poll_description_entities",
                    json!(safe_poll_entity_projection(poll.get("description_entities"))),
                ),
            ] {
                ensure!(
                    row.get(column) == Some(&expected),
                    "public poll projection mismatch for message {message_id} column {column}"
                );
            }
            for forbidden in ["id", "correct_option_id", "correct_option_ids", "explanation", "explanation_entities", "explanation_media", "country_codes", "open_period", "close_date", "media"] {
                ensure!(!row.contains_key(forbidden), "private or unnecessary poll field leaked: {forbidden}");
            }

            let options_result = raw_mcp_call(
                &mut client,
                "db.select",
                json!({
                    "table": "telegram_poll_options",
                    "columns": ["chat_id", "message_id", "option_index", "option_text", "voter_count", "option_text_entities"],
                    "filters": [
                        {"column": "chat_id", "op": "eq", "value": chat_id},
                        {"column": "message_id", "op": "eq", "value": message_id}
                    ],
                    "order_by": [{"column": "option_index", "direction": "asc"}],
                    "limit": 100
                }),
            )
            .await?;
            let actual = options_result["rows"]
                .as_array()
                .context("MCP must return poll options as rows")?;
            let expected = poll
                .get("options")
                .or_else(|| poll.get("answers"))
                .unwrap_or(&Value::Null)
                .as_array()
                .context("snapshot poll must contain options")?;
            if !poll_search_samples.iter().any(|sample| sample.0 == legacy_shape)
                && let Some(first_option) = expected.first()
            {
                poll_search_samples.push((
                    legacy_shape,
                    chat_id,
                    message_id,
                    poll["question"].as_str().unwrap_or_default().to_owned(),
                    first_option
                        .get("text")
                        .or_else(|| first_option.get("option"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                ));
            }
            ensure!(actual.len() == expected.len(), "MCP must return every poll option");
            for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                ensure!(
                    actual["option_index"] == json!(index)
                        && actual["option_text"]
                            == expected
                                .get("text")
                                .or_else(|| expected.get("option"))
                                .cloned()
                                .unwrap_or(Value::Null)
                        && actual["voter_count"]
                            == expected
                                .get("voter_count")
                                .or_else(|| expected.get("voters"))
                                .cloned()
                                .unwrap_or(Value::Null),
                    "poll option entity projection mismatch at message {message_id}, option {index}"
                );
                ensure!(
                    actual["option_text_entities"]
                        == json!(safe_poll_entity_projection(expected.get("text_entities"))),
                    "poll option projection mismatch at message {message_id}, option {index}"
                );
                for forbidden in ["voters", "text_entities", "user_id", "telegram_user_id", "media"] {
                    ensure!(!actual.as_object().is_some_and(|row| row.contains_key(forbidden)), "poll option exposed forbidden field {forbidden}");
                }
            }
        }
        ensure!(current_shape_polls > 0, "snapshot should exercise current Poll objects");
        ensure!(legacy_shape_polls > 0, "snapshot should exercise legacy Poll objects");
        for (_legacy_shape, chat_id, message_id, question, option_text) in poll_search_samples {
            for (table, column, query_value, key_column) in [
                ("telegram_messages", "telegram_poll_question", question, "message_id"),
                ("telegram_poll_options", "option_text", option_text, "message_id"),
            ] {
                let result = raw_mcp_call(
                    &mut client,
                    "db.search_text",
                    json!({
                        "table": table,
                        "column": column,
                        "query": query_value,
                        "columns": ["chat_id", "message_id", column],
                        "limit": 200
                    }),
                )
                .await?;
                ensure!(
                    result["rows"].as_array().is_some_and(|rows| rows.iter().any(|row| {
                        row["chat_id"] == json!(chat_id)
                            && row[key_column] == json!(message_id)
                    })),
                    "safe MCP text search must find Poll content in {table}.{column}"
                );
            }
        }
        let source_fingerprint_after: String = sqlx::query_scalar(
            "select md5(coalesce(string_agg(md5(raw_json::text), '' order by message_id), '')) from public.telegram_messages where chat_id = -1001932061163 and jsonb_typeof(raw_json -> 'poll') = 'object'",
        )
        .fetch_one(&pool)
        .await?;
        let projection_fingerprint_after: String = sqlx::query_scalar(
            "select md5(coalesce(string_agg(md5(concat_ws('|', chat_id, message_id, option_index, option_text, voter_count, option_text_entities)), '' order by chat_id, message_id, option_index), '')) from mcp_public.telegram_poll_options",
        )
        .fetch_one(&pool)
        .await?;
        let private_media_fingerprint_after: String = sqlx::query_scalar(
            "select md5(coalesce(string_agg(md5(concat_ws('|', chat_id, message_id, media_kind, file_id, file_size, mime_type)), '' order by chat_id, message_id, media_kind), '')) from mcp_private.telegram_media where media_kind like 'poll%photo'",
        )
        .fetch_one(&pool)
        .await?;
        ensure!(
            source_fingerprint == source_fingerprint_after
                && projection_fingerprint == projection_fingerprint_after
                && private_media_fingerprint == private_media_fingerprint_after,
            "read-only Poll oracle must preserve source, public projection, and private media fingerprints"
        );
        client.close().await?;
        pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_custom_emoji_entities_are_typed_and_redacted() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("public Telegram entity projection", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    query("set default_transaction_read_only = on")
                        .execute(&mut *connection)
                        .await?;
                    Ok(())
                })
            })
            .connect(&database_url)
            .await?;
        let over_limit_entity_rows: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where coalesce(octet_length(telegram_text_entities::text), 0) > 4096 or coalesce(octet_length(telegram_caption_entities::text), 0) > 4096",
        )
        .fetch_one(&pool)
        .await?;
        ensure!(
            over_limit_entity_rows == 0,
            "every entity JSON cell must remain below the MCP 4 KiB cell limit"
        );
        let custom_emoji_sample: (i64, i32, Value) = sqlx::query_as(
            "select chat_id, message_id, raw_json from public.telegram_messages where chat_id = -1001932061163 and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false) and (user_id is not null or sender_chat_id is not null) and jsonb_typeof(raw_json->'rich_message') is distinct from 'object' and (raw_json @? '$.entities[*] ? (@.type == \"custom_emoji\")' or raw_json @? '$.caption_entities[*] ? (@.type == \"custom_emoji\")') order by message_id desc limit 1",
        )
        .fetch_one(&pool)
        .await?;
        let text_link_sample: (i64, i32, Value) = sqlx::query_as(
            "select chat_id, message_id, raw_json from public.telegram_messages where chat_id = -1001932061163 and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false) and (user_id is not null or sender_chat_id is not null) and jsonb_typeof(raw_json->'rich_message') is distinct from 'object' and (raw_json @? '$.entities[*] ? (@.type == \"text_link\")' or raw_json @? '$.caption_entities[*] ? (@.type == \"text_link\")') order by message_id desc limit 1",
        )
        .fetch_one(&pool)
        .await?;
        let caption_sample: (i64, i32, Value) = sqlx::query_as(
            "select chat_id, message_id, raw_json from public.telegram_messages where chat_id = -1001932061163 and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false) and (user_id is not null or sender_chat_id is not null) and jsonb_typeof(raw_json->'rich_message') is distinct from 'object' and raw_json @? '$.caption_entities[*] ? (@.type == \"custom_emoji\")' order by message_id desc limit 1",
        )
        .fetch_one(&pool)
        .await?;
        let rich_message_sample: (i64, i32, Value) = sqlx::query_as(
            "select chat_id, message_id, raw_json from public.telegram_messages where chat_id = -1001932061163 and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false) and (user_id is not null or sender_chat_id is not null) and jsonb_typeof(raw_json->'rich_message') = 'object' order by message_id desc limit 1",
        )
        .fetch_one(&pool)
        .await?;

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;

        for (chat_id, message_id, raw_json, contains_custom_emoji, rich_message) in [
            (custom_emoji_sample.0, custom_emoji_sample.1, custom_emoji_sample.2, true, false),
            (text_link_sample.0, text_link_sample.1, text_link_sample.2, false, false),
            (caption_sample.0, caption_sample.1, caption_sample.2, true, false),
            (rich_message_sample.0, rich_message_sample.1, rich_message_sample.2, false, true),
        ] {
            let expected_text = safe_telegram_entity_projection(&raw_json, "entities");
            let expected_caption = safe_telegram_entity_projection(&raw_json, "caption_entities");
            ensure!(
                (expected_text.is_empty() && expected_caption.is_empty()) == rich_message,
                "RichMessage must be excluded and ordinary entity samples must be present"
            );
            ensure!(
                !contains_custom_emoji
                    || expected_text
                        .iter()
                        .chain(&expected_caption)
                        .any(|entity| entity["type"] == "custom_emoji"),
                "custom emoji sample must contain a custom_emoji entity"
            );
            let result = raw_mcp_call(
                &mut client,
                "db.fetch_row",
                json!({
                    "table": "telegram_messages",
                    "key": {"chat_id": chat_id, "message_id": message_id},
                    "columns": ["chat_id", "message_id", "telegram_text_entities", "telegram_caption_entities"]
                }),
            )
            .await?;
            let row = result["row"]
                .as_object()
                .context("MCP must return the selected public message row")?;
            ensure!(
                row.get("telegram_text_entities") == Some(&Value::Array(expected_text.clone()))
                    && row.get("telegram_caption_entities")
                        == Some(&Value::Array(expected_caption.clone())),
                "MCP text and caption entities must match the safe stored-payload projection"
            );
            for entity in expected_text.iter().chain(&expected_caption) {
                let fields = entity
                    .as_object()
                    .context("projected entity must be a typed JSON object")?;
                ensure!(
                    fields.keys().all(|key| matches!(key.as_str(), "type" | "offset" | "length" | "custom_emoji_id")),
                    "public entity projection must not expose URL or mentioned-user payloads"
                );
                if fields.get("type") == Some(&json!("custom_emoji")) {
                    ensure!(
                        fields.get("custom_emoji_id").and_then(Value::as_str).is_some(),
                        "custom emoji entity must retain its Bot API identifier"
                    );
                } else {
                    ensure!(
                        !fields.contains_key("custom_emoji_id"),
                        "custom emoji ID must only appear on custom_emoji entities"
                    );
                }
            }

            let (public_text, created_at, user_id): (
                Option<String>,
                sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>,
                Option<i64>,
            ) = sqlx::query_as(
                "select text, created_at, user_id from mcp_public.telegram_messages where chat_id = $1 and message_id = $2",
            )
            .bind(chat_id)
            .bind(message_id)
            .fetch_one(&pool)
            .await?;
            let expected_message_text = public_text.unwrap_or_else(|| "[медиа без текста]".into());
            let get = raw_mcp_call(
                &mut client,
                "chat.get_message",
                json!({"message_id": message_id}),
            )
            .await?;
            ensure!(
                get["found"] == true && get["message"]["text"] == expected_message_text,
                "chat.get_message must preserve the reviewed plain-text/caption projection"
            );
            if rich_message {
                let source_blocks = raw_json
                    .pointer("/rich_message/blocks")
                    .and_then(Value::as_array)
                    .context("snapshot RichMessage must contain a block array")?;
                let projection = get["rich_message"]
                    .as_object()
                    .context("direct MCP get must include the safe RichMessage projection")?;
                ensure!(
                    projection["total_blocks"].as_u64() == Some(source_blocks.len() as u64),
                    "safe RichMessage projection must report the source block count"
                );
                ensure!(
                    projection["blocks"].as_array().is_some_and(|blocks| {
                        !blocks.is_empty() && blocks.len() <= 20
                    }),
                    "the first RichMessage page must contain at most 20 projected blocks"
                );
                if source_blocks.len() > 1 {
                    let second_page = raw_mcp_call(
                        &mut client,
                        "chat.get_message",
                        json!({"message_id":message_id,"rich_message_offset":1,"rich_message_limit":1}),
                    )
                    .await?;
                    ensure!(
                        second_page["rich_message"]["blocks"].as_array().is_some_and(|blocks| blocks.len() == 1)
                            && second_page["rich_message"]["has_more"] == (source_blocks.len() > 2),
                        "a real RichMessage page must advance by one top-level block"
                    );
                }
            }

            let date_from = (created_at - chrono::Duration::seconds(2)).to_rfc3339();
            let date_to = (created_at + chrono::Duration::seconds(2)).to_rfc3339();
            let recent = raw_mcp_call(
                &mut client,
                "chat.get_recent_messages",
                json!({
                    "user_id": user_id,
                    "date_from": date_from,
                    "date_to": date_to,
                    "limit": 100
                }),
            )
            .await?;
            ensure!(
                recent["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["message_id"] == message_id
                            && message["text"] == expected_message_text
                    })
                }),
                "chat.get_recent_messages must preserve the reviewed plain-text/caption projection"
            );
            if rich_message {
                let rich_projection = recent["messages"]
                    .as_array()
                    .and_then(|messages| {
                        messages
                            .iter()
                            .find(|message| message["message_id"] == message_id)
                    })
                    .context("recent snapshot result must include RichMessage projection")?;
                ensure!(
                    rich_projection["rich_message"]["total_blocks"]
                        == get["rich_message"]["total_blocks"]
                        && rich_projection["rich_message"]["blocks"]
                            .as_array()
                            .is_some_and(|blocks| !blocks.is_empty()),
                    "recent snapshot result must include the first safe RichMessage block page"
                );
            }

            let context = raw_mcp_call(
                &mut client,
                "chat.get_message_context",
                json!({"message_id": message_id, "before": 0, "after": 0}),
            )
            .await?;
            ensure!(
                context["context"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["message_id"] == message_id
                            && message["text"] == expected_message_text
                    })
                }),
                "chat.get_message_context must preserve the reviewed plain-text/caption projection"
            );
            if rich_message {
                ensure!(
                    context["context"][0]["rich_message"]["total_blocks"]
                        == get["rich_message"]["total_blocks"],
                    "context snapshot result must include the first safe RichMessage block page"
                );
            }

            let thread = raw_mcp_call(
                &mut client,
                "chat.get_reply_thread",
                json!({"message_id": message_id}),
            )
            .await?;
            ensure!(
                thread["thread"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["message_id"] == message_id
                            && message["text"] == expected_message_text
                    })
                }),
                "chat.get_reply_thread must preserve the reviewed plain-text/caption projection"
            );
            if rich_message {
                let rich_projection = thread["thread"]
                    .as_array()
                    .and_then(|messages| {
                        messages
                            .iter()
                            .find(|message| message["message_id"] == message_id)
                    })
                    .context("reply-thread snapshot result must include RichMessage projection")?;
                ensure!(
                    rich_projection["rich_message"]["total_blocks"]
                        == get["rich_message"]["total_blocks"],
                    "thread snapshot result must include the first safe RichMessage block page"
                );
            }

            if !expected_message_text.is_empty()
                && expected_message_text != "[медиа без текста]"
            {
                let query = expected_message_text.chars().take(12).collect::<String>();
                let search = raw_mcp_call(
                    &mut client,
                    "chat.search_messages",
                    json!({
                        "query": query,
                        "match_mode": "literal",
                        "user_id": user_id,
                        "date_from": date_from,
                        "date_to": date_to,
                        "limit": 100
                    }),
                )
                .await?;
                ensure!(
                    search["messages"].as_array().is_some_and(|messages| {
                        messages.iter().any(|message| {
                            message["message_id"] == message_id
                                && message["text"] == expected_message_text
                        })
                    }),
                    "literal search must find the reviewed source text/caption"
                );
                if rich_message {
                    let rich_projection = search["messages"]
                        .as_array()
                        .and_then(|messages| {
                            messages
                                .iter()
                                .find(|message| message["message_id"] == message_id)
                        })
                        .context("search snapshot result must include RichMessage projection")?;
                    ensure!(
                        rich_projection["rich_message"]["total_blocks"]
                            == get["rich_message"]["total_blocks"],
                        "search snapshot result must include the first safe RichMessage block page"
                    );
                }
            }
        }
        client.close().await?;
        pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_bot_author_count_matches_read_only_sql_oracle() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("snapshot bot author count oracle", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    query("set default_transaction_read_only = on")
                        .execute(&mut *connection)
                        .await?;
                    Ok(())
                })
            })
            .connect(&database_url)
            .await?;
        let (bot_user_id, expected_count): (i64, i64) = sqlx::query_as(
            "select m.user_id, count(*) from mcp_public.telegram_messages m join mcp_public.telegram_user_profiles p on p.telegram_user_id = m.user_id where m.chat_id = -1001932061163 and p.is_bot and m.deleted_by_bot_at is null and m.spam_marked_at is null and (m.user_id is not null or m.sender_chat_id is not null) and not coalesce(m.is_forwarded, false) and not coalesce(m.is_automatic_forward, false) group by m.user_id order by count(*) desc, m.user_id limit 1",
        )
        .fetch_one(&pool)
        .await?;
        ensure!(expected_count > 0, "snapshot must contain a public bot-authored message");

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;
        let actual = raw_mcp_call(
            &mut client,
            "chat.count_messages",
            json!({"user_id": bot_user_id}),
        )
        .await?;
        ensure!(
            actual["count"].as_i64() == Some(expected_count),
            "bot author count must equal the independently counted public snapshot rows"
        );
        client.close().await?;
        pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_service_event_payload_stays_private_across_mcp_reads() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("public service-event payload privacy", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    query("set default_transaction_read_only = on")
                        .execute(&mut *connection)
                        .await?;
                    Ok(())
                })
            })
            .connect(&database_url)
            .await?;
        #[derive(sqlx::FromRow)]
        struct ServiceEventSample {
            chat_id: i64,
            message_id: i32,
            created_at: sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>,
            user_id: Option<i64>,
            sender_chat_id: Option<i64>,
            raw_json: Value,
        }
        let sample: Option<ServiceEventSample> = sqlx::query_as(
            "select chat_id, message_id, created_at, user_id, sender_chat_id, raw_json from public.telegram_messages where chat_id = -1001932061163 and raw_json ? 'new_chat_members' and nullif(btrim(text), '') is null and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false) and (user_id is not null or sender_chat_id is not null) order by message_id desc limit 1",
        )
        .fetch_optional(&pool)
        .await?;
        let ServiceEventSample {
            chat_id,
            message_id,
            created_at,
            user_id,
            sender_chat_id,
            raw_json,
        } = sample.context(
            "snapshot must contain an eligible textless new_chat_members service event",
        )?;
        ensure!(raw_json["new_chat_members"].is_array());

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;

        let row = raw_mcp_call(
            &mut client,
            "db.fetch_row",
            json!({
                "table": "telegram_messages",
                "key": {"chat_id": chat_id, "message_id": message_id},
                "columns": ["chat_id", "message_id", "text", "user_id", "sender_chat_id"]
            }),
        )
        .await?;
        ensure!(row["row"].is_object());
        let message = raw_mcp_call(
            &mut client,
            "chat.get_message",
            json!({"message_id": message_id}),
        )
        .await?;
        ensure!(message["found"] == true);
        ensure!(message["message"]["message_id"] == json!(message_id));
        let date_from = (created_at - chrono::Duration::seconds(2)).to_rfc3339();
        let date_to = (created_at + chrono::Duration::seconds(2)).to_rfc3339();
        let recent = raw_mcp_call(
            &mut client,
            "chat.get_recent_messages",
            json!({
                "user_id": user_id,
                "date_from": date_from,
                "date_to": date_to,
                "limit": 100
            }),
        )
        .await?;
        let context = raw_mcp_call(
            &mut client,
            "chat.get_message_context",
            json!({"message_id": message_id, "before": 0, "after": 0}),
        )
        .await?;
        let thread = raw_mcp_call(
            &mut client,
            "chat.get_reply_thread",
            json!({"message_id": message_id}),
        )
        .await?;
        ensure!(
            recent["messages"].as_array().is_some_and(|rows| rows
                .iter()
                .any(|row| row["message_id"] == json!(message_id))),
            "recent-message read must preserve the service-event message row"
        );
        ensure!(
            context["context"].as_array().is_some_and(|rows| rows
                .iter()
                .any(|row| row["message_id"] == json!(message_id))),
            "message context must preserve the service-event message row"
        );
        ensure!(
            thread["thread"].as_array().is_some_and(|rows| rows
                .iter()
                .any(|row| row["message_id"] == json!(message_id))),
            "reply thread must preserve the service-event message row"
        );

        let outputs = serde_json::to_string(&json!({
            "row": row,
            "message": message,
            "recent": recent,
            "context": context,
            "thread": thread
        }))?;
        for forbidden in ["raw_json", "new_chat_members", "newChatMembers"] {
            ensure!(
                !outputs.contains(forbidden),
                "private service-event payload field leaked through MCP: {forbidden}"
            );
        }
        let member_ids = raw_json["new_chat_members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|member| member["id"].as_i64())
            .filter(|member_id| Some(*member_id) != user_id)
            .collect::<BTreeSet<_>>();
        for member_id in member_ids {
            ensure!(
                !outputs.contains(&member_id.to_string()),
                "service-event member identity leaked through MCP"
            );
        }
        client.close().await?;
        pool.close().await;
        ensure!(chat_id == -1001932061163 && (user_id.is_some() || sender_chat_id.is_some()));
        Ok::<_, anyhow::Error>(())
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_link_preview_metadata_stays_private_but_message_text_is_searchable()
-> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("public link-preview projection", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    query("set default_transaction_read_only = on")
                        .execute(&mut *connection)
                        .await?;
                    Ok(())
                })
            })
            .connect(&database_url)
            .await?;
        #[derive(sqlx::FromRow)]
        struct LinkPreviewSample {
            chat_id: i64,
            message_id: i32,
            created_at: sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>,
            user_id: Option<i64>,
            text: String,
            raw_json: Value,
        }
        let sample: Option<LinkPreviewSample> = sqlx::query_as(
            "select chat_id, message_id, created_at, user_id, text, raw_json from public.telegram_messages where chat_id = -1001932061163 and jsonb_typeof(raw_json -> 'link_preview_options') = 'object' and coalesce(has_links, false) and nullif(btrim(text), '') is not null and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false) and (user_id is not null or sender_chat_id is not null) order by message_id desc limit 1",
        )
        .fetch_optional(&pool)
        .await?;
        let LinkPreviewSample {
            chat_id,
            message_id,
            created_at,
            user_id,
            text,
            raw_json,
        } = sample.context("snapshot must contain a public text-bearing link preview")?;
        ensure!(raw_json["link_preview_options"].is_object());

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;
        let row = raw_mcp_call(
            &mut client,
            "db.fetch_row",
            json!({
                "table": "telegram_messages",
                "key": {"chat_id": chat_id, "message_id": message_id},
                "columns": ["chat_id", "message_id", "text", "has_links"]
            }),
        )
        .await?;
        ensure!(row["row"]["text"] == json!(text));
        ensure!(row["row"]["has_links"] == true);
        let message = raw_mcp_call(
            &mut client,
            "chat.get_message",
            json!({"message_id": message_id}),
        )
        .await?;
        ensure!(message["found"] == true);
        ensure!(message["message"]["text"] == json!(text));
        let date_from = (created_at - chrono::Duration::seconds(2)).to_rfc3339();
        let date_to = (created_at + chrono::Duration::seconds(2)).to_rfc3339();
        let recent = raw_mcp_call(
            &mut client,
            "chat.get_recent_messages",
            json!({
                "user_id": user_id,
                "has_links": true,
                "date_from": date_from,
                "date_to": date_to,
                "limit": 100
            }),
        )
        .await?;
        let context = raw_mcp_call(
            &mut client,
            "chat.get_message_context",
            json!({"message_id": message_id, "before": 0, "after": 0}),
        )
        .await?;
        let thread = raw_mcp_call(
            &mut client,
            "chat.get_reply_thread",
            json!({"message_id": message_id}),
        )
        .await?;
        ensure!(
            recent["messages"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| message["message_id"] == json!(message_id))
            }),
            "recent messages must include the link-bearing public message"
        );
        ensure!(
            context["context"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| message["message_id"] == json!(message_id))
            }),
            "message context must include the link-bearing public message"
        );
        ensure!(
            thread["thread"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| message["message_id"] == json!(message_id))
            }),
            "reply thread must include the link-bearing public message"
        );
        let search = raw_mcp_call(
            &mut client,
            "chat.search_messages",
            json!({
                "query": text.trim().chars().take(32).collect::<String>(),
                "match_mode": "literal",
                "has_links": true,
                "date_from": date_from,
                "date_to": date_to,
                "limit": 100
            }),
        )
        .await?;
        ensure!(
            search["messages"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| message["message_id"] == json!(message_id))
            }),
            "literal text search must find the public message carrying link preview options"
        );
        let output = serde_json::to_string(&json!({
            "row": row,
            "message": message,
            "recent": recent,
            "context": context,
            "thread": thread,
            "search": search
        }))?;
        for forbidden in ["raw_json", "link_preview_options", "linkPreviewOptions"] {
            ensure!(
                !output.contains(forbidden),
                "unprojected link-preview metadata leaked through MCP: {forbidden}"
            );
        }
        client.close().await?;
        pool.close().await;
        ensure!(chat_id == -1001932061163);
        Ok::<_, anyhow::Error>(())
    })
    .await
}
use rmcp::ServiceExt;
