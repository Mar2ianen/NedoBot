# Durable work

Наследуй root and src/features/AGENTS.md; read src/db/AGENTS.md and docs/JOBS_NEXT.md.

- Typed durable job lifecycle; atomic claim, bounded lease/retry, revision fence, stale finalization rejection. Preserve ordering, cancellation, drain and WorkerSupervisor contract.
- External effects and DB commit are separate failure boundaries. Unknown delivery must be reconciled, not automatically repeated.
- Test competing claims, lease loss, crash before/after effect and commit, restart/reopen and deterministic replay on real backend. Do not fake exactly-once guarantees.
