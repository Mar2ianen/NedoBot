# Кандидаты на выделение в teloxide-moderation

Дизайн-исследование (2026-12-12) по текущему коду ручной модерации,
автоматического принуждения и risk-captcha. Цель — будущий внешний
крейт `teloxide-moderation` с примитивом «детектор предлагает → policy
разрешает → executor исполняет». Правила, пороги, команды и UI остаются
в NedoBot. Второй backend не создаётся: крейт — только типы, переходы
и порты; хранение остаётся за адаптером (PostgreSQL сейчас, Storage V2
позже).

Статус: исследование и план фаз. Код в этом PR не меняется.

## Главный вывод

Ядро уже почти спроектировано правильно
([MANUAL_MODERATION_AND_COMMANDS_PLAN](MANUAL_MODERATION_AND_COMMANDS_PLAN.md)):
backend принимает typed/primitive данные, а не `Message`. Но общего
исполнителя для ручных и автоматических санкций нет:

- ручной путь имеет durable ledger, fencing, supersession, undo и
  `unknown`-семантику;
- автоматический ban в `auto_moderation.rs` вызывает Telegram напрямую,
  без записи intent до эффекта и без `unknown` (падение после
  `banChatMember` молча считается успехом);
- captcha вызывает restrict/ban/unban напрямую, но защищена от
  перезаписи ручной меры через `lock_automatic_restriction_restore`;
- санкции каналов живут в отдельном журнале со сходной, но несовместимой
  моделью.

Первый кандидат в крейт — не «вся модерация», а **typed-модель санкции +
store-порт с инвариантами + общий executor через Telegram-порт**.

Расхождение доков и кода (фиксируем явно): план утверждает, что
`manual-moderation` отсутствует в default, но в текущем `Cargo.toml`
фича входит в `default`; runtime-гейты при этом enforced
(`config.rs`, `manual_moderation_enabled_for_chat`). При выделении
крейта это надо подтвердить решением владельца, а не переносить молча.

## Кандидаты

| Компонент | Где сейчас | Вердикт |
|---|---|---|
| Константы порогов (`DEFAULT_MUTE_DURATION`, `WARNING_TTL`, порог 3 warn, `MAX_DURATION`) | `features/manual_moderation/types.rs` | **Остаётся в NedoBot** (policy). В крейт — только тип `DurationSpec::{Finite,Permanent}` без дефолтов. |
| `CommandKind` + `requires_restrict_right()` | `types.rs` | **Needs purification**: в крейт — `SanctionKind::{Mute,Ban,Warn,AutoMute}` + операции `Apply/Revoke/Undo/Restore`. `/warns`, `/modlog` — read/UI, снаружи. |
| Парсинг команд/целей/сроков | `types.rs:204-396` | **Остаётся в NedoBot** (грамматика, русские тексты, дефолты). |
| `BatchTarget` + provenance (`Reply/UserId/Username` + live-подтверждение username) | `types.rs:71-119` | **Purify → reusable**: модель хорошая, нужны newtype-id и нормализованный username на уровне типа. |
| `BatchRequestSnapshot::resume_targets()` (fail-closed legacy) | `types.rs:150-185` | **Reusable по семантике**; ошибки — typed enum вместо русских строк. |
| Строковая типизация action/status (`"mute"`, `expected_action` строкой, SQL `action in (...)`) | `repo.rs` (десятки мест) | **Needs purification — главный долг**. В крейт — enum с `as_str()` только на границе сериализации (строки БД не меняются). |
| Актор `i64` + `automatic: bool` | `repo.rs`, `types.rs` | **Needs purification**: `Actor::{User(UserId), System{decision_ref}, SenderChat}`. `auto_mute` отдельным действием — костыль политики эскалации. |
| Idempotency key `(chat_id, source_message_id)` | `repo.rs` (`on conflict do nothing` + проверка неизменности) | **Purify → ядро**: в крейт — абстрактный `IdempotencyKey`, адаптер строит из `(chat,msg)` / audit job id. |
| Batch lifecycle (claim lease, finish из pending/unknown) | `repo.rs` | **Purify → ядро**: «pending не становится unknown от падения; processing+expired lease → unknown» — спецификация переходов в крейте, реализация за store-портом. |
| Durable intent операций (`apply/revoke/undo/restore`, `pending/processing/succeeded/failed/unknown` + lease) отдельно от состояния action | `repo.rs` operations | **Reusable как модель** — самая ценная часть дизайна. |
| `prepare_actions_batch` (все intent'ы одной транзакцией до первого эффекта) | `repo.rs` | **Reusable как модель**; реализация за store-портом (нужны транзакция + lock на `(chat,target)`). |
| Инварианты перехода (`prepare_action_locked`: ≤1 активная mute/ban мера, failed/unknown не вытесняет прежнюю, mute поверх ban запрещён) | `repo.rs` | **Разделить**: инварианты допустимости — в крейт; auto-политика («auto_mute пропускается при активном ограничении») — снаружи или параметр. |
| CAS-финализация (`mark_action_succeeded/failed`, supersession+event атомарно) | `repo.rs` | **Reusable как модель**. |
| Warn lifecycle (`add_warnings_batch`, `revoke_warnings` Latest/All/Id, счётчик активных) | `repo.rs` | **Разделить**: хранение/переходы — крейт; выбор порога и эскалации — политика NedoBot. |
| Undo (`claim_undo_action` CAS по generation, restore прежней меры только после подтверждённого undo) | `repo.rs` | **Reusable как модель**; «последняя команда актора» — командная семантика, в крейт — `undo(batch_id)` по явному id. |
| `lock_target` (`pg_advisory_xact_lock`) | `repo.rs` | **Остаётся в PG-адаптере**. В порте — требование `lock_target_scope`; Turso-эквивалент — открытый вопрос Storage V2. |
| `lock_automatic_restriction_restore` (протекает sqlx-транзакцию в captcha) | `repo.rs`, вызовы из `risk_captcha.rs` | **Purify → ключевой шов**: `has_active_or_inflight_restriction(chat,target)` внутри store-транзакции, без sqlx в сигнатуре. Паттерн «tx открыта через Telegram-вызов» порт должен поддерживать явно или запретить. |
| Append-only events строкой (`requested/applied/failed/unknown/revoked/superseded/undo_skipped`) | `repo.rs` | **Purify**: enum `AuditEvent`, сериализация прежняя. |
| Sender-chat журнал (отдельная таблица, без lease/supersession/undo) | `features/manual_moderation/sender_chat.rs` | **Purify (слияние с ledger)**: та же operation-модель с `TargetRef::SenderChat`; ручной reconcile — явный исход. Сначала выровнять модель, в крейт не тащить. |
| `AuthorizedActor` (newtype «проверен для чата») | `telegram/manual_moderation.rs` | **Reusable как идея**: `VerifiedActor` как вход use-case, создаваемый только адаптером. |
| Матрица `actor_rights_allow_action(privileged, actor_restrict, bot_restrict, requires_restrict)` | `telegram/manual_moderation.rs` | **Разделить**: чистая матрица — reusable; fetch — адаптер. Сейчас слишком грубая: нет разделения прав по действиям (см. ниже). |
| `capabilities.rs`: `RequiredChatRight`, `require_chat_right` (fresh get_me+get_chat_member, fail-closed) | `telegram/capabilities.rs` | **Purify частично**: в крейт плоские факты `BotRights{can_restrict,can_delete}`; сигнатуры на teloxide-типах не переносятся. Manual-путь матрицу не использует (дублирующий инлайн) — свести в один путь. |
| Telegram-эффекты (`apply_mute/apply_ban/clear_restriction/restore_action`, `safe_telegram_until_date` ≥45с) | `telegram/manual_moderation.rs` | **Purify → ядро executor'а** как портовые вызовы; teloxide-адаптер остаётся в NedoBot. Restore двухшаговый (unban→ban / clear→restrict): второй шаг упал = `unknown`. |
| Классификация unknown (`Network|InvalidJson` в manual; `+Io` в service_messages; timeout 15с в sender_chat) | три места | **Purify**: единый `EffectOutcome::{Applied,Rejected,Unknown}` на стороне адаптера. Сведение меняет поведение auto-пути — отдельным решением с тестами. |
| Restore-политика прав: manual — актуальный default чата (`get_chat`); captcha — снимок в момент выдачи (`risk_captcha.rs`) | два места | **Purify**: явный параметр `PermissionsSnapshot::{ChatDefault, Explicit}` в revoke/restore; выбор — вызывающий. |
| Auto-ban (`ban_spammer`: ban → delete ≤10 → `record_spam`) | `features/auto_moderation.rs` | **Остаётся в NedoBot, переводится на executor**: все гейты (freshness 24ч, not_spam veto ×3, live-membership eligibility, dry-run, evidence-гейт) — политика. Сейчас нет durable intent и unknown — при падении после ban ledger молчит. |
| Enforcement-политика (`decide_auto_action`, `qualifying_auto_ban_evidence`, review-only подавление) | `auto_moderation.rs` + teloxide-antispam | **Остаётся в NedoBot**; в крейт — только уже принятое решение с `evidence_refs`. |
| Captcha enforcement (restrict под lock, recheck после эффекта, expire→ban/kick) | `risk_captcha.rs` | **Разделить**: challenge-стейтмашина — NedoBot; примитивы restrict/restore/ban/unban и «не трогать чужую меру» — executor/store. |
| Spam-review delivery (CAS lease, terminal-on-unknown) | `spam_review.rs` | **Паттерн, не код**: эталонная классификация unknown, с которой выравнивается executor. Сама доставка карточек — не санкция. |
| `UserModerationSummary` read-model (дублирующий SQL в stats) | `stats/types.rs`, `stats/repo.rs` | **Purify**: `ModerationSummary` read-порт крейта; рендер остаётся в stats. |
| Рендер outcomes/modlog, тексты | `telegram/manual_moderation.rs` | **Остаётся в NedoBot**; крейт возвращает только `TargetOutcome`. |

## Гранулярные права модератора сегодня

Единой матрицы «действие × право» нет — три несвязанных набора фактов:

1. **Manual**: актор обязан `is_privileged()` и (для мутирующих команд)
   `can_restrict_members()`; отдельно право бота `can_restrict_members`.
   Нет разделения warn/mute/ban/undo по правам; `/undo` чужой команды
   отсекается только поиском `latest_batch` по `(chat, actor)` в repo.
2. **Permissions-модуль** (#207): typed subject/action, но ручная
   модерация туда не мигрирована; фактов `can_restrict/can_delete`
   в `PolicyFacts` нет (только бинарный live-admin статус).
3. **Bot rights** (`capabilities.rs`): только право бота; manual-путь
   его не использует, auto/captcha используют.

Вывод для крейта: права — входные факты
(`ActorRights{privileged, can_restrict, can_delete}`,
`BotRights{...}`); достаточно ли их — решает политика NedoBot.
Крейт запрещает исполнение при недостаточных фактах через явный
`required_rights` в запросе, чтобы адаптер не мог «забыть» проверку.

## Restore-only-own-change (три реализации → один инвариант крейта)

1. Manual revoke/undo трогает только свои `applied`-меры и проверяет
   наблюдаемое внешнее ограничение до действия.
2. Captcha восстанавливает права только если live-состояние — её
   собственное restricted и `restriction_applied_at.is_some()`.
3. Undo восстанавливает прежнюю меру только из `superseded` и только
   если срок не истёк.

## API-скетч крейта (типы/порты, без реализации)

```rust
pub struct ChatId(pub i64);
pub struct UserId(pub i64);
pub struct SenderChatId(pub i64);
pub enum TargetRef { User(UserId), SenderChat(SenderChatId) }
pub struct TargetProvenance {
    pub target: TargetRef,
    pub source: ResolutionSource, // Reply | NumericId | UsernameConfirmed
    pub confirmed_username: Option<String>,
}

pub enum Actor { User(UserId), BotSelf(UserId), System { decision_ref: String } }
pub struct ActorRights { pub privileged: bool, pub can_restrict: bool, pub can_delete: bool }
pub struct BotRights { pub can_restrict: bool, pub can_delete: bool }

pub enum SanctionKind { Mute, Ban, Warn, AutoMute }
pub enum DurationSpec { Permanent, Finite(std::time::Duration) }
pub struct EvidenceRef { pub source: String, pub label: String, pub ref_id: String }
pub struct SanctionRequest {
    pub idempotency_key: String,
    pub chat: ChatId,
    pub actor: Actor,
    pub kind: SanctionKind,
    pub duration: DurationSpec,
    pub reason: Option<String>,
    pub evidence: Vec<EvidenceRef>,
    pub source_message_ref: Option<String>,
}

pub enum OperationKind { Apply, Revoke, Undo, Restore }
pub enum OperationStatus { Pending, Processing, Succeeded, Failed, Unknown }
pub enum ActionStatus { Pending, Processing, Applied, Failed, Unknown, Revoked, Superseded, Expired }
pub enum EffectOutcome { Applied, Rejected, Unknown }

pub trait ClockPort { fn now(&self) -> DateTime; }

#[async_trait]
pub trait ModerationStore {
    async fn prepare_batch(&self, req: &SanctionRequest, targets: &[TargetProvenance])
        -> Result<Vec<PreparedOperation>, PrepareError>;
    async fn start_operation(&self, op: u64) -> Result<bool, StoreError>;
    async fn finish_operation(&self, op: u64, outcome: EffectOutcome) -> Result<(), StoreError>;
    async fn add_warnings(&self, batch: &BatchRef, targets: &[UserId], ttl: Duration, reason: Option<&str>)
        -> Result<Vec<WarningOutcome>, StoreError>;
    async fn revoke_warnings(&self, batch: &BatchRef, t: UserId, sel: WarningSelection, reason: Option<&str>)
        -> Result<Vec<u64>, StoreError>;
    async fn claim_undo(&self, undo_batch: &BatchRef, action_id: u64, actor: &Actor)
        -> Result<UndoClaim, StoreError>;
    async fn finish_undo(&self, op: u64, outcome: EffectOutcome, restore_previous: bool) -> Result<(), StoreError>;
    async fn recover_expired(&self, now: DateTime) -> Result<usize, StoreError>;
    async fn active_restriction(&self, chat: ChatId, t: &TargetRef) -> Result<Option<ActiveRestriction>, StoreError>;
    async fn has_other_restriction(&self, chat: ChatId, t: &TargetRef) -> Result<bool, StoreError>;
    async fn summary(&self, chat: ChatId, t: &TargetRef) -> Result<ModerationSummary, StoreError>;
    async fn list_actions(&self, chat: ChatId, t: Option<&TargetRef>, limit: u32) -> Result<Vec<ActionRecord>, StoreError>;
}

pub enum PermissionsSnapshot { ChatDefault, Explicit(Vec<PermFlag>) }

#[async_trait]
pub trait TelegramPort {
    async fn member(&self, chat: ChatId, t: &TargetRef) -> Result<MemberSnapshot, EffectOutcome>;
    async fn bot_rights(&self, chat: ChatId) -> Result<BotRights, EffectOutcome>;
    async fn actor_rights(&self, chat: ChatId, a: &Actor) -> Result<ActorRights, EffectOutcome>;
    async fn restrict(&self, chat: ChatId, t: &TargetRef, until: Option<DateTime>) -> Result<(), EffectOutcome>;
    async fn unrestrict(&self, chat: ChatId, t: &TargetRef, restore: &PermissionsSnapshot) -> Result<(), EffectOutcome>;
    async fn ban(&self, chat: ChatId, t: &TargetRef, until: Option<DateTime>, only_if_banned: bool) -> Result<(), EffectOutcome>;
    async fn unban(&self, chat: ChatId, t: &TargetRef) -> Result<(), EffectOutcome>;
    async fn ban_sender_chat(&self, chat: ChatId, t: SenderChatId) -> Result<(), EffectOutcome>;
    async fn unban_sender_chat(&self, chat: ChatId, t: SenderChatId) -> Result<(), EffectOutcome>;
    async fn delete_message(&self, chat: ChatId, msg: i64) -> Result<(), EffectOutcome>;
    async fn default_permissions(&self, chat: ChatId) -> Result<PermissionsSnapshot, EffectOutcome>;
}
// Executor: prepare-all -> for each { start -> effect -> finish } -> Vec<TargetOutcome>
// Warn-эскалация и undo-двухшаги — внутри executor; пороги — снаружи.
```

Сознательно вне крейта: парсинг команд, резолвинг username, пороги
(3 warn, freshness-окна, score thresholds), evidence-правила,
Decision/captcha стейтмашины, тексты/рендер, spam-метки, доставка карточек.

## Контракты от параллельных агентов

- **teloxide-auth**: `AuthenticatedSubject` (уже локально в
  `features/permissions.rs`), создаваемый только транспортом, fail-closed
  `Missing`, без ролей в identity. Не хватает фактов прав актора на чат
  (`privileged/creator`, `can_restrict_members`, `can_delete_messages`) —
  без них executor не отличит «admin без restrict» от «member».
- **Storage V2**: store-порт должен быть реализуем дословно —
  транзакция с lock `(chat,target)`, CAS-переходы, unique
  `(idempotency_key)` и `(batch,target)`, append-only события в той же
  транзакции. Эквивалент advisory-lock для Turso — открытый вопрос;
  если транзакционного lock нет, модель «tx через Telegram-вызов»
  (captcha) придётся менять на lease-основанную. Clock: либо серверный
  clock бэкенда, либо явный `now` параметром — иначе replay-тесты
  недетерминированы.
- **teloxide-antispam**: уже даёт `AutoAction/AutoPolicy/decide_auto_action`.
  Для крейта нужно только предложение с qualified evidence-метками
  (`EvidenceRef`) и явный запрет детектору возвращать санкцию.
  Сигналы остаются в NedoBot.

## Риски связности

1. teloxide-типы в доменных сигнатурах (`BatchContext{bot, ChatId}`,
   `ChatMemberKind`-матчи в captcha) — очистка плоскими snapshot-типами
   самая трудоёмкая, но механическая часть.
2. sqlx в repo-слое (`&PgPool` везде, `Transaction<'_,Postgres>` в
   captcha, `now()` в SQL) — крейт зависит только от `ModerationStore`.
3. Feature gates: captcha/auto живут под `moderation` и безусловно
   вызывают store-ядро — в крейте фич-гейтов быть не должно, гейты
   остаются приложением.
4. Stringly-typed статусы — enum без изменения строк сериализации
   обязателен, иначе сломаются существующие данные и stats-запрос.
5. Три классификатора unknown — сведение в один `EffectOutcome` меняет
   поведение auto-пути (сейчас его unknown фактически = успех-лог).
   Отдельным решением с тестами, не попутно.

## Фазы выделения

- **Фаза 0 — зафиксировать поведение без переноса.** Enum-обёртки поверх
  строковых action/status в repo (сериализация прежняя), выравнивание
  классификации unknown константой. Acceptance: существующие тесты
  manual/captcha/auto зелёны без изменения ожиданий.
- **Фаза 1 — порты внутри NedoBot, manual на executor.** Трейты
  `TelegramPort`/`ModerationStore` как внутренние модули; teloxide- и
  PG-адаптеры — существующий код; ручной handler только парсит/рендерит.
  Acceptance: behavior-identical тесты (partial failure, unknown,
  resume snapshot, batch atomicity preflight); одна классификация unknown.
- **Фаза 2 — auto и captcha на тот же executor.** Политика остаётся в
  местах как есть, получает `TargetOutcome` вместо прямых вызовов.
  Idempotency key: auto — audit job id, captcha — challenge id.
  Acceptance: auto-ban при падении между эффектом и записью даёт
  `unknown`, а не молчаливый успех; captcha не трогает чужие меры;
  spam-метка — только после `Applied`.
- **Фаза 3 — sender-chat в общий ledger.** ✅ сделано: `target_kind='sender_chat'`
  в той же operation-модели; ручной reconcile — явный исход. Acceptance:
  `/channelops` поверх общего store; двойной резерв в два журнала
  невозможен by construction (один журнал + общий command-lock).
- **Фаза 4 — вынос крейта.** ✅ executor-ядро вынесено в
  `crates/teloxide-moderation` (типы переходов, порты store/Telegram,
  `execute_restriction_batch` + fake-тесты переходов), без фич-гейтов и
  без sqlx/teloxide зависимостей; бот держит только PG-адаптер и
  маппинг типов. Acceptance: `cargo tree -p teloxide-moderation` чист
  от teloxide/sqlx (dev-зависимость tokio — только для тестов);
  downstream-тесты на fake store/telegram покрывают все переходы;
  строки статусов в БД не изменены (crate классифицирует те же строки).

## Не-цели

- Не второй backend и не новая БД.
- Не переносить пороги/правила/команды/рендер.
- Не смешивать Decision/captcha стейтмашины с санкциями: captcha —
  потребитель executor'а.
- Не делать автоматический retry для `Unknown`.
- Не трогать spam-разметку как побочный эффект, кроме явной записи после
  `Applied` в auto-пути.
- Никаких глобальных/кросс-чатовых санкций: scope всегда `(chat, target)`.

## Фаза 2b: captcha — решение оставить tx-held lock (2026-12-12)

Captcha restrict/restore/ban теперь идут через тот же
`restriction_port` (общие хелперы Telegram-эффектов; классификацию
`EffectOutcome` капча не использует — ошибки по-прежнему пробрасываются
как раньше), но durable
intent **не** переезжает в manual-ledger executor. Зафиксированное
решение и его основания:

- **Сериализация важнее единообразия.** `ensure_verification_state`
  держит `lock_automatic_restriction_restore` (target-lock в транзакции)
  через сам Telegram-эффект и ре-чек источника после него; то же делает
  `finish_captcha_solution`. `restore_after_failed_delivery` берёт тот
  же lock, но источник после restore не пере-проверяет (осознанная
  асимметрия существующего кода, не меняется здесь). Executor-цикл prepare→start→effect→finish с короткими
  транзакциями эту гарантию не воспроизводит: между `finish` и
  пометкой challenge окно, в котором ручная мера может лечь поверх
  капчи или наоборот. Замена tx-held lock на lease-основанную модель —
  отдельное изменение с собственными concurrency-тестами, не попутная
  замена в этом срезе.
- **Durable intent у капчи уже есть**: challenge-строка с lease на
  setup, статусы (`preparing/setting_up/pending/solving/passed/failed/overridden/setup_failed/expiring/expired`) и
  маркер `restriction_applied_at` дают ту же идемпотентность и
  восстановление после краша, что intent+operation у ручных санкций:
  просроченный setupLease → повторный `ensure_verification_state`
  re-check'ает live-состояние и источник.
- **Restore-семантика отличается от manual**: капча восстанавливает
  исторический снимок прав (`restore_permissions` в challenge), manual
  revoke — актуальный chat default. Executor-порт это выражает
  (`PermissionsSnapshot` в дизайне выше), но переезд на executor без
  вынесения snapshot в prepare-шаг потерял бы снимок при краше между
  restrict и его записью.
- **Undo/revoke капчи не существует как операции**: `finish`/expire
  сами решают restore-vs-ban по live-состоянию и `ban_on_failure`;
  универсальный undo-цикл executor'а здесь не нужен и создал бы
  вторую машину состояний поверх challenge-стейтмашины.

Что изменилось в этом срезе: все пять Telegram-эффектов капчи
(restrict при выдаче, restore снимка, ban при неуспехе, пара
ban+unban как kick) идут через `telegram::restriction_port`
(`apply_mute`/`restrict_member`/`apply_ban`/`unban_member`) с той же
пробросной семантикой ошибок (`RequestError` → `anyhow`, как раньше);
классификация `Unknown` для капчи по-прежнему выводится lease/source
recheck'ами challenge-машины, а не `EffectOutcome`.

Условия пересмотра: если Storage V2 даст транзакционный lock-scope,
эквивалентный текущему advisory+tx паттерну, или капча получит
требование единого modlog с ручными мерами — тогда переносить на
executor prepare/start/finish с lock внутри prepare. До тех пор
tx-held lock остаётся осознанным исключением, задокументированным
здесь, а не недоделкой.

## Фаза 3: sender-chat в общий ledger — реализовано (2026-12-12)

Решение об отсрочке пересмотрено: унификация выполнена additive-миграцией
`20261212120000_sender_chat_unified_ledger` и переписыванием store поверх
общего ledger (reserve/finish/reconcile/pending, supersede prior ban при
повторном ban/unban, kind-фильтры в user-семантических запросах).
Исходные основания отсрочки:

- Миграция схемы поверх 40 открытых PR создаст конфликтную точку для
  всего стека при мерже; production-миграции в любом случае применяются
  отдельным решением maintainer'а после мерджа.
- Текущий протокол уже даёт ключевой инвариант фазы 3 де-факто: общий
  tx-lock `manual-command:{chat}:{message}` (`sender_chat::lock_command`)
  + взаимные проверки batches/sender-таблицы исключают двойной резерв
  одной команды в два журнала и параллельные противоположные операции
  одной цели (per-target advisory lock). Не хватает только «by
  construction» (один журнал), а не безопасности.

### Конкретный план миграции (когда стек смержен)

1. **Схема (additive):** `target_kind text not null default 'user'
   check (target_kind in ('user','sender_chat'))` в
   `manual_moderation_actions`, `manual_moderation_operations`,
   `manual_moderation_events`; расширить check `actions.action` до
   `('mute','ban','warn','auto_mute','unban')`; перестроить уникальные
   индексы (`one_inflight_action`, `one_applied_restriction`,
   `one_inflight_operation`) с ключом `(chat_id, target_kind,
   target_user_id)`.
2. **Backfill:** для каждой строки `manual_sender_chat_operations`
   создать batch (command = action, source_message_id из команды —
   уникальность `(chat, source_message_id)` уже гарантирована от
   пользовательских батчей текущим reserve-протоколом), action
   (`target_user_id = sender_chat_id`, `target_kind='sender_chat'`,
   статус: started→processing, unknown→unknown, succeeded→applied,
   failed→failed (operation: started→processing); reconciliation-поля переносятся в operation
   `details`/отдельные колонки — минимум: сохранить `reconciled_*` в
   новой таблице-архиве, не удалять старую таблицу в этой миграции),
   operation (`kind='apply'`, статус succeeded/failed/unknown).
   Unban без предшествующего ban-действия — action-строка самого
   unban (не revoke), поэтому FK `operations.action_id` проблем не
   создаёт.
   При unban предшествующая applied-ban строка обязана перейти в
   `revoked` (через `supersedes_action_id`), иначе она останется в
   предикате `one_applied_restriction` и заблокирует повторный ban.
3. **Код:** `sender_chat::reserve/finish/reconcile/pending` переписать
   поверх actions+operations (адаптер `execute()` в
   `telegram/manual_sender_chat.rs` API не меняет); `/modlog`, undo,
   latest_batch, active-restriction и warnings-запросы обязаны
   фильтровать `target_kind='user'` (аудит всех запросов к actions);
   `command_exists` становится проверкой batches.
4. **Acceptance:** PG-тесты reserve/finish/reconcile/pending на новом
   журнале (включая гонку edited-update между user/sender целью),
   `/channelops` поверх общего store, старый журнал read-only архив,
   удаление старой таблицы — отдельной миграцией после стабилизации.

Условия пересмотра: мерж стека в main и окно на additive-миграцию.
До тех пор sender-chat остаётся на своём журнале с тем же протоколом
lock'ов, что и общий ledger.
