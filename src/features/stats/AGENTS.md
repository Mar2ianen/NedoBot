# Statistics and analytics

Наследуй root, src/features/AGENTS.md and src/db/AGENTS.md. Читай docs/CARD_STYLE.md, docs/TEST_QUALITY.md, issues #195/#196.

- One typed report model for Rich, HTML and applicable fallback. Define each metric population, time window, cutoff, denominator, completeness, event/snapshot distinction and absent/zero/disabled state. Fixed cutoff; reporting-day boundary 05:00 Moscow.
- Disabled auto-comment/moderation sections: omit and do not query. Effective capabilities use actual target chat scope. Do not infer enabled state from historical rows.
- Planned return metric (#195): distinct new authors active on at least one day D0+1..D0+N, N=1/7/30; fully mature cohorts, ratio of sums, visible denominators; monotonic only for identical cohort populations. First observed message is not necessarily first actual message.
- Do not interpret whole-chat post-comment activity as causal impact; separate target-thread attribution and baseline. Never divide mismatched membership populations as a bounded share or clamp invalid ratios. Separate reaction additions and snapshots; emoji valence is heuristic, not mood.
- Keep analytics domain logic in NedoBot. Storage V2/Turso (#196) is the intended implementation target; no new teloxide-statistics domain extensions. Compare real Turso to independent Rust oracle, synthetic/replayable events, boundary tests, scope isolation and cross-renderer parity.
