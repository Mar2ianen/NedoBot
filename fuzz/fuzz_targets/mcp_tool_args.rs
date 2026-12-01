#![no_main]

use libfuzzer_sys::fuzz_target;
use tg_ai_bot_teloxide::mcp::tools::{catalog, chat, db, media, semantic, youtube_subtitles};
#[path = "../src/mcp_metrics.rs"]
mod mcp_metrics;
use mcp_metrics::{Metrics, Outcome};

const MAX_TOOL_ARGUMENT_BYTES: usize = 64 * 1024;
const TOOL_INPUT_COUNT: u8 = 24;
static METRICS: Metrics = Metrics::new("mcp_tool_args");

macro_rules! parse_input {
    ($json:expr, $type:ty, $selector:expr) => {{
        match serde_json::from_slice::<$type>($json) {
            Ok(parsed) => {
                METRICS.record(Some($selector), Outcome::Accepted);
                let canonical = serde_json::to_vec(&parsed)
                    .expect("accepted MCP arguments must serialize back to JSON");
                let reparsed = serde_json::from_slice::<$type>(&canonical)
                    .expect("serialized accepted MCP arguments must deserialize again");
                let canonical_again = serde_json::to_vec(&reparsed)
                    .expect("round-tripped MCP arguments must serialize again");
                assert_eq!(
                    canonical, canonical_again,
                    "MCP argument JSON normalization must be idempotent"
                );
            }
            Err(_) => METRICS.record(Some($selector), Outcome::ParseRejected),
        }
    }};
}

fuzz_target!(|input: &[u8]| {
    if input.len() < 2 || input.len() > MAX_TOOL_ARGUMENT_BYTES + 1 {
        METRICS.record(None, Outcome::Skipped);
        return;
    }

    // The first byte selects a public tool input contract; the rest is a JSON
    // value. This keeps coverage-guided mutations inside structured serde
    // parsing for every registered tool without starting a database, Telegram
    // client, or HTTP server.
    let selector = input[0] % TOOL_INPUT_COUNT;
    let json = &input[1..];
    match selector {
        0 => parse_input!(json, chat::SearchMessagesInput, selector),
        1 => parse_input!(json, chat::SearchMessagesBatchInput, selector),
        2 => parse_input!(json, chat::CountMessagesInput, selector),
        3 => parse_input!(json, chat::RecentMessagesInput, selector),
        4 => parse_input!(json, chat::MessageIdInput, selector),
        5 => parse_input!(json, chat::MessageContextInput, selector),
        6 => parse_input!(json, chat::UserInteractionsInput, selector),
        7 => parse_input!(json, chat::UserProfileInput, selector),
        8 => parse_input!(json, db::SelectInput, selector),
        9 => parse_input!(json, db::FetchRowInput, selector),
        10 => parse_input!(json, db::ReadTextInput, selector),
        11 => parse_input!(json, db::CountInput, selector),
        12 => parse_input!(json, db::AggregateInput, selector),
        13 => parse_input!(json, db::SearchTextInput, selector),
        14 => parse_input!(json, chat::GetMessageInput, selector),
        15 => parse_input!(json, semantic::NotesListInput, selector),
        16 => parse_input!(json, semantic::ResolveUserInput, selector),
        17 => parse_input!(json, semantic::UserNotesInput, selector),
        18 => parse_input!(json, semantic::EmptyInput, selector),
        19 => parse_input!(json, semantic::ContentListInput, selector),
        20 => parse_input!(json, catalog::ListTablesInput, selector),
        21 => parse_input!(json, catalog::DescribeTableInput, selector),
        22 => parse_input!(json, media::GetMediaInput, selector),
        23 => parse_input!(json, youtube_subtitles::GetSubtitlesInput, selector),
        _ => unreachable!("selector is reduced modulo the input count"),
    }
});
