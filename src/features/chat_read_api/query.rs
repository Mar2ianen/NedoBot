//! Safe generic queries over manifest-reviewed `mcp_public` views.

use anyhow::{bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

use super::catalog::{CatalogColumn, CatalogTable, PublicCatalog};

pub const DEFAULT_LIMIT: i64 = 50;
pub const MAX_LIMIT: i64 = 200;
const MAX_FILTERS: usize = 12;
pub const MAX_COLUMNS: usize = 40;
pub const DEFAULT_TEXT_PAGE_CHARS: i64 = 6000;
pub const MAX_TEXT_PAGE_CHARS: i64 = 12000;
const MAX_TEXT_OFFSET: i64 = 1_000_000_000;
/// Avoid materializing arbitrarily large JSONB values while allowing reviewed public cells
/// that exceed the generic row preview budget to be paged through.
pub const MAX_JSON_READ_BYTES: i64 = 1024 * 1024;
pub const MAX_ORDER_COLUMNS: usize = 8;
const MAX_GROUPS: usize = 3;
const MAX_TEXT_CELL_CHARS: usize = 8_192;
const MAX_JSON_CELL_BYTES: usize = 4_096;
const MAX_TEXT_ARRAY_ITEMS: usize = 16;
const MAX_TEXT_ARRAY_ITEM_CHARS: usize = 256;
const MAX_INTEGER_ARRAY_ITEMS: usize = 128;
// RMCP дублирует результат в text и structured content, поэтому оставляем запас для wire envelope.
const MAX_LOGICAL_ROWS_BYTES: usize = 480 * 1024;
const TRUNCATION_MARKER_PREFIX: &str = "__mcp_truncated__";

#[derive(Clone, Debug)]
pub struct SelectRequest {
    pub table: String,
    pub columns: Vec<String>,
    pub filters: Vec<Filter>,
    pub order_by: Vec<OrderBy>,
    pub limit: Option<i64>,
    pub offset: i64,
}

#[derive(Clone, Debug)]
pub struct Filter {
    pub column: String,
    pub op: FilterOp,
    pub value: Option<Value>,
    pub values: Vec<Value>,
    pub case_sensitive: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterOp {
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

#[derive(Clone, Debug)]
pub struct OrderBy {
    pub column: String,
    pub direction: OrderDirection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderDirection {
    Asc,
    Desc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Aggregate {
    Count,
    CountDistinct,
    Min,
    Max,
    Sum,
    Avg,
}

#[derive(Clone, Debug)]
pub struct AggregateRequest {
    pub table: String,
    pub operation: Aggregate,
    pub column: Option<String>,
    pub group_by: Vec<String>,
    pub filters: Vec<Filter>,
}

#[derive(Clone, Debug)]
pub struct Page {
    pub rows: Vec<Value>,
    pub next_offset: Option<i64>,
    pub has_more: bool,
}

pub struct TextReadRequest {
    pub table: String,
    pub column: String,
    pub key: std::collections::BTreeMap<String, Value>,
    pub offset: i64,
    pub limit: i64,
    pub revision: Option<String>,
}

#[derive(Debug)]
pub struct JsonbValueTooLarge;

impl std::fmt::Display for JsonbValueTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("reviewed JSONB value exceeds the bounded read limit")
    }
}

impl std::error::Error for JsonbValueTooLarge {}

pub fn validate_text_read(
    catalog: &PublicCatalog,
    request: &TextReadRequest,
) -> anyhow::Result<()> {
    let definition = table(catalog, &request.table)?;
    ensure!(!is_sensitive_key(&request.column), "column is redacted");
    ensure!(
        request.key.len() == definition.primary_key.len()
            && definition
                .primary_key
                .iter()
                .all(|key| request.key.contains_key(key)),
        "key must contain exactly the full primary key"
    );
    ensure!(
        matches!(
            column(definition, &request.column)?.pg_type.as_str(),
            "text" | "character varying" | "character" | "jsonb"
        ),
        "column must be reviewed text or JSONB"
    );
    ensure!(
        (0..MAX_TEXT_OFFSET).contains(&request.offset),
        "invalid text offset"
    );
    ensure!(
        (1..=MAX_TEXT_PAGE_CHARS).contains(&request.limit),
        "text page limit must be in 1..=12000"
    );
    validate_count(catalog, &request.table, &text_key_filters(request))
}

fn text_key_filters(request: &TextReadRequest) -> Vec<Filter> {
    request
        .key
        .iter()
        .map(|(column, value)| Filter {
            column: column.clone(),
            op: FilterOp::Eq,
            value: Some(value.clone()),
            values: vec![],
            case_sensitive: true,
        })
        .collect()
}

/// Читаем полный reviewed text или sanitised JSONB по частям; generic SELECT остаётся ограниченным.
pub async fn read_text(
    pool: &PgPool,
    catalog: &PublicCatalog,
    request: TextReadRequest,
) -> anyhow::Result<Value> {
    validate_text_read(catalog, &request)?;
    let definition = table(catalog, &request.table)?;
    let name = quote(&request.column);
    let jsonb = column(definition, &request.column)?.pg_type == "jsonb";
    let mut sql = if jsonb {
        format!(
            "select case when octet_length({name}::text) <= {MAX_JSON_READ_BYTES} then {name} end as json_value, octet_length({name}::text)::bigint as total_bytes from mcp_public.{}",
            quote(&request.table)
        )
    } else {
        format!(
            "select substring({name} from $1::text::integer for $2::text::integer) as text, char_length({name})::bigint as total_chars, md5({name}) as revision from mcp_public.{}",
            quote(&request.table)
        )
    };
    let mut binds = if jsonb {
        Vec::new()
    } else {
        vec![(request.offset + 1).to_string(), request.limit.to_string()]
    };
    append_filters(
        &mut sql,
        definition,
        &text_key_filters(&request),
        &mut binds,
    )?;
    let row = bind_all(sqlx::query(sqlx::AssertSqlSafe(sql)), &binds)
        .fetch_optional(pool)
        .await?;
    let Some(row) = row else {
        return Ok(text_not_found_output());
    };
    let (text, total, revision) = if jsonb {
        let total_bytes: Option<i64> = row.try_get("total_bytes")?;
        if total_bytes.is_some_and(|bytes| bytes > MAX_JSON_READ_BYTES) {
            return Err(JsonbValueTooLarge.into());
        }
        let value: Option<Value> = row.try_get("json_value")?;
        let text = value
            .map(sanitize)
            .map(|value| serde_json::to_string(&value))
            .transpose()?;
        let total = text.as_ref().map(|text| text.chars().count() as i64);
        let revision = text.as_ref().map(|text| {
            Sha256::digest(text.as_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        });
        let page = text.as_ref().map(|text| {
            text.chars()
                .skip(request.offset as usize)
                .take(request.limit as usize)
                .collect::<String>()
        });
        (page, total, revision)
    } else {
        let text: Option<String> = row.try_get("text")?;
        let total: Option<i64> = row.try_get("total_chars")?;
        let revision: Option<String> = row.try_get("revision")?;
        (text, total, revision)
    };
    ensure!(
        request.revision.is_none() || request.revision == revision,
        "value revision changed; restart at offset 0"
    );
    ensure!(
        total.is_none_or(|total| request.offset <= total),
        "offset exceeds text length"
    );
    Ok(text_found_output(request, text, total, revision))
}

fn text_not_found_output() -> Value {
    json!({"found": false, "text": null, "has_more": false, "next_offset": null})
}

fn text_found_output(
    request: TextReadRequest,
    text: Option<String>,
    total_chars: Option<i64>,
    revision: Option<String>,
) -> Value {
    let returned_chars = text.as_ref().map_or(0, |text| text.chars().count() as i64);
    let has_more = total_chars.is_some_and(|total| request.offset + returned_chars < total);
    json!({
        "found": true,
        "table": request.table,
        "column": request.column,
        "key": request.key,
        "text": text,
        "offset": request.offset,
        "total_chars": total_chars,
        "returned_chars": returned_chars,
        "revision": revision,
        "has_more": has_more,
        "next_offset": has_more.then_some(request.offset + returned_chars),
    })
}

pub async fn select(
    pool: &PgPool,
    catalog: &PublicCatalog,
    request: SelectRequest,
) -> anyhow::Result<Page> {
    validate_select(catalog, &request)?;
    let definition = table(catalog, &request.table)?;
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT);
    let columns = effective_columns(definition, &request.columns)?;
    let selections = columns
        .iter()
        .map(|column_name| {
            let field = column(definition, column_name)?;
            selection(column_name, field)
        })
        .collect::<anyhow::Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    let mut sql = format!("select {selections} from mcp_public.{}", request.table);
    let mut binds = Vec::new();
    append_filters(&mut sql, definition, &request.filters, &mut binds)?;
    append_order(&mut sql, definition, &request.order_by)?;
    sql.push_str(&format!(" limit {} offset {}", limit + 1, request.offset));
    let mut rows = json_rows(pool, &sql, &binds).await?;
    let database_has_more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let (rows, budget_has_more) = sanitize_rows_within_budget(rows)?;
    let has_more = database_has_more || budget_has_more;
    Ok(Page {
        next_offset: has_more.then_some(request.offset + rows.len() as i64),
        rows,
        has_more,
    })
}

pub async fn count(
    pool: &PgPool,
    catalog: &PublicCatalog,
    table_name: String,
    filters: Vec<Filter>,
) -> anyhow::Result<i64> {
    validate_count(catalog, &table_name, &filters)?;
    let definition = table(catalog, &table_name)?;
    let mut sql = format!("select count(*)::bigint as count from mcp_public.{table_name}");
    let mut binds = Vec::new();
    append_filters(&mut sql, definition, &filters, &mut binds)?;
    let row = bind_all(sqlx::query(sqlx::AssertSqlSafe(sql)), &binds)
        .fetch_one(pool)
        .await?;
    row.try_get("count").map_err(Into::into)
}

pub async fn aggregate(
    pool: &PgPool,
    catalog: &PublicCatalog,
    request: AggregateRequest,
) -> anyhow::Result<Vec<Value>> {
    validate_aggregate(catalog, &request)?;
    let definition = table(catalog, &request.table)?;
    let expression = match request.operation {
        Aggregate::Count => "count(*)".to_owned(),
        Aggregate::CountDistinct
        | Aggregate::Min
        | Aggregate::Max
        | Aggregate::Sum
        | Aggregate::Avg => {
            let column_name = request
                .column
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("aggregate column is required"))?;
            column(definition, column_name)?;
            let operation = match request.operation {
                Aggregate::CountDistinct => "count(distinct",
                Aggregate::Min => "min",
                Aggregate::Max => "max",
                Aggregate::Sum => "sum",
                Aggregate::Avg => "avg",
                Aggregate::Count => unreachable!(),
            };
            if request.operation == Aggregate::CountDistinct {
                format!("{operation} {})", quote(column_name))
            } else {
                format!("{operation}({})", quote(column_name))
            }
        }
    };
    for group in &request.group_by {
        validate_group_column(column(definition, group)?)?;
    }
    let groups = request
        .group_by
        .iter()
        .map(|value| quote(value))
        .collect::<Vec<_>>()
        .join(", ");
    let mut sql = if groups.is_empty() {
        format!(
            "select {expression} as value from mcp_public.{}",
            request.table
        )
    } else {
        format!(
            "select {groups}, {expression} as value from mcp_public.{}",
            request.table
        )
    };
    let mut binds = Vec::new();
    append_filters(&mut sql, definition, &request.filters, &mut binds)?;
    if !groups.is_empty() {
        append_group_order(&mut sql, &groups);
    }
    let (rows, truncated) = sanitize_rows_within_budget(json_rows(pool, &sql, &binds).await?)?;
    ensure!(
        !truncated,
        "public aggregate response exceeds {MAX_LOGICAL_ROWS_BYTES} bytes"
    );
    Ok(rows)
}

pub fn validate_select(catalog: &PublicCatalog, request: &SelectRequest) -> anyhow::Result<()> {
    ensure!(request.filters.len() <= MAX_FILTERS, "too many filters");
    let definition = table(catalog, &request.table)?;
    effective_columns(definition, &request.columns)?;
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT);
    ensure!(
        (1..=MAX_LIMIT).contains(&limit),
        "limit must be between 1 and {MAX_LIMIT}"
    );
    ensure!(request.offset >= 0, "offset must not be negative");

    let mut sql = String::new();
    let mut binds = Vec::new();
    validate_scope_filters(&catalog.scope(), &request.filters)?;
    append_filters(&mut sql, definition, &request.filters, &mut binds)?;
    validate_order_columns(&request.order_by)?;
    append_order(&mut sql, definition, &request.order_by)?;
    Ok(())
}

pub fn validate_count(
    catalog: &PublicCatalog,
    table_name: &str,
    filters: &[Filter],
) -> anyhow::Result<()> {
    ensure!(filters.len() <= MAX_FILTERS, "too many filters");
    let definition = table(catalog, table_name)?;
    let mut sql = String::new();
    let mut binds = Vec::new();
    validate_scope_filters(&catalog.scope(), filters)?;
    append_filters(&mut sql, definition, filters, &mut binds)
}

pub fn validate_aggregate(
    catalog: &PublicCatalog,
    request: &AggregateRequest,
) -> anyhow::Result<()> {
    ensure!(
        request.filters.len() <= MAX_FILTERS && request.group_by.len() <= MAX_GROUPS,
        "too many filters or grouping columns"
    );
    let definition = table(catalog, &request.table)?;
    match request.operation {
        Aggregate::Count => ensure!(request.column.is_none(), "count does not accept a column"),
        Aggregate::CountDistinct
        | Aggregate::Min
        | Aggregate::Max
        | Aggregate::Sum
        | Aggregate::Avg => {
            let column_name = request
                .column
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("aggregate column is required"))?;
            validate_aggregate_column(request.operation, column(definition, column_name)?)?;
        }
    }
    for group in &request.group_by {
        validate_group_column(column(definition, group)?)?;
    }
    let mut sql = String::new();
    let mut binds = Vec::new();
    validate_scope_filters(&catalog.scope(), &request.filters)?;
    append_filters(&mut sql, definition, &request.filters, &mut binds)
}

fn validate_scope_filters(
    scope: &super::types::ChatReadScope,
    filters: &[Filter],
) -> anyhow::Result<()> {
    for filter in filters {
        let allowed = match filter.column.as_str() {
            "chat_id" | "discussion_chat_id" => Some(scope.discussion_chat_id),
            "source_channel_id" => scope.source_channel_id,
            _ => continue,
        };
        ensure!(
            matches!(filter.op, FilterOp::Eq | FilterOp::In),
            "scope columns only allow exact in-scope equality filters"
        );
        let values = filter
            .value
            .iter()
            .chain(filter.values.iter())
            .collect::<Vec<_>>();
        ensure!(
            !values.is_empty(),
            "scope filter requires an allowed chat id"
        );
        ensure!(
            allowed
                .is_some_and(|allowed| values.iter().all(|value| value.as_i64() == Some(allowed))),
            "MCP query requested a chat outside the configured instance scope"
        );
    }
    Ok(())
}

fn table<'a>(catalog: &'a PublicCatalog, name: &str) -> anyhow::Result<&'a CatalogTable> {
    catalog
        .tables
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("unknown table"))
}
fn column<'a>(
    table: &'a CatalogTable,
    name: &str,
) -> anyhow::Result<&'a super::catalog::CatalogColumn> {
    table
        .columns
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("unknown column"))
}

fn effective_columns(
    definition: &CatalogTable,
    requested: &[String],
) -> anyhow::Result<Vec<String>> {
    let columns = if requested.is_empty() {
        definition.columns.keys().cloned().collect()
    } else {
        requested.to_vec()
    };
    ensure!(
        columns.len() <= MAX_COLUMNS,
        "too many effective columns (maximum is {MAX_COLUMNS})"
    );
    for name in &columns {
        column(definition, name)?;
    }
    Ok(columns)
}

fn selection(name: &str, field: &CatalogColumn) -> anyhow::Result<Vec<String>> {
    let quoted = quote(name);
    let marker = quote(&format!("{TRUNCATION_MARKER_PREFIX}{name}"));
    let (expression, truncated) = match field.pg_type.as_str() {
        "text" => (
            format!(
                "case when char_length({quoted}) > {MAX_TEXT_CELL_CHARS} then left({quoted}, {}) || '…' else {quoted} end",
                MAX_TEXT_CELL_CHARS - 1
            ),
            format!("char_length({quoted}) > {MAX_TEXT_CELL_CHARS}"),
        ),
        "jsonb" => (
            format!(
                "case when octet_length({quoted}::text) > {MAX_JSON_CELL_BYTES} then jsonb_build_object('_truncated', true) else {quoted} end"
            ),
            format!("octet_length({quoted}::text) > {MAX_JSON_CELL_BYTES}"),
        ),
        "text[]" => (
            format!(
                "case when {quoted} is null then null else array(select case when char_length(item) > {MAX_TEXT_ARRAY_ITEM_CHARS} then left(item, {}) || '…' else item end from unnest({quoted}) as item limit {MAX_TEXT_ARRAY_ITEMS}) end",
                MAX_TEXT_ARRAY_ITEM_CHARS - 1
            ),
            format!(
                "cardinality({quoted}) > {MAX_TEXT_ARRAY_ITEMS} or exists (select 1 from unnest({quoted}) as item where char_length(item) > {MAX_TEXT_ARRAY_ITEM_CHARS})"
            ),
        ),
        "integer[]" => (
            format!(
                "case when cardinality({quoted}) > {MAX_INTEGER_ARRAY_ITEMS} then {quoted}[1:{MAX_INTEGER_ARRAY_ITEMS}] else {quoted} end"
            ),
            format!("cardinality({quoted}) > {MAX_INTEGER_ARRAY_ITEMS}"),
        ),
        _ => return Ok(vec![format!("{quoted} as {quoted}")]),
    };
    Ok(vec![
        format!("{expression} as {quoted}"),
        format!("{truncated} as {marker}"),
    ])
}

fn quote(value: &str) -> String {
    format!("\"{value}\"")
}

fn validate_order_columns(order: &[OrderBy]) -> anyhow::Result<()> {
    ensure!(
        order.len() <= MAX_ORDER_COLUMNS,
        "too many order columns (maximum is {MAX_ORDER_COLUMNS})"
    );
    Ok(())
}

fn append_group_order(sql: &mut String, groups: &str) {
    sql.push_str(&format!(
        " group by {groups} order by {groups} asc limit 500"
    ));
}

fn append_order(
    sql: &mut String,
    definition: &CatalogTable,
    order: &[OrderBy],
) -> anyhow::Result<()> {
    let mut values = if order.is_empty() {
        definition
            .primary_key
            .iter()
            .map(|name| quote(name))
            .collect()
    } else {
        order
            .iter()
            .map(|item| {
                column(definition, &item.column)?;
                Ok(format!(
                    "{} {}",
                    quote(&item.column),
                    match item.direction {
                        OrderDirection::Asc => "asc",
                        OrderDirection::Desc => "desc",
                    }
                ))
            })
            .collect::<anyhow::Result<Vec<_>>>()?
    };
    if !order.is_empty() {
        for key in &definition.primary_key {
            if !order.iter().any(|item| item.column == *key) {
                values.push(format!("{} asc", quote(key)));
            }
        }
    }
    sql.push_str(" order by ");
    sql.push_str(&values.join(", "));
    Ok(())
}

fn append_filters(
    sql: &mut String,
    definition: &CatalogTable,
    filters: &[Filter],
    binds: &mut Vec<String>,
) -> anyhow::Result<()> {
    if filters.is_empty() {
        return Ok(());
    }
    let mut parts = Vec::new();
    for filter in filters {
        let field = column(definition, &filter.column)?;
        validate_filter(field, filter)?;
        let kind = column_kind(field)?;
        let name = quote(&filter.column);
        let cast = safe_type(&field.pg_type)?;
        let single = |value: &Option<Value>, binds: &mut Vec<String>| -> anyhow::Result<String> {
            binds.push(value_text(
                value
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("filter value is required"))?,
                kind,
            )?);
            Ok(format!("${}::{cast}", binds.len()))
        };
        let part = match filter.op {
            FilterOp::Eq => format!("{name} = {}", single(&filter.value, binds)?),
            FilterOp::Ne => format!("{name} <> {}", single(&filter.value, binds)?),
            FilterOp::Lt => format!("{name} < {}", single(&filter.value, binds)?),
            FilterOp::Lte => format!("{name} <= {}", single(&filter.value, binds)?),
            FilterOp::Gt => format!("{name} > {}", single(&filter.value, binds)?),
            FilterOp::Gte => format!("{name} >= {}", single(&filter.value, binds)?),
            FilterOp::IsNull => format!("{name} is null"),
            FilterOp::IsNotNull => format!("{name} is not null"),
            FilterOp::Contains | FilterOp::StartsWith | FilterOp::EndsWith => {
                let value = value_text(
                    filter
                        .value
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("filter value is required"))?,
                    kind,
                )?;
                let pattern = match filter.op {
                    FilterOp::Contains => format!("%{}%", escape_like_literal(&value)),
                    FilterOp::StartsWith => format!("{}%", escape_like_literal(&value)),
                    FilterOp::EndsWith => format!("%{}", escape_like_literal(&value)),
                    _ => unreachable!(),
                };
                binds.push(pattern);
                format!(
                    "{name}::text {} ${} escape '\\'",
                    if filter.case_sensitive {
                        "like"
                    } else {
                        "ilike"
                    },
                    binds.len()
                )
            }
            FilterOp::WholeWord => {
                let value = value_text(
                    filter
                        .value
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("filter value is required"))?,
                    kind,
                )?;
                binds.push(format!(r"\m{}\M", regex_literal(&value)));
                format!(
                    "{name}::text {} ${}",
                    if filter.case_sensitive { "~" } else { "~*" },
                    binds.len()
                )
            }
            FilterOp::Between => {
                ensure!(filter.values.len() == 2, "between requires two values");
                binds.push(value_text(&filter.values[0], kind)?);
                let first = binds.len();
                binds.push(value_text(&filter.values[1], kind)?);
                format!(
                    "{name} between ${first}::{cast} and ${}::{cast}",
                    binds.len()
                )
            }
            FilterOp::In | FilterOp::NotIn => {
                ensure!(
                    !filter.values.is_empty() && filter.values.len() <= 100,
                    "in requires 1 to 100 values"
                );
                let items = filter
                    .values
                    .iter()
                    .map(|value| {
                        binds.push(value_text(value, kind)?);
                        Ok(format!("${}::{cast}", binds.len()))
                    })
                    .collect::<anyhow::Result<Vec<_>>>()?;
                format!(
                    "{name} {} in ({})",
                    if filter.op == FilterOp::NotIn {
                        "not"
                    } else {
                        ""
                    },
                    items.join(", ")
                )
            }
        };
        parts.push(part);
    }
    sql.push_str(" where ");
    sql.push_str(&parts.join(" and "));
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ColumnKind {
    BigInteger,
    Integer,
    SmallInteger,
    Double,
    Boolean,
    Text,
    Timestamp,
    Json,
    Array,
}

fn column_kind(field: &CatalogColumn) -> anyhow::Result<ColumnKind> {
    match field.pg_type.as_str() {
        "bigint" => Ok(ColumnKind::BigInteger),
        "integer" => Ok(ColumnKind::Integer),
        "smallint" => Ok(ColumnKind::SmallInteger),
        "double precision" => Ok(ColumnKind::Double),
        "boolean" => Ok(ColumnKind::Boolean),
        "text" => Ok(ColumnKind::Text),
        "timestamp with time zone" => Ok(ColumnKind::Timestamp),
        "jsonb" => Ok(ColumnKind::Json),
        "text[]" | "integer[]" => Ok(ColumnKind::Array),
        _ => bail!("unsupported manifest column type"),
    }
}

fn validate_group_column(field: &CatalogColumn) -> anyhow::Result<()> {
    ensure!(
        matches!(
            column_kind(field)?,
            ColumnKind::BigInteger
                | ColumnKind::Integer
                | ColumnKind::SmallInteger
                | ColumnKind::Double
                | ColumnKind::Boolean
                | ColumnKind::Timestamp
        ),
        "grouping variable-size columns is not supported"
    );
    Ok(())
}

fn validate_aggregate_column(operation: Aggregate, field: &CatalogColumn) -> anyhow::Result<()> {
    let kind = column_kind(field)?;
    let supported = match operation {
        Aggregate::CountDistinct => true,
        Aggregate::Min | Aggregate::Max => matches!(
            kind,
            ColumnKind::BigInteger
                | ColumnKind::Integer
                | ColumnKind::SmallInteger
                | ColumnKind::Double
                | ColumnKind::Text
                | ColumnKind::Timestamp
        ),
        Aggregate::Sum | Aggregate::Avg => matches!(
            kind,
            ColumnKind::BigInteger
                | ColumnKind::Integer
                | ColumnKind::SmallInteger
                | ColumnKind::Double
        ),
        Aggregate::Count => unreachable!(),
    };
    ensure!(supported, "aggregate is not supported for this column type");
    Ok(())
}

fn validate_filter(field: &CatalogColumn, filter: &Filter) -> anyhow::Result<()> {
    let kind = column_kind(field)?;
    let requires_value = matches!(
        filter.op,
        FilterOp::Eq
            | FilterOp::Ne
            | FilterOp::Lt
            | FilterOp::Lte
            | FilterOp::Gt
            | FilterOp::Gte
            | FilterOp::Contains
            | FilterOp::StartsWith
            | FilterOp::EndsWith
            | FilterOp::WholeWord
    );
    if requires_value {
        ensure!(filter.value.is_some(), "filter value is required");
        ensure!(filter.values.is_empty(), "filter does not accept values");
    }
    if matches!(filter.op, FilterOp::In | FilterOp::NotIn) {
        ensure!(filter.value.is_none(), "in filter does not accept value");
        ensure!(
            !filter.values.is_empty() && filter.values.len() <= 100,
            "in requires 1 to 100 values"
        );
    }
    if filter.op == FilterOp::Between {
        ensure!(
            filter.value.is_none(),
            "between filter does not accept value"
        );
        ensure!(filter.values.len() == 2, "between requires two values");
    }
    if matches!(filter.op, FilterOp::IsNull | FilterOp::IsNotNull) {
        ensure!(
            filter.value.is_none() && filter.values.is_empty(),
            "null filter does not accept values"
        );
        return Ok(());
    }
    ensure!(
        kind != ColumnKind::Array,
        "filtering array columns is not supported"
    );
    if matches!(
        filter.op,
        FilterOp::Contains | FilterOp::StartsWith | FilterOp::EndsWith | FilterOp::WholeWord
    ) {
        ensure!(
            kind == ColumnKind::Text,
            "text matching requires a text column"
        );
    }
    if matches!(
        filter.op,
        FilterOp::Lt | FilterOp::Lte | FilterOp::Gt | FilterOp::Gte | FilterOp::Between
    ) {
        ensure!(
            matches!(
                kind,
                ColumnKind::BigInteger
                    | ColumnKind::Integer
                    | ColumnKind::SmallInteger
                    | ColumnKind::Double
                    | ColumnKind::Text
                    | ColumnKind::Timestamp
            ),
            "comparison is not supported for this column type"
        );
    }
    if let Some(value) = &filter.value {
        validate_value(kind, value)?;
    }
    for value in &filter.values {
        validate_value(kind, value)?;
    }
    Ok(())
}

fn validate_value(kind: ColumnKind, value: &Value) -> anyhow::Result<()> {
    ensure!(!value.is_null(), "null must use is_null");
    match kind {
        ColumnKind::BigInteger => ensure!(value.as_i64().is_some(), "expected a bigint value"),
        ColumnKind::Integer => ensure!(
            value
                .as_i64()
                .is_some_and(|value| i32::try_from(value).is_ok()),
            "expected an integer value"
        ),
        ColumnKind::SmallInteger => ensure!(
            value
                .as_i64()
                .is_some_and(|value| i16::try_from(value).is_ok()),
            "expected a smallint value"
        ),
        ColumnKind::Double => ensure!(value.is_number(), "expected a numeric value"),
        ColumnKind::Boolean => ensure!(value.is_boolean(), "expected a boolean value"),
        ColumnKind::Text => ensure!(value.is_string(), "expected a text value"),
        ColumnKind::Timestamp => {
            let value = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("expected an RFC 3339 timestamp"))?;
            sqlx::types::chrono::DateTime::parse_from_rfc3339(value)
                .map_err(|_| anyhow::anyhow!("expected an RFC 3339 timestamp"))?;
        }
        ColumnKind::Json => {}
        ColumnKind::Array => bail!("filtering array columns is not supported"),
    }
    Ok(())
}

fn safe_type(value: &str) -> anyhow::Result<&str> {
    match value {
        "bigint"
        | "integer"
        | "smallint"
        | "double precision"
        | "boolean"
        | "text"
        | "timestamp with time zone"
        | "jsonb"
        | "text[]"
        | "integer[]" => Ok(value),
        _ => bail!("unsupported manifest column type"),
    }
}
fn value_text(value: &Value, kind: ColumnKind) -> anyhow::Result<String> {
    if kind == ColumnKind::Json {
        return Ok(serde_json::to_string(value)?);
    }
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Number(value) => Ok(value.to_string()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Null => bail!("null must use is_null"),
        _ => bail!("expected a scalar value"),
    }
}
fn regex_literal(value: &str) -> String {
    value
        .chars()
        .flat_map(|ch| {
            if matches!(
                ch,
                '\\' | '.'
                    | '^'
                    | '$'
                    | '|'
                    | '?'
                    | '*'
                    | '+'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '-'
            ) {
                vec!['\\', ch]
            } else {
                vec![ch]
            }
        })
        .collect()
}

fn escape_like_literal(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}
// Вызывающие функции сверяют имена и операторы с reviewed catalog;
// значения фильтров остаются позиционными bind-параметрами.
async fn json_rows(pool: &PgPool, sql: &str, binds: &[String]) -> anyhow::Result<Vec<Value>> {
    let sql = format!("select to_jsonb(result_row) as row from ({sql}) result_row");
    bind_all(sqlx::query(sqlx::AssertSqlSafe(sql)), binds)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|row| {
            row.try_get::<sqlx::types::Json<Value>, _>("row")
                .map(|value| value.0)
                .map_err(Into::into)
        })
        .collect()
}
fn bind_all<'a>(
    mut query: sqlx::query::Query<'a, sqlx::Postgres, sqlx::postgres::PgArguments>,
    binds: &'a [String],
) -> sqlx::query::Query<'a, sqlx::Postgres, sqlx::postgres::PgArguments> {
    for value in binds {
        query = query.bind(value);
    }
    query
}
fn is_sensitive_key(key: &str) -> bool {
    let normalized = key
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| byte.to_ascii_lowercase())
        .collect::<Vec<_>>();
    if [
        "token",
        "bottoken",
        "accesstoken",
        "refreshtoken",
        "apikey",
        "secret",
        "password",
        "authorization",
        "cookie",
        "databaseurl",
        "dsn",
        "privatekey",
        "clientsecret",
        "webhooksecret",
        "invitelink",
        "signedurl",
    ]
    .iter()
    .any(|name| normalized == name.as_bytes())
    {
        return true;
    }

    sensitive_key_suffix(key)
}

fn sensitive_key_suffix(key: &str) -> bool {
    let mut previous = None;
    let mut segment = String::new();
    let mut segments = Vec::new();
    let mut chars = key.chars().peekable();
    while let Some(ch) = chars.next() {
        if !ch.is_ascii_alphanumeric() {
            if !segment.is_empty() {
                segments.push(std::mem::take(&mut segment));
            }
            previous = None;
            continue;
        }
        let next_is_lowercase = chars.peek().is_some_and(|next| next.is_ascii_lowercase());
        if ch.is_ascii_uppercase()
            && !segment.is_empty()
            && (previous.is_some_and(|previous: char| previous.is_ascii_lowercase())
                || (previous.is_some_and(|previous: char| previous.is_ascii_uppercase())
                    && next_is_lowercase))
        {
            segments.push(std::mem::take(&mut segment));
        }
        segment.push(ch.to_ascii_lowercase());
        previous = Some(ch);
    }
    if !segment.is_empty() {
        segments.push(segment);
    }
    matches!(
        segments.last().map(String::as_str),
        Some("key" | "token" | "secret" | "password")
    )
}

fn sanitize_rows_within_budget(rows: Vec<Value>) -> anyhow::Result<(Vec<Value>, bool)> {
    let mut bytes = 2;
    let mut sanitized = Vec::with_capacity(rows.len());
    for row in rows {
        let row = sanitize(row);
        let row_bytes = serde_json::to_vec(&row)?.len() + 1;
        if bytes + row_bytes > MAX_LOGICAL_ROWS_BYTES {
            ensure!(
                !sanitized.is_empty(),
                "single public query row exceeds logical rows budget"
            );
            return Ok((sanitized, true));
        }
        bytes += row_bytes;
        sanitized.push(row);
    }
    Ok((sanitized, false))
}

fn sanitize(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.into_iter().map(sanitize).collect()),
        Value::Object(values) => {
            let mut sanitized = serde_json::Map::new();
            let mut truncated_fields = Vec::new();
            for (key, value) in values {
                if let Some(field) = key.strip_prefix(TRUNCATION_MARKER_PREFIX) {
                    if value == Value::Bool(true) {
                        truncated_fields.push(Value::String(field.to_owned()));
                    }
                    continue;
                }
                let value = if is_sensitive_key(&key) {
                    Value::String("<redacted>".into())
                } else {
                    sanitize(value)
                };
                sanitized.insert(key, value);
            }
            if !truncated_fields.is_empty() {
                sanitized.insert(
                    "_truncated_fields".to_owned(),
                    Value::Array(truncated_fields),
                );
            }
            Value::Object(sanitized)
        }
        other => other,
    }
}

pub fn page_json(page: Page) -> Value {
    json!({"rows": page.rows, "next_cursor": page.next_offset.map(encode_cursor), "has_more": page.has_more})
}
pub fn encode_cursor(offset: i64) -> String {
    base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        offset.to_be_bytes(),
    )
}
pub fn decode_cursor(cursor: Option<&str>) -> anyhow::Result<i64> {
    let Some(cursor) = cursor else { return Ok(0) };
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, cursor)?;
    ensure!(bytes.len() == 8, "invalid cursor");
    let mut raw = [0; 8];
    raw.copy_from_slice(&bytes);
    let offset = i64::from_be_bytes(raw);
    ensure!(offset >= 0, "invalid cursor");
    Ok(offset)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn page_json_pins_complete_envelope_and_nullable_cursor() {
        let next = page_json(Page {
            rows: vec![json!({"id": 7, "label": "visible", "nullable": null})],
            next_offset: Some(8),
            has_more: true,
        });
        let object = next.as_object().unwrap();
        assert_eq!(object.len(), 3);
        assert!(object.contains_key("rows"));
        assert!(object.contains_key("next_cursor"));
        assert!(object.contains_key("has_more"));
        assert!(next["rows"].is_array());
        assert_eq!(next["rows"][0]["id"].as_i64(), Some(7));
        assert!(next["rows"][0]["label"].is_string());
        assert!(next["rows"][0]["nullable"].is_null());
        assert_eq!(
            next["next_cursor"].as_str(),
            Some(encode_cursor(8).as_str())
        );
        assert!(next["has_more"].as_bool().unwrap());

        let final_page = page_json(Page {
            rows: Vec::new(),
            next_offset: None,
            has_more: false,
        });
        assert!(final_page["rows"].as_array().unwrap().is_empty());
        assert!(final_page["next_cursor"].is_null());
        assert!(!final_page["has_more"].as_bool().unwrap());
    }

    #[test]
    fn text_read_outputs_pin_missing_and_paginated_value_shapes() {
        let missing = text_not_found_output();
        assert_eq!(missing.as_object().unwrap().len(), 4);
        assert_eq!(missing["found"], false);
        assert!(missing["text"].is_null());
        assert_eq!(missing["has_more"], false);
        assert!(missing["next_offset"].is_null());

        let found = text_found_output(
            TextReadRequest {
                table: "telegram_messages".into(),
                column: "text".into(),
                key: BTreeMap::from([
                    ("chat_id".into(), json!(-1)),
                    ("message_id".into(), json!(42)),
                ]),
                offset: 1,
                limit: 2,
                revision: None,
            },
            Some("é🧪".into()),
            Some(5),
            Some("a".repeat(64)),
        );
        assert_eq!(found.as_object().unwrap().len(), 11);
        for key in [
            "found",
            "table",
            "column",
            "key",
            "text",
            "offset",
            "total_chars",
            "returned_chars",
            "revision",
            "has_more",
            "next_offset",
        ] {
            assert!(
                found.as_object().unwrap().contains_key(key),
                "missing {key}"
            );
        }
        assert_eq!(found["found"], true);
        assert!(found["table"].is_string());
        assert!(found["column"].is_string());
        assert!(found["key"].is_object());
        assert_eq!(found["text"], "é🧪");
        assert_eq!(found["offset"], 1);
        assert_eq!(found["total_chars"], 5);
        assert_eq!(found["returned_chars"], 2);
        assert_eq!(found["revision"].as_str().unwrap().len(), 64);
        assert_eq!(found["has_more"], true);
        assert_eq!(found["next_offset"], 3);
    }
    use crate::features::chat_read_api::catalog::{
        CatalogColumn, CatalogScope, CatalogTable, PublicCatalog,
    };
    use crate::features::chat_read_api::types::ChatReadScope;

    fn table(primary_key: &[&str]) -> CatalogTable {
        let mut columns = BTreeMap::new();
        for name in ["id", "created_at", "message_id"] {
            columns.insert(
                name.to_string(),
                CatalogColumn {
                    pg_type: "bigint".to_string(),
                    nullable: false,
                },
            );
        }
        CatalogTable {
            description: "test".to_string(),
            primary_key: primary_key.iter().map(ToString::to_string).collect(),
            approximate_rows: None,
            columns,
        }
    }

    fn catalog(columns: &[(&str, &str)]) -> PublicCatalog {
        let mut definition = table(&["id"]);
        for (name, pg_type) in columns {
            definition.columns.insert(
                (*name).to_string(),
                CatalogColumn {
                    pg_type: (*pg_type).to_string(),
                    nullable: true,
                },
            );
        }
        PublicCatalog {
            version: 1,
            source_schema: "public".to_string(),
            public_schema: "mcp_public".to_string(),
            scope: CatalogScope {
                instance_id: Some("test".to_string()),
                discussion_chat_id: 1,
                source_channel_id: Some(2),
            },
            runtime_scope: Some(ChatReadScope::new("test", 1, Some(2)).unwrap()),
            tables: BTreeMap::from([("test".to_string(), definition)]),
        }
    }

    fn filter(column: &str, op: FilterOp, value: Option<Value>, values: Vec<Value>) -> Filter {
        Filter {
            column: column.to_string(),
            op,
            value,
            values,
            case_sensitive: false,
        }
    }

    #[test]
    fn scope_filters_reject_forged_chat_ids_and_broad_operators() {
        let scope = ChatReadScope::new("synthetic", -2001, Some(-2002)).unwrap();
        assert!(
            validate_scope_filters(
                &scope,
                &[filter("chat_id", FilterOp::Eq, Some(json!(-2003)), vec![])],
            )
            .is_err()
        );
        assert!(
            validate_scope_filters(
                &scope,
                &[filter("chat_id", FilterOp::Ne, Some(json!(-2001)), vec![])],
            )
            .is_err()
        );
        assert!(
            validate_scope_filters(
                &scope,
                &[filter(
                    "source_channel_id",
                    FilterOp::In,
                    None,
                    vec![json!(-2002), json!(-2003)]
                )],
            )
            .is_err()
        );
        assert!(
            validate_scope_filters(
                &scope,
                &[filter("chat_id", FilterOp::Eq, Some(json!(-2001)), vec![])],
            )
            .is_ok()
        );
    }

    #[test]
    fn cursor_round_trip() {
        assert_eq!(decode_cursor(Some(&encode_cursor(42))).unwrap(), 42);
    }

    #[test]
    fn generated_sql_like_filter_values_are_bound_not_interpolated() {
        use proptest::{
            prelude::*,
            test_runner::{Config, RngSeed, TestRunner},
        };

        let seed = std::env::var("NEDOBOT_PROPTEST_SEED")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0x10_01_02_03_04_05_06_07);
        let fragments = prop_oneof![
            Just("' OR 1=1 --"),
            Just("'; DROP TABLE mcp_public.test; --"),
            Just("\\' UNION SELECT current_user --"),
            Just("%_\\"),
            Just("$1::text; SELECT pg_sleep(10)"),
            Just("\u{202e}--\n/* synthetic */"),
        ];
        let values = proptest::collection::vec(fragments, 1..=24).prop_map(|parts| parts.concat());
        let catalog = catalog(&[("message_text", "text")]);
        let definition = catalog.tables.get("test").unwrap();
        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..Config::default()
        });
        runner.run(&values, |payload| {
            let mut sql = String::new();
            let mut binds = Vec::new();
            append_filters(
                &mut sql,
                definition,
                &[filter("message_text", FilterOp::Eq, Some(json!(payload)), vec![])],
                &mut binds,
            )
            .expect("catalog-reviewed text value must validate");
            prop_assert_eq!(binds, vec![payload.clone()]);
            prop_assert!(!sql.contains(&payload));
            prop_assert!(sql.contains("\"message_text\" = $1::text"));
            Ok(())
        }).unwrap_or_else(|error| panic!(
            "case_id=mcp-sql-bindings seed={seed} sha={} replay=sh scripts/replay_quality_case.sh mcp-sql-bindings {seed}: {error}",
            std::env::var("NEDOBOT_TEST_SHA").unwrap_or_else(|_| "local-unpinned".to_owned())
        ));
    }

    #[test]
    fn generated_forged_chat_ids_are_rejected_by_scope_policy() {
        use proptest::{
            prelude::*,
            test_runner::{Config, RngSeed, TestRunner},
        };

        let seed = std::env::var("NEDOBOT_PROPTEST_SEED")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0x10_08_07_06_05_04_03_02);
        let scope = ChatReadScope::new("community_a", -2001, Some(-2002)).unwrap();
        // Telegram supergroup IDs are negative; exercise that real-shaped
        // domain and explicitly cover another -100... group ID.
        let forged_ids = (-i64::MAX..=-1_i64).prop_filter("foreign chat ID", |chat_id| {
            *chat_id != scope.discussion_chat_id && Some(*chat_id) != scope.source_channel_id
        });
        for forged_chat_id in [-100_900_000_001_i64, -2003] {
            assert!(
                validate_scope_filters(
                    &scope,
                    &[filter(
                        "chat_id",
                        FilterOp::Eq,
                        Some(json!(forged_chat_id)),
                        vec![],
                    )],
                )
                .is_err()
            );
        }
        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..Config::default()
        });
        runner.run(&forged_ids, |forged_chat_id| {
            let request = [filter(
                "chat_id",
                FilterOp::Eq,
                Some(json!(forged_chat_id)),
                vec![],
            )];
            prop_assert_ne!(forged_chat_id, scope.discussion_chat_id);
            prop_assert!(validate_scope_filters(&scope, &request).is_err());
            Ok(())
        }).unwrap_or_else(|error| panic!(
            "case_id=mcp-forged-scope seed={seed} sha={} replay=sh scripts/replay_quality_case.sh mcp-forged-scope {seed}: {error}",
            std::env::var("NEDOBOT_TEST_SHA").unwrap_or_else(|_| "local-unpinned".to_owned())
        ));
    }

    #[test]
    fn generated_nonnegative_cursors_round_trip_without_offset_change() {
        use proptest::{
            prelude::*,
            test_runner::{Config, RngSeed, TestRunner},
        };

        let seed = std::env::var("NEDOBOT_PROPTEST_SEED")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0x10_09_08_07_06_05_04_03);
        let offsets = 0_i64..=i64::MAX;
        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..Config::default()
        });
        runner.run(&offsets, |offset| {
            let encoded = encode_cursor(offset);
            let decoded = decode_cursor(Some(&encoded))
                .map_err(|error| TestCaseError::fail(format!("valid cursor rejected: {error}")))?;
            prop_assert_eq!(decoded, offset);
            Ok(())
        }).unwrap_or_else(|error| panic!(
            "case_id=mcp-cursor-roundtrip seed={seed} sha={} replay=sh scripts/replay_quality_case.sh mcp-cursor-roundtrip {seed}: {error}",
            std::env::var("NEDOBOT_TEST_SHA").unwrap_or_else(|_| "local-unpinned".to_owned())
        ));
        assert!(decode_cursor(Some("not-base64!")).is_err());
        assert!(decode_cursor(Some("AQ")).is_err());
    }

    #[test]
    fn text_pages_cannot_bypass_sensitive_field_redaction() {
        let catalog = catalog(&[("api_token", "text")]);
        let request = TextReadRequest {
            table: "test".into(),
            column: "api_token".into(),
            key: BTreeMap::from([("id".into(), json!(1))]),
            offset: 0,
            limit: 100,
            revision: None,
        };
        let error = validate_text_read(&catalog, &request).unwrap_err();
        assert!(error.to_string().contains("redacted"));
    }

    #[test]
    fn jsonb_continuation_requires_a_reviewed_non_sensitive_column() {
        let catalog = catalog(&[("payload", "jsonb"), ("api_token", "jsonb")]);
        let request = |column: &str| TextReadRequest {
            table: "test".into(),
            column: column.into(),
            key: BTreeMap::from([("id".into(), json!(1))]),
            offset: 0,
            limit: 100,
            revision: None,
        };
        validate_text_read(&catalog, &request("payload")).unwrap();
        assert!(
            validate_text_read(&catalog, &request("api_token"))
                .unwrap_err()
                .to_string()
                .contains("redacted")
        );
    }

    #[test]
    fn regex_literal_escapes_metacharacters() {
        assert_eq!(regex_literal("a+b"), "a\\+b");
    }

    #[test]
    fn like_literal_escapes_wildcards_and_backslashes() {
        assert_eq!(escape_like_literal("100%_done\\"), "100\\%\\_done\\\\");
    }

    #[test]
    fn generated_text_predicates_keep_untrusted_payloads_out_of_sql() {
        use proptest::{
            prelude::*,
            test_runner::{Config, RngSeed, TestRunner},
        };

        let seed = std::env::var("NEDOBOT_PROPTEST_SEED")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0x10_12_11_10_09_08_07_06);
        let payloads = proptest::collection::vec(any::<char>(), 0..=64)
            .prop_map(|characters| characters.into_iter().collect::<String>());
        let cases = (payloads, any::<bool>(), 0_u8..4);
        let definition = catalog(&[("text", "text")]);
        let definition = definition.tables.get("test").unwrap();
        let mut runner = TestRunner::new(Config {
            cases: 512,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..Config::default()
        });
        runner.run(&cases, |(payload, case_sensitive, operator)| {
            let operation = match operator {
                0 => FilterOp::Contains,
                1 => FilterOp::StartsWith,
                2 => FilterOp::EndsWith,
                _ => FilterOp::WholeWord,
            };
            let mut sql = String::new();
            let mut binds = Vec::new();
            append_filters(
                &mut sql,
                definition,
                &[Filter {
                    column: "text".to_owned(),
                    op: operation,
                    value: Some(Value::String(payload.clone())),
                    values: vec![],
                    case_sensitive,
                }],
                &mut binds,
            )
            .expect("text predicates over reviewed columns must validate");

            let expected_bind = match operation {
                FilterOp::Contains => format!("%{}%", escape_like_literal(&payload)),
                FilterOp::StartsWith => format!("{}%", escape_like_literal(&payload)),
                FilterOp::EndsWith => format!("%{}", escape_like_literal(&payload)),
                FilterOp::WholeWord => format!(r"\m{}\M", regex_literal(&payload)),
                _ => unreachable!(),
            };
            prop_assert_eq!(binds, vec![expected_bind]);
            match operation {
                FilterOp::Contains | FilterOp::StartsWith | FilterOp::EndsWith => {
                    let expected_operator = if case_sensitive { "like" } else { "ilike" };
                    let expected_sql = format!(
                        " where \"text\"::text {expected_operator} $1 escape '\\'"
                    );
                    prop_assert_eq!(sql, expected_sql);
                }
                FilterOp::WholeWord => {
                    let expected_sql = format!(
                        " where \"text\"::text {} $1",
                        if case_sensitive { "~" } else { "~*" }
                    );
                    prop_assert_eq!(sql, expected_sql);
                }
                _ => unreachable!(),
            }
            Ok(())
        }).unwrap_or_else(|error| panic!(
            "case_id=mcp-text-predicate-bindings seed={seed} sha={} replay=sh scripts/replay_quality_case.sh mcp-text-predicate-bindings {seed}: {error}",
            std::env::var("NEDOBOT_TEST_SHA").unwrap_or_else(|_| "local-unpinned".to_owned())
        ));
    }

    #[test]
    fn like_filters_bind_escaped_literals_and_explicit_escape_clause() {
        let mut definition = table(&["id"]);
        definition.columns.insert(
            "text".to_owned(),
            CatalogColumn {
                pg_type: "text".to_owned(),
                nullable: true,
            },
        );
        for (value, operator, expected_pattern) in [
            ("%", FilterOp::Contains, "%\\%%"),
            ("_", FilterOp::StartsWith, "\\_%"),
            ("\\", FilterOp::EndsWith, "%\\\\"),
        ] {
            let mut sql = String::new();
            let mut binds = Vec::new();
            append_filters(
                &mut sql,
                &definition,
                &[Filter {
                    column: "text".to_owned(),
                    op: operator,
                    value: Some(Value::String(value.to_owned())),
                    values: vec![],
                    case_sensitive: false,
                }],
                &mut binds,
            )
            .unwrap();
            assert_eq!(binds, vec![expected_pattern]);
            assert!(sql.contains("ilike $1 escape '\\'"));
        }

        let mut sql = String::new();
        let mut binds = Vec::new();
        append_filters(
            &mut sql,
            &definition,
            &[Filter {
                column: "text".to_owned(),
                op: FilterOp::Contains,
                value: Some(Value::String("literal".to_owned())),
                values: vec![],
                case_sensitive: true,
            }],
            &mut binds,
        )
        .unwrap();
        assert!(sql.contains("like $1 escape '\\'"));
    }

    #[test]
    fn user_order_appends_missing_primary_key_columns() {
        let mut sql = String::new();
        append_order(
            &mut sql,
            &table(&["id", "message_id"]),
            &[OrderBy {
                column: "created_at".to_string(),
                direction: OrderDirection::Desc,
            }],
        )
        .unwrap();
        assert_eq!(
            sql,
            " order by \"created_at\" desc, \"id\" asc, \"message_id\" asc"
        );
    }

    #[test]
    fn user_order_does_not_repeat_primary_key_columns() {
        let mut sql = String::new();
        append_order(
            &mut sql,
            &table(&["id", "message_id"]),
            &[OrderBy {
                column: "id".to_string(),
                direction: OrderDirection::Desc,
            }],
        )
        .unwrap();
        assert_eq!(sql, " order by \"id\" desc, \"message_id\" asc");
    }

    #[test]
    fn caps_order_columns() {
        assert!(
            validate_order_columns(
                &(0..MAX_ORDER_COLUMNS)
                    .map(|_| OrderBy {
                        column: "id".to_string(),
                        direction: OrderDirection::Asc,
                    })
                    .collect::<Vec<_>>()
            )
            .is_ok()
        );
        let order = (0..=MAX_ORDER_COLUMNS)
            .map(|_| OrderBy {
                column: "id".to_string(),
                direction: OrderDirection::Asc,
            })
            .collect::<Vec<_>>();
        assert!(validate_order_columns(&order).is_err());
    }

    #[test]
    fn select_page_limit_and_offset_boundaries_are_explicit() {
        let catalog = catalog(&[]);
        let request = |limit, offset| SelectRequest {
            table: "test".to_string(),
            columns: vec!["id".to_string()],
            filters: vec![],
            order_by: vec![],
            limit,
            offset,
        };
        for limit in [1, MAX_LIMIT] {
            assert!(validate_select(&catalog, &request(Some(limit), 0)).is_ok());
        }
        for limit in [0, MAX_LIMIT + 1] {
            assert!(validate_select(&catalog, &request(Some(limit), 0)).is_err());
        }
        assert!(validate_select(&catalog, &request(Some(1), -1)).is_err());
    }

    #[test]
    fn generic_queries_reject_tables_outside_reviewed_catalog() {
        let catalog = catalog(&[]);
        let request = SelectRequest {
            table: "unreviewed_private_table".to_string(),
            columns: vec!["id".to_string()],
            filters: vec![],
            order_by: vec![],
            limit: Some(1),
            offset: 0,
        };
        let error = validate_select(&catalog, &request).unwrap_err();
        assert_eq!(error.to_string(), "unknown table");
    }

    #[test]
    fn generic_query_filter_and_group_limits_accept_exact_boundary_only() {
        let catalog = catalog(&[]);
        let filters = |count| {
            (0..count)
                .map(|_| filter("id", FilterOp::Eq, Some(json!(1)), vec![]))
                .collect::<Vec<_>>()
        };
        assert!(validate_count(&catalog, "test", &filters(MAX_FILTERS)).is_ok());
        assert!(validate_count(&catalog, "test", &filters(MAX_FILTERS + 1)).is_err());
        let aggregate = |group_count, filter_count| AggregateRequest {
            table: "test".to_string(),
            operation: Aggregate::Count,
            column: None,
            group_by: (0..group_count)
                .map(|index| ["id", "created_at", "message_id"][index % 3].to_string())
                .collect(),
            filters: filters(filter_count),
        };
        assert!(validate_aggregate(&catalog, &aggregate(MAX_GROUPS, MAX_FILTERS)).is_ok());
        assert!(validate_aggregate(&catalog, &aggregate(MAX_GROUPS + 1, 0)).is_err());
        assert!(validate_aggregate(&catalog, &aggregate(0, MAX_FILTERS + 1)).is_err());
    }

    #[test]
    fn text_page_character_and_offset_boundaries_are_explicit() {
        let catalog = catalog(&[("body", "text")]);
        let request = |limit, offset| TextReadRequest {
            table: "test".to_string(),
            column: "body".to_string(),
            key: BTreeMap::from([("id".to_string(), json!(1))]),
            offset,
            limit,
            revision: None,
        };
        for (limit, offset) in [(1, 0), (MAX_TEXT_PAGE_CHARS, MAX_TEXT_OFFSET - 1)] {
            assert!(validate_text_read(&catalog, &request(limit, offset)).is_ok());
        }
        for (limit, offset) in [
            (0, 0),
            (MAX_TEXT_PAGE_CHARS + 1, 0),
            (1, -1),
            (1, MAX_TEXT_OFFSET),
        ] {
            assert!(validate_text_read(&catalog, &request(limit, offset)).is_err());
        }
    }

    #[test]
    fn validation_caps_default_columns_for_wide_tables() {
        let mut catalog = catalog(&[]);
        let definition = catalog.tables.get_mut("test").unwrap();
        for index in 0..=MAX_COLUMNS {
            definition.columns.insert(
                format!("column_{index}"),
                CatalogColumn {
                    pg_type: "text".to_string(),
                    nullable: true,
                },
            );
        }
        let request = SelectRequest {
            table: "test".to_string(),
            columns: vec![],
            filters: vec![],
            order_by: vec![],
            limit: None,
            offset: 0,
        };
        assert!(validate_select(&catalog, &request).is_err());
    }

    #[test]
    fn explicit_column_limit_accepts_forty_and_rejects_forty_one() {
        let mut catalog = catalog(&[]);
        let definition = catalog.tables.get_mut("test").unwrap();
        for index in 0..MAX_COLUMNS {
            definition.columns.insert(
                format!("extra_{index}"),
                CatalogColumn {
                    pg_type: "text".to_string(),
                    nullable: true,
                },
            );
        }
        let request = |columns| SelectRequest {
            table: "test".to_string(),
            columns,
            filters: vec![],
            order_by: vec![],
            limit: Some(1),
            offset: 0,
        };
        let exact = (0..MAX_COLUMNS)
            .map(|index| format!("extra_{index}"))
            .collect::<Vec<_>>();
        assert!(validate_select(&catalog, &request(exact.clone())).is_ok());
        let mut too_many = exact;
        too_many.push("id".to_string());
        assert!(validate_select(&catalog, &request(too_many)).is_err());
    }

    #[test]
    fn response_budget_returns_a_partial_page() {
        let rows = vec![
            json!({"text": "a".repeat(MAX_LOGICAL_ROWS_BYTES / 2 + 100)}),
            json!({"text": "b".repeat(MAX_LOGICAL_ROWS_BYTES / 2 + 100)}),
        ];
        let (rows, has_more) = sanitize_rows_within_budget(rows).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(has_more);
    }

    #[test]
    fn response_budget_rejects_a_single_oversized_row() {
        let rows = vec![json!({"text": "a".repeat(MAX_LOGICAL_ROWS_BYTES)})];
        assert!(sanitize_rows_within_budget(rows).is_err());
    }

    #[test]
    fn response_budget_accepts_exact_limit_and_rejects_one_byte_over() {
        let empty_row = json!({"x": ""});
        let json_overhead = serde_json::to_vec(&empty_row).unwrap().len();
        let exact_payload_len = MAX_LOGICAL_ROWS_BYTES - 3 - json_overhead;
        let exact_row = json!({"x": "a".repeat(exact_payload_len)});
        let exact_row_bytes = serde_json::to_vec(&exact_row).unwrap().len() + 1;
        assert_eq!(2 + exact_row_bytes, MAX_LOGICAL_ROWS_BYTES);

        let (rows, has_more) = sanitize_rows_within_budget(vec![exact_row]).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!has_more);

        let over_row = json!({"x": "a".repeat(exact_payload_len + 1)});
        let over_row_bytes = serde_json::to_vec(&over_row).unwrap().len() + 1;
        assert_eq!(2 + over_row_bytes, MAX_LOGICAL_ROWS_BYTES + 1);
        assert!(sanitize_rows_within_budget(vec![over_row]).is_err());
    }

    #[test]
    fn response_budget_accumulates_multiple_small_rows_additively() {
        let rows = (0..4)
            .map(|index| json!({"index": index, "text": "a".repeat(100)}))
            .collect::<Vec<_>>();
        let (rows, has_more) = sanitize_rows_within_budget(rows).unwrap();
        assert_eq!(rows.len(), 4);
        assert!(!has_more);
    }

    #[test]
    fn text_array_selection_marks_item_and_cardinality_truncation() {
        let field = CatalogColumn {
            pg_type: "text[]".to_string(),
            nullable: true,
        };
        let sql = selection("entities", &field).unwrap().join(", ");
        assert!(sql.contains("char_length(item) > 256"));
        assert!(sql.contains("|| '…'"));
        assert!(sql.contains("cardinality(\"entities\") > 16"));
        assert!(sql.contains("exists (select 1 from unnest(\"entities\")"));
    }

    #[test]
    fn all_supported_selection_types_keep_truncation_rules() {
        for (column, pg_type, expected_fragment) in [
            ("body", "text", "char_length(\"body\") >"),
            ("payload", "jsonb", "octet_length(\"payload\"::text) >"),
            ("entities", "text[]", "cardinality(\"entities\") >"),
            ("ids", "integer[]", "cardinality(\"ids\") >"),
        ] {
            let field = CatalogColumn {
                pg_type: pg_type.to_owned(),
                nullable: true,
            };
            let sql = selection(column, &field).unwrap().join(", ");
            assert!(
                sql.contains(expected_fragment),
                "{pg_type} selection must keep its bounded projection"
            );
            assert!(
                sql.contains(&format!(" as \"__mcp_truncated__{column}\"")),
                "{pg_type} selection must report truncation"
            );
        }
    }

    #[test]
    fn sanitizer_exposes_truncated_fields_without_internal_markers() {
        assert_eq!(
            sanitize(json!({
                "text": "preview…",
                "__mcp_truncated__text": true,
                "__mcp_truncated__json": false,
            })),
            json!({"text": "preview…", "_truncated_fields": ["text"]})
        );
    }

    #[test]
    fn sanitizer_normalizes_sensitive_key_separators_and_camel_case() {
        for key in [
            "api-key",
            "bot_token",
            "clientSecret",
            "private-key",
            "openai_api_key",
            "anthropicApiKey",
            "openAIKey",
        ] {
            assert!(is_sensitive_key(key), "{key} should be redacted");
        }
        for key in ["token_count", "secretary", "client_secret_name", "monkey"] {
            assert!(!is_sensitive_key(key), "{key} should remain visible");
        }
        assert_eq!(
            sanitize(json!({"openai_api_key": "secret", "model": "gpt"})),
            json!({"openai_api_key": "<redacted>", "model": "gpt"})
        );
    }

    #[test]
    fn validation_rejects_mismatched_filter_values_before_database_access() {
        let catalog = catalog(&[
            ("enabled", "boolean"),
            ("created", "timestamp with time zone"),
        ]);
        let request = SelectRequest {
            table: "test".to_string(),
            columns: vec![],
            filters: vec![filter("enabled", FilterOp::Eq, Some(json!("true")), vec![])],
            order_by: vec![],
            limit: None,
            offset: 0,
        };
        assert!(validate_select(&catalog, &request).is_err());

        let request = SelectRequest {
            filters: vec![filter(
                "created",
                FilterOp::Gte,
                Some(json!("not-a-date")),
                vec![],
            )],
            ..request
        };
        assert!(validate_select(&catalog, &request).is_err());
    }

    #[test]
    fn validation_rejects_out_of_range_integer_filters_before_database_access() {
        let catalog = catalog(&[("sequence", "integer")]);
        for value in [json!(2_147_483_648_i64), json!(-2_147_483_649_i64)] {
            let request = SelectRequest {
                table: "test".to_string(),
                columns: vec![],
                filters: vec![filter("sequence", FilterOp::Eq, Some(value), vec![])],
                order_by: vec![],
                limit: None,
                offset: 0,
            };
            assert!(validate_select(&catalog, &request).is_err());
        }
    }

    #[test]
    fn jsonb_filter_values_are_serialized_as_json() {
        assert_eq!(
            value_text(&json!("value"), ColumnKind::Json).unwrap(),
            "\"value\""
        );
        assert_eq!(
            value_text(&json!({"key": "value"}), ColumnKind::Json).unwrap(),
            "{\"key\":\"value\"}"
        );
    }

    #[test]
    fn validation_rejects_array_filters_except_null_checks() {
        let catalog = catalog(&[("tags", "text[]")]);
        let request = SelectRequest {
            table: "test".to_string(),
            columns: vec![],
            filters: vec![filter("tags", FilterOp::Eq, Some(json!(["rust"])), vec![])],
            order_by: vec![],
            limit: None,
            offset: 0,
        };
        assert!(validate_select(&catalog, &request).is_err());

        let request = SelectRequest {
            filters: vec![filter("tags", FilterOp::IsNull, None, vec![])],
            ..request
        };
        assert!(validate_select(&catalog, &request).is_ok());
    }

    #[test]
    fn aggregate_validation_rejects_sum_of_text_before_database_access() {
        let catalog = catalog(&[("body", "text")]);
        let request = AggregateRequest {
            table: "test".to_string(),
            operation: Aggregate::Sum,
            column: Some("body".to_string()),
            group_by: vec![],
            filters: vec![],
        };
        assert!(validate_aggregate(&catalog, &request).is_err());
    }

    #[test]
    fn grouped_aggregate_sql_orders_by_group_columns() {
        let mut sql = "select count(*)".to_string();
        append_group_order(&mut sql, "\"created_at\", \"message_id\"");
        assert_eq!(
            sql,
            "select count(*) group by \"created_at\", \"message_id\" order by \"created_at\", \"message_id\" asc limit 500"
        );
    }
}
