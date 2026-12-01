use crate::support::assertions::{OutputFieldTypes, assert_chat_message_json};
use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_snapshot_timeout};
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use teloxide::types::Message;
use teloxide::types::MessageKind;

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
use rmcp::ServiceExt;
