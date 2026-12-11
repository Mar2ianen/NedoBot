# NedoBot vs конкуренты: честное сравнение

Референсы (прочитаны 2026-12-12): документация ChatKeeperBot
(`docs.tg.chatkeeper.app`), Rose (`missrose.org/docs`), Combot
(`combot.org` главная, `/commands`, `/api`, Automation-гайды),
исходники Shieldy (`github.com/1inch/shieldy`), Gennady
(`github.com/noiseonwires/gennady`), LibreGroupHelp
(`github.com/Sp3rick/GroupHelp`, проект заброшен — включён как
исторический референс ролей).

Статусы NedoBot: **implemented** — работает в коде (feature-gate в
example-профиле не означает отсутствия реализации), **partial** —
есть ядро механики без полного аналога, **shadow** — наблюдение без
санкций, **disabled** — реализовано, но выключено конфигом по
умолчанию, **missing** — механики нет.

ChatKeeper — engagement-SaaS с личным кабинетом; Rose — Telegram-native
командный бот с locks/blocklists; Combot — dashboard + automation-движок
+ Mini App аналитики; Shieldy — captcha-бот на входе; Gennady —
prompt-driven AI-модерация. NedoBot — модерация в первую очередь, с
LLM-аудитом и версионированными ML-артефактами. Сравнение — по
возможностям, а не по качеству реализации.

## Репутация

| Возможность | ChatKeeper | Rose | Combot | NedoBot |
|---|---|---|---|---|
| Плюс/минус пользователями за слова в reply | Да | Нет (есть notes/filters) | REP через automation | Нет |
| Анти-накрутка (интервалы) | Да | Нет данных | Да (conditions) | Нет |
| XP/ранги/уровни | Да | Нет данных | Да | Нет |
| Ручная выдача репутации | Частично (`sup_add_*`) | Нет данных | Через automation actions | Частично: `/notspam`, ручные метки |
| Топы репутации по периодам | Да | Нет данных | Leaderboards API | Нет |
| Скоринг риска новичка (LLM + ML) | Нет данных | Нет (правила/капча) | Нет данных (CAS отдельно) | **Да: 0–100, evidence, dry-run лестница** |
| Обучаемая голова на разметке | Нет данных | Нет | Нет данных | Да: `rep-v1`, supporting-only |
| Shared banlist | Нет данных | Нет данных | CAS (свой) | Да: CAS + spam-reputation sync |

## Статистика чата

| Метрика | ChatKeeper | Rose | Combot | NedoBot |
|---|---|---|---|---|
| DAU/WAU, ряды по дням/часам | Да, графики | Нет публичных данных | Да (dashboard/API, 32д–1год) | Частично: день/неделя/месяц без рядов |
| Доля вовлечённости | Да | Нет данных | Частично (analytics) | Нет (нет знаменателя `getChatMemberCount`) |
| Теплокарты часы×дни | Да | Нет данных | Да (`getChatAnalytics`) | Нет |
| Когорты удержания | Да | Нет данных | Да (`getChatRetention` + CSV) | Математика в crate, не подключена к отчётам |
| Новые/постоянные/активные | Да | Нет данных | Частично | Нет |
| Реакции позитив/негатив/неопределённые | Да | Нет данных | Нет данных | Да (своя таблица, `Unknown` для кастома) |
| Админ-активность | Да | Нет данных | Частично (`/info`) | Нет |
| Срабатывания правил (per-rule stats) | Нет данных | Нет (только конфиг-просмотры) | Нет (journal API есть, hit-stats правил не описаны) | Нет (журнал автомодерации есть, агрегатов по правилам нет) |
| Экспорт CSV/JSON участников | Нет данных | Export конфига JSON | Да (Pro API) | Нет |
| Топы пишущие/молчуны/реакции | Да | Нет данных | Leaderboards | Да: `/topmsg`, `/bottommsg`, `/topreact` |
| Карточка пользователя | Да | `/info` базовый | `/info` (messages/rep/XP/warns) | Да (сообщения, реакции, топ слов, модерация) |
| Токсичность AI | Да | Нет данных | Нет данных | Нет (LLM смотрит только аудит новичков) |

## Модерация: правила и санкции

| Возможность | ChatKeeper | Rose | Combot | Shieldy | NedoBot |
|---|---|---|---|---|---|
| `/mute` со сроком, составной срок | Да (`1m/1h/1d`, в примерах двумя токенами `2d 3h`) | Да (`tmute Xm/Xh/Xd/Xw`) | Да (`d/w/h/m`) | Нет (только пре-капча restrict новичка, 24ч) | **implemented, disabled** (`manual-moderation` в default-сборке, runtime `manual_moderation=false` в example; срок одним токеном `2d3h`, дефолт 1d — решение проекта) |
| `/ban` навсегда/временно | Да | Да (`tban`) | Да | Узкий reply-only permanent ban | **implemented, disabled** (дефолт навсегда) |
| `/warn` + порог → наказание | Да (настраиваемый порог; следствие по доке — ban) | Да (default limit 3 → ban, `/setwarnmode`) | Да (silent warn, shared с automation; remove-warn не снимает наказание) | Нет | **implemented, disabled** (TTL 30d, 3 активных → mute 5d — собственные константы проекта, не зеркало) |
| `/kick` (с правом вернуться) | Да | Да | Да | Kick по таймауту капчи (45с или permanent при `banUsers`) | **missing** (отдельной команды нет; временный ban — ближайший аналог) |
| `/undo` batch | Нет в текущей доке | Нет данных | Нет (`/unrestrict` снимает всё) | Нет | **implemented** (компенсация последнего batch, CAS по generation) |
| Снятая мера только ботом | Да (`/unmuteall`/`/unbanall` за период) | Нет данных | Да (unban не добавляет обратно) | Нет | **implemented** (revoke/undo только своих applied-мер; чужие не «усыновляются») |
| `/purge`, `/purge_user`, `/pban` | Да (purge_user — 48ч reply-автора) | `/purge` по reply-цепочке (нет данных в fetched) | `/nuke` (ban+чистка) | Нет | **missing** |
| Гранулярные mute (media/inline/invite/polls) | Да (`/mute_*`, `/dmute_*`) | Locks по типам контента (~70) | Через automation-условия по типам сообщений | Нет | **missing** (только полный mute) |
| Стоп-слова / regex фильтры | Да | Blocklists (glob-подобные, типы `prefix/exact/lookalike/file/forward/stickerpack`) | Automation conditions (regex Python, exact/contains/starts...) | Нет | **missing** как пользовательские правила (внутренние `spam_features.toml` — не UI) |
| Locks по типам (ссылки/медиа/боты) | Частично (mute_* семейства) | **Да, ядро системы** (precedence: locks > blocklists) | Claims через automation | Нет | **missing** |
| Whitelist / exemptions | `/addwl` (иммунитет от автофильтров, не от ручных мер) | `/approve` («immune from all automated») + per-lock allowlist | `/wtl_add` («bypass all filters») + явные exclusions в automation | `/trust`, `skipOldUsers`, `skipVerifiedUsers`, CAS | **partial** (admin/not_spam veto в аудите, reviewer-списки; общей whitelist-команды нет) |
| Капча новичка | Да | Да (button/text/math/text2, PM-captcha для join requests) | Да (детали за dashboard) | **Ядро продукта** (simple/digits/button/image; strict; kick по таймауту) | **implemented, disabled в example** (`captcha_enabled=false`, dry-run; ephemeral math/button, TTL, ban_on_failure только при явном конфиге) |
| Антирейд | Нет данных | Manual + auto по числу join/мин (`raidtime`, tban джойнерам) | `/underattack` ручной toggle + CAS при join + mass removal с review | `underAttack` → kick всех новых | **partial** (CAS при join через spam-reputation; auto-рейд режима нет) |
| Flood-лимит | Да (модуль) | Да (`setflood` N подряд или N за период + mode) | Нет данных публично | Нет | **shadow** (flood — только opt-in shadow-проекция, санкций нет) |
| Slowmode-альтернатива | Нет данных | `setfloodtimer` прямо описан как альтернатива | Нет данных | Нет | **missing** |
| Журнал действий (log channel) | Да (настройки сообщений-уведомлений) | Да (отдельный log-канал, категории, silent actions) | `/log` приватная ссылка + journal API с фильтрами | Нет | **partial** (append-only события в БД + `/modlog`; forwarding в log-канал нет) |
| Review queue перед санкцией | Нет данных | Нет (только reports-notify) | Mass removal с review-списком; join-request approve/decline по правилам | Нет | **partial** (spam-review карточки с кнопками; очереди сообщений до публикации нет нигде) |
| Импорт/экспорт правил | Нет данных | `/export`/`/import` JSON (import — creator only) | Export bundle (import добавляет, не заменяет) | Нет | **partial** (GitOps plan/diff в `validate_instance_config --plan`; пресеты/импорт правил отсутствуют) |
| Роли бота поверх TG-админов | Да (`/botaddadmin`, кабинетные доступы владельца) | Админы TG + mapping прав Rose | Combot custom admins (2/3/4) отдельно от TG | `adminLocked` + env ADMIN | **partial** (owner + reviewers из конфига; Telegram live-admin проверки; кастомных ролей бота нет) |
| Notice-шаблоны наказаний | Да (per-команда, плейсхолдеры) | Нет данных | Automation send-message actions | Свои тексты капчи с плейсхолдерами | **missing** (фиксированные тексты в коде; причина и исход — из ledger) |
| AI prompt-модерация | Нет данных | Нет | Нет (automation без LLM в гайдах) | Нет | **Да** (Decision shadow/`score_captcha`, legacy audit; Gennady-подобная семантика «детектор предлагает — policy решает» уже в проде) |

## Что уже забрано как идеи

- Сентимент реакций (позитив/негатив/неопределённые) — своя таблица.
- Тихони (`/bottommsg`) — антипод топа.
- Доля реплаев, сообщений на активного.
- Сегменты new/regular/active и когортная математика — в `teloxide-statistics`, ждут подключения.
- Составные сроки и reply/username/ID-цели ручной модерации — по ChatKeeper.

## Расхождения плана с ChatKeeper (важно не перепутать)

`docs/MANUAL_MODERATION_AND_COMMANDS_PLAN.md` честно маркирует часть
семантики как «требования именно этого проекта» — этот раздел фиксирует
полный список, чтобы зеркало не читалось шире факта:

- `/undo` у ChatKeeper **нет** (ближайшее — `/unmuteall`/`/unbanall` за
  период и `/setconfig` для настроек). Undo batch с CAS — собственное
  решение NedoBot.
- Дефолт `/mute = 1d`: у ChatKeeper 1 день — отдельный `/dmute`;
  у `/mute` дефолта в доке нет.
- Порог «3 warn → mute 5d» и TTL ворна 30d: у ChatKeeper порог
  настраивается, следствие по доке — ban, TTL не документирован.
- Формат срока: ChatKeeper — отдельные токены (`2d 3h`), NedoBot —
  один токен `2d3h` с границами 30с…365дн.
- `-- причина`, мульти-таргеты до 20, поштучный `/unwarn #id`:
  расширения NedoBot; ChatKeeper документирует одного адресата и
  `/unwarn` сбрасывает все ворны.
- Обязательная причина у `/kick` в плане отсутствует как команда —
  `/kick` в NedoBot **missing**, семантика «исключение с возвратом»
  сейчас передаётся временным ban.
- `/purge_user` (48ч по reply) и `/pban` у ChatKeeper есть, в NedoBot
  отсутствуют.
- Гранулярные `/mute_*` и whitelist-команды (`/addwl`) у ChatKeeper
  есть, в NedoBot отсутствуют — пробелы зеркала, а не решения.

## Кандидаты дальше (не обещание)

1. Подключить когорты удержания и DAU/WAU-ряды к месячному отчёту.
2. Per-rule hit stats для лестницы принуждения (сколько review/ban
   срабатывает по каждому сигналу) — нет ни у одного референса публично,
   ценность для FPR-бюджета у нас выше, чем у конкурентов.
3. Явная precedence-матрица слоёв (locks/filters/audit/captcha/review)
   по образцу Rose (locks > blocklists) — сейчас порядок между слоями
   разнесён по коду.
4. Auto-antiraid триггер по скорости join (Rose-семантика) — только
   после подтверждения потребности сигналом, без автоматического
   включения санкций.
5. Whitelist-команда с семантикой «байпас автофильтров, не ручных мер»
   (ChatKeeper/Rose `/approve`) — кандидат, требует отдельного решения
   владельца: расширяет exemptions, по умолчанию не включать.
6. CSV-экспорт статистики и журнала для внешних разборов.
