# SCIA — Semantic Code Intelligence for Agents

Техническое задание и критический анализ реализации независимого open-source инструмента семантической работы с кодом.

- Статус: проект спецификации, v0.7 (24.12.2026), backend — собственный форк lspctl; исследования вынесены в [docs/research](./).
- Репозиторий SCIA создан владельцем; предполагаемый путь `alfatm/scia` (точный URL не проверен).
- Cargo package и бинарник: `scia`.
- Язык: Rust stable, edition 2024.
- Лицензия: MIT OR Apache-2.0.
- Целевые пользователи: coding agents в Claude Code, OpenCode, Pi и T3 Code, включая локальные LLM и нескольких агентов на одном хосте.
- Backend: собственный форк `lspctl` в отдельном репозитории, подключённый как Rust library по pinned revision. **Один распространяемый бинарник `scia`**, Owner запускается из него же; языковые серверы устанавливаются отдельно.

Документ намеренно разделён на **две части**: сначала продуктовый scope, затем архитектура, приоритеты и критерии приёмки. Подробные исследования вынесены отдельно. Не исключать функцию из каталога требований только потому, что текущий backend не умеет её выполнять. Не выдавать пожелание за обязательство реализации, готовую фичу или гарантию LSP.

# Часть I. Продуктовые требования и желаемый API

## 1. Цель продукта

SCIA — высокоуровневый, agent-first headless IDE engine. Агент получает точный ответ на вопрос о коде или проверяемый план изменения, не тратя контекст на чтение лишних файлов, преобразование координат LSP и самостоятельное разрешение зависимостей.

Две цели:

1. Функционально заменить бесплатный LSP-режим Serena в повседневной работе агента, в том числе при миграции существующего workflow.
2. Превзойти его по стоимости инструментальных вызовов, компактности контекста и надёжности редактирования при сопоставимой корректности.

Продукт должен быть свободным, бесплатным, self-hosted, без облачной авторизации, обязательного MCP и привязки к провайдеру LLM. CLI является основным интерфейсом; дополнительные интерфейсы не требуют независимого индекса. Никакой telemetry по умолчанию. Полноценная работа без Интернета при уже установленных инструментах и зависимостях проекта.

Целевой workflow: агент выбирает workspace → получает структурный обзор → ищет и читает символы → исследует ссылки и типы → планирует изменение → проверяет preview → применяет → проверяет диагностику и тесты → передаёт результат reviewer. Поиск, чтение, анализ и редактирование должны быть доступны как независимые операции и как составной запрос.

## 2. Полный каталог желаемых возможностей

Идентификаторы требований стабильны: ими следует ссылаться из архитектурных решений, issues, roadmap и тестов. Каталог описывает **что хочется получить**, а не заранее выбранный способ реализации. Статус каждой группы определён в §7; аудит всех 53 требований и upstream gaps — [lspctl research](scia-audit-lspctl.md).

### 2.1. Семантическое чтение и навигация

| ID | Возможность | Требуемый результат |
|---|---|---|
| SYM-01 | Workspace и document symbol search | Поиск точного имени, suffix/absolute path, prefix/substring, фильтры по kind, file/dir/language; стабильное ранжирование, bounded results |
| SYM-02 | Адресация по имени символа и ID | Пути `Type/method`, disambiguation overloads/impls, относительный файл, проверяемый revision locator, ошибки ambiguity/stale |
| SYM-03 | Outline | Компактное дерево classes/structs/traits/functions/fields, depth, descendants, диапазоны, подписи, scope; без тел по умолчанию |
| SYM-04 | Чтение определения | Извлечение только определения, сигнатуры, документации и/или тела; source snippets, line ranges, отдельный режим для дочерних символов |
| SYM-05 | Definition / declaration | Навигация от символа или occurrence под курсором; поиск по файлу и однозначному текстовому anchor |
| SYM-06 | Hover / type definition | Типы, inferred type, сигнатуры и документация в нормализованном виде; capability-aware |
| SYM-07 | Implementations | Поиск реализаций trait/interface и override, связь с declaration, фильтры и информация о реализации |
| SYM-08 | References | Все доступные семантические usages, enclosing symbol, relative file, line, snippet, declaration/read/write/call classification только при достоверном источнике |
| SYM-09 | Call graph | Incoming/outgoing calls, глубина, лимит вершин, dedup/cycles; явное различие с графом references |
| SYM-10 | Type hierarchy | Supertypes, subtypes, trait/interface relationships; ограниченная глубина и детерминированная выдача |
| SYM-11 | Dependency / impact view | Обзор затронутых symbols/files/crates на основе доступных references, call hierarchy и деклараций; provenance и границы полноты |
| SYM-12 | External definitions | Чтение исходников dependency/library, virtual document лишь при поддержке; read-only и explicit authorization |
| SYM-13 | Cross-language routing | Rust + TypeScript + Svelte, monorepo, выбор нескольких LSP по scope; корректные cross-file и cross-language relationships там, где их знает backend |

### 2.2. Диагностика, исправления и редактирование

| ID | Возможность | Требуемый результат |
|---|---|---|
| DIA-01 | File / workspace diagnostics | Push/pull diagnostics, severity/код/источник, связывание с диапазоном и revision; свежесть явно обозначена |
| DIA-02 | Symbol diagnostics | Ошибки внутри символа, при необходимости в referencing symbols; группировка и фильтры |
| DIA-03 | Diagnostics delta | Сравнить before/after, показать новые/исчезнувшие сообщения после изменения; не выдавать старую диагностику за свежую |
| DIA-04 | Code actions | Список, фильтр, resolve, quick fixes/assist/import management; управляющий шаг создаёт проверяемый preview |
| EDIT-01 | Prepare / semantic rename | Переименование definition и references средствами LSP; prepare внутри rename, многофайловый diff |
| EDIT-02 | Replace entire symbol | Замена полного definition range, включая signature где это соответствует backend; не смешивать с отдельным body-only режимом |
| EDIT-03 | Insert before/after | Добавление метода, поля, import или функции рядом с известным anchor, предсказуемые границы и отступы |
| EDIT-04 | Safe delete | Найти и показать препятствующие references; удалить только при приемлемой полноте и отсутствии внешних ссылок; повторный guard перед apply |
| EDIT-05 | Format / organize imports | Явная операция и preview, без неявного изменения соседнего кода |
| EDIT-06 | Compound edit | Один preview для согласованного набора правок в нескольких файлах, с detection overlap и конфликтов; не серия неатомарных apply под видом транзакции |
| EDIT-07 | Расширенные refactor | Extract (function/variable), move, inline, change signature, rename file/directory, если LSP/IDE предоставляет надёжную операцию; не эмулировать недоступную семантику случайным текстовым replace |
| EDIT-08 | Backend commands | Обнаружение и явное разрешение только поддерживаемых `executeCommand`, resource operations и server callbacks с правилами trust |
| SAFE-01 | Preview / diff | Изменения не попадают в workspace до принятия; diff, список файлов, exact ID, preconditions, срок действия |
| SAFE-02 | Apply / receipt | Commit точного preview с проверкой workspace, revision, authorization, conflicts; повтор не создаёт дубликатов |
| SAFE-03 | Recovery | Диагностика недоприменённой транзакции, восстановление, отчёт о наблюдаемом состоянии; не скрывать частичный результат |
| SAFE-04 | Freshness / validation | Защита от stale symbol, изменения файла другим агентом, git switch и падения LSP; отсутствие записи вне worktree |

### 2.3. Файловые операции и совместимость обычных workflow

Это также желаемая поверхность продукта: не обязательно реализовывать всё внутри semantic core. Serena предоставляет такие инструменты наряду с LSP. SCIA должна определить, что поддерживается нативно, что делегируется агенту и что доступно только в compatibility profile.

| ID | Возможность | Требуемый результат |
|---|---|---|
| FS-01 | Workspace file discovery | Поиск файла по маске, list directory, recursive scope, ignore rules, защита от обхода workspace |
| FS-02 | File read | Чтение диапазона строк с лимитом, текст/encoding, понятные ошибки для binary/large files |
| FS-03 | Pattern search | Literal/regex search, include/exclude paths, context lines, max results; компактный вывод |
| FS-04 | Text editing | Create text file, replace literal/regex, replace/insert/delete lines; точные anchors, preconditions, preview |
| FS-05 | Multi-file text replace | Dry run, выбор отдельных matches, ограничения, один проверенный план |
| WF-01 | Project activation / inspect / switch | Явный текущий workspace, список разрешённых проектов, effective config, session lifecycle |
| WF-02 | Read-only cross-project analysis | Явно зарегистрированный внешний workspace, read-only scope, никакой неявной смены проекта |
| WF-03 | Onboarding | Определение языков, структуры, build/test entrypoints, conventions и LSP readiness, выдача данных для AGENTS.md |
| WF-04 | Project memory | Простые именованные Markdown-заметки, list/read/write/edit/rename/delete и импорт существующих заметок при миграции; отдельный opt-in, никакого AI memory DB |
| WF-05 | Shell/build/test | Возможность продолжать стандартные команды сборки и проверок из agent harness; не обязательный shell tool внутри SCIA |
| WF-06 | Initial instructions / progressive help | Короткое описание инструмента, dynamic tool discovery, schema по запросу, справка по выбранной функции, подсказки после ошибок |
| WF-07 | Dashboard / observability | Список сессий, логов и ресурсов, health, timings/call metrics, компактный CLI JSON; dashboard — возможный внешний потребитель, не обязательный runtime |

### 2.4. Композиция, производительность и управление средой

| ID | Возможность | Требуемый результат |
|---|---|---|
| SYS-01 | Composition / Batch API | `inspect`: один resolve и ограниченный составной контекст (MVP); typed DAG, projection и ссылки на outputs — только после подтверждения потребности |
| SYS-02 | Context economy | Compact / JSON / fields; max chars/bytes/items/depth; честные truncation/completeness, progressive disclosure |
| SYS-03 | Reuse / caching | Прогретые LSP, reuse промежуточных snapshots/line index/symbol results; bounded memory, согласованность после внешних правок |
| SYS-04 | Concurrent workload | Ограниченные read-only запросы, независимые серверы/worktrees, безопасные barriers для мутаций, queue deadline и cancel |
| SYS-05 | Host lifecycle | List/status/logs/stop/restart/warmup и наблюдаемость через существующий backend, без отдельной системы сессий SCIA |
| SYS-06 | Setup / capability discovery | `setup` одной командой; `doctor`, конфигурация backend, LSP readiness и capabilities |
| SYS-07 | Agent integration | Skills для Claude Code/OpenCode/Pi, репозиторные настройки, T3 Code worktree hooks при необходимости, общий mise/devkit |
| SYS-08 | MCP / Serena compatibility | Opt-in stdio, общий semantic core, классические tool schemas и миграция без Python (подробности §3) |
| SYS-09 | Programmable integration | Нативная Rust library для SCIA core; JSON contracts; возможность строить собственный workflow из shell или внешнего runtime |
| SYS-10 | Language support matrix | Rust first, затем TS/Svelte, и расширение на другие LSP без переписывания core; per-language fixtures и честные unsupported responses |
| SYS-11 | Reliability / delivery | Offline, no telemetry, open-source, stable CLI/API, Linux first и переносимость, минимальные зависимости, release checksums |
| IDE-01 | Advanced IDE backend | Возможность в будущем подключить backend с более богатой семантикой (move/inline/inspections/debugger), не зависеть от него для базового workflow |

## 3. Совместимость с Serena

Цель SYS-08: **A** — функциональная эквивалентность поддерживаемого semantic workflow; **B** — classic MCP names/inputs; **C** — drop-in schemas, responses, errors и effects конкретной версии Serena. MVP — A для включённого набора операций; B/C опционально после MVP, если есть запрос миграции. Не копировать код Serena.

Classic tool mapping, REPL-анализ и conformance criteria — [Serena audit](scia-audit-serena.md). Будущий adapter использует тот же core, проверяет pin/schema/response fixtures, не заявляет неподдерживаемые tools, не обходит trust/preview. Немедленная запись Serena несовместима с native preview→apply без отдельного opt-in решения. Python REPL (`scia mcp --repl`, решение владельца 28.12.2026) — свой: те же команды функциями одного инструмента, без совместимости с `s.*` Serena.

## 4. Высокоуровневый API

Команды ниже — целевой интерфейс SCIA, а не существующий CLI lspctl. Документировать сгенерированный `help` и JSON Schema; не копировать флаги lspctl вслепую. Публичный контракт версионируется и сохраняет обратную совместимость в рамках major version.

### 4.1. Общие параметры

- `--workspace PATH`, `--server NAME`, `--timeout DURATION`.
- `--format json|compact` (JSON по умолчанию для машинных клиентов).
- `--limit N`, `--max-output-bytes N`, `--fields ...` там, где операция поддерживает проекцию.
- `--file PATH`, `--scope PATH`, `--kind KIND`, сериализуемый source locator (`--locator JSON`) или `--expected-digest SHA256` + scoped selector для range edits; без opaque ID registry. Для occurrence navigation — явный `--position LINE:CHAR` или однозначный `--anchor TEXT` в заданном файле; точный encoding и база координат фиксируются контрактом.
- Команды записи принимают код через `--stdin` или `--from-file PATH`; взаимоисключающие параметры.

`stdout`: ровно один результат; при `--format json` — один JSON-объект. `stderr`: только технические сообщения, желательно краткие. Не смешивать отладочные логи с протокольным выводом. Exit codes: `0` успешный результат, `2` неверный input, `3` not found/ambiguous, `4` unsupported/unavailable/timeout, `5` stale/conflict/trust denied, `6` recovery required, `8` internal/protocol error. Backend ошибки при этом сохранять в `error.backend`.

### 4.2. Навигация и чтение

| Команда | Семантика | Предполагаемая опора (проверяется в §7) |
|---|---|---|
| `scia find PATTERN [--file FILE] [--kind KIND]` | Символы по имени/пути, кандидаты с диапазонами и locator | workspace/document symbols |
| `scia outline FILE [--depth N]` | Компактное дерево (без тел по умолчанию) | document symbols |
| `scia read SYMBOL [--body] [--signature] [--docs]` | Полное определение или указанные части, если достоверно доступны | document symbols + filesystem snapshot + hover при необходимости |
| `scia refs SYMBOL [--group-by symbol] [--include-source] [--count]` | Locations по умолчанию, в compact со строкой; опционально enclosing symbols; `--count` — сколько использований в каждом файле | references; document symbols только по запросу |
| `scia inspect SYMBOL [--source] [--refs N] [--count] [--diagnostics]` | Single resolve, составной read-only context | те же queries и verified snapshot |
| `scia definition SYMBOL` | Определение символа | definition |
| `scia declaration SYMBOL` | Объявление, если отличается от определения | declaration |
| `scia type-definition SYMBOL` | Определение типа | typeDefinition |
| `scia hover SYMBOL` | Сведения о типе, сигнатуре, документации | hover |
| `scia implementations SYMBOL` | Реализации методов/интерфейсов | implementation при поддержке |
| `scia callers SYMBOL [--depth N]` | Входящие вызовы, bounded traversal | call hierarchy при поддержке |
| `scia callees SYMBOL [--depth N]` | Исходящие вызовы, bounded traversal | call hierarchy при поддержке |
| `scia types SYMBOL [--direction super\|sub\|both]` | Иерархия типов | type hierarchy при поддержке |
| `scia impact SYMBOL [--depth N]` | Ограниченный анализ затронутых символов/файлов, явная неполнота | references + hierarchy |
| `scia diagnostics [--file FILE] [--symbol SYMBOL] [--all]` | Диагностика запрошенного файла/символа; workspace только с --all при поддержке; без target запросить scope | diagnostics + document symbols |
| `scia diagnostics delta --baseline ID` | Новые, исчезнувшие и неизменившиеся diagnostics | Сравнение двух идентифицированных снимков |
| `scia actions SYMBOL [--kind KIND]` | Список доступных code actions и статус возможности выполнения | codeAction |
| `scia actions resolve ID` | Детали доступного исправления | codeAction/resolve, если поддерживается |

LSP results могут быть неполными: локальные символы, макросы, внешние зависимости, межъязыковые связи и виртуальные документы зависят от сервера. Не утверждать, что `refs` — полный call graph. Граф строится максимум на заданную глубину и число вершин; выводить cycles, truncation и unsupported capability. Не использовать текстовый grep как тихую замену семантического анализа; если добавляется fallback, он должен явно маркироваться `precision: textual` и запрещён для автоматического изменения.

Пример рабочего процесса:

```bash
scia find UserService --kind struct
scia outline src/user/service.rs --depth 2
scia read UserService/create --file src/user/service.rs
scia refs UserService/create --group-by symbol --limit 20
```

### 4.3. Формат ответа

```json
{
  "schemaVersion": 1,
  "ok": true,
  "command": "find",
  "workspace": "/project-worktree",
  "result": {
    "items": [
      {
        "path": "UserService/create",
        "kind": "method",
        "file": "src/user/service.rs",
        "startLine": 40,
        "endLine": 72,
        "signature": "fn create(&self, request: CreateUser) -> Result<User>"
      }
    ]
  },
  "meta": {
    "server": "rust",
    "truncated": false,
    "completeness": "unknown",
    "warnings": []
  }
}
```

В JSON структурированные позиции должны иметь документированную базу и encoding. Например, `range` — zero-based LSP с явным `positionEncoding`, `startLine`/`endLine` — one-based отображение. Не смешивать их. Пример сокращён для читаемости; реальный кандидат содержит сериализуемый locator с revision и ranges (§10.2), если доступны. Не фактический ответ существующего бинарника. `completeness` означает полноту в рамках запроса/доступной информации, не абсолютную полноту программы. При ограничении результата возвращать `truncated: true` и причина; `nextCursor` добавлять только при наличии стабильного механизма продолжения с проверкой версии. Не обрезать JSON посреди объекта.

Компактный режим:

```text
UserService/create — 4 usages (LSP scope; optional grouped context)
  src/api/users.rs:48    create_user_handler
  src/jobs/import.rs:102 import_users
  tests/users.rs:25     test_create_user
  tests/users.rs:43     test_duplicate_user
```

Structure/output budget: не дублировать URI, абсолютный путь, boilerplate протокола и исходный текст, если агент не запросил их. Отдельные предупреждения и признаки неполноты сохранять даже в compact mode. Для потенциальных мутаций не выдавать частичный результат за валидный план.

### 4.4. Редактирование

| Команда | Действие |
|---|---|
| `scia rename SYMBOL NEW_NAME` | Semantic rename; prepareRename при поддержке выполняется внутри, затем verified preview |
| `scia replace SYMBOL --stdin [--locator LOCATOR]` | Замена полного определения символа |
| `scia insert SYMBOL --before --stdin [--locator LOCATOR]` | Вставка перед определением |
| `scia insert SYMBOL --after --stdin [--locator LOCATOR]` | Вставка после определения |
| `scia delete SYMBOL --safe` | Проверка ссылок и предложение удаления |
| `scia edit action ID` | Preview изменений из code action |
| `scia format FILE [--range RANGE]` | Preview отдельной операции форматирования |
| `scia edit plan --stdin` | Проверяемый составной план из совместимых изменений одного снимка |
| `scia action execute ID` | Явное выполнение разрешённой команды LSP с поддерживаемыми эффектами |
| `scia preview show ID` | Просмотр diff и предварительных условий |
| `scia preview discard ID` | Отмена preview |
| `scia apply ID` | Повторная проверка и применение точного preview |
| `scia receipt show ID` | Результат применения |
| `scia recovery status` | Статус восстановления в backend |

Все нативные команды mutation по умолчанию формируют preview. Никаких скрытых записей, форматирования или автоматического apply. Применяется только однозначный ID, не свободный patch или новый результат запроса. Возможный режим немедленного применения для Serena — отдельно настраиваемый compatibility profile (§3), с теми же обязательными проверками. Команды с непроверяемыми side effects не выполняются.

```bash
scia rename UserService/create register --file src/user/service.rs
# result содержит previewId; далее агент изучает diff
scia preview show PREVIEW_ID
scia apply PREVIEW_ID
cargo check --workspace
```

Для `replace`, `insert`, `delete` SCIA формирует стандартный `WorkspaceEdit` (включая соответствующие версии/encoding, когда поддерживаются). Передаёт его в типизированный API встроенного lspctl planner (§11). Range edits (replace/insert) используют один конструктор TextEdit; LSP semantic edits (rename/actions) используют тот же planner и guards. Отдельных write pipelines нет. Не пишет исходники сама. Существующий lspctl `rename` может возвращать preview непосредственно.

Вставка должна учитывать границы определения, LF/CRLF и конец файла. Не реализовывать автоформатирование, которое меняет соседний код. Форматирование — отдельная explicit LSP operation с preview, либо действие агента вне SCIA. Понятие `replace body only` не обещать без достоверной границы тела; `replace` означает целое определение, включая предоставленный диапазон. Не изменять документацию/атрибуты вне диапазона без явной операции.

### 4.5. Дополнительный целевой API

Эти команды описывают желаемые возможности из §2; решение о включении в реализацию принимается в §7. Совместимый MCP facade может реализовать часть команд независимо от того, выставляется ли эта часть в native CLI.

| Группа команд | Семантика |
|---|---|
| `scia list-dir PATH`, `scia find-file PATTERN`, `scia read-file PATH`, `scia search PATTERN` | Bounded чтение и текстовый поиск, с явными ignore rules |
| `scia edit file PATH --stdin`, `scia edit files --stdin` | Одиночный/групповой patch, preview и apply; regex/lines по заявленному контракту |
| `scia workspace status`, `scia workspace select PATH`, `scia workspace remove PATH` | Идентификация, явный выбор worktree, снятие регистрации без удаления файлов |
| `scia project list`, `scia project query NAME --stdin` | Read-only доступ к явно разрешённым workspace |
| `scia setup`, `scia doctor` | Готовность одной командой; health и следующий шаг для каждой проблемы |
| `scia notes list/read/write/edit/rename/delete`, `scia notes import PATH` | Opt-in совместимость заметок/памяти, без обязательной БД |
| `scia backend session …` (делегирование, если нужна CLI-совместимость) | Наблюдаемость и lifecycle существующих LSP sessions |
| `scia doctor`, `scia version`, `scia help/schema`, `scia skill` | Discovery из capabilities lspctl, schema on demand из реальных типов; без отдельного capability registry |
| `scia inspect SYMBOL`; позднее `scia batch --stdin`, `scia mcp --stdio --profile PROFILE` | Композиция запросов и совместимые transport profiles |

Shell-команды, управление тестами/сборкой, dashboard и расширенные IDE-действия описаны в каталоге, но интерфейс может быть предоставлен самим агентским harness или отдельным backend. Не вводить обязательный shell execution API ради совпадения списка инструментов.

## 5. Композиция: inspect вместо универсального batch в MVP

```bash
scia inspect UserService/create --file src/user/service.rs --source --refs 20 --diagnostics
```

Один resolve, повторное использование verified snapshot и выбранного locator; по запросу добавить definition, references и diagnostics. Default refs — locations, группировка enclosure/snippets опциональна. Единый bounded result с отдельными статусами unavailable/partial/stale для частей; неизвестная полнота не превращается в «нет ссылок». Никаких скрытых мутаций.

Typed DAG, промежуточные outputs, map/filter/projection из SYS-01 остаются P2 backlog: реализовать только по результатам реального agent workflow, если специализированных операций недостаточно. Не создавать язык исполнения или второй scheduler.

## 6. Интеграция и конфигурация

### 6.1. Установка

Целевой интерфейс:

```bash
cargo install scia --locked && scia setup
```

Решение владельца от 2026-12-26: пользователь ставит scia одной командой и сразу получает все преимущества, во всех своих
проектах. Поэтому `scia setup` не задаёт вопросов: ставит language servers, пишет конфигурацию backend и подключает MCP в
найденных агентах их собственной командой. Цена и границы:

| Решение | Почему |
|---|---|
| серверы TypeScript и Svelte ставятся в каталог scia из lock-файла, по которому идут тесты, и предпочитаются найденным в `PATH` | вместе с плагином Svelte это проверенный набор; без плагина использования в компонентах пропадают из ответов. Цена — 60 МБ и npm |
| rust-analyzer — компонент rustup, вместе с `rust-src` | он соответствует toolchain пользователя. Путь ведёт в этот toolchain: после смены toolchain `setup` надо повторить |
| заменяется только файл, который начинается со строки `setup`; прежний текст остаётся рядом, в `config.toml.old`, а если там уже другой — в `config.toml.old.2` и дальше | повторный запуск доставляет то, чего не хватило в первый раз; своя конфигурация пользователя не меняется |
| чего поставить не удалось, названо в ответе, остальное работает | без npm или его registry Rust не должен страдать |
| сервер, который работал, остаётся, даже если его установщика сейчас нет или новую версию не скачать; об этом говорит `server_not_updated` | `npm ci` начинает с удаления, поэтому новый набор ставится рядом и заменяет старый только целиком. Цена — вдвое больше места на время установки |
| TypeScript из набора scia — только когда ни в корне workspace, ни выше нет своего | типы и ошибки должны совпадать со сборкой проекта: чужая версия находит ошибки, которых нет. Цена — версии, на которых тесты не идут постоянно, и запуск `typescript` из `node_modules` проекта без вопроса о trust, как уже запускаются его `build.rs` и `svelte.config.js` |
| команды запускаются в `/` | во временном каталоге любой пользователь машины может подложить `rust-toolchain.toml` или `.lspctl.toml` |
| без единого сервера агент не подключается | иначе он получит инструменты, которые не могут ответить |
| trust проекта не выдаётся | это решает только пользователь |
| `scia setup --remove` убирает только своё: чужая или изменённая конфигурация и изменённая подсказка остаются или копируются рядом и названы в ответе | попробовать scia можно без риска. Остаются и rust-analyzer, которым может пользоваться редактор, и receipts правок: по ним восстанавливают прерванную запись |
| запись в `opencode.json` убирает сама scia, и только если остальное содержимое файла после этого то же; иначе называет файл и завершается ошибкой | у OpenCode нет команды удаления, а запись о несуществующей программе мешала бы пользователю. Цена — единственное место, где scia меняет настройки клиента; файл с комментариями остаётся пользователю |

Release — один `scia` на платформу, без внешнего lspctl, распаковки helper или скачивания backend. Ставится `cargo install scia --locked`; форк на crates.io — отдельный крейт `scia-lspctl`. `version` показывает SCIA, публичный schema version и встроенный fork revision. `doctor` проверяет workspace, LSP executables, trust, routing, capability/session health; не запускает неизвестные executables. Прогрев явный; конфигурация проекта не создаётся.

### 6.2. Конфигурация

MVP использует существующую конфигурацию lspctl для server routing/trust, SCIA CLI flags и встроенные defaults. Не создавать `.scia.toml` или собственный config registry. Executable path/trust только из конфигурации backend, которую пишет пользователь или `scia setup`; никакого auto-trust. Не предполагать непроверенные config paths, использовать существующее library discovery. При доказанной необходимости собственные настройки SCIA — отдельная P1 задача, не дублировать routing.

### 6.3. Skills для Claude Code, OpenCode, Pi

- Поставлять короткий `SKILL.md` и подробные инструкции по query/mutation отдельно. Описать, когда семантика полезнее `rg`/read, и когда LSP не может ответить. Примеры должны соответствовать реальному контракту установленной версии.
- `scia skill install --target claude|opencode|agents|pi` — установка в поддерживаемые конкретным клиентом каталоги. Для Claude Code `.claude/skills/scia`; для совместимого OpenCode возможен общий `.claude/skills/scia`. Не считать `.agent/skills` и `.agents/skills` взаимозаменяемыми. Для каждого target проверить официальную документацию и тестировать discovery актуальной версии клиента перед релизом.
- Поддержать project installation и опциональный user installation. Не перезаписывать пользовательские изменения в skill без `--force` или явного подтверждения; manifest/version для обновления.
- В AGENTS.md / CLAUDE.md добавить минимальное правило: использовать SCIA для семантических навигации и рефакторинга, проверять preview, не обходить ошибки stale/ambiguous, работать в текущем worktree, запускать project checks после изменений. Не запрещать обычный grep или файловые правки, если это эффективнее и не нарушает ограничения.

### 6.4. T3 Code

SCIA не требует модификации T3 Code. Каждый provider запускает SCIA в том окружении, где фактически выполняет shell-команды. Установить только SCIA и необходимые language servers на worker hosts; общий mise/devkit обеспечивает идентичные версии инструментов.

Workflow:

1. T3 Code создаёт/выбирает git worktree.
2. Существующий bootstrap устанавливает зависимости проекта и проверяет бинарники.
3. При необходимости explicit warmup LSP, только для нужных серверов/активного worktree.
4. Agent выполняет `scia find/read/refs` и обычные read/edit инструменты.
5. Для refactor — preview, review, apply; для сложной мутации — последующие проверки/тесты.
6. Reviewer использует SCIA на той же рабочей копии или своём явно выбранном снимке, проверяет Git diff и результаты тестов.
7. Commit/merge осуществляются существующим workflow T3 Code. LSP sessions закрываются по idle policy либо явной команде.

Не запускать заранее все LSP во всех создаваемых worktrees: wasted memory и холодная индексация. Не строить центральный LSP broker между хостами; языковой сервер должен находиться рядом с рабочей копией. SCIA не реализует глобальный лимит LLM-провайдеров — это задача оркестратора/proxy.

### 6.5. MCP: желаемые профили интеграции

`scia mcp --stdio --profile native` и `scia mcp --stdio --profile serena-classic` — целевые opt-in профили. Глубина реализации и версия совместимости определяются в §7, а не предполагаются автоматически. Использовать тот же semantic core, schemas и budgets. MCP запускается клиентом по требованию и обращается к тем же Owner lspctl; без собственного HTTP, второго индекса и отдельных мутационных механизмов. Поддерживаемые MCP protocol versions и handshake тестировать; не реализовывать самодельный неполный протокол ради отсутствия dependency. Если нужен SDK, он допускается только за feature flag с документированной стоимостью и проверкой лицензии. Нативный MCP не предоставляет arbitrary shell execution. Serena-совместимый профиль не должен обходить разрешения агента и sandbox; инструмент shell по умолчанию отсутствует с явным статусом delegated (§7).

# Часть II. Архитектура и технический план

## 7. Приоритеты и архитектурные решения

### 7.1. Что следует реализовать и что оставить за пределами ядра

В этой части приоритеты определяются после рассмотрения всех требований §2–3. Каждая группа получает disposition. **P0** — ядро функциональной замены Serena; **P1** — полноценная работа в целевом workflow и улучшение производительности; **P2** — опциональный compatibility/advanced profile; **D** — делегировать уже существующему инструменту; **X** — не реализовывать без нового обоснования. Отсутствие capability backend означает ограниченный статус, а не фальшивую реализацию.

| Требования | Решение | Обоснование и путь реализации |
|---|---|---|
| SYM-01…05, 08 | P0 | Базовая ценность. Надстроить resolution/outline/read/ref grouping над workspace/document symbols, definition/references и filesystem snapshot. Declaration/occurrence resolution зависит от точного LSP capability |
| SYM-06, 07 | P0, capability-limited | Hover уже существует, реализация/type definition — проверить raw и capability profile. Если метод недоступен, реализовать узкое изменение в форке lspctl |
| SYM-09…11 | P1, capability-limited | Bounded graph поверх фактических LSP relations. Нет оснований строить второй полный индекс. Различать references, calls, types и оценку воздействия |
| SYM-12 | P1 readonly | Разрешать внешние source URI только явно. Virtual docs — при наличии backend API, без выдуманной filesystem mapping |
| SYM-13, SYS-10 | P1; Rust P0 | Rust-first, затем TS/Svelte. Serena имеет server-specific adaptations; generic LSP не обеспечивает эквивалентность автоматически. Проверять multi-language fixtures |
| DIA-01, 02 | P0 | Использовать push/pull diagnostics и document ranges. Учесть stale, отсутствующий diagnostic provider и latency |
| DIA-03, 04 | P1 | Сравнение диагностики и список/resolve actions; проверяемые server-generated edits. Не запускать actions с side effects без авторизации |
| EDIT-01…03, SAFE-01…04 | P0 с safety gate §11 | Один lspctl planner, verified target-set/digests, backend-owned preview/receipt/recovery. Сначала replace/insert, затем rename на подтверждённых многофайловых fixtures |
| EDIT-04 | P1 после MVP | Safe-delete — отдельный scoped guard; отсутствие references не доказывает безопасность удаления |
| EDIT-05, 08 | P1, capability-limited | Форматирование и ограниченные LSP commands через существующие preview/trust. Не проксировать произвольные callbacks |
| EDIT-06 | P1/P2 | Композиция на неизменном снимке, одна WorkspaceEdit и preview. Нельзя объединить несколько произвольных server commands в одну обещанную транзакцию |
| EDIT-07, IDE-01 | P2, capability-limited; универсальный debugger X | Реализовать только поддерживаемые конкретным backend refactors. Не разрабатывать compiler/parser/IDE ради полного JetBrains parity |
| FS-01…03 | D по умолчанию, P2 compat | `rg`, std и agent file tools уже работают. При востребованном compatibility adapter реализовать ограниченные read-only операции; не делать собственный поиск по индексам |
| FS-04, 05 | D по умолчанию, P2 compat | Обычный edit остаётся у агента. Если для drop-in нужен file edit, передавать через те же проверяемые preconditions/preview, не заводить второй writer. Regex dialect и newline semantics требуют тестов |
| WF-01 | P1 | Явный workspace и status; в MCP activation ограничить allowlist per session. CLI stateless, не вводить глобальный mutable active project |
| WF-02 | P2 | Только read-only и explicit registered roots, без доступа к остальным проектам на хосте |
| WF-03, 06 | P1 | Discovery, `doctor + skill`, instructions и шаблон отчёта. Анализ architecture/build conventions делает сам агент; SCIA не вызывает LLM |
| WF-04 | D; P2 compatibility notes | AGENTS.md/docs/architecture уже покрывают основной workflow, memory backend не должен стать обязательным. Opt-in filesystem-only Markdown bridge и migration по фактической потребности |
| WF-05 | D | Shell уже предоставляется harness. Совместимость с `execute_shell_command` не должна превращать SCIA в дополнительный способ обхода sandbox/approvals |
| WF-07, SYS-05 | P1, делегировано | Использовать штатные lifecycle/counters встроенного backend; doctor в SCIA. Не создавать отдельный реестр, dashboard или scheduler |
| SYS-01…04 | inspect, limits и freshness P0; остальное P1/P2 | Простой составной контекст, временный snapshot cache; DAG P2. Один Owner сериализует запросы, не дублировать LSP |
| SYS-06, 07, 09, 11 | P1 (базовый backend/contract P0) | Публичный core, skills и devkit. Никаких внешних сервисов, обязательной сети, telemetry и extra runtimes |
| SYS-08 | P2 после MVP | CLI + skills сначала. MCP classic adapter только при доказанной необходимости, общий core |

**Границы обязательной реализации после анализа:** без собственного LSP/компилятора/полного AST индекса, embeddings, vector DB, remote HTTP daemon, agent runtime, dashboard или обязательного Python/MCP. Это не абсолютный запрет на небольшую зависимость, которая устраняет существенную техническую проблему. Новые зависимости и изменение backend — по ADR, после замера либо обнаруженного correctness blocker.

### 7.2. Риски и приоритеты

Для F00/F03 проверить реальную library extraction и snapshot/preview доказательства. Главные риски: incomplete LSP results, stale workspace-wide semantics, unknown rename targets, old running Owner, worktree isolation и LSP memory/queue при нескольких агентах. Отклонять неподтверждённые операции; измерять end-to-end, не строить второй индекс/scheduler. Подробные evidence/gaps — [lspctl audit](scia-audit-lspctl.md). Уровни B/C и advanced IDE не блокируют MVP ([Serena audit](scia-audit-serena.md)).

### 7.3. Выбор способа реализации

| Вариант | Решение |
|---|---|
| Rust library собственного форка lspctl (статическая линковка Rust-кода) | **Утверждено для MVP.** Один release binary scia, typed calls вместо subprocess/CLI JSON |
| Сторонний lspctl из PATH или embedded executable с распаковкой | Не использовать: version skew, второй executable, лишний I/O |
| Private Owner IPC, собственный LSP client | Не использовать: разрушает границы lifecycle/trust |

Аудит 0.1.0 выявил binary-only crate. F00 выделяет минимальный `lib.rs`/typed entrypoints из имеющихся модулей, не переписывает transport/planner и не обещает готовый API до проверки checkout. Оригинальный CLI lspctl остаётся рабочим thin frontend для самостоятельных пользователей.

### 7.4. Стратегия развития форка

Два репозитория, минимальный diff, исходные лицензии/attribution. Pinned upstream commit + fork commit в Cargo.lock; release metadata включает ревизию, протокол Owner и toolchain. Собственный fork package name при публикации, не занимать чужое имя. Сначала разделить CLI parsing/rendering и reusable core; сохранение standalone CLI проверить тестами.

Форк владеет lifecycle, IPC, sync, trust, capabilities, snapshot evidence, preview guard metadata и recovery. SCIA владеет semantic ops и formatter. Новые low-level capabilities — только после отрицательного probe или correctness gap; без переносов high-level API в fork. Owner protocol/version mismatch должен явно отказывать или требовать штатного stop/restart; не останавливать чужой активный Owner автоматически. Регулярно интегрировать upstream с regression suite. API форка внутренний для двух репозиториев, не универсальная plugin platform.

### 7.5. Решение по Leta

[andreasjansson/leta](https://github.com/andreasjansson/leta) уже решает часть высокоуровневых задач SCIA. Переиспользовать проверенные алгоритмы обработки символов, навигации и компактного вывода в существующих модулях SCIA ([карта алгоритмов](scia-audit-leta.md)). Не форкать весь Leta, не подключать его CLI/daemon/crates как обязательный backend и не переносить его mutation engine. Это уменьшает объём реализации поверх lspctl, но не меняет каталог, границы ответственности, приоритеты, public API или критерии безопасности. Выборочное портирование — способ реализации, а не дополнительная фича.

## 8. Архитектурные принципы

- Один бинарник scia, один Rust package SCIA, link к pinned fork library. Без внешнего lspctl в PATH.
- Один источник состояния backend: существующие Owner, document sync, planner, preview/receipt/recovery. SCIA stateless между вызовами, кроме опционального config/skill; никаких sidecar, daemon, БД или второго индекса.
- CLI-first, Rust-first; JSON только наружу и существующие внутренние протоколы backend, не на границе Rust library. Capability-aware, bounded, fail closed. Никакого новых runtime/scanner/scheduler без доказанного blocker.
- Leta — кандидаты алгоритмов ([audit](scia-audit-leta.md)), не обязательная архитектура. Переиспользовать минимальное; регрессионные тесты и attribution при копировании.

## 9. Системная архитектура

```mermaid
flowchart TD
  A[Agent / skill] --> S[scia CLI: semantic operations]
  subgraph Binary[Один бинарник scia]
    S --> L[Typed lspctl library]
  end
  L --> O[Owner: тот же scia в скрытом режиме]
  O --> LS[Language server]
  O --> W[Workspace / preview state]
```

### 9.1. Границы ответственности

| SCIA | lspctl fork |
|---|---|
| Resolve, outline, read, refs/inspect, SourceLocator + fresh SessionEvidence, semantic guards, WorkspaceEdit composition, compact/JSON output, doctor/skills | LSP transport/routing, session lifecycle, sync/encoding evidence, capability checks, trust, planner, before manifest, atomic persistence preview metadata, exact apply, receipt/recovery, owner logs |

SCIA не пишет source files и не хранит mutation state отдельно. Один файл дистрибуции не означает один runtime process: краткоживущий CLI, существующий warm Owner и language server.

### 9.2. Минимальный Rust contract

В форке открыть узкие типизированные entrypoints к существующим query, workspace/capability/session, preview/apply/recovery. CLI lspctl и SCIA используют один core; конкретные names/shapes определяет F00 по исходникам, без навязывания нового public trait или отдельного core crate. В SCIA один конкретный backend module, без universal Backend trait, DI framework или отдельного scia-core crate. Fake seam только там, где необходим для тестов. Переиспользовать typed models/capability flags форка; добавлять лишь отсутствующие semantic fields. Передавать structs/enums/errors/limits, не сериализовать CLI JSON для внутреннего вызова. Существующая JSON/IPC сериализация внутри Owner и LSP остаётся.

Owner launcher получает executable/argv от frontend (например, `current_exe()` + скрытая `scia __owner`); оригинальный CLI использует свой entrypoint. Self-spawn только из проверенного текущего executable, не из project config. Не рекурсивно запускать обычный CLI. Сохранить protocol/authentication, workspace/server/config/account isolation, idle policy, bounded queue, timeout, cancellation; отличать неизвестный outcome write от отказа. F00 проверяет независимый standalone lspctl и scia без бинарника lspctl на PATH.

### 9.3. Структура репозитория (ориентир, не обязательные слои)

```text
scia/
  Cargo.toml, Cargo.lock
  src/main.rs  # lib.rs только если нужно для тестов или реального consumer
  src/backend.rs
  src/symbols.rs
  src/navigation.rs
  src/edit.rs
  src/output.rs
  tests/
  assets/skills/
```

Выделять подмодули только по мере роста. Fork dependency pinned git revision, никаких dynamic plugins или собственного внутреннего RPC. Public CLI envelope (§4.3) стабилен; schema/help из реальных types/CLI declaration, on-demand, без ручного параллельного каталога или новой schema framework ради формальности.

## 10. Модель workspace и символов

### 10.1. Workspace

Каждый запрос имеет строго определённый root:

1. Явный `--workspace PATH`.
2. Иначе root текущего Git worktree или обнаруженная граница проекта.
3. Если root неоднозначен — ошибка с предложением указать `--workspace`.

Не использовать путь общей директории `.git` в качестве root для worktree. Не смешивать сессии разных worktrees, хостов, пользователей, языковых серверов или эффективных конфигураций. В монорепозитории определить соответствующий server по выбранному документу, языку или конфигурации, позволяя явно указать `--server`. Глобальный поиск по нескольким серверам ограничивать и помечать результаты источником.

Каноникализация, containment и действующие trust-ограничения обязательны. Чтение кода внешней зависимости допускается только в явно разрешённом режиме; редактирование за пределами workspace запрещено. Не подменять рабочую копию исходным checkout или git object.

### 10.2. Symbols: locator и session evidence

Переиспользовать типы lspctl/LSP для kind, positions, ranges, capabilities и errors, расширять только semantic fields (qualified name/path, ancestor chain, precision). Не создавать параллельную универсальную LSP-модель.

**SourceLocator** (ранее SymbolLocator): canonical workspace scope + relative file/URI + half-open UTF-8 byte range определения + SHA-256 исходных bytes. Qualified selector/name и selection range — только если нужны для однозначного повторного resolve. Locator не является authorization token или долговечным symbol ID. Location-only ≠ definition; без достоверного диапазона не выдавать исполнимый edit.

**SessionEvidence** — результат свежего query/sync: backend identity/generation, negotiated encoding, digest и range. Внутренние source ranges — raw-byte offsets; negotiated LSP coordinates конвертировать на границе backend. Не хранить session generation в SourceLocator: при restart и неизменившихся bytes можно заново подтвердить target в новой сессии, без угадывания. Если locator digest/range не совпадает, stale error; не auto-retarget. Fresh resolve обязателен для semantic mutation даже при совпадающем digest.

### 10.3. Разрешение символа

1. Выбрать область: файл / подкаталог / workspace и соответствующие серверы.
2. Запросить `document-symbols` или `workspace-symbols`; применять ранние ограничения, не сканировать все файлы автоматически.
3. Уточнить кандидатов по документам, группировать по файлу и не запрашивать один файл повторно в рамках операции.
4. Разрешить путь/вид/сигнатуру, ранжировать точное совпадение выше префикса, затем подстроки. Детерминированная сортировка с tie-breaker по относительному пути и диапазону.
5. При нескольких кандидатах для операции, требующей один символ, вернуть `ambiguous_symbol` и компактный список локаторов. Никакого выбора первого совпадения или предпочтительного kind. Исключение только для чтения в Rust: из `Type/method` собственного impl и impl трейтов берётся собственный, как при вызове, остальные названы в предупреждении `trait_methods_left_out`; правки отказывают. Использовать идеи `resolve.rs` Leta (минимальный селектор, проверка уникальности) с повторной проверкой полного scoped result; [Leta audit](scia-audit-leta.md). Неполная выдача не доказывает глобальную уникальность; для write уточнить scoped target и проверяемый диапазон.
6. Для чтения/редактирования проверить снимок, конвертировать диапазоны согласно согласованной position encoding и убедиться, что они валидны.

Поддержать UTF-8/UTF-16, Unicode scalar coordinates существующего CLI lspctl, LF/CRLF, BOM (если поддерживается backend), конец файла, emoji и пустые диапазоны. Все конвертации централизовать. При невозможности без потерь определить позицию — отказ.

## 11. Critical safety gate: связь снимка и preview

Все write ops — только через backend:

1. SCIA проверяет переданный SourceLocator (workspace/file/range/digest), если он есть; replace/insert с locator или expected digest + scoped selector отказывают, если текст изменился. Одного имени тоже достаточно: правится определение в текущем виде, и preview показывает, что уйдёт (locator, который агент собирал скриптом, стоил шагов и ошибок). Затем свежий scoped resolve + SessionEvidence, проверка bytes и ranges; ошибка при несовпадении. Restart сам по себе не инвалидирует locator, а созданный preview сохраняет строгую session/generation linkage.
2. Range edits: одна функция TextEdit для replace/insert. Semantic edits: prepareRename при поддержке внутри rename, затем настоящий LSP WorkspaceEdit. Общий путь — expected paths/existence/raw digests + WorkspaceEdit. Для rename заранее синхронизировать известный набор targets, проверить actual LSP edit; неизвестный target, отсутствие pre-query evidence или mismatch → отказ. Не выдавать after-the-fact hashes за исходный snapshot.
3. Typed planner проверяет expected target set и digest/existence против точного before manifest, связывает guard metadata с preview до выдачи ID. В форке переиспользовать существующий verified record или минимально расширить его (F03); SCIA не сохраняет sidecar/journal. При несовпадении discard, без исполнимого preview. Не принимать произвольный foreign ID в guarded SCIA path.
4. `apply ID` проверяет ту же запись, workspace/session/generation, expiry, trust и preconditions; применяет именно сохранённый план, возвращает receipt или observable recovery. При неизвестном delivery/outcome не повторять write автоматически.
5. Digest доказывает проверенные bytes, не всю semantic model. Не обещать global atomicity, отсутствие гонок с внешним writer или целостность чужого worktree. Тестировать внешние правки, restart, Unicode, symlinks и crash.

Safe-delete (EDIT-04) после MVP: сначала read-only usage report, затем только ограниченный доказуемый private/local scope, unknown/public/external/partial → отказ; повторный semantic guard перед apply. Отсутствие LSP usages не является доказательством whole-program correctness.

## 12. Производительность и управление ресурсами

### 12.1. Оптимизировать реальный workflow

Метрики: tool calls и tokens, wall/queue latency, число Owner/LSP, суммарные CPU/RSS и correctness. Статическая линковка убирает subprocess и intermediate CLI JSON, но не Owner IPC, sync или indexing. Не обещать измеренный speedup до benchmark.

### 12.2. Cache и fan-out

В одной команде/inspect использовать lazy map verified snapshots и line indexes по canonical URI/digest/session; нормализованные деревья только для проверенного snapshot. Без persistent semantic cache, generic LRU и дублирования DocumentStore. После чужих изменений или generation mismatch — refresh либо отказ.

Default refs — locations; context/snippets/enclosing grouping по запросу, после deterministic limit. Не более одного document-symbols и snapshot на выбранный уникальный файл; ограничить grouping (начальный cap 20 файлов) и deadline, явно вернуть ungrouped/partial остаток. `inspect` resolve один раз, не создавать общий DAG.

### 12.3. Limits и lifecycle

Начальные бюджеты: compact 16 KiB, JSON 1 MiB, max 20 grouped files, timeout всей команды 110 с (было 30: в проекте на 590 тыс. строк первый ответ идёт около 40; настраиваемые, подтверждаются baseline). Ограничивать также upstream payload/IPC, чтение файлов и result items; при переполнении structured error или честная truncation. `--timings`: backend calls, queue/time, output bytes, file count; без telemetry.

Один Owner по workspace/server/effective config, serial requests; параллельность только независимых Owners, существующие lifecycle/idle policies. Проверить 1/4/8 agents и разные worktrees; не запускать LSP заранее, не создавать собственный пул/daemon. При реальном узком месте — минимальный fork patch с измерениями.

## 13. Зависимости и упаковка

На этапе MVP использовать Rust std для filesystem, threads, временных snapshots и времени. Предпочитать необходимые, зрелые библиотеки:

| Dependency | Для чего | Правило |
|---|---|---|
| `clap` | CLI parsing | Обязательная, использовать минимальные features |
| `serde`, `serde_json` | Публичный CLI JSON, serialization types | Обязательные |
| `sha2` | Digest снимка, guard и preview linkage | Обязательная для записи/locator |
| `toml` | Собственная конфигурация SCIA | Не добавлять для MVP; reuse backend config |
| `tokio` | Runtime backend, если уже нужен форку | Не добавлять второй runtime; новые features только по измеренной необходимости |
| `tempfile` | Тестовые workspace | Dev-only |

Не вводить второй LSP SDK: использовать типы и transport форка. Не писать URI decoder, Unicode range conversion или платформенную security-логику с потерями ради zero dependencies: при наличии рискованного самописного кода небольшой проверенный dependency предпочтительнее. При необходимости URI parsing рассмотреть `url`, а не изобретать собственный RFC parser. Каждая новая обязательная зависимость требует ADR с обоснованием, feature list, security/license review и оценкой размера/compile time. Использовать `Cargo.lock`, `cargo build --locked`, `cargo tree`, license audit; `cargo audit` и `cargo deny` допустимы как CI tooling, не runtime-зависимости.

Для Serena adapter отдельные feature flags; MCP SDK, regex/ignore и другие зависимости оценивать только при подтверждённой необходимости. Тестовые утилиты сравнения с Serena могут требовать Python, но это не runtime SCIA.

Никаких обязательных Node/Python runtime для SCIA. Языковые серверы устанавливаются отдельно и могут иметь собственные зависимости (например, TS/Svelte). Единый оптимизированный scia binary на платформу (без отдельного lspctl), sha256 checksum, воспроизводимые инструкции сборки, минимальные feature flags. Не пушить и не публиковать package без явного задания владельца.

## 14. Этапы разработки и Definition of Done

| Этап | Результат |
|---|---|
| M0 — F00/S00/S01 | Pin исходников, минимальная library extraction, self-spawn Owner, standalone lspctl regression и scia без внешнего lspctl; baseline и typed contract |
| M1 — Read-only alpha | find/outline/read/refs/inspect, capability-aware navigation/diagnostics, skills smoke; реальный Rust fixture и проверка usefulness |
| M2 — Scoped write | F03 proof + replace/insert, backend-owned preview/apply/receipt/recovery; race/trust tests |
| M3 — Semantic rename | Multi-file target evidence, rename с внутренним prepare, реальный Rust integration; fail closed |
| M4 — Workflow | Claude Code/OpenCode/T3 Code, doctor, bounded output, 1/4/8 agent stress |
| M5 — MVP acceptance | End-to-end сравнение с Serena, release single binary, compatibility/perf docs |
| Later | Safe-delete, typed DAG, дополнительные языки/graph/actions, MCP/Serena B/C, extensions §2 |

Подробный порядок — MVP-plan. Все 53 требования остаются в каталоге, но P1/P2 не являются gate первого релиза. Если safety capability не подтверждена, блокировать её и не объявлять MVP complete.

## 15. Performance criteria & методика проверки

### 15.1. Измеряемые критерии

Числа ниже — целевые engineering budgets для первого релиза, не результаты существующих тестов. Подтвердить на baseline; при недостижении документировать узкое место и согласовывать изменения критериев, а не подменять сценарий измерения.

| Метрика | Первичный gate | Метод |
|---|---|---|
| Warm CLI overhead для одного backend call | p95 SCIA minus direct lspctl ≤ 10 ms | Одинаковые Owner/LSP и fixture; отдельно typed core/IPC/output, одинаковый scope |
| Exact lookup | p95 ≤ 1 ms (target, не gate отдельного cache) | 10 000 нормализованных symbols, без искусственной обязательной cache subsystem |
| Core normalization/formatting | p95 ≤ 5 ms для 1000 symbol/reference records | Синтетически фиксированная выборка, полное построение ответа |
| SCIA CLI RSS (отдельно Owner и LSP) | ≤ 24 MiB для короткой команды при небольшом результате; ≤ 64 MiB в bounded inspect при стандартных лимитах | Peak RSS per process, отдельно children, зафиксировать toolchain |
| Перезапуск LSP на warm вызов | 0 при стабильном workspace/server/config | Сверить generation/pid сессии из публичных средств lspctl |
| Backend calls | outline ≤ 1, кроме обязательного cold discovery; refs: ≤ 1 refs + 1 document-symbols на нужный файл, отдельно resolution | Fake backend counters и timings |
| Лимит вывода | 100% ответов валидны в пределах установленного бюджета либо structured error; truncation явно отмечено | Output bytes, проверка публичной JSON schema |
| Снижение token cost | Не выше Serena на сопоставимых семантических сценариях с одинаковым объёмом информации; целевой выигрыш ≥ 20% против raw lspctl на цепочке find/read/refs | Фиксированный tokenizer выбранной модели, считать prompts/tools/results, не только stdout |
| End-to-end coding task | Median wall time ≤ Serena при сопоставимой успешности; целевой выигрыш ≥ 15% по мере оптимизации | Одинаковые модель, агент, commit, зависимости, warm/cold, tasks, критерии тестов |
| Неактуальная/неправильная мутация | 0 в regression/stress suite | Fault injection, SHA-256 snapshots, сравнение manifests |

SCIA должен иметь ноль обязательных фоновых процессов сверх существующих Owner/LSP; измерять суммарный RSS/CPU и p95 очереди на 1/4/8 agents. Дополнительные runtime crates — только обоснованные. Не ставить искусственную цель абсолютной производительности cold LSP indexing в миллисекундах: это свойство языка, workspace и сервера; фиксировать отдельно.

### 15.2. Набор бенчмарков

- Fake typed backend/Owner fixtures: unsupported, stale, slow/hanging call, malformed IPC, oversized results, crash. Отдельно real integration для семантики.
- Tokio либо другой достаточно большой Rust workspace: cold/warm индексация, поиск и references между crates, rename, repeated queries.
- RMPX: реальный целевой Rust workload, если checkout доступен; вне доступа — сопоставимый публичный проект и явная оговорка.
- Digit CMS / Rust + Svelte monorepo (или доступный аналог): routing, межфайловые ссылки в TS/Svelte, отдельные серверы и проверка capabilities. Не утверждать поддержку межъязыковых преобразований без проверенного сценария.
- Multi-agent: 1/4/8 клиентов в одном и разных worktrees, очередь, p95/p99, память процессов, stale/conflict и no session duplication.
- A/B/C: Serena в бесплатном LSP-mode, прямой lspctl с skill, SCIA с skill. Одинаковая версия LSP, один агент/harness, модель/effort, prompt и подготовленное состояние зависимостей. Отдельные прогоны cold/warm, не смешивать.

Сценарии end-to-end: найти перегруженный/одноимённый метод; изучить реализацию trait; найти входящие вызовы; изменить функцию и убедиться в корректности; семантически переименовать публичный метод внутри workspace; отказ при stale preview; safe-delete сценарий после MVP; исправить compile error с диагностикой по символу. Учитывать успешность тестов, количество tool calls, чтение токенов, wall time, бюджет памяти, ошибки и случаи отказа.

Сохранять machine-readable JSON/CSV и дату, commit, версии, CPU/RAM/OS, настройки LSP и модели. Минимум 30 warm iterations для микро-бенчмарка, p50/p95/p99; для агентских задач минимум 5 независимых прогонов каждого сценария с одинаковыми условиями, либо помечать статистику как предварительную. Измерять на отдельном idle host, фиксировать фоновые нагрузки; не суммировать повторно RSS общих Owner процессов при сравнении памяти.

Рекомендуемый тестовый хост: Threadripper 9960X с 256 GiB RAM. Параметры локального LLM фиксировать отдельно; конкретное GPU и модель выбирать при проведении тестов. CI smoke benchmark предупреждает о регрессиях, полноценный hardware gate запускается на фиксированном runner; не использовать чувствительные к шуму absolute timings нестабильных shared runners как жёсткий gate.

## 16. Тесты, безопасность и готовность к релизу

### 16.1. Обязательные тесты

Для каждого ID из каталога §2 вести traceability record: приоритет, поддерживаемый interface/backend, issue, acceptance scenario, test status, известные ограничения. Статус implemented допускается после прохождения конкретного acceptance test; для D/X фиксировать причину и альтернативный workflow.

| Область | Примеры |
|---|---|
| Контракт | JSON Schema, exit codes, unsupported capability, invalid arguments, incomplete/truncated output, no noisy stderr |
| Symbol resolution | same name in files, overloads, nested symbols, flat/hierarchical result, unknown range, workspace pagination, macro/trait limitations |
| Координаты | UTF-8/16, Unicode/emoji, LF/CRLF, EOF, invalid range, reversed range, missing URI |
| Freshness | До/после snapshot, atomic replace файла, изменение при разрешении символа, mismatch при preview create, stale apply, git checkout, owner restart |
| Мутации | rename, replace, insert, conflicting edits; safe-delete после MVP, preview not changing source, exact apply, replay / receipt, crash/recovery reports |
| Trust / filesystem | symlink escapes, outside workspace, untrusted project server, malicious path/newline args, secret-bearing env, denied trust, URI mismatch |
| Process lifecycle | Self-spawn без lspctl в PATH, timeout/cancel, malformed/oversized Owner IPC, version mismatch, queue limit, unknown delivery, crash/recovery |
| Multi-worktree | Изоляция файлов и идентификаторов, отсутствие cross-worktree apply, корректное discovery root |
| Serena compatibility | Pinned tools/list schemas, name paths/overloads, response/error fixtures, optional immediate-apply behavior, migration smoke test; отдельно A/B/C |
| Интеграция | rust-analyzer + реальный Rust project; TypeScript/Svelte при подтверждённой возможности, skill discovery, optional MCP contract |

Тесты опасных сценариев использовать только временные fixtures, не реальные рабочие копии пользователя. Не выполнять произвольные shell-команды, полученные из LSP, результатов запроса или project instructions. Всегда разделять обычные query и LSP commands, которые могут инициировать `workspace/applyEdit` или запускать код; разрешать последние только через explicit documented mutation workflow и trust lspctl. Проверка имён путей и диапазонов не заменяет sandbox; пользователю рекомендовать запуск агентов в существующем изолированном окружении.

### 16.2. Release gate

- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --locked`, `cargo build --release --locked` проходят.
- [ ] Contract tests соответствуют текущей JSON Schema; old named API либо совместим, либо major version bump и migration notes.
- [ ] Compatibility matrix содержит точный commit встроенного lspctl, Owner protocol/build compatibility, Rust toolchain, LSP, платформы и capabilities. Unknown — явно unsupported; fallback нельзя скрывать.
- [ ] Все обязательные операции symbol workflow работают на реальном Rust workspace, без дополнительного LSP процесса при warm вызовах.
- [ ] Mutation safety gate пройден; при отсутствии доказуемых preconditions write capability отключена и документирован blocker.
- [ ] Нет silent fallback, повреждения workspace, auto-trust и неявной загрузки зависимостей.
- [ ] Бенчмарки и raw результаты сохранены; performance targets проверены либо отклонение явно согласовано.
- [ ] Один scia release executable работает без lspctl в PATH; инструкции, CLI reference, skill и limitations соответствуют фактическому бинарнику.
- [ ] LICENSE-MIT, LICENSE-APACHE, third-party notices, dependency review, release checksums и Cargo.lock присутствуют. Для реально перенесённого Leta-кода — оригинальная MIT-лицензия, pinned provenance в `docs/reuse-leta.md`, связанные regression tests; отсутствие новых Leta runtime dependencies.
- [ ] Для каждого выпущенного compatibility profile есть версия Serena, набор проверенных операций, уровни A/B/C и перечень несовместимых behaviors. C не заявляется без differential tests и проверенной семантики мутаций.
- [ ] Publish/release только по отдельному разрешению владельца.

## 17. Исследования и источники (читать по задаче)

- [lspctl](scia-audit-lspctl.md): 53 требования, baseline A/R/U/X, proof/digest, fork gaps, source links. F00/F03 сверяют фактический checkout.
- [Leta](scia-audit-leta.md): L01–L11, source mapping, лицензии, regressions, non-reuse.
- [Serena](scia-audit-serena.md): classic tools, REPL, критерии compatibility A/B/C.

Исследования фиксируют данные на момент аудита; актуальный scope и архитектуру определяют это ТЗ и [MVP](scia-mvp-plan.md). Не читать все research docs для каждой реализации: открывать только релевантную часть.

## 18. Конечный критерий успеха

Агент в любой совместимой среде может разобраться в незнакомом Rust/workspace, найти и прочитать конкретный символ, получить структурированные зависимости, безопасно предложить изменения и применить их через проверяемый preview. Для этого не требуется Serena, обязательный MCP, собственный daemon или отдельный индексатор.

SCIA должен быть самостоятельным компактным бинарником со встроенным backend форка lspctl, с наиболее сложным низкоуровневым LSP и файловым механизмом, оставленным lspctl. Его ценность — меньше бесполезных вызовов, меньший контекст и высокая точность исполнения, а не максимальное количество команд.


Проверяемая функциональная замена Serena (уровень A) — цель основных релизов. Drop-in MCP replacement — самостоятельная опциональная цель уровня C, оцениваемая после реальной миграции и сравнения контрактов. Успех не требует переносить автоматически все инфраструктурные и Python REPL-инструменты Serena.
