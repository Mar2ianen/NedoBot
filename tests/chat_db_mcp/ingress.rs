use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_timeout};
use crate::support::fixtures::{
    unique_message_id, unique_public_fixture_message_id, unique_user_id,
};
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use rmcp::transport::TokioChildProcess;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use teloxide::Bot;
use teloxide::types::MessageKind;
use teloxide::types::ParseMode;
use teloxide::types::Update;
use teloxide::types::UpdateKind;
use tg_ai_bot_teloxide::config::Config;
use tg_ai_bot_teloxide::state::AppState;
use tg_ai_bot_teloxide::telegram::updates;

#[ignore = "requires a migrated disposable TEST_DATABASE_URL and local MCP binary"]
#[tokio::test]
async fn disposable_update_ingress_roundtrips_through_official_mcp_client() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    let database_url = std::env::var("TEST_DATABASE_URL")
        .context("TEST_DATABASE_URL must point to the disposable test database")?;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&database_url)
        .await?;
    let mut config = Config::from_env()?;
    config.community.moderation.enabled = false;
    config.community.moderation.qr_evidence_enabled = false;
    config.chat_retrieval_embeddings_enabled = false;
    let chat_id = config.discussion_chat_id;
    let source_channel_id = config.source_channel_id;
    let user_id = unique_user_id();
    let message_id = unique_message_id();
    let update_id = unique_message_id();
    let edited_update_id = unique_message_id();
    let marker = format!("update-ingress-mcp-{}", uuid::Uuid::new_v4());
    let edited_marker = format!("edited-update-ingress-mcp-{}", uuid::Uuid::new_v4());

    let scenario = async {
        let update: Update = serde_json::from_value(json!({
            "update_id": update_id,
            "message": {
                "message_id": message_id,
                "date": 1_700_000_000,
                "chat": {"id": chat_id, "type": "supergroup", "title": "Disposable test"},
                "from": {"id": user_id, "is_bot": true, "first_name": "Disposable bot"},
                "text": marker.clone(),
                "entities": [{"type": "bold", "offset": 0, "length": 6}]
            }
        }))?;
        let UpdateKind::Message(message) = update.kind else {
            bail!("Bot API Update must deserialize to UpdateKind::Message");
        };
        let outcome =
            tg_ai_bot_teloxide::features::ingest::ingest_message(&pool, &message, &config).await?;
        ensure!(outcome.was_persisted(), "managed Update must be ingested");

        let edited_update: Update = serde_json::from_value(json!({
            "update_id": edited_update_id,
            "edited_message": {
                "message_id": message_id,
                "date": 1_700_000_000,
                "edit_date": 1_700_000_100,
                "chat": {"id": chat_id, "type": "supergroup", "title": "Disposable test"},
                "from": {"id": user_id, "is_bot": true, "first_name": "Disposable bot"},
                "text": edited_marker.clone(),
                "entities": [{"type": "bold", "offset": 0, "length": 6}]
            }
        }))?;
        let UpdateKind::EditedMessage(edited_message) = edited_update.kind else {
            bail!("Bot API Update must deserialize to UpdateKind::EditedMessage");
        };
        let edit_outcome = tg_ai_bot_teloxide::db::telegram::save_edited_telegram_message(
            &pool,
            &edited_message,
            &config,
        )
        .await?;
        ensure!(
            !edit_outcome.inserted,
            "edited Update must update the already ingested message"
        );

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", &config.community.instance.id)
            .env("MCP_DISCUSSION_CHAT_ID", chat_id.to_string())
            .env("MCP_SOURCE_CHANNEL_ID", source_channel_id.to_string());
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;

        let message_result = raw_mcp_call(
            &mut client,
            "chat.get_message",
            json!({"message_id": message_id}),
        )
        .await?;
        ensure!(message_result["found"] == true);
        ensure!(message_result["message"]["message_id"] == message_id);
        ensure!(message_result["message"]["user_id"] == user_id);
        ensure!(message_result["message"]["text"] == edited_marker);
        let edited_search = raw_mcp_call(
            &mut client,
            "chat.search_messages",
            json!({"query": edited_marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        ensure!(edited_search["messages"].as_array().is_some_and(|messages| {
            messages.len() == 1 && messages[0]["message_id"] == message_id
        }));
        let old_text_search = raw_mcp_call(
            &mut client,
            "chat.search_messages",
            json!({"query": marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        ensure!(old_text_search["messages"].as_array().is_some_and(Vec::is_empty));
        let public_row = raw_mcp_call(
            &mut client,
            "db.fetch_row",
            json!({
                "table": "telegram_messages",
                "key": {"chat_id": chat_id, "message_id": message_id},
                "columns": ["chat_id", "message_id", "user_id", "telegram_text_entities"]
            }),
        )
        .await?;
        ensure!(public_row["row"]["message_id"] == message_id);
        ensure!(public_row["row"]["telegram_text_entities"][0]["type"] == "bold");
        ensure!(!serde_json::to_string(&public_row)?.contains("raw_json"));
        let edit_history: (i64, i64) = sqlx::query_as(
            "select count(*), max(edit_count)::bigint from telegram_message_edits e join telegram_messages m using (chat_id, message_id) where e.chat_id = $1 and e.message_id = $2",
        )
        .bind(chat_id)
        .bind(message_id)
        .fetch_one(&pool)
        .await?;
        ensure!(edit_history == (1, 1), "one Update edit must create one history row and increment edit_count once");
        client.close().await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;

    let cleanup = async {
        query("delete from telegram_message_edits where chat_id = $1 and message_id = $2")
            .bind(chat_id)
            .bind(message_id)
            .execute(&pool)
            .await?;
        query("delete from telegram_messages where chat_id = $1 and message_id = $2")
            .bind(chat_id)
            .bind(message_id)
            .execute(&pool)
            .await?;
        query("delete from telegram_chat_users where chat_id = $1 and telegram_user_id = $2")
            .bind(chat_id)
            .bind(user_id)
            .execute(&pool)
            .await?;
        query("delete from telegram_user_profiles where telegram_user_id = $1")
            .bind(user_id)
            .execute(&pool)
            .await?;
        let remaining: (i64, i64, i64, i64) = sqlx::query_as(
            "select (select count(*) from telegram_messages where chat_id = $1 and message_id = $2), (select count(*) from telegram_message_edits where chat_id = $1 and message_id = $2), (select count(*) from telegram_chat_users where chat_id = $1 and telegram_user_id = $3), (select count(*) from telegram_user_profiles where telegram_user_id = $3)",
        )
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .fetch_one(&pool)
        .await?;
        ensure!(
            remaining == (0, 0, 0, 0),
            "Update ingress fixture and edit history must be fully removed"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    pool.close().await;
    cleanup?;
    scenario
}

#[ignore = "requires a migrated disposable TEST_DATABASE_URL and local MCP binary"]
#[tokio::test]
async fn disposable_reaction_and_member_updates_reach_handlers_postgres_and_mcp() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_timeout("reaction and membership update persistence", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the disposable test database")?;
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect(&database_url)
            .await?;
        let mut config = Config::from_env()?;
        config.community.moderation.enabled = false;
        config.community.moderation.qr_evidence_enabled = false;
        config.chat_retrieval_embeddings_enabled = false;
        for chat in config.community.chats.values_mut() {
            chat.welcome_message = None;
            chat.farewell_message = None;
        }
        let chat_id = config.discussion_chat_id;
        let source_channel_id = config.source_channel_id;
        let instance_id = config.community.instance.id.clone();
        let reaction_message_id = unique_message_id();
        let actor_user_id = unique_user_id();
        let member_user_id = unique_user_id();
        ensure!(actor_user_id != member_user_id);

        let scenario = async {
            let state = AppState::new(pool.clone(), config);
            let bot = Bot::new("123456:fixture-token").parse_mode(ParseMode::Html);

            let reaction_update: Update = serde_json::from_value(json!({
                "update_id": unique_message_id(),
                "message_reaction": {
                    "chat": {"id": chat_id, "type": "supergroup", "title": "Disposable"},
                    "message_id": reaction_message_id,
                    "user": {"id": actor_user_id, "is_bot": false, "first_name": "Reaction fixture"},
                    "date": 1_700_000_101,
                    "old_reaction": [{"type":"emoji","emoji":"👍"}],
                    "new_reaction": [{"type":"custom_emoji","custom_emoji_id":"fixture-custom-emoji"}]
                }
            }))?;
            let UpdateKind::MessageReaction(reaction) = reaction_update.kind else {
                bail!("reaction Bot API Update must decode to MessageReaction");
            };
            updates::handle_message_reaction(reaction, state.clone()).await?;

            let reaction_count_update: Update = serde_json::from_value(json!({
                "update_id": unique_message_id(),
                "message_reaction_count": {
                    "chat": {"id": chat_id, "type": "supergroup", "title": "Disposable"},
                    "message_id": reaction_message_id,
                    "date": 1_700_000_102,
                    "reactions": [
                        {"type":{"type":"emoji","emoji":"❤️"},"total_count":3},
                        {"type":{"type":"custom_emoji","custom_emoji_id":"fixture-custom-emoji"},"total_count":2}
                    ]
                }
            }))?;
            let UpdateKind::MessageReactionCount(reaction_count) = reaction_count_update.kind else {
                bail!("reaction-count Bot API Update must decode to MessageReactionCount");
            };
            updates::handle_message_reaction_count(reaction_count, state.clone()).await?;

            let member_update: Update = serde_json::from_value(json!({
                "update_id": unique_message_id(),
                "chat_member": {
                    "chat": {"id": chat_id, "type": "supergroup", "title": "Disposable"},
                    "from": {"id": actor_user_id, "is_bot": false, "first_name": "Member actor"},
                    "date": 1_700_000_103,
                    "old_chat_member": {"status":"left","user":{"id":member_user_id,"is_bot":false,"first_name":"Member fixture"}},
                    "new_chat_member": {"status":"member","user":{"id":member_user_id,"is_bot":false,"first_name":"Member fixture"}}
                }
            }))?;
            let UpdateKind::ChatMember(member) = member_update.kind else {
                bail!("membership Bot API Update must decode to ChatMember");
            };
            updates::handle_chat_member(bot, member, state).await?;

            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", &instance_id)
                .env("MCP_DISCUSSION_CHAT_ID", chat_id.to_string())
                .env("MCP_SOURCE_CHANNEL_ID", source_channel_id.to_string());
            let mut client = ().serve(TokioChildProcess::new(command)?).await?;

            let reaction_rows = raw_mcp_call(
                &mut client,
                "db.select",
                json!({
                    "table": "telegram_message_reactions",
                    "columns": ["chat_id", "message_id", "user_id", "old_reactions", "new_reactions"],
                    "filters": [
                        {"column":"chat_id","op":"eq","value":chat_id},
                        {"column":"message_id","op":"eq","value":reaction_message_id}
                    ],
                    "limit": 5
                }),
            )
            .await?;
            ensure!(reaction_rows["rows"].as_array().is_some_and(|rows| rows.len() == 1));
            ensure!(reaction_rows["rows"][0]["user_id"] == actor_user_id);
            ensure!(reaction_rows["rows"][0]["old_reactions"][0]["emoji"] == "👍");
            ensure!(reaction_rows["rows"][0]["new_reactions"][0]["custom_emoji_id"] == "fixture-custom-emoji");

            let reaction_count_rows = raw_mcp_call(
                &mut client,
                "db.select",
                json!({
                    "table": "telegram_message_reaction_counts",
                    "columns": ["chat_id", "message_id", "reactions", "total_count"],
                    "filters": [
                        {"column":"chat_id","op":"eq","value":chat_id},
                        {"column":"message_id","op":"eq","value":reaction_message_id}
                    ],
                    "limit": 5
                }),
            )
            .await?;
            ensure!(reaction_count_rows["rows"].as_array().is_some_and(|rows| rows.len() == 1));
            ensure!(reaction_count_rows["rows"][0]["total_count"] == 5);
            ensure!(reaction_count_rows["rows"][0]["reactions"].as_array().is_some_and(|rows| rows.len() == 2));

            let member_rows = raw_mcp_call(
                &mut client,
                "db.select",
                json!({
                    "table": "telegram_chat_member_events",
                    "columns": ["chat_id", "telegram_user_id", "actor_user_id", "old_status", "new_status"],
                    "filters": [
                        {"column":"chat_id","op":"eq","value":chat_id},
                        {"column":"telegram_user_id","op":"eq","value":member_user_id},
                        {"column":"actor_user_id","op":"eq","value":actor_user_id}
                    ],
                    "limit": 5
                }),
            )
            .await?;
            ensure!(member_rows["rows"].as_array().is_some_and(|rows| rows.len() == 1));
            ensure!(member_rows["rows"][0]["old_status"] == "left");
            ensure!(member_rows["rows"][0]["new_status"] == "member");

            let outputs = serde_json::to_string(&json!({
                "reactions": reaction_rows,
                "reaction_counts": reaction_count_rows,
                "membership": member_rows
            }))?;
            ensure!(!outputs.contains("raw_json"));
            ensure!(!outputs.contains("fixture-token"));
            client.close().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;

        let cleanup = async {
            query("delete from telegram_message_reactions where chat_id = $1 and message_id = $2")
                .bind(chat_id)
                .bind(reaction_message_id)
                .execute(&pool)
                .await?;
            query("delete from telegram_message_reaction_counts where chat_id = $1 and message_id = $2")
                .bind(chat_id)
                .bind(reaction_message_id)
                .execute(&pool)
                .await?;
            query("delete from telegram_chat_member_events where chat_id = $1 and telegram_user_id = $2 and actor_user_id = $3")
                .bind(chat_id)
                .bind(member_user_id)
                .bind(actor_user_id)
                .execute(&pool)
                .await?;
            query("delete from telegram_chat_member_snapshots where chat_id = $1 and telegram_user_id = $2")
                .bind(chat_id)
                .bind(member_user_id)
                .execute(&pool)
                .await?;
            query("delete from telegram_chat_users where chat_id = $1 and telegram_user_id = any($2)")
                .bind(chat_id)
                .bind(vec![actor_user_id, member_user_id])
                .execute(&pool)
                .await?;
            query("delete from telegram_user_profiles where telegram_user_id = any($1)")
                .bind(vec![actor_user_id, member_user_id])
                .execute(&pool)
                .await?;
            let remaining: (i64, i64, i64) = sqlx::query_as(
                "select (select count(*) from telegram_message_reactions where chat_id = $1 and message_id = $2), (select count(*) from telegram_message_reaction_counts where chat_id = $1 and message_id = $2), (select count(*) from telegram_chat_member_events where chat_id = $1 and telegram_user_id = $3 and actor_user_id = $4)",
            )
            .bind(chat_id)
            .bind(reaction_message_id)
            .bind(member_user_id)
            .bind(actor_user_id)
            .fetch_one(&pool)
            .await?;
            ensure!(remaining == (0, 0, 0), "synthetic update projections must be fully removed");
            Ok::<_, anyhow::Error>(())
        }
        .await;
        pool.close().await;
        cleanup?;
        scenario
    })
    .await
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn disposable_unknown_message_kind_ingests_and_stays_private() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_timeout("unknown Telegram message kind privacy", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to a disposable local database")?;
        let mut config = Config::from_env()?;
        config.community.moderation.enabled = false;
        config.community.moderation.qr_evidence_enabled = false;
        config.chat_retrieval_embeddings_enabled = false;
        let chat_id = config.discussion_chat_id;
        let message_id = unique_public_fixture_message_id();
        let marker = "fixture-unknown-content-private-marker";
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;

        let scenario = async {
            let update: Update = serde_json::from_value(json!({
                "update_id": message_id,
                "message": {
                    "message_id": message_id,
                    "date": 1_700_000_000,
                    "chat": {"id": chat_id, "type": "supergroup"},
                    "sender_chat": {"id": chat_id, "type": "channel", "title": "fixture-anonymous-sender"},
                    "future_content_kind": {"private_marker": marker, "future_value": 73}
                }
            }))?;
            let UpdateKind::Message(typed) = update.kind else {
                bail!("unknown content must remain a regular Message update");
            };
            let MessageKind::Unknown(raw) = &typed.kind else {
                bail!("unknown content discriminator must use MessageKind::Unknown");
            };
            ensure!(
                raw.content()["future_content_kind"]["private_marker"] == marker,
                "unknown content payload must survive deserialization"
            );
            let outcome = tg_ai_bot_teloxide::features::ingest::ingest_message(
                &pool, &typed, &config,
            )
            .await?;
            ensure!(outcome.was_persisted());

            let retained: bool = sqlx::query_scalar(
                "select raw_json @? '$.future_content_kind ? (@.private_marker == \"fixture-unknown-content-private-marker\")' from telegram_messages where chat_id = $1 and message_id = $2",
            )
            .bind(chat_id)
            .bind(message_id)
            .fetch_one(&pool)
            .await?;
            ensure!(retained, "opaque future payload must survive production ingest");

            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", "nedonews")
                .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
                .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
            let mut client = ().serve(TokioChildProcess::new(command)?).await?;
            let message = raw_mcp_call(
                &mut client,
                "chat.get_message",
                json!({"message_id": message_id}),
            )
            .await?;
            ensure!(message["found"] == true);
            ensure!(message["message"]["message_id"] == json!(message_id));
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
            let recent = raw_mcp_call(
                &mut client,
                "chat.get_recent_messages",
                json!({"limit": 100}),
            )
            .await?;
            ensure!(recent["messages"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| message["message_id"] == json!(message_id))
            }));
            let context = raw_mcp_call(
                &mut client,
                "chat.get_message_context",
                json!({"message_id": message_id, "before": 0, "after": 0}),
            )
            .await?;
            ensure!(context["context"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| message["message_id"] == json!(message_id))
            }));
            let thread = raw_mcp_call(
                &mut client,
                "chat.get_reply_thread",
                json!({"message_id": message_id}),
            )
            .await?;
            ensure!(thread["thread"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| message["message_id"] == json!(message_id))
            }));
            let search = raw_mcp_call(
                &mut client,
                "chat.search_messages",
                json!({"query": marker, "match_mode": "literal", "limit": 5}),
            )
            .await?;
            ensure!(search["total_count"] == 0);
            let serialized = serde_json::to_string(&json!({
                "message": message,
                "row": row,
                "recent": recent,
                "context": context,
                "thread": thread,
                "search": search
            }))?;
            ensure!(!serialized.contains(marker), "opaque future payload must stay private in MCP output");
            client.close().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;

        let cleanup = sqlx::query("delete from telegram_messages where chat_id = $1 and message_id = $2")
            .bind(chat_id)
            .bind(message_id)
            .execute(&pool)
            .await;
        let cleanup = cleanup?;
        pool.close().await;
        ensure!(cleanup.rows_affected() == 1, "unknown-message fixture must be removed");
        scenario
    })
    .await
}
use rmcp::ServiceExt;
use teloxide::prelude::RequesterExt;
