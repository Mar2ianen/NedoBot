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
| `/stats_day|week|month`, `/status` | `render_rich::chat_stats`, `render_html::chat_stats` | Rich HTML-строка, HTML | **golden** (`fixtures/stats_day.{rich,html}.golden.txt`) | **D1** *(fixed)*: метрики вынесены в `ChatStatsReportData::derived_metrics()` (модель), renderer только форматируют. **D2**: Rich добавляет footer (запрещён §2). **D3**: HTML bot-comments без ссылки при Rich-ссылке. |
| `/userstats`, `/userstatus`, `/me` | `render_rich::user_stats`, `render_html::user_stats` | Rich, HTML | **golden** (`fixtures/userstats.{rich,html}.golden.txt`) | **D4**: HTML-дубль заголовка («Статистика пользователя» + имя) против §2. **D5**: Person-представления расходятся (Rich t.me-username, HTML всегда tg://user?id). **D7**: `avatar_url` обогащается, но не используется (мёртвая ветка). |
| `/topmsg`, `/bottommsg` | `ranked_users` (Rich), HTML-список | Rich, HTML | contains | **D8**: захардкоженное русское «Нет данных.» в HTML мимо `StatsStrings` (ломает EN). Rich footer как D2. |
| `/topword` | `top_word` в обоих | Rich-таблица без шапки, HTML-список | **golden** (`fixtures/topword.{rich,html}.golden.txt`) | Соответствует образцу; плотность HTML/Rich различается бейджами статуса (не блокер). |
| `/topreact` | `top_reacted` + HTML-пагинация | Rich, HTML multi-page | contains (пагинация HTML) | Rich не пагинируется при лимите 20 — риск предела 32 768 на длинных превью. |

### Модерация и ревью

| Поверхность | Entry render | Форматы | Фикстуры | Расхождения |
|---|---|---|---|---|
| Репорт админу (`/report`) | typed Rich `reports/render.rs::render_report`, HTML fallback, plain; кнопки `:render_report_keyboard`; edit после решения в `callbacks.rs` | **typed `InputRichMessage` blocks**, HTML, plain; inline-кнопки | **golden**: `reports/fixtures/report.{html,rich.json}.golden.txt` + escaping-вариант `report_escaping.{html,rich.json}.golden.txt` (HTML + Rich JSON) | **D9**: renderer сам считает `profile/activity/spam_summary` (бизнес-логика в представлении). **D10**: `activity_summary` подставляет `unwrap_or(0)` — неизвестно ≠ 0 (§3). **D11**: `compact_json` может печатать сырой JSON; `format_time` ручной UTC вместо time API. **D12**: репортёр не кликабелен (цель — кликабельна). Обрезки Rich/HTML разные. |
| Spam review | текст в `spam_review.rs` (SQL+rendering в одном месте), HTML→plain, клавиатура | HTML/plain; inline «Верно: спамер»/«Неверно: не спамер» | contains | **D13**: нет отдельного typed DTO (SQL и рендер смешаны); риск-число без `/100` и порога при доступных полях. **D14**: после решения сообщение удаляется, а не обновляется без кнопок (§6). |
| Risk captcha | `risk_captcha.rs` текст/клавиатура/outcome-тексты | plain + ephemeral, inline-цифры | contains | Соответствует образцу §8, кроме варианта `(false, RestrictedMember)` → «бот удалит вас из чата» (не задокументирован в CARD_STYLE §8). `keyboard()` режет массив без проверки длины (<2 опций = паника; генератор всегда даёт 4). |
| Ручная модерация (`/mute`…`/channelops`) | `telegram/manual_moderation.rs` outcomes/warnings/modlog | HTML-экранированный plain, ephemeral-aware | contains (парсинг/исходы) | **D15**: цель везде — сырой числовой ID вместо кликабельного имени (§4). **D16**: `format_action` печатает raw action/status/actor (§3). Часть ошибок — `error.to_string()` пользователю. Третья реализация подписи меры (stats ×2 + эта). |
| Callback-ответы | `telegram/callbacks.rs`, `/notspam` notice | toast text | classifier-тесты | Единые строки отказов разбросаны литералами по трём местам; после #207 выборы текстов централизованы через policy decision, тексты — нет. |

### Остальные команды и события

| Поверхность | Entry | Форматы | Фикстуры | Замечания |
|---|---|---|---|---|
| `/help`, меню | описания в `telegram/commands.rs`, фильтр скрытых в `command_handler.rs` | HTML-plain | contains (visibility sets) | `set_my_commands` не вызывается — меню только enum-описания; hidden-фильтр вручную зеркалит гейты (риск дрейфа, см. `hidden_help_commands`). |
| `/ping [full\|probe]` | `telegram/ping.rs` | Rich HTML edit-in-place | contains | Статусы английские; detail только owner-DM; «неизвестно ≠ healthy» запинено. |
| `/db` | `read_only.rs` | HTML «PostgreSQL: OK» | none | Скрыта из help. |
| Приветствия/прощания | `features/member_greetings.rs` | HTML по шаблону оператора | none | Имя — plain text, не ссылка. |
| `/memory` | `features/memory/report.rs` | HTML | none | **D17**: внутренний `status`/entities видны в `<code>` — сырой код против §3. |
| `/qr` | `features/qr_url.rs` | plain via `send_entities(…, [])` | contains | **D18**: `format!("QR не удалось прочитать ({error:?})")` — debug пользователю; статусы литералами. |
| `/emoji`, `/emoji_ids` | `telegram/custom_emoji.rs` | typed entities / plain | contains | Fallback-подписи только при разрешённой metadata. |
| `/format_test` | `command_handler.rs` | HTML (тот же comment renderer) | none | Пропуск — литерал. |
| `/transcribe` + авто-voice | `voice/render.rs` (`RenderedTranscript` enum) | HTML / Rich HTML-строка / preview+файл | contains | Rich — строка с ручным `<details>`, не typed blocks; заголовок «Расшифровка голосового» дублируется в 4 местах. Ближайший аналог будущей Section-абстракции. |
| First comment | `first_comment/render.rs` | HTML через `TelegramSendPort` | **точные assert_eq** (ближе всего к golden) | Эталон экранирования плейсхолдеров; owner-preview с диагностикой в личку. |
| `/ask` | `ask/service.rs` + `rich_markdown.rs`, drafter | Rich markdown/typed blocks; fallback HTML ≤4096 или документ `ask-answer.md` | contains + wire mock-тесты | Эталон §7 fallback без дублей (certainty-gate). Цитаты `【message_N】` только для observed id. |

## Что уже приближается к Metric/Person/Status/Evidence/Section/Action

- **Section/Kv** — `stats/document.rs` (только stats; Rich user_stats/top_* собирают голые таблицы мимо него).
- **Person** — `UserPresentation` + `display_name()` в stats; дубли в reports (`display_name*`), spam_review (SQL coalesce), manual moderation (сырой ID). Четыре реализации «имя пользователя».
- **Metric** — типа нет; значения `i64/f64/String`, проценты считаются в renderer (D1).
- **Status/Evidence** — строки (`UserModerationSummary`, humanize-словари reports/spam_review), не typed evidence-блоки.
- **Action** — только клавиатуры (reports, spam_review, captcha). Других `InlineKeyboardMarkup` в проекте нет.

## Backlog (в порядке ценности для корректности контракта)

1. ~~**D1**: вынести метрики stats из renderer в DTO~~ — сделано (`derived_metrics()` в модели).
2. **D10/D17/D18**: неизвестно ≠ 0 в репорте; убрать raw status/debug из `/memory` и `/qr`.
3. **D15/D16**: кликабельное имя цели и человеческие подписи в ручной модерации (один helper вместо трёх).
4. **D6/D11**: даты через fork time API — сделано для stats (userstats expiry) и reports (typed rich + HTML tg-time + fallback в сводках); остались ручные форматы в plain-text log-строках ручной модерации (`manual_moderation.rs`, `manual_sender_chat.rs`) — отдельный срез с экранированием.
5. ~~Golden-фикстуры: userstats (Rich+HTML, вариант unknown_restriction), stats_day (фиксированный `TimeContext`), report escaping-вариант (`<>&"` в причине/цитате/bio), topword~~ — сделано.
6. Один `Section`-путь для Rich user_stats/top_* (сейчас голые таблицы мимо `document.rs`).

Golden-механика: фикстуры лежат рядом с renderer
(`src/features/<feature>/fixtures/*.golden.txt`), тест сравнивает
`include_str!` с выводом билдера на синтетическом DTO с фиксированным
временем. Регенерация — только осознанно, с diff в PR (stats: `GOLDEN_DUMP=1 cargo test -- golden` перезаписывает фикстуры; reports — `GOLDEN_DUMP=1` в escaping-тесте; основной report-golden — вручную).
