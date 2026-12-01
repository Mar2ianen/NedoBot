use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::MCP_TEST_ENV_LOCK;
use crate::support::fixtures::{unique_public_fixture_message_id, unique_user_id};
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use std::collections::BTreeSet;
use std::time::Duration;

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
use rmcp::ServiceExt;
