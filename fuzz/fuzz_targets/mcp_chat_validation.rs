#![no_main]

use libfuzzer_sys::fuzz_target;
use serde::de::DeserializeOwned;
use tg_ai_bot_teloxide::mcp::tools::chat::{
    self, CountMessagesInput, GetMessageInput, RecentMessagesInput, SearchMessagesBatchInput,
    MessageContextInput, SearchMessagesInput, UserInteractionsInput,
};
#[path = "../src/mcp_metrics.rs"]
mod mcp_metrics;
use mcp_metrics::{Metrics, Outcome};

const INPUT_LIMIT: usize = 65_536;
const SELECTOR_COUNT: u8 = 8;
static METRICS: Metrics = Metrics::new("mcp_chat_validation");

fn parse_input<T: DeserializeOwned>(selector: u8, json: &[u8]) -> Option<T> {
    match serde_json::from_slice::<T>(json) {
        Ok(value) => Some(value),
        Err(_) => {
            METRICS.record(Some(selector), Outcome::ParseRejected);
            None
        }
    }
}

fn record_validation(selector: u8, accepted: bool) {
    METRICS.record(
        Some(selector),
        if accepted {
            Outcome::Accepted
        } else {
            Outcome::Invalid
        },
    );
}

fn assert_validation_error(error: tg_ai_bot_teloxide::mcp::tools::ToolError) {
    assert_eq!(
        error.code(),
        rmcp::model::ErrorCode::INVALID_PARAMS,
        "chat input validation must use the stable invalid-params error code"
    );
}

fuzz_target!(|input: &[u8]| {
    if input.len() < 2 || input.len() > INPUT_LIMIT + 1 {
        METRICS.record(None, Outcome::Skipped);
        return;
    }
    let selector = input[0] % SELECTOR_COUNT;
    let json = &input[1..];
    match selector {
        0 => {
            if let Some(args) = parse_input::<SearchMessagesInput>(selector, json) {
                let result = chat::fuzz_support::search(args);
                record_validation(selector, result.is_ok());
                if let Ok(request) = &result {
                    assert!(!request.query.trim().is_empty());
                    assert!((1..=50).contains(&request.limit));
                    assert!((0..=10_000).contains(&request.offset));
                }
                if let Err(error) = result {
                    assert_validation_error(error);
                }
            }
        }
        1 => {
            if let Some(args) = parse_input::<CountMessagesInput>(selector, json) {
                let result = chat::fuzz_support::count(args);
                record_validation(selector, result.is_ok());
                if let Ok(request) = &result {
                    assert_eq!(request.limit, 1);
                    assert_eq!(request.offset, 0);
                }
                if let Err(error) = result {
                    assert_validation_error(error);
                }
            }
        }
        2 => {
            if let Some(args) = parse_input::<CountMessagesInput>(selector, json) {
                let result = chat::fuzz_support::word_count(args);
                record_validation(selector, result.is_ok());
                if let Ok(request) = &result {
                    assert!(!request.query.trim().is_empty());
                    assert!(matches!(request.match_mode, tg_ai_bot_teloxide::features::chat_read_api::types::MessageMatch::WholeWord));
                }
                if let Err(error) = result {
                    assert_validation_error(error);
                }
            }
        }
        3 => {
            if let Some(args) = parse_input::<SearchMessagesBatchInput>(selector, json) {
                let result = chat::fuzz_support::batch(args);
                record_validation(selector, result.is_ok());
                match result {
                    Ok((count, limit, offset)) => {
                        assert!((1..=6).contains(&count));
                        assert!((1..=5).contains(&limit));
                        assert!((0..=10_000).contains(&offset));
                    }
                    Err(error) => assert_validation_error(error),
                }
            }
        }
        4 => {
            if let Some(args) = parse_input::<RecentMessagesInput>(selector, json) {
                let result = chat::fuzz_support::recent(args);
                record_validation(selector, result.is_ok());
                if let Ok(request) = &result {
                    assert!((1..=50).contains(&request.limit));
                }
                if let Err(error) = result {
                    assert_validation_error(error);
                }
            }
        }
        5 => {
            if let Some(args) = parse_input::<GetMessageInput>(selector, json) {
                let result = chat::fuzz_support::rich_page(&args);
                record_validation(selector, result.is_ok());
                match result {
                    Ok((offset, limit)) => {
                        assert!(offset <= 1_000_000);
                        assert!((1..=20).contains(&limit));
                    }
                    Err(error) => assert_validation_error(error),
                }
            }
        }
        6 => {
            if let Some(args) = parse_input::<UserInteractionsInput>(selector, json) {
                let result = chat::fuzz_support::interactions(&args);
                record_validation(selector, result.is_ok());
                match result {
                    Ok(limit) => assert!((1..=50).contains(&limit)),
                    Err(error) => assert_validation_error(error),
                }
            }
        }
        7 => {
            if let Some(args) = parse_input::<MessageContextInput>(selector, json) {
                let (before, after) = chat::fuzz_support::context_window(&args);
                record_validation(selector, true);
                assert!((0..=5).contains(&before));
                assert!((0..=5).contains(&after));
            }
        }
        _ => unreachable!("selector is reduced modulo the selected validator count"),
    }
});
