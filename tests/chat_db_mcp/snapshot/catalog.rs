use crate::support::assertions::schema_invalid_type_cases;
use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_snapshot_timeout};
use crate::support::oracle::{
    differing_json_paths, json_key_types, json_shape_summary, key_column_match_counts,
    public_view_fingerprints, quote_test_identifier, sorted_key_set, sql_oracle_public_rows,
};
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::time::Duration;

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
        // Scenario phase: prove every public tool accepts a representative valid call.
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
        // Scenario phase: reject malformed inputs before checking snapshot rows.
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
        // Scenario phase: enumerate every reviewed view and compare MCP pages to SQL.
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

        // Scenario phase: verify read-only fingerprints and close both resources.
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
use rmcp::ServiceExt;
