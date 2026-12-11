#![no_main]

use libfuzzer_sys::fuzz_target;
use rmcp::serde::Deserialize;
use serde::de::DeserializeOwned;
use tg_ai_bot_teloxide::mcp::tools::{semantic, youtube_subtitles};
#[path = "../src/mcp_metrics.rs"]
mod mcp_metrics;
use mcp_metrics::{Metrics, Outcome};

const INPUT_LIMIT: usize = 65_536;
const SELECTOR_COUNT: u8 = 7;
static METRICS: Metrics = Metrics::new("mcp_semantic_validation");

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

fn assert_invalid_params(error: tg_ai_bot_teloxide::mcp::tools::ToolError) {
    assert_eq!(
        error.code(),
        rmcp::model::ErrorCode::INVALID_PARAMS,
        "semantic/subtitle input validation must use INVALID_PARAMS"
    );
}

#[derive(Deserialize)]
struct SubtitlePageInput {
    text: String,
    language: String,
    transcript_id: String,
    offset: usize,
    limit: usize,
    expected_id: Option<String>,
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
            if let Some(args) = parse_input::<semantic::NotesListInput>(selector, json) {
                let result = semantic::fuzz_support::note_page(args.limit, args.cursor.as_deref());
                record_validation(selector, result.is_ok());
                match result {
                    Ok((limit, offset)) => {
                        assert!((1..=20).contains(&limit));
                        assert!(offset >= 0);
                    }
                    Err(error) => assert_invalid_params(error),
                }
            }
        }
        1 => {
            if let Some(args) = parse_input::<semantic::UserNotesInput>(selector, json) {
                let result = semantic::fuzz_support::note_page(args.limit, args.cursor.as_deref());
                record_validation(selector, result.is_ok());
                match result {
                    Ok((limit, offset)) => {
                        assert!((1..=20).contains(&limit));
                        assert!(offset >= 0);
                    }
                    Err(error) => assert_invalid_params(error),
                }
            }
        }
        2 | 3 => {
            if let Some(args) = parse_input::<semantic::ContentListInput>(selector, json) {
                let result = semantic::fuzz_support::content(selector == 2, &args);
                record_validation(selector, result.is_ok());
                match result {
                    Ok((filter_count, limit, offset)) => {
                        assert!(filter_count <= 2);
                        assert!((1..=200).contains(&limit));
                        assert!(offset >= 0);
                    }
                    Err(error) => assert_invalid_params(error),
                }
            }
        }
        4 => {
            if let Some(args) = parse_input::<semantic::ResolveUserInput>(selector, json) {
                let result = semantic::fuzz_support::resolve_user(&args);
                record_validation(selector, result.is_ok());
                if let Err(error) = result {
                    assert_invalid_params(error);
                }
            }
        }
        5 => {
            if let Some(args) =
                parse_input::<youtube_subtitles::GetSubtitlesInput>(selector, json)
            {
                let result = youtube_subtitles::fuzz_support::request(args, 2, 12_000);
                record_validation(selector, result.is_ok());
                match result {
                    Ok((count, _offset, page_chars)) => {
                        assert!((1..=2).contains(&count));
                        assert!((1..=12_000).contains(&page_chars));
                        assert!(page_chars * count <= 12_000);
                    }
                    Err(error) => assert_invalid_params(error),
                }
            }
        }
        6 => {
            if let Some(args) = parse_input::<SubtitlePageInput>(selector, json) {
                let result = youtube_subtitles::fuzz_support::page(
                    &args.text,
                    &args.language,
                    &args.transcript_id,
                    args.offset,
                    args.limit,
                    args.expected_id.as_deref(),
                );
                record_validation(selector, result.is_ok());
                match result {
                    Ok(page) => {
                        let expected: String = args.text.chars().skip(args.offset).take(args.limit).collect();
                        assert_eq!(page.transcript.as_deref(), Some(expected.as_str()));
                        assert_eq!(page.returned_chars, expected.chars().count());
                        assert_eq!(page.has_more, args.offset + page.returned_chars < args.text.chars().count());
                    }
                    Err(error) => assert!(matches!(
                        error.code(),
                        rmcp::model::ErrorCode::INVALID_PARAMS | rmcp::model::ErrorCode::INTERNAL_ERROR
                    )),
                }
            }
        }
        _ => unreachable!("selector is reduced modulo the selected validator count"),
    }
});
