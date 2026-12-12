# Каталог карточек и пользовательских поверхностей

Инвентарь всех user-visible поверхностей NedoBot: где рендерится,
какие форматы производит, откуда берёт данные (typed DTO), чем
покрыто тестами. Контракт оформления — [CARD_STYLE.md](CARD_STYLE.md);
этот каталог — фактическая карта соответствия ему и backlog
расхождений. Обновлять каталог в том же PR, что меняет поверхность.

Статусы покрытия фикстурами: **golden** — точное равенство вывода
синтетического билдера с закоммиченной фикстурой; **contains** —
inline-тесты на подстроки; **none** — прямых тестов рендера нет.

## Транспортная подложка

| Механизм | Где | Форматы |
|---|---|---|
| `Html` builder + `escape`/`truncate_text`/`is_safe_len` (3900) | `src/telegram/html.rs` | ParseMode HTML |
| `service_messages` (`send_html`, `send_entities`, `send_rich_html`, html→plain fallback при подтверждённом payload-rejection) | `src/telegram/service_messages.rs` | HTML / Rich HTML / plain / entities |
| Ephemeral audience (`MessageAudience`, `-e` флаг, chat config) | `service_messages.rs`, `command_handler.rs` | ephemeral варианты всех форматов |
| `render.rs` обёртки (лимиты 4096/3900/32 768, link preview off) | `src/telegram/render.rs` | — |
| `TelegramSendPort` + `DeliveryEffect` (Confirmed/Rejected/Unknown/NotAttempted) | `src/telegram/delivery.rs` | HTML-reply / typed Rich / document |
| Drafts (native draft в личке, edit-in-place в группе) | `telegram/ask_drafter.rs`, `telegram/ping.rs` | Rich markdown / typed blocks |

## Поверхности

### Статистика

DTO — один typed-источник на Rich+HTML: `ChatStatsReportData`,
`UserStatsReportData`, `TopWordReportData`, `TopReactedReportData`
(`src/features/stats/types.rs`), сборка в `stats/service.rs`,
`Section`/`Kv` — `stats/document.rs`, подписи — `StatsStrings`
(`stats/strings.rs`, ru/en). Команды: `command_handler/read_only/stats.rs`.

| Поверхность | Entry render | Форматы | Фикстуры | Расхождения с CARD_STYLE (backlog) |
|---|---|---|---|---|
| `/stats_day|week|month`, `/status` | `render_rich::chat_stats`, `render_html::chat_stats` | Rich HTML-строка, HTML | **golden** (`fixtures/stats_day.{rich,html}.golden.txt`) | **D1** *(fixed)*: метрики вынесены в `ChatStatsReportData::derived_metrics()` (модель), renderer только форматируют. |
| `/userstats`, `/userstatus`, `/me` | `render_rich::user_stats`, `render_html::user_stats` | Rich, HTML | **golden** (`fixtures/userstats.{rich,html}.golden.txt`) | |
| `/topmsg`, `/bottommsg` | `ranked_users` (Rich), HTML-список | Rich, HTML | contains | |
| `/topword` | `top_word` в обоих | Rich-таблица без шапки, HTML-список | **golden** (`fixtures/topword.{rich,html}.golden.txt`) | Соответствует образцу; плотность HTML/Rich различается бейджами статуса (не блокер). |
| `/topreact` | `top_reacted` + HTML-пагинация | Rich, HTML multi-page | contains (пагинация HTML) | Rich не пагинируется при лимите 20 — риск предела 32 768 на длинных превью. |

### Модерация и ревью

| Поверхность | Entry render | Форматы | Фикстуры | Расхождения |
|---|---|---|---|---|
| Репорт админу (`/report`) | typed Rich `reports/render.rs::render_report`, HTML fallback, plain; кнопки `:render_report_keyboard`; edit после решения в `callbacks.rs` | **typed `InputRichMessage` blocks**, HTML, plain; inline-кнопки | **golden**: `reports/fixtures/report.{html,rich.json}.golden.txt` + escaping-вариант `report_escaping.{html,rich.json}.golden.txt` (HTML + Rich JSON) | Обрезки Rich/HTML разные. |
| Spam review | typed `SpamReview` DTO (`spam_review.rs`: профиль отдельным запросом, текст — чистая сборка), HTML→plain, клавиатура | HTML/plain; inline «Верно: спамер»/«Неверно: не спамер» | contains | Соответствует образцу (DTO профиля и чистая сборка текста) |
| Risk captcha | `risk_captcha.rs` текст/клавиатура/outcome-тексты | plain + ephemeral, inline-цифры | contains | Соответствует образцу §8, кроме варианта `(false, RestrictedMember)` → «бот удалит вас из чата» (не задокументирован в CARD_STYLE §8). `keyboard()` режет массив без проверки длины (<2 опций = паника; генератор всегда даёт 4). |
| Ручная модерация (`/mute`…`/channelops`) | `telegram/manual_moderation.rs` outcomes/warnings/modlog | сегменты HTML/plain (structured outcomes), ephemeral-aware | contains (парсинг/исходы) | Ошибки резолва целей санитизируются (`user_facing_error`: sqlx-ошибки не уходят пользователю); `error.to_string()` остался только на валидационных путях. |
| Callback-ответы | `telegram/callbacks.rs`, `/notspam` notice | toast text | classifier-тесты | Единые строки отказов разбросаны литералами по трём местам; после #207 выборы текстов централизованы через policy decision, тексты — нет. |

### Остальные команды и события

| Поверхность | Entry | Форматы | Фикстуры | Замечания |
|---|---|---|---|---|
| `/help`, меню | описания в `telegram/commands.rs`, фильтр скрытых в `command_handler.rs` | HTML-plain | contains (visibility sets) | `set_my_commands` не вызывается — меню только enum-описания; hidden-фильтр вручную зеркалит гейты (риск дрейфа, см. `hidden_help_commands`). |
| `/ping [full\|probe]` | `telegram/ping.rs` | Rich HTML edit-in-place | contains | Статусы английские; detail только owner-DM; «неизвестно ≠ healthy» запинено. |
| `/db` | `read_only.rs` | HTML «PostgreSQL: OK» | none | Скрыта из help. |
| Приветствия/прощания | `features/member_greetings.rs` | HTML по шаблону оператора | none | Имя — plain text, не ссылка. |
| `/memory` | `features/memory/report.rs` | HTML | none | |
| `/qr` | `features/qr_url.rs` | plain via `send_entities(…, [])` | contains | |
| `/emoji`, `/emoji_ids` | `telegram/custom_emoji.rs` | typed entities / plain | contains | Fallback-подписи только при разрешённой metadata. |
| `/format_test` | `command_handler.rs` | HTML (тот же comment renderer) | none | Пропуск — литерал. |
| `/transcribe` + авто-voice | `voice/render.rs` (`RenderedTranscript` enum) | HTML / Rich HTML-строка / preview+файл | contains | Rich — строка с ручным `<details>`, не typed blocks; заголовок «Расшифровка голосового» дублируется в 4 местах. Ближайший аналог будущей Section-абстракции. |
| First comment | `first_comment/render.rs` | HTML через `TelegramSendPort` | **точные assert_eq** (ближе всего к golden) | Эталон экранирования плейсхолдеров; owner-preview с диагностикой в личку. |
| `/ask` | `ask/service.rs` + `rich_markdown.rs`, drafter | Rich markdown/typed blocks; fallback HTML ≤4096 или документ `ask-answer.md` | contains + wire mock-тесты | Эталон §7 fallback без дублей (certainty-gate). Цитаты `【message_N】` только для observed id. |

## Что уже приближается к Metric/Person/Status/Evidence/Section/Action

- **Section/Kv** — `stats/document.rs` (только stats; user_stats/chat_stats через Section, top_* — многоколоночные таблицы через общие билдеры).
- **Person** — `UserPresentation` в stats (единый `profile_url_for` для Rich/HTML); дубли отображения имени в reports (`display_name*`) и spam_review (SQL coalesce) остаются; ручная модерация получает кликабельные Person-сегменты через тот же `profile_url_for` (label — `@username` или числовой id, display name в действиях не хранится).
- **Metric** — в stats типизирован `ChatDerivedMetrics` (D1 закрыт); в остальных поверхностях значения по-прежнему `i64/f64/String`.
- **Status/Evidence** — строки (`UserModerationSummary`, humanize-словари reports/spam_review), не typed evidence-блоки.
- **Action** — клавиатуры строятся в reports/spam_review/captcha; callbacks только снимает клавиатуру spam-review карточки после решения. Других конструкторов `InlineKeyboardMarkup` в проекте нет.

## Backlog (в порядке ценности для корректности контракта)

1. ~~**D1**: вынести метрики stats из renderer в DTO~~ — сделано (`derived_metrics()` в модели).
2. ~~D17~~ — сделано (человекочитаемые статусы в `/memory`).
3. ~~**D15/D16**~~ — сделано (сегментные исходы: plain в storage, кликабельный Person в HTML; человекочитаемые подписи action/status).
4. **D6**: даты через fork time API — сделано для stats (userstats expiry) и reports (typed rich + HTML tg-time + fallback в сводках); даты в `/channelops`, `format_action` и исходах mute/ban уже native tg-time (Segment::Time); ручных форматов дат на ручных поверхностях не осталось (остался `%d.%m` в подписи retention-дней stats — отдельная поверхность). (D11 compact_json — сделано.)
5. ~~Golden-фикстуры: userstats (Rich+HTML, вариант unknown_restriction), stats_day (фиксированный `TimeContext`), report escaping-вариант (`<>&"` в причине/цитате/bio), topword~~ — сделано.
6. ~~Один `Section`-путь для Rich user_stats~~ — сделано (user_stats через `document::Section`, golden неизменны); top_* остаются многоколоночными таблицами через общие `table()`/`table_no_header()` — `Kv`-Section по построению двухколоночна и для них не подходит.

Golden-механика: фикстуры лежат рядом с renderer
(`src/features/<feature>/fixtures/*.golden.txt`), тест сравнивает
`include_str!` с выводом билдера на синтетическом DTO с фиксированным
временем. Регенерация — только осознанно, с diff в PR (stats: `GOLDEN_DUMP=1 cargo test -- golden` перезаписывает фикстуры; reports — `GOLDEN_DUMP=1` в escaping-тесте; основной report-golden — вручную).
