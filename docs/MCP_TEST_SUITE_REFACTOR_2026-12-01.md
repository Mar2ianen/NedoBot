# MCP integration test layout

The PostgreSQL/RMCP suite remains one Cargo integration target named
`chat_db_mcp`, rooted at `tests/chat_db_mcp/main.rs`. Test filters used with
`--exact` include their module path, for example:

```sh
cargo test --locked --test chat_db_mcp \
  isolation::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers \
  -- --ignored --exact
```

| Module | Scenarios |
|---|---|
| `transport` | canonical child process and RMCP transport |
| `visibility` | public chat projections and private content visibility |
| `isolation` | read-only pool and cross-database scope isolation |
| `ingress` | update ingestion and handler projection |
| `pagination` | cursor behavior under inserts and concurrent edits |
| `concurrency` | pool and statement timeout recovery |
| `rich_message` | structured RichMessage projection |
| `media` | disposable and local-snapshot media projections |
| `voice` | transcript caps and visibility |
| `semantic` | bounded semantic result lists |
| `limits` | payload, aggregate, and memory limits |
| `schema` | schema-driven invalid inputs and JSON roundtrip |
| `snapshot::catalog` | catalog, keys, and exhaustive view retrieval |
| `snapshot::roundtrip` | canonical Telegram message roundtrips |
| `snapshot::projections` | public and redacted snapshot projections |
| `load::latency` | bounded latency workload |
| `load::contention` | shared MCP pool contention |

Shared test setup is under `support/`. It owns the single
`MCP_TEST_ENV_LOCK`, environment restoration, disposable fixtures, independent
SQL oracle, and response assertions. The SQL oracle uses explicit SQL and does
not call the production query builder.

The 2048-photo media MCP end-to-end regression runs in CI against its disposable
PostgreSQL service. It complements the SQL pagination test and does not stand
in for the separately configured local production-snapshot audit. The CI job
does not download, replace, or synthesize a production snapshot.
