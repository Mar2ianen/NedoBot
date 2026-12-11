# Integration and regression tests

Наследуй root and testing/AGENTS.md. Read docs/TEST_QUALITY.md and docs/DEVELOPMENT.md.

- Reuse shared tests/support fixtures when available; feature-specific tests gated, no-default fixtures disable unsupported capabilities.
- Test observable semantics, failures, negative scope/permissions, boundaries and real DB invariants; no assertions that merely mirror implementation.
- Report ignored tests, failure seeds and reproducible commands. No private production data, credentials, live provider/bot calls or misleading pass counts.
