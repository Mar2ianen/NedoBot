//! Public Streamable HTTP adapter backed by the official RMCP service.
//!
//! The adapter owns only listener configuration and HTTP boundary checks; SQL,
//! catalog policy, and tool execution belong to the shared `ChatMcpServer`
//! read-model. Static-avatar lookup is deliberately not exposed because the server
//! has no static-file resolver and must not advertise an unverifiable URL tool.

use std::{env, net::SocketAddr, time::Duration};

use anyhow::{Context, bail};
use axum::{
    Router,
    extract::State,
    http::{StatusCode, header::ORIGIN},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tracing::info;

use super::{
    bootstrap::{DATABASE_URL_ENV, MANIFEST_PATH_ENV, RmcpStdioConfig, build_chat_mcp_server},
    server::ChatMcpServer,
};
use crate::config::load_mcp_instance_settings;

const DEFAULT_BIND: &str = "127.0.0.1:8787";
// RMCP заменяет несовместимый legacy-контракт, поэтому URL содержит версию API.
const DEFAULT_PATH: &str = "/mcp/nedonews/v2";
const DEFAULT_MANIFEST_PATH: &str = "config/mcp_db_manifest.toml";
const DEFAULT_PROFILE_PATH: &str = "config/llm_profiles.toml.example";
const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024;
// Несколько последовательных yt-dlp загрузок должны помещаться в HTTP budget.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(
    crate::config::YOUTUBE_SUBTITLES_MAX_TIMEOUT_SEC
        * crate::config::YOUTUBE_SUBTITLES_MAX_VIDEOS as u64
        + 30,
);
const DEFAULT_ALLOWED_HOSTS: &[&str] = &["localhost", "127.0.0.1", "[::1]"];

struct RmcpHttpConfig {
    bootstrap: RmcpStdioConfig,
    bind: SocketAddr,
    path: String,
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
}

impl RmcpHttpConfig {
    fn from_env() -> anyhow::Result<Self> {
        let database_url = required_env(DATABASE_URL_ENV)?;
        let profile_path =
            env::var("LLM_PROFILES_PATH").unwrap_or_else(|_| DEFAULT_PROFILE_PATH.to_owned());
        if profile_path.trim().is_empty() {
            bail!("LLM_PROFILES_PATH must not be empty");
        }
        let instance = load_mcp_instance_settings(&profile_path)?;
        anyhow::ensure!(
            instance.public_enabled,
            "public MCP is disabled; set [public_mcp].enabled = true in the community profile to expose HTTP tools"
        );
        let manifest_path =
            env::var(MANIFEST_PATH_ENV).unwrap_or_else(|_| DEFAULT_MANIFEST_PATH.to_owned());
        let bind = env::var("MCP_BIND")
            .unwrap_or_else(|_| DEFAULT_BIND.to_owned())
            .parse()
            .context("MCP_BIND must be a socket address")?;
        let path =
            parse_static_route(&env::var("MCP_PATH").unwrap_or_else(|_| DEFAULT_PATH.to_owned()))?;
        let allowed_hosts = parse_allowed_hosts(env::var("MCP_ALLOWED_HOSTS").ok().as_deref())?;
        let allowed_origins =
            parse_allowed_origins(env::var("MCP_ALLOWED_ORIGINS").ok().as_deref())?;

        Ok(Self {
            bootstrap: RmcpStdioConfig::new(database_url, manifest_path, instance.scope)?,
            bind,
            path,
            allowed_hosts,
            allowed_origins,
        })
    }
}

fn required_env(name: &str) -> anyhow::Result<String> {
    let value = env::var(name).with_context(|| format!("{name} is required"))?;
    if value.trim().is_empty() {
        bail!("{name} must not be empty");
    }
    Ok(value)
}

fn parse_static_route(value: &str) -> anyhow::Result<String> {
    let path = value.trim();
    if path.is_empty() || !path.starts_with('/') {
        bail!("MCP_PATH must be a non-empty absolute path");
    }
    if path == "/" || path.contains([':', '*', '{', '}', '?', '#']) || path.contains("//") {
        bail!(
            "MCP_PATH must be a static Axum route without parameters, wildcards, queries, or fragments"
        );
    }
    if path.split('/').skip(1).any(str::is_empty) {
        bail!("MCP_PATH must not contain empty path segments");
    }
    Ok(path.to_owned())
}

fn parse_allowed_hosts(value: Option<&str>) -> anyhow::Result<Vec<String>> {
    let Some(value) = value else {
        return Ok(DEFAULT_ALLOWED_HOSTS
            .iter()
            .map(ToString::to_string)
            .collect());
    };

    let hosts: Vec<_> = value.split(',').map(str::trim).map(str::to_owned).collect();
    if hosts.is_empty() || hosts.iter().any(|host| host.is_empty()) {
        bail!(
            "MCP_ALLOWED_HOSTS must be a non-empty comma-separated list of host or host:port authorities"
        );
    }
    for host in &hosts {
        if host.contains('@') {
            bail!("MCP_ALLOWED_HOSTS must not contain userinfo in authority {host:?}");
        }
        host.parse::<axum::http::uri::Authority>()
            .with_context(|| format!("MCP_ALLOWED_HOSTS contains invalid authority {host:?}"))?;
    }
    Ok(hosts)
}

fn parse_allowed_origins(value: Option<&str>) -> anyhow::Result<Vec<String>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };

    Ok(value
        .split(',')
        .map(str::trim)
        .filter(|origin| !origin.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Runs the public RMCP Streamable HTTP server.
///
/// The service factory clones a server whose API shares the validated read-only
/// pool. RMCP still creates independent protocol handlers per HTTP session.
pub async fn run_public_http() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let config = RmcpHttpConfig::from_env()?;
    let server = build_chat_mcp_server(config.bootstrap).await?;
    let app = router(
        server,
        &config.path,
        config.allowed_hosts,
        config.allowed_origins,
    );

    info!(bind = %config.bind, path = %config.path, "NedoNews RMCP HTTP started");
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

fn router(
    server: ChatMcpServer,
    path: &str,
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
) -> Router {
    let service: StreamableHttpService<ChatMcpServer, LocalSessionManager> =
        StreamableHttpService::new(
            move || Ok(server.clone()),
            Default::default(),
            StreamableHttpServerConfig::default()
                .with_allowed_hosts(allowed_hosts)
                .with_allowed_origins(allowed_origins.clone())
                .with_legacy_session_mode(false)
                .with_max_request_body_bytes(MAX_REQUEST_BODY_BYTES)
                .with_json_response(true)
                .with_sse_keep_alive(None),
        );

    Router::new()
        .route_service(path, service)
        .layer(middleware::from_fn_with_state(
            allowed_origins,
            enforce_origin_policy,
        ))
        .layer(middleware::from_fn_with_state((), enforce_request_timeout))
}

/// Drives arbitrary request bodies through the real RMCP Streamable HTTP router
/// without opening a socket or connecting to a database. This is compiled only
/// by the coverage-guided transport fuzz target.
#[cfg(feature = "mcp-http-fuzz")]
#[doc(hidden)]
pub async fn fuzz_streamable_http_body(body: Vec<u8>) -> anyhow::Result<StatusCode> {
    use axum::body::{Body, to_bytes};
    use std::sync::OnceLock;
    use tower::ServiceExt;

    static SERVER: OnceLock<ChatMcpServer> = OnceLock::new();
    let server = SERVER
        .get_or_init(|| {
            use crate::features::chat_read_api::{
                ChatReadApi, catalog::PublicCatalog, types::ChatReadScope,
            };
            use sqlx::postgres::PgPoolOptions;
            use std::sync::Arc;

            let scope = ChatReadScope::new("nedonews", -1001932061163, Some(-1001575496091))
                .expect("fuzz MCP scope must be valid");
            let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/config/mcp_db_manifest.toml");
            let catalog =
                PublicCatalog::load(manifest, &scope).expect("fuzz MCP manifest must be valid");
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(Duration::from_millis(25))
                .connect_lazy("postgres://fuzz:fuzz@127.0.0.1:9/fuzz")
                .expect("local non-listening fuzz database URL must parse");
            let api = ChatReadApi::new(pool, scope, catalog)
                .expect("fuzz MCP API must accept the reviewed manifest");
            ChatMcpServer::new(Arc::new(api))
        })
        .clone();

    let app = router(
        server,
        DEFAULT_PATH,
        DEFAULT_ALLOWED_HOSTS
            .iter()
            .map(ToString::to_string)
            .collect(),
        Vec::new(),
    );
    let request = axum::http::Request::post(DEFAULT_PATH)
        .header("host", "localhost")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(Body::from(body))?;
    let response = app.oneshot(request).await?;
    let status = response.status();
    let _body = to_bytes(response.into_body(), 1024 * 1024).await?;
    Ok(status)
}

async fn enforce_origin_policy(
    State(allowed_origins): State<Vec<String>>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let Some(_) = request.headers().get(ORIGIN) else {
        return next.run(request).await;
    };

    // RMCP intentionally disables its origin validation for an empty list. Keep
    // that mode safe for server clients without an Origin header, but reject
    // browser-originated requests before handing them to RMCP.
    if allowed_origins.is_empty() {
        return StatusCode::FORBIDDEN.into_response();
    }

    next.run(request).await
}

async fn enforce_request_timeout(
    State(()): State<()>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    enforce_request_timeout_with(REQUEST_TIMEOUT, request, next).await
}

async fn enforce_request_timeout_with(
    timeout: Duration,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    use axum::body::{Body, to_bytes};
    use tokio::time::Instant;

    // The body is bounded by RMCP to 64 KiB. Buffering it here lets the
    // middleware distinguish the one tool whose result size is intentionally
    // unbounded by photo count; the body is then restored unchanged for RMCP.
    let started = Instant::now();
    let (parts, body) = request.into_parts();
    let body = match tokio::time::timeout(timeout, to_bytes(body, MAX_REQUEST_BODY_BYTES + 1)).await
    {
        Ok(Ok(body)) if body.len() <= MAX_REQUEST_BODY_BYTES => body,
        Ok(Ok(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Ok(Err(_)) => return StatusCode::BAD_REQUEST.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let unlimited_media_count = is_get_media_call(&body);
    let request = axum::http::Request::from_parts(parts, Body::from(body));

    // Each Telegram media file has its own 15-second timeout and 5 MiB byte
    // bound. Applying the aggregate request deadline here would impose a
    // hidden maximum album size, so let a finite album finish processing.
    if unlimited_media_count {
        return next.run(request).await;
    }

    // For all other MCP calls, the deadline covers body parsing and handler
    // execution. Request-size enforcement above remains bounded.
    let remaining = timeout.saturating_sub(started.elapsed());
    match tokio::time::timeout(remaining, next.run(request)).await {
        Ok(response) => response,
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}

fn is_get_media_call(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .is_some_and(|request| {
            request.get("method").and_then(serde_json::Value::as_str) == Some("tools/call")
                && request
                    .pointer("/params/name")
                    .and_then(serde_json::Value::as_str)
                    == Some("chat.get_media")
        })
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, sync::Arc};

    use anyhow::Result;
    use reqwest::header::{HeaderName, HeaderValue};
    use rmcp::{
        ServiceExt,
        model::CallToolRequestParams,
        transport::{
            StreamableHttpClientTransport,
            streamable_http_client::StreamableHttpClientTransportConfig,
        },
    };
    use serde_json::{Value, json};
    use sqlx::postgres::PgPoolOptions;

    use super::*;
    use crate::{
        features::chat_read_api::{ChatReadApi, catalog::PublicCatalog, types::ChatReadScope},
        mcp::server::ChatMcpServer,
    };

    async fn short_timeout(
        State(timeout): State<Duration>,
        request: axum::extract::Request,
        next: Next,
    ) -> Response {
        enforce_request_timeout_with(timeout, request, next).await
    }

    fn test_server() -> ChatMcpServer {
        let scope = ChatReadScope::new("nedonews", -1001932061163, Some(-1001575496091)).unwrap();
        let manifest =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/mcp_db_manifest.toml");
        let catalog = PublicCatalog::load(
            manifest.to_str().expect("manifest path must be UTF-8"),
            &scope,
        )
        .expect("checked-in MCP manifest must load for all tool error contracts");
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(50))
            .connect_lazy("postgres://unused:unused@127.0.0.1:9/unused")
            .expect("lazy test pool must parse");
        let api = ChatReadApi::new(pool, scope, catalog).expect("test catalog must be valid");
        ChatMcpServer::new(Arc::new(api))
    }

    enum ExpectedToolOutcome {
        Success,
        ProtocolError(&'static str),
        ToolError(&'static str),
    }

    fn expected_schema_seed_outcome(tool: &str) -> ExpectedToolOutcome {
        use ExpectedToolOutcome::{ProtocolError as E, Success as S, ToolError as T};

        match tool {
            "ask.list_runs"
            | "llm.list_generations"
            | "moderation.list_spammers"
            | "search.list_runs" => E("public list failed"),
            "chat.count_messages" => E("chat message count failed"),
            "chat.count_word_occurrences" => E("word occurrence count failed"),
            "chat.get_media" => T("Раздача файлов через MCP выключена."),
            "chat.get_message" | "chat.get_message_context" => E("message context lookup failed"),
            "chat.get_recent_messages" => E("recent message lookup failed"),
            "chat.get_reply_thread" => E("reply thread lookup failed"),
            "chat.get_user_interactions" => E("user interaction lookup failed"),
            "chat.get_user_profile" => E("user profile lookup failed"),
            "chat.resolve_user" => E("user resolution failed"),
            "chat.search_messages" => E("chat search failed"),
            "chat.search_messages_batch" => E("chat batch search failed"),
            "db.aggregate" => E("public aggregate failed"),
            "db.count" => E("public count failed"),
            "db.describe_table" | "db.list_tables" => S,
            "db.fetch_row" => E("public row lookup failed"),
            "db.read_text" => E("text page unavailable or revision changed; restart at offset 0"),
            "db.search_text" => E("public text search failed"),
            "db.select" => E("public select failed"),
            "memory.list_notes" | "voice.list_transcripts" => E("public content list failed"),
            "notes.list_chat" => E("chat notes lookup failed"),
            "notes.list_user" => E("user notes lookup failed"),
            "youtube.get_subtitles" => E("YouTube subtitles are disabled"),
            _ => panic!("missing expected schema-seed outcome for registered tool {tool}"),
        }
    }

    fn schema_definition<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
        let (container, name) = reference.strip_prefix("#/")?.split_once('/')?;
        if !matches!(container, "$defs" | "definitions") {
            return None;
        }
        root.get(container)?
            .get(name.replace("~1", "/").replace("~0", "~"))
    }

    fn schema_seed_value(schema: &Value, root: &Value) -> Option<Value> {
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            return schema_seed_value(schema_definition(root, reference)?, root);
        }
        if let Some(value) = schema.get("const") {
            return Some(value.clone());
        }
        if let Some(values) = schema.get("enum").and_then(Value::as_array) {
            return values.first().cloned();
        }
        for composition in ["anyOf", "oneOf"] {
            if let Some(alternatives) = schema.get(composition).and_then(Value::as_array)
                && let Some(value) = alternatives
                    .iter()
                    .filter(|alternative| alternative.get("type") != Some(&json!("null")))
                    .find_map(|alternative| schema_seed_value(alternative, root))
            {
                return Some(value);
            }
        }
        if let Some(types) = schema.get("type").and_then(Value::as_array) {
            if let Some(kind) = types
                .iter()
                .filter_map(Value::as_str)
                .find(|kind| *kind != "null")
            {
                return schema_seed_value(&json!({"type": kind}), root);
            }
            if types.iter().any(|kind| kind == "null") {
                return Some(Value::Null);
            }
        }
        match schema.get("type").and_then(Value::as_str) {
            Some("string") => Some(json!("schema-seed")),
            Some("integer") => Some(json!(1)),
            Some("number") => Some(json!(1.5)),
            Some("boolean") => Some(json!(false)),
            Some("array") => Some(json!([])),
            Some("object") => {
                let required = schema
                    .get("required")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                let properties = schema.get("properties").and_then(Value::as_object);
                let mut result = serde_json::Map::new();
                for name in required {
                    let property = properties?.get(name)?;
                    result.insert(name.to_owned(), schema_seed_value(property, root)?);
                }
                Some(Value::Object(result))
            }
            Some("null") => Some(Value::Null),
            _ => None,
        }
    }

    fn schema_wrong_type_value(schema: &Value, root: &Value) -> Option<Value> {
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            return schema_wrong_type_value(schema_definition(root, reference)?, root);
        }
        let mut allowed = std::collections::BTreeSet::new();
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
        if schema.get("enum").is_some() {
            return Some(json!("__mcp_invalid_enum_value__"));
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
            let accepted =
                allowed.contains(kind) || (kind == "integer" && allowed.contains("number"));
            (!accepted).then_some(value)
        })
    }

    #[tokio::test]
    async fn request_timeout_cancels_inflight_handler_and_router_recovers() -> Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};

        let slow_started = Arc::new(AtomicBool::new(false));
        let slow_completed = Arc::new(AtomicBool::new(false));
        let started = slow_started.clone();
        let completed = slow_completed.clone();
        let app = Router::new()
            .route(
                "/slow",
                axum::routing::get(move || {
                    let started = started.clone();
                    let completed = completed.clone();
                    async move {
                        started.store(true, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        completed.store(true, Ordering::SeqCst);
                        "slow"
                    }
                }),
            )
            .route("/fast", axum::routing::get(|| async { "recovered" }))
            .layer(middleware::from_fn_with_state(
                Duration::from_secs(1),
                short_timeout,
            ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::new();

        let (slow, fast_a, fast_b, fast_c) = tokio::join!(
            client.get(format!("{endpoint}/slow")).send(),
            client.get(format!("{endpoint}/fast")).send(),
            client.get(format!("{endpoint}/fast")).send(),
            client.get(format!("{endpoint}/fast")).send(),
        );
        let slow = slow?;
        assert_eq!(slow.status(), StatusCode::REQUEST_TIMEOUT);
        for fast in [fast_a?, fast_b?, fast_c?] {
            assert_eq!(fast.status(), StatusCode::OK);
            assert_eq!(fast.text().await?, "recovered");
        }
        assert!(slow_started.load(Ordering::SeqCst));
        assert!(
            !slow_completed.load(Ordering::SeqCst),
            "timed-out handler future must be dropped"
        );

        let recovered = client.get(format!("{endpoint}/fast")).send().await?;
        assert_eq!(recovered.status(), StatusCode::OK);
        assert_eq!(recovered.text().await?, "recovered");

        server.abort();
        let _ = server.await;
        Ok(())
    }

    #[tokio::test]
    async fn media_calls_are_not_cut_off_by_the_aggregate_request_deadline() -> Result<()> {
        use axum::{
            body::Body,
            http::{Request, StatusCode},
            middleware,
            routing::post,
        };
        use tower::ServiceExt;

        async fn delayed_media_handler() -> StatusCode {
            tokio::time::sleep(Duration::from_millis(40)).await;
            StatusCode::OK
        }

        let app = axum::Router::new()
            .route("/mcp", post(delayed_media_handler))
            .layer(middleware::from_fn_with_state(
                Duration::from_millis(5),
                short_timeout,
            ));
        let response = app
            .oneshot(
                Request::post("/mcp")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chat.get_media","arguments":{"message_id":1}}}"#,
                    ))?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        Ok::<(), anyhow::Error>(())
    }

    #[tokio::test]
    async fn malformed_and_oversized_jsonrpc_http_bodies_are_rejected_and_service_recovers()
    -> Result<()> {
        const EXPECTED_BODY_LIMIT_BYTES: usize = 64 * 1024;
        assert_eq!(
            MAX_REQUEST_BODY_BYTES, EXPECTED_BODY_LIMIT_BYTES,
            "HTTP request-size contract must remain independently pinned at 64 KiB"
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/mcp", listener.local_addr()?);
        let app = router(
            test_server(),
            "/mcp",
            vec!["127.0.0.1".to_owned()],
            Vec::new(),
        );
        let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel::<()>();
        let http = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_signal.await;
                })
                .await
        });
        let client = reqwest::Client::new();
        let nested = format!("{}null{}", "[".repeat(256), "]".repeat(256));
        let exact_cap = format!("{}null", " ".repeat(EXPECTED_BODY_LIMIT_BYTES - 4));
        let oversized = format!("{}null", " ".repeat(EXPECTED_BODY_LIMIT_BYTES + 1 - 4));
        let cases = [
            ("malformed JSON", "{".to_owned()),
            ("non-object JSON-RPC body", "null".to_owned()),
            ("deeply nested body", nested),
            ("body at the configured byte cap", exact_cap),
            ("body over the configured byte cap", oversized),
        ];
        for (case, body) in cases {
            let response = client
                .post(&endpoint)
                .header("Accept", "application/json, text/event-stream")
                .header("Content-Type", "application/json")
                .body(body)
                .send()
                .await?;
            assert!(
                response.status().is_client_error(),
                "{case} must be rejected by the HTTP adapter, got {}",
                response.status()
            );
            if case == "body over the configured byte cap" {
                assert_eq!(
                    response.status(),
                    reqwest::StatusCode::PAYLOAD_TOO_LARGE,
                    "a request one byte over the configured cap must get 413"
                );
            } else if case == "body at the configured byte cap" {
                assert_eq!(
                    response.status(),
                    reqwest::StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "an exact-cap body must reach RMCP JSON parsing instead of size rejection"
                );
            }
        }

        // Malformed bodies must not poison the server's session manager or
        // prevent a subsequent well-formed client from completing initialize.
        let transport = StreamableHttpClientTransport::from_uri(endpoint);
        let mut protocol_client = ().serve(transport).await?;
        let tools = protocol_client.list_tools(None).await?;
        assert!(tools.tools.iter().any(|tool| tool.name == "db.list_tables"));
        protocol_client.close().await?;

        let _ = shutdown.send(());
        http.await??;
        Ok(())
    }

    #[tokio::test]
    async fn official_rmcp_client_lists_and_calls_tools_through_http_adapter() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/mcp", listener.local_addr()?);
        let app = router(
            test_server(),
            "/mcp",
            vec!["127.0.0.1".to_owned()],
            Vec::new(),
        );
        let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel::<()>();
        let http = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_signal.await;
                })
                .await
        });

        let transport = StreamableHttpClientTransport::from_uri(endpoint.clone());
        let mut client = ().serve(transport).await?;
        let tools = client.list_tools(None).await?;
        let actual = tools
            .tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<std::collections::BTreeSet<_>>();
        let expected = [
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
        .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            actual, expected,
            "HTTP tools/list must match reviewed server registry"
        );
        let private_argument_marker = "mcp-audit-private-input-9d6a7d1c";
        let mut malformed_cases = 0usize;
        for tool in &tools.tools {
            let root = Value::Object((*tool.input_schema).clone());
            let properties = tool
                .input_schema
                .get("properties")
                .and_then(Value::as_object);
            let mut seed = serde_json::Map::new();
            if let Some(required) = tool.input_schema.get("required").and_then(Value::as_array) {
                for name in required.iter().filter_map(Value::as_str) {
                    let schema = properties.and_then(|properties| properties.get(name));
                    let value = schema
                        .and_then(|schema| schema_seed_value(schema, &root))
                        .with_context(|| {
                            format!(
                                "could not create a bounded schema seed for {}.{name}",
                                tool.name
                            )
                        })?;
                    seed.insert(name.to_owned(), value);
                }
            }
            let mut unknown = seed.clone();
            unknown.insert(
                "__mcp_audit_unknown_field".into(),
                json!(private_argument_marker),
            );
            let rejected = client
                .call_tool(
                    CallToolRequestParams::new(tool.name.to_string()).with_arguments(unknown),
                )
                .await;
            assert!(
                rejected.is_err()
                    || rejected
                        .as_ref()
                        .is_ok_and(|result| result.is_error.unwrap_or(false)),
                "{} must reject an unknown field",
                tool.name
            );
            let rendered_error = format!("{rejected:?}");
            assert!(
                !rendered_error.contains(private_argument_marker),
                "{} must not echo private arguments from a malformed request",
                tool.name
            );
            malformed_cases += 1;

            if let Some(properties) = properties {
                for (field, schema) in properties {
                    let Some(invalid) = schema_wrong_type_value(schema, &root) else {
                        continue;
                    };
                    let mut arguments = seed.clone();
                    arguments.insert(field.clone(), invalid);
                    let rejected = client
                        .call_tool(
                            CallToolRequestParams::new(tool.name.to_string())
                                .with_arguments(arguments),
                        )
                        .await;
                    assert!(
                        rejected.is_err()
                            || rejected.is_ok_and(|result| result.is_error.unwrap_or(false)),
                        "{}.{} must reject a value with the wrong JSON type",
                        tool.name,
                        field
                    );
                    malformed_cases += 1;
                }
            }
        }
        assert!(malformed_cases >= expected.len());

        let mut typed_seed_calls = 0usize;
        let mut typed_protocol_errors = 0usize;
        let mut typed_tool_errors = 0usize;
        let mut typed_successes = 0usize;
        for tool in &tools.tools {
            let root = Value::Object((*tool.input_schema).clone());
            let properties = tool
                .input_schema
                .get("properties")
                .and_then(Value::as_object);
            let mut arguments = serde_json::Map::new();
            if let Some(properties) = properties {
                for (field, schema) in properties {
                    if let Some(value) = schema_seed_value(schema, &root) {
                        arguments.insert(field.clone(), value);
                    }
                }
            }
            for (field, value) in &mut arguments {
                match field.as_str() {
                    "query" => *value = json!("бот"),
                    "queries" => *value = json!(["бот"]),
                    "urls" => *value = json!(["https://youtu.be/abcdefghijk"]),
                    "table" => *value = json!("telegram_messages"),
                    "column" => *value = json!("text"),
                    "columns" => *value = json!(["chat_id", "message_id"]),
                    "cursor" => *value = Value::Null,
                    "date_from" => *value = json!("2020-01-01T00:00:00Z"),
                    "date_to" => *value = json!("2020-01-02T00:00:00Z"),
                    "second_user_id" => *value = json!(2),
                    "key" => *value = json!({"chat_id": -1001932061163_i64, "message_id": 1}),
                    "order_by" => *value = json!([{"column": "message_id", "direction": "asc"}]),
                    _ => {}
                }
            }
            if tool.name == "db.aggregate" && arguments.get("operation") == Some(&json!("count")) {
                arguments.remove("column");
            }
            if tool.name == "memory.list_notes" {
                arguments.remove("message_id");
            }
            let dispatched = client
                .call_tool(
                    CallToolRequestParams::new(tool.name.to_string())
                        .with_arguments(arguments.clone()),
                )
                .await;
            let rendered_result = format!("{dispatched:?}");
            assert!(
                !rendered_result.contains("postgres://unused:unused@127.0.0.1:9/unused")
                    && !rendered_result.contains("127.0.0.1:9"),
                "{} must not expose the local database connection string in its result/error",
                tool.name
            );
            assert!(
                !rendered_result.contains(private_argument_marker),
                "{} must not echo private input data in its result/error",
                tool.name
            );
            match (
                expected_schema_seed_outcome(tool.name.as_ref()),
                &dispatched,
            ) {
                (
                    ExpectedToolOutcome::ProtocolError(expected),
                    Err(rmcp::ServiceError::McpError(error)),
                ) => {
                    assert_eq!(
                        error.code,
                        rmcp::model::ErrorCode::INTERNAL_ERROR,
                        "{} error code drifted",
                        tool.name
                    );
                    assert_eq!(
                        error.message, expected,
                        "{} safe error message drifted",
                        tool.name
                    );
                    typed_protocol_errors += 1;
                }
                (ExpectedToolOutcome::ToolError(expected), Ok(result)) => {
                    assert_eq!(
                        result.is_error,
                        Some(true),
                        "{} must return an isError tool result",
                        tool.name
                    );
                    let text = result
                        .content
                        .iter()
                        .find_map(|block| block.as_text())
                        .map(|content| content.text.as_str());
                    assert_eq!(
                        text,
                        Some(expected),
                        "{} tool-error text drifted",
                        tool.name
                    );
                    typed_tool_errors += 1;
                }
                (ExpectedToolOutcome::Success, Ok(result)) => {
                    assert!(
                        !result.is_error.unwrap_or(false),
                        "{} must succeed without a database connection",
                        tool.name
                    );
                    typed_successes += 1;
                }
                (expected, actual) => bail!(
                    "{} response contract mismatch: expected category {}, actual {actual:?}; seed={arguments:?}",
                    tool.name,
                    match expected {
                        ExpectedToolOutcome::Success => "success",
                        ExpectedToolOutcome::ProtocolError(_) => "protocol error",
                        ExpectedToolOutcome::ToolError(_) => "tool error",
                    },
                ),
            }
            typed_seed_calls += 1;
        }
        assert_eq!(typed_seed_calls, expected.len());
        assert_eq!(
            typed_protocol_errors + typed_tool_errors + typed_successes,
            expected.len(),
            "every schema-derived tool call must produce a success, protocol error, or typed tool error"
        );

        let result = client
            .call_tool(CallToolRequestParams::new("db.list_tables"))
            .await?;
        assert!(!result.is_error.unwrap_or(false));

        client.close().await?;

        let rejected_host = reqwest::Client::new()
            .post(&endpoint)
            .header("Host", "untrusted.example")
            .body("{}")
            .send()
            .await?;
        assert_eq!(rejected_host.status(), reqwest::StatusCode::FORBIDDEN);

        let wrong_path = reqwest::Client::new()
            .get(format!("{endpoint}/unexpected"))
            .send()
            .await?;
        assert_eq!(wrong_path.status(), reqwest::StatusCode::NOT_FOUND);

        let _ = shutdown.send(());
        http.await??;
        Ok(())
    }

    #[test]
    fn host_allowlist_uses_loopback_only_when_unset_and_rejects_invalid_values() {
        assert_eq!(
            parse_allowed_hosts(None).unwrap(),
            ["localhost", "127.0.0.1", "[::1]"]
        );
        assert!(parse_allowed_hosts(Some("")).is_err());
        assert!(parse_allowed_hosts(Some("localhost,,example.com")).is_err());
        assert!(parse_allowed_hosts(Some("https://public.example")).is_err());
        assert!(parse_allowed_hosts(Some("trusted.example@evil.example")).is_err());
        assert_eq!(
            parse_allowed_hosts(Some("mcp.example.com,mcp.example.com:8443")).unwrap(),
            ["mcp.example.com", "mcp.example.com:8443"]
        );
    }

    #[tokio::test]
    async fn absent_or_empty_origin_allowlist_rejects_untrusted_origin() -> Result<()> {
        for allowed_origins in [
            parse_allowed_origins(None)?,
            parse_allowed_origins(Some("  "))?,
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let endpoint = format!("http://{}/mcp", listener.local_addr()?);
            let app = router(
                test_server(),
                "/mcp",
                vec!["127.0.0.1".to_owned()],
                allowed_origins,
            );
            let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel::<()>();
            let http = tokio::spawn(async move {
                axum::serve(listener, app)
                    .with_graceful_shutdown(async move {
                        let _ = shutdown_signal.await;
                    })
                    .await
            });

            let response = reqwest::Client::new()
                .post(&endpoint)
                .header("Origin", "https://untrusted.example")
                .body("{}")
                .send()
                .await?;
            assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);

            let _ = shutdown.send(());
            http.await??;
        }
        Ok(())
    }

    #[tokio::test]
    async fn configured_trusted_origin_reaches_rmcp_lifecycle() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/mcp", listener.local_addr()?);
        let trusted_origin = "https://trusted.example";
        let app = router(
            test_server(),
            "/mcp",
            vec!["127.0.0.1".to_owned()],
            vec![trusted_origin.to_owned()],
        );
        let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel::<()>();
        let http = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_signal.await;
                })
                .await
        });

        let mut headers = HashMap::new();
        headers.insert(
            HeaderName::from_static("origin"),
            HeaderValue::from_static(trusted_origin),
        );
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(endpoint).custom_headers(headers),
        );
        let mut client = ().serve(transport).await?;
        let tools = client.list_tools(None).await?;
        assert!(tools.tools.iter().any(|tool| tool.name == "db.list_tables"));
        client.close().await?;

        let _ = shutdown.send(());
        http.await??;
        Ok(())
    }

    #[tokio::test]
    async fn configured_untrusted_origin_gets_forbidden() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/mcp", listener.local_addr()?);
        let app = router(
            test_server(),
            "/mcp",
            vec!["127.0.0.1".to_owned()],
            vec!["https://trusted.example".to_owned()],
        );
        let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel::<()>();
        let http = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_signal.await;
                })
                .await
        });

        let response = reqwest::Client::new()
            .post(&endpoint)
            .header("Origin", "https://untrusted.example")
            .body("{}")
            .send()
            .await?;
        assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);

        let _ = shutdown.send(());
        http.await??;
        Ok(())
    }

    #[test]
    fn static_route_validation_rejects_axum_parameter_syntax_and_prefix_routes() {
        assert_eq!(
            parse_static_route("/mcp/nedonews/v2").unwrap(),
            "/mcp/nedonews/v2"
        );
        for invalid in [
            "",
            "mcp",
            "/",
            "/mcp/:id",
            "/mcp/{id}",
            "/mcp/*rest",
            "/mcp//v1",
        ] {
            assert!(
                parse_static_route(invalid).is_err(),
                "{invalid} must be rejected"
            );
        }
    }
}
