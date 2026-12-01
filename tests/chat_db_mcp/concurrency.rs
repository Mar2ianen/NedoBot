use crate::support::client::manifest_path;
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use std::time::Duration;
use std::time::Instant;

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
