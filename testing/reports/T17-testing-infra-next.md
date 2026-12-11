# T17 — Testing infrastructure to teloxide-fork `next` level (excl. Lean)

Интеграционный этап приведения тестовой инфраструктуры NedoBot к уровню
`Mar2ianen/teloxide-fork@next` без Lean. Teloxide/dptree не бампаются:
работа ведётся на закреплённых зависимостях, внешнее поведение фиксируется
characterization-тестами до будущей миграции.

## Точные базы и пины

| Что | Значение |
|---|---|
| NedoBot база (main) | `6afb68c86e9ddc99804fdf0113eb0c4b27c2d3ec` |
| teloxide-fork `origin/next` (референс) | `0eadfaa81c6eae2bfb7893f6fba322f363c5e9d1` |
| teloxide в NedoBot (не изменён) | rev `221227ad1544ecc9acfe063b92e8fdb808f7cef8` |
| Ветка интеграции | `feat/testing-infra-next` |
| Rust (пинин `rust-toolchain.toml`) | stable `1.98.1` |
| cargo-nextest | `0.9.152 --locked` |
| cargo-hack | `0.6.48 --locked` |
| cargo-deny | `0.22.3 --locked` |
| cargo-gamma | `0.9.0 --locked` (как пилот в teloxide) |
| cargo-mutants | `27.1.0 --locked` (как было) |
| cargo-fuzz | `0.13.2 --locked` на nightly |

Lock-изменение в этом PR одно и узкое: `serde/serde_core/serde_derive
1.0.229 -> 1.0.230`, `serde_json 1.0.154 -> 1.0.157` (patch внутри тех же
Cargo.toml-диапазонов; причина — advisories ниже). Teloxide-пины не тронуты.

## Что сделано по пунктам цели

1. **Аудит без дублирования** — 4 независимых аудита (CI/tooling,
   property/stateful, fuzz/mutation/perf, behavioral characterization).
   Вывод: база NedoBot уже сильнее teloxide (deny-конфиг, targeted mutants
   с пинами, fixed-seed fuzz smoke, checked-раннер против zero-test),
   пробелы — в разбиении CI, оракулах и покрытии парсеров. Существующие
   `adversarial_harness`, reference-модели и PG-сьюты не дублируются.
2. **Субагенты** — независимые аудиты и независимое ревью каждого этапа
   (ревью P0-тестов нашло 6 дефектов покрытия; все исправлены, см. ниже).
3. **Property/differential/stateful** — новые P0-свойства с независимыми
   оракулами (см. таблицу ниже); существующие stateful reference-модели не
   дублированы (чистой prod-функции для differential ingress пока нет).
4. **nextest / cargo-hack / gamma / Loom-Miri / clippy / аудит** —
   `.config/nextest.toml` (профили ci/slow; nextest — только ускоритель,
   checked-раннер остаётся гейтом), nightly-jobs `nextest-and-feature-matrix`
   и `gamma-pilot`, `cargo deny check` в быстром lint-job, `cargo doc`
   с `-D warnings`. Loom/Miri — см. раздел решений.
5. **Characterization до миграции** — таблица классификации ошибок
   доставки по всем вариантам `RequestError`/`ApiError` (включая
   `Network` через loopback-refused reqwest), grammar-матрица bot-команд,
   callback-парсеры. Пины «как есть» (не чинятся в этом PR):
   `truncate_text(_,0)=="…"`, асимметрия `spam_review::parse_callback`
   (любой i64 id, любая decision-строка; downstream маппит только
   `spam|normal`), `+42`/`0042` как numeric target.
6. **Сила утверждений мутациями** — новые группы в
   `scripts/run_targeted_mutations.sh` (report/spam-review/risk-captcha
   callbacks, manual-moderation parsing, html escape/truncate,
   agent-runtime scheduler) + Gamma-пилот на `manual_moderation/types.rs`.
7. **Производительность** — `examples/bench_url_targets` (synthetic корпус
   ≤32KiB) и `crates/nedobot-qr/examples/bench_scan` (синететические PNG),
   hand-rolled median-of-7 как существующий emoji-бенч; Criterion не
   вводился (в teloxide-next его тоже нет).
8. **Fast vs nightly** — быстрый PR-lane: `lint` (fmt/clippy/doc/deny) +
   `test` (существующий checked/PG/feature/fuzz-smoke сьют) + агрегатор
   `ci-pass`; тяжёлое — в `quality-nightly.yml` (stress/mutation, stateful
   PG, gamma, nextest/hack, coverage; miri — manual-only).
9. **Независимое ревью этапов** — аудиты и ревью P0 (6 дефектов → фиксы),
   ревью CI/fuzz этапа.
10. **Отчёты/seeds/репродюсеры** — этот файл, `fuzz/seeds/<target>/`,
    fixed-seed команды ниже; артефакты мутаций не коммитятся (как было
    принято), fuzz-reproducers nightly заливает при падении на 14 дней.

## Новые свойства (P0)

Все с фиксированным seed (`NEDOBOT_PROPTEST_SEED`, default
`72623859790382856` = `0x0102030405060708`), стиль — `TestRunner`
с `failure_persistence: None` как принято в репозитории.

| Тест | Оракул | Ловит |
|---|---|---|
| `telegram::html::generated_escape_matches_per_char_oracle` | посимвольный маппинг в один проход | порядок замен в цепочке `replace` |
| `generated_truncate_matches_char_count_oracle_and_pins_zero_limit` | счёт символов + префикс | резку скаляров, off-by-one |
| `generated_is_safe_len_counts_chars_not_bytes_at_the_boundary` | граница 3900 на multibyte-строках | байты вместо символов, `<` вместо `<=` |
| `manual_moderation::generated_compound_duration_matches_independent_sum_oracle` | независимая сумма компонент | overflow/wrapping разрядности |
| `generated_zero_or_overflowing_duration_components_reject_without_panic` | структурные zero/huge-генераторы + пины суммы | wrapping `checked_add` |
| `generated_targets_normalize_to_oracle` | канонизация по спецификации | сохранение raw-токена, регистр |
| `generated_command_soups_keep_structural_invariants` (9 kind) | инварианты по kind | batch/limit/duration bounds |
| `reports::generated_callback_strings_follow_report_grammar` | грамматика `report:{id>0}:{accept\|reject}`; always-valid слой + счётчики веток | accept/reject swap, снятие префикса |
| `spam_review::generated_callback_strings_pin_current_spam_review_grammar` | текущая грамматика как есть | — (characterization) |
| `router::generated_command_headers_follow_addressing_grammar` | спецификация адресации + прямой `Command::parse` (+ payload `Ping`/`StatsDay`) | alias-drop, case, усечение текста |
| `delivery::every_remaining_error_variant_classifies_with_pinned_certainty` + `network_error_classifies_as_unknown_transport` | таблица certainty по вариантам | смену certainty (риск дублей send) |

## Fuzz

Новые таргеты: `callback_data` (три парсера: builder-roundtrip,
cross-prefix rejection, bounds; captcha — через
`risk_captcha::fuzz_support` под существующей `mcp-http-fuzz` фичей) и
`manual_command` (структурные инварианты). Усилены оракулы `url_parse`
(раньше результат выбрасывался: теперь span-валидность — сортировка,
char-boundary, `text[span]==value`, `parse_url(value).is_some()` — плюс
независимый UTF-16 oracle) и `stored_message` (bounds/детерминированность
URL-targets вместо `let _=`).

**Найденный дефект (не в проде, в новом oracle):** fuzz за 2000 runs с
seed `726238605` нашёл панику в самом `url_parse`-оракуле (HashMap-индекс
при mid-surrogate offset). Исправлено на `get`-семантику; вход сохранён
как `fuzz/seeds/url_parse/utf16_regression` — регрессия воспроизводится
каждым прогоном с сидами.

Seeds коммитятся отдельно от сгенерированного корпуса
(`fuzz/seeds/<target>/` vs `fuzz/corpus/<target>/`), как в teloxide-next.

## Результаты проверок (локально, эта машина)

| Проверка | Команда | Итог |
|---|---|---|
| fmt | `cargo fmt --all -- --check` | ok |
| clippy | `cargo clippy --workspace --all-targets --locked -- -D warnings` | ok |
| no-default | `cargo test --no-default-features --locked --workspace --all-targets` | ok |
| generated (libtest) | `cargo test --locked --lib -- generated_` | ok |
| nextest lane | `cargo nextest run --profile ci --locked --lib -E 'test(generated_)'` | 24 passed, 814 skipped |
| cargo-hack | `cargo hack check -p agent-runtime -p nedobot-qr -p provider-access --each-feature --no-dev-deps` | ok (6 комбинаций) |
| cargo-deny | `cargo deny --locked check advisories licenses bans sources` | ok (после фикса ниже) |
| fuzz smoke | `cargo +nightly fuzz run callback_data/manual_command/url_parse/stored_message` fixed-seed | ok (1000–2000 runs каждый) |
| mutants html | `sh scripts/run_targeted_mutations.sh html-escape-truncate` | 10 mutants: 8 caught, 0 missed, 2 unviable |
| mutants report-callback | `sh scripts/run_targeted_mutations.sh report-callback` | 8 mutants: 5 caught, 0 missed, 3 unviable |
| gamma pilot (final) | `sh scripts/run_gamma_mutations.sh` (relational, `manual_moderation/types.rs`) | 31 mutants: 31 killed, 0 survived (100%) |
| workspace suite | `TMPDIR=<home-disk> cargo test --locked --workspace --all-targets` (checked) | 935 passed, 0 failed, 72 ignored |
| PG disposable suite | `sh scripts/test.sh` (podman `pgvector/pgvector:0.8.2-pg16-bookworm`, локально тегнут short-name) | exit 0 (workspace + ignored PG-кейсы на двух disposable БД) |
| adversarial harness | `cargo test --locked --test adversarial_harness` с seed | 14 passed, 2 ignored |
| no-default | `cargo test --no-default-features --locked --workspace --all-targets` | ok |
| cargo doc | `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --locked --no-deps` | ok (после фикса pre-existing битой ссылки `StatsStrings` в `stats/document.rs`; `--all-targets` у `cargo doc` не существует — в CI не используется) |
| miri smoke | `cargo +nightly-2026-09-17 miri test --locked -p agent-runtime --lib scheduler` | ok: 4 passed под Miri-интерпретатором |
| bench qr | `cargo run --locked --release -p nedobot-qr --example bench_scan` | checkerboard-1024 median 749ms/20, gradient-1024 810ms/20 (синтетика) |
| bench url | `cargo run --locked --example bench_url_targets` (dev) | mixed-32k 96.5ms/200 (64.6 MiB/s), dense 407ms/200 (15.3 MiB/s) |

Release-сборка корневого бенча в этой среде дважды падала на `cc` у
`libsqlite3-sys` (окружение, не код) — цифры URL-бенча выше dev-профиля.

Окружение этой машины: `/tmp` — tmpfs с квотой, тесты, пишущие temp-файлы
(`spam_reputation` SQLite, youtube subtitles), падают с `Disk quota
exceeded` без `TMPDIR=<домашний диск>`; с ним suite зелёный (935 passed).
Это не дефект кода и не связано с изменениями PR (проверено на файлах,
которые PR не трогал).

### Gamma-пилот: выбор файла и survivors

Первый кандидат `src/telegram/entities.rs` (файл cargo-mutants группы
`telegram-entity-offsets`) проверен `cargo gamma list mutants
--mutators relational`: relational-популяция в этом файле — **ноль**
(UTF-16 логика живёт в закреплённом teloxide). Пилот перенесён на
`src/features/manual_moderation/types.rs` (31 relational-мутант).

Ход пилота: первый прогон — 19 killed / 12 survived. Survivors разложены
на настоящие пробелы в тестах, каждый закрыт детерминированным пином:

- точные границы batch-лимита в трёх ветках `parse_command`
  (Mute/Warn, Unban, Unwarn) — survivor `gt_to_ge` на `> 20`;
- `365d` ровно равен `MAX_DURATION` — inclusive-граница;
- `#0`/`#-3` reject в Unwarn;
- Modlog: один числовой токен — цель, не лимит; две цели reject; лимит 100/101;
- `BatchRequestSnapshot::resume_targets`: length/id mismatch, потерянный username;
- `BatchTarget::requested_username`: только для username-источника.

Второй прогон: 29/31. Третий: **31/31 killed (100%)**. Все пины — в
`manual_moderation::types::tests`, тест `exact_limit_inputs_are_accepted_and_just_over_limit_rejected`
и два snapshot-теста.

### Находки при верификации (все исправлены в этом PR)

1. **cargo-deny advisories падал** на свежей advisory-БД:
   `RUSTSEC-2026-0649/0650` (serde_json), `RUSTSEC-2026-0659` (serde),
   `RUSTSEC-2026-0543` (chrono unmaintained), плюс yanked-пины serde.
   Фикс: lock-only patch-bump serde*\*_json (выше) + узкий ignore для
   chrono-notice в `deny.toml` с обоснованием и условием пересмотра
   (SQLx по-прежнему требует chrono-фичу; нового кода на chrono нет).
2. **cargo-hack с `--locked` не проходит** по сабкрейтам (`--no-dev-deps`
   временно правит манифесты) — в nightly оставлен вызов без `--locked`,
   как в teloxide-next. Манифесты/lock после прогона не изменены.
3. **Ревью P0-тестов** нашло генераторы, не попадающие в Some-ветки
   (reports/spam_review/duration-rejection), байт-vs-символ слепоту
   `is_safe_len`, неконструированный `Network`, discriminant-only
   сравнение router. Все закрыто структурными генераторами, счётчиками
   веток, пинами границ и payload-сравнением; повторный прогон и мутации
   выше — доказательство.

## Решения по Loom/Miri

- **Loom: кандидата нет, фейк не делается.** Прод-`unsafe` — 0;
  конкуренция — tokio (`watch`/`mpsc`/`Mutex`-гейты) и PostgreSQL
  CAS/lease, которые loom не моделирует. Честная замена уже существует:
  reference-модели + PG adversarial-трейсы. Пересмотр — только при
  появлении настоящего concurrent/`unsafe` примитива.
- **Miri: manual-only smoke** (`miri-smoke` job, только
  `workflow_dispatch`): `cargo +nightly-2026-09-17 miri test -p
  agent-runtime --lib scheduler`. Полный workspace-miri бессмысленен при
  нулевом прод-`unsafe` (единственный `unsafe` — тестовая мутация env).

## Что сознательно не сделано

- MSRV-матрица teloxide не переносилась: у NedoBot нет `rust-version`
  (edition 2024), фактический минимум по lock-графу не определён —
  это отдельное решение, а не копипаст.
- downstream-compat workflow teloxide неприменим (NedoBot сам downstream);
  TDLib-oracle и Bot-API DOM-генераторы — домен teloxide, не инфра.
- PG-сьюты не переписывались и не делились (mega-тест — известный долг,
  зафиксирован в аудите; в миграционном PR его не трогаем).
- Dependabot включён только для `github-actions`: cargo-пины `=`/git-rev
  дали бы незамерживаемые PR без ручной правки манифестов.

## Воспроизведение ключевых проверок

```sh
# быстрый lane (как CI lint+test core)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked --workspace --all-targets
cargo deny --locked check advisories licenses bans sources

# nightly-слои локально
NEDOBOT_PROPTEST_SEED=72623859790382856 cargo nextest run --profile ci --locked --lib -E 'test(generated_)'
cargo hack check -p agent-runtime -p nedobot-qr -p provider-access --each-feature --no-dev-deps
sh scripts/run_targeted_mutations.sh html-escape-truncate   # нужны cargo-mutants 27.1.0
sh scripts/run_gamma_mutations.sh                           # нужны cargo-gamma 0.9.0
cargo +nightly fuzz run callback_data fuzz/seeds/callback_data -- -runs=1000 -seed=726238603 -max_len=4096 -rss_limit_mb=2048 -timeout=10
cargo +nightly fuzz run url_parse fuzz/seeds/url_parse -- -runs=2000 -seed=726238605 -max_len=16384 -rss_limit_mb=2048 -timeout=10
```
