use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_timeout};
use crate::support::fixtures::unique_public_fixture_message_id;
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn disposable_mcp_rich_message_suppresses_legacy_entity_coordinates() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_timeout("RichMessage/entity coordinate cross-product", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to a disposable local database")?;
        let chat_id = -1001932061163_i64;
        let ordinary_id = unique_public_fixture_message_id();
        let rich_id = unique_public_fixture_message_id();
        let rich_author_id = unique_public_fixture_message_id() as i64;
        let ordinary_author_id = unique_public_fixture_message_id() as i64;
        ensure!(ordinary_id != rich_id, "fixture message IDs must be distinct");
        ensure!(rich_author_id != ordinary_author_id, "fixture users must be distinct");

        let ordinary_raw = json!({
            "text":"Open 🙂",
            "caption":"Hiya",
            "entities": [
                {"type":"text_link","offset":0,"length":4,"url":"https://private.example"},
                {"type":"custom_emoji","offset":5,"length":2,"custom_emoji_id":"fixture-emoji-id"}
            ],
            "caption_entities": [
                {"type":"text_mention","offset":0,"length":4,"user":{"id":987654321,"is_bot":false,"first_name":"private"}}
            ]
        });
        let rich_raw = json!({
            "message_id":rich_id,
            "date":1_700_000_000,
            "chat":{"id":chat_id,"type":"supergroup"},
            "rich_message": {"blocks":[
                {"type":"paragraph","text":{"type":"bold","text":"Rich block"}},
                {"type":"photo","photo":[{"file_id":"fixture-rich-photo-file-id","file_unique_id":"fixture-rich-photo-unique-id","width":1,"height":1}]},
                {"type":"future_block","private_payload":"fixture-future-rich-payload"}
            ]}
        });
        let invalid_rich_with_legacy_entities = json!({
            "message_id":rich_id,
            "date":1_700_000_000,
            "chat":{"id":chat_id,"type":"supergroup"},
            "text":"Rich",
            "entities": [{"type":"bold","offset":0,"length":4}],
            "rich_message":rich_raw["rich_message"].clone()
        });
        ensure!(
            tg_ai_bot_teloxide::telegram::entities::deserialize_stored_message(
                invalid_rich_with_legacy_entities
            )
            .is_err(),
            "legacy text entity coordinates must not coexist with a RichMessage discriminator"
        );
        let typed_rich = tg_ai_bot_teloxide::telegram::entities::deserialize_stored_message(
            rich_raw.clone(),
        )?;
        let stored_rich =
            tg_ai_bot_teloxide::telegram::entities::serialize_stored_message(&typed_rich)?;
        ensure!(
            stored_rich["rich_message"]["blocks"][2]
                == rich_raw["rich_message"]["blocks"][2],
            "unknown future RichMessage blocks must survive typed deserialize/storage round-trip"
        );

        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let setup = sqlx::query(
            "insert into telegram_messages (chat_id, message_id, text, raw_json, sender_chat_id) values ($1, $2, $3, $4, $8), ($1, $5, $6, $7, $8)",
        )
        .bind(chat_id)
        .bind(ordinary_id)
        .bind("Open 🙂")
        .bind(sqlx::types::Json(ordinary_raw))
        .bind(rich_id)
        .bind("Rich")
        .bind(sqlx::types::Json(rich_raw))
        .bind(chat_id)
        .execute(&pool)
        .await;

        let scenario = async {
            setup?;
            sqlx::query(
                "update telegram_messages set user_id = $3, sender_chat_id = null where chat_id = $1 and message_id = $2",
            )
            .bind(chat_id)
            .bind(rich_id)
            .bind(rich_author_id)
            .execute(&pool)
            .await?;
            sqlx::query(
                "update telegram_messages set user_id = $3, sender_chat_id = null, reply_to_message_id = $4, reply_to_user_id = $5 where chat_id = $1 and message_id = $2",
            )
            .bind(chat_id)
            .bind(ordinary_id)
            .bind(ordinary_author_id)
            .bind(rich_id)
            .bind(rich_author_id)
            .execute(&pool)
            .await?;
            sqlx::query(
                "insert into telegram_messages (chat_id, message_id, user_id, text, raw_json) values ($1, $2, $3, 'foreign rich shadow', $4)",
            )
            .bind(chat_id - 1)
            .bind(ordinary_id)
            .bind(987_654_321_i64)
            .bind(sqlx::types::Json(json!({"rich_message":{"blocks":[{"type":"paragraph","text":"foreign-private-rich-payload"}]}})))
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

            let ordinary = raw_mcp_call(
                &mut client,
                "db.fetch_row",
                json!({
                    "table":"telegram_messages",
                    "key":{"chat_id":chat_id,"message_id":ordinary_id},
                    "columns":["telegram_text_entities","telegram_caption_entities"]
                }),
            )
            .await?;
            let ordinary_row = ordinary["row"]
                .as_object()
                .context("ordinary fixture row must be returned")?;
            ensure!(
                ordinary_row["telegram_text_entities"]
                    == json!([
                        {"type":"text_link","offset":0,"length":4},
                        {"type":"custom_emoji","offset":5,"length":2,"custom_emoji_id":"fixture-emoji-id"}
                    ]),
                "ordinary entity offsets and the custom emoji ID must remain available"
            );
            ensure!(
                ordinary_row["telegram_caption_entities"]
                    == json!([{"type":"text_mention","offset":0,"length":4}]),
                "caption offsets must be retained while the mentioned-user object is redacted"
            );
            let serialized = serde_json::to_string(&ordinary_row)?;
            ensure!(
                !serialized.contains("private.example") && !serialized.contains("private"),
                "private entity targets and user objects must not escape"
            );

            let rich = raw_mcp_call(
                &mut client,
                "db.fetch_row",
                json!({
                    "table":"telegram_messages",
                    "key":{"chat_id":chat_id,"message_id":rich_id},
                    "columns":["telegram_text_entities","telegram_caption_entities"]
                }),
            )
            .await?;
            let rich_row = rich["row"]
                .as_object()
                .context("RichMessage fixture row must be returned")?;
            ensure!(
                rich_row["telegram_text_entities"] == json!([])
                    && rich_row["telegram_caption_entities"] == json!([]),
                "legacy offsets must not be exposed against flattened RichMessage coordinates"
            );
            let public_message = raw_mcp_call(
                &mut client,
                "chat.get_message",
                json!({"message_id":rich_id}),
            )
            .await?;
            ensure!(public_message["found"] == true);
            ensure!(public_message["message"]["media"]["photo"] == false);
            ensure!(public_message["message"].get("rich_message").is_none());
            ensure!(public_message["rich_message"]["blocks"][0]["type"] == "paragraph");
            ensure!(public_message["rich_message"]["blocks"][0]["text"]["type"] == "bold");
            ensure!(public_message["rich_message"]["blocks"][1]["has_attachment"] == true);
            ensure!(public_message["rich_message"]["blocks"][2]["original_type"] == "future_block");
            let ordinary_public_message = raw_mcp_call(
                &mut client,
                "chat.get_message",
                json!({"message_id":ordinary_id}),
            )
            .await?;
            ensure!(ordinary_public_message["found"] == true);
            ensure!(ordinary_public_message["rich_message"] == Value::Null);
            ensure!(
                !serde_json::to_string(&ordinary_public_message)?.contains("foreign-private-rich-payload"),
                "a foreign chat's RichMessage must not cross the private-view instance scope"
            );
            let photo_page = raw_mcp_call(
                &mut client,
                "chat.get_message",
                json!({"message_id":rich_id,"rich_message_offset":1,"rich_message_limit":1}),
            )
            .await?;
            ensure!(photo_page["rich_message"]["blocks"].as_array().is_some_and(|blocks| blocks.len() == 1));
            ensure!(photo_page["rich_message"]["blocks"][0]["type"] == "photo");
            ensure!(photo_page["rich_message"]["has_more"] == true);
            ensure!(photo_page["rich_message"]["next_offset"] == 2);
            let unknown_page = raw_mcp_call(
                &mut client,
                "chat.get_message",
                json!({"message_id":rich_id,"rich_message_offset":2,"rich_message_limit":1}),
            )
            .await?;
            ensure!(unknown_page["rich_message"]["blocks"][0]["original_type"] == "future_block");
            ensure!(unknown_page["rich_message"]["has_more"] == false);
            for invalid_page in [
                json!({"message_id":rich_id,"rich_message_offset":-1}),
                json!({"message_id":rich_id,"rich_message_limit":21}),
                json!({"message_id":rich_id,"rich_message_limit":0}),
            ] {
                let rejected = client.call_tool(
                    CallToolRequestParams::new("chat.get_message")
                        .with_arguments(invalid_page.as_object().context("invalid paging args must be an object")?.clone()),
                ).await;
                ensure!(rejected.is_err() || rejected.is_ok_and(|response| response.is_error.unwrap_or(false)), "invalid RichMessage page boundaries must be rejected");
            }
            ensure!(
                !serde_json::to_string(&public_message)?.contains("fixture-rich-photo"),
                "RichMessage file identifiers must stay private in the structured projection"
            );
            let public_recent = raw_mcp_call(
                &mut client,
                "chat.get_recent_messages",
                json!({"limit":200}),
            )
            .await?;
            let recent_rich = public_recent["messages"]
                .as_array()
                .and_then(|messages| {
                    messages
                        .iter()
                        .find(|message| message["message_id"] == rich_id)
                })
                .context("recent messages must include the RichMessage fixture")?;
            ensure!(recent_rich["rich_message"]["blocks"][0]["type"] == "paragraph");
            let public_context = raw_mcp_call(
                &mut client,
                "chat.get_message_context",
                json!({"message_id":rich_id,"before":0,"after":0}),
            )
            .await?;
            ensure!(public_context["context"][0]["message_id"] == rich_id);
            ensure!(public_context["context"][0]["rich_message"]["blocks"][1]["has_attachment"] == true);
            let public_thread = raw_mcp_call(
                &mut client,
                "chat.get_reply_thread",
                json!({"message_id":rich_id}),
            )
            .await?;
            let thread_rich = public_thread["thread"]
                .as_array()
                .and_then(|messages| {
                    messages
                        .iter()
                        .find(|message| message["message_id"] == rich_id)
                })
                .context("reply thread must include the RichMessage fixture")?;
            ensure!(thread_rich["rich_message"]["blocks"][2]["original_type"] == "future_block");
            let public_search = raw_mcp_call(
                &mut client,
                "chat.search_messages",
                json!({"query":"Rich","match_mode":"literal","limit":200}),
            )
            .await?;
            let search_rich = public_search["messages"]
                .as_array()
                .and_then(|messages| {
                    messages
                        .iter()
                        .find(|message| message["message_id"] == rich_id)
                })
                .context("search results must include the RichMessage fixture")?;
            ensure!(search_rich["rich_message"]["blocks"][0]["type"] == "paragraph");
            let interactions = raw_mcp_call(
                &mut client,
                "chat.get_user_interactions",
                json!({"first_user_id":rich_author_id,"second_user_id":ordinary_author_id,"limit":5}),
            )
            .await?;
            let interaction = interactions["interactions"]
                .as_array()
                .and_then(|rows| rows.first())
                .context("user interactions must include the fixture reply")?;
            ensure!(interaction["message"]["message_id"] == ordinary_id);
            ensure!(interaction["replied_to"]["message_id"] == rich_id);
            ensure!(interaction["replied_to"]["rich_message"]["blocks"][0]["type"] == "paragraph");
            for output in [&public_message, &public_recent, &public_context, &public_thread] {
                let serialized = serde_json::to_string(output)?;
                ensure!(!serialized.contains("fixture-future-rich-payload"));
            }
            for output in [
                &public_message,
                &public_recent,
                &public_context,
                &public_thread,
                &public_search,
                &interactions,
            ] {
                let serialized = serde_json::to_string(output)?;
                ensure!(!serialized.contains("fixture-rich-photo-file-id"));
                ensure!(!serialized.contains("fixture-rich-photo-unique-id"));
                ensure!(!serialized.contains("private_payload"));
            }
            let future_search = raw_mcp_call(
                &mut client,
                "chat.search_messages",
                json!({"query":"fixture-future-rich-payload","match_mode":"literal","limit":5}),
            )
            .await?;
            ensure!(future_search["total_count"] == 0);
            let stored_rich_photo: bool = sqlx::query_scalar(
                "select raw_json @? '$.rich_message.blocks[*] ? (@.type == \"photo\" && @.photo[*].file_id == \"fixture-rich-photo-file-id\")' from telegram_messages where chat_id = $1 and message_id = $2",
            )
            .bind(chat_id)
            .bind(rich_id)
            .fetch_one(&pool)
            .await?;
            ensure!(stored_rich_photo, "RichMessage photo payload must remain in private raw_json");
            let rich_media = tg_ai_bot_teloxide::features::chat_read_api::service::message_media(
                &pool, chat_id, rich_id,
            )
            .await?;
            ensure!(
                rich_media.is_empty(),
                "RichMessage block media is intentionally not part of the public media retrieval contract"
            );
            client.close().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;

        let cleanup = sqlx::query(
            "delete from telegram_messages where chat_id = $1 and message_id = any($2)",
        )
        .bind(chat_id)
        .bind([ordinary_id, rich_id].as_slice())
        .execute(&pool)
        .await;
        let cleanup = cleanup?;
        let foreign_cleanup = sqlx::query(
            "delete from telegram_messages where chat_id = $1 and message_id = $2",
        )
        .bind(chat_id - 1)
        .bind(ordinary_id)
        .execute(&pool)
        .await?;
        pool.close().await;
        ensure!(
            cleanup.rows_affected() == 2,
            "both disposable entity fixtures must be removed"
        );
        ensure!(foreign_cleanup.rows_affected() <= 1);
        scenario
    })
    .await
}
use rmcp::ServiceExt;
