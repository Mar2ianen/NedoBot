# LLM routing and providers

Наследуй root; read docs/TECHNICAL.md and docs/COMMUNITY_CONFIG.md.

- Use typed route/profile configuration; no hard-coded fallback chains or provider branches in domain service. Preserve exact provider/model/capability selection and error semantics.
- Bounded retries/timeouts, output validation, sanitized errors. No secrets, raw response bodies or private prompts in logs. No live external provider calls for deterministic tests.
- Provider adapters and output contracts are tested independently; synthetic fixtures cover malformed/unknown output, transport failure, fallback and cancellation.
