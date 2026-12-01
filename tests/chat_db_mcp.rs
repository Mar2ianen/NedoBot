use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    future::Future,
    path::PathBuf,
    process::Output,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use axum::Router;
use rmcp::{
    ServiceExt,
    model::{CallToolRequest, CallToolRequestParams, ClientRequest},
    service::{PeerRequestOptions, ServiceError},
    transport::{
        StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
        },
    },
};
use serde_json::{Value, json};
use sqlx::{postgres::PgPoolOptions, query, query_scalar};
use teloxide::types::{Message, MessageKind, Update, UpdateKind};
use teloxide::{Bot, prelude::RequesterExt, types::ParseMode};
use tg_ai_bot_teloxide::{
    config::Config, features::ask::mcp_client::McpClient, mcp::server::ChatMcpServer,
    state::AppState, telegram::updates,
};

const E2E_TIMEOUT: Duration = Duration::from_secs(10);
// Full all-column pagination is intentionally slower than a key-only scan; keep
// a finite local-snapshot budget that accommodates the complete read-only copy.
const PUBLIC_SNAPSHOT_E2E_TIMEOUT: Duration = Duration::from_secs(5_400);
const TWO_INSTANCE_TIMEOUT: Duration = Duration::from_secs(120);
static MCP_TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct TestEnvironmentRestore(Vec<(&'static str, Option<OsString>)>);

impl TestEnvironmentRestore {
    fn capture(keys: &[&'static str]) -> Self {
        Self(
            keys.iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect(),
        )
    }
}

impl Drop for TestEnvironmentRestore {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            unsafe {
                if let Some(value) = value {
                    std::env::set_var(key, value);
                } else {
                    std::env::remove_var(key);
                }
            }
        }
    }
}

async fn within_timeout<T>(scenario: &str, future: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(E2E_TIMEOUT, future)
        .await
        .map_err(|_| anyhow::anyhow!("{scenario} exceeded {E2E_TIMEOUT:?}"))?
}

async fn within_snapshot_timeout<T>(
    scenario: &str,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(PUBLIC_SNAPSHOT_E2E_TIMEOUT, future)
        .await
        .map_err(|_| anyhow::anyhow!("{scenario} exceeded {PUBLIC_SNAPSHOT_E2E_TIMEOUT:?}"))?
}

fn manifest_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/mcp_db_manifest.toml")
}

async fn call_object(client: &McpClient, tool: &str, arguments: Value) -> Result<Value> {
    let result = client.call(tool, arguments).await?;
    ensure!(
        result.value.is_object(),
        "{tool} must return an object root"
    );
    serde_json::from_str::<Value>(&result.agent_preview)
        .with_context(|| format!("{tool} preview must remain valid JSON"))?;
    Ok(result.value)
}

fn value_with_wrong_json_type(schema: &Value) -> Option<Value> {
    let mut allowed = BTreeSet::new();
    if let Some(kind) = schema.get("type").and_then(Value::as_str) {
        allowed.insert(kind.to_owned());
    }
    if let Some(kinds) = schema.get("type").and_then(Value::as_array) {
        allowed.extend(kinds.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    for composition in ["anyOf", "oneOf", "allOf"] {
        if let Some(alternatives) = schema.get(composition).and_then(Value::as_array) {
            for alternative in alternatives {
                if let Some(kind) = alternative.get("type").and_then(Value::as_str) {
                    allowed.insert(kind.to_owned());
                }
                if let Some(kinds) = alternative.get("type").and_then(Value::as_array) {
                    allowed.extend(kinds.iter().filter_map(Value::as_str).map(str::to_owned));
                }
            }
        }
    }

    if let Some(variants) = schema.get("enum").and_then(Value::as_array) {
        let value = variants.first()?;
        return Some(match value {
            Value::String(_) => json!("__mcp_schema_invalid_enum__"),
            _ => json!("__mcp_schema_invalid_enum__"),
        });
    }

    [
        ("boolean", json!(true)),
        ("integer", json!(1)),
        ("number", json!(1.5)),
        ("string", json!("not-a-string")),
        ("array", json!([])),
        ("object", json!({})),
        ("null", Value::Null),
    ]
    .into_iter()
    .find_map(|(kind, value)| {
        let accepted = allowed.contains(kind) || (kind == "integer" && allowed.contains("number"));
        (!accepted).then_some(value)
    })
}

fn schema_invalid_type_cases(schema: &serde_json::Map<String, Value>) -> Vec<(String, Value)> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|properties| properties.iter())
        .filter_map(|(name, property_schema)| {
            let invalid_value = value_with_wrong_json_type(property_schema)?;
            let mut arguments = serde_json::Map::new();
            arguments.insert(name.clone(), invalid_value);
            Some((name.clone(), Value::Object(arguments)))
        })
        .collect()
}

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
        let bot = call_object(
            &client,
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
            &client,
            "chat.search_messages",
            json!({"query": fixture.other_bot_marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        ensure!(other_bot["total_count"] == 1);
        ensure!(other_bot["messages"][0]["message_id"] == fixture.other_bot_message_id);
        ensure!(other_bot["messages"][0]["user_id"] == fixture.other_bot_user_id);
        ensure!(other_bot["messages"][0]["via_bot_id"].is_null());
        let other_bot_recent = call_object(
            &client,
            "chat.get_recent_messages",
            json!({"user_id": fixture.other_bot_user_id, "limit": 5}),
        )
        .await?;
        ensure!(other_bot_recent["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["message_id"] == fixture.other_bot_message_id
                    && message["user_id"] == fixture.other_bot_user_id
                    && message["via_bot_id"].is_null()
            })
        }));
        let other_bot_direct = call_object(
            &client,
            "chat.get_message",
            json!({"message_id": fixture.other_bot_message_id}),
        )
        .await?;
        ensure!(other_bot_direct["found"] == true);
        ensure!(other_bot_direct["message"]["user_id"] == fixture.other_bot_user_id);
        ensure!(other_bot_direct["message"]["via_bot_id"].is_null());
        let other_bot_context = call_object(
            &client,
            "chat.get_message_context",
            json!({"message_id": fixture.other_bot_message_id, "before": 0, "after": 0}),
        )
        .await?;
        ensure!(other_bot_context["context"][0]["user_id"] == fixture.other_bot_user_id);
        ensure!(other_bot_context["context"][0]["via_bot_id"].is_null());
        let other_bot_thread = call_object(
            &client,
            "chat.get_reply_thread",
            json!({"message_id": fixture.other_bot_message_id}),
        )
        .await?;
        ensure!(other_bot_thread["thread"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["message_id"] == fixture.other_bot_message_id
                    && message["user_id"] == fixture.other_bot_user_id
                    && message["via_bot_id"].is_null()
            })
        }));
        let other_bot_count = call_object(
            &client,
            "chat.count_messages",
            json!({"user_id": fixture.other_bot_user_id}),
        )
        .await?;
        ensure!(other_bot_count["count"] == 1);

        let via_bot = call_object(
            &client,
            "chat.search_messages",
            json!({"query": fixture.via_bot_marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        ensure!(via_bot["total_count"] == 1);
        ensure!(via_bot["messages"][0]["message_id"] == fixture.via_bot_message_id);
        ensure!(via_bot["messages"][0]["user_id"] == fixture.via_bot_author_id);
        ensure!(via_bot["messages"][0]["via_bot_id"] == fixture.other_bot_user_id);
        let via_bot_count = call_object(
            &client,
            "chat.count_messages",
            json!({"user_id": fixture.via_bot_author_id}),
        )
        .await?;
        ensure!(via_bot_count["count"] == 1);
        let via_bot_recent = call_object(
            &client,
            "chat.get_recent_messages",
            json!({"user_id": fixture.via_bot_author_id, "limit": 5}),
        )
        .await?;
        ensure!(via_bot_recent["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| message["message_id"] == fixture.via_bot_message_id
                && message["user_id"] == fixture.via_bot_author_id
                && message["via_bot_id"] == fixture.other_bot_user_id)
        }));
        let via_bot_direct = call_object(
            &client,
            "chat.get_message",
            json!({"message_id": fixture.via_bot_message_id}),
        )
        .await?;
        ensure!(via_bot_direct["found"] == true);
        ensure!(via_bot_direct["message"]["user_id"] == fixture.via_bot_author_id);
        ensure!(via_bot_direct["message"]["via_bot_id"] == fixture.other_bot_user_id);
        let via_bot_context = call_object(
            &client,
            "chat.get_message_context",
            json!({"message_id": fixture.via_bot_message_id, "before": 0, "after": 0}),
        )
        .await?;
        ensure!(via_bot_context["context"][0]["via_bot_id"] == fixture.other_bot_user_id);
        let via_bot_thread = call_object(
            &client,
            "chat.get_reply_thread",
            json!({"message_id": fixture.via_bot_message_id}),
        )
        .await?;
        ensure!(via_bot_thread["thread"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| message["message_id"] == fixture.via_bot_message_id
                && message["user_id"] == fixture.via_bot_author_id
                && message["via_bot_id"] == fixture.other_bot_user_id)
        }));
        let via_bot_interaction = call_object(
            &client,
            "chat.get_user_interactions",
            json!({
                "first_user_id": fixture.via_bot_reply_author_id,
                "second_user_id": fixture.via_bot_author_id,
                "limit": 5
            }),
        )
        .await?;
        ensure!(via_bot_interaction["interactions"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["replied_to"]["message_id"] == fixture.via_bot_message_id
                    && item["replied_to"]["user_id"] == fixture.via_bot_author_id
                    && item["replied_to"]["via_bot_id"] == fixture.other_bot_user_id
            })
        }));

        let bot_count = call_object(
            &client,
            "chat.count_messages",
            json!({"user_id": fixture.bot_user_id}),
        )
        .await?;
        ensure!(bot_count["count"] == 2);

        let fixture_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let (via_bot_sql_author, via_bot_sql_id, via_bot_sql_is_bot):
            (Option<i64>, Option<i64>, Option<bool>) = sqlx::query_as(
            "select m.user_id, m.via_bot_id, p.is_bot from mcp_public.telegram_messages m join mcp_public.telegram_user_profiles p on p.telegram_user_id = m.user_id where m.chat_id = -1001932061163 and m.message_id = $1",
        )
        .bind(fixture.via_bot_message_id)
        .fetch_one(&fixture_pool)
        .await?;
        ensure!(via_bot_sql_author == Some(fixture.via_bot_author_id));
        ensure!(via_bot_sql_id == Some(fixture.other_bot_user_id));
        ensure!(via_bot_sql_is_bot == Some(false));
        let via_bot_sql_count: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where chat_id = -1001932061163 and user_id = $1 and via_bot_id = $2 and deleted_by_bot_at is null and spam_marked_at is null",
        )
        .bind(fixture.via_bot_author_id)
        .bind(fixture.other_bot_user_id)
        .fetch_one(&fixture_pool)
        .await?;
        ensure!(via_bot_count["count"].as_i64() == Some(via_bot_sql_count));
        let expected_public_count: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where chat_id = -1001932061163 and deleted_by_bot_at is null and spam_marked_at is null and (user_id is not null or sender_chat_id is not null) and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false)",
        )
        .fetch_one(&fixture_pool)
        .await?;
        let public_count = call_object(&client, "chat.count_messages", json!({})).await?;
        ensure!(public_count["count"] == expected_public_count);
        let (other_bot_sql_author, other_bot_sql_via_bot): (Option<i64>, Option<i64>) =
            sqlx::query_as(
                "select user_id, via_bot_id from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1",
            )
            .bind(fixture.other_bot_message_id)
            .fetch_one(&fixture_pool)
            .await?;
        ensure!(other_bot_sql_author == Some(fixture.other_bot_user_id));
        ensure!(other_bot_sql_via_bot.is_none());
        let sender_chat_sql: (Option<i64>, Option<i64>) = sqlx::query_as(
            "select user_id, sender_chat_id from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1",
        )
        .bind(fixture.sender_chat_message_id)
        .fetch_one(&fixture_pool)
        .await?;
        ensure!(sender_chat_sql.0.is_none());
        ensure!(sender_chat_sql.1 == Some(-1007770001));
        let forward_sql_flags: (bool, bool) = sqlx::query_as(
            "select coalesce(is_forwarded, false), coalesce(is_automatic_forward, false) from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1",
        )
        .bind(fixture.auto_forward_message_id)
        .fetch_one(&fixture_pool)
        .await?;
        ensure!(forward_sql_flags == (true, true));
        let auto_forward_public_count: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1 and is_forwarded and is_automatic_forward",
        )
        .bind(fixture.auto_forward_message_id)
        .fetch_one(&fixture_pool)
        .await?;
        ensure!(auto_forward_public_count == 1);
        let manual_forward_sql: (bool, bool, Option<i64>) = sqlx::query_as(
            "select coalesce(is_forwarded, false), coalesce(is_automatic_forward, false), user_id from mcp_public.telegram_messages where chat_id = -1001932061163 and message_id = $1",
        )
        .bind(fixture.manual_forward_message_id)
        .fetch_one(&fixture_pool)
        .await?;
        ensure!(manual_forward_sql == (true, false, Some(fixture.manual_forward_user_id)));
        let expected_deployed_bot_count: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where chat_id = -1001932061163 and user_id = 8907803505 and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false)",
        )
        .fetch_one(&fixture_pool)
        .await?;
        let deployed_bot_count = call_object(
            &client,
            "chat.count_messages",
            json!({"user_id": 8907803505_i64}),
        )
        .await?;
        ensure!(deployed_bot_count["count"] == expected_deployed_bot_count);
        let recent = call_object(
            &client,
            "chat.get_recent_messages",
            json!({"user_id": fixture.bot_user_id, "limit": 10}),
        )
        .await?;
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
            &client,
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
            &client,
            "chat.count_messages",
            json!({"query": fixture.transcript_marker, "match_mode": "literal"}),
        )
        .await?;
        ensure!(transcript_count["count"] == 1);
        let transcript_context = call_object(
            &client,
            "chat.get_message_context",
            json!({"message_id": fixture.voice_message_id, "before": 0, "after": 0}),
        )
        .await?;
        ensure!(transcript_context["context"][0]["transcription"] == fixture.transcript_marker);
        ensure!(transcript_context["context"][0]["media"]["voice"] == true);
        let transcript_thread = call_object(
            &client,
            "chat.get_reply_thread",
            json!({"message_id": fixture.voice_message_id}),
        )
        .await?;
        ensure!(transcript_thread["thread"].as_array().is_some_and(|thread| {
            thread.iter().any(|message| message["message_id"] == fixture.voice_message_id
                && message["transcription"] == fixture.transcript_marker)
        }));
        ensure!(transcript_thread["thread"].as_array().is_some_and(|thread| {
            thread.iter().any(|message| message["message_id"] == fixture.voice_message_id
                && message["media"]["voice"] == true)
        }));
        let interaction = call_object(
            &client,
            "chat.get_user_interactions",
            json!({"first_user_id": fixture.bot_user_id, "second_user_id": fixture.missing_profile_user_id, "limit": 5}),
        )
        .await?;
        ensure!(interaction["interactions"].as_array().is_some_and(|interactions| {
            interactions.iter().any(|item| item["replied_to"]["message_id"] == fixture.voice_message_id
                && item["replied_to"]["transcription"] == fixture.transcript_marker)
        }));
        ensure!(interaction["interactions"].as_array().is_some_and(|interactions| {
            interactions.iter().any(|item| item["replied_to"]["message_id"] == fixture.voice_message_id
                && item["replied_to"]["media"]["voice"] == true)
        }));
        let transcript_full_text = call_object(
            &client,
            "chat.search_messages",
            json!({"query": fixture.transcript_marker, "match_mode": "full_text", "limit": 5}),
        )
        .await?;
        ensure!(transcript_full_text["total_count"] == 1);
        let transcript_words = call_object(
            &client,
            "chat.count_word_occurrences",
            json!({"query": "synthetic", "user_id": fixture.bot_user_id}),
        )
        .await?;
        ensure!(transcript_words["count"] == 2);

        let sender_chat = call_object(
            &client,
            "chat.search_messages",
            json!({"query": fixture.sender_chat_marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        ensure!(sender_chat["total_count"] == 1);
        ensure!(sender_chat["messages"][0]["message_id"] == fixture.sender_chat_message_id);
        ensure!(sender_chat["messages"][0]["user_id"].is_null());
        let sender_chat_recent = call_object(
            &client,
            "chat.get_recent_messages",
            json!({"limit": 100}),
        )
        .await?;
        ensure!(sender_chat_recent["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["message_id"] == fixture.sender_chat_message_id
                    && message["user_id"].is_null()
            })
        }));
        let sender_chat_direct = call_object(
            &client,
            "chat.get_message",
            json!({"message_id": fixture.sender_chat_message_id}),
        )
        .await?;
        ensure!(sender_chat_direct["found"] == true);
        ensure!(sender_chat_direct["message"]["user_id"].is_null());
        let sender_chat_context = call_object(
            &client,
            "chat.get_message_context",
            json!({"message_id": fixture.sender_chat_message_id, "before": 0, "after": 0}),
        )
        .await?;
        ensure!(sender_chat_context["context"][0]["message_id"] == fixture.sender_chat_message_id);
        ensure!(sender_chat_context["context"][0]["user_id"].is_null());
        let sender_chat_thread = call_object(
            &client,
            "chat.get_reply_thread",
            json!({"message_id": fixture.sender_chat_message_id}),
        )
        .await?;
        ensure!(sender_chat_thread["thread"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["message_id"] == fixture.sender_chat_message_id
                    && message["user_id"].is_null()
            })
        }));
        let sender_chat_count = call_object(&client, "chat.count_messages", json!({"query": fixture.sender_chat_marker, "match_mode": "literal"})).await?;
        ensure!(sender_chat_count["count"] == 1);

        let missing_profile = call_object(
            &client,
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
            &client,
            "chat.count_messages",
            json!({"query": fixture.missing_profile_marker, "match_mode": "literal"}),
        )
        .await?;
        ensure!(missing_profile_sql_count == 1);
        ensure!(missing_profile_count["count"] == missing_profile_sql_count);
        let missing_profile_recent =
            call_object(&client, "chat.get_recent_messages", json!({"limit": 100})).await?;
        ensure!(missing_profile_recent["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["message_id"] == fixture.missing_profile_message_id
                    && message["user_id"] == missing_profile_sql.2
                    && message["text"] == missing_profile_sql.3
            })
        }));
        let missing_profile_direct = call_object(
            &client,
            "chat.get_message",
            json!({"message_id": fixture.missing_profile_message_id}),
        )
        .await?;
        ensure!(missing_profile_direct["found"] == true);
        ensure!(missing_profile_direct["message"]["user_id"] == missing_profile_sql.2);
        ensure!(missing_profile_direct["message"]["text"] == missing_profile_sql.3);
        let missing_profile_context = call_object(
            &client,
            "chat.get_message_context",
            json!({"message_id": fixture.missing_profile_message_id, "before": 0, "after": 0}),
        )
        .await?;
        ensure!(missing_profile_context["context"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["message_id"] == fixture.missing_profile_message_id
                    && message["user_id"] == missing_profile_sql.2
                    && message["text"] == missing_profile_sql.3
            })
        }));
        let missing_profile_thread = call_object(
            &client,
            "chat.get_reply_thread",
            json!({"message_id": fixture.missing_profile_message_id}),
        )
        .await?;
        ensure!(missing_profile_thread["thread"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["message_id"] == fixture.missing_profile_message_id
                    && message["user_id"] == missing_profile_sql.2
                    && message["text"] == missing_profile_sql.3
            })
        }));

        let auto_forward_hidden = call_object(
            &client,
            "chat.search_messages",
            json!({"query": fixture.auto_forward_marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        ensure!(auto_forward_hidden["total_count"] == 0);
        let auto_forward_visible = call_object(
            &client,
            "chat.search_messages",
            json!({"query": fixture.auto_forward_marker, "match_mode": "literal", "include_forwards": true, "limit": 5}),
        )
        .await?;
        ensure!(auto_forward_visible["total_count"] == 1);
        ensure!(auto_forward_visible["messages"][0]["message_id"] == fixture.auto_forward_message_id);
        let auto_forward_default_count = call_object(
            &client,
            "chat.count_messages",
            json!({"query": fixture.auto_forward_marker, "match_mode": "literal"}),
        )
        .await?;
        ensure!(auto_forward_default_count["count"] == 0);
        let auto_forward_included_count = call_object(
            &client,
            "chat.count_messages",
            json!({"query": fixture.auto_forward_marker, "match_mode": "literal", "include_forwards": true}),
        )
        .await?;
        ensure!(auto_forward_included_count["count"] == 1);
        let auto_forward_default_recent = call_object(
            &client,
            "chat.get_recent_messages",
            json!({"limit": 100}),
        )
        .await?;
        ensure!(!auto_forward_default_recent["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| message["message_id"] == fixture.auto_forward_message_id)
        }));
        let auto_forward_included_recent = call_object(
            &client,
            "chat.get_recent_messages",
            json!({"limit": 100, "include_forwards": true}),
        )
        .await?;
        ensure!(auto_forward_included_recent["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| message["message_id"] == fixture.auto_forward_message_id)
        }));
        let auto_forward_direct = call_object(
            &client,
            "chat.get_message",
            json!({"message_id": fixture.auto_forward_message_id}),
        )
        .await?;
        ensure!(auto_forward_direct["found"] == true);
        ensure!(auto_forward_direct["message"]["message_id"] == fixture.auto_forward_message_id);
        let auto_forward_context = call_object(
            &client,
            "chat.get_message_context",
            json!({"message_id": fixture.auto_forward_message_id, "before": 0, "after": 0}),
        )
        .await?;
        ensure!(auto_forward_context["context"][0]["message_id"] == fixture.auto_forward_message_id);
        let auto_forward_thread = call_object(
            &client,
            "chat.get_reply_thread",
            json!({"message_id": fixture.auto_forward_message_id}),
        )
        .await?;
        ensure!(auto_forward_thread["thread"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| message["message_id"] == fixture.auto_forward_message_id)
        }));

        let manual_forward_default_count = call_object(
            &client,
            "chat.count_messages",
            json!({"query": fixture.manual_forward_marker, "match_mode": "literal"}),
        )
        .await?;
        ensure!(manual_forward_default_count["count"] == 0);
        let manual_forward_included_count = call_object(
            &client,
            "chat.count_messages",
            json!({"query": fixture.manual_forward_marker, "match_mode": "literal", "include_forwards": true}),
        )
        .await?;
        ensure!(manual_forward_included_count["count"] == 1);
        let manual_forward_default_search = call_object(
            &client,
            "chat.search_messages",
            json!({"query": fixture.manual_forward_marker, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        ensure!(manual_forward_default_search["total_count"] == 0);
        let manual_forward_included_search = call_object(
            &client,
            "chat.search_messages",
            json!({"query": fixture.manual_forward_marker, "match_mode": "literal", "include_forwards": true, "limit": 5}),
        )
        .await?;
        ensure!(manual_forward_included_search["total_count"] == 1);
        ensure!(manual_forward_included_search["messages"][0]["message_id"] == fixture.manual_forward_message_id);
        ensure!(manual_forward_included_search["messages"][0]["is_forwarded"] == true);
        let manual_forward_default_recent = call_object(
            &client,
            "chat.get_recent_messages",
            json!({"user_id": fixture.manual_forward_user_id, "limit": 100}),
        )
        .await?;
        ensure!(!manual_forward_default_recent["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| message["message_id"] == fixture.manual_forward_message_id)
        }));
        let manual_forward_included_recent = call_object(
            &client,
            "chat.get_recent_messages",
            json!({"user_id": fixture.manual_forward_user_id, "limit": 100, "include_forwards": true}),
        )
        .await?;
        ensure!(manual_forward_included_recent["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| message["message_id"] == fixture.manual_forward_message_id
                && message["user_id"] == fixture.manual_forward_user_id
                && message["is_forwarded"] == true)
        }));
        let manual_forward_direct = call_object(
            &client,
            "chat.get_message",
            json!({"message_id": fixture.manual_forward_message_id}),
        )
        .await?;
        ensure!(manual_forward_direct["found"] == true);
        ensure!(manual_forward_direct["message"]["is_forwarded"] == true);
        let manual_forward_context = call_object(
            &client,
            "chat.get_message_context",
            json!({"message_id": fixture.manual_forward_message_id, "before": 0, "after": 0}),
        )
        .await?;
        ensure!(manual_forward_context["context"][0]["is_forwarded"] == true);
        let manual_forward_thread = call_object(
            &client,
            "chat.get_reply_thread",
            json!({"message_id": fixture.manual_forward_message_id}),
        )
        .await?;
        ensure!(manual_forward_thread["thread"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| message["message_id"] == fixture.manual_forward_message_id
                && message["is_forwarded"] == true)
        }));
        assert_hidden_message_not_visible(
            &client,
            fixture.spam_user_id,
            fixture.spam_message_id,
            &fixture.spam_marker,
        )
        .await?;
        assert_hidden_message_not_visible(
            &client,
            fixture.deleted_user_id,
            fixture.deleted_message_id,
            &fixture.deleted_marker,
        )
        .await?;
        client.shutdown().await;
        Ok(())
    })
    .await
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn postgres_pool_acquire_timeout_recovers_after_saturation() -> Result<()> {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .context("TEST_DATABASE_URL must point to the disposable local test database")?;
    let scope = tg_ai_bot_teloxide::features::chat_read_api::types::ChatReadScope::new(
        "nedonews",
        -1001932061163,
        Some(-1001575496091),
    )?;
    let catalog = tg_ai_bot_teloxide::features::chat_read_api::catalog::PublicCatalog::load(
        manifest_path()
            .to_str()
            .context("manifest path must be UTF-8")?,
        &scope,
    )?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(100))
        .connect(&database_url)
        .await?;
    let api = tg_ai_bot_teloxide::features::chat_read_api::ChatReadApi::new(
        pool.clone(),
        scope,
        catalog,
    )?;
    let request = tg_ai_bot_teloxide::features::chat_read_api::types::MessageSearchRequest {
        query: String::new(),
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
        match_mode: tg_ai_bot_teloxide::features::chat_read_api::types::MessageMatch::Literal,
        sort: tg_ai_bot_teloxide::features::chat_read_api::types::MessageSort::Oldest,
        limit: 1,
        offset: 0,
        include_forwards: false,
    };
    let held_connection = pool.acquire().await?;
    let started = Instant::now();
    let saturated = api.count_messages(&request).await;
    ensure!(
        saturated.is_err(),
        "a saturated one-connection pool must fail within its acquire timeout"
    );
    ensure!(
        started.elapsed() >= Duration::from_millis(100),
        "pool saturation must wait for the configured acquire timeout"
    );
    ensure!(
        started.elapsed() < Duration::from_secs(1),
        "pool saturation must not block beyond the configured acquire timeout"
    );
    drop(held_connection);
    let recovered = api.count_messages(&request).await?;
    ensure!(
        recovered >= 0,
        "read model must recover after pool saturation"
    );
    pool.close().await;
    Ok(())
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn mcp_readonly_pool_rejects_writes_and_serves_reads_afterward() -> Result<()> {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .context("TEST_DATABASE_URL must point to the disposable local test database")?;
    let pool = tg_ai_bot_teloxide::mcp::bootstrap::build_readonly_pool(&database_url).await?;

    let database_name: String = sqlx::query_scalar("select current_database()")
        .fetch_one(&pool)
        .await?;
    ensure!(
        matches!(
            database_name.as_str(),
            "tg_ai_bot_test" | "tg_ai_bot_test_b"
        ),
        "refusing MCP write-rejection probe against non-disposable database {database_name}"
    );
    let read_only: bool =
        sqlx::query_scalar("select current_setting('default_transaction_read_only') = 'on'")
            .fetch_one(&pool)
            .await?;
    ensure!(read_only, "MCP pool connections must default to read-only");

    let attempted_write = query("create temporary table mcp_readonly_write_probe (id integer)")
        .execute(&pool)
        .await;
    ensure!(
        attempted_write.is_err(),
        "MCP pool must reject even temporary-table writes"
    );

    let recovered: i32 = sqlx::query_scalar("select 42").fetch_one(&pool).await?;
    ensure!(
        recovered == 42,
        "MCP pool must remain usable after rejected write"
    );
    pool.close().await;
    Ok(())
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn timed_out_postgres_statement_recovers_readonly_pool() -> Result<()> {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .context("TEST_DATABASE_URL must point to the disposable local test database")?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(8))
        .after_connect(|connection, _| {
            Box::pin(async move {
                query("set statement_timeout = '5s'")
                    .execute(&mut *connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&database_url)
        .await?;
    let warmed: i32 = sqlx::query_scalar("select 1").fetch_one(&pool).await?;
    ensure!(warmed == 1);

    let cancelled = tokio::time::timeout(
        Duration::from_millis(100),
        query("select pg_sleep(10)").execute(&pool),
    )
    .await;
    ensure!(
        cancelled.is_err(),
        "pg_sleep query should be cancelled by timeout"
    );

    let recovery_started = Instant::now();
    let recovered: i32 = tokio::time::timeout(
        Duration::from_secs(7),
        sqlx::query_scalar("select 1").fetch_one(&pool),
    )
    .await
    .context("read-only pool did not recover after statement_timeout")?
    .context("recovery query could not acquire the pool connection")?;
    ensure!(recovered == 1);
    ensure!(
        recovery_started.elapsed() >= Duration::from_secs(4),
        "dropping the client future unexpectedly cancelled the PostgreSQL statement"
    );
    ensure!(recovery_started.elapsed() < Duration::from_secs(7));

    let active_sleeps: i64 = sqlx::query_scalar(
        "select count(*) from pg_stat_activity where datname = current_database() and pid <> pg_backend_pid() and query like 'select pg_sleep(10)%'",
    )
    .fetch_one(&pool)
    .await?;
    ensure!(
        active_sleeps == 0,
        "cancelled statement must not remain active"
    );
    pool.close().await;
    Ok(())
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn timed_out_postgres_statement_does_not_starve_parallel_read_pool() -> Result<()> {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .context("TEST_DATABASE_URL must point to the disposable local test database")?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(2))
        .after_connect(|connection, _| {
            Box::pin(async move {
                query("set statement_timeout = '5s'")
                    .execute(&mut *connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&database_url)
        .await?;
    let warmed: i32 = sqlx::query_scalar("select 1").fetch_one(&pool).await?;
    ensure!(warmed == 1);

    let caller_timeout = tokio::time::timeout(
        Duration::from_millis(100),
        query("select pg_sleep(10)").execute(&pool),
    )
    .await;
    ensure!(
        caller_timeout.is_err(),
        "slow statement must exceed the caller's 100 ms deadline"
    );

    let fast_started = Instant::now();
    let fast = tokio::time::timeout(
        Duration::from_secs(1),
        sqlx::query_scalar::<_, i32>("select 42").fetch_one(&pool),
    )
    .await
    .context("parallel read starved behind the timed-out statement")??;
    ensure!(fast == 42);
    ensure!(
        fast_started.elapsed() < Duration::from_secs(1),
        "the free pool connection must serve a parallel read promptly"
    );

    let active_sleeps: i64 = sqlx::query_scalar(
        "select count(*) from pg_stat_activity where datname = current_database() and pid <> pg_backend_pid() and query like 'select pg_sleep(10)%'",
    )
    .fetch_one(&pool)
    .await?;
    ensure!(
        active_sleeps == 1,
        "caller timeout should not be mistaken for PostgreSQL query cancellation"
    );

    let recovery_started = Instant::now();
    loop {
        let active_sleeps: i64 = sqlx::query_scalar(
            "select count(*) from pg_stat_activity where datname = current_database() and pid <> pg_backend_pid() and query like 'select pg_sleep(10)%'",
        )
        .fetch_one(&pool)
        .await?;
        if active_sleeps == 0 {
            break;
        }
        ensure!(
            recovery_started.elapsed() < Duration::from_secs(7),
            "statement_timeout must eventually release the PostgreSQL connection"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    ensure!(
        recovery_started.elapsed() >= Duration::from_secs(4),
        "the query should remain bounded by PostgreSQL statement_timeout"
    );
    let recovered: i32 = tokio::time::timeout(
        Duration::from_secs(1),
        sqlx::query_scalar("select 7").fetch_one(&pool),
    )
    .await
    .context("pool did not serve a read after PostgreSQL statement timeout")??;
    ensure!(recovered == 7);
    pool.close().await;
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_process_rss_and_cpu_ticks(pid: u32) -> Option<(u64, u64)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let rss_bytes = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The comm field is parenthesized and may contain spaces, so parse the
    // remaining fields only after its final closing parenthesis.
    let fields = stat
        .get(stat.rfind(')')?.checked_add(2)?..)?
        .split_whitespace();
    let fields = fields.collect::<Vec<_>>();
    let user_ticks = fields.get(11)?.parse::<u64>().ok()?;
    let system_ticks = fields.get(12)?.parse::<u64>().ok()?;
    Some((rss_bytes, user_ticks.saturating_add(system_ticks)))
}

#[cfg(target_os = "linux")]
fn linux_clock_ticks_per_second() -> Result<u64> {
    let output = std::process::Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .context("read Linux process CPU clock rate")?;
    ensure!(output.status.success(), "getconf CLK_TCK must succeed");
    let ticks = String::from_utf8(output.stdout)?.trim().parse::<u64>()?;
    ensure!(ticks > 0, "Linux CPU clock rate must be positive");
    Ok(ticks)
}

#[ignore = "requires a local migrated public snapshot or disposable PostgreSQL database"]
#[tokio::test]
async fn bounded_public_snapshot_mcp_reads_report_latency_percentiles() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::{sync::Barrier, task::JoinSet};

    const CLIENTS: usize = 4;
    const ITERATIONS: usize = 5;
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    let _restore_env =
        TestEnvironmentRestore::capture(&["LLM_PROFILES_PATH", "ASK_DATABASE_URL", "MCP_MANIFEST"]);
    within_snapshot_timeout("bounded public snapshot workload", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL must point to a migrated local database");
        let snapshot_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let fixtures = sqlx::query_as::<_, (i64, i32)>(
            "select distinct on (user_id) user_id, message_id from mcp_public.telegram_messages where chat_id = $1 and user_id is not null and message_id > 0 and deleted_by_bot_at is null and spam_marked_at is null order by user_id, message_id desc limit $2",
        )
        .bind(-1001932061163_i64)
        .bind(CLIENTS as i64)
        .fetch_all(&snapshot_pool)
        .await?;
        ensure!(
            !fixtures.is_empty(),
            "local database must contain at least one public message from a user"
        );
        snapshot_pool.close().await;
        let fixtures = (0..CLIENTS)
            .map(|index| fixtures[index % fixtures.len()])
            .collect::<Vec<_>>();
        unsafe {
            std::env::set_var("ASK_DATABASE_URL", &database_url);
            std::env::set_var("MCP_MANIFEST", manifest_path());
        }

        let mut clients = Vec::with_capacity(CLIENTS);
        let mut application_pids = Vec::with_capacity(CLIENTS);
        for _ in 0..CLIENTS {
            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", "nedonews")
                .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
                .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
            let transport = TokioChildProcess::new(command)?;
            if let Some(pid) = transport.id() {
                application_pids.push(pid);
            }
            clients.push(().serve(transport).await?);
        }
        ensure!(
            application_pids.len() == CLIENTS,
            "must capture each MCP child process ID for Linux resource sampling"
        );
        #[cfg(target_os = "linux")]
        let cpu_ticks_per_second = linux_clock_ticks_per_second()?;
        #[cfg(target_os = "linux")]
        let initial_process_metrics = application_pids
            .iter()
            .filter_map(|pid| {
                linux_process_rss_and_cpu_ticks(*pid)
                    .map(|(rss, cpu)| (*pid, (rss, cpu, cpu)))
            })
            .collect::<BTreeMap<_, _>>();
        #[cfg(target_os = "linux")]
        ensure!(
            initial_process_metrics.len() == CLIENTS,
            "must read /proc process metrics for every MCP child before the workload"
        );

        let observer_options = database_url
            .parse::<sqlx::postgres::PgConnectOptions>()?
            .application_name("nedobot-mcp-audit-observer");
        let observer_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(observer_options)
            .await?;
        let stop_pool_sampler = std::sync::Arc::new(AtomicBool::new(false));
        let sampler_stop = stop_pool_sampler.clone();
        let sampler_pool = observer_pool.clone();
        #[cfg(target_os = "linux")]
        let sampler_pids = application_pids.clone();
        #[cfg(target_os = "linux")]
        let sampler_initial_metrics = initial_process_metrics;
        let pool_sampler = tokio::spawn(async move {
            let mut observations = Vec::new();
            #[cfg(target_os = "linux")]
            let mut process_observations = sampler_initial_metrics;
            #[cfg(target_os = "linux")]
            let mut peak_aggregate_rss_bytes = 0_u64;
            while !sampler_stop.load(Ordering::Acquire) {
                let pools = sqlx::query_as::<_, (String, i64, i64)>(
                    "select application_name, count(*)::bigint, count(*) filter (where state = 'active')::bigint from pg_stat_activity where datname = current_database() and backend_type = 'client backend' and application_name like 'nedobot-mcp-readonly-%' group by application_name",
                )
                .fetch_all(&sampler_pool)
                .await?;
                let connections = pools.iter().map(|pool| pool.1).sum();
                let active = pools.iter().map(|pool| pool.2).sum();
                let count = pools.len() as i64;
                let max_connections = pools.iter().map(|pool| pool.1).max().unwrap_or_default();
                let scope_leases: i64 = sqlx::query_scalar(
                    "select count(*)::bigint from pg_stat_activity where datname = current_database() and backend_type = 'client backend' and application_name like 'nedobot-mcp-scope-lease-%'",
                )
                .fetch_one(&sampler_pool)
                .await?;
                let observation = (connections, active, count, max_connections, scope_leases);
                observations.push(observation);
                #[cfg(target_os = "linux")]
                let mut aggregate_rss_bytes = 0_u64;
                #[cfg(target_os = "linux")]
                for pid in &sampler_pids {
                    if let Some((rss_bytes, cpu_ticks)) = linux_process_rss_and_cpu_ticks(*pid) {
                        aggregate_rss_bytes = aggregate_rss_bytes.saturating_add(rss_bytes);
                        process_observations
                            .entry(*pid)
                            .and_modify(|sample| {
                                sample.0 = sample.0.max(rss_bytes);
                                sample.2 = sample.2.max(cpu_ticks);
                            })
                            .or_insert((rss_bytes, cpu_ticks, cpu_ticks));
                    }
                }
                #[cfg(target_os = "linux")]
                {
                    peak_aggregate_rss_bytes = peak_aggregate_rss_bytes.max(aggregate_rss_bytes);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            sampler_pool.close().await;
            #[cfg(target_os = "linux")]
            let process_metrics: (u64, u64) = {
                let cpu_ticks: u64 = process_observations
                    .values()
                    .map(|sample| sample.2.saturating_sub(sample.1))
                    .sum();
                (peak_aggregate_rss_bytes, cpu_ticks)
            };
            #[cfg(not(target_os = "linux"))]
            let process_metrics: (u64, u64) = (0, 0);
            Ok::<_, anyhow::Error>((observations, process_metrics))
        });

        let barrier = std::sync::Arc::new(Barrier::new(CLIENTS));
        let workload_started = Instant::now();
        let mut tasks = JoinSet::new();
        for (mut client, (user_id, message_id)) in clients.into_iter().zip(fixtures) {
            let barrier = barrier.clone();
            tasks.spawn(async move {
                let mut samples = Vec::with_capacity(ITERATIONS * 13 + 2);
                let mut expected_rejections = 0;
                let mut expected_cancellations = 0;
                let mut expected_timeouts = 0;
                barrier.wait().await;
                for iteration in 0..ITERATIONS {
                    let requests = [
                        (
                            "chat.count_messages",
                            json!({"user_id": user_id}),
                        ),
                        (
                            "chat.search_messages",
                            json!({"query": "the", "match_mode": "literal", "limit": 5}),
                        ),
                        (
                            "chat.get_recent_messages",
                            json!({"user_id": user_id, "limit": 5}),
                        ),
                        (
                            "chat.get_message",
                            json!({"message_id": message_id}),
                        ),
                        (
                            "chat.get_message_context",
                            json!({"message_id": message_id, "before": 1, "after": 1}),
                        ),
                        (
                            "chat.get_reply_thread",
                            json!({"message_id": message_id}),
                        ),
                        (
                            "chat.count_word_occurrences",
                            json!({"query": "the", "user_id": user_id}),
                        ),
                        (
                            "chat.search_messages_batch",
                            json!({"queries": ["the"], "user_id": user_id, "match_mode": "literal", "limit_per_query": 2}),
                        ),
                        ("voice.list_transcripts", json!({"message_id": message_id, "limit": 2})),
                        ("notes.list_chat", json!({})),
                        (
                            "db.select",
                            json!({"table": "telegram_messages", "columns": ["chat_id", "message_id"], "limit": 5}),
                        ),
                        (
                            "db.aggregate",
                            json!({"table": "telegram_messages", "operation": "count"}),
                        ),
                    ];
                    for (tool, arguments) in requests {
                        let started = Instant::now();
                        let result = raw_mcp_call(&mut client, tool, arguments).await?;
                        match tool {
                            "chat.count_messages" => ensure!(result["count"].is_i64()),
                            "chat.search_messages" => ensure!(result["total_count"].is_i64()),
                            "chat.get_recent_messages" => ensure!(result["messages"].is_array()),
                            "chat.get_message" => ensure!(result["found"] == true),
                            "chat.get_message_context" => ensure!(result["context"].is_array()),
                            "chat.get_reply_thread" => ensure!(result["thread"].is_array()),
                            "chat.count_word_occurrences" => ensure!(result["count"].is_i64()),
                            "chat.search_messages_batch" => ensure!(result["results"].is_array()),
                            "voice.list_transcripts" => ensure!(result["rows"].is_array()),
                            "notes.list_chat" => ensure!(result["notes"].is_array()),
                            "db.select" => ensure!(result["rows"].is_array()),
                            "db.aggregate" => ensure!(result["rows"].is_array()),
                            _ => unreachable!("workload only contains read-only MCP tools"),
                        }
                        samples.push((tool, started.elapsed()));
                    }

                    let started = Instant::now();
                    let invalid_arguments = json!({"query": "the", "offset": -1})
                        .as_object()
                        .context("invalid-argument test input must be an object")?
                        .clone();
                    let rejected = client
                        .call_tool(
                            CallToolRequestParams::new("chat.search_messages".to_owned())
                                .with_arguments(invalid_arguments),
                        )
                        .await;
                    match rejected {
                        Err(error) => ensure!(
                            error
                                .to_string()
                                .contains("offset must be between 0 and 10000"),
                            "invalid request must retain its stable typed MCP error"
                        ),
                        Ok(_) => anyhow::bail!(
                            "negative offset must be rejected while valid clients are under load"
                        ),
                    }
                    expected_rejections += 1;
                    samples.push(("invalid:chat.search_messages", started.elapsed()));

                    if iteration == 0 {
                        let search_params = || {
                            CallToolRequestParams::new("chat.search_messages").with_arguments(
                                json!({"query": "the", "match_mode": "literal", "limit": 5})
                                    .as_object()
                                    .expect("valid cancellation arguments must be an object")
                                    .clone(),
                            )
                        };

                        let started = Instant::now();
                        let request = ClientRequest::CallToolRequest(CallToolRequest::new(
                            search_params(),
                        ));
                        let handle = client
                            .peer()
                            .send_cancellable_request(request, PeerRequestOptions::no_options())
                            .await?;
                        tokio::time::sleep(Duration::from_millis(2)).await;
                        handle
                            .cancel(Some("bounded MCP workload cancellation".to_owned()))
                            .await?;
                        expected_cancellations += 1;
                        samples.push(("cancel:chat.search_messages", started.elapsed()));

                        let started = Instant::now();
                        let request = ClientRequest::CallToolRequest(CallToolRequest::new(
                            search_params(),
                        ));
                        let handle = client
                            .peer()
                            .send_cancellable_request(
                                request,
                                PeerRequestOptions::with_timeout(Duration::from_millis(1)),
                            )
                            .await?;
                        let timeout_result = handle.await_response().await;
                        ensure!(
                            matches!(timeout_result, Err(ServiceError::Timeout { .. })),
                            "bounded MCP workload request must time out and send cancellation"
                        );
                        expected_timeouts += 1;
                        samples.push(("timeout:chat.search_messages", started.elapsed()));
                    }
                }
                client.close().await?;
                Ok::<_, anyhow::Error>((
                    samples,
                    expected_rejections,
                    expected_cancellations,
                    expected_timeouts,
                ))
            });
        }

        let mut samples = Vec::with_capacity(CLIENTS * (ITERATIONS * 13 + 2));
        let mut expected_rejections = 0;
        let mut expected_cancellations = 0;
        let mut expected_timeouts = 0;
        while let Some(result) = tasks.join_next().await {
            let (client_samples, client_rejections, client_cancels, client_timeouts) = result??;
            samples.extend(client_samples);
            expected_rejections += client_rejections;
            expected_cancellations += client_cancels;
            expected_timeouts += client_timeouts;
        }
        ensure!(
            expected_rejections == CLIENTS * ITERATIONS,
            "every malformed business request must receive its expected typed rejection"
        );
        ensure!(
            expected_cancellations == CLIENTS,
            "every MCP client must cancel one in-flight request"
        );
        ensure!(
            expected_timeouts == CLIENTS,
            "every MCP client must time out one in-flight request"
        );
        stop_pool_sampler.store(true, Ordering::Release);
        let (pool_observations, (peak_mcp_rss_bytes, mcp_cpu_ticks)) = pool_sampler.await??;
        ensure!(
            !pool_observations.is_empty(),
            "MCP PostgreSQL pool sampler must capture at least one sample"
        );
        let mut peak_pool_connections = 0_i64;
        let mut peak_active_queries = 0_i64;
        let mut peak_pool_count = 0_i64;
        let mut peak_single_pool = 0_i64;
        let mut peak_scope_lease_connections = 0_i64;
        for (connections, active, pools, max_connections, scope_leases) in pool_observations {
            peak_pool_connections = peak_pool_connections.max(connections);
            peak_active_queries = peak_active_queries.max(active);
            peak_pool_count = peak_pool_count.max(pools);
            peak_single_pool = peak_single_pool.max(max_connections);
            peak_scope_lease_connections = peak_scope_lease_connections.max(scope_leases);
        }
        println!(
            "public MCP PostgreSQL occupancy sample: peak_pool_connections={peak_pool_connections}, peak_active_queries={peak_active_queries}, peak_pools={peak_pool_count}, peak_single_pool={peak_single_pool}, peak_scope_lease_connections={peak_scope_lease_connections}, nominal_pool_capacity={}",
            CLIENTS * 2
        );
        #[cfg(target_os = "linux")]
        println!(
            "public MCP process resource sample: peak_aggregate_child_rss_bytes={peak_mcp_rss_bytes}, aggregate_child_cpu_time_ms={}, cpu_clock_ticks_per_second={cpu_ticks_per_second}, sampled_processes={}",
            mcp_cpu_ticks.saturating_mul(1000) / cpu_ticks_per_second,
            application_pids.len()
        );
        ensure!(
            peak_pool_count >= CLIENTS as i64,
            "each read-only MCP child must expose its PostgreSQL pool"
        );
        ensure!(
            peak_pool_connections > 0,
            "read-only MCP pools must be visible through PostgreSQL application_name"
        );
        ensure!(
            peak_pool_connections <= (CLIENTS * 2) as i64,
            "pool connections must stay within max_connections=2 for each MCP client"
        );
        ensure!(
            peak_single_pool <= 2,
            "a read-only MCP pool must stay within its two-connection limit"
        );
        ensure!(
            peak_scope_lease_connections == CLIENTS as i64,
            "each MCP server must expose its detached scope-lease connection separately"
        );
        observer_pool.close().await;
        let workload_elapsed = workload_started.elapsed();
        samples.sort_unstable_by_key(|(_, elapsed)| *elapsed);
        let observed_pool_capacity = peak_pool_count * 2;
        let percentile_ms = |percentile: usize| {
            let index = samples.len().saturating_mul(percentile).div_ceil(100).saturating_sub(1);
            samples[index.min(samples.len() - 1)].1.as_millis()
        };
        println!(
            "public MCP bounded mixed workload: clients={CLIENTS} iterations={ITERATIONS} requests={} expected_invalid_rejections={expected_rejections} expected_cancellations={expected_cancellations} expected_timeouts={expected_timeouts} elapsed_ms={} requests_per_sec={:.1} p50_ms={} p95_ms={} p99_ms={} peak_pool_connections={peak_pool_connections} nominal_capacity={observed_pool_capacity} peak_active_queries={peak_active_queries} peak_pools={peak_pool_count} peak_single_pool={peak_single_pool} configured_connections_per_pool=2",
            samples.len(),
            workload_elapsed.as_millis(),
            samples.len() as f64 / workload_elapsed.as_secs_f64(),
            percentile_ms(50),
            percentile_ms(95),
            percentile_ms(99)
        );
        println!(
            "public MCP raw request latencies (tool:microseconds, sorted): {}",
            samples
                .iter()
                .map(|(tool, elapsed)| format!("{tool}:{}", elapsed.as_micros()))
                .collect::<Vec<_>>()
                .join(",")
        );
        Ok(())
    })
    .await
}

#[ignore = "requires the migrated, read-only local production snapshot clone"]
#[tokio::test]
async fn public_snapshot_shared_mcp_pool_reports_pending_request_pressure() -> Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::{sync::Barrier, task::JoinSet};

    const CLIENTS: usize = 4;
    const BURST_PER_CLIENT: usize = 4;
    const MALFORMED_ARGUMENTS_PER_CLIENT: usize = 1;
    const MALFORMED_WIRE_PER_CLIENT: usize = 2;
    const REQUESTS_PER_CLIENT: usize =
        BURST_PER_CLIENT + MALFORMED_ARGUMENTS_PER_CLIENT + MALFORMED_WIRE_PER_CLIENT;
    const CHAT_ID: i64 = -1001932061163;
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("shared MCP pool queue-pressure probe", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to a migrated read-only production clone")?;
        let snapshot_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let probe_user_id: i64 = query_scalar(
            "select user_id from mcp_public.telegram_messages where chat_id = $1 and user_id is not null and message_id > 0 and deleted_by_bot_at is null and spam_marked_at is null order by message_id desc limit 1",
        )
        .bind(CHAT_ID)
        .fetch_one(&snapshot_pool)
        .await?;
        snapshot_pool.close().await;

        let connect_options = database_url
            .parse::<sqlx::postgres::PgConnectOptions>()?
            .application_name("nedobot-mcp-readonly-mcp11-shared");
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    query("set default_transaction_read_only = on")
                        .execute(&mut *connection)
                        .await?;
                    query("set statement_timeout = '5s'")
                        .execute(&mut *connection)
                        .await?;
                    query("set lock_timeout = '1s'")
                        .execute(&mut *connection)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(connect_options)
            .await?;
        let scope = tg_ai_bot_teloxide::features::chat_read_api::types::ChatReadScope::new(
            "nedonews",
            CHAT_ID,
            Some(-1001575496091),
        )?;
        let catalog = tg_ai_bot_teloxide::features::chat_read_api::catalog::PublicCatalog::load(
            manifest_path()
                .to_str()
                .context("manifest path must be UTF-8")?,
            &scope,
        )?;
        let api = std::sync::Arc::new(tg_ai_bot_teloxide::features::chat_read_api::ChatReadApi::new(
            pool.clone(),
            scope,
            catalog,
        )?);
        api.validate().await?;
        let server = ChatMcpServer::new(api);

        let observer_options = database_url
            .parse::<sqlx::postgres::PgConnectOptions>()?
            .application_name("nedobot-mcp-mcp11-observer");
        let observer_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(observer_options)
            .await?;
        let in_flight_requests = std::sync::Arc::new(AtomicUsize::new(0));
        let sampler_requests = in_flight_requests.clone();
        let stop_sampler = std::sync::Arc::new(AtomicBool::new(false));
        let sampler_stop = stop_sampler.clone();
        let sampler_pool = observer_pool.clone();
        let pool_sampler = tokio::spawn(async move {
            let mut observations = Vec::new();
            while !sampler_stop.load(Ordering::Acquire) {
                let (connections, active): (i64, i64) = sqlx::query_as(
                    "select count(*)::bigint, count(*) filter (where state = 'active')::bigint from pg_stat_activity where datname = current_database() and backend_type = 'client backend' and application_name = 'nedobot-mcp-readonly-mcp11-shared'",
                )
                .fetch_one(&sampler_pool)
                .await?;
                let scope_leases: i64 = query_scalar(
                    "select count(*)::bigint from pg_stat_activity where datname = current_database() and backend_type = 'client backend' and application_name like 'nedobot-mcp-scope-lease-%'",
                )
                .fetch_one(&sampler_pool)
                .await?;
                let in_flight = sampler_requests.load(Ordering::Acquire) as i64;
                observations.push((
                    connections,
                    active,
                    scope_leases,
                    in_flight,
                    in_flight.saturating_sub(active),
                ));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            sampler_pool.close().await;
            Ok::<_, anyhow::Error>(observations)
        });

        let service: StreamableHttpService<ChatMcpServer, LocalSessionManager> =
            StreamableHttpService::new(
                move || Ok(server.clone()),
                Default::default(),
                StreamableHttpServerConfig::default()
                    .with_allowed_hosts(vec!["127.0.0.1".to_owned()])
                    .with_allowed_origins(Vec::<String>::new())
                    .with_legacy_session_mode(false)
                    .with_max_request_body_bytes(64 * 1024)
                    .with_json_response(true)
                    .with_sse_keep_alive(None),
            );
        let app = Router::new().route_service("/mcp", service);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/mcp", listener.local_addr()?);
        let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel::<()>();
        let http_task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_signal.await;
                })
                .await
        });

        let mut clients = Vec::with_capacity(CLIENTS);
        for _ in 0..CLIENTS {
            let transport = StreamableHttpClientTransport::from_uri(endpoint.clone());
            clients.push(().serve(transport).await?);
        }
        let raw_http_client = reqwest::Client::new();

        async fn timed_search(
            client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
            user_id: i64,
        ) -> Result<Duration> {
            let started = Instant::now();
            let result = client
                .call_tool(
                    CallToolRequestParams::new("chat.search_messages").with_arguments(
                        json!({
                            "query": "the",
                            "user_id": user_id,
                            "match_mode": "literal",
                            "limit": 5
                        })
                        .as_object()
                        .context("shared-pool search arguments must be an object")?
                        .clone(),
                    ),
                )
                .await?;
            ensure!(
                !result.is_error.unwrap_or(false),
                "shared-pool MCP search must not return an error"
            );
            let text = result
                .content
                .first()
                .and_then(|block| block.as_text())
                .context("shared-pool search must return a JSON text block")?;
            let value: Value = serde_json::from_str(&text.text)?;
            ensure!(
                value["total_count"].is_i64(),
                "shared-pool search result must have a typed count"
            );
            Ok(started.elapsed())
        }

        async fn timed_malformed_search(
            client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
            user_id: i64,
        ) -> Result<Duration> {
            let started = Instant::now();
            let result = client
                .call_tool(
                    CallToolRequestParams::new("chat.search_messages").with_arguments(
                        json!({
                            "query": 42,
                            "user_id": user_id,
                            "match_mode": "literal",
                            "limit": 5
                        })
                        .as_object()
                        .context("malformed shared-pool search arguments must be an object")?
                        .clone(),
                    ),
                )
                .await?;
            ensure!(
                result.is_error.unwrap_or(false),
                "a malformed tool argument must be rejected while valid reads are running"
            );
            Ok(started.elapsed())
        }

        async fn timed_malformed_wire_request(
            client: &reqwest::Client,
            endpoint: &str,
            body: &'static str,
        ) -> Result<Duration> {
            let started = Instant::now();
            let response = client
                .post(endpoint)
                .header("Accept", "application/json, text/event-stream")
                .header("Content-Type", "application/json")
                .body(body)
                .send()
                .await?;
            if !response.status().is_client_error() {
                let status = response.status();
                let body: Value = response.json().await?;
                ensure!(
                    body.get("error").is_some(),
                    "malformed JSON-RPC request must be rejected during valid database reads, got HTTP {status} without a JSON-RPC error"
                );
            }
            Ok(started.elapsed())
        }

        let barrier = std::sync::Arc::new(Barrier::new(CLIENTS));
        let mut tasks = JoinSet::new();
        for mut client in clients {
            let barrier = barrier.clone();
            let in_flight_requests = in_flight_requests.clone();
            let http_client = raw_http_client.clone();
            let endpoint = endpoint.clone();
            tasks.spawn(async move {
                barrier.wait().await;
                in_flight_requests.fetch_add(REQUESTS_PER_CLIENT, Ordering::AcqRel);
                let (valid_0, valid_1, valid_2, valid_3, malformed_args, malformed_json, malformed_rpc) = tokio::join!(
                    timed_search(&client, probe_user_id),
                    timed_search(&client, probe_user_id),
                    timed_search(&client, probe_user_id),
                    timed_search(&client, probe_user_id),
                    timed_malformed_search(&client, probe_user_id),
                    timed_malformed_wire_request(&http_client, &endpoint, "{"),
                    timed_malformed_wire_request(&http_client, &endpoint, r#"{"jsonrpc":"2.0","id":17}"#),
                );
                in_flight_requests.fetch_sub(REQUESTS_PER_CLIENT, Ordering::AcqRel);
                let latencies = [valid_0?, valid_1?, valid_2?, valid_3?];
                client.close().await?;
                Ok::<_, anyhow::Error>((latencies, malformed_args?, malformed_json?, malformed_rpc?))
            });
        }

        let workload_started = Instant::now();
        let mut latencies = Vec::with_capacity(CLIENTS * BURST_PER_CLIENT);
        let mut malformed_argument_latencies = Vec::with_capacity(CLIENTS);
        let mut malformed_json_latencies = Vec::with_capacity(CLIENTS);
        let mut malformed_rpc_latencies = Vec::with_capacity(CLIENTS);
        while let Some(result) = tasks.join_next().await {
            let (valid, malformed_args, malformed_json, malformed_rpc) = result??;
            latencies.extend(valid);
            malformed_argument_latencies.push(malformed_args);
            malformed_json_latencies.push(malformed_json);
            malformed_rpc_latencies.push(malformed_rpc);
        }

        let recovery_client = {
            let transport = StreamableHttpClientTransport::from_uri(endpoint.clone());
            let mut client = ().serve(transport).await?;
            let recovered = client
                .call_tool(
                    CallToolRequestParams::new("chat.count_messages").with_arguments(
                        json!({"user_id": probe_user_id})
                            .as_object()
                            .context("recovery count arguments must be an object")?
                            .clone(),
                    ),
                )
                .await?;
            ensure!(
                !recovered.is_error.unwrap_or(false),
                "shared MCP pool must serve a valid read after the burst"
            );
            client.close().await?;
            recovered
        };
        ensure!(
            !recovery_client.content.is_empty(),
            "post-burst recovery response must contain a result"
        );

        stop_sampler.store(true, Ordering::Release);
        let observations = pool_sampler.await??;
        ensure!(
            !observations.is_empty(),
            "shared-pool sampler must capture the concurrent burst"
        );
        let peak_connections = observations.iter().map(|sample| sample.0).max().unwrap_or(0);
        let peak_active = observations.iter().map(|sample| sample.1).max().unwrap_or(0);
        let peak_scope_leases = observations.iter().map(|sample| sample.2).max().unwrap_or(0);
        let peak_in_flight = observations.iter().map(|sample| sample.3).max().unwrap_or(0);
        let peak_not_active = observations.iter().map(|sample| sample.4).max().unwrap_or(0);
        let saturated_samples = observations
            .iter()
            .filter(|sample| sample.0 == 2 && sample.1 == 2)
            .collect::<Vec<_>>();
        let peak_in_flight_at_saturation = saturated_samples
            .iter()
            .map(|sample| sample.3)
            .max()
            .unwrap_or(0);
        let peak_not_active_at_saturation = saturated_samples
            .iter()
            .map(|sample| sample.4)
            .max()
            .unwrap_or(0);
        ensure!(
            peak_connections <= 2,
            "the shared MCP read pool must stay within its two-connection limit"
        );
        ensure!(peak_active > 0, "the shared pool must execute database reads");
        ensure!(peak_scope_leases == 1, "one shared server must hold one scope lease");
        ensure!(
            peak_in_flight >= (CLIENTS * REQUESTS_PER_CLIENT) as i64,
            "all concurrent calls must be visible in the test-side in-flight gauge"
        );
        ensure!(
            peak_not_active > 0,
            "the concurrent burst must create requests not yet represented by active SQL backends"
        );
        ensure!(
            peak_in_flight_at_saturation > 2,
            "the shared pool must be saturated while more than two MCP calls are in flight"
        );
        ensure!(
            peak_not_active_at_saturation > 0,
            "saturation must coincide with calls that have no active SQL backend"
        );

        latencies.sort_unstable();
        let percentile_ms = |percentile: usize| {
            let index = latencies
                .len()
                .saturating_mul(percentile)
                .div_ceil(100)
                .saturating_sub(1);
            latencies[index.min(latencies.len() - 1)].as_millis()
        };
        let elapsed = workload_started.elapsed();
        println!(
            "shared production-copy MCP pool burst: clients={CLIENTS} valid_requests={} malformed_argument_rejections={} malformed_json_rejections={} invalid_jsonrpc_rejections={} total_requests={} elapsed_ms={} requests_per_sec={:.1} p50_valid_ms={} p95_valid_ms={} p99_valid_ms={} peak_pool_connections={peak_connections}/2 peak_active_queries={peak_active} peak_scope_leases={peak_scope_leases} peak_in_flight_requests={peak_in_flight} peak_in_flight_not_active_sql_upper_bound={peak_not_active} saturated_in_flight_requests={peak_in_flight_at_saturation} saturated_not_active_sql_upper_bound={peak_not_active_at_saturation}",
            latencies.len(),
            malformed_argument_latencies.len(),
            malformed_json_latencies.len(),
            malformed_rpc_latencies.len(),
            latencies.len()
                + malformed_argument_latencies.len()
                + malformed_json_latencies.len()
                + malformed_rpc_latencies.len(),
            elapsed.as_millis(),
            (latencies.len()
                + malformed_argument_latencies.len()
                + malformed_json_latencies.len()
                + malformed_rpc_latencies.len()) as f64
                / elapsed.as_secs_f64(),
            percentile_ms(50),
            percentile_ms(95),
            percentile_ms(99),
        );
        println!(
            "shared production-copy MCP pool raw request latencies (microseconds, sorted): {}",
            latencies
                .iter()
                .map(|elapsed| elapsed.as_micros().to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        println!(
            "shared production-copy MCP malformed-argument latencies (microseconds): {}",
            malformed_argument_latencies
                .iter()
                .map(|elapsed| elapsed.as_micros().to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        println!(
            "shared production-copy MCP malformed-JSON latencies (microseconds): {}",
            malformed_json_latencies
                .iter()
                .map(|elapsed| elapsed.as_micros().to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        println!(
            "shared production-copy MCP invalid-JSON-RPC latencies (microseconds): {}",
            malformed_rpc_latencies
                .iter()
                .map(|elapsed| elapsed.as_micros().to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        let _ = shutdown.send(());
        http_task.await??;
        pool.close().await;
        observer_pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires migrated disposable PostgreSQL and local MCP binary"]
#[tokio::test]
async fn db_select_offset_cursor_observes_inserts_between_pages() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    let database_url = std::env::var("TEST_DATABASE_URL")
        .context("TEST_DATABASE_URL must point to the disposable local test database")?;
    let chat_id = -1001932061163_i64;
    let user_id = unique_user_id();
    let mut initial_message_ids = (0..3)
        .map(|_| unique_public_fixture_message_id())
        .collect::<Vec<_>>();
    initial_message_ids.sort_unstable();
    initial_message_ids.dedup();
    ensure!(
        initial_message_ids.len() == 3,
        "pagination fixture IDs must be distinct"
    );
    let earlier_message_id = initial_message_ids[0] - 1;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await?;
    let collision: bool = sqlx::query_scalar(
        "select exists(select 1 from telegram_messages where chat_id = $1 and message_id = $2)",
    )
    .bind(chat_id)
    .bind(earlier_message_id)
    .fetch_one(&pool)
    .await?;
    ensure!(!collision, "pagination insert fixture ID must be unused");
    for (index, message_id) in initial_message_ids.iter().copied().enumerate() {
        query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)")
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .bind(format!("pagination-live-marker-{user_id}-{index}"))
            .execute(&pool)
            .await?;
    }
    pool.close().await;

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
    command
        .env_clear()
        .env("ASK_DATABASE_URL", &database_url)
        .env("MCP_MANIFEST", manifest_path())
        .env("MCP_INSTANCE_ID", "nedonews")
        .env("MCP_DISCUSSION_CHAT_ID", chat_id.to_string())
        .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
    let mut client = ().serve(TokioChildProcess::new(command)?).await?;
    let scenario = async {
        let first = raw_mcp_call(
            &mut client,
            "db.select",
            json!({
                "table": "telegram_messages",
                "columns": ["message_id", "user_id"],
                "filters": [{"column": "user_id", "op": "eq", "value": user_id}],
                "order_by": [{"column": "message_id", "direction": "asc"}],
                "limit": 1
            }),
        )
        .await?;
        let first_id = first["rows"][0]["message_id"]
            .as_i64()
            .context("first page must return the smallest fixture message ID")?;
        ensure!(first_id == initial_message_ids[0] as i64);
        let cursor = first["next_cursor"]
            .as_str()
            .context("first page must expose an offset cursor")?
            .to_owned();

        let write_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)")
            .bind(chat_id)
            .bind(earlier_message_id)
            .bind(user_id)
            .bind(format!("pagination-inserted-before-cursor-{user_id}"))
            .execute(&write_pool)
            .await?;

        let second = raw_mcp_call(
            &mut client,
            "db.select",
            json!({
                "table": "telegram_messages",
                "columns": ["message_id", "user_id"],
                "filters": [{"column": "user_id", "op": "eq", "value": user_id}],
                "order_by": [{"column": "message_id", "direction": "asc"}],
                "limit": 1,
                "cursor": cursor
            }),
        )
        .await?;
        let second_id = second["rows"][0]["message_id"]
            .as_i64()
            .context("second page must return a row after the insert")?;
        ensure!(
            second_id == first_id,
            "offset cursor is live: inserting a row before its offset repeats the previous page's last row"
        );

        // Cursors carry an offset, not a database snapshot. A later page is a
        // new read and must observe a committed edit to the row now occupying
        // that offset, while retaining the same ordered key set.
        let after_insert_first = raw_mcp_call(
            &mut client,
            "db.select",
            json!({
                "table": "telegram_messages",
                "columns": ["message_id"],
                "filters": [{"column": "user_id", "op": "eq", "value": user_id}],
                "order_by": [{"column": "message_id", "direction": "asc"}],
                "limit": 1
            }),
        )
        .await?;
        let cursor = after_insert_first["next_cursor"]
            .as_str()
            .context("first page after insert must expose a cursor")?
            .to_owned();
        let edited_text = format!("pagination-edited-between-pages-{user_id}");
        query("update telegram_messages set text = $3 where chat_id = $1 and message_id = $2")
            .bind(chat_id)
            .bind(initial_message_ids[0])
            .bind(&edited_text)
            .execute(&write_pool)
            .await?;

        let after_edit_second = raw_mcp_call(
            &mut client,
            "db.select",
            json!({
                "table": "telegram_messages",
                "columns": ["message_id", "text"],
                "filters": [{"column": "user_id", "op": "eq", "value": user_id}],
                "order_by": [{"column": "message_id", "direction": "asc"}],
                "limit": 1,
                "cursor": cursor
            }),
        )
        .await?;
        ensure!(
            after_edit_second["rows"][0]["message_id"] == initial_message_ids[0],
            "edit between pages must not change the stable key order"
        );
        ensure!(
            after_edit_second["rows"][0]["text"] == edited_text,
            "later page must observe a committed edit made after the previous page"
        );
        write_pool.close().await;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    client.close().await?;

    let cleanup_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await?;
    query("delete from telegram_messages where chat_id = $1 and user_id = $2")
        .bind(chat_id)
        .bind(user_id)
        .execute(&cleanup_pool)
        .await?;
    cleanup_pool.close().await;
    scenario?;
    Ok(())
}

#[ignore = "requires migrated disposable PostgreSQL and local MCP binary"]
#[tokio::test]
async fn db_select_pages_survive_concurrent_edits_and_inserts() -> Result<()> {
    use std::sync::Arc;
    use tokio::sync::Barrier;

    let database_url = std::env::var("TEST_DATABASE_URL")
        .context("TEST_DATABASE_URL must point to the disposable local test database")?;
    let chat_id = -1001932061163_i64;
    let user_id = unique_user_id();
    let voice_message_id = unique_public_fixture_message_id();
    let transcript = format!("concurrent-transcript-{user_id}");
    let mut message_ids = (0..8)
        .map(|_| unique_public_fixture_message_id())
        .collect::<Vec<_>>();
    message_ids.sort_unstable();
    message_ids.dedup();
    ensure!(
        message_ids.len() == 8,
        "concurrency fixture IDs must be distinct"
    );
    let inserted_ids = (1..=4)
        .map(|distance| message_ids[0] - distance)
        .collect::<Vec<_>>();
    let mut all_ids = message_ids.iter().copied().collect::<BTreeSet<_>>();
    ensure!(
        all_ids.insert(voice_message_id),
        "voice fixture ID must not overlap initial fixtures"
    );
    ensure!(
        inserted_ids
            .iter()
            .all(|message_id| all_ids.insert(*message_id)),
        "concurrency insert IDs must not overlap initial fixtures"
    );
    let allowed_ids = message_ids
        .iter()
        .copied()
        .chain(inserted_ids.iter().copied())
        .chain(std::iter::once(voice_message_id))
        .collect::<BTreeSet<_>>();

    let setup_pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await?;
    for message_id in &allowed_ids {
        let collision: bool = sqlx::query_scalar(
            "select exists(select 1 from telegram_messages where chat_id = $1 and message_id = $2)",
        )
        .bind(chat_id)
        .bind(message_id)
        .fetch_one(&setup_pool)
        .await?;
        ensure!(!collision, "concurrent fixture ID must be unused");
    }
    for (index, message_id) in message_ids.iter().copied().enumerate() {
        query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)")
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .bind(format!("concurrent-page-initial-{user_id}-{index}"))
            .execute(&setup_pool)
            .await?;
    }
    query("insert into telegram_messages (chat_id, message_id, user_id, text, has_voice) values ($1, $2, $3, $4, true)")
        .bind(chat_id)
        .bind(voice_message_id)
        .bind(user_id)
        .bind(format!("concurrent-voice-source-{user_id}"))
        .execute(&setup_pool)
        .await?;
    query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status) values ($1, $2, $3, $4, 'voice', 'pending')")
        .bind(chat_id)
        .bind(voice_message_id)
        .bind(user_id)
        .bind(format!("concurrent-voice-file-{user_id}"))
        .execute(&setup_pool)
        .await?;
    setup_pool.close().await;

    async fn start_mcp(
        database_url: &str,
        chat_id: i64,
    ) -> Result<rmcp::service::RunningService<rmcp::RoleClient, ()>> {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", chat_id.to_string())
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        Ok(().serve(TokioChildProcess::new(command)?).await?)
    }

    let scenario = async {
        let mut clients = vec![
            start_mcp(&database_url, chat_id).await?,
            start_mcp(&database_url, chat_id).await?,
        ];
        let barrier = Arc::new(Barrier::new(3));
        let writer_barrier = barrier.clone();
        let writer_db = database_url.clone();
        let writer_insert_ids = inserted_ids.clone();
        let writer_message_ids = message_ids.clone();
        let writer_transcript = transcript.clone();
        let writer = async move {
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .connect(&writer_db)
                .await?;
            writer_barrier.wait().await;
            for (index, message_id) in writer_insert_ids.iter().copied().enumerate() {
                query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)")
                    .bind(chat_id)
                    .bind(message_id)
                    .bind(user_id)
                    .bind(format!("concurrent-page-insert-{user_id}-{index}"))
                    .execute(&pool)
                    .await?;
                let edited_id = writer_message_ids[index % writer_message_ids.len()];
                query("update telegram_messages set text = $3 where chat_id = $1 and message_id = $2")
                    .bind(chat_id)
                    .bind(edited_id)
                    .bind(format!("concurrent-page-edit-{user_id}-{index}"))
                    .execute(&pool)
                    .await?;
                query("update voice_transcription_jobs set status = 'sent', raw_transcript = $3, cleaned_text = $3 where chat_id = $1 and message_id = $2")
                    .bind(chat_id)
                    .bind(voice_message_id)
                    .bind(&writer_transcript)
                    .execute(&pool)
                    .await?;
                tokio::time::sleep(Duration::from_millis(2)).await;
                query("update voice_transcription_jobs set status = 'pending', raw_transcript = null, cleaned_text = null where chat_id = $1 and message_id = $2")
                    .bind(chat_id)
                    .bind(voice_message_id)
                    .execute(&pool)
                    .await?;
                tokio::task::yield_now().await;
            }
            query("update voice_transcription_jobs set status = 'sent', raw_transcript = $3, cleaned_text = $3 where chat_id = $1 and message_id = $2")
                .bind(chat_id)
                .bind(voice_message_id)
                .bind(&writer_transcript)
                .execute(&pool)
                .await?;
            pool.close().await;
            Ok::<_, anyhow::Error>(())
        };

        async fn read_page(
            client: &mut rmcp::service::RunningService<rmcp::RoleClient, ()>,
            barrier: Arc<Barrier>,
            user_id: i64,
            allowed_ids: BTreeSet<i32>,
            voice_message_id: i32,
            transcript: String,
        ) -> Result<()> {
            barrier.wait().await;
            for _ in 0..12 {
                let transcript_search = raw_mcp_call(
                    client,
                    "chat.search_messages",
                    json!({"query":transcript,"match_mode":"literal","user_id":user_id,"limit":2}),
                )
                .await?;
                ensure!(
                    matches!(transcript_search["total_count"].as_i64(), Some(0 | 1)),
                    "search must observe either the pending or sent transcript state"
                );
                if transcript_search["total_count"] == 1 {
                    ensure!(
                        transcript_search["messages"][0]["message_id"] == voice_message_id
                            && transcript_search["messages"][0]["transcription"] == transcript,
                        "a visible transcript search result must carry the matching voice row and transcript"
                    );
                }
                let transcript_count = raw_mcp_call(
                    client,
                    "chat.count_messages",
                    json!({"query":transcript,"match_mode":"literal","user_id":user_id}),
                )
                .await?;
                ensure!(
                    matches!(transcript_count["count"].as_i64(), Some(0 | 1)),
                    "count must observe either the pending or sent transcript state"
                );
                let recent = raw_mcp_call(
                    client,
                    "chat.get_recent_messages",
                    json!({"user_id":user_id,"limit":20}),
                )
                .await?;
                let voice_row = recent["messages"]
                    .as_array()
                    .context("recent message page must return an array")?
                    .iter()
                    .find(|row| row["message_id"] == voice_message_id)
                    .context("voice fixture must remain present during transcript updates")?;
                ensure!(
                    voice_row["transcription"].is_null()
                        || voice_row["transcription"] == transcript,
                    "recent page must not expose a partial or mismatched transcript"
                );
                let transcript_page = raw_mcp_call(
                    client,
                    "voice.list_transcripts",
                    json!({"message_id":voice_message_id,"query":transcript,"limit":1}),
                )
                .await?;
                let transcript_rows = transcript_page["rows"]
                    .as_array()
                    .context("transcript listing must return a rows array")?;
                ensure!(transcript_rows.len() <= 1);
                if let Some(row) = transcript_rows.first() {
                    ensure!(
                        row["status"] == "sent"
                            && row["raw_transcript"] == transcript
                            && row["cleaned_text"] == transcript,
                        "listed transcript fields must come from one committed sent row"
                    );
                }
                let mut cursor: Option<String> = None;
                for _ in 0..7 {
                    let mut arguments = json!({
                        "table": "telegram_messages",
                        "columns": ["message_id", "text"],
                        "filters": [{"column": "user_id", "op": "eq", "value": user_id}],
                        "order_by": [{"column": "message_id", "direction": "asc"}],
                        "limit": 2
                    });
                    if let Some(value) = cursor.take() {
                        arguments["cursor"] = Value::String(value);
                    }
                    let page = raw_mcp_call(client, "db.select", arguments).await?;
                    let rows = page["rows"]
                        .as_array()
                        .context("concurrent select must return a rows array")?;
                    ensure!(rows.len() <= 2, "page exceeds its requested size");
                    let mut page_ids = BTreeSet::new();
                    for row in rows {
                        let message_id = row["message_id"]
                            .as_i64()
                            .context("message key must remain an integer")? as i32;
                        ensure!(allowed_ids.contains(&message_id), "page returned a foreign fixture key");
                        ensure!(page_ids.insert(message_id), "one page must not duplicate a primary key");
                        ensure!(row["text"].is_string(), "edited text must remain a string");
                    }
                    let has_more = page["has_more"]
                        .as_bool()
                        .context("has_more must remain boolean")?;
                    cursor = page["next_cursor"].as_str().map(ToOwned::to_owned);
                    ensure!(has_more == cursor.is_some(), "cursor and has_more must agree");
                    if !has_more {
                        break;
                    }
                }
                ensure!(cursor.is_none(), "concurrent page scan must reach the end of all fixture rows");
                tokio::task::yield_now().await;
            }
            Ok(())
        }

        let [client_a, client_b] = clients.as_mut_slice() else {
            anyhow::bail!("two MCP clients must be started for the concurrency test");
        };
        let reader_a = read_page(
            client_a,
            barrier.clone(),
            user_id,
            allowed_ids.clone(),
            voice_message_id,
            transcript.clone(),
        );
        let reader_b = read_page(
            client_b,
            barrier,
            user_id,
            allowed_ids,
            voice_message_id,
            transcript,
        );
        let (writer_result, reader_a_result, reader_b_result) =
            tokio::join!(writer, reader_a, reader_b);
        clients[0].close().await?;
        clients[1].close().await?;
        writer_result?;
        reader_a_result?;
        reader_b_result?;
        Ok::<_, anyhow::Error>(())
    }
    .await;

    let cleanup_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await?;
    let transcript_cleanup =
        query("delete from voice_transcription_jobs where chat_id = $1 and message_id = $2")
            .bind(chat_id)
            .bind(voice_message_id)
            .execute(&cleanup_pool)
            .await?;
    ensure!(
        transcript_cleanup.rows_affected() == 1,
        "concurrent transcript fixture must be removed"
    );
    let message_cleanup =
        query("delete from telegram_messages where chat_id = $1 and user_id = $2")
            .bind(chat_id)
            .bind(user_id)
            .execute(&cleanup_pool)
            .await?;
    cleanup_pool.close().await;
    ensure!(
        message_cleanup.rows_affected() == 13,
        "all eight initial, four inserted, and one voice-message fixtures must be removed"
    );
    scenario
}

#[ignore = "requires TEST_DATABASE_URL and the exact local public production snapshot"]
#[tokio::test]
async fn public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp()
-> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("exhaustive public MCP snapshot retrieval", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL must point to the local public production snapshot");
        let manifest = manifest_path();
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", &manifest)
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");

        let transport = TokioChildProcess::new(command)?;
        let mut client = ().serve(transport).await?;
        let tools = client.list_tools(None).await?;
        let tool_names = tools
            .tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<BTreeSet<_>>();
        let expected_tools = [
            "ask.list_runs",
            "chat.count_messages",
            "chat.count_word_occurrences",
            "chat.get_media",
            "chat.get_message",
            "chat.get_message_context",
            "chat.get_recent_messages",
            "chat.get_reply_thread",
            "chat.get_user_interactions",
            "chat.get_user_profile",
            "chat.resolve_user",
            "chat.search_messages",
            "chat.search_messages_batch",
            "db.aggregate",
            "db.count",
            "db.describe_table",
            "db.fetch_row",
            "db.list_tables",
            "db.read_text",
            "db.search_text",
            "db.select",
            "llm.list_generations",
            "memory.list_notes",
            "moderation.list_spammers",
            "notes.list_chat",
            "notes.list_user",
            "search.list_runs",
            "voice.list_transcripts",
            "youtube.get_subtitles",
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        ensure!(tool_names == expected_tools, "public MCP tool registry drifted");
        ensure!(
            tools.tools.iter().all(|tool| {
                tool.input_schema.get("type") == Some(&Value::String("object".into()))
            }),
            "every public tool must publish an object input schema"
        );
        for tool in &tools.tools {
            let invalid = client
                .call_tool(
                    CallToolRequestParams::new(tool.name.to_string()).with_arguments(
                        json!({"__mcp_audit_unknown_field": true})
                            .as_object()
                            .context("invalid tool args must be an object")?
                            .clone(),
                    ),
                )
                .await;
            ensure!(
                invalid.is_err()
                    || invalid.is_ok_and(|result| result.is_error.unwrap_or(false)),
                "{} must reject an unknown input field",
                tool.name
            );
        }

        let tables = raw_mcp_call(
            &mut client,
            "db.list_tables",
            json!({}),
        )
        .await?;
        let table_rows = tables["tables"]
            .as_array()
            .context("db.list_tables must return a tables array")?;
        let listed_names = table_rows
            .iter()
            .filter_map(|row| row["name"].as_str())
            .collect::<BTreeSet<_>>();
        let expected_names = [
            "admin_events",
            "ask_runs",
            "ask_tool_calls",
            "llm_generations",
            "post_comment_jobs",
            "post_history_entries",
            "search_runs",
            "telegram_chat_member_events",
            "telegram_chat_member_snapshots",
            "telegram_chat_notes",
            "telegram_chat_users",
            "telegram_message_edits",
            "telegram_message_reaction_counts",
            "telegram_message_reactions",
            "telegram_messages",
            "telegram_new_user_profile_audits",
            "telegram_poll_options",
            "telegram_profile_identity_observations",
            "telegram_user_notes",
            "telegram_user_profiles",
            "voice_transcription_jobs",
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        ensure!(listed_names == expected_names, "public MCP view inventory drifted");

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
        let public_state_before = public_view_fingerprints(&pool, &expected_names).await?;
        let (sample_chat_id, sample_message_id, sample_user_id, sample_text):
            (i64, i32, i64, String) = sqlx::query_as(
            "select chat_id, message_id, user_id, text from mcp_public.telegram_messages where text is not null and btrim(text) <> '' and user_id is not null order by created_at desc, message_id desc limit 1",
        )
        .fetch_one(&pool)
        .await?;
        let (long_chat_id, long_message_id, long_text): (i64, i32, String) = sqlx::query_as(
            "select chat_id, message_id, text from mcp_public.telegram_messages where text is not null order by char_length(text) desc, chat_id, message_id limit 1",
        )
        .fetch_one(&pool)
        .await?;
        ensure!(long_text.chars().count() > 1, "snapshot must contain readable text");
        let second_user_id: i64 = sqlx::query_scalar(
            "select telegram_user_id from mcp_public.telegram_user_profiles where telegram_user_id <> $1 order by telegram_user_id limit 1",
        )
        .bind(sample_user_id)
        .fetch_one(&pool)
        .await?;
        let (deployed_bot_message_id, deployed_bot_text): (i32, String) = sqlx::query_as(
            r#"
            with eligible as (
                select message_id, text
                from mcp_public.telegram_messages
                where user_id = 8907803505
                  and text is not null and length(btrim(text)) >= 24
                  and deleted_by_bot_at is null and spam_marked_at is null
                  and not coalesce(is_forwarded, false)
                  and not coalesce(is_automatic_forward, false)
            ), candidates as (
                select message_id, substring(text from 1 for 24) as phrase
                from eligible
            )
            select candidate.message_id, candidate.phrase
            from candidates candidate
            where not exists (
                select 1 from eligible other
                where other.message_id <> candidate.message_id
                  and position(lower(candidate.phrase) in lower(other.text)) > 0
            )
            order by candidate.message_id desc
            limit 1
            "#,
        )
        .fetch_one(&pool)
        .await?;
        let deployed_bot_count_sql: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages where user_id = 8907803505 and deleted_by_bot_at is null and spam_marked_at is null and not coalesce(is_forwarded, false) and not coalesce(is_automatic_forward, false)",
        )
        .fetch_one(&pool)
        .await?;
        let deployed_bot_count = raw_mcp_call(
            &mut client,
            "chat.count_messages",
            json!({"user_id": 8907803505_i64}),
        )
        .await?;
        ensure!(deployed_bot_count["count"] == deployed_bot_count_sql);
        let deployed_bot_search = raw_mcp_call(
            &mut client,
            "chat.search_messages",
            json!({"user_id": 8907803505_i64, "query": deployed_bot_text, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        ensure!(
            deployed_bot_search["total_count"] == 1
                && deployed_bot_search["messages"][0]["message_id"] == deployed_bot_message_id
        );
        let deployed_bot_recent = raw_mcp_call(
            &mut client,
            "chat.get_recent_messages",
            json!({"user_id": 8907803505_i64, "limit": 200}),
        )
        .await?;
        ensure!(deployed_bot_recent["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| message["message_id"] == deployed_bot_message_id)
        }));
        let deployed_bot_get = raw_mcp_call(
            &mut client,
            "chat.get_message",
            json!({"message_id": deployed_bot_message_id}),
        )
        .await?;
        ensure!(deployed_bot_get["found"] == true, "deployed bot message must be visible by ID");
        ensure!(deployed_bot_get["message"]["message_id"] == deployed_bot_message_id);
        ensure!(
            deployed_bot_get["message"]["text"]
                .as_str()
                .is_some_and(|text| text.contains(&deployed_bot_text)),
            "get_message must return the searched deployed-bot text"
        );
        let deployed_bot_context = raw_mcp_call(
            &mut client,
            "chat.get_message_context",
            json!({"message_id": deployed_bot_message_id, "before": 0, "after": 0}),
        )
        .await?;
        ensure!(
            deployed_bot_context["context"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == deployed_bot_message_id
                        && message["text"]
                            .as_str()
                            .is_some_and(|text| text.contains(&deployed_bot_text))
                })
            }),
            "message context must return the same deployed-bot message as search/get"
        );
        let deployed_bot_thread = raw_mcp_call(
            &mut client,
            "chat.get_reply_thread",
            json!({"message_id": deployed_bot_message_id}),
        )
        .await?;
        ensure!(
            deployed_bot_thread["thread"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["message_id"] == deployed_bot_message_id
                        && message["text"]
                            .as_str()
                            .is_some_and(|text| text.contains(&deployed_bot_text))
                })
            }),
            "reply thread must return the same deployed-bot message as search/get"
        );
        let photo_message_id: i32 = sqlx::query_scalar(
            "select message_id from mcp_public.telegram_messages where has_photo order by message_id limit 1",
        )
        .fetch_one(&pool)
        .await?;
        let sample_text = sample_text.chars().take(24).collect::<String>();
        let valid_seeds = [
            ("ask.list_runs", json!({})),
            ("chat.count_messages", json!({"user_id": sample_user_id})),
            ("chat.count_word_occurrences", json!({"query": "бот", "user_id": sample_user_id})),
            ("chat.get_media", json!({"message_id": photo_message_id})),
            ("chat.get_message", json!({"message_id": sample_message_id})),
            ("chat.get_message_context", json!({"message_id": sample_message_id, "before": 1, "after": 1})),
            ("chat.get_recent_messages", json!({"user_id": sample_user_id, "limit": 1})),
            ("chat.get_reply_thread", json!({"message_id": sample_message_id})),
            ("chat.get_user_interactions", json!({"first_user_id": sample_user_id, "second_user_id": second_user_id, "limit": 1})),
            ("chat.get_user_profile", json!({"telegram_user_id": sample_user_id})),
            ("chat.resolve_user", json!({"telegram_user_id": sample_user_id})),
            ("chat.search_messages", json!({"query": sample_text, "match_mode": "literal", "limit": 1})),
            ("chat.search_messages_batch", json!({"queries": [sample_text], "match_mode": "literal", "limit_per_query": 1})),
            ("db.aggregate", json!({"table": "telegram_messages", "operation": "count"})),
            ("db.count", json!({"table": "telegram_messages"})),
            ("db.describe_table", json!({"table": "telegram_messages"})),
            ("db.fetch_row", json!({"table": "telegram_messages", "key": {"chat_id": sample_chat_id, "message_id": sample_message_id}, "columns": ["message_id"]})),
            ("db.list_tables", json!({})),
            ("db.read_text", json!({"table": "telegram_messages", "column": "text", "key": {"chat_id": sample_chat_id, "message_id": sample_message_id}, "offset": 0, "limit": 24})),
            ("db.search_text", json!({"table": "telegram_messages", "column": "text", "query": sample_text, "columns": ["message_id"], "limit": 1})),
            ("db.select", json!({"table": "telegram_messages", "columns": ["chat_id", "message_id"], "limit": 1})),
            ("llm.list_generations", json!({})),
            ("memory.list_notes", json!({"limit": 1})),
            ("moderation.list_spammers", json!({})),
            ("notes.list_chat", json!({})),
            ("notes.list_user", json!({"telegram_user_id": sample_user_id})),
            ("search.list_runs", json!({})),
            ("voice.list_transcripts", json!({"limit": 1})),
            ("youtube.get_subtitles", json!({"urls": ["https://youtu.be/abcdefghijk"], "max_chars": 256})),
        ];
        ensure!(valid_seeds.len() == expected_tools.len());
        for (tool, arguments) in &valid_seeds {
            let arguments = arguments
                .as_object()
                .context("valid MCP seed must be an object")?
                .clone();
            let response = client
                .call_tool(CallToolRequestParams::new(*tool).with_arguments(arguments))
                .await;
            let intentionally_disabled =
                matches!(*tool, "chat.get_media" | "youtube.get_subtitles");
            if intentionally_disabled {
                ensure!(
                    response.is_err()
                        || response.is_ok_and(|result| result.is_error.unwrap_or(false)),
                    "{tool} is expected to report that its optional service is disabled"
                );
            } else {
                let response = response?;
                ensure!(
                    !response.is_error.unwrap_or(false),
                    "{tool} valid seed returned an unexpected tool error"
                );
                ensure!(!response.content.is_empty(), "{tool} must return a typed content block");
            }
        }

        let seed_by_tool = valid_seeds
            .iter()
            .map(|(tool, arguments)| (*tool, arguments.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut schema_cases = 0usize;
        for tool in &tools.tools {
            let Some(seed) = seed_by_tool.get(tool.name.as_ref()) else {
                continue;
            };
            for (field, mut arguments) in schema_invalid_type_cases(&tool.input_schema) {
                let object = arguments
                    .as_object_mut()
                    .context("schema-generated arguments must be an object")?;
                let invalid = object
                    .remove(&field)
                    .context("schema-generated case must contain its field")?;
                let mut arguments = seed
                    .as_object()
                    .context("valid tool seed must be an object")?
                    .clone();
                arguments.insert(field.clone(), invalid);
                let response = tokio::time::timeout(
                    Duration::from_secs(2),
                    client.call_tool(
                        CallToolRequestParams::new(tool.name.to_string())
                            .with_arguments(arguments),
                    ),
                )
                .await
                .with_context(|| format!("{}.{field} malformed input timed out", tool.name))?;
                ensure!(
                    response.is_err()
                        || response.is_ok_and(|result| result.is_error.unwrap_or(false)),
                    "{} accepted a schema-invalid value for {field}",
                    tool.name
                );
                schema_cases += 1;
            }
        }
        ensure!(
            schema_cases >= expected_tools.len(),
            "schema-driven invalid-input smoke must cover every tool with an invalid field; covered {schema_cases} cases"
        );
        let invalid_seeds = [
            ("chat.get_media", json!({"message_id": 0})),
            ("chat.get_user_interactions", json!({"first_user_id": sample_user_id, "second_user_id": sample_user_id})),
            ("chat.search_messages", json!({"query": " ", "match_mode": "literal"})),
            ("db.read_text", json!({"table": "telegram_messages", "column": "text", "key": {"chat_id": sample_chat_id, "message_id": sample_message_id}, "offset": -1})),
            ("db.select", json!({"table": "telegram_messages", "columns": ["raw_json"], "limit": 1})),
            ("db.select", json!({"table": "__private", "columns": ["id"], "limit": 1})),
        ];
        for (tool, arguments) in invalid_seeds {
            let arguments = arguments
                .as_object()
                .context("invalid MCP seed must be an object")?
                .clone();
            let rejected = client
                .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
                .await;
            ensure!(
                rejected.is_err()
                    || rejected.is_ok_and(|response| response.is_error.unwrap_or(false)),
                "{tool} must reject its invalid boundary seed"
            );
        }
        if let Some(foreign_message_id) = sqlx::query_scalar::<_, i32>(
            "select source.message_id from public.telegram_messages source where source.chat_id <> -1001932061163 and not exists (select 1 from mcp_public.telegram_messages visible where visible.message_id = source.message_id) order by source.message_id desc limit 1",
        )
        .fetch_optional(&pool)
        .await?
        {
            let foreign = raw_mcp_call(
                &mut client,
                "chat.get_message",
                json!({"message_id": foreign_message_id}),
            )
            .await?;
            ensure!(foreign["found"] == false, "message from another chat must not be visible");
        }
        for table in &expected_names {
            let description = raw_mcp_call(
                &mut client,
                "db.describe_table",
                json!({"table": table}),
            )
            .await?;
            let primary_key = description["primary_key"]
                .as_array()
                .with_context(|| format!("{table} description must expose its primary key"))?
                .iter()
                .map(|column| {
                    column
                        .as_str()
                        .map(str::to_owned)
                        .context("primary key entries must be strings")
                })
                .collect::<Result<Vec<_>>>()?;
            ensure!(!primary_key.is_empty(), "{table} must have a stable primary key");
            let all_columns = description["columns"]
                .as_array()
                .with_context(|| format!("{table} description must expose its columns"))?
                .iter()
                .map(|column| {
                    column["name"]
                        .as_str()
                        .map(str::to_owned)
                        .context("described column must have a name")
                })
                .collect::<Result<Vec<_>>>()?;
            ensure!(!all_columns.is_empty(), "{table} must expose reviewed columns");
            let column_types = description["columns"]
                .as_array()
                .context("described columns must be an array")?
                .iter()
                .map(|column| {
                    Ok((
                        column["name"]
                            .as_str()
                            .context("described column must have a name")?
                            .to_owned(),
                        column["type"]
                            .as_str()
                            .context("described column must have a PostgreSQL type")?
                            .to_owned(),
                    ))
                })
                .collect::<Result<BTreeMap<_, _>>>()?;

            let count = raw_mcp_call(
                &mut client,
                "db.count",
                json!({"table": table}),
            )
            .await?;
            let sql_count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "select count(*) from mcp_public.\"{table}\""
            )))
            .fetch_one(&pool)
            .await?;
            ensure!(
                count["count"].as_i64() == Some(sql_count),
                "{table} MCP count must match the independent SQL count"
            );

            ensure!(!primary_key.is_empty(), "{table} must expose a primary key");
            let quoted_key = primary_key
                .iter()
                .map(|column| quote_test_identifier(column))
                .collect::<Result<Vec<_>>>()?;
            let key_expression = format!("jsonb_build_array({})", quoted_key.join(", "));
            let sql = format!(
                "select {key_expression} from mcp_public.{} order by {}",
                quote_test_identifier(table)?,
                quoted_key.join(", ")
            );
            let expected = sqlx::query_scalar::<_, Value>(sqlx::AssertSqlSafe(sql))
                .fetch_all(&pool)
                .await?;
            ensure!(
                expected.len() as i64 == sql_count,
                "{table} independent primary-key oracle must match count"
            );
            let non_key_columns = all_columns
                .iter()
                .filter(|column| !primary_key.contains(column))
                .cloned()
                .collect::<Vec<_>>();
            let non_key_capacity = 40usize.saturating_sub(primary_key.len());
            ensure!(non_key_capacity > 0, "{table} primary key exceeds select column limit");
            let mut column_batches = if non_key_columns.is_empty() {
                vec![primary_key.clone()]
            } else {
                non_key_columns
                    .chunks(non_key_capacity)
                    .map(|batch| {
                        primary_key
                            .iter()
                            .cloned()
                            .chain(batch.iter().cloned())
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            };
            if column_batches.is_empty() {
                column_batches.push(primary_key.clone());
            }

            if let Some(first_key) = expected.first().and_then(Value::as_array) {
                let key = primary_key
                    .iter()
                    .cloned()
                    .zip(first_key.iter().cloned())
                    .collect::<serde_json::Map<_, _>>();
                for columns in &column_batches {
                    let fetched = raw_mcp_call(
                        &mut client,
                        "db.fetch_row",
                        json!({"table": table, "key": key, "columns": columns}),
                    )
                    .await?;
                    let row = fetched["row"].as_object().with_context(|| {
                        format!("{table} representative PK fetch must return a row")
                    })?;
                    for column in columns {
                        ensure!(
                            row.get(column).is_some(),
                            "{table} PK fetch omitted selected public column {column}"
                        );
                    }
                    for (column, value) in primary_key.iter().zip(first_key) {
                        ensure!(row.get(column) == Some(value), "{table} PK fetch changed {column}");
                    }
                }
            }

            for (batch_index, columns) in column_batches.iter().enumerate() {
                eprintln!(
                    "public snapshot full-row scan started: table={table}, batch={batch_index}, columns={}",
                    columns.len()
                );
                let mut actual = Vec::with_capacity(expected.len());
                let mut truncated_fields = BTreeSet::new();
                let prefix_len = primary_key.len().saturating_sub(1);
                let mut group_start = 0;
                while group_start < expected.len() {
                    let first_key = expected[group_start]
                        .as_array()
                        .context("SQL primary key oracle must return arrays")?;
                    let mut group_end = group_start + 1;
                    while group_end < expected.len()
                        && expected[group_end].as_array().is_some_and(|key| {
                            key.get(..prefix_len) == first_key.get(..prefix_len)
                        })
                    {
                        group_end += 1;
                    }

                    let mut page_start = group_start;
                    let mut after_last: Option<Value> = None;
                    while page_start < group_end {
                        let expected_first_key = expected[page_start]
                            .as_array()
                            .context("SQL primary key oracle must return arrays")?;
                        let mut filters = primary_key[..prefix_len]
                            .iter()
                            .zip(first_key)
                            .map(|(column, value)| {
                                json!({"column": column, "op": "eq", "value": value})
                            })
                            .collect::<Vec<_>>();
                        let last_column = primary_key
                            .last()
                            .context("SQL primary key must not be empty")?;
                        if let Some(value) = &after_last {
                            filters.push(json!({"column": last_column, "op": "gt", "value": value}));
                        }
                        let page = raw_mcp_call(
                            &mut client,
                            "db.select",
                            json!({
                                "table": table,
                                "columns": columns,
                                "filters": filters,
                                "order_by": primary_key.iter().map(|column| json!({"column": column, "direction": "asc"})).collect::<Vec<_>>(),
                                "limit": 200,
                            }),
                        )
                        .await
                        .with_context(|| format!("{table} keyset page at row {page_start} failed"))?;
                        let page_rows = page["rows"]
                            .as_array()
                            .with_context(|| format!("{table} page must return rows"))?;
                        ensure!(!page_rows.is_empty(), "{table} keyset page unexpectedly empty");
                        let page_end = page_start + page_rows.len();
                        ensure!(page_end <= group_end, "{table} keyset page exceeded its PK group");
                        let first_page_key = expected_first_key;
                        let last_page_key = expected[page_end - 1]
                            .as_array()
                            .context("SQL primary key oracle must return arrays")?;
                        let oracle_rows = sql_oracle_public_rows(
                            &pool,
                            table,
                            &primary_key,
                            columns,
                            &column_types,
                            first_page_key,
                            last_page_key,
                        )
                        .await?;
                        ensure!(
                            oracle_rows.len() == page_rows.len(),
                            "{table} SQL/MCP keyset page lengths differ at row {page_start}: oracle={}, mcp={}, expected={}",
                            oracle_rows.len(),
                            page_rows.len(),
                            page_rows.len()
                        );
                        for (row_index, (row, oracle_row)) in
                            page_rows.iter().zip(&oracle_rows).enumerate()
                        {
                            for column in columns {
                                ensure!(
                                    row.get(column).is_some(),
                                    "{table} row must include every requested public column; missing {column}"
                                );
                            }
                            let row_object = row
                                .as_object()
                                .context("MCP select row must be an object")?;
                            let oracle_object = oracle_row
                                .as_object()
                                .context("SQL oracle row must be an object")?;
                            let mismatched_columns = columns
                                .iter()
                                .chain(std::iter::once(&"_truncated_fields".to_owned()))
                                .filter(|column| row_object.get(*column) != oracle_object.get(*column))
                                .cloned()
                                .collect::<Vec<_>>();
                            let mismatch_shapes = mismatched_columns
                                .iter()
                                .map(|column| {
                                    let actual = row_object.get(column).map(json_shape_summary);
                                    let oracle = oracle_object.get(column).map(json_shape_summary);
                                    (column, actual, oracle)
                                })
                                .collect::<Vec<_>>();
                            let mismatch_paths = mismatched_columns
                                .iter()
                                .filter_map(|column| {
                                    let mut paths = Vec::new();
                                    if let (Some(actual), Some(oracle)) =
                                        (row_object.get(column), oracle_object.get(column))
                                    {
                                        differing_json_paths(
                                            actual,
                                            oracle,
                                            column,
                                            &mut paths,
                                            8,
                                        );
                                    }
                                    (!paths.is_empty()).then_some((column, paths))
                                })
                                .collect::<Vec<_>>();
                            ensure!(
                                mismatched_columns.is_empty(),
                                "{table} MCP values differ from the independent SQL oracle at row {}: columns={mismatched_columns:?}, shapes={mismatch_shapes:?}, paths={mismatch_paths:?}",
                                page_start + row_index
                            );
                            if let Some(fields) = row["_truncated_fields"].as_array() {
                                for field in fields {
                                    truncated_fields.insert(
                                        field
                                            .as_str()
                                            .context("truncation marker must name a column")?
                                            .to_owned(),
                                    );
                                }
                            }
                            let values = primary_key
                                .iter()
                                .map(|column| {
                                    row.get(column)
                                        .cloned()
                                        .with_context(|| format!("{table}.{column} missing from row"))
                                })
                                .collect::<Result<Vec<_>>>()?;
                            actual.push(Value::Array(values));
                        }
                        after_last = last_page_key.last().cloned();
                        let has_more = page["has_more"]
                            .as_bool()
                            .context("has_more must be boolean")?;
                        ensure!(
                            has_more == (page_end < group_end),
                            "{table} MCP has_more disagrees with the independent PK oracle at row {page_end}"
                        );
                        page_start = page_end;
                    }
                    group_start = group_end;
                }
                ensure!(
                    actual == expected,
                    "{table} MCP column batch {batch_index} must return every primary key exactly once: expected {}, got {}, first mismatch index {:?}, same_set={}, expected_first_types={:?}, actual_first_types={:?}",
                    expected.len(),
                    actual.len(),
                    expected.iter().zip(&actual).position(|(left, right)| left != right),
                    sorted_key_set(&expected) == sorted_key_set(&actual),
                    expected.first().map(json_key_types),
                    actual.first().map(json_key_types),
                );
                ensure!(actual.len() == expected.len());
                ensure!(
                    truncated_fields.iter().all(|field| columns.contains(field)),
                    "{table} truncation markers must refer only to requested columns"
                );
                if !truncated_fields.is_empty() {
                    println!(
                        "public MCP select reported explicitly truncated fields: table={table}, batch={batch_index}, columns={truncated_fields:?}"
                    );
                }
                eprintln!(
                    "public snapshot full-row scan passed: table={table}, batch={batch_index}, rows={}",
                    actual.len()
                );
            }
        }

        let one = raw_mcp_call(
            &mut client,
            "db.select",
            json!({"table":"telegram_messages","columns":["chat_id","message_id"],"limit":1}),
        )
        .await?;
        ensure!(one["rows"].as_array().is_some_and(|rows| rows.len() == 1));
        ensure!(one["has_more"] == true);
        let message_rows: i64 = sqlx::query_scalar(
            "select count(*) from mcp_public.telegram_messages",
        )
        .fetch_one(&pool)
        .await?;
        ensure!(
            message_rows >= 200,
            "local snapshot must contain 200 public messages for the exact limit boundary test"
        );
        let maximum_page = raw_mcp_call(
            &mut client,
            "db.select",
            json!({
                "table":"telegram_messages",
                "columns":["chat_id","message_id"],
                "order_by":[
                    {"column":"chat_id","direction":"asc"},
                    {"column":"message_id","direction":"asc"}
                ],
                "limit":200
            }),
        )
        .await?;
        ensure!(
            maximum_page["rows"].as_array().is_some_and(|rows| rows.len() == 200),
            "limit 200 must return exactly 200 rows when at least 200 are available"
        );
        ensure!(maximum_page["has_more"] == true);
        ensure!(maximum_page["next_cursor"].as_str().is_some());
        let oversized = client
            .call_tool(
                CallToolRequestParams::new("db.select").with_arguments(
                    json!({"table":"telegram_messages","columns":["chat_id","message_id"],"limit":201})
                        .as_object()
                        .context("select args must be an object")?
                        .clone(),
                ),
            )
            .await;
        ensure!(
            oversized.is_err() || oversized.is_ok_and(|result| result.is_error.unwrap_or(false)),
            "limit 201 must be rejected"
        );

        let invalid_cursor = client
            .call_tool(
                CallToolRequestParams::new("db.select").with_arguments(
                    json!({"table":"telegram_messages","columns":["chat_id","message_id"],"limit":1,"cursor":"invalid"})
                        .as_object()
                        .context("cursor args must be an object")?
                        .clone(),
                ),
            )
            .await;
        ensure!(
            invalid_cursor.is_err()
                || invalid_cursor.is_ok_and(|result| result.is_error.unwrap_or(false)),
            "invalid cursor must be rejected"
        );

        let mut reconstructed = String::new();
        let mut offset = 0_i64;
        let mut revision: Option<String> = None;
        loop {
            let mut arguments = json!({
                "table": "telegram_messages",
                "column": "text",
                "key": {"chat_id": long_chat_id, "message_id": long_message_id},
                "offset": offset,
                "limit": 127,
            });
            if let Some(value) = &revision {
                arguments["revision"] = Value::String(value.clone());
            }
            let page = raw_mcp_call(&mut client, "db.read_text", arguments).await?;
            ensure!(page["found"] == true);
            ensure!(page["offset"].as_i64() == Some(offset));
            if revision.is_none() {
                revision = Some(
                    page["revision"]
                        .as_str()
                        .context("text page must carry a revision")?
                        .to_owned(),
                );
            }
            let chunk = page["text"]
                .as_str()
                .context("text page must contain a string")?;
            ensure!(page["returned_chars"].as_i64() == Some(chunk.chars().count() as i64));
            reconstructed.push_str(chunk);
            if page["has_more"] == false {
                ensure!(page["next_offset"].is_null());
                break;
            }
            let next_offset = page["next_offset"]
                .as_i64()
                .context("continued text page must include next_offset")?;
            ensure!(next_offset > offset, "text cursor must make forward progress");
            offset = next_offset;
        }
        ensure!(
            reconstructed == long_text,
            "Unicode cursor pages must reconstruct the selected local snapshot text exactly"
        );

        let public_state_after = public_view_fingerprints(&pool, &expected_names).await?;
        ensure!(
            public_state_after == public_state_before,
            "MCP read-only contract changed public database state"
        );
        client.close().await?;
        pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_primary_key_fetch_and_rejections_cover_every_view() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("all-view primary-key fetch and rejection matrix", async {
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

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;
        let catalog = raw_mcp_call(&mut client, "db.list_tables", json!({})).await?;
        let tables = catalog["tables"]
            .as_array()
            .context("db.list_tables must return a table array")?;
        let mut checked = BTreeSet::new();
        let mut fetched_views = BTreeSet::new();

        for table in tables {
            let name = table["name"]
                .as_str()
                .context("catalog table names must be strings")?;
            ensure!(
                name.bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
                "manifest table identifier must be safe in the independent SQL oracle"
            );
            let description = raw_mcp_call(
                &mut client,
                "db.describe_table",
                json!({"table": name}),
            )
            .await?;
            let primary_key = description["primary_key"]
                .as_array()
                .context("each view must advertise a primary key")?
                .iter()
                .map(|column| {
                    let column = column
                        .as_str()
                        .context("primary-key column names must be strings")?;
                    ensure!(
                        column
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
                        "manifest primary-key column must be a safe identifier"
                    );
                    Ok(column.to_owned())
                })
                .collect::<Result<Vec<_>>>()?;
            ensure!(!primary_key.is_empty(), "{name} must have a primary key");

            let json_fields = primary_key
                .iter()
                .map(|column| format!("'{column}', v.\"{column}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let order_by = primary_key
                .iter()
                .map(|column| format!("v.\"{column}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "select jsonb_build_object({json_fields}) from mcp_public.\"{name}\" v order by {order_by} limit 1"
            );
            let expected_key: Option<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_optional(&pool)
                .await
                .with_context(|| format!("independent key oracle failed for {name}"))?;
            if let Some(expected_key) = expected_key {
                let columns = Value::Array(primary_key.iter().map(|column| json!(column)).collect());
                let fetched = raw_mcp_call(
                    &mut client,
                    "db.fetch_row",
                    json!({"table": name, "key": expected_key.clone(), "columns": columns}),
                )
                .await?;
                let fetched_row = fetched["row"]
                    .as_object()
                    .with_context(|| format!("db.fetch_row must return a row for {name}"))?;
                for column in &primary_key {
                    ensure!(
                        fetched_row.get(column) == expected_key.get(column),
                        "{name} fetch_row changed primary-key column {column}"
                    );
                }
                fetched_views.insert(name.to_owned());
            } else {
                eprintln!("public snapshot has no row to key-fetch in {name}");
            }

            let forbidden_column = client
                .call_tool(
                    CallToolRequestParams::new("db.select").with_arguments(
                        json!({"table": name, "columns": ["raw_json"], "limit": 1})
                            .as_object()
                            .context("forbidden-column request must be an object")?
                            .clone(),
                    ),
                )
                .await;
            ensure!(
                forbidden_column.is_err()
                    || forbidden_column.is_ok_and(|result| result.is_error.unwrap_or(false)),
                "{name} must reject the private raw_json column"
            );

            let invalid_cursor = client
                .call_tool(
                    CallToolRequestParams::new("db.select").with_arguments(
                        json!({
                            "table": name,
                            "columns": primary_key,
                            "limit": 1,
                            "cursor": "invalid"
                        })
                        .as_object()
                        .context("invalid-cursor request must be an object")?
                        .clone(),
                    ),
                )
                .await;
            ensure!(
                invalid_cursor.is_err()
                    || invalid_cursor.is_ok_and(|result| result.is_error.unwrap_or(false)),
                "{name} must reject a malformed pagination cursor"
            );
            checked.insert(name.to_owned());
        }

        ensure!(
            checked.len() == tables.len(),
            "private-column and cursor rejections must cover every public view"
        );
        eprintln!(
            "public snapshot primary-key fetch samples: {}/{} views contain rows",
            fetched_views.len(),
            tables.len()
        );
        client.close().await?;
        pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL pointing to the local production snapshot"]
#[tokio::test]
async fn public_snapshot_observed_message_variants_roundtrip_through_teloxide_types() -> Result<()>
{
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("observed Telegram message variant round-trip", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;

        // These fields cover the pinned MessageKind service variants and the
        // common media variants. The snapshot also contains Telegram Desktop
        // export JSON (whose `date` is a string), so only sample canonical Bot
        // API payloads here. The values are never printed or written.
        let expected = [
            ("new_chat_members", "NewChatMembers", None),
            ("left_chat_member", "LeftChatMember", None),
            ("new_chat_title", "NewChatTitle", None),
            ("new_chat_photo", "NewChatPhoto", None),
            ("delete_chat_photo", "DeleteChatPhoto", None),
            ("group_chat_created", "GroupChatCreated", None),
            ("supergroup_chat_created", "SupergroupChatCreated", None),
            ("channel_chat_created", "ChannelChatCreated", None),
            ("message_auto_delete_timer_changed", "MessageAutoDeleteTimerChanged", None),
            ("pinned_message", "Pinned", None),
            ("chat_shared", "ChatShared", None),
            ("users_shared", "UsersShared", None),
            ("invoice", "Invoice", None),
            ("successful_payment", "SuccessfulPayment", None),
            ("refunded_payment", "RefundedPayment", None),
            ("connected_website", "ConnectedWebsite", None),
            ("write_access_allowed", "WriteAccessAllowed", None),
            ("passport_data", "PassportData", None),
            ("dice", "Dice", None),
            ("proximity_alert_triggered", "ProximityAlertTriggered", None),
            ("boost_added", "ChatBoostAdded", None),
            ("chat_background_set", "ChatBackground", None),
            ("checklist_tasks_done", "ChecklistTasksDone", None),
            ("checklist_tasks_added", "ChecklistTasksAdded", None),
            ("ton_wallet_transfer", "TonWalletTransfer", None),
            ("paid_messages_waived", "PaidMessagesWaived", None),
            ("community_chat_added", "CommunityChatAdded", None),
            ("community_chat_joined", "CommunityChatJoined", None),
            ("community_chat_removed", "CommunityChatRemoved", None),
            ("direct_message_price_changed", "DirectMessagePriceChanged", None),
            ("forum_topic_created", "ForumTopicCreated", None),
            ("forum_topic_edited", "ForumTopicEdited", None),
            ("forum_topic_closed", "ForumTopicClosed", None),
            ("forum_topic_reopened", "ForumTopicReopened", None),
            ("general_forum_topic_hidden", "GeneralForumTopicHidden", None),
            ("general_forum_topic_unhidden", "GeneralForumTopicUnhidden", None),
            ("giveaway", "Giveaway", None),
            ("giveaway_completed", "GiveawayCompleted", None),
            ("giveaway_created", "GiveawayCreated", None),
            ("giveaway_winners", "GiveawayWinners", None),
            ("paid_message_price_changed", "PaidMessagePriceChanged", None),
            ("suggested_post_approved", "SuggestedPostApproved", None),
            ("suggested_post_approval_failed", "SuggestedPostApprovalFailed", None),
            ("suggested_post_declined", "SuggestedPostDeclined", None),
            ("suggested_post_paid", "SuggestedPostPaid", None),
            ("suggested_post_refunded", "SuggestedPostRefunded", None),
            ("gift", "GiftInfo", None),
            ("unique_gift", "UniqueGiftInfo", None),
            ("chat_owner_left", "ChatOwnerLeft", None),
            ("chat_owner_changed", "ChatOwnerChanged", None),
            ("managed_bot_created", "ManagedBotCreated", None),
            ("poll_option_added", "PollOptionAdded", None),
            ("poll_option_deleted", "PollOptionDeleted", None),
            ("video_chat_scheduled", "VideoChatScheduled", None),
            ("video_chat_started", "VideoChatStarted", None),
            ("video_chat_ended", "VideoChatEnded", None),
            ("video_chat_participants_invited", "VideoChatParticipantsInvited", None),
            ("web_app_data", "WebAppData", None),
            ("animation", "Common", Some("Animation")),
            ("audio", "Common", Some("Audio")),
            ("contact", "Common", Some("Contact")),
            ("document", "Common", Some("Document")),
            ("paid_media", "Common", Some("PaidMedia")),
            ("game", "Common", Some("Game")),
            ("venue", "Common", Some("Venue")),
            ("location", "Common", Some("Location")),
            ("photo", "Common", Some("Photo")),
            ("live_photo", "Common", Some("LivePhoto")),
            ("rich_message", "Common", Some("RichMessage")),
            ("poll", "Common", Some("Poll")),
            ("checklist", "Common", Some("Checklist")),
            ("sticker", "Common", Some("Sticker")),
            ("story", "Common", Some("Story")),
            ("text", "Common", Some("Text")),
            ("video", "Common", Some("Video")),
            ("video_note", "Common", Some("VideoNote")),
            ("voice", "Common", Some("Voice")),
            ("migration", "Common", Some("Migration")),
        ];
        let fields = expected
            .iter()
            .map(|(field, _, _)| (*field).to_owned())
            .collect::<Vec<_>>();
        let samples = sqlx::query_scalar::<_, sqlx::types::Json<Value>>(
            "select to_jsonb(sample) from (select distinct on (fields.field) fields.field, messages.raw_json as message from public.telegram_messages messages cross join lateral jsonb_object_keys(messages.raw_json) as fields(field) where fields.field = any($1) and jsonb_typeof(messages.raw_json->'date') = 'number' order by fields.field, messages.chat_id, messages.message_id) sample order by sample.field",
        )
        .bind(&fields)
        .fetch_all(&pool)
        .await?;
        let mut observed = 0usize;
        let mut observed_fields = Vec::new();
        for sample in samples {
            let sample = sample.0;
            let field = sample["field"]
                .as_str()
                .context("snapshot sample must include its discriminator field")?;
            let (_, expected_message_kind, expected_media_kind) = expected
                .iter()
                .find(|(candidate, _, _)| *candidate == field)
                .with_context(|| format!("unexpected sampled message field {field}"))?;
            let original: Message = serde_json::from_value(sample["message"].clone())
                .with_context(|| format!("snapshot Telegram field {field} did not deserialize"))?;
            let debug_kind = format!("{:?}", original.kind);
            let actual_message_kind = debug_kind
                .split(['(', ' ', '{'])
                .next()
                .context("typed message kind must have a debug name")?;
            ensure!(
                actual_message_kind == *expected_message_kind,
                "snapshot field {field} selected the wrong typed message variant"
            );
            if let Some(expected_media_kind) = expected_media_kind {
                let MessageKind::Common(common) = &original.kind else {
                    anyhow::bail!("snapshot field {field} was expected to be common content");
                };
                let debug_media = format!("{:?}", common.media_kind);
                let actual_media_kind = debug_media
                    .split(['(', ' ', '{'])
                    .next()
                    .context("typed media kind must have a debug name")?;
                ensure!(
                    actual_media_kind == *expected_media_kind,
                    "snapshot field {field} selected the wrong typed media variant"
                );
            }
            let canonical = serde_json::to_value(&original)?;
            ensure!(canonical.get(field).is_some(), "snapshot field {field} was lost on serialization");
            let roundtrip: Message = serde_json::from_value(canonical)?;
            ensure!(roundtrip == original, "snapshot field {field} changed on typed round-trip");
            observed += 1;
            observed_fields.push(field.to_owned());
        }
        ensure!(observed > 0, "snapshot has no recognized typed Telegram payloads");
        eprintln!(
            "read-only typed Telegram snapshot round-trip: observed {observed}/{} payload variants: {}",
            expected.len(),
            observed_fields.join(", ")
        );
        pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL pointing to the local production snapshot"]
#[tokio::test]
async fn public_snapshot_all_mcp_tool_outputs_are_client_deserializable_objects() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("all MCP tool client output shapes", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let (sample_chat_id, sample_message_id, sample_user_id, sample_text):
            (i64, i32, i64, String) = sqlx::query_as(
            "select chat_id, message_id, user_id, text from mcp_public.telegram_messages where text is not null and btrim(text) <> '' and user_id is not null order by created_at desc, message_id desc limit 1",
        )
        .fetch_one(&pool)
        .await?;
        let second_user_id: i64 = sqlx::query_scalar(
            "select telegram_user_id from mcp_public.telegram_user_profiles where telegram_user_id <> $1 order by telegram_user_id limit 1",
        )
        .bind(sample_user_id)
        .fetch_one(&pool)
        .await?;
        let photo_message_id: i32 = sqlx::query_scalar(
            "select message_id from mcp_public.telegram_messages where has_photo order by message_id limit 1",
        )
        .fetch_one(&pool)
        .await?;
        let sample_text = sample_text.chars().take(24).collect::<String>();

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let transport = TokioChildProcess::new(command)?;
        let mut client = ().serve(transport).await?;
        let valid_seeds = [
            ("ask.list_runs", json!({})),
            ("chat.count_messages", json!({"user_id": sample_user_id})),
            ("chat.count_word_occurrences", json!({"query": "бот", "user_id": sample_user_id})),
            ("chat.get_media", json!({"message_id": photo_message_id})),
            ("chat.get_message", json!({"message_id": sample_message_id})),
            ("chat.get_message_context", json!({"message_id": sample_message_id, "before": 1, "after": 1})),
            ("chat.get_recent_messages", json!({"user_id": sample_user_id, "limit": 1})),
            ("chat.get_reply_thread", json!({"message_id": sample_message_id})),
            ("chat.get_user_interactions", json!({"first_user_id": sample_user_id, "second_user_id": second_user_id, "limit": 1})),
            ("chat.get_user_profile", json!({"telegram_user_id": sample_user_id})),
            ("chat.resolve_user", json!({"telegram_user_id": sample_user_id})),
            ("chat.search_messages", json!({"query": sample_text, "match_mode": "literal", "limit": 1})),
            ("chat.search_messages_batch", json!({"queries": [sample_text], "match_mode": "literal", "limit_per_query": 1})),
            ("db.aggregate", json!({"table": "telegram_messages", "operation": "count"})),
            ("db.count", json!({"table": "telegram_messages"})),
            ("db.describe_table", json!({"table": "telegram_messages"})),
            ("db.fetch_row", json!({"table": "telegram_messages", "key": {"chat_id": sample_chat_id, "message_id": sample_message_id}, "columns": ["message_id"]})),
            ("db.list_tables", json!({})),
            ("db.read_text", json!({"table": "telegram_messages", "column": "text", "key": {"chat_id": sample_chat_id, "message_id": sample_message_id}, "offset": 0, "limit": 24})),
            ("db.search_text", json!({"table": "telegram_messages", "column": "text", "query": sample_text, "columns": ["message_id"], "limit": 1})),
            ("db.select", json!({"table": "telegram_messages", "columns": ["chat_id", "message_id"], "limit": 1})),
            ("llm.list_generations", json!({})),
            ("memory.list_notes", json!({"limit": 1})),
            ("moderation.list_spammers", json!({})),
            ("notes.list_chat", json!({})),
            ("notes.list_user", json!({"telegram_user_id": sample_user_id})),
            ("search.list_runs", json!({})),
            ("voice.list_transcripts", json!({"limit": 1})),
            ("youtube.get_subtitles", json!({"urls": ["https://youtu.be/abcdefghijk"], "max_chars": 256})),
        ];
        let listed = client.list_tools(None).await?;
        let listed_names = listed
            .tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<BTreeSet<_>>();
        let seed_names = valid_seeds
            .iter()
            .map(|(name, _)| *name)
            .collect::<BTreeSet<_>>();
        ensure!(listed_names == seed_names, "output audit must seed every registered tool exactly once");

        let mut object_outputs = 0usize;
        let mut expected_disabled_errors = 0usize;
        for (tool, arguments) in valid_seeds {
            if matches!(tool, "chat.get_media" | "youtube.get_subtitles") {
                let response = client
                    .call_tool(
                        CallToolRequestParams::new(tool).with_arguments(
                            arguments
                                .as_object()
                                .context("valid seed must be an object")?
                                .clone(),
                        ),
                    )
                    .await;
                ensure!(
                    response.is_err()
                        || response.is_ok_and(|result| result.is_error.unwrap_or(false)),
                    "{tool} must report its intentionally disabled optional service"
                );
                expected_disabled_errors += 1;
            } else {
                let output = raw_mcp_call(&mut client, tool, arguments).await?;
                ensure!(
                    output.is_object(),
                    "{tool} must deserialize to the documented JSON object root"
                );
                let required_keys: &[&str] = match tool {
                    "chat.search_messages" => &[
                        "messages",
                        "total_count",
                        "has_more",
                        "next_offset",
                        "scan_limit_reached",
                    ],
                    "chat.count_messages" => &["count", "unit"],
                    "chat.count_word_occurrences" => {
                        &["count", "matching_messages", "unit"]
                    }
                    "chat.search_messages_batch" => &["results"],
                    "chat.get_recent_messages" => &["messages"],
                    "chat.get_message" => &["found", "message", "rich_message"],
                    "chat.get_message_context" => &["context"],
                    "chat.get_reply_thread" => &["root_message_id", "thread"],
                    "chat.get_user_interactions" => &["interactions"],
                    "chat.get_user_profile" => &["found", "profile"],
                    "chat.resolve_user" => &["users"],
                    "notes.list_chat" | "notes.list_user" => &["notes"],
                    "db.list_tables" => &["tables"],
                    "db.describe_table" => &[
                        "name",
                        "description",
                        "columns",
                        "primary_key",
                        "max_limit",
                    ],
                    "db.select" | "db.search_text" => {
                        &["rows", "next_cursor", "has_more"]
                    }
                    "db.read_text" => &["found", "text", "has_more", "next_offset"],
                    "db.fetch_row" => &["row"],
                    "db.count" => &["count"],
                    "db.aggregate" => &["rows"],
                    "ask.list_runs"
                    | "llm.list_generations"
                    | "memory.list_notes"
                    | "moderation.list_spammers"
                    | "search.list_runs"
                    | "voice.list_transcripts" => &["rows", "next_cursor", "has_more"],
                    _ => bail!("missing output contract for {tool}"),
                };
                let object = output
                    .as_object()
                    .context("client-deserialized output must remain an object")?;
                for key in required_keys {
                    ensure!(object.contains_key(*key), "{tool} output is missing {key}");
                }
                let field_types: OutputFieldTypes<'_> = match tool {
                        "chat.search_messages" => (
                            &["messages"][..],
                            &["total_count"][..],
                            &["has_more", "scan_limit_reached"][..],
                            &[][..],
                            &[],
                        ),
                        "chat.count_messages" => (
                            &[][..],
                            &["count"][..],
                            &[][..],
                            &["unit"][..],
                            &[],
                        ),
                        "chat.count_word_occurrences" => (
                            &[][..],
                            &["count", "matching_messages"][..],
                            &[][..],
                            &["unit"][..],
                            &[],
                        ),
                        "chat.search_messages_batch" => (
                            &["results"][..],
                            &[][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "chat.get_recent_messages" => (
                            &["messages"][..],
                            &[][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "chat.get_message" => (
                            &[][..],
                            &[][..],
                            &["found"][..],
                            &[][..],
                            &[],
                        ),
                        "chat.get_message_context" => (
                            &["context"][..],
                            &[][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "chat.get_reply_thread" => (
                            &["thread"][..],
                            &[][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "chat.get_user_interactions" => (
                            &["interactions"][..],
                            &[][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "chat.get_user_profile" => (
                            &[][..],
                            &[][..],
                            &["found"][..],
                            &[][..],
                            &[],
                        ),
                        "chat.resolve_user" => (
                            &["users"][..],
                            &[][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "notes.list_chat" | "notes.list_user" => (
                            &["notes"][..],
                            &[][..],
                            &["has_more"][..],
                            &[][..],
                            &["next_cursor"][..],
                        ),
                        "db.list_tables" => (
                            &["tables"][..],
                            &[][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "db.describe_table" => (
                            &["columns", "primary_key"][..],
                            &["max_limit"][..],
                            &[][..],
                            &["name", "description"][..],
                            &[],
                        ),
                        "db.select" | "db.search_text" => (
                            &["rows"][..],
                            &[][..],
                            &["has_more"][..],
                            &[][..],
                            &["next_cursor"][..],
                        ),
                        "db.read_text" => (
                            &[][..],
                            &[][..],
                            &["found", "has_more"][..],
                            &["text"][..],
                            &[],
                        ),
                        "db.fetch_row" => (
                            &[][..],
                            &[][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "db.count" => (
                            &[][..],
                            &["count"][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "db.aggregate" => (
                            &["rows"][..],
                            &[][..],
                            &[][..],
                            &[][..],
                            &[],
                        ),
                        "ask.list_runs"
                        | "llm.list_generations"
                        | "memory.list_notes"
                        | "moderation.list_spammers"
                        | "search.list_runs"
                        | "voice.list_transcripts" => (
                            &["rows"][..],
                            &[][..],
                            &["has_more"][..],
                            &[][..],
                            &["next_cursor"][..],
                        ),
                        _ => bail!("missing field-type contract for {tool}"),
                    };
                let (
                    array_keys,
                    integer_keys,
                    boolean_keys,
                    string_keys,
                    nullable_string_keys,
                ) = field_types;
                for key in array_keys {
                    ensure!(output[*key].is_array(), "{tool}.{key} must be an array");
                }
                for key in integer_keys {
                    ensure!(output[*key].as_i64().is_some(), "{tool}.{key} must be an integer");
                }
                for key in boolean_keys {
                    ensure!(output[*key].is_boolean(), "{tool}.{key} must be a boolean");
                }
                for key in string_keys {
                    ensure!(output[*key].is_string(), "{tool}.{key} must be a string");
                }
                for key in nullable_string_keys {
                    ensure!(
                        output[*key].is_null() || output[*key].is_string(),
                        "{tool}.{key} must be a string or null"
                    );
                }
                if matches!(tool, "db.select" | "db.search_text" | "ask.list_runs" | "llm.list_generations" | "memory.list_notes" | "moderation.list_spammers" | "search.list_runs" | "voice.list_transcripts") {
                    ensure!(
                        output["rows"].as_array().is_some_and(|rows| rows.iter().all(Value::is_object)),
                        "{tool}.rows must contain objects"
                    );
                }
                if tool == "db.fetch_row" {
                    ensure!(
                        output["row"].is_null() || output["row"].is_object(),
                        "db.fetch_row.row must be an object or null"
                    );
                }
                if tool == "chat.search_messages_batch" {
                    ensure!(
                        output["results"].as_array().is_some_and(|results| results.iter().all(|result| {
                            result["query"].is_string()
                                && result["messages"].as_array().is_some_and(|rows| rows.iter().all(Value::is_object))
                                && result["total_count"].as_i64().is_some()
                                && result["has_more"].is_boolean()
                                && (result["next_offset"].is_null() || result["next_offset"].as_i64().is_some())
                                && result["scan_limit_reached"].is_boolean()
                        })),
                        "chat.search_messages_batch result objects must follow their field contract"
                    );
                }
                if tool == "chat.search_messages" {
                    ensure!(output["next_offset"].is_null() || output["next_offset"].as_i64().is_some());
                }
                if tool == "chat.get_reply_thread" {
                    ensure!(output["root_message_id"].is_null() || output["root_message_id"].as_i64().is_some());
                }
                if tool == "db.read_text" {
                    ensure!(output["next_offset"].is_null() || output["next_offset"].as_i64().is_some());
                }
                if matches!(tool, "chat.search_messages" | "chat.get_recent_messages" | "chat.get_message_context" | "chat.get_reply_thread" | "chat.get_user_interactions" | "chat.resolve_user") {
                    let collection = match tool {
                        "chat.search_messages" | "chat.get_recent_messages" => "messages",
                        "chat.get_message_context" => "context",
                        "chat.get_reply_thread" => "thread",
                        "chat.get_user_interactions" => "interactions",
                        "chat.resolve_user" => "users",
                        _ => unreachable!(),
                    };
                    ensure!(
                        output[collection].as_array().is_some_and(|rows| rows.iter().all(Value::is_object)),
                        "{tool}.{collection} must contain objects"
                    );
                }
                if matches!(tool, "chat.search_messages" | "chat.get_recent_messages" | "chat.get_message_context" | "chat.get_reply_thread") {
                    let collection = match tool {
                        "chat.search_messages" | "chat.get_recent_messages" => "messages",
                        "chat.get_message_context" => "context",
                        "chat.get_reply_thread" => "thread",
                        _ => unreachable!(),
                    };
                    for message in output[collection]
                        .as_array()
                        .context("chat message collection must be an array")?
                    {
                        assert_chat_message_json(message)?;
                    }
                }
                if tool == "chat.get_user_interactions" {
                    for interaction in output["interactions"]
                        .as_array()
                        .context("chat interactions must be an array")?
                    {
                        ensure!(interaction["message"].is_object());
                        assert_chat_message_json(&interaction["message"])?;
                        if !interaction["replied_to"].is_null() {
                            assert_chat_message_json(&interaction["replied_to"])?;
                        }
                    }
                }
                if tool == "chat.search_messages_batch" {
                    for message in output["results"][0]["messages"]
                        .as_array()
                        .context("batch result messages must be an array")?
                    {
                        assert_chat_message_json(message)?;
                    }
                }
                if tool == "chat.get_message" {
                    ensure!(output["message"]["message_id"] == sample_message_id);
                    assert_chat_message_json(&output["message"])?;
                    ensure!(
                        output["message"]["text"]
                            .as_str()
                            .is_some_and(|text| !text.is_empty()),
                        "official MCP client must preserve a public text payload as a string"
                    );
                }
                if tool == "chat.get_user_profile" {
                    ensure!(output["profile"].is_object());
                    ensure!(output["profile"]["telegram_user_id"].as_i64().is_some());
                }
                if tool == "chat.resolve_user" {
                    for user in output["users"]
                        .as_array()
                        .context("resolved users must be an array")?
                    {
                        ensure!(user["telegram_user_id"].as_i64().is_some());
                        ensure!(user["username"].is_null() || user["username"].is_string());
                        ensure!(user["display_name"].is_string());
                        ensure!(user["author_url"].is_null() || user["author_url"].is_string());
                        ensure!(user["message_count"].as_i64().is_some());
                        ensure!(user["match"].is_string());
                        ensure!(user["recommended"].is_boolean());
                    }
                }
                if matches!(tool, "notes.list_chat" | "notes.list_user") {
                    for note in output["notes"].as_array().context("notes must be an array")? {
                        ensure!(note["id"].as_i64().is_some());
                        ensure!(note["note"].is_string());
                        ensure!(note["created_by_user_id"].as_i64().is_some());
                        ensure!(note["created_at"].is_string());
                    }
                }
                object_outputs += 1;
            }
        }
        ensure!(object_outputs == 27 && expected_disabled_errors == 2);
        client.close().await?;
        pool.close().await;
        Ok(())
    })
    .await
}

fn assert_chat_message_json(message: &Value) -> Result<()> {
    ensure!(message.is_object(), "chat message item must be an object");
    ensure!(message["message_id"].as_i64().is_some());
    ensure!(message["user_id"].is_null() || message["user_id"].as_i64().is_some());
    ensure!(message["via_bot_id"].is_null() || message["via_bot_id"].as_i64().is_some());
    ensure!(message["author_name"].is_string());
    ensure!(message["author"].is_string());
    ensure!(message["author_url"].is_null() || message["author_url"].is_string());
    ensure!(message["is_forwarded"].is_boolean());
    ensure!(message["forwarded_from"].is_null() || message["forwarded_from"].is_string());
    ensure!(message["text"].is_string());
    ensure!(message["media"].is_object());
    for kind in [
        "photo",
        "video",
        "document",
        "audio",
        "voice",
        "sticker",
        "animation",
        "video_note",
        "live_photo",
    ] {
        ensure!(
            message["media"][kind].is_boolean(),
            "media.{kind} must be boolean"
        );
    }
    ensure!(message["transcription"].is_null() || message["transcription"].is_string());
    ensure!(
        message["reply_to_message_id"].is_null()
            || message["reply_to_message_id"].as_i64().is_some()
    );
    ensure!(message["created_at"].is_string());
    ensure!(message["relevance"].as_i64().is_some());
    ensure!(message["source_id"].is_string());
    ensure!(message["message_url"].is_null() || message["message_url"].is_string());
    Ok(())
}

fn safe_telegram_entity_projection(raw_json: &Value, field: &str) -> Vec<Value> {
    if raw_json.get("rich_message").is_some_and(Value::is_object) {
        return Vec::new();
    }
    let Some(entities) = raw_json.get(field).and_then(Value::as_array) else {
        return Vec::new();
    };
    entities
        .iter()
        .filter_map(|entity| {
            let entity_type = entity.get("type").and_then(Value::as_str)?;
            let mut value = serde_json::Map::new();
            value.insert("type".into(), json!(entity_type));
            if let Some(offset) = entity.get("offset") {
                value.insert("offset".into(), offset.clone());
            }
            if let Some(length) = entity.get("length") {
                value.insert("length".into(), length.clone());
            }
            if entity_type == "custom_emoji"
                && let Some(custom_emoji_id) = entity.get("custom_emoji_id")
            {
                value.insert("custom_emoji_id".into(), custom_emoji_id.clone());
            }
            Some(Value::Object(value))
        })
        .collect()
}

fn safe_poll_entity_projection(raw_json: Option<&Value>) -> Vec<Value> {
    raw_json
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entity| entity["type"] == "custom_emoji")
        .filter_map(|entity| {
            let mut safe = serde_json::Map::new();
            safe.insert("type".into(), json!("custom_emoji"));
            for field in ["offset", "length", "custom_emoji_id"] {
                if let Some(value) = entity.get(field) {
                    safe.insert(field.into(), value.clone());
                }
            }
            safe.contains_key("custom_emoji_id")
                .then_some(Value::Object(safe))
        })
        .collect()
}

fn safe_poll_media_attachment_count(media: Option<&Value>) -> usize {
    let Some(media) = media else {
        return 0;
    };
    if media.get("live_photo").is_some_and(Value::is_object) {
        return 1 + usize::from(
            media["live_photo"]["photo"]
                .as_array()
                .is_some_and(|photos| !photos.is_empty()),
        );
    }
    usize::from(
        media
            .get("photo")
            .and_then(Value::as_array)
            .is_some_and(|photos| !photos.is_empty())
            || ["animation", "audio", "document", "sticker", "video"]
                .iter()
                .any(|kind| media.get(kind).is_some_and(Value::is_object)),
    )
}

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

fn generated_invalid_filter_value(pg_type: &str) -> Option<Value> {
    match pg_type {
        "bigint" | "integer" | "smallint" | "double precision" => {
            Some(json!({"generated_invalid_scalar": true}))
        }
        "boolean" => Some(json!("generated-invalid-boolean")),
        "text" => Some(json!({"generated_invalid_text": true})),
        "timestamp with time zone" => Some(json!({"generated_invalid_timestamp": true})),
        "integer[]" | "text[]" => Some(json!({"generated_invalid_array": true})),
        "jsonb" => None,
        _ => None,
    }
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
        let expected_service_variants = include_str!("../docs/MCP_TELEGRAM_CONTENT_INVENTORY.csv")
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

fn to_upper_camel(snake: &str) -> String {
    snake
        .split('_')
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect::<String>()
            })
        })
        .collect()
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

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_schema_generated_invalid_filter_values_are_rejected() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("schema-generated invalid MCP filters", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;
        let catalog = raw_mcp_call(&mut client, "db.list_tables", json!({})).await?;
        let tables = catalog["tables"]
            .as_array()
            .context("db.list_tables must return table metadata")?;
        let mut cases = 0usize;
        let mut covered_types = BTreeSet::new();
        let mut generated_filters = Vec::new();
        for table in tables {
            let table_name = table["name"]
                .as_str()
                .context("public table name must be a string")?;
            let description = raw_mcp_call(
                &mut client,
                "db.describe_table",
                json!({"table": table_name}),
            )
            .await?;
            let columns = description["columns"]
                .as_array()
                .context("db.describe_table must return columns")?;
            let mut table_types = BTreeSet::new();
            for column in columns {
                let column_name = column["name"]
                    .as_str()
                    .context("described column name must be a string")?;
                let pg_type = column["type"]
                    .as_str()
                    .context("described PostgreSQL type must be a string")?;
                let Some(invalid_value) = generated_invalid_filter_value(pg_type) else {
                    continue;
                };
                if table_types.insert(pg_type.to_owned()) {
                    generated_filters.push((
                        table_name.to_owned(),
                        column_name.to_owned(),
                        pg_type.to_owned(),
                        invalid_value,
                    ));
                }
            }
        }
        for (table_name, column_name, pg_type, invalid_value) in generated_filters {
            let response = client
                .call_tool(
                    CallToolRequestParams::new("db.select").with_arguments(
                        json!({
                            "table": table_name,
                            "columns": [column_name],
                            "filters": [{"column": column_name, "op": "eq", "value": invalid_value}],
                            "limit": 1,
                        })
                        .as_object()
                        .context("generated invalid filter arguments must be an object")?
                        .clone(),
                    ),
                )
                .await;
            ensure!(
                response.is_err()
                    || response.is_ok_and(|result| result.is_error.unwrap_or(false)),
                "db.select accepted generated invalid value for {table_name}.{column_name} ({pg_type})"
            );
            cases += 1;
            covered_types.insert(pg_type);
        }
        ensure!(cases >= 15, "generated invalid filter corpus only covered {cases} views");
        ensure!(
            covered_types.len() >= 7,
            "generated invalid filter corpus covered too few public types: {covered_types:?}"
        );
        println!(
            "schema-generated invalid MCP filters: cases={cases}, pg_types={covered_types:?}"
        );
        client.close().await?;
        Ok(())
    })
    .await
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn disposable_semantic_list_endpoints_cap_dense_results_at_100() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_timeout("dense semantic-list output boundaries", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to a disposable local database")?;
        let chat_id = -1001932061163_i64;
        let user_id = unique_user_id();
        let discussion_message_id = unique_public_fixture_message_id();
        let source_message_id = unique_public_fixture_message_id();
        let llm_discussion_message_ids = (0..101)
            .map(|_| unique_public_fixture_message_id())
            .collect::<Vec<_>>();
        let llm_source_message_ids = (0..101)
            .map(|_| unique_public_fixture_message_id())
            .collect::<Vec<_>>();
        let all_discussion_message_ids = std::iter::once(discussion_message_id)
            .chain(llm_discussion_message_ids.iter().copied())
            .collect::<Vec<_>>();
        let command_message_ids = (0..101)
            .map(|_| unique_public_fixture_message_id())
            .collect::<Vec<_>>();
        ensure!(command_message_ids.iter().collect::<BTreeSet<_>>().len() == 101);
        let moderation_user_ids = (0..101)
            .map(|_| unique_user_id())
            .collect::<Vec<_>>();
        ensure!(moderation_user_ids.iter().collect::<BTreeSet<_>>().len() == 101);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let scenario = async {
            let parent_job_id: i64 = query_scalar(
                "insert into post_comment_jobs (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id, cleaned_post_text) values ($1, $2, $3, $4, 'dense MCP list fixture') returning id",
            )
            .bind(chat_id)
            .bind(discussion_message_id)
            .bind(-1001575496091_i64)
            .bind(source_message_id)
            .fetch_one(&pool)
            .await?;

            let parent_jobs: u64 = query(
                "insert into post_comment_jobs (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id, cleaned_post_text) select $1, discussion_message_id, $2, source_message_id, 'dense MCP LLM list fixture' from unnest($3::int[], $4::int[]) as ids(discussion_message_id, source_message_id)",
            )
            .bind(chat_id)
            .bind(-1001575496091_i64)
            .bind(&llm_discussion_message_ids)
            .bind(&llm_source_message_ids)
            .execute(&pool)
            .await?
            .rows_affected();
            ensure!(parent_jobs == 101);
            let llm_parent_job_ids: Vec<i64> = query_scalar(
                "select id from post_comment_jobs where discussion_chat_id = $1 and discussion_message_id = any($2)",
            )
            .bind(chat_id)
            .bind(&llm_discussion_message_ids)
            .fetch_all(&pool)
            .await?;
            ensure!(llm_parent_job_ids.len() == 101);

            let inserted_ask: u64 = query(
                "insert into ask_runs (chat_id, command_message_id, requester_user_id, question, status, created_at) select $1, command_message_id, $3, 'dense list fixture', 'completed', to_timestamp(4102444800 + ordinality) from unnest($2::int[]) with ordinality as ids(command_message_id, ordinality)",
            )
            .bind(chat_id)
            .bind(&command_message_ids)
            .bind(user_id)
            .execute(&pool)
            .await?
            .rows_affected();
            ensure!(inserted_ask == 101);

            let inserted_llm: u64 = query(
                "insert into llm_generations (post_comment_job_id, provider, model, prompt, created_at) select post_comment_job_id, 'audit', 'dense-list', 'fixture prompt', to_timestamp(4102444800 + ordinality) from unnest($1::bigint[]) with ordinality as jobs(post_comment_job_id, ordinality)",
            )
            .bind(&llm_parent_job_ids)
            .execute(&pool)
            .await?
            .rows_affected();
            ensure!(inserted_llm == 101);

            let inserted_search: u64 = query(
                "insert into search_runs (post_comment_job_id, status, created_at) select $1, 'completed', to_timestamp(4102444800 + n) from generate_series(1, 101) n",
            )
            .bind(parent_job_id)
            .execute(&pool)
            .await?
            .rows_affected();
            ensure!(inserted_search == 101);

            let inserted_moderation: u64 = query(
                "insert into telegram_chat_users (chat_id, telegram_user_id, is_spammer, spam_score, spam_message_count, created_at, updated_at) select $1, telegram_user_id, true, (1000000000 + ordinality)::int, ordinality - 1, now(), now() from unnest($2::bigint[]) with ordinality as users(telegram_user_id, ordinality)",
            )
            .bind(chat_id)
            .bind(&moderation_user_ids)
            .execute(&pool)
            .await?
            .rows_affected();
            ensure!(inserted_moderation == 101);

            let expected_ask: Vec<i64> = query_scalar(
                "select id from mcp_public.ask_runs where chat_id = $1 order by created_at desc limit 101",
            )
            .bind(chat_id)
            .fetch_all(&pool)
            .await?;
            let expected_llm: Vec<i64> = query_scalar(
                "select id from mcp_public.llm_generations order by created_at desc limit 101",
            )
            .fetch_all(&pool)
            .await?;
            let expected_search: Vec<i64> = query_scalar(
                "select id from mcp_public.search_runs order by created_at desc limit 101",
            )
            .fetch_all(&pool)
            .await?;
            let expected_moderation: Vec<i64> = query_scalar(
                "select telegram_user_id from mcp_public.telegram_chat_users where chat_id = $1 and is_spammer order by spam_score desc limit 101",
            )
            .bind(chat_id)
            .fetch_all(&pool)
            .await?;
            ensure!(expected_ask.len() == 101 && expected_llm.len() == 101);
            ensure!(expected_search.len() == 101 && expected_moderation.len() == 101);

            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", "nedonews")
                .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
                .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
            let mut client = ().serve(TokioChildProcess::new(command)?).await?;
            for (tool, expected, key) in [
                ("ask.list_runs", expected_ask, "id"),
                ("llm.list_generations", expected_llm, "id"),
                ("search.list_runs", expected_search, "id"),
                (
                    "moderation.list_spammers",
                    expected_moderation,
                    "telegram_user_id",
                ),
            ] {
                let output = raw_mcp_call(&mut client, tool, json!({})).await?;
                let rows = output["rows"].as_array().context("list tool must return rows")?;
                ensure!(rows.len() == 100, "{tool} must return the exact 100-row cap");
                ensure!(output["has_more"] == true, "{tool} must signal the 101st row");
                let returned = rows
                    .iter()
                    .map(|row| {
                        row[key]
                            .as_i64()
                            .context("list result primary key must be an integer")
                    })
                    .collect::<Result<Vec<_>>>()?;
                ensure!(returned == expected[..100], "{tool} must preserve SQL oracle ordering");
            }
            client.close().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let cleanup_ask = query(
            "delete from ask_runs where chat_id = $1 and command_message_id = any($2)",
        )
        .bind(chat_id)
        .bind(&command_message_ids)
        .execute(&pool)
        .await;
        let cleanup_moderation = query(
            "delete from telegram_chat_users where chat_id = $1 and telegram_user_id = any($2)",
        )
        .bind(chat_id)
        .bind(&moderation_user_ids)
        .execute(&pool)
        .await;
        let cleanup_parent = query(
            "delete from post_comment_jobs where discussion_chat_id = $1 and discussion_message_id = any($2)",
        )
        .bind(chat_id)
        .bind(&all_discussion_message_ids)
        .execute(&pool)
        .await;
        let cleanup_ask = cleanup_ask?;
        let cleanup_moderation = cleanup_moderation?;
        let cleanup_parent = cleanup_parent?;
        pool.close().await;
        ensure!(cleanup_ask.rows_affected() == 101, "ask cleanup count unexpected; scenario={scenario:?}");
        ensure!(cleanup_moderation.rows_affected() == 101, "moderation cleanup count unexpected; scenario={scenario:?}");
        ensure!(cleanup_parent.rows_affected() == 102, "parent cleanup count unexpected; scenario={scenario:?}");
        scenario
    })
    .await
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn disposable_memory_list_caps_dense_results_at_200() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_timeout("dense MCP memory-list output boundary", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to a disposable local database")?;
        let chat_id = -1001932061163_i64;
        let discussion_ids = (0..201)
            .map(|_| unique_public_fixture_message_id())
            .collect::<Vec<_>>();
        let source_ids = (0..201)
            .map(|_| unique_public_fixture_message_id())
            .collect::<Vec<_>>();
        ensure!(discussion_ids.iter().collect::<BTreeSet<_>>().len() == 201);
        ensure!(source_ids.iter().collect::<BTreeSet<_>>().len() == 201);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let scenario = async {
            let parent_count: u64 = query(
                "insert into post_comment_jobs (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id, cleaned_post_text) select $1, discussion_message_id, $2, source_message_id, 'dense MCP memory fixture' from unnest($3::int[], $4::int[]) as ids(discussion_message_id, source_message_id)",
            )
            .bind(chat_id)
            .bind(-1001575496091_i64)
            .bind(&discussion_ids)
            .bind(&source_ids)
            .execute(&pool)
            .await?
            .rows_affected();
            ensure!(parent_count == 201);
            let parent_ids: Vec<i64> = query_scalar(
                "select id from post_comment_jobs where discussion_chat_id = $1 and discussion_message_id = any($2)",
            )
            .bind(chat_id)
            .bind(&discussion_ids)
            .fetch_all(&pool)
            .await?;
            ensure!(parent_ids.len() == 201);

            let history_count: u64 = query(
                "insert into post_history_entries (post_comment_job_id, source_channel_id, source_message_id, post_text, bot_comment, summary, embedding, status, created_at) select post_comment_job_id, $2, source_message_id, 'fixture source post', 'fixture bot comment', 'dense memory summary', array_fill(0::real, ARRAY[312])::vector(312), 'ready', to_timestamp(4102444800 + ordinality) from unnest($1::bigint[], $3::int[]) with ordinality as entries(post_comment_job_id, source_message_id, ordinality)",
            )
            .bind(&parent_ids)
            .bind(-1001575496091_i64)
            .bind(&source_ids)
            .execute(&pool)
            .await?
            .rows_affected();
            ensure!(history_count == 201);

            let expected_ids: Vec<i64> = query_scalar(
                "select id from mcp_public.post_history_entries order by created_at desc limit 201",
            )
            .fetch_all(&pool)
            .await?;
            ensure!(expected_ids.len() == 201);
            ensure!(expected_ids.iter().copied().collect::<BTreeSet<_>>().len() == 201);

            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", "nedonews")
                .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
                .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
            let mut client = ().serve(TokioChildProcess::new(command)?).await?;
            let output = raw_mcp_call(
                &mut client,
                "memory.list_notes",
                json!({"limit": 200}),
            )
            .await?;
            let rows = output["rows"].as_array().context("memory list must return rows")?;
            ensure!(rows.len() == 200, "memory list must return the exact 200-row limit");
            ensure!(output["has_more"] == true, "memory list must signal the 201st row");
            let returned_ids = rows
                .iter()
                .map(|row| row["id"].as_i64().context("memory row id must be an integer"))
                .collect::<Result<Vec<_>>>()?;
            ensure!(returned_ids == expected_ids[..200]);
            client.close().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let cleanup = query(
            "delete from post_comment_jobs where discussion_chat_id = $1 and discussion_message_id = any($2)",
        )
        .bind(chat_id)
        .bind(&discussion_ids)
        .execute(&pool)
        .await;
        let cleanup = cleanup?;
        let remaining_history: i64 = query_scalar(
            "select count(*) from post_history_entries where source_channel_id = $1 and source_message_id = any($2)",
        )
        .bind(-1001575496091_i64)
        .bind(&source_ids)
        .fetch_one(&pool)
        .await?;
        pool.close().await;
        ensure!(cleanup.rows_affected() == 201);
        ensure!(remaining_history == 0, "all dense memory rows must cascade-delete with their parent jobs");
        scenario
    })
    .await
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn disposable_voice_list_caps_dense_results_at_200() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_timeout("dense MCP transcript-list output boundary", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to a disposable local database")?;
        let chat_id = -1001932061163_i64;
        let user_id = unique_user_id();
        let message_ids = (0..201)
            .map(|_| unique_public_fixture_message_id())
            .collect::<Vec<_>>();
        ensure!(message_ids.iter().collect::<BTreeSet<_>>().len() == 201);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let scenario = async {
            let messages: u64 = query(
                "insert into telegram_messages (chat_id, message_id, user_id, text, created_at) select $1, message_id, $2, 'dense transcript source', to_timestamp(4102444800 + ordinality) from unnest($3::int[]) with ordinality as source(message_id, ordinality)",
            )
            .bind(chat_id)
            .bind(user_id)
            .bind(&message_ids)
            .execute(&pool)
            .await?
            .rows_affected();
            ensure!(messages == 201);
            let transcripts: u64 = query(
                "insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, raw_transcript, cleaned_text, created_at) select $1, message_id, $2, 'dense-transcript-file', 'voice', 'sent', 'dense transcript fixture', 'dense transcript fixture', to_timestamp(4102444800 + ordinality) from unnest($3::int[]) with ordinality as source(message_id, ordinality)",
            )
            .bind(chat_id)
            .bind(user_id)
            .bind(&message_ids)
            .execute(&pool)
            .await?
            .rows_affected();
            ensure!(transcripts == 201);

            let expected_ids: Vec<i64> = query_scalar(
                "select id from mcp_public.voice_transcription_jobs where chat_id = $1 and user_id = $2 order by created_at desc limit 201",
            )
            .bind(chat_id)
            .bind(user_id)
            .fetch_all(&pool)
            .await?;
            ensure!(expected_ids.len() == 201);
            ensure!(expected_ids.iter().copied().collect::<BTreeSet<_>>().len() == 201);

            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", "nedonews")
                .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
                .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
            let mut client = ().serve(TokioChildProcess::new(command)?).await?;
            let output = raw_mcp_call(
                &mut client,
                "voice.list_transcripts",
                json!({"limit": 200}),
            )
            .await?;
            let rows = output["rows"].as_array().context("transcript list must return rows")?;
            ensure!(rows.len() == 200, "transcript list must return the exact 200-row limit");
            ensure!(output["has_more"] == true, "transcript list must signal the 201st row");
            let returned_ids = rows
                .iter()
                .map(|row| row["id"].as_i64().context("transcript row id must be an integer"))
                .collect::<Result<Vec<_>>>()?;
            ensure!(returned_ids == expected_ids[..200]);
            client.close().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let cleanup_jobs = query(
            "delete from voice_transcription_jobs where chat_id = $1 and message_id = any($2)",
        )
        .bind(chat_id)
        .bind(&message_ids)
        .execute(&pool)
        .await;
        let cleanup_messages = query(
            "delete from telegram_messages where chat_id = $1 and message_id = any($2)",
        )
        .bind(chat_id)
        .bind(&message_ids)
        .execute(&pool)
        .await;
        let cleanup_jobs = cleanup_jobs?;
        let cleanup_messages = cleanup_messages?;
        pool.close().await;
        ensure!(cleanup_jobs.rows_affected() == 201);
        ensure!(cleanup_messages.rows_affected() == 201);
        scenario
    })
    .await
}

#[ignore = "requires a migrated disposable PostgreSQL database"]
#[tokio::test]
async fn disposable_mcp_aggregate_caps_dense_group_results_at_500() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_timeout("dense MCP aggregate output boundary", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to a disposable local database")?;
        let chat_id = -1001932061163_i64;
        let user_id = unique_user_id();
        let message_ids = (0..501)
            .map(|_| unique_public_fixture_message_id())
            .collect::<Vec<_>>();
        let expected_ids = message_ids.iter().copied().collect::<BTreeSet<_>>();
        ensure!(expected_ids.len() == 501, "fixture IDs must be unique");
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let scenario = async {
            let inserted = query(
                "insert into telegram_messages (chat_id, message_id, user_id) select $1, unnest($2::int[]), $3",
            )
            .bind(chat_id)
            .bind(&message_ids)
            .bind(user_id)
            .execute(&pool)
            .await?;
            ensure!(inserted.rows_affected() == 501);

            let oracle_ids = query_scalar::<_, i32>(
                "select message_id from mcp_public.telegram_messages where chat_id = $1 and user_id = $2 order by message_id",
            )
            .bind(chat_id)
            .bind(user_id)
            .fetch_all(&pool)
            .await?;
            ensure!(oracle_ids.len() == 501);
            ensure!(oracle_ids.iter().copied().collect::<BTreeSet<_>>() == expected_ids);

            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", "nedonews")
                .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
                .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
            let mut client = ().serve(TokioChildProcess::new(command)?).await?;
            let result = raw_mcp_call(
                &mut client,
                "db.aggregate",
                json!({
                    "table": "telegram_messages",
                    "operation": "count",
                    "group_by": ["message_id"],
                    "filters": [{"column":"user_id","op":"eq","value":user_id}]
                }),
            )
            .await?;
            let rows = result["rows"].as_array().context("db.aggregate must return rows")?;
            ensure!(rows.len() == 500, "dense aggregate must cap output at exactly 500 rows");
            let returned_ids = rows
                .iter()
                .map(|row| {
                    row["message_id"]
                        .as_i64()
                        .and_then(|value| i32::try_from(value).ok())
                        .context("aggregate group must contain an integer message_id")
                })
                .collect::<Result<Vec<_>>>()?;
            ensure!(returned_ids.windows(2).all(|pair| pair[0] < pair[1]));
            ensure!(returned_ids.iter().all(|id| expected_ids.contains(id)));
            ensure!(returned_ids == oracle_ids[..500]);
            ensure!(rows.iter().all(|row| row["value"] == json!(1)));
            client.close().await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let cleanup = query(
            "delete from telegram_messages where chat_id = $1 and message_id = any($2)",
        )
        .bind(chat_id)
        .bind(&message_ids)
        .execute(&pool)
        .await;
        let cleanup = cleanup?;
        pool.close().await;
        ensure!(cleanup.rows_affected() == 501, "all dense aggregate fixtures must be removed");
        scenario
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_all_canonical_messages_deserialize_and_roundtrip() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("all canonical snapshot messages typed round-trip", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let expected_count: i64 = sqlx::query_scalar(
            "select count(*) from public.telegram_messages where jsonb_typeof(raw_json->'date') = 'number'",
        )
        .fetch_one(&pool)
        .await?;
        const BATCH_SIZE: i64 = 2_000;
        let mut cursor: Option<(i64, i32)> = None;
        let mut total = 0usize;
        let mut message_kinds = BTreeMap::<String, usize>::new();
        let mut media_kinds = BTreeMap::<String, usize>::new();

        loop {
            let rows = if let Some((chat_id, message_id)) = cursor {
                sqlx::query_as::<_, (i64, i32, sqlx::types::Json<Value>)>(
                    "select chat_id, message_id, raw_json from public.telegram_messages where (chat_id, message_id) > ($1, $2) and jsonb_typeof(raw_json->'date') = 'number' order by chat_id, message_id limit $3",
                )
                .bind(chat_id)
                .bind(message_id)
                .bind(BATCH_SIZE)
                .fetch_all(&pool)
                .await?
            } else {
                sqlx::query_as::<_, (i64, i32, sqlx::types::Json<Value>)>(
                    "select chat_id, message_id, raw_json from public.telegram_messages where jsonb_typeof(raw_json->'date') = 'number' order by chat_id, message_id limit $1",
                )
                .bind(BATCH_SIZE)
                .fetch_all(&pool)
                .await?
            };
            if rows.is_empty() {
                break;
            }
            cursor = rows
                .last()
                .map(|(chat_id, message_id, _)| (*chat_id, *message_id));

            for (_, _, raw_json) in rows {
                let original = tg_ai_bot_teloxide::telegram::entities::deserialize_stored_message(
                    raw_json.0,
                )
                .context("canonical Bot API-shaped snapshot row failed typed deserialization")?;
                let message_kind = format!("{:?}", original.kind)
                    .split(['(', ' ', '{'])
                    .next()
                    .context("typed message kind must have a debug name")?
                    .to_owned();
                *message_kinds.entry(message_kind).or_default() += 1;
                if let MessageKind::Common(common) = &original.kind {
                    let media_kind = format!("{:?}", common.media_kind)
                        .split(['(', ' ', '{'])
                        .next()
                        .context("typed media kind must have a debug name")?
                        .to_owned();
                    *media_kinds.entry(media_kind).or_default() += 1;
                }
                let canonical = tg_ai_bot_teloxide::telegram::entities::serialize_stored_message(
                    &original,
                )?;
                let restored = tg_ai_bot_teloxide::telegram::entities::deserialize_stored_message(
                    canonical,
                )?;
                ensure!(
                    restored == original,
                    "typed Telegram snapshot message changed on round-trip"
                );
                total += 1;
            }
        }
        ensure!(total > 0, "snapshot contains no canonical Bot API-shaped messages");
        ensure!(
            i64::try_from(total)? == expected_count,
            "keyset scan must deserialize every canonical Bot API-shaped snapshot row"
        );
        eprintln!(
            "read-only canonical Telegram snapshot round-trip: {total} messages; MessageKind counts: {message_kinds:?}; MediaKind counts: {media_kinds:?}"
        );
        pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_identity_observation_keys_match_mcp() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    let database_url = std::env::var("TEST_DATABASE_URL")
        .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
    command
        .env_clear()
        .env("ASK_DATABASE_URL", &database_url)
        .env("MCP_MANIFEST", manifest_path())
        .env("MCP_INSTANCE_ID", "nedonews")
        .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
        .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
    let transport = TokioChildProcess::new(command)?;
    let mut client = ().serve(transport).await?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await?;
    let table = "telegram_profile_identity_observations";
    let description =
        raw_mcp_call(&mut client, "db.describe_table", json!({"table": table})).await?;
    let primary_key = description["primary_key"]
        .as_array()
        .context("identity observations must expose a primary key")?
        .iter()
        .map(|column| {
            column
                .as_str()
                .map(str::to_owned)
                .context("primary key column must be a string")
        })
        .collect::<Result<Vec<_>>>()?;
    let quoted_key = primary_key
        .iter()
        .map(|column| quote_test_identifier(column))
        .collect::<Result<Vec<_>>>()?;
    let sql = format!(
        "select jsonb_build_array({}) from mcp_public.{} order by {}",
        quoted_key.join(", "),
        quote_test_identifier(table)?,
        quoted_key.join(", ")
    );
    let expected = sqlx::query_scalar::<_, Value>(sqlx::AssertSqlSafe(sql))
        .fetch_all(&pool)
        .await?;
    let mut actual = Vec::with_capacity(expected.len());
    let mut cursor = None;
    loop {
        let mut arguments = json!({
            "table": table,
            "columns": primary_key,
            "order_by": primary_key.iter().map(|column| json!({"column": column, "direction": "asc"})).collect::<Vec<_>>(),
            "limit": 200,
        });
        if let Some(cursor) = cursor.take() {
            arguments["cursor"] = Value::String(cursor);
        }
        let page = raw_mcp_call(&mut client, "db.select", arguments).await?;
        for row in page["rows"]
            .as_array()
            .context("select rows must be an array")?
        {
            actual.push(Value::Array(
                primary_key
                    .iter()
                    .map(|column| {
                        row.get(column)
                            .cloned()
                            .with_context(|| format!("missing reviewed key column {column}"))
                    })
                    .collect::<Result<Vec<_>>>()?,
            ));
        }
        if !page["has_more"]
            .as_bool()
            .context("has_more must be a boolean")?
        {
            break;
        }
        cursor = Some(
            page["next_cursor"]
                .as_str()
                .context("non-final page must have a cursor")?
                .to_owned(),
        );
    }
    ensure!(
        actual == expected,
        "identity PK mismatch: rows={}, same_set={}, column_match_counts={:?}, first_types_expected={:?}, first_types_actual={:?}",
        expected.len(),
        sorted_key_set(&expected) == sorted_key_set(&actual),
        key_column_match_counts(&expected, &actual),
        expected.first().map(json_key_types),
        actual.first().map(json_key_types),
    );
    client.close().await?;
    pool.close().await;
    Ok(())
}

async fn raw_mcp_call(
    client: &mut rmcp::service::RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    arguments: Value,
) -> Result<Value> {
    let arguments = arguments
        .as_object()
        .context("MCP tool arguments must be an object")?
        .clone();
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments))
        .await?;
    ensure!(
        !result.is_error.unwrap_or(false),
        "{tool} returned an MCP error"
    );
    let text = result
        .content
        .first()
        .and_then(|content| content.as_text())
        .context("MCP tool result must contain a JSON text block")?;
    Ok(serde_json::from_str(&text.text)?)
}

async fn assert_raw_tool_scope_rejects_without_echo(
    client: &mut rmcp::service::RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    arguments: Value,
    secret: &str,
) -> Result<()> {
    let arguments = arguments
        .as_object()
        .context("scope-rejection arguments must be an object")?
        .clone();
    let response = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments))
        .await;
    match response {
        Err(error) => {
            let message = error.to_string();
            ensure!(
                message.contains("outside the configured instance scope"),
                "{tool} rejected the scope request with an unexpected error"
            );
            ensure!(
                !message.contains(secret),
                "{tool} scope error must not echo a forbidden value"
            );
        }
        Ok(result) => {
            ensure!(
                result.is_error == Some(true),
                "{tool} unexpectedly returned data for a forbidden scope"
            );
            let detail = result
                .content
                .iter()
                .filter_map(|block| block.as_text().map(|text| text.text.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            ensure!(
                detail.contains("outside the configured instance scope"),
                "{tool} returned an unexpected error for a forbidden scope"
            );
            ensure!(
                !detail.contains(secret),
                "{tool} error must not echo a forbidden value"
            );
        }
    }
    Ok(())
}

fn quote_test_identifier(value: &str) -> Result<String> {
    ensure!(
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte == b'_' || byte.is_ascii_alphanumeric()),
        "test SQL identifier must be a simple reviewed identifier"
    );
    Ok(format!("\"{value}\""))
}

async fn sql_oracle_public_rows(
    pool: &sqlx::PgPool,
    table: &str,
    primary_key: &[String],
    columns: &[String],
    column_types: &BTreeMap<String, String>,
    first_key: &[Value],
    last_key: &[Value],
) -> Result<Vec<Value>> {
    if first_key.len() != primary_key.len() || last_key.len() != primary_key.len() {
        anyhow::bail!("{table} SQL oracle key range has the wrong arity");
    }
    if primary_key.is_empty() {
        return Ok(Vec::new());
    }
    let mut projections = Vec::with_capacity(columns.len() * 2);
    for column in columns {
        let identifier = quote_test_identifier(column)?;
        let marker = quote_test_identifier(&format!("__mcp_truncated__{column}"))?;
        let pg_type = column_types
            .get(column)
            .with_context(|| format!("{table}.{column} missing from reviewed type map"))?;
        let (expression, truncated) = match pg_type.as_str() {
            "text" => (
                format!(
                    "case when char_length(source.{identifier}) > 8192 then left(source.{identifier}, 8191) || '…' else source.{identifier} end"
                ),
                format!("char_length(source.{identifier}) > 8192"),
            ),
            "jsonb" => (
                format!(
                    "case when octet_length(source.{identifier}::text) > 4096 then jsonb_build_object('_truncated', true) else source.{identifier} end"
                ),
                format!("octet_length(source.{identifier}::text) > 4096"),
            ),
            "text[]" => (
                format!(
                    "case when source.{identifier} is null then null else array(select case when char_length(item) > 256 then left(item, 255) || '…' else item end from unnest(source.{identifier}) as item limit 16) end"
                ),
                format!(
                    "cardinality(source.{identifier}) > 16 or exists (select 1 from unnest(source.{identifier}) as item where char_length(item) > 256)"
                ),
            ),
            "integer[]" => (
                format!(
                    "case when cardinality(source.{identifier}) > 128 then source.{identifier}[1:128] else source.{identifier} end"
                ),
                format!("cardinality(source.{identifier}) > 128"),
            ),
            _ => {
                projections.push(format!("source.{identifier} as {identifier}"));
                continue;
            }
        };
        projections.push(format!("{expression} as {identifier}"));
        projections.push(format!("{truncated} as {marker}"));
    }
    let order = primary_key
        .iter()
        .map(|column| quote_test_identifier(column).map(|column| format!("source.{column} asc")))
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    let prefix_len = primary_key.len() - 1;
    let mut predicates = primary_key[..prefix_len]
        .iter()
        .zip(first_key)
        .map(|(column, value)| {
            Ok(format!(
                "source.{} = {}",
                quote_test_identifier(column)?,
                sql_oracle_key_literal(value)?
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let last_column = quote_test_identifier(primary_key.last().context("missing primary key")?)?;
    predicates.push(format!(
        "source.{last_column} >= {}",
        sql_oracle_key_literal(first_key.last().context("missing first key value")?)?
    ));
    predicates.push(format!(
        "source.{last_column} <= {}",
        sql_oracle_key_literal(last_key.last().context("missing last key value")?)?
    ));
    let sql = format!(
        "select to_jsonb(projected) from (select {} from mcp_public.{} source where {} order by {order}) projected",
        projections.join(", "),
        quote_test_identifier(table)?,
        predicates.join(" and ")
    );
    let rows = sqlx::query_scalar::<_, sqlx::types::Json<Value>>(sqlx::AssertSqlSafe(sql))
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|row| sanitize_sql_oracle_value(row.0))
        .collect();
    Ok(rows)
}

fn sql_oracle_key_literal(value: &Value) -> Result<String> {
    match value {
        Value::Null => Ok("null".to_owned()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Number(value) => Ok(value.to_string()),
        Value::String(value) => Ok(format!("'{}'", value.replace('\'', "''"))),
        Value::Array(_) | Value::Object(_) => {
            anyhow::bail!("primary-key values must be JSON scalars")
        }
    }
}

fn json_shape_summary(value: &Value) -> String {
    let kind = match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let bytes = serde_json::to_vec(value).map_or(0, |serialized| serialized.len());
    let entries = match value {
        Value::Array(values) => values.len(),
        Value::Object(values) => values.len(),
        _ => 0,
    };
    format!("{kind}:bytes={bytes}:entries={entries}")
}

#[test]
fn serde_json_float_roundtrip_preserves_nested_risk_probabilities() {
    let value: Value = serde_json::from_str(
        r#"[{"reputation_probability":0.123456789012345678901234567890123456789}]"#,
    )
    .unwrap();
    let encoded = serde_json::to_string(&value).unwrap();
    let decoded: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, value);
}

fn differing_json_paths(
    actual: &Value,
    oracle: &Value,
    path: &str,
    output: &mut Vec<String>,
    max_paths: usize,
) {
    if output.len() >= max_paths {
        return;
    }
    match (actual, oracle) {
        (Value::Object(actual), Value::Object(oracle)) => {
            for key in actual.keys().chain(oracle.keys()) {
                if output.len() >= max_paths {
                    break;
                }
                let nested = format!("{path}.{key}");
                match (actual.get(key), oracle.get(key)) {
                    (Some(actual), Some(oracle)) => {
                        differing_json_paths(actual, oracle, &nested, output, max_paths)
                    }
                    _ => output.push(nested),
                }
            }
        }
        (Value::Array(actual), Value::Array(oracle)) => {
            let common = actual.len().min(oracle.len());
            for index in 0..common {
                if output.len() >= max_paths {
                    break;
                }
                differing_json_paths(
                    &actual[index],
                    &oracle[index],
                    &format!("{path}[{index}]"),
                    output,
                    max_paths,
                );
            }
            if actual.len() != oracle.len() && output.len() < max_paths {
                output.push(format!("{path}[length]"));
            }
        }
        _ if actual != oracle => output.push(path.to_owned()),
        _ => {}
    }
}

fn sanitize_sql_oracle_value(value: Value) -> Value {
    match value {
        Value::Array(values) => {
            Value::Array(values.into_iter().map(sanitize_sql_oracle_value).collect())
        }
        Value::Object(values) => {
            let mut sanitized = serde_json::Map::new();
            let mut truncated_fields = Vec::new();
            for (key, value) in values {
                if let Some(field) = key.strip_prefix("__mcp_truncated__") {
                    if value == Value::Bool(true) {
                        truncated_fields.push(Value::String(field.to_owned()));
                    }
                    continue;
                }
                let value = if sql_oracle_sensitive_key(&key) {
                    Value::String("<redacted>".to_owned())
                } else {
                    sanitize_sql_oracle_value(value)
                };
                sanitized.insert(key, value);
            }
            if !truncated_fields.is_empty() {
                sanitized.insert(
                    "_truncated_fields".to_owned(),
                    Value::Array(truncated_fields),
                );
            }
            Value::Object(sanitized)
        }
        other => other,
    }
}

fn sql_oracle_sensitive_key(key: &str) -> bool {
    let normalized = key
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| byte.to_ascii_lowercase())
        .collect::<Vec<_>>();
    if [
        "token",
        "bottoken",
        "accesstoken",
        "refreshtoken",
        "apikey",
        "secret",
        "password",
        "authorization",
        "cookie",
        "databaseurl",
        "dsn",
        "privatekey",
        "clientsecret",
        "webhooksecret",
        "invitelink",
        "signedurl",
    ]
    .iter()
    .any(|name| normalized == name.as_bytes())
    {
        return true;
    }

    let mut previous = None;
    let mut segment = String::new();
    let mut segments = Vec::new();
    let mut chars = key.chars().peekable();
    while let Some(character) = chars.next() {
        if !character.is_ascii_alphanumeric() {
            if !segment.is_empty() {
                segments.push(std::mem::take(&mut segment));
            }
            previous = None;
            continue;
        }
        let next_is_lowercase = chars.peek().is_some_and(|next| next.is_ascii_lowercase());
        if character.is_ascii_uppercase()
            && !segment.is_empty()
            && (previous.is_some_and(|previous: char| previous.is_ascii_lowercase())
                || (previous.is_some_and(|previous: char| previous.is_ascii_uppercase())
                    && next_is_lowercase))
        {
            segments.push(std::mem::take(&mut segment));
        }
        segment.push(character.to_ascii_lowercase());
        previous = Some(character);
    }
    if !segment.is_empty() {
        segments.push(segment);
    }
    matches!(
        segments.last().map(String::as_str),
        Some("key" | "token" | "secret" | "password")
    )
}

fn sorted_key_set(values: &[Value]) -> Vec<String> {
    let mut keys = values.to_vec();
    let mut encoded = keys
        .drain(..)
        .map(|key| serde_json::to_string(&key).expect("JSON values always serialize"))
        .collect::<Vec<_>>();
    encoded.sort_unstable();
    encoded
}

fn json_key_types(value: &Value) -> Vec<&'static str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|value| match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        })
        .collect()
}

fn key_column_match_counts(expected: &[Value], actual: &[Value]) -> Vec<usize> {
    let columns = expected
        .first()
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    (0..columns)
        .map(|column| {
            expected
                .iter()
                .zip(actual)
                .filter(|(left, right)| left.get(column) == right.get(column))
                .count()
        })
        .collect()
}

async fn public_view_fingerprints(
    pool: &sqlx::PgPool,
    tables: &BTreeSet<&str>,
) -> Result<BTreeMap<String, String>> {
    let mut fingerprints = BTreeMap::new();
    for table in tables {
        let fingerprint: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select md5(coalesce(string_agg(row_hash, '' order by row_hash), '')) from (select md5(to_jsonb(view_row)::text) as row_hash from mcp_public.\"{table}\" view_row) hashed_rows"
        )))
        .fetch_one(pool)
        .await?;
        fingerprints.insert((*table).to_owned(), fingerprint);
    }
    Ok(fingerprints)
}

#[cfg(unix)]
async fn assert_youtube_child(config: &mut Config) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir()?;
    let text = "Полная расшифровка через настоящий MCP 🦀. ".repeat(1000);
    std::fs::write(
        temp.path().join("source.vtt"),
        format!("WEBVTT\n\n00:00:00.000 --> 01:40:00.000\n{text}\n"),
    )?;
    let command = temp.path().join("fixture-yt-dlp");
    std::fs::write(
        &command,
        r##"#!/bin/sh
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--output" ]; then shift; output="$1"; fi
  shift
done
printf x >> "$root/calls"
cp "$root/source.vtt" "$(dirname -- "$output")/fixture.ru.vtt"
"##,
    )?;
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755))?;
    config.youtube_subtitles_enabled = true;
    config.youtube_subtitles_command = Some(command.to_str().unwrap().to_owned());
    config.youtube_subtitles_languages = vec!["ru".into()];
    config.youtube_subtitles_timeout_sec = 5;
    config.youtube_subtitles_max_chars = 12000;
    config.youtube_subtitles_max_videos = 2;
    let client = McpClient::start(config).await?;
    ensure!(client.has_tool("youtube.get_subtitles"));
    ensure!(client.has_tool("voice.list_transcripts"));
    ensure!(client.has_tool("memory.list_notes"));
    // Generic DB tools остаются вне ASK allowlist даже после расширения MCP.
    ensure!(!client.has_tool("db.read_text"));
    let mut offset = 0;
    let mut version = Value::Null;
    let mut recovered = String::new();
    loop {
        let value = call_object(&client,"youtube.get_subtitles",json!({"urls":["https://youtu.be/abcdefghijk"],"offset":offset,"max_chars":3000,"transcript_id":version})).await?;
        let page = &value["videos"][0];
        recovered.push_str(
            page["transcript"]
                .as_str()
                .context("subtitle page required")?,
        );
        ensure!(page["subtitle_end_seconds"] == 6000.0);
        version = page["transcript_id"].clone();
        if page["has_more"] == false {
            break;
        }
        offset = page["next_offset"]
            .as_u64()
            .context("continuation required")?;
    }
    ensure!(recovered == text.trim());
    ensure!(std::fs::read_to_string(temp.path().join("calls"))? == "x");
    client.shutdown().await;
    Ok(())
}

#[ignore = "requires the exact local public production snapshot and local MCP binary"]
#[tokio::test]
async fn local_production_long_llm_prompt_is_fully_retrievable_via_mcp() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("complete production LLM prompt retrieval", async {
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
        let (generation_id, expected_prompt): (i64, String) = sqlx::query_as(
            "select id, prompt from mcp_public.llm_generations where prompt is not null order by char_length(prompt) desc, id limit 1",
        )
        .fetch_one(&pool)
        .await?;
        ensure!(
            expected_prompt.chars().count() > 8_192,
            "snapshot must contain an LLM prompt longer than the db.select text-cell preview"
        );

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;

        let mut text = String::new();
        let mut offset = 0_i64;
        let mut revision: Option<String> = None;
        loop {
            let mut arguments = json!({
                "table": "llm_generations",
                "column": "prompt",
                "key": {"id": generation_id},
                "offset": offset,
                "limit": 12_000
            });
            if let Some(revision) = &revision {
                arguments["revision"] = Value::String(revision.clone());
            }
            let page = raw_mcp_call(&mut client, "db.read_text", arguments).await?;
            ensure!(page["found"] == true);
            ensure!(page["offset"].as_i64() == Some(offset));
            if revision.is_none() {
                revision = Some(
                    page["revision"]
                        .as_str()
                        .context("first text page must carry a revision")?
                        .to_owned(),
                );
            }
            let chunk = page["text"]
                .as_str()
                .context("text continuation must return a string")?;
            let chunk_chars = chunk.chars().count() as i64;
            ensure!(page["returned_chars"].as_i64() == Some(chunk_chars));
            text.push_str(chunk);
            if page["has_more"] == false {
                ensure!(page["next_offset"].is_null());
                break;
            }
            let next_offset = page["next_offset"]
                .as_i64()
                .context("continued text page must include next_offset")?;
            ensure!(next_offset == offset + chunk_chars);
            ensure!(next_offset > offset, "text continuation must make progress");
            offset = next_offset;
        }
        client.close().await?;
        ensure!(
            text == expected_prompt,
            "MCP text continuation must reconstruct the full production prompt exactly"
        );
        pool.close().await;
        Ok(())
    })
    .await
}

#[ignore = "requires the exact local public production snapshot and local MCP binary"]
#[tokio::test]
async fn local_production_large_jsonb_cells_are_fully_retrievable_via_mcp() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("complete production JSONB retrieval", async {
        fn sanitize(value: Value) -> Value {
            match value {
                Value::Array(values) => Value::Array(values.into_iter().map(sanitize).collect()),
                Value::Object(values) => {
                    let mut output = serde_json::Map::new();
                    for (key, value) in values {
                        let normalized = key
                            .chars()
                            .filter(|character| character.is_ascii_alphanumeric())
                            .flat_map(char::to_lowercase)
                            .collect::<String>();
                        if ["key", "token", "secret", "password"]
                            .iter()
                            .any(|suffix| normalized.ends_with(suffix))
                        {
                            output.insert(key, Value::String("<redacted>".into()));
                        } else {
                            output.insert(key, sanitize(value));
                        }
                    }
                    Value::Object(output)
                }
                value => value,
            }
        }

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
        let (search_id, search_results): (i64, Value) = sqlx::query_as(
            "select id, results from mcp_public.search_runs where results is not null and octet_length(results::text) > 4096 order by octet_length(results::text) desc, id limit 1",
        )
        .fetch_one(&pool)
        .await?;
        let (audit_chat_id, audit_user_id, risk_breakdown): (i64, i64, Value) = sqlx::query_as(
            "select chat_id, telegram_user_id, risk_signal_breakdown from mcp_public.telegram_new_user_profile_audits where risk_signal_breakdown is not null and octet_length(risk_signal_breakdown::text) > 4096 order by octet_length(risk_signal_breakdown::text) desc, chat_id, telegram_user_id limit 1",
        )
        .fetch_one(&pool)
        .await?;
        let (voice_id, segments): (i64, Value) = sqlx::query_as(
            "select id, segments_json from mcp_public.voice_transcription_jobs where segments_json is not null and octet_length(segments_json::text) > 4096 order by octet_length(segments_json::text) desc, id limit 1",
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
        let cases = [
            ("search_runs", "results", json!({"id": search_id}), search_results),
            (
                "telegram_new_user_profile_audits",
                "risk_signal_breakdown",
                json!({"chat_id": audit_chat_id, "telegram_user_id": audit_user_id}),
                risk_breakdown,
            ),
            (
                "voice_transcription_jobs",
                "segments_json",
                json!({"id": voice_id}),
                segments,
            ),
        ];
        for (table, column, key, expected_value) in cases {
            let expected = serde_json::to_string(&sanitize(expected_value))?;
            ensure!(expected.chars().count() > 4096);
            let mut recovered = String::new();
            let mut offset = 0_i64;
            let mut revision: Option<String> = None;
            loop {
                let mut arguments = json!({
                    "table": table,
                    "column": column,
                    "key": key,
                    "offset": offset,
                    "limit": 12_000
                });
                if let Some(revision) = &revision {
                    arguments["revision"] = Value::String(revision.clone());
                }
                let page = raw_mcp_call(&mut client, "db.read_text", arguments).await?;
                ensure!(page["found"] == true, "{table}.{column} should exist");
                if revision.is_none() {
                    revision = Some(
                        page["revision"]
                            .as_str()
                            .context("first JSONB page must carry a revision")?
                            .to_owned(),
                    );
                }
                let chunk = page["text"]
                    .as_str()
                    .context("JSONB continuation must return serialized JSON")?;
                let chunk_chars = chunk.chars().count() as i64;
                ensure!(page["returned_chars"].as_i64() == Some(chunk_chars));
                recovered.push_str(chunk);
                if page["has_more"] == false {
                    break;
                }
                offset = page["next_offset"]
                    .as_i64()
                    .context("continued JSONB page must include next_offset")?;
            }
            ensure!(
                recovered == expected,
                "{table}.{column} must be completely retrievable and redacted"
            );
        }
        client.close().await?;
        pool.close().await;
        Ok(())
    })
    .await
}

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

#[ignore = "writes only isolated fixture rows to the disposable tg_ai_bot_test database"]
#[tokio::test]
async fn db_read_text_jsonb_limit_accepts_exact_boundary_and_rejects_one_byte_over() -> Result<()> {
    const LIMIT_BYTES: usize = 1024 * 1024;
    let database_url = std::env::var("TEST_DATABASE_URL")
        .context("TEST_DATABASE_URL must point to disposable PostgreSQL")?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await?;
    let database_name: String = sqlx::query_scalar("select current_database()")
        .fetch_one(&pool)
        .await?;
    ensure!(
        database_name == "tg_ai_bot_test",
        "boundary fixture refuses to write outside disposable tg_ai_bot_test"
    );

    let discussion_message_id = unique_public_fixture_message_id();
    let source_message_id = unique_public_fixture_message_id();
    let job_id: i64 = sqlx::query_scalar(
        "insert into post_comment_jobs (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id, cleaned_post_text) values (-1001932061163, $1, -1001575496091, $2, 'mcp jsonb size-boundary fixture') returning id",
    )
    .bind(discussion_message_id)
    .bind(source_message_id)
    .fetch_one(&pool)
    .await?;
    let mut search_ids = Vec::new();
    let test_result = async {
        for (json_bytes, inner_chars) in [(LIMIT_BYTES, LIMIT_BYTES - 2), (LIMIT_BYTES + 1, LIMIT_BYTES - 1)] {
            let id: i64 = sqlx::query_scalar(
                "insert into search_runs (post_comment_job_id, status, results) values ($1, 'completed', to_jsonb(repeat('x', $2))) returning id",
            )
            .bind(job_id)
            .bind(inner_chars as i32)
            .fetch_one(&pool)
            .await?;
            search_ids.push(id);
            let stored_bytes: i64 = sqlx::query_scalar(
                "select octet_length(results::text)::bigint from search_runs where id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await?;
            ensure!(stored_bytes == json_bytes as i64);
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

        let mut reconstructed = String::new();
        let mut offset = 0_i64;
        let mut revision: Option<String> = None;
        loop {
            let mut arguments = json!({
                "table": "search_runs",
                "column": "results",
                "key": {"id": search_ids[0]},
                "offset": offset,
                "limit": 12_000
            });
            if let Some(revision) = &revision {
                arguments["revision"] = Value::String(revision.clone());
            }
            let page = raw_mcp_call(&mut client, "db.read_text", arguments).await?;
            if revision.is_none() {
                revision = Some(
                    page["revision"]
                        .as_str()
                        .context("first boundary page must include a revision")?
                        .to_owned(),
                );
            }
            let chunk = page["text"]
                .as_str()
                .context("exact-boundary JSONB should be readable")?;
            let chunk_len = chunk.chars().count() as i64;
            ensure!(page["returned_chars"].as_i64() == Some(chunk_len));
            reconstructed.push_str(chunk);
            if page["has_more"] == false {
                break;
            }
            offset = page["next_offset"]
                .as_i64()
                .context("exact-boundary JSONB must expose a continuation cursor")?;
        }
        ensure!(
            reconstructed == format!("\"{}\"", "x".repeat(LIMIT_BYTES - 2)),
            "exactly 1 MiB JSONB must reconstruct without truncation"
        );

        let oversized = client
            .call_tool(
                CallToolRequestParams::new("db.read_text").with_arguments(
                    json!({"table":"search_runs","column":"results","key":{"id":search_ids[1]}})
                        .as_object()
                        .context("tool arguments must be an object")?
                        .clone(),
                ),
            )
            .await;
        let error_text = match oversized {
            Err(error) => error.to_string(),
            Ok(result) => {
                ensure!(result.is_error == Some(true));
                result
                    .content
                    .iter()
                    .filter_map(|block| block.as_text())
                    .map(|text| text.text.as_str())
                    .collect::<String>()
            }
        };
        ensure!(error_text.contains("JSONB value exceeds the 1 MiB read limit"));
        ensure!(!error_text.contains(&"x".repeat(1024)));
        client.close().await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;

    if !search_ids.is_empty() {
        sqlx::query("delete from search_runs where id = any($1)")
            .bind(&search_ids)
            .execute(&pool)
            .await?;
    }
    sqlx::query("delete from post_comment_jobs where id = $1")
        .bind(job_id)
        .execute(&pool)
        .await?;
    pool.close().await;
    test_result?;
    Ok(())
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
            7,
        )
        .await?;
        ensure!(page.total_count == attachments.len() as i64);
        ensure!(page.attachments.len() <= 7);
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

#[ignore = "requires two clean migrated TEST_DATABASE_URL instances and local MCP binaries"]
#[tokio::test]
async fn independent_community_databases_generate_manifests_and_start_isolated_mcp_servers()
-> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    let _restore_env =
        TestEnvironmentRestore::capture(&["LLM_PROFILES_PATH", "ASK_DATABASE_URL", "MCP_MANIFEST"]);
    tokio::time::timeout(TWO_INSTANCE_TIMEOUT, async {
        let database_a = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must be set by scripts/test.sh")?;
        let database_b = std::env::var("TEST_DATABASE_URL_B")
            .context("TEST_DATABASE_URL_B must be set by scripts/test.sh")?;
        let temp = tempfile::tempdir()?;
        let profile_a =
            write_instance_profile(temp.path(), "community_a", -900_000_101, -900_000_102)?;
        let profile_b =
            write_instance_profile(temp.path(), "community_b", -900_000_201, -900_000_202)?;
        let manifest_a = temp.path().join("community_a_manifest.toml");
        let manifest_b = temp.path().join("community_b_manifest.toml");

        provision_instance(&database_a, &profile_a).await?;
        provision_instance(&database_b, &profile_b).await?;
        generate_manifest(&database_a, &profile_a, &manifest_a).await?;
        generate_manifest(&database_b, &profile_b, &manifest_b).await?;

        let user_a = unique_user_id();
        let user_b = unique_user_id();
        let message_id_a = unique_message_id();
        let message_id_b = unique_message_id();
        let marker_a = format!("community-a-marker-{}", uuid::Uuid::new_v4());
        let marker_b = format!("community-b-marker-{}", uuid::Uuid::new_v4());
        seed_instance_data(
            &database_a,
            ScopedInstanceFixture {
                chat_id: -900_000_101,
                source_channel_id: -900_000_102,
                message_id: message_id_a,
                user_id: user_a,
                marker: &marker_a,
                chat_note: "community-a-chat-note",
                user_note: "community-a-user-note",
            },
        )
        .await?;
        seed_instance_data(
            &database_b,
            ScopedInstanceFixture {
                chat_id: -900_000_201,
                source_channel_id: -900_000_202,
                message_id: message_id_b,
                user_id: user_b,
                marker: &marker_b,
                chat_note: "community-b-chat-note",
                user_note: "community-b-user-note",
            },
        )
        .await?;

        // Plant a reply interaction in each database's foreign chat. The
        // interacting user pair is valid in the fixture, so only chat scoping
        // can make these rows invisible to the configured instance.
        let interaction_users_a = (unique_user_id(), unique_user_id());
        let interaction_users_b = (unique_user_id(), unique_user_id());
        let cross_scope_interaction_a = seed_cross_scope_interaction(
            &database_a,
            -900_000_201,
            interaction_users_a.0,
            interaction_users_a.1,
        )
        .await?;
        let cross_scope_interaction_b = seed_cross_scope_interaction(
            &database_b,
            -900_000_101,
            interaction_users_b.0,
            interaction_users_b.1,
        )
        .await?;
        let mut chat_bounds = seed_chat_tool_bounds(
            &database_a,
            -900_000_101,
            user_a,
            user_b,
            message_id_a,
        )
        .await?;
        let voice_state_ids = [unique_message_id(), unique_message_id()];
        let voice_error_sentinel = format!("internal-voice-error-{}", uuid::Uuid::new_v4());
        let long_voice_message_id = unique_message_id();
        let hidden_voice_ids = [unique_message_id(), unique_message_id()];
        let hidden_voice_markers = [
            format!("hidden-spam-transcript-{}", uuid::Uuid::new_v4()),
            format!("hidden-deleted-transcript-{}", uuid::Uuid::new_v4()),
        ];
        let long_voice_tail = format!("unique-long-voice-tail-{}", uuid::Uuid::new_v4());
        let long_voice_transcript = format!(
            "{}{}",
            "Расшифровка 🎙️ семья👨‍👩‍👧‍👦 e\u{301} русский текст. ".repeat(600),
            long_voice_tail
        );
        seed_voice_status_fixtures(
            &database_a,
            -900_000_101,
            user_a,
            voice_state_ids,
            &voice_error_sentinel,
        )
        .await?;
        seed_long_voice_fixture(
            &database_a,
            -900_000_101,
            user_a,
            long_voice_message_id,
            &long_voice_transcript,
        )
        .await?;
        seed_hidden_voice_fixtures(
            &database_a,
            -900_000_101,
            user_a,
            hidden_voice_ids,
            &hidden_voice_markers,
        )
        .await?;
        chat_bounds.message_ids.extend(voice_state_ids);
        chat_bounds.message_ids.push(long_voice_message_id);
        chat_bounds.message_ids.extend(hidden_voice_ids);
        seed_note_page_data(&database_a, -900_000_101, user_a, &marker_a).await?;
        seed_note_page_data(&database_b, -900_000_201, user_b, &marker_b).await?;
        assert_database_evidence_isolation(&database_a, &database_b, &marker_a, &marker_b).await?;

        // Put each community's records in the other database as hostile
        // cross-scope rows. The MCP checks below must hide existing data, not
        // pass merely because the foreign rows are absent from that database.
        seed_instance_data(
            &database_a,
            ScopedInstanceFixture {
                chat_id: -900_000_201,
                source_channel_id: -900_000_202,
                message_id: message_id_b,
                user_id: user_b,
                marker: &marker_b,
                chat_note: "community-b-chat-note",
                user_note: "community-b-user-note",
            },
        )
        .await?;
        seed_instance_data(
            &database_b,
            ScopedInstanceFixture {
                chat_id: -900_000_101,
                source_channel_id: -900_000_102,
                message_id: message_id_a,
                user_id: user_a,
                marker: &marker_a,
                chat_note: "community-a-chat-note",
                user_note: "community-a-user-note",
            },
        )
        .await?;

        let config_a = config_for_instance(&profile_a, &database_a, &manifest_a)?;
        ensure!(
            McpClient::start_for_scope(&config_a, -900_000_102)
                .await
                .is_err(),
            "/ask must reject a secondary chat before starting MCP retrieval"
        );
        let client_a = McpClient::start_for_scope(&config_a, -900_000_101).await?;
        let config_b = config_for_instance(&profile_b, &database_b, &manifest_b)?;
        let client_b = McpClient::start_for_scope(&config_b, -900_000_201).await?;
        ensure!(client_a.has_tool("chat.search_messages"));
        ensure!(client_b.has_tool("chat.search_messages"));
        assert_chat_tool_bounds(
            &client_a,
            &marker_a,
            user_a,
            user_b,
            message_id_a,
            &chat_bounds,
        )
        .await?;
        // db.select is intentionally excluded from the ASK agent allowlist,
        // so exercise the public MCP server directly instead of treating that
        // policy rejection as evidence about database scope enforcement.
        let mut raw_command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        raw_command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_a)
            .env("MCP_MANIFEST", &manifest_a)
            .env("MCP_INSTANCE_ID", "community_a")
            .env("MCP_DISCUSSION_CHAT_ID", "-900000101")
            .env("MCP_SOURCE_CHANNEL_ID", "-900000102");
        let mut raw_client_a = ().serve(TokioChildProcess::new(raw_command)?).await?;
        assert_voice_statuses_and_redaction(
            &client_a,
            &mut raw_client_a,
            voice_state_ids,
            &voice_error_sentinel,
        )
        .await?;
        assert_long_voice_transcript(
            &client_a,
            &mut raw_client_a,
            long_voice_message_id,
            &long_voice_transcript,
            &long_voice_tail,
        )
        .await?;
        assert_hidden_voice_transcripts_are_inaccessible(
            &client_a,
            &mut raw_client_a,
            hidden_voice_ids,
            &hidden_voice_markers,
        )
        .await?;
        let mut raw_command_b = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        raw_command_b
            .env_clear()
            .env("ASK_DATABASE_URL", &database_b)
            .env("MCP_MANIFEST", &manifest_b)
            .env("MCP_INSTANCE_ID", "community_b")
            .env("MCP_DISCUSSION_CHAT_ID", "-900000201")
            .env("MCP_SOURCE_CHANNEL_ID", "-900000202");
        let mut raw_client_b = ().serve(TokioChildProcess::new(raw_command_b)?).await?;
        let max_select_page = raw_mcp_call(
            &mut raw_client_a,
            "db.select",
            json!({"table": "telegram_messages", "columns": ["chat_id", "message_id"], "limit": 200}),
        )
        .await?;
        ensure!(
            max_select_page["rows"].as_array().is_some_and(|rows| rows.len() <= 200),
            "db.select must not exceed its 200-row page budget"
        );

        for (index, arguments) in [
            json!({"table": "telegram_messages", "columns": ["message_id"], "limit": 0}),
            json!({"table": "telegram_messages", "columns": ["message_id"], "limit": 201}),
            json!({
                "table": "telegram_messages",
                "filters": (0..13).map(|_| json!({"column":"message_id","op":"eq","value":"1"})).collect::<Vec<_>>()
            }),
            json!({
                "table": "telegram_messages",
                "operation": "count",
                "group_by": ["chat_id", "user_id", "message_id", "created_at"]
            }),
            json!({
                "table": "telegram_messages",
                "column": "text",
                "query": "scope-boundary",
                "limit": 201
            }),
            json!({"table": "mcp_private_not_a_public_view"}),
            json!({"table": "telegram_messages", "key": {"chat_id": -900_000_101}}),
        ]
        .into_iter()
        .enumerate()
        {
            let (tool, input) = match arguments.as_object().and_then(|value| value.get("operation")) {
                Some(_) => ("db.aggregate", arguments),
                None if arguments["filters"].is_array() => ("db.count", arguments),
                None if arguments["column"].is_string() => ("db.search_text", arguments),
                None if arguments["key"].is_object() => ("db.fetch_row", arguments),
                None if arguments["table"] == "mcp_private_not_a_public_view" => {
                    ("db.describe_table", arguments)
                }
                _ => ("db.select", arguments),
            };
            let response = raw_client_a
                .call_tool(CallToolRequestParams::new(tool).with_arguments(
                    input.as_object().context("DB boundary input must be an object")?.clone(),
                ))
                .await;
            ensure!(
                response.is_err()
                    || response.is_ok_and(|result| result.is_error.unwrap_or(false)),
                "{tool} boundary case {index} must fail before reading rows"
            );
        }
        for forged_chat_id in [-900_000_201_i64, -100_900_000_301_i64] {
            assert_raw_tool_scope_rejects_without_echo(
                &mut raw_client_a,
                "db.select",
                json!({
                    "table": "telegram_messages",
                    "columns": ["chat_id", "message_id"],
                    "filters": [{"column": "chat_id", "op": "eq", "value": forged_chat_id}],
                    "limit": 5
                }),
                &forged_chat_id.to_string(),
            )
            .await?;
        }
        assert_raw_tool_scope_rejects_without_echo(
            &mut raw_client_a,
            "db.select",
            json!({
                "table": "telegram_messages",
                "columns": ["chat_id", "message_id"],
                "filters": [{"column": "chat_id", "op": "eq", "value": -900_000_201}],
                "limit": 5,
                "cursor": tg_ai_bot_teloxide::features::chat_read_api::query::encode_cursor(1)
            }),
            "-900000201",
        )
        .await?;
        let foreign_table_result = raw_client_a
            .call_tool(
                CallToolRequestParams::new("db.select").with_arguments(
                    json!({
                        "table": "telegram_messages",
                        "columns": ["message_id"],
                        "filters": [{"column": "message_id", "op": "eq", "value": message_id_b}],
                        "limit": 5
                    })
                    .as_object()
                    .context("foreign message DB filter must be an object")?
                    .clone(),
                ),
            )
            .await;
        let foreign_table_isolated = match foreign_table_result {
            Ok(result) if result.is_error == Some(true) => true,
            Ok(result) => result
                .content
                .first()
                .and_then(|block| block.as_text())
                .and_then(|text| serde_json::from_str::<Value>(&text.text).ok())
                .is_some_and(|value| value["rows"].as_array().is_some_and(Vec::is_empty)),
            Err(error) => {
                let message = error.to_string();
                message.contains("outside the configured instance scope")
                    && !message.contains(&message_id_b.to_string())
            }
        };
        ensure!(
            foreign_table_isolated,
            "db.select must deny or return an empty page for a foreign message"
        );
        let forged_filter = json!([{"column": "chat_id", "op": "eq", "value": -900_000_201}]);
        assert_raw_tool_scope_rejects_without_echo(
            &mut raw_client_a,
            "db.count",
            json!({"table": "telegram_messages", "filters": forged_filter}),
            "-900000201",
        )
        .await?;
        assert_raw_tool_scope_rejects_without_echo(
            &mut raw_client_a,
            "db.aggregate",
            json!({
                "table": "telegram_messages",
                "operation": "count",
                "filters": [{"column": "chat_id", "op": "eq", "value": -900_000_201}]
            }),
            "-900000201",
        )
        .await?;
        assert_raw_tool_scope_rejects_without_echo(
            &mut raw_client_a,
            "db.fetch_row",
            json!({
                "table": "telegram_messages",
                "key": {"chat_id": -900_000_201, "message_id": message_id_b},
                "columns": ["message_id", "text"]
            }),
            &marker_b,
        )
        .await?;
        assert_raw_tool_scope_rejects_without_echo(
            &mut raw_client_a,
            "db.read_text",
            json!({
                "table": "telegram_messages",
                "column": "text",
                "key": {"chat_id": -900_000_201, "message_id": message_id_b},
                "offset": 0
            }),
            &marker_b,
        )
        .await?;
        let foreign_text_search = raw_mcp_call(
            &mut raw_client_a,
            "db.search_text",
            json!({
                "table": "telegram_messages",
                "column": "text",
                "query": marker_b,
                "columns": ["message_id", "text"],
                "limit": 5
            }),
        )
        .await?;
        ensure!(
            foreign_text_search["rows"]
                .as_array()
                .is_some_and(Vec::is_empty),
            "db.search_text must not return an out-of-scope row present in the base table"
        );

        assert_instance_reads(
            &client_a,
            &marker_a,
            user_a,
            "community-a-chat-note",
            "community-a-user-note",
        )
        .await?;
        assert_instance_reads(
            &client_b,
            &marker_b,
            user_b,
            "community-b-chat-note",
            "community-b-user-note",
        )
        .await?;
        assert_instance_hides(
            &client_a,
            ForeignScopeFixture {
                marker: &marker_b,
                message_id: message_id_b,
                user_id: user_b,
                interaction_first_user_id: interaction_users_a.0,
                interaction_second_user_id: interaction_users_a.1,
                chat_note: "community-b-chat-note",
                user_note: "community-b-user-note",
            },
        )
        .await?;
        assert_instance_hides(
            &client_b,
            ForeignScopeFixture {
                marker: &marker_a,
                message_id: message_id_a,
                user_id: user_a,
                interaction_first_user_id: interaction_users_b.0,
                interaction_second_user_id: interaction_users_b.1,
                chat_note: "community-a-chat-note",
                user_note: "community-a-user-note",
            },
        )
        .await?;
        assert_scoped_semantic_tool_rows(&mut raw_client_a, &marker_a, user_a, true).await?;
        assert_scoped_semantic_tool_rows(&mut raw_client_a, &marker_b, user_b, false).await?;
        assert_scoped_semantic_tool_rows(&mut raw_client_b, &marker_b, user_b, true).await?;
        assert_scoped_semantic_tool_rows(&mut raw_client_b, &marker_a, user_a, false).await?;
        let cross_search = call_object(
            &client_a,
            "chat.search_messages",
            json!({"query": marker_b, "match_mode": "literal", "limit": 5}),
        )
        .await?;
        ensure!(
            cross_search["total_count"].as_i64() == Some(0),
            "community A must not find community B messages"
        );

        // A running server holds a database shared lease. The provisioner must
        // refuse a scope change instead of retargeting this process in place.
        let changed_live_scope = provision_instance_to_scope(&database_a, &profile_b, true).await?;
        ensure!(
            !changed_live_scope.status.success(),
            "scope reprovisioning must fail while an MCP server is running"
        );
        assert_instance_reads(
            &client_a,
            &marker_a,
            user_a,
            "community-a-chat-note",
            "community-a-user-note",
        )
        .await?;

        client_a.shutdown().await;
        client_b.shutdown().await;
        raw_client_a.close().await?;
        raw_client_b.close().await?;

        for database in [&database_a, &database_b] {
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .connect(database)
                .await?;
            let deleted = query("delete from voice_transcription_jobs where message_id = any($1)")
                .bind(vec![
                    message_id_a,
                    message_id_b,
                    voice_state_ids[0],
                    voice_state_ids[1],
                    long_voice_message_id,
                    hidden_voice_ids[0],
                    hidden_voice_ids[1],
                ])
                .execute(&pool)
                .await?;
            ensure!(
                deleted.rows_affected() == if database.as_str() == database_a.as_str() { 7 } else { 2 },
                "transcript scope fixtures must be removed"
            );
            let (chat_id, marker) = if database.as_str() == database_a.as_str() {
                (-900_000_101_i64, &marker_a)
            } else {
                (-900_000_201_i64, &marker_b)
            };
            let cross_scope_interaction_id = if database.as_str() == database_a.as_str() {
                cross_scope_interaction_a
            } else {
                cross_scope_interaction_b
            };
            let removed_interaction = query(
                "delete from telegram_messages where message_id = $1 and chat_id <> $2",
            )
            .bind(cross_scope_interaction_id)
            .bind(chat_id)
            .execute(&pool)
            .await?;
            ensure!(removed_interaction.rows_affected() == 1);
            let chat_notes_deleted = query(
                "delete from telegram_chat_notes where chat_id = $1 and note like $2",
            )
            .bind(chat_id)
            .bind(format!("{marker}-chat-note-page-%"))
            .execute(&pool)
            .await?;
            ensure!(chat_notes_deleted.rows_affected() == 20);
            let user_notes_deleted = query(
                "delete from telegram_user_notes where chat_id = $1 and telegram_user_id = $2 and note like $3",
            )
            .bind(chat_id)
            .bind(if database.as_str() == database_a.as_str() {
                user_a
            } else {
                user_b
            })
            .bind(format!("{marker}-user-note-page-%"))
            .execute(&pool)
            .await?;
            ensure!(user_notes_deleted.rows_affected() == 20);
            if database.as_str() == database_a.as_str() {
                let removed = query(
                    "delete from telegram_messages where chat_id = $1 and message_id = any($2)",
                )
                .bind(chat_id)
                .bind(&chat_bounds.message_ids)
                .execute(&pool)
                .await?;
                ensure!(removed.rows_affected() == chat_bounds.message_ids.len() as u64);
                let removed_profiles = query(
                    "delete from telegram_user_profiles where telegram_user_id = any($1)",
                )
                .bind(&chat_bounds.lookup_user_ids)
                .execute(&pool)
                .await?;
                ensure!(removed_profiles.rows_affected() == chat_bounds.lookup_user_ids.len() as u64);
            }
            pool.close().await;
        }

        // A valid scope paired with the other database or manifest must fail
        // during MCP initialization before any tool can be used.
        let wrong_database = config_for_instance(&profile_a, &database_b, &manifest_a)?;
        ensure!(
            McpClient::start_for_scope(&wrong_database, -900_000_101)
                .await
                .is_err(),
            "community A config must not start against community B database"
        );
        let wrong_manifest = config_for_instance(&profile_a, &database_a, &manifest_b)?;
        ensure!(
            McpClient::start_for_scope(&wrong_manifest, -900_000_101)
                .await
                .is_err(),
            "community A config must not start with community B manifest"
        );

        restore_example_scope(&database_a).await?;
        restore_example_scope(&database_b).await?;
        Ok(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("two-instance MCP isolation exceeded {TWO_INSTANCE_TIMEOUT:?}"))?
}

fn write_instance_profile(
    directory: &std::path::Path,
    instance_id: &str,
    chat_id: i64,
    source_channel_id: i64,
) -> Result<PathBuf> {
    let example = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/llm_profiles.toml.example"),
    )?;
    let instance_replaced =
        example.replace("id = \"nedonews\"", &format!("id = \"{instance_id}\""));
    ensure!(
        instance_replaced != example,
        "example profile instance marker must exist"
    );
    let chat_replaced =
        instance_replaced.replace("id = -1001932061163", &format!("id = {chat_id}"));
    ensure!(
        chat_replaced != instance_replaced,
        "example profile chat marker must exist"
    );
    let profile = chat_replaced.replace(
        "source_channel_id = -1001575496091",
        &format!("source_channel_id = {source_channel_id}"),
    );
    ensure!(
        profile != chat_replaced,
        "example profile source marker must exist"
    );
    let profile = profile
        .replace(
            "agent_profile = \"nedonews_default\"",
            "agent_profile = \"agent_default\"",
        )
        .replace(
            "[agent_profiles.nedonews_default]",
            "[agent_profiles.agent_default]",
        )
        .replace("identity = \"NedoBot\"", "identity = \"Test Agent\"")
        .replace(
            "display_name = \"NedoBot\"",
            "display_name = \"Test Agent\"",
        )
        .replace(
            "community_context = \"НедоNews Chat (разрешена только его история)\"",
            "community_context = \"Synthetic community\"",
        )
        .replace(
            "system_prompt_file = \"builtin:nedonews_ask\"",
            "system_prompt_file = \"agent_prompt.md\"",
        )
        .replace(
            "capability_document_file = \"builtin:nedonews_changelog\"\n",
            "",
        )
        .replace(
            "[agent_profiles.nedonews_default.budgets]",
            "[agent_profiles.agent_default.budgets]",
        )
        .replace(
            "[agent_profiles.nedonews_default.memory]",
            "[agent_profiles.agent_default.memory]",
        );
    std::fs::write(directory.join("agent_prompt.md"), "Synthetic test agent.")?;
    let path = directory.join(format!("{instance_id}_profile.toml"));
    std::fs::write(&path, profile)?;
    Ok(path)
}

fn config_for_instance(profile: &PathBuf, database: &str, manifest: &PathBuf) -> Result<Config> {
    unsafe {
        std::env::set_var("LLM_PROFILES_PATH", profile);
        std::env::set_var("ASK_DATABASE_URL", database);
        std::env::set_var("MCP_MANIFEST", manifest);
    }
    let mut config = Config::from_env()?;
    config.ask_db_mcp_command = Some(env!("CARGO_BIN_EXE_chat_db_mcp").to_owned());
    config.ask_db_mcp_args.clear();
    config.ask_db_mcp_env = vec!["ASK_DATABASE_URL".into(), "MCP_MANIFEST".into()];
    config.ask_db_mcp_timeout_sec = E2E_TIMEOUT.as_secs();
    config.youtube_subtitles_enabled = false;
    Ok(config)
}

async fn provision_instance(database: &str, profile: &PathBuf) -> Result<()> {
    let output = provision_instance_to_scope(database, profile, true).await?;
    ensure!(
        output.status.success(),
        "instance provisioning failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

async fn provision_instance_to_scope(
    database: &str,
    profile: &PathBuf,
    confirm: bool,
) -> Result<Output> {
    let mut command =
        tokio::process::Command::new(env!("CARGO_BIN_EXE_provision_mcp_instance_scope"));
    command
        .env("DATABASE_URL", database)
        .env("LLM_PROFILES_PATH", profile);
    if confirm {
        command.arg("--confirm-scope-change");
    }
    Ok(command.output().await?)
}

async fn generate_manifest(
    database: &str,
    profile: &PathBuf,
    output: &std::path::Path,
) -> Result<()> {
    let result = tokio::process::Command::new(env!("CARGO_BIN_EXE_generate_mcp_db_manifest"))
        .arg(output)
        .env("DATABASE_URL", database)
        .env("LLM_PROFILES_PATH", profile)
        .output()
        .await?;
    ensure!(
        result.status.success(),
        "manifest generation failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    ensure!(output.is_file(), "generator must write its output manifest");
    Ok(())
}

struct ScopedInstanceFixture<'a> {
    chat_id: i64,
    source_channel_id: i64,
    message_id: i32,
    user_id: i64,
    marker: &'a str,
    chat_note: &'a str,
    user_note: &'a str,
}

struct ForeignScopeFixture<'a> {
    marker: &'a str,
    message_id: i32,
    user_id: i64,
    interaction_first_user_id: i64,
    interaction_second_user_id: i64,
    chat_note: &'a str,
    user_note: &'a str,
}

struct ChatToolBoundsFixtures {
    message_ids: Vec<i32>,
    lookup_user_ids: Vec<i64>,
    lookup_query: String,
}

async fn seed_voice_status_fixtures(
    database: &str,
    chat_id: i64,
    user_id: i64,
    message_ids: [i32; 2],
    error_sentinel: &str,
) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("delete from telegram_messages where chat_id = $1 and message_id in (select message_id from voice_transcription_jobs where chat_id = $1 and file_id = 'fixture-voice-file')")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    query("delete from voice_transcription_jobs where chat_id = $1 and file_id = 'fixture-voice-file'")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    for (message_id, status) in message_ids.into_iter().zip(["pending", "failed"]) {
        query("insert into telegram_messages (chat_id, message_id, user_id, has_voice) values ($1, $2, $3, true)")
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .execute(&pool)
            .await?;
        let error = (status == "failed").then_some(error_sentinel);
        query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, error) values ($1, $2, $3, 'fixture-voice-file', 'voice', $4, $5)")
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .bind(status)
            .bind(error)
            .execute(&pool)
            .await?;
    }
    pool.close().await;
    Ok(())
}

async fn seed_long_voice_fixture(
    database: &str,
    chat_id: i64,
    user_id: i64,
    message_id: i32,
    transcript: &str,
) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("delete from telegram_messages where chat_id = $1 and message_id in (select message_id from voice_transcription_jobs where chat_id = $1 and file_id = 'long-voice-fixture')")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    query("delete from voice_transcription_jobs where chat_id = $1 and file_id = 'long-voice-fixture'")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, has_voice) values ($1, $2, $3, 'original voice caption', true)")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .execute(&pool)
        .await?;
    query("update telegram_messages set text = 'edited voice caption', edited_at = now() where chat_id = $1 and message_id = $2")
        .bind(chat_id)
        .bind(message_id)
        .execute(&pool)
        .await?;
    query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, raw_transcript, cleaned_text) values ($1, $2, $3, 'long-voice-fixture', 'voice', 'sent', $4, $4)")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(transcript)
        .execute(&pool)
        .await?;
    pool.close().await;
    Ok(())
}

async fn seed_hidden_voice_fixtures(
    database: &str,
    chat_id: i64,
    user_id: i64,
    message_ids: [i32; 2],
    transcript_markers: &[String; 2],
) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("delete from telegram_messages where chat_id = $1 and message_id in (select message_id from voice_transcription_jobs where chat_id = $1 and file_id = 'hidden-voice-fixture')")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    query("delete from voice_transcription_jobs where chat_id = $1 and file_id = 'hidden-voice-fixture'")
        .bind(chat_id)
        .execute(&pool)
        .await?;
    for (index, (message_id, transcript)) in
        message_ids.into_iter().zip(transcript_markers).enumerate()
    {
        let insert_sql = match index {
            0 => {
                "insert into telegram_messages (chat_id, message_id, user_id, has_voice, spam_marked_at) values ($1, $2, $3, true, now())"
            }
            _ => {
                "insert into telegram_messages (chat_id, message_id, user_id, has_voice, deleted_by_bot_at) values ($1, $2, $3, true, now())"
            }
        };
        query(insert_sql)
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .execute(&pool)
            .await?;
        query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, raw_transcript, cleaned_text) values ($1, $2, $3, 'hidden-voice-fixture', 'voice', 'sent', $4, $4)")
            .bind(chat_id)
            .bind(message_id)
            .bind(user_id)
            .bind(transcript)
            .execute(&pool)
            .await?;
    }
    pool.close().await;
    Ok(())
}

async fn seed_chat_tool_bounds(
    database: &str,
    chat_id: i64,
    user_id: i64,
    second_user_id: i64,
    root_message_id: i32,
) -> Result<ChatToolBoundsFixtures> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    // A previous interrupted run may have exited before its explicit cleanup.
    // These exact labels are private to this disposable integration fixture.
    query("delete from telegram_user_profiles where telegram_user_id in (select user_id from telegram_messages where chat_id = $1 and text = 'bounds resolver fixture')")
        .bind(chat_id).execute(&pool).await?;
    query("delete from telegram_messages where chat_id = $1 and text in ('bounds recent fixture', 'bounds thread fixture', 'bounds interaction fixture', 'bounds resolver fixture')")
        .bind(chat_id).execute(&pool).await?;
    let mut message_ids = Vec::new();
    for _ in 0..60 {
        let message_id = unique_message_id();
        query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'bounds recent fixture')")
            .bind(chat_id).bind(message_id).bind(user_id).execute(&pool).await?;
        message_ids.push(message_id);
    }
    let mut thread_parents = Vec::new();
    for _ in 0..5 {
        let message_id = unique_message_id();
        query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_message_id) values ($1, $2, $3, 'bounds thread fixture', $4)")
            .bind(chat_id).bind(message_id).bind(user_id).bind(root_message_id).execute(&pool).await?;
        message_ids.push(message_id);
        thread_parents.push(message_id);
    }
    for parent_message_id in thread_parents {
        for _ in 0..5 {
            let message_id = unique_message_id();
            query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_message_id) values ($1, $2, $3, 'bounds thread fixture', $4)")
                .bind(chat_id).bind(message_id).bind(user_id).bind(parent_message_id).execute(&pool).await?;
            message_ids.push(message_id);
        }
    }
    for _ in 0..55 {
        let message_id = unique_message_id();
        query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_user_id) values ($1, $2, $3, 'bounds interaction fixture', $4)")
            .bind(chat_id).bind(message_id).bind(user_id).bind(second_user_id).execute(&pool).await?;
        message_ids.push(message_id);
    }
    let lookup_query = format!("bounds-resolve-{}", uuid::Uuid::new_v4());
    let mut lookup_user_ids = Vec::new();
    for _ in 0..12 {
        let lookup_user_id = unique_user_id();
        let message_id = unique_message_id();
        query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, $2)")
            .bind(lookup_user_id)
            .bind(&lookup_query)
            .execute(&pool)
            .await?;
        query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'bounds resolver fixture')")
            .bind(chat_id).bind(message_id).bind(lookup_user_id).execute(&pool).await?;
        lookup_user_ids.push(lookup_user_id);
        message_ids.push(message_id);
    }
    pool.close().await;
    Ok(ChatToolBoundsFixtures {
        message_ids,
        lookup_user_ids,
        lookup_query,
    })
}

async fn seed_instance_data(database: &str, fixture: ScopedInstanceFixture<'_>) -> Result<()> {
    let ScopedInstanceFixture {
        chat_id,
        source_channel_id,
        message_id,
        user_id,
        marker: message,
        chat_note,
        user_note,
    } = fixture;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, $2)")
        .bind(user_id)
        .bind(message)
        .execute(&pool)
        .await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(message)
        .execute(&pool)
        .await?;
    query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, raw_transcript, cleaned_text) values ($1, $2, $3, 'fixture-file-id', 'voice', 'sent', $4, $4)")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(message)
        .execute(&pool)
        .await?;
    query("insert into telegram_message_url_evidence (chat_id, message_id, parser_version, item_index, kind, source, target_sha256, host, display_hint, privacy_sensitive) values ($1, $2, 2, 0, 'url', 'visible_text', $3, 'example.invalid', $4, true)")
        .bind(chat_id)
        .bind(message_id)
        .bind(format!("{:064x}", user_id as u64))
        .bind(format!("https://example.invalid/{message}"))
        .execute(&pool)
        .await?;
    query("insert into telegram_chat_notes (chat_id, note, created_by_user_id) values ($1, $2, 1)")
        .bind(chat_id)
        .bind(chat_note)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_notes (chat_id, telegram_user_id, note, created_by_user_id) values ($1, $2, $3, 1)")
        .bind(chat_id)
        .bind(user_id)
        .bind(user_note)
        .execute(&pool)
        .await?;
    query("insert into telegram_chat_users (chat_id, telegram_user_id, is_spammer, spam_score) values ($1, $2, true, 99)")
        .bind(chat_id)
        .bind(user_id)
        .execute(&pool)
        .await?;
    query("insert into ask_runs (chat_id, command_message_id, requester_user_id, question, status) values ($1, $2, $3, $4, 'completed')")
        .bind(chat_id)
        .bind(message_id)
        .bind(user_id)
        .bind(format!("ask-run-{message}"))
        .execute(&pool)
        .await?;
    let comment_job_id: i64 = query_scalar("insert into post_comment_jobs (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id, cleaned_post_text, status) values ($1, $2, $3, $4, $5, 'pending') returning id")
        .bind(chat_id)
        .bind(message_id)
        .bind(source_channel_id)
        .bind(message_id)
        .bind(message)
        .fetch_one(&pool)
        .await?;
    query("insert into llm_generations (post_comment_job_id, provider, model, prompt, response, final_html) values ($1, 'fixture', 'scope-test', $2, $2, $2)")
        .bind(comment_job_id)
        .bind(format!("llm-generation-{message}"))
        .execute(&pool)
        .await?;
    query("insert into search_runs (post_comment_job_id, status, queries, results) values ($1, 'completed', jsonb_build_array($2::text), jsonb_build_array(jsonb_build_object('title', $2::text)))")
        .bind(comment_job_id)
        .bind(format!("search-run-{message}"))
        .execute(&pool)
        .await?;
    let embedding = format!("[{}]", vec!["0"; 312].join(","));
    query("insert into post_history_entries (post_comment_job_id, source_channel_id, source_message_id, post_text, bot_comment, summary, embedding, status) values ($1, $2, $3, $4, 'fixture comment', $5, $6::vector(312), 'ready')")
        .bind(comment_job_id)
        .bind(source_channel_id)
        .bind(message_id)
        .bind(message)
        .bind(format!("memory-note-{message}"))
        .bind(embedding)
        .execute(&pool)
        .await?;
    Ok(())
}

async fn seed_cross_scope_interaction(
    database: &str,
    foreign_chat_id: i64,
    author_user_id: i64,
    replied_user_id: i64,
) -> Result<i32> {
    let message_id = unique_message_id();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_user_id) values ($1, $2, $3, 'cross-scope interaction marker', $4)")
        .bind(foreign_chat_id)
        .bind(message_id)
        .bind(author_user_id)
        .bind(replied_user_id)
        .execute(&pool)
        .await?;
    pool.close().await;
    Ok(message_id)
}

async fn seed_note_page_data(
    database: &str,
    chat_id: i64,
    user_id: i64,
    marker: &str,
) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;
    for index in 0..20 {
        query("insert into telegram_chat_notes (chat_id, note, created_by_user_id) values ($1, $2, 1)")
            .bind(chat_id)
            .bind(format!("{marker}-chat-note-page-{index:02}"))
            .execute(&pool)
            .await?;
        query("insert into telegram_user_notes (chat_id, telegram_user_id, note, created_by_user_id) values ($1, $2, $3, 1)")
            .bind(chat_id)
            .bind(user_id)
            .bind(format!("{marker}-user-note-page-{index:02}"))
            .execute(&pool)
            .await?;
    }
    pool.close().await;
    Ok(())
}

async fn assert_database_evidence_isolation(
    database_a: &str,
    database_b: &str,
    marker_a: &str,
    marker_b: &str,
) -> Result<()> {
    let pool_a = PgPoolOptions::new()
        .max_connections(1)
        .connect(database_a)
        .await?;
    let pool_b = PgPoolOptions::new()
        .max_connections(1)
        .connect(database_b)
        .await?;
    let evidence_a: i64 = sqlx::query_scalar(
        "select count(*) from telegram_message_url_evidence where display_hint = $1",
    )
    .bind(format!("https://example.invalid/{marker_a}"))
    .fetch_one(&pool_a)
    .await?;
    let evidence_a_in_b: i64 = sqlx::query_scalar(
        "select count(*) from telegram_message_url_evidence where display_hint = $1",
    )
    .bind(format!("https://example.invalid/{marker_a}"))
    .fetch_one(&pool_b)
    .await?;
    let evidence_b: i64 = sqlx::query_scalar(
        "select count(*) from telegram_message_url_evidence where display_hint = $1",
    )
    .bind(format!("https://example.invalid/{marker_b}"))
    .fetch_one(&pool_b)
    .await?;
    let evidence_b_in_a: i64 = sqlx::query_scalar(
        "select count(*) from telegram_message_url_evidence where display_hint = $1",
    )
    .bind(format!("https://example.invalid/{marker_b}"))
    .fetch_one(&pool_a)
    .await?;
    ensure!(evidence_a == 1 && evidence_b == 1);
    ensure!(evidence_a_in_b == 0 && evidence_b_in_a == 0);
    pool_a.close().await;
    pool_b.close().await;
    Ok(())
}

async fn assert_hidden_message_not_visible(
    client: &McpClient,
    user_id: i64,
    message_id: i32,
    marker: &str,
) -> Result<()> {
    let search = call_object(
        client,
        "chat.search_messages",
        json!({"query": marker, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(search["total_count"].as_i64() == Some(0));
    let recent = call_object(
        client,
        "chat.get_recent_messages",
        json!({"user_id": user_id, "limit": 5}),
    )
    .await?;
    ensure!(recent["messages"].as_array().is_some_and(Vec::is_empty));
    let count = call_object(client, "chat.count_messages", json!({"user_id": user_id})).await?;
    ensure!(count["count"].as_i64() == Some(0));
    let message = call_object(
        client,
        "chat.get_message",
        json!({"message_id": message_id}),
    )
    .await?;
    ensure!(message["found"] == false);
    let context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": message_id, "before": 1, "after": 1}),
    )
    .await?;
    ensure!(context["context"].as_array().is_some_and(Vec::is_empty));
    let thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": message_id}),
    )
    .await?;
    ensure!(thread["thread"].as_array().is_some_and(Vec::is_empty));
    Ok(())
}

struct PublicProjectionRegression {
    bot_user_id: i64,
    bot_message_id: i32,
    other_bot_user_id: i64,
    other_bot_message_id: i32,
    via_bot_author_id: i64,
    via_bot_message_id: i32,
    via_bot_reply_author_id: i64,
    voice_message_id: i32,
    sender_chat_message_id: i32,
    missing_profile_message_id: i32,
    auto_forward_message_id: i32,
    manual_forward_user_id: i64,
    manual_forward_message_id: i32,
    spam_user_id: i64,
    spam_message_id: i32,
    deleted_user_id: i64,
    deleted_message_id: i32,
    missing_profile_user_id: i64,
    bot_marker: String,
    other_bot_marker: String,
    via_bot_marker: String,
    transcript_marker: String,
    sender_chat_marker: String,
    missing_profile_marker: String,
    auto_forward_marker: String,
    manual_forward_marker: String,
    spam_marker: String,
    deleted_marker: String,
}

async fn seed_public_message_projection_regression(
    database: &str,
) -> Result<PublicProjectionRegression> {
    let chat_id = -1001932061163_i64;
    let bot_user_id = unique_user_id();
    let bot_message_id = unique_public_fixture_message_id();
    let other_bot_user_id = unique_user_id();
    let other_bot_message_id = unique_public_fixture_message_id();
    let via_bot_author_id = unique_user_id();
    let via_bot_message_id = unique_public_fixture_message_id();
    let via_bot_reply_author_id = unique_user_id();
    let via_bot_reply_message_id = unique_public_fixture_message_id();
    let voice_message_id = unique_public_fixture_message_id();
    let sender_chat_message_id = unique_public_fixture_message_id();
    let missing_profile_user_id = unique_user_id();
    let missing_profile_message_id = unique_public_fixture_message_id();
    let auto_forward_message_id = unique_public_fixture_message_id();
    let manual_forward_user_id = unique_user_id();
    let manual_forward_message_id = unique_public_fixture_message_id();
    let spam_user_id = unique_user_id();
    let spam_message_id = unique_public_fixture_message_id();
    let deleted_user_id = unique_user_id();
    let deleted_message_id = unique_public_fixture_message_id();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let bot_marker = format!("synthetic bot visibility {nonce}");
    let other_bot_marker = format!("synthetic other bot visibility {nonce}");
    let via_bot_marker = format!("synthetic via bot visibility {nonce}");
    let transcript_marker = format!("synthetic voice transcript {nonce}");
    let sender_chat_marker = format!("synthetic sender chat visibility {nonce}");
    let missing_profile_marker = format!("synthetic missing profile visibility {nonce}");
    let auto_forward_marker = format!("synthetic automatic forward visibility {nonce}");
    let manual_forward_marker = format!("synthetic manual forward visibility {nonce}");
    let spam_marker = format!("hidden spam message {nonce}");
    let deleted_marker = format!("hidden deleted message {nonce}");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database)
        .await?;

    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic bot', true)")
        .bind(bot_user_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic second bot', true)")
        .bind(other_bot_user_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic via-bot author', false)")
        .bind(via_bot_author_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic via-bot replier', false)")
        .bind(via_bot_reply_author_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_user_profiles (telegram_user_id, first_name, is_bot) values ($1, 'synthetic manual forward author', false)")
        .bind(manual_forward_user_id)
        .execute(&pool)
        .await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, via_bot_id) values ($1, $2, $3, $4, $3)")
        .bind(chat_id).bind(bot_message_id).bind(bot_user_id).bind(&bot_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)")
        .bind(chat_id).bind(other_bot_message_id).bind(other_bot_user_id).bind(&other_bot_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, via_bot_id, text) values ($1, $2, $3, $4, $5)")
        .bind(chat_id).bind(via_bot_message_id).bind(via_bot_author_id).bind(other_bot_user_id).bind(&via_bot_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_message_id, reply_to_user_id) values ($1, $2, $3, 'synthetic reply to via-bot author', $4, $5)")
        .bind(chat_id).bind(via_bot_reply_message_id).bind(via_bot_reply_author_id).bind(via_bot_message_id).bind(via_bot_author_id)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, has_voice) values ($1, $2, $3, true)")
        .bind(chat_id).bind(voice_message_id).bind(bot_user_id)
        .execute(&pool).await?;
    query("insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status, cleaned_text, raw_transcript) values ($1, $2, $3, 'synthetic-file-id', 'voice', 'sent', $4, $4)")
        .bind(chat_id).bind(voice_message_id).bind(bot_user_id).bind(&transcript_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, sender_chat_id, text) values ($1, $2, -1007770001, $3)")
        .bind(chat_id).bind(sender_chat_message_id).bind(&sender_chat_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, reply_to_message_id, reply_to_user_id) values ($1, $2, $3, $4, $5, $6)")
        .bind(chat_id).bind(missing_profile_message_id).bind(missing_profile_user_id).bind(&missing_profile_marker).bind(voice_message_id).bind(bot_user_id)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, source_channel_id, is_automatic_forward, is_forwarded, text) values ($1, $2, -1003330001, true, true, $3)")
        .bind(chat_id).bind(auto_forward_message_id).bind(&auto_forward_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, is_forwarded, text) values ($1, $2, $3, true, $4)")
        .bind(chat_id).bind(manual_forward_message_id).bind(manual_forward_user_id).bind(&manual_forward_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, spam_marked_at) values ($1, $2, $3, $4, now())")
        .bind(chat_id).bind(spam_message_id).bind(spam_user_id).bind(&spam_marker)
        .execute(&pool).await?;
    query("insert into telegram_messages (chat_id, message_id, user_id, text, deleted_by_bot_at) values ($1, $2, $3, $4, now())")
        .bind(chat_id).bind(deleted_message_id).bind(deleted_user_id).bind(&deleted_marker)
        .execute(&pool).await?;
    pool.close().await;

    Ok(PublicProjectionRegression {
        bot_user_id,
        bot_message_id,
        other_bot_user_id,
        other_bot_message_id,
        via_bot_author_id,
        via_bot_message_id,
        via_bot_reply_author_id,
        voice_message_id,
        sender_chat_message_id,
        missing_profile_message_id,
        auto_forward_message_id,
        manual_forward_user_id,
        manual_forward_message_id,
        spam_user_id,
        spam_message_id,
        deleted_user_id,
        deleted_message_id,
        missing_profile_user_id,
        bot_marker,
        other_bot_marker,
        via_bot_marker,
        transcript_marker,
        sender_chat_marker,
        missing_profile_marker,
        auto_forward_marker,
        manual_forward_marker,
        spam_marker,
        deleted_marker,
    })
}

fn unique_user_id() -> i64 {
    let bytes = uuid::Uuid::new_v4();
    let mut id_bytes = [0_u8; 8];
    id_bytes[1..].copy_from_slice(&bytes.as_bytes()[..7]);
    i64::from_be_bytes(id_bytes).max(1)
}

fn unique_message_id() -> i32 {
    let bytes = uuid::Uuid::new_v4();
    i32::from_be_bytes([
        0,
        bytes.as_bytes()[0],
        bytes.as_bytes()[1],
        bytes.as_bytes()[2],
    ])
    .max(1)
}

type OutputFieldTypes<'a> = (
    &'a [&'a str],
    &'a [&'a str],
    &'a [&'a str],
    &'a [&'a str],
    &'a [&'a str],
);

fn unique_public_fixture_message_id() -> i32 {
    let bytes = uuid::Uuid::new_v4();
    let offset = u32::from_be_bytes([
        0,
        bytes.as_bytes()[0],
        bytes.as_bytes()[1],
        bytes.as_bytes()[2],
    ]);
    2_000_000_000 + (offset % 100_000_000) as i32
}

async fn assert_instance_reads(
    client: &McpClient,
    marker: &str,
    user_id: i64,
    chat_note: &str,
    user_note: &str,
) -> Result<()> {
    for (tool, arguments) in [
        ("notes.list_chat", json!({"limit": 0})),
        ("notes.list_chat", json!({"cursor": "not-a-cursor"})),
        (
            "notes.list_user",
            json!({"telegram_user_id": user_id, "limit": 21}),
        ),
        (
            "notes.list_user",
            json!({"telegram_user_id": user_id, "cursor": "not-a-cursor"}),
        ),
    ] {
        ensure!(
            client.call(tool, arguments).await.is_err(),
            "{tool} must return a typed tool error for an invalid page boundary"
        );
    }
    for arguments in [
        json!({"query": " "}),
        json!({"query": "x".repeat(257)}),
        json!({"limit": 201}),
        json!({"cursor": "invalid"}),
        json!({"message_id": 1}),
    ] {
        ensure!(
            client.call("memory.list_notes", arguments).await.is_err(),
            "memory.list_notes must reject invalid content-list boundaries"
        );
    }
    let search = call_object(
        client,
        "chat.search_messages",
        json!({"query": marker, "match_mode": "literal", "limit": 5}),
    )
    .await
    .context("community marker search")?;
    ensure!(search["total_count"].as_i64() == Some(1));
    ensure!(search["messages"][0]["text"] == marker);
    let transcript = call_object(
        client,
        "voice.list_transcripts",
        json!({"query": marker, "limit": 5}),
    )
    .await
    .context("community transcript lookup")?;
    ensure!(
        transcript["rows"]
            .as_array()
            .is_some_and(|rows| { rows.iter().any(|row| row["raw_transcript"] == marker) }),
        "community transcript must be visible within its configured chat scope"
    );
    let profile = call_object(
        client,
        "chat.get_user_profile",
        json!({"telegram_user_id": user_id}),
    )
    .await
    .context("community user profile lookup")?;
    ensure!(profile["found"] == true);
    let chat_notes = collect_note_pages(client, "notes.list_chat", json!({}))
        .await
        .context("community chat notes lookup")?;
    ensure!(
        chat_notes["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().any(|note| note["note"] == chat_note))
    );
    let user_notes = collect_note_pages(
        client,
        "notes.list_user",
        json!({"telegram_user_id": user_id}),
    )
    .await
    .context("community user notes lookup")?;
    ensure!(
        user_notes["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().any(|note| note["note"] == user_note))
    );
    for (result, suffix) in [
        (&chat_notes, "chat-note-page-"),
        (&user_notes, "user-note-page-"),
    ] {
        let pages = result["notes"]
            .as_array()
            .context("notes must be an array")?;
        let prefix = format!("{marker}-{suffix}");
        let marker_notes = pages
            .iter()
            .filter(|note| {
                note["note"]
                    .as_str()
                    .is_some_and(|text| text.starts_with(&prefix))
            })
            .count();
        ensure!(
            marker_notes == 20,
            "all seeded note-page rows must be retrievable"
        );
    }
    Ok(())
}

async fn assert_chat_tool_bounds(
    client: &McpClient,
    marker: &str,
    user_id: i64,
    second_user_id: i64,
    message_id: i32,
    fixtures: &ChatToolBoundsFixtures,
) -> Result<()> {
    for (tool, arguments) in [
        ("chat.search_messages", json!({"query": " ", "limit": 1})),
        (
            "chat.search_messages",
            json!({"query": marker, "match_mode": "literal", "offset": 10_001}),
        ),
        (
            "chat.get_user_interactions",
            json!({"first_user_id": user_id, "second_user_id": user_id}),
        ),
        (
            "chat.count_messages",
            json!({"date_from": "not-a-timestamp"}),
        ),
        ("chat.resolve_user", json!({})),
        ("chat.resolve_user", json!({"query": " "})),
        ("chat.count_word_occurrences", json!({"query": " "})),
    ] {
        ensure!(
            client.call(tool, arguments).await.is_err(),
            "{tool} must reject invalid input before querying the database"
        );
    }

    let count = call_object(client, "chat.count_messages", json!({"user_id": user_id})).await?;
    ensure!(count["count"].as_i64().is_some_and(|value| value >= 0));

    for boundary_id in [i32::MIN, i32::MAX] {
        let message = call_object(
            client,
            "chat.get_message",
            json!({"message_id": boundary_id}),
        )
        .await?;
        ensure!(message["found"] == false);
        let thread = call_object(
            client,
            "chat.get_reply_thread",
            json!({"message_id": boundary_id}),
        )
        .await?;
        ensure!(thread["thread"].as_array().is_some_and(Vec::is_empty));
    }

    let search = call_object(
        client,
        "chat.search_messages",
        json!({"query": marker, "match_mode": "literal", "limit": i64::MAX}),
    )
    .await?;
    ensure!(
        search["messages"]
            .as_array()
            .is_some_and(|rows| rows.len() <= 50),
        "chat.search_messages must clamp its response page to 50 rows"
    );

    let batch = call_object(
        client,
        "chat.search_messages_batch",
        json!({"queries": [marker, "different-scope-marker"], "match_mode": "literal", "limit_per_query": i64::MAX}),
    )
    .await?;
    ensure!(
        batch["results"]
            .as_array()
            .is_some_and(|results| results.iter().all(|result| {
                result["messages"]
                    .as_array()
                    .is_some_and(|rows| rows.len() <= 5)
            })),
        "batch search must clamp each query to five rows"
    );

    let recent = call_object(
        client,
        "chat.get_recent_messages",
        json!({"user_id": user_id, "limit": i64::MAX}),
    )
    .await?;
    ensure!(
        recent["messages"]
            .as_array()
            .is_some_and(|rows| rows.len() == 50),
        "chat.get_recent_messages must clamp its page to 50 rows"
    );

    let context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": message_id, "before": i64::MAX, "after": i64::MAX}),
    )
    .await?;
    ensure!(
        context["context"]
            .as_array()
            .is_some_and(|rows| rows.len() <= 11),
        "message context must cap each side at five neighbors"
    );

    let thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": message_id}),
    )
    .await?;
    ensure!(
        thread["thread"]
            .as_array()
            .is_some_and(|rows| rows.len() == 20),
        "reply thread must remain within its 20-row output cap"
    );

    let interactions = call_object(
        client,
        "chat.get_user_interactions",
        json!({"first_user_id": user_id, "second_user_id": second_user_id, "limit": i64::MAX}),
    )
    .await?;
    ensure!(
        interactions["interactions"]
            .as_array()
            .is_some_and(|rows| rows.len() == 50),
        "user interactions must clamp to 50 rows"
    );

    let profile = call_object(
        client,
        "chat.get_user_profile",
        json!({"telegram_user_id": i64::MAX}),
    )
    .await?;
    ensure!(profile["found"] == false);
    let resolved = call_object(
        client,
        "chat.resolve_user",
        json!({"query": fixtures.lookup_query}),
    )
    .await?;
    ensure!(
        resolved["users"]
            .as_array()
            .is_some_and(|rows| rows.len() == 10),
        "user resolution must return at most ten rows"
    );
    Ok(())
}

async fn assert_voice_statuses_and_redaction(
    client: &McpClient,
    raw_client: &mut rmcp::service::RunningService<rmcp::RoleClient, ()>,
    message_ids: [i32; 2],
    error_sentinel: &str,
) -> Result<()> {
    for (message_id, expected_status) in message_ids.into_iter().zip(["pending", "failed"]) {
        let result = call_object(
            client,
            "voice.list_transcripts",
            json!({"message_id": message_id, "limit": 1}),
        )
        .await?;
        let rows = result["rows"]
            .as_array()
            .context("voice rows must be an array")?;
        ensure!(
            rows.len() == 1,
            "each voice status fixture must be addressable by message ID"
        );
        let row = &rows[0];
        ensure!(row["status"] == expected_status);
        ensure!(row["raw_transcript"].is_null() && row["cleaned_text"].is_null());
        ensure!(
            row["error"].is_null(),
            "internal voice worker error must be redacted"
        );
        ensure!(!result.to_string().contains(error_sentinel));

        let direct = raw_mcp_call(
            raw_client,
            "db.select",
            json!({
                "table": "voice_transcription_jobs",
                "columns": ["message_id", "status", "raw_transcript", "cleaned_text", "error"],
                "filters": [{"column": "message_id", "op": "eq", "value": message_id}],
                "limit": 1
            }),
        )
        .await?;
        let direct_rows = direct["rows"]
            .as_array()
            .context("direct voice rows must be an array")?;
        ensure!(direct_rows.len() == 1);
        ensure!(direct_rows[0]["status"] == expected_status);
        ensure!(direct_rows[0]["error"].is_null());
        ensure!(!direct.to_string().contains(error_sentinel));
    }

    let search = call_object(
        client,
        "chat.search_messages",
        json!({"query": error_sentinel, "match_mode": "literal", "limit": 5}),
    )
    .await?;
    ensure!(search["total_count"].as_i64() == Some(0));
    ensure!(!search.to_string().contains(error_sentinel));
    Ok(())
}

async fn assert_long_voice_transcript(
    client: &McpClient,
    raw_client: &mut rmcp::service::RunningService<rmcp::RoleClient, ()>,
    message_id: i32,
    transcript: &str,
    unique_tail: &str,
) -> Result<()> {
    let page = call_object(
        client,
        "voice.list_transcripts",
        json!({"message_id": message_id, "limit": 1}),
    )
    .await?;
    let rows = page["rows"]
        .as_array()
        .context("voice rows must be an array")?;
    ensure!(rows.len() == 1);
    let row = &rows[0];
    ensure!(row["status"] == "sent");
    ensure!(
        row["raw_transcript"]
            .as_str()
            .is_some_and(|text| { text.chars().count() == 8_192 && text.ends_with('…') })
    );
    ensure!(
        row["_truncated_fields"].as_array().is_some_and(|fields| {
            fields.iter().any(|field| field == "raw_transcript")
                && fields.iter().any(|field| field == "cleaned_text")
        }),
        "truncation of a long transcript must be explicit"
    );
    let job_id = row["id"].as_i64().context("voice job ID must be present")?;
    let search = call_object(
        client,
        "chat.search_messages",
        json!({"query": unique_tail, "match_mode": "literal", "limit": 1}),
    )
    .await?;
    ensure!(search["total_count"].as_i64() == Some(1));
    ensure!(search["messages"][0]["message_id"] == message_id);
    ensure!(search["messages"][0]["text"] == "edited voice caption");
    let direct = call_object(
        client,
        "chat.get_message",
        json!({"message_id": message_id}),
    )
    .await?;
    ensure!(direct["found"] == true);
    ensure!(direct["message"]["text"] == "edited voice caption");
    ensure!(direct["message"]["transcription"].is_string());

    let mut recovered = String::new();
    let mut offset = 0_i64;
    let mut revision: Option<String> = None;
    loop {
        let mut arguments = json!({
            "table": "voice_transcription_jobs",
            "column": "raw_transcript",
            "key": {"id": job_id},
            "offset": offset,
            "limit": 12_000
        });
        if let Some(value) = &revision {
            arguments["revision"] = Value::String(value.clone());
        }
        let chunk = raw_mcp_call(raw_client, "db.read_text", arguments).await?;
        ensure!(chunk["found"] == true);
        if revision.is_none() {
            revision = Some(
                chunk["revision"]
                    .as_str()
                    .context("first transcript page must include its revision")?
                    .to_owned(),
            );
        }
        recovered.push_str(
            chunk["text"]
                .as_str()
                .context("transcript page text must be present")?,
        );
        if chunk["has_more"] == false {
            break;
        }
        offset = chunk["next_offset"]
            .as_i64()
            .context("continued transcript page must include next_offset")?;
    }
    ensure!(
        recovered == transcript,
        "full transcript must be recoverable exactly"
    );
    Ok(())
}

async fn assert_hidden_voice_transcripts_are_inaccessible(
    client: &McpClient,
    raw_client: &mut rmcp::service::RunningService<rmcp::RoleClient, ()>,
    message_ids: [i32; 2],
    transcript_markers: &[String; 2],
) -> Result<()> {
    for (message_id, marker) in message_ids.into_iter().zip(transcript_markers) {
        let transcript_page = call_object(
            client,
            "voice.list_transcripts",
            json!({"message_id": message_id, "limit": 1}),
        )
        .await?;
        ensure!(
            transcript_page["rows"]
                .as_array()
                .is_some_and(Vec::is_empty),
            "hidden source {message_id} remained visible in voice.list_transcripts: {transcript_page}"
        );
        ensure!(!transcript_page.to_string().contains(marker));

        let direct = raw_mcp_call(
            raw_client,
            "db.select",
            json!({
                "table": "voice_transcription_jobs",
                "columns": ["message_id", "raw_transcript"],
                "filters": [{"column": "message_id", "op": "eq", "value": message_id}],
                "limit": 1
            }),
        )
        .await?;
        ensure!(direct["rows"].as_array().is_some_and(Vec::is_empty));
        ensure!(!direct.to_string().contains(marker));

        let search = call_object(
            client,
            "chat.search_messages",
            json!({"query": marker, "match_mode": "literal", "limit": 1}),
        )
        .await?;
        ensure!(search["total_count"].as_i64() == Some(0));
        ensure!(!search.to_string().contains(marker));
    }
    Ok(())
}

async fn assert_instance_hides(client: &McpClient, fixture: ForeignScopeFixture<'_>) -> Result<()> {
    let ForeignScopeFixture {
        marker,
        message_id: foreign_message_id,
        user_id,
        interaction_first_user_id,
        interaction_second_user_id,
        chat_note,
        user_note,
    } = fixture;
    let search = call_object(
        client,
        "chat.search_messages",
        json!({"query": marker, "match_mode": "literal", "limit": 5}),
    )
    .await
    .context("foreign marker search")?;
    ensure!(search["total_count"].as_i64() == Some(0));
    let transcript = call_object(
        client,
        "voice.list_transcripts",
        json!({"query": marker, "limit": 5}),
    )
    .await
    .context("foreign transcript lookup")?;
    ensure!(
        transcript["rows"].as_array().is_some_and(Vec::is_empty),
        "voice.list_transcripts must not return a transcript from another chat"
    );
    ensure!(
        !transcript.to_string().contains(marker),
        "foreign transcript marker must not leak through the MCP result"
    );
    let recent = call_object(
        client,
        "chat.get_recent_messages",
        json!({"user_id": user_id, "limit": 5}),
    )
    .await
    .context("foreign user recent-message lookup")?;
    ensure!(
        recent["messages"].as_array().is_some_and(Vec::is_empty),
        "foreign user must not appear in recent-message lookup"
    );
    let count = call_object(client, "chat.count_messages", json!({"user_id": user_id}))
        .await
        .context("foreign user count lookup")?;
    ensure!(
        count["count"].as_i64() == Some(0),
        "foreign user must not affect message counts"
    );
    let direct = call_object(
        client,
        "chat.get_message",
        json!({"message_id": foreign_message_id}),
    )
    .await
    .context("foreign direct-message lookup")?;
    ensure!(
        direct["found"] == false,
        "foreign direct-get ID must not resolve"
    );
    let context = call_object(
        client,
        "chat.get_message_context",
        json!({"message_id": foreign_message_id, "before": 1, "after": 1}),
    )
    .await
    .context("foreign context lookup")?;
    ensure!(
        context["context"].as_array().is_some_and(Vec::is_empty),
        "foreign message ID must not reveal neighboring context"
    );
    let thread = call_object(
        client,
        "chat.get_reply_thread",
        json!({"message_id": foreign_message_id}),
    )
    .await
    .context("foreign reply-thread lookup")?;
    ensure!(
        thread["thread"].as_array().is_some_and(Vec::is_empty),
        "foreign message ID must not reveal a reply thread"
    );
    let profile = call_object(
        client,
        "chat.get_user_profile",
        json!({"telegram_user_id": user_id}),
    )
    .await
    .context("foreign user profile lookup")?;
    ensure!(profile["found"] == false);
    let resolved = call_object(
        client,
        "chat.resolve_user",
        json!({"telegram_user_id": user_id}),
    )
    .await
    .context("foreign user resolution")?;
    ensure!(
        resolved["users"].as_array().is_some_and(Vec::is_empty),
        "foreign user must not appear in chat.resolve_user"
    );
    let word_count = call_object(
        client,
        "chat.count_word_occurrences",
        json!({"query": marker, "user_id": user_id}),
    )
    .await
    .context("foreign user word count")?;
    ensure!(
        word_count["count"].as_i64() == Some(0)
            && word_count["matching_messages"].as_i64() == Some(0),
        "foreign user messages must not contribute to word counts"
    );
    let batch = call_object(
        client,
        "chat.search_messages_batch",
        json!({"queries": [marker], "match_mode": "literal", "user_id": user_id, "limit_per_query": 5}),
    )
    .await
    .context("foreign user batch search")?;
    ensure!(
        batch["results"].as_array().is_some_and(|results| {
            results.iter().all(|result| {
                result["messages"].as_array().is_some_and(Vec::is_empty)
                    && result["total_count"].as_i64() == Some(0)
            })
        }),
        "foreign user messages must not appear in batch search"
    );
    let interactions = call_object(
        client,
        "chat.get_user_interactions",
        json!({"first_user_id": interaction_first_user_id, "second_user_id": interaction_second_user_id, "limit": 5}),
    )
    .await
    .context("foreign user interaction lookup")?;
    ensure!(
        interactions["interactions"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "cross-scope reply interaction must not be visible"
    );
    let chat_notes = collect_note_pages(client, "notes.list_chat", json!({}))
        .await
        .context("foreign chat notes lookup")?;
    ensure!(
        chat_notes["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().all(|note| note["note"] != chat_note))
    );
    let user_notes = collect_note_pages(
        client,
        "notes.list_user",
        json!({"telegram_user_id": user_id}),
    )
    .await
    .context("foreign user notes lookup")?;
    ensure!(
        user_notes["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().all(|note| note["note"] != user_note))
    );
    ensure!(
        chat_notes["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().all(|note| {
                !note["note"]
                    .as_str()
                    .is_some_and(|value| value.starts_with(&format!("{marker}-chat-note-page-")))
            })),
        "hostile foreign chat-note pages must remain hidden"
    );
    ensure!(
        user_notes["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().all(|note| {
                !note["note"]
                    .as_str()
                    .is_some_and(|value| value.starts_with(&format!("{marker}-user-note-page-")))
            })),
        "hostile foreign user-note pages must remain hidden"
    );
    Ok(())
}

async fn collect_note_pages(client: &McpClient, tool: &str, mut arguments: Value) -> Result<Value> {
    let mut cursor: Option<String> = None;
    let mut notes = Vec::new();
    let mut ids = BTreeSet::new();
    for _ in 0..256 {
        let object = arguments
            .as_object_mut()
            .context("note-page arguments must be an object")?;
        object.insert("limit".into(), json!(20));
        if let Some(cursor) = &cursor {
            object.insert("cursor".into(), json!(cursor));
        } else {
            object.remove("cursor");
        }
        let page = call_object(client, tool, arguments.clone()).await?;
        let rows = page["notes"]
            .as_array()
            .context("notes page must contain an array")?;
        for note in rows {
            let id = note["id"].as_i64().context("note id must be an integer")?;
            ensure!(
                ids.insert(id),
                "note pagination must not repeat a primary key"
            );
            notes.push(note.clone());
        }
        let has_more = page["has_more"]
            .as_bool()
            .context("has_more must be boolean")?;
        let next_cursor = page["next_cursor"].as_str().map(ToOwned::to_owned);
        ensure!(
            has_more == next_cursor.is_some(),
            "has_more and next_cursor must agree"
        );
        if !has_more {
            return Ok(json!({"notes": notes}));
        }
        ensure!(
            rows.len() == 20,
            "a full note page must be returned when has_more is true"
        );
        ensure!(next_cursor != cursor, "note pagination cursor must advance");
        cursor = next_cursor;
    }
    bail!("note pagination exceeded the fixture's 256-page safety bound")
}

async fn assert_scoped_semantic_tool_rows(
    client: &mut rmcp::service::RunningService<rmcp::RoleClient, ()>,
    marker: &str,
    user_id: i64,
    should_be_visible: bool,
) -> Result<()> {
    for (tool, expected) in [
        ("ask.list_runs", format!("ask-run-{marker}")),
        ("llm.list_generations", format!("llm-generation-{marker}")),
        ("search.list_runs", format!("search-run-{marker}")),
    ] {
        let result = raw_mcp_call(client, tool, json!({})).await?;
        ensure!(
            result.to_string().contains(&expected) == should_be_visible,
            "{tool} scope result mismatch for fixture visibility={should_be_visible}"
        );
    }
    let memory = raw_mcp_call(
        client,
        "memory.list_notes",
        json!({"query":format!("memory-note-{marker}"),"limit":5}),
    )
    .await?;
    ensure!(
        memory
            .to_string()
            .contains(&format!("memory-note-{marker}"))
            == should_be_visible,
        "memory.list_notes scope result mismatch for fixture visibility={should_be_visible}"
    );
    let spammers = raw_mcp_call(client, "moderation.list_spammers", json!({})).await?;
    ensure!(
        spammers.to_string().contains(&user_id.to_string()) == should_be_visible,
        "moderation.list_spammers scope result mismatch for fixture visibility={should_be_visible}"
    );
    Ok(())
}

async fn restore_example_scope(database: &str) -> Result<()> {
    let example =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config/llm_profiles.toml.example");
    let output = provision_instance_to_scope(database, &example, true).await?;
    ensure!(
        output.status.success(),
        "cannot restore test DB scope: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
