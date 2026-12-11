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
