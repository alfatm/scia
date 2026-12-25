# SCIA — Multi-project / multi-worktree

25.12.2026 · Отдельное задание для coding agent

## 1. Цель и scope

Обеспечить работу одного установленного `scia` с несколькими независимыми и связанными проектами, Git worktrees и monorepo. Интеграция с T3 Code, Claude Code и OpenCode через обычный CLI; каждый агент работает в своём окружении без project registration.

Это дополнение к `scia-mvp-plan.md`, `scia-spec.md`, `AGENTS.md` и ранее подготовленным заданиям. Не редактировать эти документы, не переписывать завершённые этапы, не расширять MVP.

- **MVP:** независимые проекты, автоматический/explicit workspace, изоляция worktrees, reuse Owner несколькими агентами, независимые preview/apply.
- **P1 после MVP:** один bounded read-only поиск в нескольких явно указанных workspace, routing разных языков в monorepo, межпроектная навигация там, где связь реально знает LSP.
- **Не делать:** глобальный project registry, обязательный onboarding/activate, project DB/index/cache, SCIA daemon/mux, централизованный брокер между хостами, автоматические глобальные refactoring transactions.

## 2. Модель и границы

Различать:
- **Worktree:** конкретная рабочая копия (canonical root, не общая директория .git); граница изоляции и мутаций.
- **Workspace:** контекст запроса, выбранный явно или через существующее discovery lspctl. Может содержать несколько языковых проектов.
- **LSP root:** корень анализа конкретного language server (например Cargo workspace root или TS project); не обязан совпадать с Git root.
- **Owner identity:** существующая identity lspctl, достаточная для изоляции по canonical worktree/workspace, серверу, LSP root, effective config, UID/account и версии протокола. Если существующая identity уже гарантирует эти свойства, не вводить вторую identity. Уточнить реальные поля на F00, не фиксировать новый формат ключа заранее.

Один бинарник, несколько локальных Owner/LSP процессов по необходимости. Одинаковая identity → reuse одного Owner/LSP; различающиеся worktree/server/root/config → не смешивать. Разные хосты независимы. Внутри одного Owner соблюдать существующую очередь; параллелизм только независимых Owners.

SourceLocator, QueryContext, preview/receipt всегда привязаны к конкретному workspace/identity. Не принимать относительные пути из другого контекста и не использовать session metadata как authorization.

## 3. Разделение ответственности

| SCIA | lspctl fork |
|---|---|
| CLI scope; выбор конкретного workspace через backend discovery; работа без active project | Canonical root, routing server/LSP root, config/trust, authoritative session identity |
| Semantic operations в выбранном workspace; provenance каждого результата | Owner self-spawn/reuse, auth/IPC, queue, sync, idle/timeout |
| P1: bounded read-only fan-out, aggregation, per-workspace failures, global output limits | Выполнение отдельного запроса в конкретной сессии, capability/error/evidence |
| Явный scope для locator/preview; запрет multi-workspace mutation | Авторитетная проверка containment, identity/generation, target-set/digests, preview/apply/recovery |
| Doctor/skills, интеграционные сценарии | Проверяемый lifecycle и routing contract, standalone CLI regression |

Никаких duplicate project discovery/routing в SCIA. Если backend уже решает задачу — адаптировать интерфейс, а не копировать реализацию.

## 4. MVP: задачи lspctl (MP-F)

| ID | Привязка | Работа |
|---|---|---|
| MP-F01 | F00 / M0 | Проверить discovery из вложенной директории, explicit workspace, symlink aliases, Git worktrees, config resolution. Открыть минимальное typed API backend root/server selection и session context; при воспроизводимом gap исправить существующий механизм. |
| MP-F02 | F00/F02/F04 / M0–M4 | Проверить identity и reuse, конкурентный cold self-spawn одного Owner, независимость разных worktree/root/server/config; sync при external edit/git switch; idle lifecycle, deadline, cancellation, protocol mismatch. Никакого нового пула. |
| MP-F03 | F03 / M2–M3 | Проверить scope preview creation/apply, canonical target containment, workspace/identity/generation и digest guards; foreign preview/locator и rename с target вне workspace → no write. Не строить новый planner. |
| MP-F04 | F04/F05 / M4–M5 | Stress 1/4/8 клиентов same/different identities, race запусков, исчезнувший/перемещённый workspace, failure одной сессии при работающей другой. Сохранить standalone lspctl behavior и единый scia artifact. |

Проверить сначала фактический checkout. Для найденных gaps: failing test → minimal fork patch → pin/lockfile в SCIA → regression. Не изменять protocol или config schema без необходимости; не обещать поддержку новых LSP только по наличию executable.

## 5. MVP: задачи SCIA (MP-S)

| ID | Привязка | Работа |
|---|---|---|
| MP-S01 | S01 / M0 | Каждый вызов определяет workspace: explicit `--workspace PATH` → существующее discovery текущего worktree/project → ошибка при неоднозначности. Не хранить active project. Делегировать canonicalization, trust, server selection backend. |
| MP-S02 | S02–S04/S07 / M1 | Все semantic outputs/locators содержат однозначный workspace provenance; scope относительных путей определён результатом discovery. Find/read/refs/inspect из двух проектов используют те же операции без дублирующей логики. |
| MP-S03 | S05/S06 / M2–M3 | Запись только в одном workspace. Не принимать locator/preview другого workspace, не auto-switch по preview ID. Все мутации через verified backend pipeline. |
| MP-S04 | S08/S09 / M4–M5 | Проверить workflow нескольких агентов на одном и разных worktrees. Doctor показывает текущий root/server/identity/health; skill объясняет explicit workspace для обращения к другому проекту. Не прогревать все серверы заранее. |

Целевой интерфейс MVP (существующий контракт):

```bash
cd ~/src/backend
scia find UserService
scia --workspace ~/src/frontend find UserProfile
scia --workspace ~/src/backend-feature inspect UserService --refs 20
```

Относительные paths интерпретируются согласно текущему workspace contract; не относительно общей .git директории. Ошибка в одном проекте не меняет контекст следующего вызова. Cross-project writes — серия независимых verified previews/apply, управляемая агентом; не общая транзакция. При частичном успехе агент проверяет receipts/Git diff и не делает слепой retry.

## 6. P1: explicit multi-project search

Начинать после прохождения M5. Отдельная задача, не MVP gate. Первый use case — `find` по конечному списку workspace, без project registry.

```bash
scia find UserService \
  --workspace ~/src/backend \
  --workspace ~/src/shared-sdk
```

Это предлагаемый новый read-only CLI contract. Обычный вызов с одним workspace остаётся совместимым.

### MP-P01 — SCIA

1. Разрешить повторение `--workspace` исключительно для `find` в первой версии. Остальные команды, особенно mutation/apply, при нескольких roots отклонять до dispatch. При multi-root не принимать неоднозначные relative `--file/--scope`; пользователь может выполнить scoped query в одном workspace. `--server` опционально применим к каждому root; отсутствующий provider/ambiguous routing явно отразить в per-workspace status.
2. Canonicalize/discover каждый workspace через backend и dedup aliases по фактическому scope/identity. Никакого рекурсивного обнаружения соседних репозиториев и auto-trust. Explicit path — не разрешение запуска произвольного server.
3. Вызвать существующий single-workspace query для каждого выбранного root; ограниченный параллелизм только независимых Owners. Не добавлять новый scheduler/DAG, resolver или cache. Начальные предлагаемые limits: максимум 8 roots на запрос, concurrency 2, общий deadline из `--timeout`. Настроить после измерений, не создавать отдельную конфигурацию.
4. Ограничить upstream payload, fan-out, per-workspace candidates и общий результат/serialized bytes. `--limit` и `--max-output-bytes` относятся ко всему ответу, не умножаются на число roots. При отсутствии полного результата пометить truncation/partial.
5. Сохранить provenance: canonical workspace, backend server, relative path/URI, qualified selector, range/precision, locator только там, где подтверждён. Дедуп внутри workspace/identity; не объединять одноимённые symbols разных worktrees. Порядок групп и результатов детерминирован; те же правила ranking внутри каждого проекта.
6. Вернуть один existing versioned envelope с результатами и per-workspace status (ok/partial/unsupported/timeout/trust_denied и backend error). При частичном успехе сохранить успешные группы и явно показать отсутствие полного охвата; если ни один запрос не успешен — structured failure. Empty success ≠ timeout/unsupported. Не менять существующие exit codes без согласования.

### MP-P02 — lspctl

По умолчанию **никаких новых API multi-project manager**. SCIA агрегирует независимые вызовы. Проверить, что существующий library entrypoint можно безопасно использовать с несколькими независимыми sessions/contexts и что cancellation общего запроса не останавливает чужой Owner.

Если найдена проблема (shared mutable active root, global lock, invalid routing или lifecycle race), исправить узкий gap и добавить backend regression. Не переносить merge/sort/output в lspctl.

## 7. P1: monorepo и реальные межпроектные связи

### MP-P03 — lspctl

- Проверить routing в mixed Rust/TS/Svelte monorepo по файлу и effective config. Cargo crates одного analysis root и одинаковой identity используют один LSP, не создавать Owner на каждый crate. Разным language roots/servers — отдельные identities при необходимости.
- Поддерживать native LSP project model: Cargo workspace/path deps, TypeScript project references и другие штатные механизмы выбранного сервера. Не моделировать граф зависимостей самостоятельно.
- Расширять configuration/capabilities/typed operations только при отрицательном probe. Trust и границы записи worktree неизменны.

### MP-P04 — SCIA

- Использовать backend routing; при неоднозначном workspace-level find без file указать `--server` или вернуть actionable ambiguity. Поиск по всем language servers — отдельный opt-in только после подтверждения потребности; не запускать их автоматически.
- Definition/references через native LSP могут возвращать targets в соседних проектах или dependency sources. Отражать origin workspace/server и внешний URI, не выдавать семантическое совпадение имён за доказанную связь.
- External reads только с существующим явным разрешением. Не auto-open/auto-start другого проекта только из-за URI, полученного от LSP. Если агент хочет работать в соседнем репозитории — отдельный вызов с его workspace и fresh evidence.
- Не обещать global references completeness, cross-language rename или remote/cross-host navigation. Rename с targets вне разрешённого workspace отклонять; не дробить WorkspaceEdit молча. Согласованные изменения нескольких репозиториев агент выполняет отдельными previews с независимыми receipts.

## 8. Acceptance и performance

Создать временный fixture: два независимых Git repo с одинаковым символом; второй worktree одного repo с другим содержимым; Cargo workspace с двумя crates; после MVP — смешанный monorepo и path dependency в соседнем repo. Использовать fake LSP для deterministic/fault cases, real rust-analyzer для семантики Rust, реальные TS/Svelte servers при P1 support claims.

| Test | Проверка | Ответственный |
|---|---|---|
| MP-T01 | cwd nested / explicit root / symlink alias → корректный canonical root; missing/ambiguous → ошибка | MP-F01 / MP-S01 |
| MP-T02 | 1/4/8 клиентов одной identity → один Owner/LSP, включая race cold startup | MP-F02 / MP-F04 |
| MP-T03 | разные repo/worktree/config → нет reuse чужого Owner, результаты соответствуют своим файлам | MP-F02 / MP-S02 |
| MP-T04 | External edit/git switch; stale locator, foreign preview, symlink escape/outside rename → отказ, zero unintended writes | MP-F02 / MP-F03 / MP-S03 |
| MP-T05 | Timeout/crash одного Owner не нарушает другой; idle cleanup не убивает активного клиента | MP-F04 |
| MP-T06 | T3 Code/Claude/OpenCode: два worktrees, один бинарник, scope и preview isolation, без lspctl в PATH | MP-S04 / MP-F04 |
| MP-T07 (P1) | Multi-find: duplicate names сохраняют provenance; alias dedup, limits, timeout/trust denied одного root, partial metadata; multi-write rejected before dispatch | MP-P01 / MP-P02 |
| MP-T08 (P1) | Cargo workspace reuse; Rust/TS/Svelte routing и real path dependency navigation, capability/unsupported честно отражены | MP-P03 / MP-P04 |

MP-T01–06 расширяют существующие T12–T18, T01–T07 и не требуют отдельного framework. MP-T07/08 — после MVP.

- Warm single-query overhead p95 ≤10 ms vs direct lspctl; CLI RSS ≤24 MiB (short) / ≤64 MiB (bounded inspect); ноль лишних Owner/LSP при warm reuse. Existing budgets MVP сохраняются.
- 1/4/8 clients same/different identities: p50/p95/p99, queue latency, peak RSS отдельно CLI/Owner/LSP, суммарные child processes и CPU без двойного подсчёта общих процессов.
- P1: сравнить bounded concurrent multi-find с последовательными эквивалентными запросами; общий deadline/output cap, нет нерегулируемого роста memory/fan-out. Измерять минимум 30 warm iterations там, где применимо; cold start отдельно. Предложенные limits проверить, не обещать абсолютное ускорение без замеров.
- fmt/clippy/tests/release --locked, standalone lspctl regression, no extra runtime dependencies; все mutation tests только в disposable worktrees.

## 9. Definition of Done

Сначала закрыть MP-F01–04 + MP-S01–04 в рамках текущих M0–M5. Если функциональность уже покрыта — regression test и статус `already-covered`, без рефакторинга. После MVP последовательно MP-P01/02 → MP-P03/04; если не хватает среды/capability, фиксировать blocker и не имитировать поддержку.

Отчёт: task ID, repo/commit и pin, `implemented / already-covered / blocked / deferred`, actual tests, measurements, limitations. Не менять предыдущие документы, не пушить/публиковать без владельца.

**Результат:** независимые, лениво запускаемые LSP-сессии с точным scope; multi-project — маршрутизация и bounded read-only aggregation, а не собственная система управления проектами.
