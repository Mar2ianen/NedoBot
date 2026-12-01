use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use serde_json::Value;
use std::collections::BTreeMap;
use std::collections::BTreeSet;

pub(crate) fn quote_test_identifier(value: &str) -> Result<String> {
    ensure!(
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte == b'_' || byte.is_ascii_alphanumeric()),
        "test SQL identifier must be a simple reviewed identifier"
    );
    Ok(format!("\"{value}\""))
}

pub(crate) async fn sql_oracle_public_rows(
    pool: &sqlx::PgPool,
    table: &str,
    primary_key: &[String],
    columns: &[String],
    column_types: &BTreeMap<String, String>,
    first_key: &[Value],
    last_key: &[Value],
) -> Result<Vec<Value>> {
    if first_key.len() != primary_key.len() || last_key.len() != primary_key.len() {
        anyhow::bail!("{table} SQL oracle key range has the wrong arity");
    }
    if primary_key.is_empty() {
        return Ok(Vec::new());
    }
    let mut projections = Vec::with_capacity(columns.len() * 2);
    for column in columns {
        let identifier = quote_test_identifier(column)?;
        let marker = quote_test_identifier(&format!("__mcp_truncated__{column}"))?;
        let pg_type = column_types
            .get(column)
            .with_context(|| format!("{table}.{column} missing from reviewed type map"))?;
        let (expression, truncated) = match pg_type.as_str() {
            "text" => (
                format!(
                    "case when char_length(source.{identifier}) > 8192 then left(source.{identifier}, 8191) || '…' else source.{identifier} end"
                ),
                format!("char_length(source.{identifier}) > 8192"),
            ),
            "jsonb" => (
                format!(
                    "case when octet_length(source.{identifier}::text) > 4096 then jsonb_build_object('_truncated', true) else source.{identifier} end"
                ),
                format!("octet_length(source.{identifier}::text) > 4096"),
            ),
            "text[]" => (
                format!(
                    "case when source.{identifier} is null then null else array(select case when char_length(item) > 256 then left(item, 255) || '…' else item end from unnest(source.{identifier}) as item limit 16) end"
                ),
                format!(
                    "cardinality(source.{identifier}) > 16 or exists (select 1 from unnest(source.{identifier}) as item where char_length(item) > 256)"
                ),
            ),
            "integer[]" => (
                format!(
                    "case when cardinality(source.{identifier}) > 128 then source.{identifier}[1:128] else source.{identifier} end"
                ),
                format!("cardinality(source.{identifier}) > 128"),
            ),
            _ => {
                projections.push(format!("source.{identifier} as {identifier}"));
                continue;
            }
        };
        projections.push(format!("{expression} as {identifier}"));
        projections.push(format!("{truncated} as {marker}"));
    }
    let order = primary_key
        .iter()
        .map(|column| quote_test_identifier(column).map(|column| format!("source.{column} asc")))
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    let prefix_len = primary_key.len() - 1;
    let mut predicates = primary_key[..prefix_len]
        .iter()
        .zip(first_key)
        .map(|(column, value)| {
            Ok(format!(
                "source.{} = {}",
                quote_test_identifier(column)?,
                sql_oracle_key_literal(value)?
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let last_column = quote_test_identifier(primary_key.last().context("missing primary key")?)?;
    predicates.push(format!(
        "source.{last_column} >= {}",
        sql_oracle_key_literal(first_key.last().context("missing first key value")?)?
    ));
    predicates.push(format!(
        "source.{last_column} <= {}",
        sql_oracle_key_literal(last_key.last().context("missing last key value")?)?
    ));
    let sql = format!(
        "select to_jsonb(projected) from (select {} from mcp_public.{} source where {} order by {order}) projected",
        projections.join(", "),
        quote_test_identifier(table)?,
        predicates.join(" and ")
    );
    let rows = sqlx::query_scalar::<_, sqlx::types::Json<Value>>(sqlx::AssertSqlSafe(sql))
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|row| sanitize_sql_oracle_value(row.0))
        .collect();
    Ok(rows)
}

pub(crate) fn sql_oracle_key_literal(value: &Value) -> Result<String> {
    match value {
        Value::Null => Ok("null".to_owned()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Number(value) => Ok(value.to_string()),
        Value::String(value) => Ok(format!("'{}'", value.replace('\'', "''"))),
        Value::Array(_) | Value::Object(_) => {
            anyhow::bail!("primary-key values must be JSON scalars")
        }
    }
}

pub(crate) fn json_shape_summary(value: &Value) -> String {
    let kind = match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let bytes = serde_json::to_vec(value).map_or(0, |serialized| serialized.len());
    let entries = match value {
        Value::Array(values) => values.len(),
        Value::Object(values) => values.len(),
        _ => 0,
    };
    format!("{kind}:bytes={bytes}:entries={entries}")
}

pub(crate) fn differing_json_paths(
    actual: &Value,
    oracle: &Value,
    path: &str,
    output: &mut Vec<String>,
    max_paths: usize,
) {
    if output.len() >= max_paths {
        return;
    }
    match (actual, oracle) {
        (Value::Object(actual), Value::Object(oracle)) => {
            for key in actual.keys().chain(oracle.keys()) {
                if output.len() >= max_paths {
                    break;
                }
                let nested = format!("{path}.{key}");
                match (actual.get(key), oracle.get(key)) {
                    (Some(actual), Some(oracle)) => {
                        differing_json_paths(actual, oracle, &nested, output, max_paths)
                    }
                    _ => output.push(nested),
                }
            }
        }
        (Value::Array(actual), Value::Array(oracle)) => {
            let common = actual.len().min(oracle.len());
            for index in 0..common {
                if output.len() >= max_paths {
                    break;
                }
                differing_json_paths(
                    &actual[index],
                    &oracle[index],
                    &format!("{path}[{index}]"),
                    output,
                    max_paths,
                );
            }
            if actual.len() != oracle.len() && output.len() < max_paths {
                output.push(format!("{path}[length]"));
            }
        }
        _ if actual != oracle => output.push(path.to_owned()),
        _ => {}
    }
}

pub(crate) fn sanitize_sql_oracle_value(value: Value) -> Value {
    match value {
        Value::Array(values) => {
            Value::Array(values.into_iter().map(sanitize_sql_oracle_value).collect())
        }
        Value::Object(values) => {
            let mut sanitized = serde_json::Map::new();
            let mut truncated_fields = Vec::new();
            for (key, value) in values {
                if let Some(field) = key.strip_prefix("__mcp_truncated__") {
                    if value == Value::Bool(true) {
                        truncated_fields.push(Value::String(field.to_owned()));
                    }
                    continue;
                }
                let value = if sql_oracle_sensitive_key(&key) {
                    Value::String("<redacted>".to_owned())
                } else {
                    sanitize_sql_oracle_value(value)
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

pub(crate) fn sql_oracle_sensitive_key(key: &str) -> bool {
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

    let mut previous = None;
    let mut segment = String::new();
    let mut segments = Vec::new();
    let mut chars = key.chars().peekable();
    while let Some(character) = chars.next() {
        if !character.is_ascii_alphanumeric() {
            if !segment.is_empty() {
                segments.push(std::mem::take(&mut segment));
            }
            previous = None;
            continue;
        }
        let next_is_lowercase = chars.peek().is_some_and(|next| next.is_ascii_lowercase());
        if character.is_ascii_uppercase()
            && !segment.is_empty()
            && (previous.is_some_and(|previous: char| previous.is_ascii_lowercase())
                || (previous.is_some_and(|previous: char| previous.is_ascii_uppercase())
                    && next_is_lowercase))
        {
            segments.push(std::mem::take(&mut segment));
        }
        segment.push(character.to_ascii_lowercase());
        previous = Some(character);
    }
    if !segment.is_empty() {
        segments.push(segment);
    }
    matches!(
        segments.last().map(String::as_str),
        Some("key" | "token" | "secret" | "password")
    )
}

pub(crate) fn sorted_key_set(values: &[Value]) -> Vec<String> {
    let mut keys = values.to_vec();
    let mut encoded = keys
        .drain(..)
        .map(|key| serde_json::to_string(&key).expect("JSON values always serialize"))
        .collect::<Vec<_>>();
    encoded.sort_unstable();
    encoded
}

pub(crate) fn json_key_types(value: &Value) -> Vec<&'static str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|value| match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        })
        .collect()
}

pub(crate) fn key_column_match_counts(expected: &[Value], actual: &[Value]) -> Vec<usize> {
    let columns = expected
        .first()
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    (0..columns)
        .map(|column| {
            expected
                .iter()
                .zip(actual)
                .filter(|(left, right)| left.get(column) == right.get(column))
                .count()
        })
        .collect()
}

pub(crate) async fn public_view_fingerprints(
    pool: &sqlx::PgPool,
    tables: &BTreeSet<&str>,
) -> Result<BTreeMap<String, String>> {
    let mut fingerprints = BTreeMap::new();
    for table in tables {
        let fingerprint: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select md5(coalesce(string_agg(row_hash, '' order by row_hash), '')) from (select md5(to_jsonb(view_row)::text) as row_hash from mcp_public.\"{table}\" view_row) hashed_rows"
        )))
        .fetch_one(pool)
        .await?;
        fingerprints.insert((*table).to_owned(), fingerprint);
    }
    Ok(fingerprints)
}
