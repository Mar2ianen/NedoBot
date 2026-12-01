use crate::support::client::{call_object, raw_mcp_call};
use crate::support::fixtures::{ChatToolBoundsFixtures, ForeignScopeFixture};
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use serde_json::Value;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use std::collections::BTreeSet;
use tg_ai_bot_teloxide::features::ask::mcp_client::McpClient;

pub(crate) fn value_with_wrong_json_type(schema: &Value) -> Option<Value> {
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

pub(crate) fn schema_invalid_type_cases(
    schema: &serde_json::Map<String, Value>,
) -> Vec<(String, Value)> {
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

pub(crate) fn assert_chat_message_json(message: &Value) -> Result<()> {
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

pub(crate) fn safe_telegram_entity_projection(raw_json: &Value, field: &str) -> Vec<Value> {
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

pub(crate) fn safe_poll_entity_projection(raw_json: Option<&Value>) -> Vec<Value> {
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

pub(crate) fn safe_poll_media_attachment_count(media: Option<&Value>) -> usize {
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

pub(crate) fn generated_invalid_filter_value(pg_type: &str) -> Option<Value> {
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

pub(crate) async fn assert_database_evidence_isolation(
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

pub(crate) async fn assert_hidden_message_not_visible(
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

pub(crate) type OutputFieldTypes<'a> = (
    &'a [&'a str],
    &'a [&'a str],
    &'a [&'a str],
    &'a [&'a str],
    &'a [&'a str],
);

pub(crate) async fn assert_instance_reads(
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

pub(crate) async fn assert_chat_tool_bounds(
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

pub(crate) async fn assert_voice_statuses_and_redaction(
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

pub(crate) async fn assert_long_voice_transcript(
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

pub(crate) async fn assert_hidden_voice_transcripts_are_inaccessible(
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

pub(crate) async fn assert_instance_hides(
    client: &McpClient,
    fixture: ForeignScopeFixture<'_>,
) -> Result<()> {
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

pub(crate) async fn collect_note_pages(
    client: &McpClient,
    tool: &str,
    mut arguments: Value,
) -> Result<Value> {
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

pub(crate) async fn assert_scoped_semantic_tool_rows(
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
