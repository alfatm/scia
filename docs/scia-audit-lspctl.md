# SCIA — аудит исходников lspctl

Дата исходного исследования: 24.12.2026. Сохранены исходные доказательства и нумерация разделов. A/R/U/X — baseline старого CLI, не обещание готового single-binary API. SourceLocator больше не включает generation: оно относится к свежей evidence и preview; отдельный prepare-rename/init не нужен в MVP. Это исторический reference, не обязательный scope. Текущие решения — [ТЗ](../../scia-spec.md) и [MVP](../../scia-mvp-plan.md).

## 19. Source audit: реализуемость всех 53 требований поверх lspctl

Дата: 24.12.2026. Состояние требований: §2 (53 уникальных ID). Эта глава уточняет раннюю оценку §7, прежде всего safety gate и объём необходимых изменений исходного lspctl. Это baseline-аудит до наших доработок; A/R/U/X описывают реализуемость в исходной CLI-архитектуре, а не объём рефакторинга для одного бинарника; обязательная библиотечная интеграция F00 добавлена отдельно.

### 19.1. Версии и степень доказательности

Проверены опубликованные исходники пакета **lspctl 0.1.0**, включая каталог CLI и профиль initialize, реализации Query, Owner, Document synchronization, Mutation, Preview и planner. Последний обнаруженный релиз **0.1.5** от 14.12.2026: его changelog и release notes 0.1.2 подтверждают сохранение v1 контракта, исправления со стороны lifecycle, partial results, диагностики, мутаций и синхронизации, но не введение новых named navigation operations. Полный checkout 0.1.5 получить не удалось; точная классификация основана на 0.1.0 и истории изменений, не на компиляции или запуске 0.1.5. В этапе 0 перепроверить выводы на установленном бинарнике, его `schema --full` и реальных серверах. Ни один latency/recall target здесь не считается измеренным.

Классификация:

- **A — без upstream:** можно реализовать полезный функционал в границах ТЗ через существующее публичное API lspctl, Rust/FS или делегирование существующему harness. Обычная зависимость от возможностей конкретного LSP остаётся; это не гарантия всех языков или всех подопераций.
- **R — conditional raw/backend:** доступно частично или потенциально целиком посредством `raw`, server-specific methods либо существующих code actions. Не требуется заранее изменять lspctl; нужны capability probes, fixtures и тесты. Для гарантированного контрактного покрытия конкретной отсутствующей возможности требуется расширение нашего форка при отрицательном результате.
- **U — gap в исходном lspctl (работа в форке):** ограниченная реализация возможна, но для полной поставленной цели нужна дополнительная поддержка/гарантия, которую нельзя обеспечить обёрткой над текущим CLI.
- **X — другая архитектурная задача:** изменение lspctl само по себе не даёт требуемую IDE-семантику; интегрировать отдельный backend или ограничить scope.

| Группа | Всего | A | R | U | X |
|---|---:|---:|---:|---:|---:|
| Semantic navigation | 13 | 7 | 6 | 0 | 0 |
| Diagnostics | 4 | 4 | 0 | 0 | 0 |
| Editing | 8 | 7 | 1 | 0 | 0 |
| Safety | 4 | 3 | 0 | 1 | 0 |
| Filesystem | 5 | 5 | 0 | 0 | 0 |
| Workflow | 7 | 7 | 0 | 0 | 0 |
| System / integration | 11 | 11 | 0 | 0 | 0 |
| Advanced IDE backend | 1 | 0 | 0 | 0 | 1 |
| **Итого** | **53** | **44** | **7** | **1** | **1** |

Числа означают архитектурную реализуемость, а не проценты завершённости. В 44 входят delegated/optional функции из §7.1. 7 R — не семь обязательных PR: их нужно проверить до внесения изменений в форк. В частности, отсутствие named команды не означает недоступности LSP request через raw. В старой CLI-архитектуре базовые операции были возможны на неизменённом baseline. Новый single-binary дизайн добавляет обязательные F00 (library/self-spawn) и F03 (backend-owned verified record). U относится к более сильной workspace-wide freshness; scoped проверки уже доступны в аудите.

### 19.2. Реализация семантического API (13/53)

| ID | Статус | Уже реализовано в lspctl (точка опоры) | Работа в SCIA / условие доработки форка |
|---|---|---|---|
| SYM-01 | A | `workspace-symbols --query`, `document-symbols`; pagination для workspace symbols | Matching paths, scoped fallback, kind filters; не обещать полного глобального recall. При missing range уточнять document-symbols; optional `workspaceSymbol/resolve` через raw, но в initialize отсутствует resolveSupport. |
| SYM-02 | A | Документные символы, context identity/generation/position encoding, document digest | Собственные qualified paths, locator/revision, overloads, ambiguity. Не выдавать ID за постоянную идентичность после изменения. |
| SYM-03 | A | `document-symbols`; клиент заявляет hierarchicalDocumentSymbolSupport | Нормализовать дерево и flat symbols, depth, range precision. Не восстанавливать отсутствующую иерархию догадкой. |
| SYM-04 | A | `document-symbols`, `hover`; синхронизация файлов | Прочитать исходник по проверенному целому диапазону, проекция подписи/тела/docs при доступности; body-only и сигнатуры не универсально извлекаемы без parser/server adapter. |
| SYM-05 | R | `definition` нативно, raw для `textDocument/declaration` | Definition и occurrence anchor уже доступны. Declaration — raw probe с согласованным encoding; при отсутствии negotiation/provider — добавить capability/Query в форке. |
| SYM-06 | R | `hover` нативно; `raw` | Hover/signatures уже работают. `textDocument/typeDefinition` — условно; требуется расширение профиля для унифицированной поддержки, если probe не проходит. |
| SYM-07 | R | `raw` может вызвать `textDocument/implementation` | Провести probe и нормализовать Location/LocationLink. В фиксированном профиле и named providers implementation нет. Не подменять реализацию references. |
| SYM-08 | A | `references --include-declaration true/false`, pagination, partial result support | Группировка по enclosing symbol через document-symbols, snippets/dedup/limits; `Location` не содержит обязательной read/write/call classification. Page.complete — полнота страницы ответа, не полнота анализа программы. |
| SYM-09 | R | `raw`: `textDocument/prepareCallHierarchy`, `callHierarchy/incomingCalls`, `callHierarchy/outgoingCalls` | При работающем raw строить bounded traversal, сохранять opaque data. Нормализовать capability/partial results в форке, если server зависит от advertised client support. |
| SYM-10 | R | `raw`: `textDocument/prepareTypeHierarchy`, `typeHierarchy/supertypes`, `typeHierarchy/subtypes` | Аналогично SYM-09: сохранить server-specific opaque item и owner generation. Не заменять на текстовое перечисление наследования. |
| SYM-11 | A | `references`, `definition`, symbols | Bounded impact view как граф свидетельств. Calls/types расширят представление лишь при SYM-09/10. Не обещать точный whole-program dependency graph. |
| SYM-12 | R | Definition возвращает URI; raw поддерживает явные документы/sync, по release notes 0.1.2 внешний документ требует explicit workspace/server | Файловые зависимости read-only уже возможны при разрешении пользователя. Virtual/non-file URI — отдельные server-specific content requests или backend adapter; текущий filesystem snapshot не является универсальным virtual document API. |
| SYM-13 | A | Config routes by extension/language, per-session Owner, explicit workspace/server | Routing и независимые Rust/TS/Svelte LSP доступны. Связи Svelte ↔ TS только в границах реальной конфигурации сервера; отсутствие общего графа не исправляется одним wrapper. |

### 19.3. Диагностика, редактирование, safety (16/53)

| ID | Статус | Уже есть в lspctl | Работа в SCIA / условие доработки форка |
|---|---|---|---|
| DIA-01 | A | `document-diagnostics`, `workspace-diagnostics`, `published-diagnostics`, DiagnosticCache, previousResultId, progress, fresh/closed flags | Unified shape, severity/source/revision, pull или cached push с явным freshness. Отсутствие diagnosticProvider не означает отсутствие ошибок. |
| DIA-02 | A | Diagnostics + document symbols + references | Intersect ranges, group by symbol, optional referencing symbols и bounded per-file requests. |
| DIA-03 | A | Диагностика с cache/revision и related reports | Собственный baseline ID и сравнение нормализованных diagnostics; не сравнивать stale snapshots как актуальные. |
| DIA-04 | A | `code-actions`, `resolve-code-action`; resolve action может уже создавать preview, `preview create --code-action-file` | List/filter/resolve/preview, disabled actions. Привязка proposal к исходному снимку и всем изменяемым файлам; если proof отсутствует — refuse. Командные эффекты отдельно. |
| EDIT-01 | A | `prepare-rename`, `rename` создаёт native Preview; Query → planner | Resolve selection range, проверка prepare и свежести, review/apply. Не считать все unopened targets автоматически синхронизированными. |
| EDIT-02 | A | `preview create --workspace-edit-file`, immutable plan, preconditions/contentDigest | Range → WorkspaceEdit с null/unversioned document при необходимости; сравнить digest symbol snapshot с preview preconditions; discard mismatch. Не нужно писать собственный writer. |
| EDIT-03 | A | Та же возможность WorkspaceEdit | Zero-length edit на достоверной границе, CRLF/encoding/indent guards. То же сравнение digest. |
| EDIT-04 | A | References + external WorkspaceEdit → preview | Консервативный safe-delete (block external, incomplete, public/unknown), recheck before apply. Межфайловое изменение в момент guard остаётся ограничением; см. SAFE-04. |
| EDIT-05 | A | `format` (full document), `code-actions` с source.organizeImports | Нативный preview full document и organize imports через доступные actions; range formatting в CLI не named, optional raw + checked preview, иначе отдельная capability. |
| EDIT-06 | A | Planner принимает WorkspaceEdit с порядком documentChanges и resource operations | Согласованный набор правок известных снимков, match manifests, конфликт/overlap. Составное выполнение произвольных commands не является атомарным. |
| EDIT-07 | R | CodeAction/refactor kinds, resolve, resource operations create/rename/delete | extract/inline/change signature/move доступны только как реально предоставляемые server refactors. Семантический file rename beyond filesystem operation может требовать willRenameFiles capability или специфичного action; не считать поддержанным по наличию RenameFile. |
| EDIT-08 | A | `execute-command` проверяет advertised commands, `workspace/applyEdit` callbacks дают preview или explicit `--apply-edits`; ledger | Allowlisted explicit task. По умолчанию не разрешать immediate apply. directServerSideEffects=unknown — невозможно доказать отсутствие произвольной записи сервером; такой command блокировать по policy. |
| SAFE-01 | A | Preview record, before manifest, expiry, show/list/discard, contextual diff | Собственный JSON/compact facade, проверка exact preview ID и digest, не усекать safety evidence. |
| SAFE-02 | A | `apply`, stale/config/trust/recovery checks, durable Receipt | Делегировать применение, проверить receipt/outcome; при неопределённом результате не повторять write. Scope: workspace, session и известные preconditions, не полный граф программы. |
| SAFE-03 | A | `recovery status`, recovery operations, transaction/receipt | Отображать backend recovery; пользователь/агент выбирает безопасное восстановление явно. |
| SAFE-04 | U | Snapshot digests, post-response stale check, generation, immutable Preview; refresh открытых документов | Для конкретных файлов — уже A; для полного workspace-wide freshness после external edits, git switch/new files и переиндексации — нужен sync/notification contract в форке или перезапуск Owner как консервативный режим. Даже watcher не гарантирует semantic-ready или отсутствие гонки с некооперативными writers. Не заявлять абсолютную атомарность whole workspace. |

### 19.4. Файловые операции и workflow (12/53)

| ID | Статус | Точка опоры | Что реализует SCIA |
|---|---|---|---|
| FS-01 | A | Не LSP-функция | Rust std + bounded directory traversal/ignore; при необходимости маленький ignore crate или делегирование агенту. |
| FS-02 | A | Не LSP-функция | Bounded read, UTF-8/line ranges, containment, authorized roots. |
| FS-03 | A | Не LSP-функция | Existing agent search/`rg` или optional regex/ignore adapter. |
| FS-04 | A | `preview create`, WorkspaceEdit TextEdit/CreateFile | Подготовка text edits/regex/line anchors, checked manifest. Для pure-file edits без авторизованного LSP оставить native harness; не обходить authorization lspctl. |
| FS-05 | A | Planner multiple files | Сначала собрать matches, показать единый проверяемый preview, если все files/operations поддерживаются и суммы укладываются в limits. |
| WF-01 | A | Workspace config/routing, session status/list/stop, Trust | Stateless CLI root; для MCP per-connection active project allowlist, registration без удаления данных. |
| WF-02 | A | Explicit workspace/server, separate Owners | Несколько заранее разрешённых roots, отдельные read-only запросы. |
| WF-03 | A | `schema config`, capabilities, config files, upstream install skill | Detect installed server/project, readiness + template AGENTS.md; build/test/architecture выводит агент. |
| WF-04 | A | Не LSP-функция | Optional Markdown notes; версия/rename/delete/import; не вводить память в core lspctl. |
| WF-05 | A (delegated) | Agent harness или T3 Code | Build/test/shell через имеющиеся разрешения агента. Не проксировать arbitrary shell через SCIA. |
| WF-06 | A | `help`, `schema --full`, `version` | Короткий skill и dynamic help/schema, actionable errors. |
| WF-07 | A | Session status/list/logs, progress, process identities | Compact counters, OS resource metrics; внешний dashboard опционально. |

### 19.5. Композиция, производительность, интеграции (12/53)

| ID | Статус | Точка опоры | Что реализовать / предел |
|---|---|---|---|
| SYS-01 | A | Named queries, reuse Owner | inspect в SCIA; typed DAG позднее, если нужен. Library устраняет отдельный CLI process, но не Owner IPC. |
| SYS-02 | A | JSON output, pagination нескольких named queries | Проекция, byte/token-oriented budgets, truncation flags, bounded stdout. Не путать pagination lspctl с server-side paging. |
| SYS-03 | A | Bounded Document store, warm session, digest, owner generation | Временные snapshots на inspect и validated locators; не обещать безопасный persistent whole-workspace semantic cache. Для последнего см. SAFE-04. |
| SYS-04 | A | Очередь Owner, request timeout/cancel, session isolation | Bounded workers across Owners, сериализация общего Owner, cancellation/timeout tests. Реальный concurrent same-Owner dispatch потребует изменения Owner loop, но изначальное требование не обязывает его распараллеливать. |
| SYS-05 | A | `session list/status/stop/restart/logs`, capabilities может поднять Owner, idle policy | Warmup через capabilities/query; логирование, метрики, reuse lifecycle. |
| SYS-06 | A | Effective config/select server, capabilities, schema, version | Doctor/setup, capability profiles; автоматический trust запрещён. |
| SYS-07 | A | CLI и upstream skill install | Наши SCIA skills, общий mise/devkit, T3 Code worktree bootstrap без изменения провайдеров. |
| SYS-08 | A | Public CLI JSON | Native/Serena MCP adapter — ответственность SCIA. Уровень C зависит от конкретных операций, pin Serena и behavior tests; недостающие raw capabilities остаются gap адаптера. |
| SYS-09 | A (исходный внешний CLI); F00 для нового дизайна | Binary-only lspctl (Cargo.toml: нет public lib target) | Для принятого single-binary дизайна — минимальная library extraction в форке; standalone CLI остаётся, SCIA вызывает typed API. |
| SYS-10 | A | Generic stdio backend + language routes | Матрица языков и проверенных LSP; server-specific adapters лишь по fixture needs. |
| SYS-11 | A | Rust single binary, open license, OS release targets, local sessions | Собственная сборка/профили/версии/releases/no telemetry. Runtime language servers отдельно. |
| IDE-01 | X | LSP + capability-limited code actions; не IDE runtime | Для debugger, rich static inspections и IDE-specific refactor нужен отдельный engine/backend. Debug Adapter Protocol — другой протокол. Новые generic LSP команды не дадут JetBrains parity. |

### 19.6. Ключевое открытие: safe symbol editing уже позволяет публичный контракт

Первоначальная спецификация предполагала, что `preview create` может потребовать новый upstream expected-digest API. В исходниках 0.1.0 найдена достаточная для scoped file-edit схема, которую нужно подтвердить тестом:

1. `document-symbols` возвращает `context.synchronization.before[]`, где Owner записывает URI, version и digest; `context.resultPositionEncoding` указывает encoding результата, а `context.sessionIdentity` и generation — идентичность.
2. SCIA читает точные bytes и сверяет SHA-256 с digest синхронизированного документа; если незнакомый формат, неизвестная полнота диапазона, sync failure или changed evidence — остановиться.
3. SCIA строит TextEdit/WorkspaceEdit. Для externally composed edits версия DocumentStore не может быть доказана planner при ручном preview create: в коде передаётся пустая map version preconditions. Для unversioned edit использовать стандартный null/versionless вариант, а не подменять version. Проверить конкретное поведение планировщика на fixture.
4. В аудированном CLI: `lspctl preview create --workspace ... --server ... --session-identity ... --position-encoding ... --workspace-edit-file ...`. В новой архитектуре — тот же planner через типизированный API.
5. Ответ содержит `result.preconditions[]` по публичному контракту; у регулярного файла есть `contentDigest` (SHA-256 raw bytes). Сопоставить нормализованный path, expected existence, resourceKind и contentDigest для **каждого** target с исходными байтами, на которых построен edit. Для create — доказать expected absence. Несовпадение/неизвестный digest — discard и ошибка. Не выдавать previewId в агентский workflow до этой проверки; не принимать произвольный ID чужого preview в SCIA guarded write API.
6. Apply точного проверенного previewId: lspctl повторно проверяет before manifest и Trust/identity, использует transaction/recovery, возвращает Receipt. Встроенный backend хранит и проверяет guarded metadata вместе с preview; SCIA не ведёт sidecar. Самостоятельный lspctl вне SCIA не управляется SCIA.
7. Safety proof относится к **содержимому проверенных файлов и выбранному диапазону**. Он не означает, что весь workspace index был актуален или что внешние reference consumers не изменились после guard. Идентификаторы include revision; при конфликте отказывать.

Доказательство в исходниках:
- `src/session/owner_runtime.rs` → `synchronization_result`, post-response validation.
- `src/query.rs` → `QueryContext::json`, position encoding, execution/mutation.
- `src/mutation.rs` → explicit preview create, `persist_preview`, `create_preview_record`; live query preconditions отдельны.
- `src/mutation/state.rs` → `PreviewRecord.preconditions`; `src/mutation/planner.rs` → `ManifestEntry.content_digest`; public `assets/contract/catalog.json` → manifestEntry and previewResult.
- `src/workspace.rs` → raw byte hashing document snapshot.

Итог аудита: existing before manifest достаточно для scoped target proof при сравнении всех preconditions до выдачи ID. Это не готовый single-binary contract: F00 выделяет library, F03 обеспечивает backend-owned verified record и expected-digest/target-set validation (минимальный patch, если существующая запись недостаточна). Проверить race lookup→preview→apply, unversioned edit, BOM/Unicode/CRLF, cross-worktree IDs, recovery; без доказательства write blocked.

### 19.7. Backlog доработок собственного форка lspctl

Не переносить high-level SCIA API, file search, memory, MCP или project activation в форк lspctl. В нём реализуются только низкоуровневые общие improvements, сохраняющие его идеологию CLI, negotiated capability profile и mutation planner. Независимые небольшие исправления можно предлагать upstream, но это не условие выпуска SCIA.

| Приоритет | Fork issue / patch | Почему | Какие ID выигрывают | Необходимость |
|---|---|---|---|---|
| 1 | Extend static navigation capability profile | Добавить client capabilities и normalized providers declaration, typeDefinition, implementation; named requests с единым position encoding & validation, optional workspaceSymbol/resolve | SYM-01/05/06/07/12 | Если raw probes не проходят либо серверу требуется client advertisement. Readiness contract важнее красивых named CLI alias. |
| 2 | Call/type hierarchy support | Согласовать prepare/incoming/outgoing, prepare/supertypes/subtypes; корректная синхронизация item files, opaque data, partial result support | SYM-09/10/11 | При отрицательных raw fixtures; feature-only, отдельно от основного API. |
| 3 | Explicit workspace refresh/invalidation contract | Сейчас ADR 0003 сознательно refreshes bounded opened docs без watcher; unopened files обрабатывает сам LSP. Добавить explicit file-set refresh/notify (create/change/delete) и generation/state signals; необязательный watcher только если подтверждён выигрыш | SAFE-04, SYS-03, SYM-01/08/11, DIA-01/03 | Для сильной workspace-wide freshness; не обещать готовность индекса без серверного сигнала. |
| 0/4 | Minimal library extraction / optional multi-query transport | F00: reusable typed core и self-spawn Owner; optional batching IPC only if measured | SYS-01/02/03/09/11 | Library обязательна для одного файла; multi-query IPC только после профилирования |
| 5 | External preview expected digests | Проверить supplied target hashes/existence в planner до persistence; reuse existing precondition map/manifest | EDIT-02/03/06, SAFE-04, FS-04/05 | F03: обязательно связать proof с backend-owned verified preview record; добавить expected-digest validation, если существующий planner/record недостаточен. |
| 6 | Additional mutation capability profile | Range format, pre-rename file resource notification / server-generated edit, другие server-supported actions; явные rules для callbacks | EDIT-05/07/08 | По необходимости и при подтверждённом серверном workflow; direct side effects невозможно универсально сделать безопасными. |
| 7 | Same-Owner read-only pipelining | Owner loop в аудите принимает очередную обычную команду при active_queries.is_empty(); изменение требует отдельного дизайна snapshots, callback attribution, cancellation, read/write barriers | SYS-04, SYS-01 | Не требование первого релиза. Начать с параллелизма разных Owners и измерить. |

Возможные изменения профиля — не просто добавление строк в JSON: вместе обновляются advertised capabilities, provider registry, request construction, lifecycle/snapshot rules, response schema и fake/real-server contract tests. Не объявлять support, которого клиент не реализует. Для server-specific virtual content/advanced refactors сначала попробовать отдельный capability-aware adapter в SCIA; не требовать от lspctl стать полноценной IDE.

### 19.8. Baseline probes перед библиотечной интеграцией (F00)

1. Зафиксировать actual versions lspctl 0.1.5/current, rust-analyzer, TypeScript/Svelte LSP. Сохранить `lspctl schema --full`, `lspctl capabilities --raw` и публичный session context.
2. На маленьком Rust fixture проверить named find, document-symbols, refs, hover, prepareRename, rename, code actions, format, diagnostics, preview create and apply; все тесты с fake server и files outside workspace только во временном checkout.
3. Raw probe на declaration/typeDefinition/implementation/call/type hierarchy. Пример формы вызова по исходному каталогу 0.1.0:

   ```bash
   lspctl raw --workspace . --server rust \
     --method textDocument/implementation \
     --sync-file src/lib.rs --params-file request.json
   ```

   `request.json` содержит LSP URI/position в negotiated encoding; это не Unicode-scalar input named CLI. Передавать explicit synced documents, не использовать raw для произвольных agent-controlled commands. Отсутствие provider, server error, unexpected shape, stale postResponseChanged или отсутствующая нужная capability — явный unsupported; не выдавать пустой ответ за успешный implementation lookup. Для hierarchy переносить возвращённые items без потери data между prepare и subsequent queries. В актуальном CLI проверить изменение параметров (`--document` упоминается в release notes 0.1.2).

4. Проверить фактическую связку snapshot digest → preview.contentDigest → apply, включая concurrent edit после каждого шага. При любом проблемном сценарии остановить соответствующую мутацию; исправить минимально в форке, а не заменять planner.
5. Нагрузочный тест 1/4/8 agents по одному Owner и по разным worktrees. Зафиксировать queue/latency/child processes/memory, cold vs warm. Отдельно оценить overhead library/Owner IPC на 1/10/100 queries; только затем выбирать batch patch.
6. Проверить external edits, git switch и new/deleted files: старый workspace index vs fresh/restarted Owner, explicit raw synchronized targets. Не хранить cross-command semantic cache без подтверждённой инвалидации.
7. Для Serena parity отдельно собрать fixtures на Rust и TS/Svelte, сравнить semantic recall, normalized results, name path resolution, errors и write outcomes. A/B/C — разные уровни, не объединять их в один процент.

**Решение для разработки:** начинать с A-фич (особенно P0), параллельно делать R-probes. Не ждать acceptance upstream. При наличии рабочей raw реализации фиксировать её как capability-limited path; подтверждённые gaps устранять небольшими независимыми patch в нашем форке, не понижая safety gates. В обязательном релизе использовать проверяемые target-file guards и документированное ограничение freshness, не обещая глобально транзакционный semantic index.

### 19.9. Проверенные первичные источники

- [GitHub main README](https://github.com/spiritledsoftware/lspctl), [changelog](https://github.com/spiritledsoftware/lspctl/blob/main/CHANGELOG.md), [0.1.2 release notes](https://github.com/spiritledsoftware/lspctl/blob/main/docs/releases/v0.1.2.md).
- [Source package 0.1.0](https://docs.rs/crate/lspctl/0.1.0/source/), [Cargo.toml](https://docs.rs/crate/lspctl/0.1.0/source/Cargo.toml).
- [Query implementation](https://docs.rs/crate/lspctl/0.1.0/source/src/query.rs): QueryCommand, Capabilities::require, compose, raw_request, forbidden_raw_method, QueryContext, paging, mutation previews.
- [CLI catalog](https://docs.rs/crate/lspctl/0.1.0/source/assets/contract/catalog.json): commands, flags, schemas, result shapes, digest encoding.
- [Initialize profile](https://docs.rs/crate/lspctl/0.1.0/source/assets/contract/initialize-capabilities.json), [capabilities.rs](https://docs.rs/crate/lspctl/0.1.0/source/src/session/capabilities.rs).
- [Owner runtime](https://docs.rs/crate/lspctl/0.1.0/source/src/session/owner_runtime.rs): request queue/active gate, session initialization, snapshots, post-response change check, callback ledger and cancellation.
- [Workspace](https://docs.rs/crate/lspctl/0.1.0/source/src/workspace.rs), [DiagnosticCache](https://docs.rs/crate/lspctl/0.1.0/source/src/workspace/diagnostics.rs).
- [Mutation entrypoints](https://docs.rs/crate/lspctl/0.1.0/source/src/mutation.rs), [planner](https://docs.rs/crate/lspctl/0.1.0/source/src/mutation/planner.rs), [state](https://docs.rs/crate/lspctl/0.1.0/source/src/mutation/state.rs).
- [ADR 0003](https://docs.rs/crate/lspctl/0.1.0/source/docs/adr/0003-synchronize-filesystem-snapshots-without-a-watcher.md), [ADR 0005](https://docs.rs/crate/lspctl/0.1.0/source/docs/adr/0005-use-a-fixed-static-capability-profile.md).



## Риски исходного backend

### 7.3. Реальность backend lspctl

Изученные исходники 0.1.0 содержат JSON command catalog, named queries, session Owner, `preview create`, planner/apply/recovery и trust gate. Changelog 0.1.5 не заменяет проверку актуального бинарника. Известная архитектура: authenticated loopback per-session Owner (ADR 0001), snapshots без workspace watcher в MVP (ADR 0003), точный preview с recoverable application (ADR 0004), фиксированный LSP capability profile (ADR 0005). Это не произвольные упущения: часть ограничений сознательные invariants. Не нарушать их в wrapper.

| Риск | Почему важен | Способ проверить / решение |
|---|---|---|
| Нет требуемого capability для declaration/implementation/call/type hierarchy | Raw не гарантирует, что backend согласовал метод | Capability probe и реальный LSP fixture; при необходимости named query/profile extension в форке |
| `documentSymbol` может не иметь полного range или возвращать flat results | Symbol replace по одному name range повредит код | Проверять range precision, fail closed; ограниченные языковые adapters только после fixtures |
| LSP `workspace/symbol` не является полным индексатором всех символов | Serena может применять собственные обходы/filtering и server quirks | A/B тест recall, явный scoped fallback, не сканировать весь проект по умолчанию |
| Snapshot/preview race | lspctl может спланировать edit на другом файле, чем использован при resolution | Source audit §19.6 подтвердил public preview preconditions/contentDigest и query synchronization digest в 0.1.0. Сверить на текущем релизе и в fault fixtures; F03 verified backend record и expected-digest check при необходимом patch; запрет при отсутствии proof |
| Safe-delete incomplete references | Внешние consumers, macros, dynamic dispatch и сторонняя запись | Fail closed на incomplete/unknown, repeat guard, worktree isolation; не называть программу доказанно безопасной |
| Owner IPC / library extraction | Встроенная library убирает один process/JSON boundary, но не IPC Owner и не LSP latency | F00 измеряет baseline и smoke self-spawn; оптимизировать hot path после профиля |
| Один Owner сериализует запросы | Несколько агентов в одном workspace конкурируют за очередь | Bound queue, независимые worktrees, не дублировать LSP; измерить суммарный RSS Owner+LSP |
| Нет workspace watcher / incremental sync в аудите 0.1.0 | Внешние изменения могут задерживаться в server index | Тесты git switch/другой агент, явное refresh; реализовать change sync в форке только если проблема воспроизводима |
| TS/Svelte серверы и cross-file rename требуют особой конфигурации | Generic routing не заменяет корректную конфигурацию языкового сервера | Реальные multi-language fixtures; отдельная compatibility matrix |
| Изменение upstream lspctl/Serena | Дрейф API форка, старый Owner после обновления scia | Pin compile-time, typed contract tests, handshake Owner protocol/build compatibility; Serena schema отдельно |


## 17. Источники и неизвестные до начала реализации

Архитектурный аудит основан на опубликованных исходниках `lspctl 0.1.0` и changelog `0.1.5` (релиз от 14 декабря 2026 года). Полный checkout последнего релиза не был собран или протестирован при подготовке ТЗ. Поэтому **этап 0 является обязательным**. Все команды `scia` в документе — proposed public API, не существующие реализации.

Проверить и сохранить версии, а не зависеть от произвольного `latest`:

- lspctl upstream: https://github.com/spiritledsoftware/lspctl
- Changelog: https://github.com/spiritledsoftware/lspctl/blob/main/CHANGELOG.md
- Опубликованные исходники: https://docs.rs/crate/lspctl/0.1.0/source/
- CLI dispatch: https://docs.rs/crate/lspctl/0.1.0/source/src/cli.rs
- Queries: https://docs.rs/crate/lspctl/0.1.0/source/src/query.rs
- Session/API: https://docs.rs/crate/lspctl/0.1.0/source/src/session.rs
- Mutation API и proof: https://docs.rs/crate/lspctl/0.1.0/source/src/mutation.rs
- Mutation planner: https://docs.rs/crate/lspctl/0.1.0/source/src/mutation/planner.rs
- ADR: https://docs.rs/crate/lspctl/0.1.0/source/docs/adr/
- Serena tools и REPL: https://oraios.github.io/serena/01-about/035_tools.html
- Serena classic symbol tools (upstream source, зафиксировать commit в этапе 0): https://github.com/oraios/serena/blob/main/src/serena/tools/symbol_tools.py
- LSP 3.17: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/

Особенно уточнить в публичном контракте текущего lspctl: точные аргументы `preview create`, доступность expected digest/preconditions и preview manifest, version и encoding в document-symbols, raw permissions, обработку partial results, требования к workspace routing, состояние межъязыковых ссылок, условия reuse Owner. Не заменять отсутствующие гарантии собственными обещаниями.
