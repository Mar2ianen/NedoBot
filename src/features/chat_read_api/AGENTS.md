# Public read model

Наследуй root и src/features/AGENTS.md; read src/mcp/AGENTS.md and docs/MCP_PUBLIC_DATA.md.

- Canonical transport-independent public data contract. Scope and permissions enforced before extraction; explicit allowlisted fields, provenance, redaction and bounded results. No transport-specific bypasses.
- Test identity, pagination, empty/malformed input and cross-chat/instance isolation; verify public MCP adapter against the same contract. No production data in fixtures.
