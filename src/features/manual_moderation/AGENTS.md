# Manual moderation

Наследуй root and src/features/AGENTS.md; read docs/MANUAL_CHANNEL_MODERATION.md and docs/CARD_STYLE.md.

- Separate manual and automatic capability gates. Preserve actor/target/chat identity, authorization, reversible action history and external effect semantics.
- No effect without validated authority and scope. Check unknown delivery outcomes, repeated commands, undo, concurrent updates, private/public/ephemeral delivery using synthetic fixtures.
