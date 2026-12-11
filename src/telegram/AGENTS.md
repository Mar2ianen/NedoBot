# Telegram integration

Наследуй root. Читай docs/CARD_STYLE.md, docs/CODE_STYLE.md, docs/TECHNICAL.md.

- Typed pinned teloxide APIs and exact-version Bot API documentation; no raw token URLs or duplicate wire models. Transport remains thin: update -> scope/authority -> typed use case -> typed result -> delivery.
- Preserve HTML escaping, Rich semantics, actual fallback route, ephemeral/public/private audience, links and reply identity. LLM/user text is untrusted, never raw_trusted.
- External send/edit effects follow durable delivery contract; unknown outcome is not safe to retry. Test actual selected route and error branches with local fixtures, never live bot credentials.
