# Владельцы подсистем и runbooks

[Корневые правила](../AGENTS.md) обязательны для всех задач. Локальные AGENTS.md дополняют их. Проверяй фактические call sites и все затронутые границы, даже если изменяется только один файл.

| Область | Локальные инструкции | Основные runbooks |
|---|---|---|
| DB / Storage V2 | [src/db](../src/db/AGENTS.md), [migrations](../migrations/AGENTS.md) | [ARCHITECTURE](ARCHITECTURE.md), [DEVELOPMENT](DEVELOPMENT.md) |
| Domain / feature use cases | [src/features](../src/features/AGENTS.md) | [CODE_STYLE](CODE_STYLE.md), [TECHNICAL](TECHNICAL.md) |
| Analytics | [stats](../src/features/stats/AGENTS.md) | [CARD_STYLE](CARD_STYLE.md), [TEST_QUALITY](TEST_QUALITY.md), issues #195/#196 |
| Telegram transport | [src/telegram](../src/telegram/AGENTS.md) | [CARD_STYLE](CARD_STYLE.md), [TECHNICAL](TECHNICAL.md) |
| MCP/read model | [src/mcp](../src/mcp/AGENTS.md), [chat_read_api](../src/features/chat_read_api/AGENTS.md) | [MCP_PUBLIC_DATA](MCP_PUBLIC_DATA.md), [TEST_QUALITY](TEST_QUALITY.md) |
| LLM/Ask | [src/llm](../src/llm/AGENTS.md), [ask](../src/features/ask/AGENTS.md) | [TECHNICAL](TECHNICAL.md), [COMMUNITY_CONFIG](COMMUNITY_CONFIG.md) |
| Moderation and audit | [new_user_audit](../src/features/new_user_audit/AGENTS.md), [manual_moderation](../src/features/manual_moderation/AGENTS.md) | [ANTISPAM_V2](ANTISPAM_V2.md), [MANUAL_CHANNEL_MODERATION](MANUAL_CHANNEL_MODERATION.md) |
| Durable jobs | [jobs](../src/features/jobs/AGENTS.md) | [JOBS_NEXT](JOBS_NEXT.md), [ARCHITECTURE](ARCHITECTURE.md) |
| Verification | [testing](../testing/AGENTS.md), [tests](../tests/AGENTS.md) | [TEST_QUALITY](TEST_QUALITY.md), [DEVELOPMENT](DEVELOPMENT.md), [test task plan](../testing/README_TASKS.md) |
| Config / deployment | root + [project rules](AGENT_PROJECT_RULES.md) | [COMMUNITY_CONFIG](COMMUNITY_CONFIG.md), [DEPLOYMENT](DEPLOYMENT.md), [SECURITY_DEPENDENCIES](SECURITY_DEPENDENCIES.md) |

Старый корневой документ сохранён целиком как [подробный runbook](AGENT_PROJECT_RULES.md), чтобы при структурном переносе не потерять специфические инварианты. Изменение его требований — отдельная явно разрешённая задача.
