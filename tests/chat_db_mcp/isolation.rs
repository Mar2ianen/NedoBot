use crate::support::assertions::{
    assert_chat_tool_bounds, assert_database_evidence_isolation,
    assert_hidden_voice_transcripts_are_inaccessible, assert_instance_hides, assert_instance_reads,
    assert_long_voice_transcript, assert_scoped_semantic_tool_rows,
    assert_voice_statuses_and_redaction,
};
use crate::support::client::{
    assert_raw_tool_scope_rejects_without_echo, call_object, raw_mcp_call,
};
use crate::support::environment::{
    MCP_TEST_ENV_LOCK, TWO_INSTANCE_TIMEOUT, TestEnvironmentRestore,
};
use crate::support::fixtures::{
    ForeignScopeFixture, ScopedInstanceFixture, config_for_instance, generate_manifest,
    provision_instance, provision_instance_to_scope, restore_example_scope, seed_chat_tool_bounds,
    seed_cross_scope_interaction, seed_hidden_voice_fixtures, seed_instance_data,
    seed_long_voice_fixture, seed_note_page_data, seed_voice_status_fixtures, unique_message_id,
    unique_user_id, write_instance_profile,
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
use tg_ai_bot_teloxide::features::ask::mcp_client::McpClient;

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
use rmcp::ServiceExt;
