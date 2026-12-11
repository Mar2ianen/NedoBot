# Schema and migration ownership

Наследуй root и src/db/AGENTS.md. Читай docs/DEVELOPMENT.md.

- Applied migrations immutable; new additive timestamped migrations for existing schema. Do not edit checksums or rewrite history. Coordinate new migration identities with other agents.
- Verify clean install and upgrade from applicable production-shaped synthetic baseline on disposable real backend; validate constraints, identity, indexes, data preservation and rollback/recovery.
- Storage V2/Turso schema and import are explicit work under #196: versioned, resumable, idempotent and verified. Do not treat PostgreSQL DDL as portable without testing.
- No production migration, destructive schema change or deployment without separate authorization.
