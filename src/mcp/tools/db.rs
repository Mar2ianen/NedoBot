//! Strict typed contracts for generic queries over reviewed public views.

use std::collections::BTreeMap;

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{internal_error, invalid_params};
use crate::features::chat_read_api::{ChatReadApi, query};

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectInput {
    pub table: String,
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub filters: Vec<FilterInput>,
    #[serde(default)]
    pub order_by: Vec<OrderByInput>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FetchRowInput {
    pub table: String,
    pub key: BTreeMap<String, Value>,
    #[serde(default)]
    pub columns: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadTextInput {
    pub table: String,
    pub column: String,
    /// Только полный primary key строки разрешённой view.
    pub key: BTreeMap<String, Value>,
    /// Смещение в символах Unicode, не байтах. Для JSONB это сериализованный sanitised JSON.
    #[serde(default)]
    pub offset: i64,
    /// От 1 до 12000 символов; по умолчанию 6000. JSONB ограничен 1 MiB до сериализации.
    pub limit: Option<i64>,
    /// revision предыдущей страницы, чтобы не смешивать отредактированные версии.
    pub revision: Option<String>,
}

pub async fn read_text(
    api: &ChatReadApi,
    input: ReadTextInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let request = query::TextReadRequest {
        table: input.table,
        column: input.column,
        key: input.key,
        offset: input.offset,
        limit: input.limit.unwrap_or(query::DEFAULT_TEXT_PAGE_CHARS),
        revision: input.revision,
    };
    query::validate_text_read(api.catalog(), &request)
        .map_err(|error| invalid_params(error.to_string()))?;
    api.read_public_text(request).await.map_err(|error| {
        if error.downcast_ref::<query::JsonbValueTooLarge>().is_some() {
            internal_error("JSONB value exceeds the 1 MiB read limit")
        } else {
            internal_error("text page unavailable or revision changed; restart at offset 0")
        }
    })
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CountInput {
    pub table: String,
    #[serde(default)]
    pub filters: Vec<FilterInput>,
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AggregateInput {
    pub table: String,
    pub operation: AggregateOperation,
    pub column: Option<String>,
    #[serde(default)]
    pub group_by: Vec<String>,
    #[serde(default)]
    pub filters: Vec<FilterInput>,
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchTextInput {
    pub table: String,
    pub column: String,
    pub query: String,
    #[serde(default)]
    pub columns: Vec<String>,
    pub match_mode: Option<SearchMatchMode>,
    pub case_sensitive: Option<bool>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AggregateOperation {
    Count,
    CountDistinct,
    Min,
    Max,
    Sum,
    Avg,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchMatchMode {
    Contains,
    WholeWord,
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilterInput {
    pub column: String,
    pub op: FilterOperation,
    pub value: Option<Value>,
    #[serde(default)]
    pub values: Vec<Value>,
    #[serde(default)]
    pub case_sensitive: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FilterOperation {
    Eq,
    Ne,
    Lt,
    Lte,
    Gt,
    Gte,
    In,
    NotIn,
    IsNull,
    IsNotNull,
    Contains,
    StartsWith,
    EndsWith,
    Between,
    WholeWord,
}
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrderByInput {
    pub column: String,
    pub direction: OrderDirection,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrderDirection {
    Asc,
    Desc,
}

impl From<FilterOperation> for query::FilterOp {
    fn from(value: FilterOperation) -> Self {
        match value {
            FilterOperation::Eq => Self::Eq,
            FilterOperation::Ne => Self::Ne,
            FilterOperation::Lt => Self::Lt,
            FilterOperation::Lte => Self::Lte,
            FilterOperation::Gt => Self::Gt,
            FilterOperation::Gte => Self::Gte,
            FilterOperation::In => Self::In,
            FilterOperation::NotIn => Self::NotIn,
            FilterOperation::IsNull => Self::IsNull,
            FilterOperation::IsNotNull => Self::IsNotNull,
            FilterOperation::Contains => Self::Contains,
            FilterOperation::StartsWith => Self::StartsWith,
            FilterOperation::EndsWith => Self::EndsWith,
            FilterOperation::Between => Self::Between,
            FilterOperation::WholeWord => Self::WholeWord,
        }
    }
}
impl From<OrderDirection> for query::OrderDirection {
    fn from(value: OrderDirection) -> Self {
        match value {
            OrderDirection::Asc => Self::Asc,
            OrderDirection::Desc => Self::Desc,
        }
    }
}
impl From<AggregateOperation> for query::Aggregate {
    fn from(value: AggregateOperation) -> Self {
        match value {
            AggregateOperation::Count => Self::Count,
            AggregateOperation::CountDistinct => Self::CountDistinct,
            AggregateOperation::Min => Self::Min,
            AggregateOperation::Max => Self::Max,
            AggregateOperation::Sum => Self::Sum,
            AggregateOperation::Avg => Self::Avg,
        }
    }
}
fn filters(values: Vec<FilterInput>) -> Vec<query::Filter> {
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

pub async fn select(
    api: &ChatReadApi,
    input: SelectInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let offset = query::decode_cursor(input.cursor.as_deref())
        .map_err(|_| invalid_params("invalid cursor"))?;
    let request = query::SelectRequest {
        table: input.table,
        columns: input.columns,
        filters: filters(input.filters),
        order_by: input
            .order_by
            .into_iter()
            .map(|value| query::OrderBy {
                column: value.column,
                direction: value.direction.into(),
            })
            .collect(),
        limit: input.limit,
        offset,
    };
    query::validate_select(api.catalog(), &request)
        .map_err(|err| invalid_params(err.to_string()))?;
    let page = api
        .select_public(request)
        .await
        .map_err(|_| internal_error("public select failed"))?;
    Ok(query::page_json(page))
}
pub fn validate_fetch_row(
    catalog: &crate::features::chat_read_api::catalog::PublicCatalog,
    input: &FetchRowInput,
) -> anyhow::Result<query::SelectRequest> {
    let description = catalog
        .describe_table(&input.table)
        .ok_or_else(|| anyhow::anyhow!("unknown table"))?;
    validate_full_primary_key(&description, &input.key)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let request = query::SelectRequest {
        table: input.table.clone(),
        columns: input.columns.clone(),
        filters: input
            .key
            .iter()
            .map(|(column, value)| query::Filter {
                column: column.clone(),
                op: query::FilterOp::Eq,
                value: Some(value.clone()),
                values: vec![],
                case_sensitive: false,
            })
            .collect(),
        order_by: vec![],
        limit: Some(1),
        offset: 0,
    };
    query::validate_select(catalog, &request)?;
    Ok(request)
}

pub async fn fetch_row(
    api: &ChatReadApi,
    input: FetchRowInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let request =
        validate_fetch_row(api.catalog(), &input).map_err(|err| invalid_params(err.to_string()))?;
    let page = api
        .select_public(request)
        .await
        .map_err(|_| internal_error("public row lookup failed"))?;
    Ok(fetch_row_output(page.rows.into_iter().next()))
}

fn fetch_row_output(row: Option<Value>) -> Value {
    json!({"row": row})
}

fn validate_full_primary_key(
    description: &Value,
    key: &BTreeMap<String, Value>,
) -> anyhow::Result<()> {
    let keys = description["primary_key"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid catalog"))?;
    if key.len() != keys.len()
        || !keys.iter().all(|primary_key| {
            primary_key
                .as_str()
                .is_some_and(|name| key.contains_key(name))
        })
    {
        anyhow::bail!("key must contain exactly the full primary key");
    }
    Ok(())
}
pub async fn count(
    api: &ChatReadApi,
    input: CountInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let filters = filters(input.filters);
    query::validate_count(api.catalog(), &input.table, &filters)
        .map_err(|err| invalid_params(err.to_string()))?;
    let count = api
        .count_public(input.table, filters)
        .await
        .map_err(|_| internal_error("public count failed"))?;
    Ok(count_output(count))
}

fn count_output(count: i64) -> Value {
    json!({"count": count})
}
pub async fn aggregate(
    api: &ChatReadApi,
    input: AggregateInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let request = query::AggregateRequest {
        table: input.table,
        operation: input.operation.into(),
        column: input.column,
        group_by: input.group_by,
        filters: filters(input.filters),
    };
    query::validate_aggregate(api.catalog(), &request)
        .map_err(|err| invalid_params(err.to_string()))?;
    let rows = api
        .aggregate_public(request)
        .await
        .map_err(|_| internal_error("public aggregate failed"))?;
    Ok(aggregate_output(rows))
}

fn aggregate_output(rows: Vec<Value>) -> Value {
    json!({"rows": rows})
}
pub async fn search_text(
    api: &ChatReadApi,
    input: SearchTextInput,
) -> Result<Value, crate::mcp::tools::ToolError> {
    let request = validate_search_text(api.catalog(), &input)
        .map_err(|err| invalid_params(err.to_string()))?;
    let page = api
        .select_public(request)
        .await
        .map_err(|_| internal_error("public text search failed"))?;
    Ok(query::page_json(page))
}

pub fn validate_search_text(
    catalog: &crate::features::chat_read_api::catalog::PublicCatalog,
    input: &SearchTextInput,
) -> anyhow::Result<query::SelectRequest> {
    anyhow::ensure!(!input.query.trim().is_empty(), "query must not be empty");
    let offset = query::decode_cursor(input.cursor.as_deref())
        .map_err(|_| anyhow::anyhow!("invalid cursor"))?;
    let op = match input.match_mode.as_ref() {
        Some(SearchMatchMode::WholeWord) => query::FilterOp::WholeWord,
        Some(SearchMatchMode::Contains) | None => query::FilterOp::Contains,
    };
    let request = query::SelectRequest {
        table: input.table.clone(),
        columns: input.columns.clone(),
        filters: vec![query::Filter {
            column: input.column.clone(),
            op,
            value: Some(Value::String(input.query.clone())),
            values: vec![],
            case_sensitive: input.case_sensitive.unwrap_or(false),
        }],
        order_by: vec![],
        limit: input.limit,
        offset,
    };
    query::validate_select(catalog, &request)?;
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_and_dynamic_db_outputs_keep_stable_shapes() {
        let count = count_output(i64::MAX);
        assert_eq!(count.as_object().unwrap().len(), 1);
        assert!(count["count"].is_i64());
        assert_eq!(count["count"].as_i64(), Some(i64::MAX));

        let found = fetch_row_output(Some(json!({"id": 7, "nullable": null})));
        assert_eq!(found.as_object().unwrap().len(), 1);
        assert!(found["row"].is_object());
        assert!(found["row"]["nullable"].is_null());
        let missing = fetch_row_output(None);
        assert_eq!(missing.as_object().unwrap().len(), 1);
        assert!(missing["row"].is_null());

        let aggregate = aggregate_output(vec![json!({"category": "visible", "count": 3})]);
        assert_eq!(aggregate.as_object().unwrap().len(), 1);
        assert!(aggregate["rows"].is_array());
        assert!(aggregate["rows"][0]["category"].is_string());
        assert!(aggregate["rows"][0]["count"].is_i64());
    }

    #[test]
    fn select_rejects_unknown_fields() {
        assert!(
            serde_json::from_value::<SelectInput>(
                json!({"table":"telegram_messages","unexpected":true})
            )
            .is_err()
        );
    }
    #[test]
    fn filter_rejects_unknown_fields() {
        assert!(
            serde_json::from_value::<FilterInput>(json!({"column":"text","op":"eq","bad":true}))
                .is_err()
        );
    }

    #[test]
    fn fetch_row_requires_exact_composite_primary_key() {
        let description = json!({"primary_key": ["chat_id", "message_id"]});
        let exact = BTreeMap::from([
            ("chat_id".to_string(), json!(-1)),
            ("message_id".to_string(), json!(2)),
        ]);
        assert!(validate_full_primary_key(&description, &exact).is_ok());

        for key in [
            BTreeMap::from([("chat_id".to_string(), json!(-1))]),
            BTreeMap::from([
                ("chat_id".to_string(), json!(-1)),
                ("message_id".to_string(), json!(2)),
                ("extra".to_string(), json!(3)),
            ]),
            BTreeMap::from([
                ("chat_id".to_string(), json!(-1)),
                ("wrong_id".to_string(), json!(2)),
            ]),
        ] {
            assert!(validate_full_primary_key(&description, &key).is_err());
        }
    }

    #[test]
    fn fetch_row_preflight_uses_reviewed_catalog_and_full_composite_key() {
        let scope = crate::features::chat_read_api::types::ChatReadScope::new(
            "nedonews",
            -1001932061163,
            Some(-1001575496091),
        )
        .unwrap();
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/config/mcp_db_manifest.toml");
        let catalog =
            crate::features::chat_read_api::catalog::PublicCatalog::load(manifest, &scope).unwrap();
        let input = FetchRowInput {
            table: "telegram_messages".to_owned(),
            key: BTreeMap::from([
                ("chat_id".to_owned(), json!(-1001932061163_i64)),
                ("message_id".to_owned(), json!(42_i64)),
            ]),
            columns: vec!["message_id".to_owned()],
        };

        let request = validate_fetch_row(&catalog, &input).unwrap();
        assert_eq!(request.table, "telegram_messages");
        assert_eq!(request.columns, ["message_id"]);
        assert_eq!(request.limit, Some(1));
        assert_eq!(request.filters.len(), 2);
        assert_eq!(request.offset, 0);

        let missing_key_part = FetchRowInput {
            key: BTreeMap::from([("chat_id".to_owned(), json!(-1001932061163_i64))]),
            ..input
        };
        assert!(validate_fetch_row(&catalog, &missing_key_part).is_err());
    }

    #[test]
    fn search_text_preflight_validates_query_cursor_and_search_operator() {
        let scope = crate::features::chat_read_api::types::ChatReadScope::new(
            "nedonews",
            -1001932061163,
            Some(-1001575496091),
        )
        .unwrap();
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/config/mcp_db_manifest.toml");
        let catalog =
            crate::features::chat_read_api::catalog::PublicCatalog::load(manifest, &scope).unwrap();
        let input = SearchTextInput {
            table: "telegram_messages".to_owned(),
            column: "text".to_owned(),
            query: "hello 👨‍👩‍👧‍👦".to_owned(),
            columns: vec!["message_id".to_owned()],
            match_mode: Some(SearchMatchMode::WholeWord),
            case_sensitive: Some(true),
            limit: Some(10),
            cursor: None,
        };

        let request = validate_search_text(&catalog, &input).unwrap();
        assert_eq!(request.filters.len(), 1);
        assert!(matches!(request.filters[0].op, query::FilterOp::WholeWord));
        assert_eq!(request.filters[0].value, Some(json!("hello 👨‍👩‍👧‍👦")));
        assert!(request.filters[0].case_sensitive);

        let invalid_cursor = SearchTextInput {
            cursor: Some("not-a-cursor".to_owned()),
            ..input
        };
        assert!(validate_search_text(&catalog, &invalid_cursor).is_err());

        let empty = SearchTextInput {
            query: " \t\n".to_owned(),
            cursor: None,
            ..invalid_cursor
        };
        assert!(validate_search_text(&catalog, &empty).is_err());
    }

    #[test]
    fn fetch_row_json_key_preserves_i64_values_beyond_javascript_safe_integer() {
        let input: FetchRowInput = serde_json::from_str(
            r#"{"table":"telegram_user_profiles","key":{"telegram_user_id":9007199254740993}}"#,
        )
        .unwrap();
        assert_eq!(
            input.key["telegram_user_id"].as_i64(),
            Some(9_007_199_254_740_993_i64)
        );
    }
}
