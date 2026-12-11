# TEST_QUALITY.md — качество тестов, а не счётчик успешных assert

## Принцип

**Тест должен ловить правдоподобный дефект.** Большой corpus не компенсирует отсутствие независимого oracle. Тесты по алгоритму-копии проверяют согласованность двух одинаковых ошибок, а не корректность. Тесты не должны проходить из-за пустого выборочного множества или feature gate, который не включился.

## 1. Test design template

Перед кодом каждого значимого PR составить минимальную таблицу:

| Поле | Что записать |
|---|---|
| Invariant | Какое свойство нельзя нарушить |
| Counterexample | Минимальный вход, на котором дефект проявляется |
| Oracle | Откуда знаем правильный результат (spec/protocol/independent fixture) |
| Failure mode | Какое конкретное ошибочное изменение поймает тест |
| Level | unit / integration PG / dptree / concurrency / E2E isolated |
| Reproduce | Seed, case ID, cmd line и версии |

`assert_eq!(f(x), f(x))`, `assert!(true)`, «объект сериализовался» без проверки политики, snapshot без validation исходных инвариантов — не принимаются.

## 2. URL, aliases, QR, hidden entities

- Табличные тесты валидных и невалидных URL, error cases, локали/IDNA, unicode/lookalike, authority/userinfo, wildcard-subdomain, path/query case; независимые ожидаемые canonical + service/resource identities.
- Скрытый `text_link`, видимый `url`, `RichMessage`, QR и несколько источников должны давать ожидаемую **дедупликацию цели**, сохраняя provenance. Один текст с двумя разными hidden targets — не одинаковое evidence.
- Проверять collision-prone и privacy cases: токен/путь/query ни в логах, ни в export, ни в `display_url`; redaction не означает криптографическую нераскрываемость SHA-256 (dictionary attack отдельно учитывать).
- Метаинварианты: `canonicalize(canonicalize(u)) == canonicalize(u)`; добавление несущественного source не увеличивает resource count; permutation invariance на порядок извлечения; редактирование с изменением target меняет fingerprint.
- Ошибочные/случайные домены должны **не** классифицироваться как разрешённые бренды. Регистровый домен ≠ компания ≠ ресурс.
- Строка в corpus без независимого expected outcome — вход для fuzz, **не** regression oracle.
- Интеграция QR: файл сменён до записи, job lease stale, file_id changed, cancel/retry/timeout, no double scan when downstream refresh fails.

## 3. Детерминированная генерация

- Использовать `proptest`/проверенную библиотеку: фиксированный seed/replay case для CI; mutable extra random seed локально необязателен.
- При падении сохранять **минимизированный безопасный case** и команду воспроизведения. Shrink должен реально уменьшать контрпример; проверить один искусственный defect.
- Синтетические fixture URL/Telegram updates: без реальных токенов, email, private chat IDs, конфигов, invite hashes. Redaction и permissions для временных файлов.
- Ограничивать размер/время/память fuzz; corpus и grammar версионировать. Не делать optional ignored тест единственной проверкой опасного кода.
- Не верить 10 000 random кейсам, если они не попадают в branches; измерить покрытие краевых классов и mutant kill для критичных policy.

## 4. Dispatch/authorization

- `dptree::Handler::dispatch` над синтетическими typed deps и fake side effects: отсутствие unmatched branch; `Command` и gateway Ask precedence; обработка unknown/private/secondary chat; `ingest=false` и special Ask; command ingestion exactly once.
- Фильтры проверять через policy outcomes и **число исполненных эффектов**; одна отправка, ноль побочных эффектов после deny; panic/early errors не приводят к Telegram send.
- Ожидаемая очередность явных lifecycle шагов: ingest → observation best-effort → intent → enqueue/dispatch; не полагаться на воображаемый multicast dptree.

## 5. SQL и workflows

- С настоящим disposable PG: concurrent `claim #1`, lease expiry/reclaim, claim #2, stale #1 finalize => `LeaseLost`; barrier/transaction boundaries детерминированные, без sleep-based flaky тестов.
- Повтор update/edit/delete: не увеличивать counts дважды, не оставлять старый fingerprint, не ослаблять operator `not_spam` или chat scope.
- Два конкурирующих админа, ручная санкция и капча, undo на частично исполненном batch, чужой moderator/instance → fail closed.
- При удачной внешней отправке и SQL rollback -> `delivery_unknown`, не повтор; при подтверждённом rejection retry по policy; после cache hit результат не дублирует delivery.
- Сохранять источники истины: review/assessment/score materialization отдельно, success generation не запускает повторный LLM при сбое materialization.

## 6. Unit/integration/CI матрица

- Быстрая ветка: `cargo fmt --all -- --check`; `cargo check --workspace --all-targets --locked`; `cargo test --workspace --all-targets --locked`; `cargo clippy --workspace --all-targets --locked -- -D warnings`.
- Без default features: `cargo check --no-default-features --all-targets --locked`, плюс целевые feature combinations, если они реально поддерживаются.
- SQL code/migrations: `./scripts/test.sh` (внутри disposable PG), отдельные ignored PG tests c `TEST_DATABASE_URL` по `.github/workflows/ci.yml`; убедиться, что filtered tests реально существуют/исполнены.
- Дополнительные инструменты: `cargo-nextest` — ускорение unit/integration, не замена doctests; `cargo-mutants` — выборочный mutation testing критичного policy, не жёсткий CI gate до baseline; `cargo-fuzz`/`libfuzzer` — отдельная периодическая sandbox lane по бюджету.
- Из-за возможных изменений инфраструктуры CI не менять всю matrix/compile-feature поверхность одним PR. CI не должен запускать внешние API.

## 7. Definition of done для тестов

- Тест ловит хотя бы один описанный regression или mutation.
- Нет skipped/filtered zero cases под видом успеха.
- Failure report воспроизводим локально: seed, минимальный кейс, expected/actual, без секретов.
- DB tests изолированы от production и друг от друга.
- Для изменённого use case есть normal, adversarial, failure, timeout/retry, replay/duplicate, concurrency/scope paths по применимости.
- Результат CI + локальные ограничения перечислены явно, не «всё ок».

## 8. Качественный review checklist

Спроси: «Если разработчик случайно поменяет `deny` на `allow`, опустит revision check, перенесёт send после commit, проигнорирует одно hidden entity или разрешит `youtube.com.evil.tld`, **какой именно тест покраснеет?**». Если ответа нет — тестов недостаточно, даже если coverage 100%.

## 9. Инфраструктура тестирования (fast / nightly)

По состоянию на интеграцию testing-infra (декабрь 2026, уровень teloxide-fork `next` без Lean):

| Lane | Триггер | Что выполняет |
|---|---|---|
| `lint` (CI) | каждый PR/push/merge_group | `cargo fmt --check`, clippy `-D warnings`, `cargo doc` с `-D warnings`, `cargo deny check` (конфиг `deny.toml`, пин cargo-deny 0.22.3) |
| `unit`/`fuzz`/`features`/`postgres` (CI) | каждый PR/push/merge_group | параллельные lanes: checked workspace-тесты, fixed-seed fuzz smoke, feature-матрица, disposable PostgreSQL; агрегатор `rust` требует успеха всех lanes, включая `lint` |
| `stress-and-mutation` (nightly, пн) | schedule/dispatch | `run_quality_nightly.sh` (seed-матрица), 12 fuzz-таргетов по 30с + upload reproducers при падении, targeted cargo-mutants 27.1.0 |
| `stateful-postgres` (nightly) | schedule/dispatch | PG lifecycle/stateful кейсы на disposable БД |
| `gamma-pilot` (nightly) | schedule/dispatch | cargo-gamma 0.9.0 relational-only по одному файлу/оракулу (A/B против cargo-mutants; отдельный раннер — отдельный бюджет) |
| `nextest-and-feature-matrix` (nightly) | schedule/dispatch | nextest 0.9.152 по сгенерированным property-сьютам (ускоритель, не замена checked-раннеру и не doctests), cargo-hack 0.6.48 `--each-feature` по сабкрейтам |
| `miri-smoke` | только workflow_dispatch | целевой Miri smoke по чистой scheduler-логике agent-runtime |
| `coverage` | dispatch | llvm-cov + diff-coverage по disposable PG |

Решения и их обоснование:

- **Toolchain запинен** (`rust-toolchain.toml`, 1.98.1); fuzz-nightly ставится в CI отдельной датированной версией (`nightly-2026-09-17`), а не плавающим `nightly`.
- **Loom не применяется**: в проде нет `unsafe`, конкуренция — tokio-примитивы и PostgreSQL CAS/lease, которые loom не моделирует; loom-модель самодельной копии была бы фейком. Замена — reference-модели в `tests/support/quality/` и PG adversarial-трейсы. Пересмотр — только если появится настоящий concurrent/`unsafe` примитив с явными границами модели.
- **Miri — только целевой smoke**: прод-`unsafe` равен нулю (единственный `unsafe` — тестовая мутация env, которую Miri осмысленно не поддерживает). Полный `cargo miri test` workspace дал бы медленный шум, а не UB-гарантии.
- **cargo-hack не гоняется по руту powerset'ом**: фичи рута — маркеры поверх запрещённых комбинаций (например `flood` в default запрещён ассертом на граф зависимостей); полная матрица остаётся в `scripts/test_feature_matrix.sh`, hack покрывает сабкрейты.
- **Mutation без workspace-% гейта**: группы в `scripts/run_targeted_mutations.sh` мутируют только файлы с независимым оракулом; выживший мутант — сигнал, а не автоматический блокер.Gamma — второй мутатор на том же файле для A/B сравнения.
- **Perf без прод-данных**: hand-rolled median-of-7 харнессы `examples/bench_emoji_analyzer`, `examples/bench_url_targets`, `crates/nedobot-qr/examples/bench_scan` на синтетических входах; Criterion не вводился (как и в teloxide-next).
