# Публичный data surface MCP

Этот документ — human-readable inventory текущего `mcp_public` read-model. Он описывает reviewed NedoNews projection; [`config/mcp_db_manifest.toml`](../config/mcp_db_manifest.toml) — его машиночитаемый источник имён колонок, PostgreSQL-типов, nullable-статуса и scope. Для каждого другого instance manifest генерируется отдельно по его профилю и базе.

## Границы публикации

- Scope сообщений задаёт одна строка `mcp_private.instance_scope` конкретной базы. Для этой копии manifest (`nedonews`) это `discussion_chat_id = -1001932061163`; одного совпадения `source_channel_id` недостаточно.
- MCP принимает только структурированные read-only tools и только view из manifest: произвольного SQL, write-операций и доступа к `public.*` нет.
- Новая колонка базовой таблицы не становится публичной автоматически: её нужно явно добавить в view, regenerated manifest и этот inventory отдельным review.
- `db.read_text` читает reviewed text или sanitised JSONB по частям по полному primary key; JSONB ограничен 1 MiB, чувствительные ключи редактируются. Он не расширяет набор разрешённых колонок/строк. `voice.list_transcripts` и `memory.list_notes` поддерживают query/limit/cursor; [контракт страниц и версий](MCP_LONG_TEXT.md).
- `db.select` использует offset cursor, а не snapshot/keyset cursor. При неизменных данных и детерминированном `order_by` страницы последовательны; вставка перед уже прочитанной позицией может повторить строку, а правка между запросами видна в следующем чтении. Если нужна консистентная выгрузка, выполняйте её на неизменяемом снимке.
- Поля с текстом, заметками, ASR-расшифровками, результатами `/ask` и unified антиспам-аудитом являются частью опубликованного contract. Потребитель обязан считать их данными публичного чата и не использовать для идентификации или профилирования вне назначения endpoint.
- `notes.list_chat` и `notes.list_user` возвращают до 20 активных заметок на страницу и предоставляют `has_more`/`next_cursor`; продолжайте по курсору, чтобы получить весь разрешённый набор без молчаливого обрезания.
- В `telegram_messages` типы вложений доступны как отдельные reviewed boolean-поля, включая `has_video_note` и `has_live_photo`; raw payload по-прежнему не входит в публичную view. `has_media` и typed-фильтры `chat.*` используют тот же allowlist file-bearing типов.
- Все сообщения, возвращаемые `chat.*`, содержат вложенный объект `media` с безопасными boolean-флагами девяти типов файлов; file ID наружу не передаются.
- Когда для сообщения есть RichMessage, `chat.*` results возвращают страницу его safe allowlisted block tree. `chat.get_message` принимает `rich_message_offset`/`rich_message_limit` для следующих корневых блоков; `next_offset` учитывает только корни, реально включённые в ответ. Внутренние узлы, обрезанные с `reason=projection_budget`, не имеют отдельного cursor и остаются явными omitted-маркерами. Block payloads, URL targets и media file IDs остаются приватными.
- Poll question/description и option text доступны как safe projection с custom-emoji entities и агрегированными голосами. Poll/option вложения доступны через bounded `chat.get_media`; quiz-ответы, объяснения и Telegram file IDs не входят в public views.
- В `chat.*` поле `user_id` сохраняет фактического автора, а отдельное `via_bot_id` показывает Telegram-бота, через которого отправлено сообщение; это проверяется независимо для bot sender и human sender.
- В проекциях сообщений `chat.*` `cleaned_text` голосового сообщения возвращается отдельно в `transcription` только для записи со `status = sent`. Поиск и подсчёт сообщений/слов учитывают расшифровку, не подменяя Telegram `text`. Превью каждого текстового поля ограничено 4 096 символами Unicode; многоточие обозначает усечение. Полную расшифровку можно получить через `voice.list_transcripts` и `db.read_text`. В списке видны явные статусы job; внутреннее поле `error` в public view всегда redacted, а job скрыт, если исходное сообщение удалено ботом, помечено как spam или потеряло публичного отправителя.
- Raw Telegram JSON не опубликован. Полный список фактически опубликованных идентификаторов и полей находится в manifest; он важнее обобщающих описаний ниже.
- Полный pinned inventory вариантов `MessageKind`, `MediaKind` и `UpdateKind` с классификацией public/private-only/unrouted записан в [MCP_TELEGRAM_CONTENT_INVENTORY.md](MCP_TELEGRAM_CONTENT_INVENTORY.md). Он отделяет сохранение raw payload от публичной representability.
- `chat.get_media` отдаёт поддерживаемые media-вложения сообщения или альбома постранично как MCP image/resource. `limit` принимает 1–4 (по умолчанию 2); передайте `next_offset` в `offset`, пока `has_more=true`. Страница ограничена четырьмя вложениями и 20 MiB исходных данных (до 26.7 MiB в base64); одновременно обрабатываются не более двух media-вызовов. В allowlist входят photo, document, video, audio, voice, sticker, animation, video_note и обе части LivePhoto; размер отдельного вложения ограничен 5 MiB, каждый отдельный запрос к Telegram — 15 секундами, один вызов — 90 секундами. Telegram `file_id` и `media_group_id`, нужные для скачивания, находятся только во внутренней `mcp_private.telegram_media`, не входят в `mcp_public`, manifest или generic `db.*` tools. Ранее опубликованный `file_unique_id` профиля остаётся частью reviewed manifest.
- Tool исключает удалённые и помеченные как спам сообщения. MIME-типы и имена файлов нормализуются; пути не выдаются. Лимит страницы в четыре вложения ограничивает исходные байты 20 MiB до base64-кодирования; общий process-local semaphore допускает не более двух media-вызовов одновременно.

## Views

| View | Primary key | Колонок | Назначение |
|---|---|---:|---|
| `admin_events` | `id` | 6 | Аудит административных событий. |
| `ask_runs` | `id` | 15 | Запуски `/ask`: вопрос, ответ, status, модель и метрики. |
| `ask_tool_calls` | `id` | 10 | Аудит вызовов инструментов `/ask`. |
| `llm_generations` | `id` | 12 | Метаданные, prompt, response и HTML генераций комментариев. |
| `post_comment_jobs` | `id` | 11 | Очередь и результаты первых комментариев. |
| `post_history_entries` | `id` | 16 | RAG-карточки постов: summary, entities, angle и внешний факт. |
| `search_runs` | `id` | 8 | Запуски поиска для комментариев. |
| `telegram_chat_member_events` | `id` | 9 | События вступления, выхода и изменения статуса участника. |
| `telegram_chat_member_snapshots` | `chat_id`, `telegram_user_id` | 7 | Текущий снимок статуса участника. |
| `telegram_chat_notes` | `id` | 9 | Общие заметки публичного чата. |
| `telegram_chat_users` | `chat_id`, `telegram_user_id` | 31 | Участники, activity-метрики и spam-разметка. |
| `telegram_message_edits` | `id` | 8 | Наблюдаемые изменения сообщений. |
| `telegram_message_reaction_counts` | `chat_id`, `message_id` | 6 | Агрегированные реакции сообщений. |
| `telegram_message_reactions` | `id` | 9 | История изменений реакций. |
| `telegram_messages` | `chat_id`, `message_id` | 50 | Текст, автор, reply-, media-, forwarded-метаданные, safe entities и safe Poll projection сообщений публичного чата. |
| `telegram_new_user_profile_audits` | `chat_id`, `telegram_user_id` | 95 | Признаки и результат антиспам-анализа нового участника. |
| `telegram_poll_options` | `chat_id`, `message_id`, `option_index` | 6 | Текст/кастомные emoji вариантов и агрегированные голоса без идентификаторов опроса и пользователей. |
| `telegram_profile_identity_observations` | `observation_id` | 8 | Наблюдения нормализованных имени, username и аватара; составной снимок идентичности остаётся редактированным. |
| `telegram_user_notes` | `id` | 11 | Заметки об участнике, привязанные к публичному чату. |
| `telegram_user_profiles` | `telegram_user_id` | 28 | Безопасная typed-проекция профиля участника и metadata refresh. |
| `voice_transcription_jobs` | `id` | 23 | Расшифровки голосовых и метаданные их обработки. |

Старые avatar views остаются в уже применённых миграциях для backward
compatibility, но исключены из reviewed manifest и больше не публикуются через
MCP.

## Поля повышенного внимания

Следующие группы не скрыты от generic `db.*` tools, если они перечислены в manifest. Перед расширением потребителей или публикацией новой колонки требуется отдельная privacy/security-проверка:

- пользовательский текст: `telegram_messages.text`, old/new text edit-истории, заметки, ASR transcript и cleanup-результаты;
- результаты генерации: `llm_generations.prompt`, `response`, `final_html`, а также `/ask` question/answer;
- profile и anti-spam metadata, включая username/display name, bio, статусы участников, risk labels и причины;
- forward provenance: `telegram_messages.is_forwarded` и `telegram_messages.forwarded_from` позволяют отличить автора сохранённой строки от источника пересланного текста;
- message tools: каждый message DTO содержит `user_id` и явное `author_name`; `author` сохраняется как backward-compatible alias. `chat.get_reply_thread` отдаёт JSON с `root_message_id` и `thread`, чтобы модель не восстанавливала корень ветки по неименованному массиву;
- stable Telegram/file-derived identifiers, которые явно перечислены в manifest.

Telegram `file_id`, используемый для скачивания вложения сообщения, не включается в manifest и не возвращается клиенту. Для ограниченной выдачи фото/документа сервер использует отдельную внутреннюю проекцию `mcp_private.telegram_media`; MCP-клиент получает только само фото или байты небольшого документа. Профильный `file_unique_id` отдельно перечислен в manifest.

## Как обновлять

```bash
cargo run --release --bin generate_mcp_db_manifest -- config/mcp_db_manifest.toml
git diff -- config/mcp_db_manifest.toml
```

Новая migration `20261107150000_instance_scoped_mcp_views.sql` переводит
существующие reviewed views с исторических NedoNews literals на scope текущей
базы. Исторические migrations не редактируются. Для новой установки сначала
примените migration, затем provision-ите scope из community profile и
сгенерируйте отдельный manifest; полный порядок для отдельного instance описан в
[Community configuration](COMMUNITY_CONFIG.md#mcp-для-отдельного-community-instance).

После review manifest обновить эту таблицу, README и раздел [«Публичный Read-only MCP»](TECHNICAL.md#публичный-read-only-mcp). Не публиковать новый view или колонку вместе с несвязанным рефакторингом transport-а.
