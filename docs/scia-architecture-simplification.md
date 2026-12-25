# SCIA — упрощение архитектуры после аудита CodeScout

25.12.2026 · Инкрементальное задание для coding agent

## Цель

Сократить собственный код SCIA и diff форка lspctl, переиспользуя уже существующие механизмы backend. Не менять scope, пользовательский CLI, гарантии безопасности и порядок MVP. Читать `AGENTS.md`, релевантные части `scia-mvp-plan.md` и `scia-codescout-integration.md`. Предыдущие документы не редактировать.

Сначала проверить фактический код обоих репозиториев и текущий этап работ. Ниже — гипотезы упрощения на основе публичных исходников lspctl 0.1.0 и CodeScout 0.15.0, не подтверждение состояния собственного форка. Уже реализованные и проверенные решения не переписывать ради соответствия названиям функций.

## Задачи

| ID | Что убрать или не создавать | Где / когда |
|---|---|---|
| A01 | Дополнительные backend traits, providers, forwarding layer | lspctl F00 / SCIA S01 (M0) |
| A02 | Дублирующие модели evidence, snapshots, encoding | F00/F02 / S02–S03 (M0–M1) |
| A03 | Отдельный pipeline обработки native WorkspaceEdit | F03 / S05–S06 (M2–M3) |
| A04 | Отдельные backend implementations для каждой navigation-команды | F01 / S04 (M1) |
| A05 | Дублирующиеся resolver, traversal и enrichment | S02–S07 (M1) |

### A01. Минимальный библиотечный интерфейс

В lspctl `src/query.rs` уже существуют `SessionDispatcher`, `PreviewCreator`, `compose`, `execute`. В CodeScout `LspClientOps` и `LspProvider` порождают дополнительные forwarding implementations (`client_ops.rs`, `manager_provider.rs`).

- Переиспользовать внутренний dispatch/preview seam lspctl, выделив минимальные типизированные library entrypoints; не экспортировать весь внутренний API.
- SCIA использует конкретный backend, без дополнительного trait/factory/DI. Не переносить CodeScout mux, manager pool или async runtime.
- Разделить CLI parsing/rendering и исполнение там, где это нужно для library; не вызывать CLI через синтетические argv, subprocess или промежуточный stdout JSON. Owner IPC сохраняется.
- Тестировать через существующий dispatcher/fake LSP seam; не создавать отдельную иерархию mock backends.

**Приёмка:** standalone lspctl CLI без регрессий, SCIA работает без lspctl в PATH, hidden Owner self-spawn сохраняет identity/trust/lifecycle. Нет нового обязательного runtime или дублирующей абстракции.

### A02. Один источник данных о документе и запросе

Проверить `QueryContext` в `src/query.rs`, `DocumentSnapshot`, `DocumentStore`, `resolve_source_position` в `src/workspace.rs` lspctl.

- Сохранить публичный SourceLocator (workspace/file/byte range/digest), но не заводить второй persistent SessionEvidence. Доказательство актуальности текущей операции брать из backend context и проверенного snapshot; допустим минимальный typed view, если существующий контекст не типизирован полностью.
- Не дублировать SHA-256, canonical path validation, преобразование UTF-8/16 и source positions. При недостающем направлении конвертации расширить общий helper, а не создавать второй алгоритм.
- Переиспользовать snapshot/line index в пределах операции. Не копировать весь DocumentStore на frontend, не передавать полный текст через IPC только ради reuse типа. Если нужен bounded read на стороне SCIA — сверить raw bytes с backend digest, не доверять произвольным метаданным.
- Не хранить generation в locator. После restart — fresh resolution/evidence; изменившийся digest, ambiguity, invalid range, неизвестная актуальность → отказ в mutation.

**Приёмка:** T02/T05/T09/T18; Unicode/CRLF/EOF и invalid offsets проверяются общими helpers. Нет второй синхронизации, глобального snapshot/cache или потери before/after evidence.

### A03. Native mutation без второго planner path

Проверить `mutation_query_envelope`, `PreviewProposal`, `PreviewCreator` (`src/query.rs`) и существующие planner/state в lspctl. В рассмотренной версии native rename уже передаёт WorkspaceEdit создателю preview.

- Для rename вызывать native backend operation с проверенными target guards, а не извлекать WorkspaceEdit и повторно отправлять его в другой planner. Сохранить prepareRename по capability и semantic target validation.
- F03: передать expected target paths/existence/digests, identity/generation и необходимые pre-query evidence в существующий preview lifecycle. Проверять каждый фактический edit target до выдачи ID; атомарно связать verified metadata с record. Если proof отсутствует — минимально расширить тот же путь, не строить второй.
- Для replace/insert — один range-edit constructor и существующая external preview entrypoint; общий planner/apply/recovery с native rename.
- Не ослаблять проверку multi-file rename: post-query manifest сам по себе не доказывает актуальность pre-query target set. Неожиданный target, stale digest, foreign/expired ID, recovery/unknown outcome обрабатываются по существующему контракту.

**Приёмка:** T06/T07/T09–T12, preview не меняет исходники, exact apply, наблюдаемое восстановление после crash. Нет direct writes или sidecar SCIA. Если native путь нельзя безопасно адаптировать малым diff — сохранить текущий проверенный путь и зафиксировать причину; не обходить guard.

### A04. Общий путь для read-only LSP operations

CodeScout строит semantic operations поверх общего `LspClient::request`. lspctl уже имеет `DispatchRequest`, raw/named compose и normalizers.

- Использовать существующие named операции везде, где доступны. Для недостающих declaration/typeDefinition/implementation сначала провести F01 probes.
- При необходимости выделить минимальный общий внутренний read-only entrypoint из имеющегося dispatch: фиксированный разрешённый набор LSP methods, capability check, synced documents, negotiated encoding, deadline/cancellation, structured failure, сохранение partial result semantics и корректная нормализация Location/LocationLink.
- Не заменять named queries слепым raw: в lspctl 0.1.0 raw имеет другие настройки capabilities, partial results и progress. Не открывать arbitrary raw/mutations агенту и не обходить callback policy.
- Не добавлять отдельный публичный CLI lspctl и независимый обработчик для каждого нового SCIA navigation alias, когда хватает существующего общего пути.

**Приёмка:** F01/T04 и real Rust fixtures; unsupported/error/partial не превращаются в empty success. Существующий контракт и regression standalone lspctl сохранены.

### A05. Общая семантическая реализация SCIA

CodeScout использует общий SymbolInfo/name-path resolver; применить принцип, не копируя его AST и собственные lossy range models.

- `find` и `outline`: общий traversal/normalization, но сохранить разницу workspace/symbol и documentSymbol.
- `read` и `inspect`: один resolve; использовать его результат и проверенный snapshot для всех частей операции.
- `refs`, definition/declaration/hover/typeDefinition/implementation: общий target resolution и backend request path. Использовать explicit file+position там, где предусмотрено контрактом; не выполнять повторный поиск по имени без необходимости.
- Edit: общий resolver и guard с read-only; затем A03. Существующие CLI aliases оставить самостоятельными.
- Переиспользовать C01–C05 и L01–L06, не создавать второй набор алгоритмов; ограничивать результаты до enrichment.

**Приёмка:** T01–T05/T15; один resolve на inspect, bounded output, отсутствие лишних LSP queries и повторных чтений. Никакого универсального query DSL, DAG, registry или нового framework.

## Порядок выполнения

1. Определить фактическую стадию MVP и наличие эквивалентных решений. A01/A02/A04 проверять в F00/F01/F02 и существующих S-задачах; A03 — при F03, до подключения mutation frontend; A05 — в ходе M1.
2. Если работа уже идёт или завершена, добавить недостающий regression test; не делать массовый рефакторинг. Если упрощение потребует смены контракта, крупного diff или снизит безопасность — отложить и объяснить.
3. Для backend gaps: failing fixture → минимальное исправление в fork → pin + Cargo.lock → SCIA regression. Не изменять чужие рабочие файлы, тесты mutation только в disposable worktree.
4. Замерить before/after на одинаковом release build/fixture/Owner/LSP: LSP calls, file reads, p95 overhead, RSS. Сохранить budgets MVP (warm overhead ≤10 ms, CLI RSS ≤24/64 MiB, один Owner/LSP на identity, ≥30 warm iterations там, где применимо). Не добавлять зависимости ради рефакторинга.
5. fmt/clippy/tests/release --locked, существующие T01–T18 (T08 после MVP), standalone CLI regression. Реальные LSP tests не заменять mock success; отсутствие среды обозначить blocked.

## Definition of Done

Короткий отчёт по A01–A05: `already-covered / simplified / skipped / blocked / deferred`; какие слои, типы или операции устранены либо не были созданы; diff в каждом репозитории; тесты и замеры; оставшиеся ограничения. Если код уже минимален, отсутствие diff — правильный результат. Не пушить/публиковать без владельца.

Один бинарник, embedded lspctl, один Owner на identity, CLI-first, no direct writes, verified preview/apply/receipt/recovery. Упрощение не должно превращаться в новый архитектурный проект.

## Исходники

- [lspctl query.rs (0.1.0)](https://docs.rs/crate/lspctl/0.1.0/source/src/query.rs) — dispatch, context, native mutation/preview, raw/named paths.
- [lspctl workspace.rs (0.1.0)](https://docs.rs/crate/lspctl/0.1.0/source/src/workspace.rs) — snapshots, sync, position encoding.
- [CodeScout client_ops.rs](https://docs.rs/crate/codescout/latest/source/src/lsp/client_ops.rs), [manager_provider.rs](https://docs.rs/crate/codescout/latest/source/src/lsp/manager_provider.rs), [client.rs](https://docs.rs/crate/codescout/latest/source/src/lsp/client.rs) — абстракции и generic request.
- [CodeScout symbols.rs](https://docs.rs/crate/codescout/latest/source/src/lsp/symbols.rs), [symbol/query.rs](https://docs.rs/crate/codescout/latest/source/src/symbol/query.rs) — единая модель и resolver. Аудированный published slice: 0.15.0; latest ссылки сверять перед использованием.
