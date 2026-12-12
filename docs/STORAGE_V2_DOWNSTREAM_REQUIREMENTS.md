# Downstream requirements: Storage V2 / native Turso, teloxide-auth

Контракты для параллельных реализаций (Storage V2/native Turso — агент
Михаила; teloxide-auth — внешний провайдер аутентификации). Этот документ
фиксирует, что ждёт текущий downstream-код от будущих бэкендов. Он не
реализует ни адаптер Turso, ни OAuth-сервер, ни собственный Storage V2.

## 1. MCP read store (замена PostgreSQL read-model)

Канонический слой тулов (`crate::mcp::tools::ChatTools`) сегодня ходит
только через `ChatReadApi` (`src/features/chat_read_api/`). Будущий
backend реализует тот же набор методов (search/count/recent/message/
context/thread/profile/notes/select/read_text/aggregate/media metadata)
и обязан повторить гарантии PG-реализации:

- **Manifest как единственный allowlist**: публикуются только view и
  колонки из сгенерированного manifest; новая колонка базовой таблицы не
  становится публичной автоматически (`docs/MCP_PUBLIC_DATA.md`).
- **Scope одной строки**: ровно одна строка instance scope на базу
  (`instance_id`, `discussion_chat_id`, опциональный `source_channel_id`);
  scope берётся из конфигурации сервера, не из аргументов тулзов.
  Тулы не принимают chat override: каждый запрос биндит scope сервера.
  Подмена scope при provision — только operator-путь с подтверждением.
- **Read-only на уровне транспорта**: PG-вариант — отдельный пул с
  `default_transaction_read_only=on` + таймаутами на коннекте и роль с
  грантами только на reviewed views. Turso-эквивалент: открытие БД в
  read-only режиме и отсутствие writable handle у инструментального
  слоя как тип (не «любой пул»).
- **Нет произвольного SQL**: только типизированные запросы и
  allowlisted фильтры (`validate_scope_filters`: `chat_id`/`source`
  только Eq/In точным scope-значением).
- **Курсоры и лимиты без изменений**: offset-курсоры `db.select`
  (не snapshot), постраничные лимиты, preview 4096 символов, редакирование
  чувствительных ключей JSONB и ограничение чтения 1 MiB.
- **Валидация каталога при старте**: расхождение manifest ↔ app scope ↔
  фактическая схема — fail-closed до публикации инструментов. Для PG это
  advisory lease + `matches_instance_scope`; Turso-вариант должен давать
  эквивалентную проверку «scope изменился под живым процессом».

## 2. Основной стор (Storage V2)

Текущий backend — PostgreSQL (sqlx), схема и миграции не меняются этим
рефакторингом. Требования к будущему Storage V2 с точки зрения
downstream:

- Репозитории фич (`src/db/`, `features/*/repo.rs`) владеют переходами
  lease/fence/revision и retry; семантика джобов (claim с
  `FOR UPDATE SKIP LOCKED`, leases, terminal `delivery_unknown` без
  автоматического ретрая) должна переноситься дословно или
  доказуемо эквивалентно на disposable-тестах.
- Scope присутствует в каждой строке данных: instance, chat, user/thread
  — как часть ключей и запросов, а не только конфигурации процесса.
- Миграции только additive; rollback-совместимость сохранённых форматов
  (как `testing/rc1-compat`) — часть контракта.
- Секреты и DSN не попадают в логи/ошибки; SQL значения — только
  bind-параметры.

### 2.1. Moderation-переходы на Turso (дизайн, не реализация)

Контракт `teloxide-moderation` (крейт в этом репозитории, перенос в
teloxide-fork — отдельный согласованный PR) не зависит от PG: порты
`ModerationStore`/`RevokeStore`/`TelegramEffectPort` определены над
typed-исходами, при этом DTO портов местами несут строки статусов с
замороженным persisted enum-encoding как wire-контрактом. Требования
к Turso-адаптеру этого контракта, выведенные из текущих PG-переходов
(`features/manual_moderation/repo.rs`, `sender_chat.rs`); пункты про
fencing помечены как новые требования там, где в PG их ещё нет:

- **Atomic transitions.** Каждый переход prepare/start/finish —
  одна транзакция. Текущие PG-guard'ы только статусные
  (`pending → processing`, finish из `processing` с проверкой
  `rows_affected`); fencing-токена в PG нет — порта принимает только
  `action_id`/`operation_id`, lease проверяется лишь recovery при
  истечении. Для Turso требуется ввести token-fence: `start`
  только при живом lease-токене, `finish` только владельцем токена,
  иначе lost-ownership ошибка; это новое требование, а не перенос
  существующего guard'а. Частичные батчи при ошибке store не должны
  оставлять `pending` без operation-строки.
- **Unique idempotency.** Сохранить ключи: батч —
  `(chat_id, source_message_id)`; операция —
  `(batch_id, action_id, operation_kind)`; sender-команда —
  тот же ключ батча (единый журнал с `target_kind='sender_chat'`).
  Повторная доставка update обязана возвращать прежний исход без
  повторного Telegram-эффекта.
- **Append-only audit.** `manual_moderation_events` не обновляется
  и не удаляется на существующих записях; переходы пишут события,
  backfill-историю не переписывают задним числом.
- **Target serialization.** PG использует `pg_advisory_xact_lock`
  по `(chat, target)` (`lock_target`), отдельный sender-chat
  per-target ключ `manual-sender-chat:{chat}:{sender}` и общий
  command-lock `manual-command:{chat}:{message}`. Эквивалент на Turso — явный
  claim с уникальностью по `(chat_id, target_kind, target_user_id)`
  для inflight-состояний (unique-индексы `one_inflight_*` уже
  выражают этот инвариант декларативно) + сортировка захватов по
  target id для отсутствия дедлоков в батчах. Advisory-lock'и как
  механизм не переносятся.
- **Leases/fencing и внешняя неизменность.** Telegram не проверяет
  fencing token: эффект может лечь после истечения lease, если
  старый владелец жив. Поэтому: истечение lease переводит операцию
  в `unknown` (не в retry), повторный эффект запрещён, исход
  выясняется сверкой с Telegram/manual-reconcile. Finish старого
  владельца после перезахвата обязан падать lost-ownership и не
  перезаписывать terminal-состояние.
- **Clock.** Сейчас `repo.rs` использует `Utc::now()` приложения в
  трёх местах (claim-batch lease-check, дефолтный срок warn,
  expiry при claim-undo) и `now()` БД в остальных. Для Turso
  нужен один источник истины на переход: рекомендуемый контракт —
  время передаётся адаптеру явным параметром от composition root
  (clock-порт крейта), сравнения expiry и grace-периоды считаются
  в одном месте, расхождение часов процесса и БД перестаёт быть
  неявным допущением. До реализации Turso-адаптера это только
  требование к его тестам (fake clock на границе grace/lease).
- **Captcha — осознанное исключение.** `risk_captcha` держит
  tx-held target-lock через сам Telegram-вызов и ре-чек источника
  после эффекта (scoped: `ensure_verification_state` и
  `finish_captcha_solution`; `restore_after_failed_delivery` после
  restore источник осознанно не перепроверяет); у Turso нет эквивалентного транзакционного
  lock-scope. Замена на lease-модель без доказанной эквивалентной
  сериализации запрещена (см. decision record в
  `TELOXIDE_MODERATION_CANDIDATES.md`, фаза 2b). Challenge state
  machine остаётся в боте; на Turso она переезжает только вместе
  с эквивалентной гарантией сериализации.
- **Recovery (требование к Turso).** Порядок после краша:
  просроченные `processing` с истёкшими lease → `unknown`
  (операторская сверка), `pending` без lease → перезахват тем же
  батчем, terminal-состояния не трогать. Автоматического повтора
  эффектов нет ни на каких путях. Для справки о текущем PG:
  глобального sweeper'а нет — `recover_expired_batch_actions`
  работает только per-batch при resume по повторной доставке, а
  его второй CTE может перезаписать `applied`/`revoked` акции в
  `unknown` при expired processing-операции; Turso-адаптер обязан
  быть не слабее этого.

## 3. teloxide-auth (аутентификация)

Модуль прав (`crate::features::permissions`) потребляет уже
аутентифицированного субъекта и никогда не доказывает identity само.
Ожидаемый контракт от teloxide-auth:

- На выходе — `AuthenticatedSubject`-эквивалент: Telegram user id,
  признак бота, anonymous sender_chat, отсутствующий субъект. Никаких
  ролей/прав в identity-объекте: owner/reviewer/admin — факты политики
  (`PolicyFacts`), добываемые адаптерами (конфиг + live Telegram
  membership), а не из токена.
- Доверие к субъекту должно быть неотделимо от транспорта: tampered или
  неподписанный identity не должен приниматься прямым вызовом `decide`
  из недоверенного слоя (политика — чистая функция, граница — адаптеры).
- Fail-closed: неизвестный/истёкший субъект = `Missing`, а не
  best-effort user id.

## 4. Статистика/антиспам (смежные крейты)

`teloxide-antispam` / `teloxide-statistics` остаются внешними пинами;
rules, thresholds, команды и UI остаются в NedoBot. Детектор предлагает,
политика разрешает, исполнитель исполняет — будущий teloxide-moderation
контракт обсуждается отдельно и не реализуется здесь.
