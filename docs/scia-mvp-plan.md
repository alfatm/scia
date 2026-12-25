# SCIA — план реализации MVP для coding agent

v1.3 · 24.12.2026 · [ТЗ v0.7](scia-spec.md) · [Мотивация](scia-user-story.md)

## 0. Задание

Сделать локальный Rust CLI для semantic code intelligence: один устанавливаемый бинарник `scia` со встроенной библиотекой собственного форка lspctl. Rust/rust-analyzer, Linux x86_64 first. Сначала полезный read-only alpha, затем проверяемые мутации. Реализовывать вертикально: fixture → минимальное изменение → реальные тесты → измерения. Не менять scope без согласования. Каталог 53 фич остаётся в ТЗ; план определяет первый релиз.

## 1. Scope MVP

| Требования ТЗ | Результат |
|---|---|
| SYM-01…04 | find/outline/read, qualified selector, SourceLocator + свежая SessionEvidence |
| SYM-05…08 | definition/declaration/hover/type-definition/implementations/refs при доказанном capability |
| DIA-01/02 | диагностика по файлу/символу; explicit fresh/stale/unknown |
| EDIT-01…03, SAFE-01…04 | replace/insert, затем rename (prepare внутри); verified preview, exact apply, receipt, recovery |
| WF-01/03/05/06, WF-07 | explicit worktree; doctor/help/skill, управление сессиями делегировано backend; сборка/тесты — agent harness |
| SYS-01…07, SYS-09…11 | inspect вместо DAG, bounded/compact JSON, временные snapshots, warm Owner, Rust support matrix, один binary и offline workflow |

Цель: уровень A Serena для включённого набора операций, не drop-in и не полное покрытие 53 требований. Read-only alpha: агент выполняет find → inspect (source/refs/diagnostics) → обычное чтение/сборку. MVP: дополнительно verified replace/insert и multi-file rename → apply → checks, в Claude Code и OpenCode/T3 Code.

**После MVP:** EDIT-04 safe-delete (сначала usage report), EDIT-05…08, SYM-09…13 (кроме Rust routing), DIA-03/04, FS-01…05 (делегировать обычным инструментам), WF-02/04, SYS-08, IDE-01, универсальный DAG из SYS-01, дополнительные языки, MCP/Serena B/C. Без persistent index, cache DB, standalone SCIA daemon, scheduler, shell runtime, Python, dashboard.

## 2. Разделение ответственности

| SCIA (S) | lspctl fork (F) |
|---|---|
| Semantic resolution, SourceLocator, fresh SessionEvidence, normalization, source ranges, inspect/navigation/diagnostics, semantic guards, WorkspaceEdit composition, CLI output, doctor/skills | Library entrypoints; LSP transport/routing, Owner/IPC, trust, document sync/encoding, generation, capabilities, planner + verified preview record, exact apply/receipt/recovery |
| Stateless между вызовами; только временные snapshots/line index в одной операции | Единственный владелец persistent session/mutation state; никаких высокоуровневых SCIA ops |

Два Git-репозитория, минимальный diff форка. Один Rust package SCIA, pinned crate dependency на fork rev в Cargo.toml и Cargo.lock. Оригинальный lspctl CLI остаётся рабочим thin frontend для самостоятельного использования. У пользователя SCIA не должно требоваться lspctl на PATH. Language servers устанавливаются отдельно. Owner = тот же scia executable в скрытом режиме; один файл дистрибуции != один процесс.

## 3. Контракт

### 3.1. Rust library + Owner

F00 фиксирует upstream/fork revisions, Rust/LSP versions, исходные CLI schema/capabilities и проверяет существующие модули. В форке выделить минимальные typed entrypoints существующих операций (не новый LSP client и не полный rewrite). SCIA использует один конкретный backend module и типы/capability flags форка; добавлять только недостающие semantic fields. Fake seam по необходимости, без universal trait, DI, duplicate models или отдельного scia-core crate. Нет subprocess на каждый query, промежуточного CLI JSON, external binary lock/rediscovery или обращения к private Owner socket из SCIA. Existing Owner IPC/LSP protocol не удаляются.

Owner launcher получает проверенный executable + internal argv от frontend (`current_exe()`, например `scia __owner`); скрытый entrypoint не проходит обычный CLI dispatch и не recursively spawn. Сохранить trust/auth, lifecycle, idle policy, queue, identity. Старый/несовместимый Owner после upgrade: явный protocol/build mismatch; штатный stop/restart по запросу, без auto-kill процессов другого активного клиента. Не допускать cross-worktree/config/UID state reuse.

### 3.2. SCIA CLI MVP

Глобально: `--workspace PATH`, `--server NAME`, `--timeout DURATION`, `--format json|compact`, `--max-output-bytes N`; scope/kind/limit там, где применимы. Использовать backend config и CLI flags/defaults; без `.scia.toml` и config wizard в MVP.

| Команда | Семантика |
|---|---|
| `find PATTERN [--file FILE] [--scope DIR] [--kind KIND]` | Bounded exact/prefix/substring ranked candidates |
| `outline FILE [--depth N]`, `read SYMBOL [--file FILE]` | Иерархия; точные definition bytes |
| `refs SYMBOL [--limit N] [--group-by symbol] [--include-source] [--count]` | Locations по умолчанию, в compact со строкой; enrichment опционален; `--count` — число использований по файлам |
| `inspect SYMBOL [--file FILE] [--source] [--refs N] [--diagnostics]` | Single resolve; составной read-only context; bounded parts с explicit partial/unsupported/stale |
| `definition/declaration/hover/type-definition/implementations SYMBOL` | Selector/explicit file+position, capability-aware |
| `diagnostics [--file FILE] [--symbol SYMBOL] [--all]` | File/symbol; workspace только с --all при поддержке, без target запросить scope; bounded freshness-aware |
| `replace SYMBOL --stdin`, `insert SYMBOL --before/--after --stdin` | Общий range edit; правит определение в текущем виде; `--locator JSON` или `--expected-digest SHA256` + scoped selector отказывают, если файл изменился после чтения; code также `--from-file` |
| `rename SYMBOL NEW_NAME` | PrepareRename внутри при capability; multi-file verified preview |
| `preview show/discard ID`, `apply ID`, `receipt show ID`, `recovery status` | Exact lifecycle, без auto-apply |
| `version`, `doctor`, `help`, `schema` | Fork rev, health и прямой discovery backend capabilities; schema из реальных types on demand, без отдельного registry |
| `skill install --target claude/opencode` | No overwrite without explicit consent |

Session operations: использовать existing library lifecycle, при необходимости один thin passthrough `scia backend session …`, не второй registry. JSON наружу: один versioned envelope (§4.3 ТЗ), stable exit codes, context/meta, known/unknown completeness, truncation/errors, backend error stage/delivery/retry; compact не скрывает warnings. Schema/help из реальных types/CLI declaration, on-demand, без ручной копии или отдельного schema framework. Никаких shell interpolation или stdout debug noise.

SourceLocator: canonical workspace scope + relative file/URI + half-open UTF-8 byte definition range + raw SHA-256 digest; qualified selector/selection range только при необходимости. Separate SessionEvidence: свежий sync/query, backend identity/generation, encoding, digest/range. Не хранить generation в locator. После Owner restart при неизменных bytes — свежий resolve и проверка evidence, не auto-retarget; changed digest/range → stale refusal. Location-only ≠ definition; scoped target обязателен для write.

### 3.3. Mutation safety (обязательно)

1. Range edit берёт определение по имени, SourceLocator или expected digest + scoped selector. По имени — текущее определение, неоднозначное имя → отказ; что уйдёт, показывает preview. Проверить workspace, digest/ranges прежде чем строить edit; выполнить fresh scoped resolve/sync с текущим session evidence. Restart при неизменном файле не инвалидирует locator, но preview связан со своей generation. Не редактировать по устаревшему locator.
2. Range edits: один TextEdit constructor для replace/insert. Semantic edits: prepareRename внутри rename при capability, затем native LSP WorkspaceEdit. Общий planner path с expected target paths/existence/digests. Rename: до LSP query получить синхронизированную evidence для известного target set; все фактические edit targets должны быть покрыты. Неожиданный файл/неподтверждённый digest → отказ, не делать новый rename автоматически.
3. Передать planner. Backend сверяет каждый before manifest entry с expected set/existence/digest, session/workspace; атомарно связывает verified metadata с preview record до выдачи ID. F03 переиспользует существующий механизм либо минимально расширяет его. Никаких SCIA sidecar/journal, непроверенных ID.
4. Apply exact ID: backend сохраняет policy/identity/expiry, rechecks manifest/trust, применяет сохранённый план, возвращает receipt или observable recovery. Foreign/stale/expired/corrupt preview → отказ. Не повторять write при неизвестном outcome. Не гарантировать whole-workspace freshness или atomicity при неконтролируемых внешних writers.
5. Safe-delete не MVP; отсутствие references недостаточно. Позднее — ограниченный private/local guard, повтор перед apply; unknown/public/partial → отказ.

## 4. Workstream F — fork lspctl

| Task | Конкретная работа | Acceptance |
|---|---|---|
| F00 · Baseline + library | Pin upstream/fork; собрать original CLI и снять baseline (schema/capabilities/real RA). Выделить `lib.rs` из существующего кода, typed query/lifecycle/planner API, отделить CLI parse/render, передаваемый Owner launcher, общий hidden owner entrypoint; минимальный diff. | Original CLI regression; минимальный scia harness вызывает библиотеку БЕЗ lspctl на PATH; cold self-spawn и reuse warm Owner; auth, routing, logs, idle/timeout сохранены. Actual signatures/contract в docs/backend-contract.md. |
| F01 · Navigation | Probe declaration/type-definition/implementation, named/raw approved methods, negotiated encoding/sync/provider. Расширять client capability profile только по отрицательному probe. | Real Rust trait/definition fixtures или задокументированный unsupported, no fake success (T04). |
| F02 · Freshness | Probe external edits, atomic replace, git checkout, new/deleted docs. Проверить session context/digest/generation, добавить minimal explicit refresh/notify только если gap воспроизведён. | T05/T09/T18; known changed docs sync, stale reject; не обещать global index freshness. |
| F03 · Mutation proof | Проверить существующие digest/preconditions и versionless external edits ([lspctl proof](scia-audit-lspctl.md#196-ключевое-открытие-safe-symbol-editing-уже-позволяет-публичный-контракт)). Минимально обеспечить typed expected-target/digest validation и guarded metadata в backend-owned verified preview record до выдачи ID. Exact apply/receipt + crash recovery; rename pre-query evidence separately. | T06/T07/T09–T12, mismatch/unknown target/foreign ID/no trust → no write; interrupted commit observable. |
| F04 · Lifecycle/load | Stress 1/4/8 clients same/different worktrees; bounded queue, cancellation, self-spawn/reuse, mismatch running Owner after upgrade. | T13/T14/T17; никаких лишних Owner/LSP, явный unknown outcome и bounded errors. |
| F05 · Release dependency | Pin fork rev/lockfile и protocol/build revision, совместимость standalone CLI. Build offline after dependency prefetch; единый scia artifact + checksum/notices. | Чистое временное окружение без lspctl; only scia и rust-analyzer для semantic workflow. No helper extraction/download. |
| F06 · Optional performance | Только после профилирования Owner IPC/queue/sync; bounded multi-query transport или другой минимальный hot-path fix. | Замер до/после, safety/regressions не хуже; не gate автоматически. |

Не переносить high-level resolver/inspect/skills в fork. Не менять protocol/planner ради чистоты кода. F00 — обязательный library gate, не optional optimization.

## 5. Workstream S — SCIA

| Task | Реализация | Depends / acceptance |
|---|---|---|
| S00 · Bootstrap | Один crate, Cargo.lock, pinned fork, minimal CLI/typed envelope, disposable fixture + CI. Provenance inventory Leta. | F00 для real adapter; unit tests могут начинаться ранее; fmt/clippy/test/build. |
| S01 · Adapter/workspace | Typed backend module, canonical root (Git worktree не common .git), routing/trust delegation, version/doctor, bounded result/error/timeout plumbing, hidden Owner entrypoint. | F00; T12–14, T17; no external binary, no duplicate lifecycle. |
| S02 · Symbols | Reuse backend typed models; normalize hierarchical/flat symbols, strict selectors, SourceLocator + separate fresh SessionEvidence. Lazy snapshots per file, no registry/persistent cache. | F02 evidence; T01/T02/T18. |
| S03 · Find/outline/read | Native queries, deterministic filter/dedup/limit, scoped document refinement, verified source slice, correct Unicode/CRLF. | S02; T01–03. No eager workspace scan. |
| S04 · Navigation/diagnostics | Refs + locations, optional source/enclosing grouping after deterministic limit (cap unique files/deadline), definition/declaration/hover/type/impl and freshness-aware diagnostics. | F01/F02, S02/S03; T03–05, unsupported explicit. |
| S07 · Inspect/output | Single resolution, shared verified snapshot, optional refs/source/diagnostics, structured partial result, bounded compact rendering + JSON. No DAG/DSL. | S03/S04; T15; L06. |
| S05 · Verified edits | Compose replace/insert first; then rename (prepare внутри) with coverage from F03. Validate exact target evidence and return only executable verified preview ID. | F03, S02/03; T06/T07/T09. |
| S06 · Apply/recovery | Typed call exact preview apply, show/discard, receipt/recovery, backend-owned guards. No source writes in SCIA, no local metadata sidecar. | F03/S05; T10–12. |
| S08 · Integration | Short skills + doctor, devkit installs one scia + LSP, alpha smoke early; Claude/OpenCode/T3 Code end-to-end using actual worktrees. | S03/04/07 read-only; S05/06 for full workflow; T16. No MCP. |
| S09 · Acceptance | Compare same tasks/raw lspctl/Serena; perf/risk report, fixture trace, release manifest and known limitations. | F04/F05, S08; all MVP gates. |

### 5.1. Leta reuse (по необходимости)

Pinned Leta 0.13.0; source paths/functions, provenance и ограничения — [Leta audit](scia-audit-leta.md). Не подключать crates Leta. Записать adapted / algorithm-only / skipped и regression test; MIT notices при переносе. Ни одного дополнительного runtime или обязательного порта.

| Check | Task | Проверяемый результат |
|---|---|---|
| L01/L02 | S02 | Hierarchy/flat, strict qualified selectors; ambiguous/stale→refusal |
| L03/L04 | S03 | Native scoped queries, bounded filtering, точный Unicode/CRLF source slice |
| L05 | S04 | Location/LocationLink, optional grouped context, honest completeness; ≤1 snapshot/doc-symbols per selected file |
| L06 | S07 | Compact output, known/unknown total, no silent truncation |
| L07–L11 | Later | Hierarchies, graph, file moves, server profiles — только при необходимости |

### 5.2. CodeScout reuse (дополнительные regression cases)

Задание, источник (CodeScout 0.15.0, commit `f7695708`, MIT) и acceptance — [интеграция CodeScout](scia-codescout-integration.md). Этапы, к которым привязаны C01–C07, завершены, поэтому сначала недостающий тест; код меняется только при воспроизведённом gap. Не gate для M0–M5. Итог по каждой задаче — в `docs/reuse-codescout.md`.

Состояние на 25.12.2026 определено по именам тестов и [acceptance](acceptance.md); при выполнении задачи его проверить.

| Check | Task | Уже есть в тестах | Проверить и при отсутствии добавить |
|---|---|---|---|
| C01 | S02 | Одинаковые имена, trait/inherent impl, ambiguity | Generic impl; устойчивость к порядку ответов LSP |
| C02 | S02/S03, F02 | Location-only, Unicode/CRLF/EOF, stale locator, restart Owner | Отказ `read`/`replace`/`insert` для location-only символа через CLI (gap T02) |
| C03 | S03 | Порядок ранжирования, фильтр kind, файлы вне workspace | Перестановка входа, limit до enrichment, timeout/unsupported ≠ пустой список |
| C04 | S04 | Точные refs, группировка, cap 20 файлов | Счётчики на 100+ refs в одном файле: одно чтение, ≤1 documentSymbol |
| C05 | S07 | Лимиты и честная truncation, single resolve в inspect | Части inspect `unsupported`/`stale`/`unavailable` (gap T15) |
| C06 | F03, S05/S06 | Точные байты вокруг правки, multi-file rename, stale/foreign preview, прерванный apply | Generic/trait impl, соседние definitions, пересекающиеся edits, просроченный preview (gap T10), успешный rollback (gap T11) |
| C07 | F02/F04, S01 | 1/4/8 клиентов, один Owner, отдельные worktrees | A меняет файл, B видит изменение; внешняя правка неоткрытого файла (gap T18: на tmpfs она теряется без предупреждения) |
| C08/C09 | После MVP | — | C08 — skipped: расхождения references и call hierarchy не найдено. C09 — сделано после MVP: `scia calls` |

Выполнено 25.12.2026: C01–C07 закрыты тестами, найдены и исправлены три дефекта (C01, C05); таблица выше — состояние до работ, итог — в [reuse-codescout.md](reuse-codescout.md). C08 проверена и закрыта как skipped, C09 сделана после MVP командой `scia calls`.

### 5.3. Упрощение архитектуры (A01–A05)

Задание и acceptance — [упрощение архитектуры](scia-architecture-simplification.md). Этапы завершены, поэтому массового рефакторинга нет: если код уже минимален, отсутствие diff — правильный результат. Не gate для M0–M5; CLI, scope и гарантии безопасности не меняются.

Состояние на 25.12.2026 по коду SCIA и форка (`b357e43`):

| Check | Task | Состояние | Осталось |
|---|---|---|---|
| A01 | F00/S01 | Один конкретный `Backend`, своих traits/DI/forwarding в SCIA нет, subprocess и stdout JSON нет | Library API форка собирает именованные CLI-опции (`--file`, `--line`) для общего dispatch, то есть синтетические argv. Оценить замену типами; если diff форка вырастет — оставить и записать причину |
| A02 | F00/F02, S02/S03 | Второй синхронизации, persistent evidence и глобального snapshot нет; bytes сверяются с digest backend | Дубли: SHA-256 дважды в SCIA и ещё раз в форке; свой `PositionEncoding`; пересчёт UTF-16 в обе стороны. Сначала убрать дубли внутри SCIA, затем решить, отдаёт ли форк общие helpers |
| A03 | F03, S05/S06 | Rename идёт через native операцию backend с expected targets; replace/insert — через один preview entrypoint с тем же guard | Ожидается already-covered; подтвердить T06/T07/T09–T12 |
| A04 | F01/S04 | Navigation-команды — именованные методы поверх одного общего query; raw наружу не выдан | Ожидается already-covered; подтвердить T04 |
| A05 | S02–S07 | Общие нормализация, resolver и snapshot; inspect делает один resolve | Ожидается already-covered; недостающие тесты — C01–C05 |

Итог 25.12.2026 (таблица выше — состояние до работ):

| Check | Статус | Что сделано |
|---|---|---|
| A01 | already-covered, замена опций типами — skipped | Публичный API типизирован, повторного разбора командной строки нет; причина — в [контракте](backend-contract.md#decisions). Diff форка: 0 |
| A02 | simplified | В SCIA один digest и один `PositionEncoding` (тип форка), без преобразования между ними. Общие helpers форка не открыты: причина там же |
| A03 | already-covered | Rename и replace/insert идут через `preview_edit`/`rename` форка с одним guard; T06/T07/T09–T12 |
| A04 | already-covered | T04; лишних обработчиков нет |
| A05 | already-covered | Один нормализатор и один resolver; число запросов и чтений проверяют тесты C03–C05 |

Замеры до и после: [performance.md](performance.md#after-the-fixes-and-the-simplification-of-2026-12-25). Вызовы, байты и память не изменились; p95 на загруженной машине не перепроверен.

### 5.4. Несколько проектов и worktrees (MP-F/MP-S/MP-P)

Задание и acceptance — [multi-project](scia-multi-project.md). MP-F01–04 и MP-S01–04 относятся к завершённым этапам: сначала недостающий regression test, код — только при воспроизведённом gap. MP-P01–04 — P1 после MVP, не gate; новый CLI (`find` с повторным `--workspace`) требует отдельного согласования.

Состояние на 25.12.2026 по коду, именам тестов и [acceptance](acceptance.md); при выполнении проверить:

| Check | Уже есть | Проверить и при отсутствии добавить |
|---|---|---|
| MP-T01 · MP-F01/MP-S01 | Корень из вложенной папки и worktree; symlink даёт тот же корень (вручную); нет workspace → ошибка | Тест на symlink alias. Явный `--workspace` на подпапку берётся как корень без поиска `.git`: зафиксировать контрактом или предупреждением |
| MP-T02 · MP-F02/MP-F04 | 1/4/8 клиентов, одновременный холодный старт, один Owner | Ожидается already-covered |
| MP-T03 · MP-F02/MP-S02 | Разные worktrees получают разных Owners | Одинаковый символ в двух репозиториях и в worktree с другим содержимым: каждый ответ из своих файлов; другой config → другой Owner |
| MP-T04 · MP-F02/F03, MP-S03 | Чужой preview, stale locator, symlink наружу | Locator другого workspace; rename с целью вне workspace |
| MP-T05 · MP-F04 | Отказ и остановка одного Owner, idle shutdown | Падение одного Owner при активном запросе в другом; удалённый или перемещённый workspace |
| MP-T06 · MP-S04/MP-F04 | Прогоны Claude Code в worktree, без lspctl в PATH | Два агента в двух worktrees одновременно; прогон внутри T3 Code |
| MP-T07/T08 · MP-P01–04 | Повторный `--workspace` отклоняется до запроса | P1, после MVP |

Поиск корня остаётся в SCIA: library форка принимает только готовый путь, поэтому второго discovery нет. Выполнено 25.12.2026: MP-T01–T06 закрыты, исправлены два дефекта (SCIA и форк); таблица выше — состояние до работ, итог — в [acceptance](acceptance.md#several-projects-and-worktrees). OpenCode в двух worktrees и прогон внутри T3 Code проверены; последний нашёл третий дефект (незагруженный проект назывался готовым), исправлен. MP-T07 сделан после MVP: `find` с повторным `--workspace`. MP-T08: часть про Rust закрыта тестами без изменения кода, TS/Svelte — blocked (нет серверов).

## 6. Milestones

| Milestone | Работы / gate |
|---|---|
| M0 — Single binary | F00, S00/01: library, pin, typed invocation, self-spawn, standalone CLI regression. F01/02 probes parallel by need. |
| M1 — Read-only alpha | S02/03/04/07 + F01/F02; ранний S08 skill smoke. Real find → inspect, correct bounded refs, useful output. |
| M2 — Scoped mutations | F03 + S05/06: replace/insert, no-write preview, stale/foreign/recovery gates. |
| M3 — Rename | F03 + S05/06: multi-file evidence, rename with internal prepare and exact apply; fail closed. |
| M4 — Workflow | S08 + F04/F05: worktree agent workflow, 1/4/8 load, single binary. |
| M5 — Acceptance | S09, F06 only if measured need; release report, no publication without owner approval. |

Если SCIA-задача заблокирована backend gap: минимальный failing fixture + ожидаемый typed contract + fork issue/commit; сначала backend test, затем pin и SCIA regression. Не подменять semantic failure workaround-ом.

## 7. Проверка MVP

### 7.1. Fixture suite

Создать собственный маленький Rust crate в test fixture: `src/lib.rs` + `src/service.rs` + `src/api.rs` + `tests/service.rs`; несколько одинаково названных методов в разных модулях, trait implementation с типом результата, приватная функция без usages, функция с внешним вызовом, отдельная intentional diagnostic fixture. Включить Unicode/emoji/CRLF cases. Все mutation cases копируют fixture в temp workspace; Git worktrees создаются только из test repo. Fake typed backend/Owner/server должен выдавать детерминированные contract shapes и позволять fault injection.

| Test ID | Проверка | Ожидается | Owner |
|---|---|---|---|
| T01 | Exact + nested + same-name find/outline | Correct qualified paths; ambiguity требует selector | S02/S03 |
| T02 | Flat symbol/location-only, Unicode/CRLF/EOF | Precision unknown или корректный byte range; edit refused for invalid | S02 |
| T03 | Read/refs definition; duplicate names | Required actual usages; optional enclosing symbol; honest partial metadata | S03/S04 |
| T04 | Declaration/type-definition/trait impl на Rust | Trait impl: реальное LSP evidence; declaration/typeDefinition — real case при provider support, иначе подтверждённый unsupported | F01/S04 |
| T05 | Diagnostics по символу, затем external edit | fresh/stale/unknown, no stale-as-clean | F02/S04 |
| T06 | Replace/insert preview then apply | SHA before unchanged by preview; exact expected diff/write; tests pass | F03/S05/S06 |
| T07 | Multi-file rename | Expected target set; missing/unknown target rejected | F03/S05/S06 |
| T08 (Later, не MVP gate) | Safe-delete private leaf vs referenced/public symbol | Scoped permitted case; other cases blocked; guard repeat | Later |
| T09 | Edit between previous read and range edit; lookup/preview; preview/apply | Mismatch refused, no unintended file write | F03/S05/S06 |
| T10 | Corrupt/expired/foreign backend preview record; repeat apply | Refusal or existing receipt, no duplicate write | S06 |
| T11 | Interrupted application/recovery | No hidden partial success; observable recovery/receipt | F03/S06 |
| T12 | Path traversal/symlink/outside workspace/trust denied | No escape, no unauthorized launch/write | F03/S01 |
| T13 | Broken/hanging Owner, oversized result/IPC, self-spawn without lspctl | Bounded error, no recursive CLI spawn, uncertain delivery explicit | S01/F04 |
| T14 | 1/4/8 clients same/different worktrees | Correct isolation, no extra Owner for identical identity, bounded queue | F04/S01 |
| T15 | Inspect single resolve, partial/unsupported, grouped fan-out, output limits | No duplicate resolve, bounded queries/bytes, honest part statuses, no writes | S07 |
| T16 | Real agent worktree run | User-facing find → inspect → preview → apply → checks | S08/S09 |
| T17 | Pinned dependency and old running Owner protocol/build mismatch | Compile-time API compatibility, explicit runtime mismatch; no silent reuse/auto-kill | F00/F04/F05 |
| T18 | Different Git HEAD/new/deleted file, Owner restart (changed/unchanged bytes) | Changed source locator refused; unchanged bytes after restart require re-resolution and fresh evidence; preview generation remains strict | F02/S01/S02 |

L01–L06 из §5.1 — дополнительные regression cases внутри существующих S02/S03/S04/S07; не заменяют обязательные T01–T18 (T08 после MVP). Проверки unsafe paths строить на собственных fixtures, не запускать rename/mv Leta на рабочих директориях. Тесты с реальным rust-analyzer и fake server не взаимозаменяемы: fake проверяет error paths/contract, реальный — семантику Rust. Если нет LSP binary или разрешения тестировать агентский клиент, отметить blocked; не заменять тест stub success.

### 7.2. Performance gates

Целевые budgets, не измеренные данные; §15 ТЗ. Release build на фиксированном runner (например Threadripper 9960X), минимум 30 warm iterations, cold indexing отдельно, p50/p95/p99.

| Метрика | Gate / target |
|---|---|
| SCIA single-query warm overhead vs standalone lspctl | p95 difference ≤ 10 ms, одинаковый scope/Owner/LSP; профиль typed core/IPC/output |
| Normalize 1 000 records | p95 ≤ 5 ms; exact lookup 10 000 symbols ≤ 1 ms (target, не требование кеша) |
| CLI peak RSS | ≤24 MiB short, ≤64 MiB bounded inspect; отдельно Owner/LSP, общий RSS/CPU и queue latency на 1/4/8 |
| Stable warm session | 0 новых Owner/LSP при одинаковой identity |
| Query budgets | outline ≤1 backend call кроме discovery; refs 1 refs + при enrichment ≤1 doc symbols per selected file (явный cap 20 files), resolution отдельно; inspect resolve один раз |
| Output | Valid envelope или structured error; compact 16 KiB, JSON 1 MiB defaults; честная truncation; bounded IPC/results/file reads и timeout (warm 30s default) |
| Correctness stress | 0 unintended writes в fixtures, no preview/foreign ID bypass |
| Agent end-to-end | Median wall time ≤ Serena при сопоставимой успешности; target ≥15% быстрее |
| Context cost | Не выше Serena; target ≥20% экономии против raw lspctl для find/read/refs |

Сравнивать SCIA + skill, raw lspctl + skill, Serena LSP mode на одинаковом model/harness/repo/versions/cache scope/correctness. Не менее 5 независимых runs каждой конфигурации, иначе preliminary. Записывать calls/bytes/tokens/wall/queue/RSS/CPU, success/stale/errors, raw JSON/CSV. Если gate не пройден — профилировать F06 либо согласовать budget, не скрывать failed tasks.

### 7.3. Демонстрация первого релиза

```bash
# scia и rust-analyzer доступны, standalone lspctl НЕ установлен
scia version
scia doctor
scia find UserService
scia outline src/service.rs
scia inspect UserService/create --file src/service.rs --source --refs 20 --diagnostics
# LOCATOR = JSON locator returned with verified source
scia replace UserService/create --file src/service.rs --locator "$LOCATOR" --from-file /tmp/new-definition.rs
scia preview show PREVIEW_ID
scia apply PREVIEW_ID
scia receipt show PREVIEW_ID
scia rename UserService/create register --file src/service.rs
# отдельные preview review и apply по exact ID
cargo check --workspace
cargo test --workspace
```

Команды запускаются на disposable fixtures; реальные интеграционные сценарии Claude/OpenCode проверяют worktree isolation. Успешные read-only сценарии не доказывают write acceptance.

## 8. Definition of Done

- [ ] Fork и SCIA: fmt/clippy/tests/release --locked, regression against original CLI, pinned dependency/protocol, single scia executable (без lspctl в PATH).
- [ ] Real Rust workflow + обязательные fixtures; guarded backend-only mutation/recovery; unsupported/blocked явно.
- [ ] Worktree isolation, trust, cancellation, limits, warm reuse; не запускать/останавливать чужие процессы без разрешения.
- [ ] Проверены budgets; docs/backend-contract.md, reuse-leta.md, compatibility.md/performance.md (допустим один короткий release report), skills актуальны.
- [ ] MIT/Apache + original notices, actual Leta provenance, cargo tree/license audit, checksum. Offline startup при установленных LSP/deps. Не пушить/публиковать без владельца.

Отчёт по задаче: ID, минимальный diff, тесты (actual pass/fail/blocked), backend pin/contract changes, measured result, ограничения/next blocker.
