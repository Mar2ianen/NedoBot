# Domain features

Наследуй root. Читай docs/CODE_STYLE.md, docs/ARCHITECTURE.md, docs/TEST_QUALITY.md.

- Thin transport adapters; typed domain use cases, policy and results. I/O behind justified boundaries, not blanket traits or a global event bus. dptree routes/DI; it does not broadcast.
- Effective capabilities combine compiled features and runtime instance/chat configuration. Disabled features do not execute effects or feature-specific queries. Keep no data and zero distinct.
- Preserve scope, permissions, existing delivery, retry/fencing and cancellation behavior. Characterization tests before moving code; intentional behavior changes explicit.
- Read local owner instructions for stats, jobs, moderation, Ask and public read-model when their contracts are affected.
