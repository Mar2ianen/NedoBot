#![no_main]

use libfuzzer_sys::fuzz_target;
use std::sync::OnceLock;
use serde::de::DeserializeOwned;
use tg_ai_bot_teloxide::{
    features::chat_read_api::{catalog::PublicCatalog, query, types::ChatReadScope},
    mcp::tools::db,
};
#[path = "../src/mcp_metrics.rs"]
mod mcp_metrics;
use mcp_metrics::{Metrics, Outcome};

const SELECTOR_COUNT: u8 = 6;
static CATALOG: OnceLock<PublicCatalog> = OnceLock::new();
static METRICS: Metrics = Metrics::new("mcp_db_validation");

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

fn catalog() -> &'static PublicCatalog {
    CATALOG.get_or_init(|| {
        let scope = ChatReadScope::new("nedonews", -1001932061163, Some(-1001575496091))
            .expect("fuzz scope must be valid");
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/../config/mcp_db_manifest.toml");
        PublicCatalog::load(manifest, &scope).expect("checked-in MCP manifest must load")
    })
}

fn filters(values: Vec<db::FilterInput>) -> Vec<query::Filter> {
    values
        .into_iter()
        .map(|value| query::Filter {
            column: value.column,
            op: value.op.into(),
            value: value.value,
            values: value.values,
            case_sensitive: value.case_sensitive,
        })
        .collect()
}

fuzz_target!(|input: &[u8]| {
    if input.len() < 2 || input.len() > 65_537 {
        METRICS.record(None, Outcome::Skipped);
        return;
    }
    let catalog = catalog();
    let selector = input[0] % SELECTOR_COUNT;
    let json = &input[1..];
    match selector {
        0 => {
            if let Some(arguments) = parse_input::<db::SelectInput>(selector, json) {
                let offset = query::decode_cursor(arguments.cursor.as_deref());
                if offset.is_err() {
                    record_validation(selector, false);
                    return;
                }
                let table = arguments.table.clone();
                let request = query::SelectRequest {
                    table,
                    columns: arguments.columns,
                    filters: filters(arguments.filters),
                    order_by: arguments
                        .order_by
                        .into_iter()
                        .map(|item| query::OrderBy {
                            column: item.column,
                            direction: item.direction.into(),
                        })
                        .collect(),
                    limit: arguments.limit,
                    offset: offset.expect("cursor validity checked above"),
                };
                let result = query::validate_select(catalog, &request);
                record_validation(selector, result.is_ok());
                if result.is_ok() {
                    assert!(catalog.describe_table(&request.table).is_some());
                }
            }
        }
        1 => {
            if let Some(arguments) = parse_input::<db::CountInput>(selector, json) {
                let table = arguments.table.clone();
                let result = query::validate_count(catalog, &table, &filters(arguments.filters));
                record_validation(selector, result.is_ok());
                if result.is_ok() {
                    assert!(catalog.describe_table(&table).is_some());
                }
            }
        }
        2 => {
            if let Some(arguments) = parse_input::<db::AggregateInput>(selector, json) {
                let table = arguments.table.clone();
                let request = query::AggregateRequest {
                    table,
                    operation: arguments.operation.into(),
                    column: arguments.column,
                    group_by: arguments.group_by,
                    filters: filters(arguments.filters),
                };
                let result = query::validate_aggregate(catalog, &request);
                record_validation(selector, result.is_ok());
                if result.is_ok() {
                    assert!(catalog.describe_table(&request.table).is_some());
                }
            }
        }
        3 => {
            if let Some(arguments) = parse_input::<db::ReadTextInput>(selector, json) {
                let table = arguments.table.clone();
                let request = query::TextReadRequest {
                    table,
                    column: arguments.column,
                    key: arguments.key,
                    offset: arguments.offset,
                    limit: arguments.limit.unwrap_or(query::DEFAULT_TEXT_PAGE_CHARS),
                    revision: arguments.revision,
                };
                let result = query::validate_text_read(catalog, &request);
                record_validation(selector, result.is_ok());
                if result.is_ok() {
                    assert!(catalog.describe_table(&request.table).is_some());
                }
            }
        }
        4 => {
            if let Some(arguments) = parse_input::<db::FetchRowInput>(selector, json) {
                let result = db::validate_fetch_row(catalog, &arguments);
                record_validation(selector, result.is_ok());
                if let Ok(request) = result {
                    assert!(catalog.describe_table(&request.table).is_some());
                    assert_eq!(request.limit, Some(1));
                    assert_eq!(request.offset, 0);
                    assert_eq!(request.filters.len(), arguments.key.len());
                }
            }
        }
        5 => {
            if let Some(arguments) = parse_input::<db::SearchTextInput>(selector, json) {
                let result = db::validate_search_text(catalog, &arguments);
                record_validation(selector, result.is_ok());
                if let Ok(request) = result {
                    assert!(catalog.describe_table(&request.table).is_some());
                    assert_eq!(request.filters.len(), 1);
                    assert!(matches!(
                        request.filters[0].op,
                        query::FilterOp::Contains | query::FilterOp::WholeWord
                    ));
                    assert!(
                        request.filters[0]
                            .value
                            .as_ref()
                            .is_some_and(|value| value.is_string())
                    );
                }
            }
        }
        _ => unreachable!("selector is reduced modulo the database contract count"),
    }
});
