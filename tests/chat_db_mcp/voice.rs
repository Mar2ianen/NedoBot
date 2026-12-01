use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_timeout};
use crate::support::fixtures::{unique_public_fixture_message_id, unique_user_id};
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::transport::TokioChildProcess;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use sqlx::query_scalar;
use std::collections::BTreeSet;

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
use rmcp::ServiceExt;
