use crate::support::assertions::assert_hidden_message_not_visible;
use crate::support::client::{call_object, manifest_path, raw_mcp_call};
use crate::support::environment::{
    E2E_TIMEOUT, MCP_TEST_ENV_LOCK, TestEnvironmentRestore, within_snapshot_timeout, within_timeout,
};
use crate::support::fixtures::{
    seed_public_message_projection_regression, to_upper_camel, unique_public_fixture_message_id,
};
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use rmcp::transport::TokioChildProcess;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query_scalar;
use std::collections::BTreeSet;
use teloxide::types::Message;
use teloxide::types::MessageKind;
use teloxide::types::Update;
use teloxide::types::UpdateKind;
use tg_ai_bot_teloxide::config::Config;
use tg_ai_bot_teloxide::features::ask::mcp_client::McpClient;

#[ignore = "requires TEST_DATABASE_URL and a migrated local PostgreSQL database"]
#[tokio::test]
async fn public_mcp_projects_bot_sender_chat_and_sent_voice_transcript() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    let _restore_env =
        TestEnvironmentRestore::capture(&["LLM_PROFILES_PATH", "ASK_DATABASE_URL", "MCP_MANIFEST"]);
    within_snapshot_timeout("public message projection regression", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL must point to a migrated local database");
        unsafe {
            std::env::set_var("ASK_DATABASE_URL", &database_url);
            std::env::set_var("MCP_MANIFEST", manifest_path());
        }
        let mut config = Config::from_env()?;
        config.ask_db_mcp_command = Some(env!("CARGO_BIN_EXE_chat_db_mcp").to_string());
        config.ask_db_mcp_args.clear();
        config.ask_db_mcp_env = vec!["ASK_DATABASE_URL".into(), "MCP_MANIFEST".into()];
        config.ask_db_mcp_timeout_sec = E2E_TIMEOUT.as_secs();
        config.youtube_subtitles_enabled = false;

        let fixture = seed_public_message_projection_regression(&database_url).await?;
        let client = McpClient::start(&config).await?;
        let via_bot_count = assert_bot_and_via_bot_projections(&client, &fixture).await?;
        let fixture_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let recent =
            assert_projection_sql_oracle(&client, &fixture, &fixture_pool, &via_bot_count).await?;
        assert_voice_sender_chat_and_missing_profile(&client, &fixture, fixture_pool, recent)
            .await?;
        assert_forward_visibility(&client, &fixture).await?;
        client.shutdown().await;
        Ok(())
    })
    .await
}

async fn assert_bot_and_via_bot_projections(
    client: &McpClient,
    fixture: &crate::support::fixtures::PublicProjectionRegression,
) -> Result<serde_json::Value> {
    // Scenario phase: verify bot-authored, via-bot, and sender-chat projections.
    let bot = call_object(
        client,
        "chat.search_messages",
        json!({"query": fixture.bot_marker, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(bot["total_count"] == 1 && bot["messages"][0]["message_id"] == fixture.bot_message_id);
    ensure!(
        bot["messages"][0]["media"]
            == json!({"photo":false,"video":false,"document":false,"audio":false,"voice":false,"sticker":false,"animation":false,"video_note":false,"live_photo":false})
    );

    let other_bot = call_object(
        client,
        "chat.search_messages",
        json!({"query": fixture.other_bot_marker, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(other_bot["total_count"] == 1);
    ensure!(other_bot["messages"][0]["message_id"] == fixture.other_bot_message_id);
    ensure!(other_bot["messages"][0]["user_id"] == fixture.other_bot_user_id);
    ensure!(other_bot["messages"][0]["via_bot_id"].is_null());
    let other_bot_recent = call_object(
        client,
        "chat.get_recent_messages",
        json!({"user_id": fixture.other_bot_user_id, "limit": 5}),
    )
    .await?;
    ensure!(
        other_bot_recent["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.other_bot_message_id
                        && message["user_id"] == fixture.other_bot_user_id
                        && message["via_bot_id"].is_null()
                })
            })
    );
    let other_bot_direct = call_object(
        client,
        "chat.get_message",
        json!({"message_id": fixture.other_bot_message_id}),
    )
    .await?;
    ensure!(other_bot_direct["found"] == true);
    ensure!(other_bot_direct["message"]["user_id"] == fixture.other_bot_user_id);
    ensure!(other_bot_direct["message"]["via_bot_id"].is_null());
    let other_bot_context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": fixture.other_bot_message_id, "before": 0, "after": 0}),
    )
    .await?;
    ensure!(other_bot_context["context"][0]["user_id"] == fixture.other_bot_user_id);
    ensure!(other_bot_context["context"][0]["via_bot_id"].is_null());
    let other_bot_thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": fixture.other_bot_message_id}),
    )
    .await?;
    ensure!(
        other_bot_thread["thread"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.other_bot_message_id
                        && message["user_id"] == fixture.other_bot_user_id
                        && message["via_bot_id"].is_null()
                })
            })
    );
    let other_bot_count = call_object(
        client,
        "chat.count_messages",
        json!({"user_id": fixture.other_bot_user_id}),
    )
    .await?;
    ensure!(other_bot_count["count"] == 1);

    let via_bot = call_object(
        client,
        "chat.search_messages",
        json!({"query": fixture.via_bot_marker, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(via_bot["total_count"] == 1);
    ensure!(via_bot["messages"][0]["message_id"] == fixture.via_bot_message_id);
    ensure!(via_bot["messages"][0]["user_id"] == fixture.via_bot_author_id);
    ensure!(via_bot["messages"][0]["via_bot_id"] == fixture.other_bot_user_id);
    let via_bot_count = call_object(
        client,
        "chat.count_messages",
        json!({"user_id": fixture.via_bot_author_id}),
    )
    .await?;
    ensure!(via_bot_count["count"] == 1);
    let via_bot_recent = call_object(
        client,
        "chat.get_recent_messages",
        json!({"user_id": fixture.via_bot_author_id, "limit": 5}),
    )
    .await?;
    ensure!(
        via_bot_recent["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.via_bot_message_id
                        && message["user_id"] == fixture.via_bot_author_id
                        && message["via_bot_id"] == fixture.other_bot_user_id
                })
            })
    );
    let via_bot_direct = call_object(
        client,
        "chat.get_message",
        json!({"message_id": fixture.via_bot_message_id}),
    )
    .await?;
    ensure!(via_bot_direct["found"] == true);
    ensure!(via_bot_direct["message"]["user_id"] == fixture.via_bot_author_id);
    ensure!(via_bot_direct["message"]["via_bot_id"] == fixture.other_bot_user_id);
    let via_bot_context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": fixture.via_bot_message_id, "before": 0, "after": 0}),
    )
    .await?;
    ensure!(via_bot_context["context"][0]["via_bot_id"] == fixture.other_bot_user_id);
    let via_bot_thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": fixture.via_bot_message_id}),
    )
    .await?;
    ensure!(via_bot_thread["thread"].as_array().is_some_and(|messages| {
        messages.iter().any(|message| {
            message["message_id"] == fixture.via_bot_message_id
                && message["user_id"] == fixture.via_bot_author_id
                && message["via_bot_id"] == fixture.other_bot_user_id
        })
    }));
    let via_bot_interaction = call_object(
        client,
        "chat.get_user_interactions",
        json!({
            "first_user_id": fixture.via_bot_reply_author_id,
            "second_user_id": fixture.via_bot_author_id,
            "limit": 5
        }),
    )
    .await?;
    ensure!(
        via_bot_interaction["interactions"]
            .as_array()
            .is_some_and(|items| {
                items.iter().any(|item| {
                    item["replied_to"]["message_id"] == fixture.via_bot_message_id
                        && item["replied_to"]["user_id"] == fixture.via_bot_author_id
                        && item["replied_to"]["via_bot_id"] == fixture.other_bot_user_id
                })
            })
    );

    let bot_count = call_object(
        client,
        "chat.count_messages",
        json!({"user_id": fixture.bot_user_id}),
    )
    .await?;
    ensure!(bot_count["count"] == 2);
    Ok(via_bot_count)
}

async fn assert_projection_sql_oracle(
    client: &McpClient,
    fixture: &crate::support::fixtures::PublicProjectionRegression,
    fixture_pool: &sqlx::PgPool,
    via_bot_count: &serde_json::Value,
) -> Result<serde_json::Value> {
    let (via_bot_sql_author, via_bot_sql_id, via_bot_sql_is_bot):
            (Option<i64>, Option<i64>, Option<bool>) = sqlx::query_as(
            "select m.user_id, m.via_bot_id, p.is_bot from mcp_public.telegram_messages m join mcp_public.telegram_user_profiles p on p.telegram_user_id = m.user_id where m.chat_id = -1001932061163 and m.message_id = $1",
        )
        .bind(fixture.via_bot_message_id)
        .fetch_one(fixture_pool)
        .await?;
    ensure!(via_bot_sql_author == Some(fixture.via_bot_author_id));
    ensure!(via_bot_sql_id == Some(fixture.other_bot_user_id));
    ensure!(via_bot_sql_is_bot == Some(false));
    let via_bot_sql_count: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where chat_id = -1001932061163 and user_id = $1 and via_bot_id = $2 and deleted_by_bot_at is null and spam_marked_at is null",
        )
        .bind(fixture.via_bot_author_id)
        .bind(fixture.other_bot_user_id)
        .fetch_one(fixture_pool)
        .await?;
    ensure!(via_bot_count["count"].as_i64() == Some(via_bot_sql_count));
    let expected_public_count: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where chat_id = -1001932061163 and deleted_by_bot_at is null and spam_marked_at is null and (user_id is not null or sender_chat_id is not null) and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false)",
        )
        .fetch_one(fixture_pool)
        .await?;
    let public_count = call_object(client, "chat.count_messages", json!({})).await?;
    ensure!(public_count["count"] == expected_public_count);
    let (other_bot_sql_author, other_bot_sql_via_bot): (Option<i64>, Option<i64>) =
            sqlx::query_as(
                "select user_id, via_bot_id from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1",
            )
            .bind(fixture.other_bot_message_id)
            .fetch_one(fixture_pool)
            .await?;
    ensure!(other_bot_sql_author == Some(fixture.other_bot_user_id));
    ensure!(other_bot_sql_via_bot.is_none());
    let sender_chat_sql: (Option<i64>, Option<i64>) = sqlx::query_as(
            "select user_id, sender_chat_id from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1",
        )
        .bind(fixture.sender_chat_message_id)
        .fetch_one(fixture_pool)
        .await?;
    ensure!(sender_chat_sql.0.is_none());
    ensure!(sender_chat_sql.1 == Some(-1007770001));
    let forward_sql_flags: (bool, bool) = sqlx::query_as(
            "select coalesce(is_forwarded, false), coalesce(is_automatic_forward, false) from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1",
        )
        .bind(fixture.auto_forward_message_id)
        .fetch_one(fixture_pool)
        .await?;
    ensure!(forward_sql_flags == (true, true));
    let auto_forward_public_count: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1 and is_forwarded and is_automatic_forward",
        )
        .bind(fixture.auto_forward_message_id)
        .fetch_one(fixture_pool)
        .await?;
    ensure!(auto_forward_public_count == 1);
    let manual_forward_sql: (bool, bool, Option<i64>) = sqlx::query_as(
            "select coalesce(is_forwarded, false), coalesce(is_automatic_forward, false), user_id from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1",
        )
        .bind(fixture.manual_forward_message_id)
        .fetch_one(fixture_pool)
        .await?;
    ensure!(manual_forward_sql == (true, false, Some(fixture.manual_forward_user_id)));
    let expected_deployed_bot_count: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where chat_id = -1001932061163 and user_id = 8907803505 and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false)",
        )
        .fetch_one(fixture_pool)
        .await?;
    let deployed_bot_count = call_object(
        client,
        "chat.count_messages",
        json!({"user_id": 8907803505_i64}),
    )
    .await?;
    ensure!(deployed_bot_count["count"] == expected_deployed_bot_count);
    // Scenario phase: compare public counts and identities with the independent SQL oracle.
    let recent = call_object(
        client,
        "chat.get_recent_messages",
        json!({"user_id": fixture.bot_user_id, "limit": 10}),
    )
    .await?;
    Ok(recent)
}

async fn assert_voice_sender_chat_and_missing_profile(
    client: &McpClient,
    fixture: &crate::support::fixtures::PublicProjectionRegression,
    fixture_pool: sqlx::PgPool,
    recent: serde_json::Value,
) -> Result<()> {
    // Scenario phase: verify transcript search and message-context projections.
    let voice = recent["messages"]
        .as_array()
        .and_then(|messages| {
            messages
                .iter()
                .find(|message| message["message_id"] == fixture.voice_message_id)
        })
        .context("voice fixture must be returned by recent messages")?;
    ensure!(voice["transcription"] == fixture.transcript_marker);
    ensure!(voice["media"]["voice"] == true);
    ensure!(voice["media"]["photo"] == false);

    let transcript = call_object(
        client,
        "chat.search_messages",
        json!({"query": fixture.transcript_marker, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(transcript["total_count"] == 1);
    ensure!(transcript["messages"][0]["message_id"] == fixture.voice_message_id);
    ensure!(transcript["messages"][0]["text"] == "[медиа без текста]");
    ensure!(transcript["messages"][0]["transcription"] == fixture.transcript_marker);
    ensure!(transcript["messages"][0]["media"]["voice"] == true);
    let transcript_count = call_object(
        client,
        "chat.count_messages",
        json!({"query": fixture.transcript_marker, "match_mode": "literal"}),
    )
    .await?;
    ensure!(transcript_count["count"] == 1);
    let transcript_context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": fixture.voice_message_id, "before": 0, "after": 0}),
    )
    .await?;
    ensure!(transcript_context["context"][0]["transcription"] == fixture.transcript_marker);
    ensure!(transcript_context["context"][0]["media"]["voice"] == true);
    let transcript_thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": fixture.voice_message_id}),
    )
    .await?;
    ensure!(
        transcript_thread["thread"]
            .as_array()
            .is_some_and(|thread| {
                thread.iter().any(|message| {
                    message["message_id"] == fixture.voice_message_id
                        && message["transcription"] == fixture.transcript_marker
                })
            })
    );
    ensure!(
        transcript_thread["thread"]
            .as_array()
            .is_some_and(|thread| {
                thread.iter().any(|message| {
                    message["message_id"] == fixture.voice_message_id
                        && message["media"]["voice"] == true
                })
            })
    );
    let interaction = call_object(
            client,
            "chat.get_user_interactions",
            json!({"first_user_id": fixture.bot_user_id, "second_user_id": fixture.missing_profile_user_id, "limit": 5}),
        )
        .await?;
    ensure!(
        interaction["interactions"]
            .as_array()
            .is_some_and(|interactions| {
                interactions.iter().any(|item| {
                    item["replied_to"]["message_id"] == fixture.voice_message_id
                        && item["replied_to"]["transcription"] == fixture.transcript_marker
                })
            })
    );
    ensure!(
        interaction["interactions"]
            .as_array()
            .is_some_and(|interactions| {
                interactions.iter().any(|item| {
                    item["replied_to"]["message_id"] == fixture.voice_message_id
                        && item["replied_to"]["media"]["voice"] == true
                })
            })
    );
    let transcript_full_text = call_object(
        client,
        "chat.search_messages",
        json!({"query": fixture.transcript_marker, "match_mode": "full_text", "limit": 5}),
    )
    .await?;
    ensure!(transcript_full_text["total_count"] == 1);
    let transcript_words = call_object(
        client,
        "chat.count_word_occurrences",
        json!({"query": "synthetic", "user_id": fixture.bot_user_id}),
    )
    .await?;
    ensure!(transcript_words["count"] == 2);

    let sender_chat = call_object(
        client,
        "chat.search_messages",
        json!({"query": fixture.sender_chat_marker, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(sender_chat["total_count"] == 1);
    ensure!(sender_chat["messages"][0]["message_id"] == fixture.sender_chat_message_id);
    ensure!(sender_chat["messages"][0]["user_id"].is_null());
    let sender_chat_recent =
        call_object(client, "chat.get_recent_messages", json!({"limit": 100})).await?;
    ensure!(
        sender_chat_recent["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.sender_chat_message_id
                        && message["user_id"].is_null()
                })
            })
    );
    let sender_chat_direct = call_object(
        client,
        "chat.get_message",
        json!({"message_id": fixture.sender_chat_message_id}),
    )
    .await?;
    ensure!(sender_chat_direct["found"] == true);
    ensure!(sender_chat_direct["message"]["user_id"].is_null());
    let sender_chat_context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": fixture.sender_chat_message_id, "before": 0, "after": 0}),
    )
    .await?;
    ensure!(sender_chat_context["context"][0]["message_id"] == fixture.sender_chat_message_id);
    ensure!(sender_chat_context["context"][0]["user_id"].is_null());
    let sender_chat_thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": fixture.sender_chat_message_id}),
    )
    .await?;
    ensure!(
        sender_chat_thread["thread"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.sender_chat_message_id
                        && message["user_id"].is_null()
                })
            })
    );
    let sender_chat_count = call_object(
        client,
        "chat.count_messages",
        json!({"query": fixture.sender_chat_marker, "match_mode": "literal"}),
    )
    .await?;
    ensure!(sender_chat_count["count"] == 1);

    let missing_profile = call_object(
        client,
        "chat.search_messages",
        json!({"query": fixture.missing_profile_marker, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(missing_profile["total_count"] == 1);
    ensure!(missing_profile["messages"][0]["message_id"] == fixture.missing_profile_message_id);
    let missing_profile_sql: (i64, i32, i64, String) = sqlx::query_as(
            "select chat_id, message_id, user_id, text from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1",
        )
        .bind(fixture.missing_profile_message_id)
        .fetch_one(&fixture_pool)
        .await?;
    ensure!(missing_profile_sql.0 == -1001932061163);
    ensure!(missing_profile_sql.1 == fixture.missing_profile_message_id);
    ensure!(missing_profile_sql.2 == fixture.missing_profile_user_id);
    ensure!(missing_profile_sql.3 == fixture.missing_profile_marker);
    ensure!(missing_profile["messages"][0]["user_id"] == missing_profile_sql.2);
    ensure!(missing_profile["messages"][0]["text"] == missing_profile_sql.3);
    let missing_profile_sql_count: i64 = query_scalar(
            "select count(*) from mcp_public.telegram_messages where chat_id = -1001932061163 and text = $1",
        )
        .bind(&fixture.missing_profile_marker)
        .fetch_one(&fixture_pool)
        .await?;
    fixture_pool.close().await;
    let missing_profile_count = call_object(
        client,
        "chat.count_messages",
        json!({"query": fixture.missing_profile_marker, "match_mode": "literal"}),
    )
    .await?;
    ensure!(missing_profile_sql_count == 1);
    ensure!(missing_profile_count["count"] == missing_profile_sql_count);
    let missing_profile_recent =
        call_object(client, "chat.get_recent_messages", json!({"limit": 100})).await?;
    ensure!(
        missing_profile_recent["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.missing_profile_message_id
                        && message["user_id"] == missing_profile_sql.2
                        && message["text"] == missing_profile_sql.3
                })
            })
    );
    let missing_profile_direct = call_object(
        client,
        "chat.get_message",
        json!({"message_id": fixture.missing_profile_message_id}),
    )
    .await?;
    ensure!(missing_profile_direct["found"] == true);
    ensure!(missing_profile_direct["message"]["user_id"] == missing_profile_sql.2);
    ensure!(missing_profile_direct["message"]["text"] == missing_profile_sql.3);
    let missing_profile_context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": fixture.missing_profile_message_id, "before": 0, "after": 0}),
    )
    .await?;
    ensure!(
        missing_profile_context["context"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.missing_profile_message_id
                        && message["user_id"] == missing_profile_sql.2
                        && message["text"] == missing_profile_sql.3
                })
            })
    );
    let missing_profile_thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": fixture.missing_profile_message_id}),
    )
    .await?;
    ensure!(
        missing_profile_thread["thread"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.missing_profile_message_id
                        && message["user_id"] == missing_profile_sql.2
                        && message["text"] == missing_profile_sql.3
                })
            })
    );
    Ok(())
}

async fn assert_forward_visibility(
    client: &McpClient,
    fixture: &crate::support::fixtures::PublicProjectionRegression,
) -> Result<()> {
    let auto_forward_hidden = call_object(
        client,
        "chat.search_messages",
        json!({"query": fixture.auto_forward_marker, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(auto_forward_hidden["total_count"] == 0);
    let auto_forward_visible = call_object(
            client,
            "chat.search_messages",
            json!({"query": fixture.auto_forward_marker, "match_mode": "literal", "include_forwards": true, "limit": 5}),
        )
        .await?;
    ensure!(auto_forward_visible["total_count"] == 1);
    ensure!(auto_forward_visible["messages"][0]["message_id"] == fixture.auto_forward_message_id);
    let auto_forward_default_count = call_object(
        client,
        "chat.count_messages",
        json!({"query": fixture.auto_forward_marker, "match_mode": "literal"}),
    )
    .await?;
    ensure!(auto_forward_default_count["count"] == 0);
    let auto_forward_included_count = call_object(
            client,
            "chat.count_messages",
            json!({"query": fixture.auto_forward_marker, "match_mode": "literal", "include_forwards": true}),
        )
        .await?;
    ensure!(auto_forward_included_count["count"] == 1);
    let auto_forward_default_recent =
        call_object(client, "chat.get_recent_messages", json!({"limit": 100})).await?;
    ensure!(
        !auto_forward_default_recent["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages
                    .iter()
                    .any(|message| message["message_id"] == fixture.auto_forward_message_id)
            })
    );
    let auto_forward_included_recent = call_object(
        client,
        "chat.get_recent_messages",
        json!({"limit": 100, "include_forwards": true}),
    )
    .await?;
    ensure!(
        auto_forward_included_recent["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages
                    .iter()
                    .any(|message| message["message_id"] == fixture.auto_forward_message_id)
            })
    );
    let auto_forward_direct = call_object(
        client,
        "chat.get_message",
        json!({"message_id": fixture.auto_forward_message_id}),
    )
    .await?;
    ensure!(auto_forward_direct["found"] == true);
    ensure!(auto_forward_direct["message"]["message_id"] == fixture.auto_forward_message_id);
    let auto_forward_context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": fixture.auto_forward_message_id, "before": 0, "after": 0}),
    )
    .await?;
    ensure!(auto_forward_context["context"][0]["message_id"] == fixture.auto_forward_message_id);
    let auto_forward_thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": fixture.auto_forward_message_id}),
    )
    .await?;
    ensure!(
        auto_forward_thread["thread"]
            .as_array()
            .is_some_and(|messages| {
                messages
                    .iter()
                    .any(|message| message["message_id"] == fixture.auto_forward_message_id)
            })
    );

    let manual_forward_default_count = call_object(
        client,
        "chat.count_messages",
        json!({"query": fixture.manual_forward_marker, "match_mode": "literal"}),
    )
    .await?;
    ensure!(manual_forward_default_count["count"] == 0);
    let manual_forward_included_count = call_object(
            client,
            "chat.count_messages",
            json!({"query": fixture.manual_forward_marker, "match_mode": "literal", "include_forwards": true}),
        )
        .await?;
    ensure!(manual_forward_included_count["count"] == 1);
    let manual_forward_default_search = call_object(
        client,
        "chat.search_messages",
        json!({"query": fixture.manual_forward_marker, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(manual_forward_default_search["total_count"] == 0);
    let manual_forward_included_search = call_object(
            client,
            "chat.search_messages",
            json!({"query": fixture.manual_forward_marker, "match_mode": "literal", "include_forwards": true, "limit": 5}),
        )
        .await?;
    ensure!(manual_forward_included_search["total_count"] == 1);
    ensure!(
        manual_forward_included_search["messages"][0]["message_id"]
            == fixture.manual_forward_message_id
    );
    ensure!(manual_forward_included_search["messages"][0]["is_forwarded"] == true);
    let manual_forward_default_recent = call_object(
        client,
        "chat.get_recent_messages",
        json!({"user_id": fixture.manual_forward_user_id, "limit": 100}),
    )
    .await?;
    ensure!(
        !manual_forward_default_recent["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages
                    .iter()
                    .any(|message| message["message_id"] == fixture.manual_forward_message_id)
            })
    );
    let manual_forward_included_recent = call_object(
        client,
        "chat.get_recent_messages",
        json!({"user_id": fixture.manual_forward_user_id, "limit": 100, "include_forwards": true}),
    )
    .await?;
    ensure!(
        manual_forward_included_recent["messages"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.manual_forward_message_id
                        && message["user_id"] == fixture.manual_forward_user_id
                        && message["is_forwarded"] == true
                })
            })
    );
    let manual_forward_direct = call_object(
        client,
        "chat.get_message",
        json!({"message_id": fixture.manual_forward_message_id}),
    )
    .await?;
    ensure!(manual_forward_direct["found"] == true);
    ensure!(manual_forward_direct["message"]["is_forwarded"] == true);
    let manual_forward_context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": fixture.manual_forward_message_id, "before": 0, "after": 0}),
    )
    .await?;
    ensure!(manual_forward_context["context"][0]["is_forwarded"] == true);
    let manual_forward_thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": fixture.manual_forward_message_id}),
    )
    .await?;
    ensure!(
        manual_forward_thread["thread"]
            .as_array()
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == fixture.manual_forward_message_id
                        && message["is_forwarded"] == true
                })
            })
    );
    assert_hidden_message_not_visible(
        client,
        fixture.spam_user_id,
        fixture.spam_message_id,
        &fixture.spam_marker,
    )
    .await?;
    assert_hidden_message_not_visible(
        client,
        fixture.deleted_user_id,
        fixture.deleted_message_id,
        &fixture.deleted_marker,
    )
    .await?;
    Ok(())
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn disposable_mcp_sensitive_structured_content_stays_private() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_timeout("sensitive structured Telegram content privacy", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to a disposable local database")?;
        let chat_id = -1001932061163_i64;
        let user_id = 9_999_991_001_i64;
        let message_ids = (0..12)
            .map(|_| unique_public_fixture_message_id())
            .collect::<Vec<_>>();
        ensure!(message_ids.iter().collect::<BTreeSet<_>>().len() == 12);
        let cases = vec![
            (
                "contact",
                json!({
                    "phone_number": "+19990000001",
                    "first_name": "Private contact",
                    "vcard": "BEGIN:VCARD\\nFN:fixture-contact-secret\\nEND:VCARD"
                }),
                vec!["+19990000001", "fixture-contact-secret"],
            ),
            (
                "location",
                json!({"longitude": 179.123456, "latitude": 89.654321, "horizontal_accuracy": 3.5}),
                vec!["179.123456", "89.654321"],
            ),
            (
                "venue",
                json!({
                    "location": {"longitude": 10.123456, "latitude": 20.654321},
                    "title": "fixture-venue-secret",
                    "address": "fixture-venue-address-secret"
                }),
                vec!["fixture-venue-secret", "fixture-venue-address-secret"],
            ),
            (
                "dice",
                json!({"emoji": "🎰", "value": 64}),
                vec!["🎰"],
            ),
            (
                "game",
                json!({
                    "title": "fixture-game-secret",
                    "description": "fixture-game-description-secret",
                    "photo": [{
                        "file_id": "fixture-game-file-secret",
                        "file_unique_id": "fixture-game-file-unique-secret",
                        "width": 320,
                        "height": 240,
                        "file_size": 1024
                    }]
                }),
                vec!["fixture-game-secret", "fixture-game-description-secret", "fixture-game-file-secret"],
            ),
            (
                "paid_media",
                json!({
                    "star_count": 999999937,
                    "paid_media": [
                        {"type": "preview", "width": 640, "height": 480, "duration": 3},
                        {"type": "photo", "photo": [{
                            "file_id": "paid-media-file-secret",
                            "file_unique_id": "paid-media-photo-unique-secret",
                            "width": 320,
                            "height": 240,
                            "file_size": 2048
                        }]},
                        {"type": "live_photo", "live_photo": {
                            "file_id": "paid-media-live-file-secret",
                            "file_unique_id": "paid-media-live-unique-secret",
                            "width": 320,
                            "height": 240,
                            "duration": 2,
                            "photo": [{
                                "file_id": "paid-media-live-photo-secret",
                                "file_unique_id": "paid-media-live-photo-unique-secret",
                                "width": 320,
                                "height": 240,
                                "file_size": 1024
                            }]
                        }},
                        {"type": "video", "video": {
                            "file_id": "paid-media-video-file-secret",
                            "file_unique_id": "paid-media-video-unique-secret",
                            "file_size": 4096,
                            "width": 640,
                            "height": 480,
                            "duration": 4,
                            "mime_type": "video/mp4"
                        }}
                    ]
                }),
                vec![
                    "paid-media-file-secret",
                    "paid-media-photo-unique-secret",
                    "paid-media-live-file-secret",
                    "paid-media-live-unique-secret",
                    "paid-media-live-photo-secret",
                    "paid-media-video-file-secret",
                    "paid-media-video-unique-secret",
                    "999999937"
                ],
            ),
            (
                "checklist",
                json!({
                    "title": "checklist-private-title",
                    "tasks": [{"id": 17, "text": "checklist-private-task"}]
                }),
                vec!["checklist-private-title", "checklist-private-task"],
            ),
            (
                "story",
                json!({
                    "id": 987654321,
                    "chat": {"id": -1001932061163_i64, "type": "supergroup", "title": "story-private-chat"}
                }),
                vec!["987654321", "story-private-chat"],
            ),
            (
                "widget",
                json!({
                    "id": "widget-private-id",
                    "html": "<div>widget-private-html</div>",
                    "public_data": "widget-private-public-data",
                    "chat_data": "widget-private-chat-data"
                }),
                vec![
                    "widget-private-id",
                    "widget-private-html",
                    "widget-private-public-data",
                    "widget-private-chat-data"
                ],
            ),
            (
                "migrate_to_chat_id",
                json!(-1001999999999_i64),
                vec!["-1001999999999"],
            ),
            (
                "future_message_feature",
                json!({"private_marker":"opaque-future-message-payload"}),
                vec!["opaque-future-message-payload"],
            ),
            (
                "future_content_kind",
                json!({"private_marker":"opaque-future-kind-payload"}),
                vec!["opaque-future-kind-payload"],
            ),
        ];
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let mut inserted_ids = Vec::new();
        let scenario = async {
            for ((kind, payload, _), message_id) in cases.iter().zip(&message_ids) {
                let mut raw_json = json!({
                    "message_id": message_id,
                    "date": 1_700_000_000,
                    "chat": {"id": chat_id, "type": "supergroup"},
                    "from": {"id": user_id, "is_bot": false, "first_name": "Fixture user"}
                });
                if *kind == "future_message_feature" {
                    raw_json["text"] = json!("known text remains searchable");
                    raw_json[*kind] = payload.clone();
                } else {
                    raw_json[*kind] = payload.clone();
                }
                if matches!(
                    *kind,
                    "paid_media"
                        | "checklist"
                        | "story"
                        | "widget"
                        | "migrate_to_chat_id"
                        | "future_message_feature"
                        | "future_content_kind"
                ) {
                    let typed: Message = serde_json::from_value(raw_json.clone())
                        .with_context(|| {
                            format!("{kind} fixture must deserialize as a Bot API Message")
                        })?;
                    if *kind == "future_content_kind" {
                        let teloxide::types::MessageKind::Unknown(raw) = &typed.kind else {
                            bail!("unrecognized future content must use MessageKind::Unknown");
                        };
                        ensure!(
                            raw.content().get("future_content_kind") == Some(payload),
                            "future content-kind payload must survive typed deserialization"
                        );
                    } else {
                        let MessageKind::Common(common) = &typed.kind else {
                            bail!("{kind} fixture must use MessageKind::Common");
                        };
                        if *kind == "future_message_feature" {
                            ensure!(
                                common.api_kwargs.get("future_message_feature") == Some(payload),
                                "future additive payload must survive typed deserialization"
                            );
                        }
                        let expected_media_kind = match *kind {
                            "paid_media" => "PaidMedia",
                            "checklist" => "Checklist",
                            "story" => "Story",
                            "widget" => "Widget",
                            "migrate_to_chat_id" => "Migration",
                            "future_message_feature" => "Text",
                            _ => unreachable!(),
                        };
                        if *kind != "future_message_feature" {
                        let debug_media = format!("{:?}", common.media_kind);
                        ensure!(
                            debug_media.starts_with(expected_media_kind),
                            "{kind} fixture must select MediaKind::{expected_media_kind}"
                        );
                        }
                        if *kind == "paid_media" {
                            let teloxide::types::MediaKind::PaidMedia(paid_media) = &common.media_kind
                            else {
                                bail!("paid-media fixture must use MediaKind::PaidMedia");
                            };
                            ensure!(
                                paid_media.paid_media.star_count == 999_999_937
                                    && paid_media.paid_media.paid_media.len() == 4,
                                "paid-media preview/photo/live-photo/video variants must deserialize"
                            );
                        }
                    }
                    raw_json = serde_json::to_value(typed)?;
                    if *kind == "future_message_feature" {
                        ensure!(
                            raw_json["future_message_feature"] == *payload,
                            "future additive payload must survive stored-message serialization"
                        );
                    }
                    if *kind == "future_content_kind" {
                        ensure!(
                            raw_json["future_content_kind"] == *payload,
                            "future content-kind payload must survive stored-message serialization"
                        );
                    }
                }
                sqlx::query(
                    "insert into telegram_messages (chat_id, message_id, user_id, raw_json) values ($1, $2, $3, $4)",
                )
                .bind(chat_id)
                .bind(message_id)
                .bind(user_id)
                .bind(sqlx::types::Json(raw_json))
                .execute(&pool)
                .await?;
                inserted_ids.push(*message_id);
            }

            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", "nedonews")
                .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
                .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
            let mut client = ().serve(TokioChildProcess::new(command)?).await?;
            let mut outputs = Vec::new();
            for (message_id, (kind, _, _)) in message_ids.iter().zip(&cases) {
                let row = raw_mcp_call(
                    &mut client,
                    "db.fetch_row",
                    json!({
                        "table": "telegram_messages",
                        "key": {"chat_id": chat_id, "message_id": message_id},
                        "columns": ["chat_id", "message_id", "text", "user_id"]
                    }),
                )
                .await?;
                let message = raw_mcp_call(
                    &mut client,
                    "chat.get_message",
                    json!({"message_id": message_id}),
                )
                .await?;
                ensure!(message["found"] == true);
                ensure!(message["message"]["message_id"] == json!(message_id));
                ensure!(row["row"]["message_id"] == json!(message_id));
                ensure!(
                    !row["row"].as_object().is_some_and(|row| row.contains_key(*kind)),
                    "public generic row must not expose a typed {kind} payload"
                );
                outputs.push(json!({"row": row, "message": message}));
            }
            let recent = raw_mcp_call(
                &mut client,
                "chat.get_recent_messages",
                json!({"user_id": user_id, "limit": 100}),
            )
            .await?;
            let context = raw_mcp_call(
                &mut client,
                "chat.get_message_context",
                json!({"message_id": message_ids[0], "before": 10, "after": 10}),
            )
            .await?;
            let thread = raw_mcp_call(
                &mut client,
                "chat.get_reply_thread",
                json!({"message_id": message_ids[0]}),
            )
            .await?;
            ensure!(
                recent["messages"].as_array().is_some_and(|messages| message_ids.iter().all(|message_id| {
                    messages.iter().any(|message| message["message_id"] == json!(message_id))
                })),
                "recent-message output must retain all scoped structured-content messages"
            );
            for messages in [context["context"].as_array(), thread["thread"].as_array()] {
                ensure!(
                    messages.is_some_and(|messages| messages.iter().any(|message| {
                        message["message_id"] == json!(message_ids[0])
                    })),
                    "context and thread must retain the selected structured-content message"
                );
            }
            outputs.push(json!({"recent": recent, "context": context, "thread": thread}));
            let serialized = serde_json::to_string(&outputs)?;
            for (kind, _, private_markers) in &cases {
                ensure!(
                    !serialized.contains(kind),
                    "private message kind leaked through MCP: {kind}"
                );
                for marker in private_markers {
                    ensure!(
                        !serialized.contains(marker),
                        "private {kind} payload value leaked through MCP"
                    );
                }
            }
            ensure!(!serialized.contains("raw_json"));
            client.close().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let cleanup = sqlx::query(
            "delete from telegram_messages where chat_id = $1 and message_id = any($2)",
        )
        .bind(chat_id)
        .bind(&inserted_ids)
        .execute(&pool)
        .await;
        let cleanup = cleanup?;
        pool.close().await;
        ensure!(
            cleanup.rows_affected() == inserted_ids.len() as u64,
            "all disposable structured-content rows must be removed"
        );
        scenario
    })
    .await
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn disposable_service_event_variants_remain_typed_and_private() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_timeout("typed service-event privacy", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to a disposable local database")?;
        let mut config = Config::from_env()?;
        config.community.moderation.enabled = false;
        config.community.moderation.qr_evidence_enabled = false;
        config.chat_retrieval_embeddings_enabled = false;
        let chat_id = config.discussion_chat_id;
        let cases = vec![
            ("new_chat_members", json!([{"id":777000111,"is_bot":false,"first_name":"fixture-new-member-private"}]), "fixture-new-member-private"),
            ("left_chat_member", json!({"id":777000112,"is_bot":false,"first_name":"fixture-left-member-private"}), "fixture-left-member-private"),
            ("new_chat_title", json!("fixture-chat-title-private"), "fixture-chat-title-private"),
            ("new_chat_photo", json!([{"file_id":"fixture-chat-photo-file-private","file_unique_id":"fixture-chat-photo-unique-private","width":1,"height":1}]), "fixture-chat-photo-file-private"),
            ("delete_chat_photo", json!(true), "delete_chat_photo"),
            ("group_chat_created", json!(true), "group_chat_created"),
            ("supergroup_chat_created", json!(true), "supergroup_chat_created"),
            ("channel_chat_created", json!(true), "channel_chat_created"),
            ("connected_website", json!("fixture-website-private.example"), "fixture-website-private.example"),
            ("dice", json!({"emoji":"🎲","value":6}), "🎲"),
            ("forum_topic_closed", json!({}), "forum_topic_closed"),
            ("web_app_data", json!({"data":"fixture-webapp-payload-private","button_text":"fixture-webapp-button-private"}), "fixture-webapp-payload-private"),
            ("message_auto_delete_timer_changed", json!({"message_auto_delete_time":321}), "message_auto_delete_time"),
            ("chat_shared", json!({"request_id":17,"chat_id":-1001999999917_i64,"title":"fixture-shared-chat-private"}), "fixture-shared-chat-private"),
            ("users_shared", json!({"request_id":18,"users":[{"user_id":999999111,"first_name":"fixture-shared-user-private"}]}), "fixture-shared-user-private"),
            ("boost_added", json!({"boost_count":3}), "boost_count"),
            ("paid_messages_waived", json!({}), "paid_messages_waived"),
            ("community_chat_joined", json!({"community":{"id":19,"name":"fixture-community-private"}}), "fixture-community-private"),
            ("community_chat_removed", json!({}), "community_chat_removed"),
            ("forum_topic_created", json!({"name":"fixture-topic-private","icon_color":9367192}), "fixture-topic-private"),
            ("video_chat_scheduled", json!({"start_date":1_700_000_100}), "video_chat_scheduled"),
            ("video_chat_started", json!({}), "video_chat_started"),
            ("video_chat_ended", json!({"duration":321}), "video_chat_ended"),
            ("video_chat_participants_invited", json!({"users":[{"id":999999112,"is_bot":false,"first_name":"fixture-video-invite-private"}]}), "fixture-video-invite-private"),
            ("write_access_allowed", json!({"web_app_name":"fixture-write-access-private"}), "fixture-write-access-private"),
            ("community_chat_added", json!({"community":{"id":20,"name":"fixture-community-added-private"}}), "fixture-community-added-private"),
            ("forum_topic_edited", json!({"name":"fixture-topic-edit-private"}), "fixture-topic-edit-private"),
            ("forum_topic_reopened", json!({}), "forum_topic_reopened"),
            ("general_forum_topic_hidden", json!({}), "general_forum_topic_hidden"),
            ("general_forum_topic_unhidden", json!({}), "general_forum_topic_unhidden"),
            ("poll_option_added", json!({"option_persistent_id":"fixture-option-added-private","option_text":"fixture-option-text-private"}), "fixture-option-text-private"),
            ("poll_option_deleted", json!({"option_persistent_id":"fixture-option-deleted-private","option_text":"fixture-option-deleted-text-private"}), "fixture-option-deleted-text-private"),
            ("direct_message_price_changed", json!({"are_direct_messages_enabled":true,"direct_message_star_count":37}), "direct_message_star_count"),
            ("paid_message_price_changed", json!({"paid_message_star_count":38}), "paid_message_star_count"),
            ("proximity_alert_triggered", json!({"traveler":{"id":999999113,"is_bot":false,"first_name":"fixture-traveler-private"},"watcher":{"id":999999114,"is_bot":false,"first_name":"fixture-watcher-private"},"distance":39}), "fixture-traveler-private"),
            ("chat_owner_left", json!({"new_owner":{"id":999999115,"is_bot":false,"first_name":"fixture-new-owner-private"}}), "fixture-new-owner-private"),
            ("chat_owner_changed", json!({"new_owner":{"id":999999116,"is_bot":false,"first_name":"fixture-owner-changed-private"}}), "fixture-owner-changed-private"),
            ("checklist_tasks_done", json!({"marked_as_done_task_ids":[41]}), "marked_as_done_task_ids"),
            ("checklist_tasks_added", json!({"tasks":[]}), "checklist_tasks_added"),
            ("managed_bot_created", json!({"bot":{"id":999999117,"is_bot":true,"first_name":"fixture-managed-bot-private"}}), "fixture-managed-bot-private"),
            ("invoice", json!({"title":"fixture-invoice-private","description":"fixture-description-private","start_parameter":"fixture-start-private","currency":"XTR","total_amount":42}), "fixture-invoice-private"),
            ("pinned_message", json!({"message_id":43,"date":1_700_000_043,"chat":{"id":-1001932061163_i64,"type":"supergroup"},"text":"fixture-pinned-message-private"}), "fixture-pinned-message-private"),
            ("successful_payment", json!({"currency":"XTR","total_amount":44,"invoice_payload":"fixture-payment-payload-private","telegram_payment_charge_id":"fixture-telegram-charge-private","provider_payment_charge_id":"fixture-provider-charge-private"}), "fixture-payment-payload-private"),
            ("refunded_payment", json!({"currency":"XTR","total_amount":45,"invoice_payload":"fixture-refund-payload-private","telegram_payment_charge_id":"fixture-refund-charge-private"}), "fixture-refund-payload-private"),
            ("giveaway", json!({"chats":[{"id":-1001932061163_i64,"type":"supergroup"}],"winners_selection_date":1_700_000_046,"winner_count":1,"only_new_members":false,"has_public_winners":true}), "giveaway"),
            ("giveaway_created", json!({}), "giveaway_created"),
            ("giveaway_completed", json!({"winner_count":1}), "giveaway_completed"),
            ("giveaway_winners", json!({"chat":{"id":-1001932061163_i64,"type":"supergroup"},"giveaway_message_id":47,"winners_selection_date":1_700_000_047,"winner_count":1,"winners":[{"id":999999118,"is_bot":false,"first_name":"fixture-giveaway-winner-private"}]}), "fixture-giveaway-winner-private"),
            ("suggested_post_approved", json!({"send_date":1_700_000_048,"price":{"currency":"XTR","amount":5}}), "suggested_post_approved"),
            ("suggested_post_approval_failed", json!({"price":{"currency":"XTR","amount":5}}), "suggested_post_approval_failed"),
            ("suggested_post_declined", json!({"comment":"fixture-suggested-post-private"}), "fixture-suggested-post-private"),
            ("suggested_post_paid", json!({"currency":"XTR","amount":5}), "suggested_post_paid"),
            ("suggested_post_refunded", json!({"reason":"post_deleted"}), "suggested_post_refunded"),
            ("chat_background_set", json!({"type":{"type":"chat_theme","theme_name":"fixture-background-private"}}), "fixture-background-private"),
            ("gift", json!({"gift":{"id":"fixture-gift-id-private","star_count":5,"sticker":{"file_id":"fixture-gift-file-private","file_unique_id":"fixture-gift-unique-private","file_size":1,"width":1,"height":1,"type":"regular","is_animated":false,"is_video":false}}}), "fixture-gift-file-private"),
            ("unique_gift", json!({"gift":{"base_name":"fixture-unique-gift-private","name":"fixture-unique-gift-name-private","number":1,"model":{"name":"model","sticker":{"file_id":"fixture-unique-sticker-private","file_unique_id":"fixture-unique-sticker-unique","file_size":1,"width":1,"height":1,"type":"regular","is_animated":false,"is_video":false},"rarity_per_mille":1},"symbol":{"name":"symbol","sticker":{"file_id":"fixture-unique-symbol-private","file_unique_id":"fixture-unique-symbol-unique","file_size":1,"width":1,"height":1,"type":"regular","is_animated":false,"is_video":false},"rarity_per_mille":1},"backdrop":{"name":"backdrop","colors":{"center_color":1,"edge_color":2,"symbol_color":3,"text_color":4},"rarity_per_mille":1}},"origin":"upgrade"}), "fixture-unique-gift-private"),
            ("ton_wallet_transfer", json!({"transaction_id":"fixture-ton-tx-private","peer_address":"fixture-ton-peer-private","amount":"12345","comment":"fixture-ton-comment-private"}), "fixture-ton-tx-private"),
            ("passport_data", json!({"data":[{"hash":"fixture-passport-hash-private","email":"fixture-passport-email-private"}],"credentials":{"data":"fixture-passport-data-private","hash":"fixture-passport-credentials-hash-private","secret":"fixture-passport-secret-private"}}), "fixture-passport-email-private"),
        ];
        let expected_service_variants = include_str!("../../docs/MCP_TELEGRAM_CONTENT_INVENTORY.csv")
            .lines()
            .skip(1)
            .filter_map(|line| {
                let mut columns = line.splitn(4, ',');
                let family = columns.next()?;
                let variant = columns.next()?;
                let disposition = columns.next()?;
                (family == "MessageKind"
                    && disposition == "private_raw_only"
                    && variant != "Unknown")
                    .then_some(variant)
            })
            .collect::<BTreeSet<_>>();
        let actual_service_variants = cases
            .iter()
            .map(|(field, _, _)| match *field {
                "boost_added" => "ChatBoostAdded".to_owned(),
                "pinned_message" => "Pinned".to_owned(),
                "chat_background_set" => "ChatBackground".to_owned(),
                "gift" => "GiftInfo".to_owned(),
                "unique_gift" => "UniqueGiftInfo".to_owned(),
                field => to_upper_camel(field),
            })
            .collect::<BTreeSet<_>>();
        let expected_service_variants = expected_service_variants
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        ensure!(
            actual_service_variants == expected_service_variants,
            "service-event fixture mismatch: missing {:?}, extra {:?}",
            expected_service_variants
                .difference(&actual_service_variants)
                .collect::<Vec<_>>(),
            actual_service_variants
                .difference(&expected_service_variants)
                .collect::<Vec<_>>()
        );
        let message_ids = (0..cases.len())
            .map(|_| unique_public_fixture_message_id())
            .collect::<Vec<_>>();
        let created_at = chrono::Utc::now();
        let recent_windows = (0..cases.len())
            .map(|index| created_at + chrono::Duration::seconds(index as i64 * 5))
            .collect::<Vec<_>>();
        ensure!(message_ids.iter().collect::<BTreeSet<_>>().len() == cases.len());
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let mut inserted_ids = Vec::new();
        let scenario = async {
            for (index, ((field, payload, _), message_id)) in
                cases.iter().zip(&message_ids).enumerate()
            {
                let mut raw = json!({
                    "message_id": message_id,
                    "date": 2_000_000_000 + index as i64,
                    "chat": {"id": chat_id, "type": "supergroup"},
                    "sender_chat": {"id": chat_id, "type": "channel", "title": "fixture-anonymous-sender-private"}
                });
                raw[*field] = payload.clone();
                let update: Update = serde_json::from_value(json!({
                    "update_id": message_id,
                    "message": raw
                }))
                    .with_context(|| format!("{field} fixture must deserialize as Message"))?;
                let UpdateKind::Message(typed) = update.kind else {
                    bail!("{field} fixture must route through UpdateKind::Message");
                };
                let debug = format!("{:?}", typed.kind);
                let expected_variant = match *field {
                    "boost_added" => "ChatBoostAdded".to_owned(),
                    "pinned_message" => "Pinned".to_owned(),
                    "chat_background_set" => "ChatBackground".to_owned(),
                    _ => to_upper_camel(field),
                };
                ensure!(debug.starts_with(&expected_variant), "{field} must deserialize to its typed MessageKind variant, got {debug}");
                let canonical = serde_json::to_value(&typed)?;
                let round_tripped: Message = serde_json::from_value(canonical.clone())
                    .with_context(|| format!("{field} fixture must deserialize after canonical serialization"))?;
                ensure!(
                    serde_json::to_value(&round_tripped)? == canonical,
                    "{field} fixture must preserve its canonical typed representation"
                );
                inserted_ids.push(*message_id);
                let outcome = tg_ai_bot_teloxide::features::ingest::ingest_message(
                    &pool, &typed, &config,
                )
                .await
                .with_context(|| format!("{field} fixture must pass production ingest"))?;
                ensure!(outcome.was_persisted(), "{field} fixture must be persisted by production ingest");
            }
            for (message_id, created_at) in message_ids.iter().zip(&recent_windows) {
                sqlx::query("update telegram_messages set created_at = $3 where chat_id = $1 and message_id = $2")
                    .bind(chat_id)
                    .bind(message_id)
                    .bind(created_at)
                    .execute(&pool)
                    .await?;
            }

            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", "nedonews")
                .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
                .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
            let mut client = ().serve(TokioChildProcess::new(command)?).await?;
            let mut outputs = Vec::new();
            for (message_id, (field, _, _)) in message_ids.iter().zip(&cases) {
                let result = raw_mcp_call(
                    &mut client,
                    "chat.get_message",
                    json!({"message_id": message_id}),
                )
                .await?;
                ensure!(result["found"] == true, "service message {field} must be readable");
                ensure!(result["message"]["message_id"] == json!(message_id));
                outputs.push(result);

                let row = raw_mcp_call(
                    &mut client,
                    "db.fetch_row",
                    json!({
                        "table": "telegram_messages",
                        "key": {"chat_id": chat_id, "message_id": message_id},
                        "columns": ["chat_id", "message_id"]
                    }),
                )
                .await?;
                ensure!(row["row"]["message_id"] == json!(message_id));
                ensure!(!row["row"].as_object().is_some_and(|fields| fields.contains_key("raw_json")));
                outputs.push(row);

                let context = raw_mcp_call(
                    &mut client,
                    "chat.get_message_context",
                    json!({"message_id": message_id, "before": 0, "after": 0}),
                )
                .await?;
                ensure!(context["context"].as_array().is_some_and(|messages| messages.iter().any(|message| message["message_id"] == json!(message_id))));
                outputs.push(context);

                let thread = raw_mcp_call(
                    &mut client,
                    "chat.get_reply_thread",
                    json!({"message_id": message_id}),
                )
                .await?;
                ensure!(thread["thread"].as_array().is_some_and(|messages| messages.iter().any(|message| message["message_id"] == json!(message_id))));
                outputs.push(thread);
            }
            for ((message_id, (field, _, _)), created_at) in
                message_ids.iter().zip(&cases).zip(&recent_windows)
            {
                let recent = raw_mcp_call(
                    &mut client,
                    "chat.get_recent_messages",
                    json!({
                        "date_from": (*created_at - chrono::Duration::seconds(1)).to_rfc3339(),
                        "date_to": (*created_at + chrono::Duration::seconds(1)).to_rfc3339(),
                        "limit": 50
                    }),
                )
                .await?;
                ensure!(recent["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| message["message_id"] == json!(message_id))
                }), "recent MCP page must include service event {field}");
                outputs.push(recent);
            }
            let serialized = serde_json::to_string(&outputs)?;
            for (_, _, marker) in &cases {
                ensure!(!serialized.contains(marker), "private service-event value leaked: {marker}");
            }
            ensure!(!serialized.contains("fixture-anonymous-sender-private"));
            ensure!(!serialized.contains("raw_json"));
            client.close().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let cleanup = sqlx::query(
            "delete from telegram_messages where chat_id = $1 and message_id = any($2)",
        )
        .bind(chat_id)
        .bind(&inserted_ids)
        .execute(&pool)
        .await;
        let cleanup = cleanup?;
        pool.close().await;
        ensure!(cleanup.rows_affected() == inserted_ids.len() as u64, "all disposable service-event rows must be removed");
        scenario
    })
    .await
}
use rmcp::ServiceExt;
