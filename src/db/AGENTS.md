# Storage and database

Наследуй root. Читай docs/ARCHITECTURE.md, docs/DEVELOPMENT.md, docs/TEST_QUALITY.md и migrations/AGENTS.md.

- DB owns durable facts, transaction boundaries, schema mapping and storage errors; domain owns metric/policy semantics. Preserve identity, scope, event time vs observation time, revision and provenance. Не тащи PgPool в новый backend-neutral domain contract.
- Storage V2/Turso (#196) — целевой backend, не текущее состояние. Используй настоящий embedded Turso Rust API, pinned version; не маскируй SQLite/mock под Turso. Capability gaps и SQL dialect differences документируй.
- Parameterized queries only; no external values in SQL fragments. Keep migration and query changes coordinated. Existing PostgreSQL is operational until verified migration.
- Verify unique keys, idempotency, null semantics, ordering, atomicity, concurrent claims, cancellation, rollback, reopen/restart, interrupted import. Independent oracle and real DB tests; benchmark realistic data with reproducible baselines.
- Production data migration/cutover is separate authority. No production credentials/data in test fixtures.
