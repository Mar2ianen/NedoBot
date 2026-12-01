use crate::support::assertions::generated_invalid_filter_value;
use crate::support::client::{manifest_path, raw_mcp_call};
use crate::support::environment::{MCP_TEST_ENV_LOCK, within_snapshot_timeout};
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::TokioChildProcess;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeSet;

#[ignore = "requires TEST_DATABASE_URL pointing to the local public production snapshot"]
#[tokio::test]
async fn public_snapshot_schema_generated_invalid_filter_values_are_rejected() -> Result<()> {
    let _env_guard = MCP_TEST_ENV_LOCK.lock().await;
    within_snapshot_timeout("schema-generated invalid MCP filters", async {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .context("TEST_DATABASE_URL must point to the local public production snapshot")?;
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_chat_db_mcp"));
        command
            .env_clear()
            .env("ASK_DATABASE_URL", &database_url)
            .env("MCP_MANIFEST", manifest_path())
            .env("MCP_INSTANCE_ID", "nedonews")
            .env("MCP_DISCUSSION_CHAT_ID", "-1001932061163")
            .env("MCP_SOURCE_CHANNEL_ID", "-1001575496091");
        let mut client = ().serve(TokioChildProcess::new(command)?).await?;
        let catalog = raw_mcp_call(&mut client, "db.list_tables", json!({})).await?;
        let tables = catalog["tables"]
            .as_array()
            .context("db.list_tables must return table metadata")?;
        let mut cases = 0usize;
        let mut covered_types = BTreeSet::new();
        let mut generated_filters = Vec::new();
        for table in tables {
            let table_name = table["name"]
                .as_str()
                .context("public table name must be a string")?;
            let description = raw_mcp_call(
                &mut client,
                "db.describe_table",
                json!({"table": table_name}),
            )
            .await?;
            let columns = description["columns"]
                .as_array()
                .context("db.describe_table must return columns")?;
            let mut table_types = BTreeSet::new();
            for column in columns {
                let column_name = column["name"]
                    .as_str()
                    .context("described column name must be a string")?;
                let pg_type = column["type"]
                    .as_str()
                    .context("described PostgreSQL type must be a string")?;
                let Some(invalid_value) = generated_invalid_filter_value(pg_type) else {
                    continue;
                };
                if table_types.insert(pg_type.to_owned()) {
                    generated_filters.push((
                        table_name.to_owned(),
                        column_name.to_owned(),
                        pg_type.to_owned(),
                        invalid_value,
                    ));
                }
            }
        }
        for (table_name, column_name, pg_type, invalid_value) in generated_filters {
            let response = client
                .call_tool(
                    CallToolRequestParams::new("db.select").with_arguments(
                        json!({
                            "table": table_name,
                            "columns": [column_name],
                            "filters": [{"column": column_name, "op": "eq", "value": invalid_value}],
                            "limit": 1,
                        })
                        .as_object()
                        .context("generated invalid filter arguments must be an object")?
                        .clone(),
                    ),
                )
                .await;
            ensure!(
                response.is_err()
                    || response.is_ok_and(|result| result.is_error.unwrap_or(false)),
                "db.select accepted generated invalid value for {table_name}.{column_name} ({pg_type})"
            );
            cases += 1;
            covered_types.insert(pg_type);
        }
        ensure!(cases >= 15, "generated invalid filter corpus only covered {cases} views");
        ensure!(
            covered_types.len() >= 7,
            "generated invalid filter corpus covered too few public types: {covered_types:?}"
        );
        println!(
            "schema-generated invalid MCP filters: cases={cases}, pg_types={covered_types:?}"
        );
        client.close().await?;
        Ok(())
    })
    .await
}

#[test]
fn serde_json_float_roundtrip_preserves_nested_risk_probabilities() {
    let value: Value = serde_json::from_str(
        r#"[{"reputation_probability":0.123456789012345678901234567890123456789}]"#,
    )
    .unwrap();
    let encoded = serde_json::to_string(&value).unwrap();
    let decoded: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, value);
}
use rmcp::ServiceExt;
