# Verification infrastructure

Наследуй root. Read docs/TEST_QUALITY.md, docs/DEVELOPMENT.md, testing/README_TASKS.md.

- Independent oracle, explicit invariants, generated event streams, minimized replayable counterexamples, mutation discrimination and negative controls. Never make the oracle call the production candidate or redefine expected behavior to green CI.
- Prefer deterministic seeds and record exact versions, commands, candidate SHA, scope, counts and outcomes. Preserve failed cases and distinguish inherited failures from regressions with comparable baseline evidence.
- Real PostgreSQL/Turso integration where applicable; no production access, private corpus in tracked fixtures or external effects. Synthetic/sanitized datasets with explicit provenance.
- Use current CI and applicable property/fuzz/mutation/feature matrix gates. No mandatory Lean. Unsupported tooling is a reported blocker, not proof.
