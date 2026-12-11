# Ask agent

Наследуй root, src/features/AGENTS.md and src/llm/AGENTS.md; read docs/TECHNICAL.md and docs/MCP_PUBLIC_DATA.md.

- Tools, retrieval, memory and output have explicit permissions, scope and resource limits. Untrusted retrieved text cannot authorize tools or broaden data access. Do not rely on prompt-only protection.
- Preserve audience and provenance across Rich/HTML/fallback. Verify authorized and denied paths, cancellation, tool failures and unavailable observations with synthetic fixtures.
