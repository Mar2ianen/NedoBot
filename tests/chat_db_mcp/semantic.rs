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
use rmcp::ServiceExt;
