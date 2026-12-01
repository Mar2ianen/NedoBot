use crate::support::client::{assert_youtube_child, call_object, manifest_path};
use crate::support::environment::{
    E2E_TIMEOUT, MCP_TEST_ENV_LOCK, TestEnvironmentRestore, within_timeout,
};
use crate::support::fixtures::seed_public_message_projection_regression;
use anyhow::Context;
use anyhow::Result;
use serde_json::json;
use std::collections::BTreeSet;
use tg_ai_bot_teloxide::config::Config;
use tg_ai_bot_teloxide::features::ask::mcp_client::McpClient;

#[ignore = "requires TEST_DATABASE_URL and a migrated local PostgreSQL database"]
#[tokio::test]
async fn ask_mcp_client_starts_canonical_rmcp_child_with_env_clear_allowlist() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    let _restore_env =
        TestEnvironmentRestore::capture(&["LLM_PROFILES_PATH", "ASK_DATABASE_URL", "MCP_MANIFEST"]);
    within_timeout("McpClient real RMCP child lifecycle", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL must be set by scripts/test.sh");
        let manifest = manifest_path();

        // McpClient clears the child environment. Database URL and manifest are
        // inherited from the explicit allowlist; instance scope comes from Config.
        unsafe {
            std::env::set_var("ASK_DATABASE_URL", &database_url);
            std::env::set_var("MCP_MANIFEST", &manifest);
        }
        let mut config = Config::from_env()?;
        config.ask_db_mcp_command = Some(env!("CARGO_BIN_EXE_chat_db_mcp").to_string());
        config.ask_db_mcp_args = Vec::new();
        config.ask_db_mcp_env = vec!["ASK_DATABASE_URL".to_string(), "MCP_MANIFEST".to_string()];
        config.ask_db_mcp_timeout_sec = E2E_TIMEOUT.as_secs();
        config.youtube_subtitles_enabled = false;

        let regression = seed_public_message_projection_regression(&database_url).await?;
        let client = McpClient::start(&config).await?;
        assert!(client.has_tool("chat.resolve_user"));
        assert!(!client.has_tool("db.list_tables"));
        assert!(!client.has_tool("youtube.get_subtitles"));

        let bot_search = call_object(
            &client,
            "chat.search_messages",
            json!({"query": regression.bot_marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        assert_eq!(bot_search["total_count"], 1);
        assert_eq!(
            bot_search["messages"][0]["message_id"],
            regression.bot_message_id
        );
        let bot_count = call_object(
            &client,
            "chat.count_messages",
            json!({"user_id": regression.bot_user_id}),
        )
        .await?;
        assert_eq!(bot_count["count"], 2);
        let recent_bot_messages = call_object(
            &client,
            "chat.get_recent_messages",
            json!({"user_id": regression.bot_user_id, "limit": 10}),
        )
        .await?;
        assert!(
            recent_bot_messages["messages"]
                .as_array()
                .is_some_and(|messages| {
                    messages
                        .iter()
                        .any(|message| message["message_id"] == regression.bot_message_id)
                })
        );
        let voice_message = recent_bot_messages["messages"]
            .as_array()
            .and_then(|messages| {
                messages
                    .iter()
                    .find(|message| message["message_id"] == regression.voice_message_id)
            })
            .context("sent voice transcription fixture must be visible in recent messages")?;
        assert_eq!(voice_message["transcription"], regression.transcript_marker);
        let transcript_search = call_object(
            &client,
            "chat.search_messages",
            json!({"query": regression.transcript_marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        assert_eq!(transcript_search["total_count"], 1);
        assert_eq!(
            transcript_search["messages"][0]["message_id"],
            regression.voice_message_id
        );
        assert_eq!(
            transcript_search["messages"][0]["text"],
            "[медиа без текста]"
        );
        assert_eq!(
            transcript_search["messages"][0]["transcription"],
            regression.transcript_marker
        );
        let transcript_count = call_object(
            &client,
            "chat.count_messages",
            json!({"query": regression.transcript_marker, "match_mode": "literal"}),
        )
        .await?;
        assert_eq!(transcript_count["count"], 1);
        let sender_chat_search = call_object(
            &client,
            "chat.search_messages",
            json!({"query": regression.sender_chat_marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        assert_eq!(sender_chat_search["total_count"], 1);
        assert_eq!(
            sender_chat_search["messages"][0]["message_id"],
            regression.sender_chat_message_id
        );

        let recent = call_object(&client, "chat.get_recent_messages", json!({"limit": 20})).await?;
        let messages = recent["messages"]
            .as_array()
            .context("recent messages must expose messages")?;
        let message = messages
            .iter()
            .find(|message| message["user_id"].as_i64().is_some())
            .context("test database must contain a public message with a user")?;
        let message_id = message["message_id"]
            .as_i64()
            .context("message_id must be an integer")?;
        let user_id = message["user_id"]
            .as_i64()
            .context("user_id must be an integer")?;
        let user_ids = messages
            .iter()
            .filter_map(|message| message["user_id"].as_i64())
            .collect::<BTreeSet<_>>();
        let second_user_id = user_ids
            .iter()
            .copied()
            .find(|candidate| *candidate != user_id)
            .context("test database must contain messages from two public users")?;

        let search = call_object(
            &client,
            "chat.search_messages",
            json!({"query": "бот", "limit": 1}),
        )
        .await?;
        assert!(search["messages"].is_array());
        assert!(search["total_count"].is_i64());
        assert!(search["has_more"].is_boolean());
        assert!(search["next_offset"].is_null() || search["next_offset"].is_i64());
        assert!(search["scan_limit_reached"].is_boolean());
        let batch = call_object(
            &client,
            "chat.search_messages_batch",
            json!({"queries": ["бот"], "limit_per_query": 1}),
        )
        .await?;
        assert!(batch["results"].is_array());
        assert!(batch["results"][0]["total_count"].is_i64());
        assert!(batch["results"][0]["has_more"].is_boolean());
        assert!(batch["results"][0]["scan_limit_reached"].is_boolean());
        let quality_batch = call_object(
            &client,
            "chat.search_messages_batch",
            json!({
                "queries": [
                    "hybrid quality marker alpha",
                    "nedobot quality anonymous forwarded marker"
                ],
                "include_forwards": true,
                "match_mode": "literal",
                "limit_per_query": 1
            }),
        )
        .await?;
        let quality_results = quality_batch["results"]
            .as_array()
            .context("quality batch must return two results")?;
        assert_eq!(quality_results[0]["total_count"], 3);
        assert_eq!(quality_results[0]["has_more"], true);
        assert_eq!(quality_results[1]["total_count"], 1);
        assert_eq!(quality_results[1]["has_more"], false);
        let count = call_object(&client, "chat.count_messages", json!({"query": "бот"})).await?;
        assert!(count["count"].is_i64());
        assert_eq!(count["unit"], "messages");
        let words = call_object(
            &client,
            "chat.count_word_occurrences",
            json!({"query":"бот"}),
        )
        .await?;
        assert!(words["count"].is_i64());
        assert_eq!(words["unit"], "word_occurrences");
        let user_count =
            call_object(&client, "chat.count_messages", json!({"user_id": user_id})).await?;
        assert!(user_count["count"].is_i64());
        let message = call_object(
            &client,
            "chat.get_message",
            json!({"message_id": message_id}),
        )
        .await?;
        assert_eq!(message["found"], true);
        assert_eq!(message["message"]["message_id"], message_id);
        assert!(message["message"]["author_name"].is_string());
        let context = call_object(
            &client,
            "chat.get_message_context",
            json!({"message_id": message_id, "before": 1, "after": 1}),
        )
        .await?;
        assert!(context["context"].is_array());
        let thread = call_object(
            &client,
            "chat.get_reply_thread",
            json!({"message_id": message_id}),
        )
        .await?;
        assert_eq!(thread["root_message_id"], message_id);
        assert!(thread["thread"].is_array());
        let interactions = call_object(
            &client,
            "chat.get_user_interactions",
            json!({"first_user_id": user_id, "second_user_id": second_user_id, "limit": 1}),
        )
        .await?;
        assert!(interactions["interactions"].is_array());
        let profile = call_object(
            &client,
            "chat.get_user_profile",
            json!({"telegram_user_id": regression.bot_user_id}),
        )
        .await?;
        assert_eq!(profile["found"], true);
        let resolved = call_object(
            &client,
            "chat.resolve_user",
            json!({"telegram_user_id": user_id}),
        )
        .await?;
        assert!(resolved["users"].is_array());
        let chat_notes = call_object(&client, "notes.list_chat", json!({})).await?;
        assert!(chat_notes["notes"].is_array());
        let user_notes = call_object(
            &client,
            "notes.list_user",
            json!({"telegram_user_id": user_id}),
        )
        .await?;
        assert!(user_notes["notes"].is_array());

        client.shutdown().await;
        assert_youtube_child(&mut config).await?;
        Ok(())
    })
    .await
}
