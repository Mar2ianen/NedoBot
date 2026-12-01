use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{
    MCP_TEST_ENV_LOCK, TestEnvironmentRestore, within_snapshot_timeout,
};
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::model::CallToolRequest;
use rmcp::model::CallToolRequestParams;
use rmcp::model::ClientRequest;
use rmcp::service::PeerRequestOptions;
use rmcp::service::ServiceError;
use rmcp::transport::TokioChildProcess;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use std::collections::BTreeMap;
use std::time::Duration;
use std::time::Instant;

#[cfg(target_os = "linux")]
fn linux_process_rss_and_cpu_ticks(pid: u32) -> Option<(u64, u64)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let rss_bytes = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The comm field is parenthesized and may contain spaces, so parse the
    // remaining fields only after its final closing parenthesis.
    let fields = stat
        .get(stat.rfind(')')?.checked_add(2)?..)?
        .split_whitespace();
    let fields = fields.collect::<Vec<_>>();
    let user_ticks = fields.get(11)?.parse::<u64>().ok()?;
    let system_ticks = fields.get(12)?.parse::<u64>().ok()?;
    Some((rss_bytes, user_ticks.saturating_add(system_ticks)))
}

#[cfg(target_os = "linux")]
fn linux_clock_ticks_per_second() -> Result<u64> {
    let output = std::process::Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .context("read Linux process CPU clock rate")?;
    ensure!(output.status.success(), "getconf CLK_TCK must succeed");
    let ticks = String::from_utf8(output.stdout)?.trim().parse::<u64>()?;
    ensure!(ticks > 0, "Linux CPU clock rate must be positive");
    Ok(ticks)
}

#[ignore = "requires a local migrated public snapshot or disposable PostgreSQL database"]
#[tokio::test]
async fn bounded_public_snapshot_mcp_reads_report_latency_percentiles() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::{sync::Barrier, task::JoinSet};

    const CLIENTS: usize = 4;
    const ITERATIONS: usize = 5;
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    let _restore_env =
        TestEnvironmentRestore::capture(&["LLM_PROFILES_PATH", "ASK_DATABASE_URL", "MCP_MANIFEST"]);
    within_snapshot_timeout("bounded public snapshot workload", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL must point to a migrated local database");
        let snapshot_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await?;
        let fixtures = sqlx::query_as::<_, (i64, i32)>(
            "select distinct on (user_id) user_id, message_id from mcp_public.telegram_messages where chat_id = $1 and user_id is not null and message_id > 0 and deleted_by_bot_at is null and spam_marked_at is null order by user_id, message_id desc limit $2",
        )
        .bind(-1001932061163_i64)
        .bind(CLIENTS as i64)
        .fetch_all(&snapshot_pool)
        .await?;
        ensure!(
            !fixtures.is_empty(),
            "local database must contain at least one public message from a user"
        );
        snapshot_pool.close().await;
        let fixtures = (0..CLIENTS)
            .map(|index| fixtures[index % fixtures.len()])
            .collect::<Vec<_>>();
        unsafe {
            std::env::set_var("ASK_DATABASE_URL", &database_url);
            std::env::set_var("MCP_MANIFEST", manifest_path());
        }

        let mut clients = Vec::with_capacity(CLIENTS);
        let mut application_pids = Vec::with_capacity(CLIENTS);
        for _ in 0..CLIENTS {
            let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
            command
                .env_clear()
                .env("ASK_DATABASE_URL", &database_url)
                .env("MCP_MANIFEST", manifest_path())
                .env("MCP_INSTANCE_ID", "nedonews")
                .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
                .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
            let transport = TokioChildProcess::new(command)?;
            if let Some(pid) = transport.id() {
                application_pids.push(pid);
            }
            clients.push(().serve(transport).await?);
        }
        ensure!(
            application_pids.len() == CLIENTS,
            "must capture each MCP child process ID for Linux resource sampling"
        );
        #[cfg(target_os = "linux")]
        let cpu_ticks_per_second = linux_clock_ticks_per_second()?;
        #[cfg(target_os = "linux")]
        let initial_process_metrics = application_pids
            .iter()
            .filter_map(|pid| {
                linux_process_rss_and_cpu_ticks(*pid)
                    .map(|(rss, cpu)| (*pid, (rss, cpu, cpu)))
            })
            .collect::<BTreeMap<_, _>>();
        #[cfg(target_os = "linux")]
        ensure!(
            initial_process_metrics.len() == CLIENTS,
            "must read /proc process metrics for every MCP child before the workload"
        );

        let observer_options = database_url
            .parse::<sqlx::postgres::PgConnectOptions>()?
            .application_name("nedobot-mcp-audit-observer");
        let observer_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(observer_options)
            .await?;
        let stop_pool_sampler = std::sync::Arc::new(AtomicBool::new(false));
        let sampler_stop = stop_pool_sampler.clone();
        let sampler_pool = observer_pool.clone();
        #[cfg(target_os = "linux")]
        let sampler_pids = application_pids.clone();
        #[cfg(target_os = "linux")]
        let sampler_initial_metrics = initial_process_metrics;
        let pool_sampler = tokio::spawn(async move {
            let mut observations = Vec::new();
            #[cfg(target_os = "linux")]
            let mut process_observations = sampler_initial_metrics;
            #[cfg(target_os = "linux")]
            let mut peak_aggregate_rss_bytes = 0_u64;
            while !sampler_stop.load(Ordering::Acquire) {
                let pools = sqlx::query_as::<_, (String, i64, i64)>(
                    "select application_name, count(*)::bigint, count(*) filter (where state = 'active')::bigint from pg_stat_activity where datname = current_database() and backend_type = 'client backend' and application_name like 'nedobot-mcp-readonly-%' group by application_name",
                )
                .fetch_all(&sampler_pool)
                .await?;
                let connections = pools.iter().map(|pool| pool.1).sum();
                let active = pools.iter().map(|pool| pool.2).sum();
                let count = pools.len() as i64;
                let max_connections = pools.iter().map(|pool| pool.1).max().unwrap_or_default();
                let scope_leases: i64 = sqlx::query_scalar(
                    "select count(*)::bigint from pg_stat_activity where datname = current_database() and backend_type = 'client backend' and application_name like 'nedobot-mcp-scope-lease-%'",
                )
                .fetch_one(&sampler_pool)
                .await?;
                let observation = (connections, active, count, max_connections, scope_leases);
                observations.push(observation);
                #[cfg(target_os = "linux")]
                let mut aggregate_rss_bytes = 0_u64;
                #[cfg(target_os = "linux")]
                for pid in &sampler_pids {
                    if let Some((rss_bytes, cpu_ticks)) = linux_process_rss_and_cpu_ticks(*pid) {
                        aggregate_rss_bytes = aggregate_rss_bytes.saturating_add(rss_bytes);
                        process_observations
                            .entry(*pid)
                            .and_modify(|sample| {
                                sample.0 = sample.0.max(rss_bytes);
                                sample.2 = sample.2.max(cpu_ticks);
                            })
                            .or_insert((rss_bytes, cpu_ticks, cpu_ticks));
                    }
                }
                #[cfg(target_os = "linux")]
                {
                    peak_aggregate_rss_bytes = peak_aggregate_rss_bytes.max(aggregate_rss_bytes);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            sampler_pool.close().await;
            #[cfg(target_os = "linux")]
            let process_metrics: (u64, u64) = {
                let cpu_ticks: u64 = process_observations
                    .values()
                    .map(|sample| sample.2.saturating_sub(sample.1))
                    .sum();
                (peak_aggregate_rss_bytes, cpu_ticks)
            };
            #[cfg(not(target_os = "linux"))]
            let process_metrics: (u64, u64) = (0, 0);
            Ok::<_, anyhow::Error>((observations, process_metrics))
        });

        let barrier = std::sync::Arc::new(Barrier::new(CLIENTS));
        let workload_started = Instant::now();
        let mut tasks = JoinSet::new();
        for (mut client, (user_id, message_id)) in clients.into_iter().zip(fixtures) {
            let barrier = barrier.clone();
            tasks.spawn(async move {
                let mut samples = Vec::with_capacity(ITERATIONS * 13 + 2);
                let mut expected_rejections = 0;
                let mut expected_cancellations = 0;
                let mut expected_timeouts = 0;
                barrier.wait().await;
                for iteration in 0..ITERATIONS {
                    let requests = [
                        (
                            "chat.count_messages",
                            json!({"user_id": user_id}),
                        ),
                        (
                            "chat.search_messages",
                            json!({"query": "the", "match_mode": "literal", "limit": 5}),
                        ),
                        (
                            "chat.get_recent_messages",
                            json!({"user_id": user_id, "limit": 5}),
                        ),
                        (
                            "chat.get_message",
                            json!({"message_id": message_id}),
                        ),
                        (
                            "chat.get_message_context",
                            json!({"message_id": message_id, "before": 1, "after": 1}),
                        ),
                        (
                            "chat.get_reply_thread",
                            json!({"message_id": message_id}),
                        ),
                        (
                            "chat.count_word_occurrences",
                            json!({"query": "the", "user_id": user_id}),
                        ),
                        (
                            "chat.search_messages_batch",
                            json!({"queries": ["the"], "user_id": user_id, "match_mode": "literal", "limit_per_query": 2}),
                        ),
                        ("voice.list_transcripts", json!({"message_id": message_id, "limit": 2})),
                        ("notes.list_chat", json!({})),
                        (
                            "db.select",
                            json!({"table": "telegram_messages", "columns": ["chat_id", "message_id"], "limit": 5}),
                        ),
                        (
                            "db.aggregate",
                            json!({"table": "telegram_messages", "operation": "count"}),
                        ),
                    ];
                    for (tool, arguments) in requests {
                        let started = Instant::now();
                        let result = raw_mcp_call(&mut client, tool, arguments).await?;
                        match tool {
                            "chat.count_messages" => ensure!(result["count"].is_i64()),
                            "chat.search_messages" => ensure!(result["total_count"].is_i64()),
                            "chat.get_recent_messages" => ensure!(result["messages"].is_array()),
                            "chat.get_message" => ensure!(result["found"] == true),
                            "chat.get_message_context" => ensure!(result["context"].is_array()),
                            "chat.get_reply_thread" => ensure!(result["thread"].is_array()),
                            "chat.count_word_occurrences" => ensure!(result["count"].is_i64()),
                            "chat.search_messages_batch" => ensure!(result["results"].is_array()),
                            "voice.list_transcripts" => ensure!(result["rows"].is_array()),
                            "notes.list_chat" => ensure!(result["notes"].is_array()),
                            "db.select" => ensure!(result["rows"].is_array()),
                            "db.aggregate" => ensure!(result["rows"].is_array()),
                            _ => unreachable!("workload only contains read-only MCP tools"),
                        }
                        samples.push((tool, started.elapsed()));
                    }

                    let started = Instant::now();
                    let invalid_arguments = json!({"query": "the", "offset": -1})
                        .as_object()
                        .context("invalid-argument test input must be an object")?
                        .clone();
                    let rejected = client
                        .call_tool(
                            CallToolRequestParams::new("chat.search_messages".to_owned())
                                .with_arguments(invalid_arguments),
                        )
                        .await;
                    match rejected {
                        Err(error) => ensure!(
                            error
                                .to_string()
                                .contains("offset must be between 0 and 10000"),
                            "invalid request must retain its stable typed MCP error"
                        ),
                        Ok(_) => anyhow::bail!(
                            "negative offset must be rejected while valid clients are under load"
                        ),
                    }
                    expected_rejections += 1;
                    samples.push(("invalid:chat.search_messages", started.elapsed()));

                    if iteration == 0 {
                        let search_params = || {
                            CallToolRequestParams::new("chat.search_messages").with_arguments(
                                json!({"query": "the", "match_mode": "literal", "limit": 5})
                                    .as_object()
                                    .expect("valid cancellation arguments must be an object")
                                    .clone(),
                            )
                        };

                        let started = Instant::now();
                        let request = ClientRequest::CallToolRequest(CallToolRequest::new(
                            search_params(),
                        ));
                        let handle = client
                            .peer()
                            .send_cancellable_request(request, PeerRequestOptions::no_options())
                            .await?;
                        tokio::time::sleep(Duration::from_millis(2)).await;
                        handle
                            .cancel(Some("bounded MCP workload cancellation".to_owned()))
                            .await?;
                        expected_cancellations += 1;
                        samples.push(("cancel:chat.search_messages", started.elapsed()));

                        let started = Instant::now();
                        let request = ClientRequest::CallToolRequest(CallToolRequest::new(
                            search_params(),
                        ));
                        let handle = client
                            .peer()
                            .send_cancellable_request(
                                request,
                                PeerRequestOptions::with_timeout(Duration::from_millis(1)),
                            )
                            .await?;
                        let timeout_result = handle.await_response().await;
                        ensure!(
                            matches!(timeout_result, Err(ServiceError::Timeout { .. })),
                            "bounded MCP workload request must time out and send cancellation"
                        );
                        expected_timeouts += 1;
                        samples.push(("timeout:chat.search_messages", started.elapsed()));
                    }
                }
                client.close().await?;
                Ok::<_, anyhow::Error>((
                    samples,
                    expected_rejections,
                    expected_cancellations,
                    expected_timeouts,
                ))
            });
        }

        let mut samples = Vec::with_capacity(CLIENTS * (ITERATIONS * 13 + 2));
        let mut expected_rejections = 0;
        let mut expected_cancellations = 0;
        let mut expected_timeouts = 0;
        while let Some(result) = tasks.join_next().await {
            let (client_samples, client_rejections, client_cancels, client_timeouts) = result??;
            samples.extend(client_samples);
            expected_rejections += client_rejections;
            expected_cancellations += client_cancels;
            expected_timeouts += client_timeouts;
        }
        ensure!(
            expected_rejections == CLIENTS * ITERATIONS,
            "every malformed business request must receive its expected typed rejection"
        );
        ensure!(
            expected_cancellations == CLIENTS,
            "every MCP client must cancel one in-flight request"
        );
        ensure!(
            expected_timeouts == CLIENTS,
            "every MCP client must time out one in-flight request"
        );
        stop_pool_sampler.store(true, Ordering::Release);
        let (pool_observations, (peak_mcp_rss_bytes, mcp_cpu_ticks)) = pool_sampler.await??;
        ensure!(
            !pool_observations.is_empty(),
            "MCP PostgreSQL pool sampler must capture at least one sample"
        );
        let mut peak_pool_connections = 0_i64;
        let mut peak_active_queries = 0_i64;
        let mut peak_pool_count = 0_i64;
        let mut peak_single_pool = 0_i64;
        let mut peak_scope_lease_connections = 0_i64;
        for (connections, active, pools, max_connections, scope_leases) in pool_observations {
            peak_pool_connections = peak_pool_connections.max(connections);
            peak_active_queries = peak_active_queries.max(active);
            peak_pool_count = peak_pool_count.max(pools);
            peak_single_pool = peak_single_pool.max(max_connections);
            peak_scope_lease_connections = peak_scope_lease_connections.max(scope_leases);
        }
        println!(
            "public MCP PostgreSQL occupancy sample: peak_pool_connections={peak_pool_connections}, peak_active_queries={peak_active_queries}, peak_pools={peak_pool_count}, peak_single_pool={peak_single_pool}, peak_scope_lease_connections={peak_scope_lease_connections}, nominal_pool_capacity={}",
            CLIENTS * 2
        );
        #[cfg(target_os = "linux")]
        println!(
            "public MCP process resource sample: peak_aggregate_child_rss_bytes={peak_mcp_rss_bytes}, aggregate_child_cpu_time_ms={}, cpu_clock_ticks_per_second={cpu_ticks_per_second}, sampled_processes={}",
            mcp_cpu_ticks.saturating_mul(1000) / cpu_ticks_per_second,
            application_pids.len()
        );
        ensure!(
            peak_pool_count >= CLIENTS as i64,
            "each read-only MCP child must expose its PostgreSQL pool"
        );
        ensure!(
            peak_pool_connections > 0,
            "read-only MCP pools must be visible through PostgreSQL application_name"
        );
        ensure!(
            peak_pool_connections <= (CLIENTS * 2) as i64,
            "pool connections must stay within max_connections=2 for each MCP client"
        );
        ensure!(
            peak_single_pool <= 2,
            "a read-only MCP pool must stay within its two-connection limit"
        );
        ensure!(
            peak_scope_lease_connections == CLIENTS as i64,
            "each MCP server must expose its detached scope-lease connection separately"
        );
        observer_pool.close().await;
        let workload_elapsed = workload_started.elapsed();
        samples.sort_unstable_by_key(|(_, elapsed)| *elapsed);
        let observed_pool_capacity = peak_pool_count * 2;
        let percentile_ms = |percentile: usize| {
            let index = samples.len().saturating_mul(percentile).div_ceil(100).saturating_sub(1);
            samples[index.min(samples.len() - 1)].1.as_millis()
        };
        println!(
            "public MCP bounded mixed workload: clients={CLIENTS} iterations={ITERATIONS} requests={} expected_invalid_rejections={expected_rejections} expected_cancellations={expected_cancellations} expected_timeouts={expected_timeouts} elapsed_ms={} requests_per_sec={:.1} p50_ms={} p95_ms={} p99_ms={} peak_pool_connections={peak_pool_connections} nominal_capacity={observed_pool_capacity} peak_active_queries={peak_active_queries} peak_pools={peak_pool_count} peak_single_pool={peak_single_pool} configured_connections_per_pool=2",
            samples.len(),
            workload_elapsed.as_millis(),
            samples.len() as f64 / workload_elapsed.as_secs_f64(),
            percentile_ms(50),
            percentile_ms(95),
            percentile_ms(99)
        );
        println!(
            "public MCP raw request latencies (tool:microseconds, sorted): {}",
            samples
                .iter()
                .map(|(tool, elapsed)| format!("{tool}:{}", elapsed.as_micros()))
                .collect::<Vec<_>>()
                .join(",")
        );
        Ok(())
    })
    .await
}
use rmcp::ServiceExt;
