#![no_main]

use std::sync::atomic::{AtomicU64, Ordering};

use libfuzzer_sys::fuzz_target;
use rmcp::model::JsonRpcMessage;
#[path = "../src/mcp_metrics.rs"]
mod mcp_metrics;
use mcp_metrics::{Metrics, Outcome};

const MAX_JSONRPC_INPUT_BYTES: usize = 64 * 1024;
// Each fuzz input is checked as both a single message and a batch envelope.
static METRICS: Metrics = Metrics::new_every("mcp_jsonrpc", 0);
static FUZZ_INPUTS: AtomicU64 = AtomicU64::new(0);

fn check_round_trip(input: &[u8]) -> bool {
    match serde_json::from_slice::<JsonRpcMessage>(input) {
        Ok(message) => {
            let encoded = serde_json::to_vec(&message)
                .expect("an accepted RMCP JSON-RPC message must serialize");
            assert!(
                serde_json::from_slice::<JsonRpcMessage>(&encoded).is_ok(),
                "serialized RMCP JSON-RPC message must deserialize again"
            );
            true
        }
        Err(_) => false,
    }
}

fuzz_target!(|input: &[u8]| {
    if input.len() > MAX_JSONRPC_INPUT_BYTES {
        METRICS.record(None, Outcome::Skipped);
        let input_count = FUZZ_INPUTS.fetch_add(1, Ordering::Relaxed) + 1;
        if input_count == 1_000 || input_count % 50_000 == 0 {
            METRICS.report_now();
        }
        return;
    }

    // Exercise both the single-message path used by Streamable HTTP and the
    // batch envelope accepted by JSON-RPC transports. RMCP owns the protocol
    // types and parser; this target intentionally performs no dispatch or I/O.
    METRICS.record(
        Some(0),
        if check_round_trip(input) {
            Outcome::Accepted
        } else {
            Outcome::ParseRejected
        },
    );
    match serde_json::from_slice::<Vec<JsonRpcMessage>>(input) {
        Ok(batch) => {
            let encoded = serde_json::to_vec(&batch)
                .expect("an accepted RMCP JSON-RPC batch must serialize");
            assert!(
                serde_json::from_slice::<Vec<JsonRpcMessage>>(&encoded).is_ok(),
                "serialized RMCP JSON-RPC batch must deserialize again"
            );
            METRICS.record(Some(1), Outcome::Accepted);
        }
        Err(_) => METRICS.record(Some(1), Outcome::ParseRejected),
    }
    let input_count = FUZZ_INPUTS.fetch_add(1, Ordering::Relaxed) + 1;
    if input_count == 1_000 || input_count % 50_000 == 0 {
        METRICS.report_now();
    }
});
