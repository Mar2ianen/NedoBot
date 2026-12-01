use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_snapshot_timeout};
use crate::support::fixtures::unique_public_fixture_message_id;
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use std::collections::BTreeSet;

#[ignore = "requires the exact local public production snapshot and local MCP binary"]
#[tokio::test]
async fn local_production_chat_messages_project_each_file_media_flag() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("production chat media flag projection", async {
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

        let file_kinds = [
            ("has_photo", "photo"),
            ("has_video", "video"),
            ("has_document", "document"),
            ("has_audio", "audio"),
            ("has_voice", "voice"),
            ("has_sticker", "sticker"),
            ("has_animation", "animation"),
            ("has_video_note", "video_note"),
            ("has_live_photo", "live_photo"),
        ];
        type MediaSample = (
            i32,
            sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>,
            Option<i64>,
            i64,
            i64,
            Value,
            Option<String>,
        );
        let mut cases = Vec::with_capacity(file_kinds.len());
        for &(column, kind) in &file_kinds {
            let sql = format!(
                "select message_id, created_at, user_id, count(*) over (), count(*) filter (where nullif(btrim(text), '') is not null) over (), jsonb_build_object('photo', coalesce(has_photo, false), 'video', coalesce(has_video, false), 'document', coalesce(has_document, false), 'audio', coalesce(has_audio, false), 'voice', coalesce(has_voice, false), 'sticker', coalesce(has_sticker, false), 'animation', coalesce(has_animation, false), 'video_note', coalesce(has_video_note, false), 'live_photo', coalesce(has_live_photo, false)), nullif(btrim(text), '') from mcp_public.telegram_messages where chat_id = $1 and coalesce({column}, false) and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false) and (user_id is not null or sender_chat_id is not null) order by (nullif(btrim(text), '') is not null) desc, message_id desc limit 1"
            );
            let sample: Option<MediaSample> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(-1001932061163_i64)
            .fetch_optional(&pool)
            .await
            .with_context(|| format!("read-only {column} sample query must succeed"))?;
            if let Some(sample) = sample {
                cases.push((
                    sample.0, sample.1, sample.2, sample.3, sample.4, sample.5, sample.6, column, kind,
                ));
            } else {
                ensure!(
                    column == "has_live_photo",
                    "snapshot must contain a public {column} message"
                );
            }
        }
        let via_bot_sample: Option<(i32, Option<i64>, i64)> = sqlx::query_as(
            "select message_id, user_id, via_bot_id from mcp_public.telegram_messages where chat_id = $1 and via_bot_id is not null and user_id is not null and deleted_by_bot_at is null and spam_marked_at is null order by message_id desc limit 1",
        )
        .bind(-1001932061163_i64)
        .fetch_optional(&pool)
        .await?;
        ensure!(via_bot_sample.is_some(), "snapshot should contain a public via_bot message");

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;
        let mut searchable_media_kinds = BTreeSet::new();
        for (message_id, created_at, user_id, expected_count, searchable_count, expected, text, column, kind) in cases {
            ensure!(
                text.is_some() == (searchable_count > 0),
                "selected {kind} sample must match the independent count of text-bearing media messages"
            );
            let mut count_arguments = json!({});
            count_arguments[column] = Value::Bool(true);
            let count = raw_mcp_call(
                &mut client,
                "chat.count_messages",
                count_arguments,
            )
            .await?;
            ensure!(
                count["count"].as_i64() == Some(expected_count),
                "chat.count_messages must match SQL for reviewed {kind} filter"
            );

            let result = raw_mcp_call(
                &mut client,
                "chat.get_message",
                json!({"message_id": message_id}),
            )
            .await?;
            ensure!(result["found"] == true);
            ensure!(
                result["message"]["media"] == expected,
                "chat.get_message must expose reviewed {kind} flags exactly as stored"
            );
            ensure!(expected[kind] == true);
            ensure!(
                result["message"]["media"].as_object().is_some_and(|media| {
                    media.len() == file_kinds.len()
                        && media.keys().all(|key| matches!(
                            key.as_str(),
                            "photo" | "video" | "document" | "audio" | "voice"
                                | "sticker" | "animation" | "video_note" | "live_photo"
                        ))
                }),
                "public media metadata must contain only allowlisted file-kind booleans"
            );

            let date_from = (created_at - chrono::Duration::seconds(2)).to_rfc3339();
            let date_to = (created_at + chrono::Duration::seconds(2)).to_rfc3339();
            let mut recent_arguments = json!({
                "user_id": user_id,
                "date_from": date_from,
                "date_to": date_to,
                "limit": 100
            });
            recent_arguments[column] = Value::Bool(true);
            let recent = raw_mcp_call(
                &mut client,
                "chat.get_recent_messages",
                recent_arguments,
            )
            .await?;
            ensure!(
                recent["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["message_id"] == message_id && message["media"] == expected
                    })
                }),
                "chat.get_recent_messages must preserve reviewed {kind} flags"
            );

            let context = raw_mcp_call(
                &mut client,
                "chat.get_message_context",
                json!({"message_id": message_id, "before": 0, "after": 0}),
            )
            .await?;
            ensure!(
                context["context"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["message_id"] == message_id && message["media"] == expected
                    })
                }),
                "chat.get_message_context must preserve reviewed {kind} flags"
            );

            let thread = raw_mcp_call(
                &mut client,
                "chat.get_reply_thread",
                json!({"message_id": message_id}),
            )
            .await?;
            ensure!(
                thread["thread"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["message_id"] == message_id && message["media"] == expected
                    })
                }),
                "chat.get_reply_thread must preserve reviewed {kind} flags"
            );

            if let Some(text) = text {
                let query = text.trim().chars().take(32).collect::<String>();
                if !query.trim().is_empty() {
                    let mut search_arguments = json!({
                        "query": query,
                        "match_mode": "literal",
                        "date_from": date_from,
                        "date_to": date_to,
                        "limit": 100
                    });
                    search_arguments[column] = Value::Bool(true);
                    let search = raw_mcp_call(
                        &mut client,
                        "chat.search_messages",
                        search_arguments,
                    )
                    .await?;
                    ensure!(
                        search["messages"].as_array().is_some_and(|messages| {
                            messages.iter().any(|message| message["message_id"] == message_id)
                        }),
                        "chat.search_messages must find the searchable caption of reviewed {kind} media"
                    );
                    searchable_media_kinds.insert(kind);
                }
            }
        }
        ensure!(
            searchable_media_kinds
                == ["photo", "video", "document", "audio", "voice", "animation"]
                    .into_iter()
                    .collect(),
            "snapshot caption search coverage must match the media types with searchable text"
        );
        let (message_id, expected_author_id, expected_via_bot_id) =
            via_bot_sample.context("snapshot via_bot sample must be present")?;
        let via_bot_result = raw_mcp_call(
            &mut client,
            "chat.get_message",
            json!({"message_id": message_id}),
        )
        .await?;
        ensure!(via_bot_result["found"] == true);
        ensure!(via_bot_result["message"]["user_id"] == json!(expected_author_id));
        ensure!(via_bot_result["message"]["via_bot_id"] == expected_via_bot_id);
        client.close().await?;
        pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL and the migrated local public production snapshot"]
#[tokio::test]
async fn local_production_media_lookup_returns_the_complete_album() -> Result<()> {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must point to the local public production snapshot");
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await?;
    let (chat_id, message_id, media_group_id): (i64, i32, String) = sqlx::query_as(
        r#"
        with largest_group as (
            select chat_id, media_group_id
            from mcp_private.telegram_media
            where media_group_id is not null
            group by chat_id, media_group_id
            order by count(distinct message_id) desc, media_group_id
            limit 1
        )
        select media.chat_id, media.message_id, media.media_group_id
        from mcp_private.telegram_media media
        join largest_group using (chat_id, media_group_id)
        order by media.message_id
        limit 1
        "#,
    )
    .fetch_one(&pool)
    .await?;
    let expected = sqlx::query_as::<_, (i32, String)>(
        "select message_id, media_kind from mcp_private.telegram_media where chat_id = $1 and media_group_id = $2 order by message_id, case media_kind when 'photo' then 0 else 1 end, media_kind",
    )
    .bind(chat_id)
    .bind(&media_group_id)
    .fetch_all(&pool)
    .await?
    .into_iter()
    .collect::<Vec<_>>();
    ensure!(
        expected.len() > 1,
        "snapshot must include a multi-message album"
    );

    let actual = tg_ai_bot_teloxide::features::chat_read_api::service::message_media(
        &pool, chat_id, message_id,
    )
    .await?
    .into_iter()
    .map(|attachment| (attachment.message_id, attachment.media_kind))
    .collect::<Vec<_>>();
    ensure!(
        actual == expected,
        "media lookup must return every attachment in the selected album"
    );
    pool.close().await;
    Ok(())
}

#[ignore = "requires TEST_DATABASE_URL and migrated disposable PostgreSQL"]
#[tokio::test]
async fn fixture_media_lookup_returns_all_photos_from_an_album() -> Result<()> {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must point to the disposable PostgreSQL test database");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await?;
    let chat_id = -1001932061163_i64;
    const PHOTO_COUNT: usize = 64;
    let mut group_message_ids = (0..=PHOTO_COUNT)
        .map(|_| unique_public_fixture_message_id())
        .collect::<Vec<_>>();
    group_message_ids.sort_unstable();
    let message_ids = &group_message_ids[..PHOTO_COUNT];
    let live_photo_message_id = group_message_ids[PHOTO_COUNT];
    let group_id = format!("fixture-album-{}", uuid::Uuid::new_v4().simple());
    for (index, message_id) in message_ids.iter().copied().enumerate() {
        query(
            "insert into telegram_messages (chat_id, message_id, sender_chat_id, has_photo, raw_json) values ($1, $2, $3, true, jsonb_build_object('media_group_id', $4, 'photo', jsonb_build_array(jsonb_build_object('file_id', $5, 'file_size', 32))))",
        )
        .bind(chat_id)
        .bind(message_id)
        .bind(chat_id)
        .bind(&group_id)
        .bind(format!("fixture-photo-{index}-{}", uuid::Uuid::new_v4().simple()))
        .execute(&pool)
        .await?;
    }
    query(
        "insert into telegram_messages (chat_id, message_id, sender_chat_id, raw_json) values ($1, $2, $3, jsonb_build_object('media_group_id', $4, 'live_photo', jsonb_build_object('file_id', $5, 'file_size', 64, 'photo', jsonb_build_array(jsonb_build_object('file_id', $6, 'file_size', 32)))))",
    )
    .bind(chat_id)
    .bind(live_photo_message_id)
    .bind(chat_id)
    .bind(&group_id)
    .bind(format!("fixture-live-photo-{}", uuid::Uuid::new_v4().simple()))
    .bind(format!("fixture-live-photo-still-{}", uuid::Uuid::new_v4().simple()))
    .execute(&pool)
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
    for (message_id, kind) in [
        (message_ids[0], "photo"),
        (live_photo_message_id, "live_photo"),
    ] {
        let result = raw_mcp_call(
            &mut client,
            "chat.get_message",
            json!({"message_id": message_id}),
        )
        .await?;
        ensure!(result["found"] == true);
        ensure!(result["message"]["media"][kind] == true);
    }
    client.close().await?;

    let hidden_message_id = unique_public_fixture_message_id();
    query(
        "insert into telegram_messages (chat_id, message_id, has_photo, spam_marked_at, raw_json) values ($1, $2, true, now(), jsonb_build_object('photo', jsonb_build_array(jsonb_build_object('file_id', $3, 'file_size', 32))))",
    )
    .bind(chat_id)
    .bind(hidden_message_id)
    .bind(format!("hidden-photo-{}", uuid::Uuid::new_v4().simple()))
    .execute(&pool)
    .await?;
    let deleted_message_id = unique_public_fixture_message_id();
    query(
        "insert into telegram_messages (chat_id, message_id, has_photo, deleted_by_bot_at, raw_json) values ($1, $2, true, now(), jsonb_build_object('photo', jsonb_build_array(jsonb_build_object('file_id', $3, 'file_size', 32))))",
    )
    .bind(chat_id)
    .bind(deleted_message_id)
    .bind(format!("deleted-photo-{}", uuid::Uuid::new_v4().simple()))
    .execute(&pool)
    .await?;
    let unsupported_message_id = unique_public_fixture_message_id();
    query(
        "insert into telegram_messages (chat_id, message_id, raw_json) values ($1, $2, jsonb_build_object('location', jsonb_build_object('latitude', 55.0, 'longitude', 37.0)))",
    )
    .bind(chat_id)
    .bind(unsupported_message_id)
    .execute(&pool)
    .await?;

    let attachments = tg_ai_bot_teloxide::features::chat_read_api::service::message_media(
        &pool,
        chat_id,
        message_ids[0],
    )
    .await?;
    ensure!(attachments.len() == PHOTO_COUNT + 2);
    for (attachment, message_id) in attachments.iter().take(PHOTO_COUNT).zip(message_ids) {
        ensure!(attachment.message_id == *message_id);
        ensure!(attachment.media_kind == "photo");
    }
    ensure!(attachments[PHOTO_COUNT].message_id == live_photo_message_id);
    ensure!(attachments[PHOTO_COUNT].media_kind == "live_photo");
    ensure!(attachments[PHOTO_COUNT + 1].message_id == live_photo_message_id);
    ensure!(attachments[PHOTO_COUNT + 1].media_kind == "live_photo_photo");
    let mut paged_attachments = Vec::new();
    let mut offset = 0_i64;
    loop {
        let page = tg_ai_bot_teloxide::features::chat_read_api::service::message_media_page(
            &pool,
            chat_id,
            message_ids[0],
            offset,
            4,
        )
        .await?;
        ensure!(page.total_count == attachments.len() as i64);
        ensure!(page.attachments.len() <= 4);
        if page.attachments.is_empty() {
            break;
        }
        offset += page.attachments.len() as i64;
        paged_attachments.extend(page.attachments);
    }
    ensure!(
        paged_attachments == attachments,
        "paged media lookup must preserve order and include the complete album"
    );
    for message_id in [
        hidden_message_id,
        deleted_message_id,
        unsupported_message_id,
    ] {
        let inaccessible = tg_ai_bot_teloxide::features::chat_read_api::service::message_media(
            &pool, chat_id, message_id,
        )
        .await?;
        ensure!(
            inaccessible.is_empty(),
            "hidden, deleted, and non-file messages must not return media"
        );
    }
    let mut fixture_ids = group_message_ids;
    fixture_ids.extend([
        hidden_message_id,
        deleted_message_id,
        unsupported_message_id,
    ]);
    let removed =
        query("delete from telegram_messages where chat_id = $1 and message_id = any($2)")
            .bind(chat_id)
            .bind(&fixture_ids)
            .execute(&pool)
            .await?;
    ensure!(removed.rows_affected() == fixture_ids.len() as u64);
    pool.close().await;
    Ok(())
}
use rmcp::ServiceExt;
