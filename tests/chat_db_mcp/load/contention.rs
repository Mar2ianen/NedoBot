use crate::support::client::manifest_path;
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_snapshot_timeout};
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use axum::Router;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;
use rmcp::transport::streamable_http_server::StreamableHttpService;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use serde_json::Value;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::query;
use sqlx::query_scalar;
use std::time::Duration;
use std::time::Instant;
use tg_ai_bot_teloxide::mcp::server::ChatMcpServer;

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
use rmcp::ServiceExt;
