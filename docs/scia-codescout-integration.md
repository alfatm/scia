# SCIA — интеграция наработок CodeScout

25.12.2026 · Дополнительное задание для coding agent

## 1. Цель и границы

Перенести проверенные алгоритмы и регрессионные сценарии CodeScout в текущую реализацию SCIA. Не форкать CodeScout, не заменять backend lspctl и не расширять MVP. Это дополнение к `scia-mvp-plan.md` v1.3, `scia-spec.md` v0.7 и `AGENTS.md`, а не новый план проекта. При расхождении действуют существующие контракты SCIA.

Работы встраиваются в текущие задачи S/F. Если соответствующий этап уже завершён или находится в работе, не переделывать его: сначала добавить недостающий regression test; менять код только при подтверждённом gap. Не блокировать M0 и не начинать разработку заново. Предыдущие документы не редактировать.

Сохраняются один бинарник, embedded lspctl fork, существующий Owner, stateless SCIA, CLI-first, Rust-first, verified preview/apply. Никаких зависимостей CodeScout, Tree-sitter, SQLite, embeddings, MCP, второго mux/daemon, индекса, собственного файлового planner или глобального кэша.

## 2. Источник и правила reuse

- Репозиторий: https://github.com/mareurs/codescout (MIT).
- Базовый срез для задачи: [CodeScout 0.15.0, опубликованные исходники](https://docs.rs/crate/codescout/0.15.0/source/), commit `f7695708e093868d59ba32de04648d6994a76568` по метаданным опубликованной версии.
- Перед переносом сверить наличие файлов/функций, ревизию и лицензию фактического checkout; не подтягивать master автоматически. При необходимости сравнить с новой версией вне runtime SCIA.
- Reuse Leta (L01–L06) сохраняется: сравнивать реализацию SCIA с обоими источниками, не создавать параллельные resolver/formatter.
- Сначала fixtures и проверка текущего кода, затем минимальный diff. Предпочитать тестовые сценарии и небольшие чистые алгоритмы целым модулям. Не копировать типы CodeScout, если эквивалент уже есть в lspctl.
- Для каждой задачи C01–C09 зафиксировать `adapted / algorithm-only / already-covered / skipped / deferred / blocked`: ревизия, путь/функция, локальный тест и результат. Вести короткую запись в новом `docs/reuse-codescout.md` по мере реализации. При копировании/адаптации исходного кода сохранить исходные copyright/MIT notices и указать происхождение.

## 3. Карта интеграции

| ID | Наработка CodeScout | Куда | Когда | Связь с MVP |
|---|---|---|---|---|
| C01 | Qualified symbol resolution, ambiguity | SCIA | M1, S02 | L01/L02, T01/T02 |
| C02 | Location-only refinement, stale ranges | SCIA + lspctl при gap | M1, S02/03 + F02 | T02/T09/T18 |
| C03 | Native workspace symbol filtering | SCIA | M1, S03 | L03/L04, T01/T03 |
| C04 | Reference context without redundant reads | SCIA | M1, S04 | L05, T03/T15 |
| C05 | Shared output limits, explicit overflow | SCIA | M1, S07 | L06, T15 |
| C06 | Adversarial edit fixtures | lspctl + SCIA | M2–M3, F03/S05/06 | T06/T07/T09–12 |
| C07 | Multi-agent coherence, lifecycle | lspctl + SCIA | ранний fixture F02; M4, F04/S01 | T13/T14/T17/T18 |
| C08 | References undercount detection | SCIA, backend capability при gap | После MVP, если нужен | SYM-08/09, отдельные тесты |
| C09 | Bounded call graph traversal | SCIA + lspctl при gap | После MVP | SYM-09 |

C01–C07 — дополнительные regression cases существующих задач, а не самостоятельные блокирующие workstreams. Если текущая реализация покрывает case, достаточно теста/записи. C08–C09 не включать в контракт и CLI MVP.

## 4. Задания для агента

### M1 — Read-only alpha

**C01. Нормализация и разрешение символов (S02)**

Источник: [src/symbol/query.rs](https://docs.rs/crate/codescout/0.15.0/source/src/symbol/query.rs) — поиск по name path, `find_unique_symbol_by_name_path`, `symbol_name_matches`.

- Интегрировать в существующий resolver: exact/qualified match прежде prefix/substring; учитывать фактические LSP-имена generic/trait/impl/вложенных символов. Не отбрасывать различающие части идентификатора.
- При отсутствии точного scoped match вернуть ограниченный список кандидатов с file/kind/qualified path; never pick first. Fuzzy matching допускается только для поиска/подсказок, не как доказательство identity для write.
- Не использовать обязательный AST или глобальный symbol index.

Acceptance: identical leaf names в разных modules/impl, generic и вложенные symbols; exact qualified match устойчив к порядку LSP results; ambiguous/missing target запрещает любые дальнейшие изменения.

**C02. Достоверные диапазоны и синхронизация (S02/S03, F02)**

Источник: тот же `query.rs` — `resolve_range_via_document_symbols`, `find_matching_symbol`, `fetch_validated_symbol`.

- Для location-only результата при необходимости сделать один scoped documentSymbol refinement; выбрать однозначный символ по source identity и координатам. Если точный definition range не подтверждается, обозначить unknown/partial; не выдавать исполнимый locator.
- Использовать существующие SourceLocator, SessionEvidence, lspctl sync/generation и byte digest. Повторный sync/resolve допускается в пределах deadline при наблюдаемом изменении, не по фиксированным задержкам.
- Не переносить выбор по первому совпадению имени, эвристику ±1 строка или sleep 50/100 ms как гарантию freshness. Backend менять только при воспроизводимом sync gap.

Acceptance: location-only, same-name adjacent methods, invalid UTF offsets, CRLF/Unicode/EOF, atomic file replacement, external edit при lookup, Owner restart. Invalid/stale/ambiguous → отказ mutation; идентичные bytes после restart → новый evidence, не reuse старого.

**C03. Прямой поиск и фильтрация (S03)**

Источник: [src/tools/symbol/symbols.rs](https://docs.rs/crate/codescout/0.15.0/source/src/tools/symbol/symbols.rs).

- Нативный workspace/symbol; применить workspace/scope/file/kind фильтры, dedup и детерминированное ранжирование до чтения исходников. При необходимости уточнять выбранный файл через documentSymbol.
- Для timeout/unsupported/location-only возвращать honest partial/unknown, не выдавать отсутствие результатов как доказанное отсутствие символа.
- Не переносить eager traversal всех файлов и Tree-sitter fallback. Не строить новый поисковый движок.

Acceptance: одинаковые результаты при перестановке input, out-of-scope символы исключены, limit применяется до enrichment, timeout/unsupported явно отмечен; budget outline ≤1 backend call кроме discovery.

**C04. References и обогащение контекстом (S04)**

Источник: [src/tools/symbol/references.rs](https://docs.rs/crate/codescout/0.15.0/source/src/tools/symbol/references.rs).

- Брать его алгоритмы обработки locations и контекста, а не схему повторного чтения файла на каждую ссылку.
- Pipeline: native references → normalize/validate → scope filter → deterministic dedup/order/limit → group selected refs by file → lazy per-file snapshot → optional source/enclosing symbol.
- По умолчанию locations. Enrichment только по существующему CLI-флагу; один snapshot и максимум один documentSymbol query на выбранный файл. Сохранить cap 20 files, deadline, byte budget.
- Не заменять semantic references текстовым поиском; отсутствие ссылок не доказывает безопасное удаление.

Acceptance: 100+ references в одном файле → одна загрузка snapshot, ≤1 doc symbols для enrichment; при refs без enrichment нет этого I/O/fan-out; truncated/partial/total metadata честны. Проверить real Rust usages и fake backend counters.

**C05. Единый bounded output (S07)**

Источник: [src/tools/output.rs](https://docs.rs/crate/codescout/0.15.0/source/src/tools/output.rs) — OutputGuard, OutputMode, OverflowInfo.

- Использовать идею общего лимитера для существующих JSON/compact renderer. Не копировать отдельные transport types, новый framework или дублирующий output module.
- Ограничивать expensive enrichment до формирования ответа, затем проверить окончательный serialized byte size. Различать known/unknown total, частичные данные, truncation и unsupported; не резать JSON/string посередине.
- Caller limit не отменяет глобальные safety bounds. Использовать текущие параметры MVP (compact 16 KiB, JSON 1 MiB defaults); tiny budget при невозможности envelope → structured error по существующему контракту.

Acceptance: T15, Unicode/escaping, длинный body, oversized input, малый budget; валидный ограниченный output, stable ordering, inspect resolve ровно один раз.

### M2–M3 — Безопасное редактирование

**C06. Adversarial edit regression suite (F03, S05/S06)**

Источники: [src/tools/symbol/edit_code.rs](https://docs.rs/crate/codescout/0.15.0/source/src/tools/symbol/edit_code.rs), [src/symbol/edit.rs](https://docs.rs/crate/codescout/0.15.0/source/src/symbol/edit.rs), [CHANGELOG](https://github.com/mareurs/codescout/blob/master/CHANGELOG.md) (тестовые сценарии, не unpinned implementation).

- Переиспользовать тестовые идеи: doc comments/attributes, adjacent sibling definitions, same-name methods, generic/trait impl, replacement at EOF, Unicode/CRLF, malformed/overlapping ranges, rename через несколько файлов.
- Проверять точные before/after bytes и ожидаемый diff, сохранность соседних definitions, отсутствие writes на preview, cargo check/test после apply, no-write при stale/foreign/unknown target.
- В backend тестировать invalid UTF-16 boundary, overlapping/conflicting edits, изменение digest после preview, partial I/O failure/crash/recovery. Поведение planner при допустимых комбинациях TextEdit определяет LSP и существующий контракт; не обходить проверку.
- Не переносить `apply_text_edits` или `do_rename` напрямую: в аудированном срезе встречаются permissive offsets, обработка строк с риском потери CRLF и последовательная запись с best-effort rollback. SCIA сохраняет единственный backend-owned verified preview → exact apply → receipt/recovery.
- Backend gap: failing test → minimal lspctl fix → update pin/lockfile → SCIA regression. Никаких std::fs::write исходников из SCIA.

Acceptance: каждый негативный case либо корректно отвергается до write, либо имеет проверяемый recovery по контракту; no hidden partial success; 0 unintended writes. Rename evidence и target coverage не ослаблять ради прохождения happy path.

### F02 / M4 — Согласованность между агентами

**C07. Shared LSP coherence (F02/F04, S01)**

Источники: [src/lsp/mux/coherence_rust.rs](https://docs.rs/crate/codescout/0.15.0/source/src/lsp/mux/coherence_rust.rs) — `two_agents_coherent_after_edit`; [src/lsp/manager.rs](https://docs.rs/crate/codescout/0.15.0/source/src/lsp/manager.rs); [src/lsp/mux/protocol.rs](https://docs.rs/crate/codescout/0.15.0/source/src/lsp/mux/protocol.rs).

- Добавить двухклиентный Rust fixture при реализации F02: A и B в одном worktree через общий Owner; A меняет fixture, B запрашивает символ/refs/diagnostics; проверить свежесть после синхронизации, отсутствие stale-as-fresh. Добавить изменение внешним редактором без notify от A.
- В M4 расширить до 1/4/8 клиентов same/different worktrees и config identity. Проверять один Owner/LSP на одинаковую identity, разделение разных identities, generation, queue/deadline и sync после restart.
- Идеи startup barrier, cooldown/restart и document lifecycle использовать только при воспроизведённом сбое существующего Owner. Не копировать manager/mux, не запускать дополнительный daemon, не вводить второй registry.

Acceptance: real rust-analyzer test (не только mock); stale locator/preview не может привести к mutation; concurrent read/write и external edit не ломают coherence contract. Не обещать global LSP index freshness: если семантическая актуальность не доказана, показать unknown/stale или отказаться по контракту.

### После MVP — только по подтверждённой потребности

**C08. Выявление неполных references**

Источник: `references.rs`, `references_completeness_hint`. Сравнение native references с incoming call hierarchy иногда выявляет пропущенные вызовы (в том числе в тестовых модулях Rust).

Начать с fixture, выявляющего реальное расхождение. Если capability подтверждена, реализовать опциональную проверку (например `refs --verify`, отдельное согласование CLI): bounded prepareCallHierarchy + incomingCalls, сравнить дедуплицированные сравнимые call sites по URI/range в одинаковом scope. Отсутствие расхождений не означает completeness; unsupported/timeout → verification unknown. Не считать synthetic/no-range calls, не утверждать undercount только по сырым totals, не добавлять overhead в обычный refs. Это предупреждение, не доказательство безопасности rename/safe-delete.

**C09. Call graph**

Источник: [src/tools/symbol/call_graph/](https://docs.rs/crate/codescout/0.15.0/source/src/tools/symbol/call_graph/) и исторические исправления BFS в changelog.

Когда будет задача SYM-09: использовать native LSP call hierarchy, bounded BFS с dedup/cycle handling, cap depth/nodes/edges/requests/concurrency/deadline. Параллельность только в рамках Owner/backend policy и измеренной пользы. Не строить call graph DB; partial/unsupported обозначать явно. Не добавлять до завершения основного MVP.

## 5. Порядок выполнения и критерии завершения

1. Определить фактическую стадию SCIA. M0 оставить без новой инфраструктуры. Для этапа в работе выбрать ещё не закрытые C-задачи; для уже завершённого этапа — только missing regression cases отдельным малым diff.
2. Для каждой C-задачи сначала проверить состояние собственного кода и соответствующие L01–L06 Leta. Не переносить дублирующиеся реализации. Закрыть read-only C01–C05 до перехода к новым mutation features, если не конфликтует с уже идущими задачами.
3. C06 выполнять вместе с F03/S05/S06, C07 — с F02/F04. При backend gap исправление находится в форке lspctl, high-level policy — только в SCIA.
4. Сохранить существующие performance gates: p95 single-query overhead ≤10 ms vs lspctl, p95 normalization 1 000 records ≤5 ms, CLI RSS ≤24/64 MiB (short/inspect), один warm Owner/LSP на identity, bounded refs/output. Сравнить before/after на том же release build, fixture, runner, LSP и scope; ≥30 warm iterations там, где применимо. Зафиксировать query counts, file reads, bytes, p50/p95/p99, RSS. Не обещать ускорение без измерения; отсутствие test/runner обозначить blocked.
5. `cargo fmt --check`, clippy, tests, release build --locked. Real LSP cases + fake error-path tests; test mutations только в disposable worktrees. Проверить cargo tree/lock diff: никаких CodeScout runtime dependencies и необоснованного роста графа.
6. В отчёте: C-ID → destination task → status → source provenance → regression test pass/fail/blocked → measured overhead → ограничения. Новые публичные API и scope изменения только с согласованием. Не пушить/публиковать без владельца.

**Done:** закрыты применимые C01–C07 без нарушения существующих T01–T18, архитектуры, безопасности и budget MVP; C08/C09 явно deferred. Ценность интеграции — доказуемо более устойчивый SCIA, а не количество заимствованного кода.
