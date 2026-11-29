#![no_main]

use std::sync::OnceLock;
use std::time::Duration;

use libfuzzer_sys::fuzz_target;
#[path = "../src/mcp_metrics.rs"]
mod mcp_metrics;
use mcp_metrics::{Metrics, Outcome};
use tokio::runtime::{Builder, Runtime};

const MAX_STREAMABLE_HTTP_BODY_BYTES: usize = 65_537;
static METRICS: Metrics = Metrics::new("mcp_http");

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

fuzz_target!(|input: &[u8]| {
    if input.len() > MAX_STREAMABLE_HTTP_BODY_BYTES {
        METRICS.record(None, Outcome::Skipped);
        return;
    }

    let runtime = RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("MCP HTTP fuzz runtime must initialize")
    });
    let request = input.to_vec();
    let result = runtime.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(2),
            tg_ai_bot_teloxide::mcp::rmcp_http::fuzz_streamable_http_body(request),
        )
        .await
    });
    let status = result
        .expect("Streamable HTTP request must not hang")
        .expect("bounded request and response handling must complete");
    assert!(status.as_u16() < 600, "HTTP response status must be valid");
    METRICS.record(
        Some(0),
        if status.is_success() {
            Outcome::Accepted
        } else {
            Outcome::Invalid
        },
    );
});
