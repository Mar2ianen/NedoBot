# New-user audit and automatic moderation

Наследуй root and src/features/AGENTS.md. Read docs/ANTISPAM_V2.md, docs/NEW_USER_AUDIT_LIFECYCLE.md and relevant project rules.

- Preserve decision state, evidence, labels, human authority, abstention and actual configured action gates. Candidate/score alone is not permission for an external sanction.
- Account labels and independent message annotations are distinct; preserve not_spam correction and provenance. Never infer identity from ambiguous sender/channel metadata.
- Verify enabled/disabled modes, revision fencing, invalid/unknown evidence, replay, stale results and role/scope isolation; fixtures synthetic.
