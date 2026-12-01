use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_timeout};
use crate::support::fixtures::{unique_public_fixture_message_id, unique_user_id};
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use sqlx::query_scalar;
use std::collections::BTreeSet;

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
use rmcp::ServiceExt;
