# SCIA — анализ совместимости с Serena

Дата исходного исследования: 24.12.2026. Сохранены исходные доказательства и нумерация разделов; названия целевых команд в старой матрице иллюстративны. Текущий MVP использует doctor + skill, inspect вместо DAG и встроенный lifecycle; B/C проверяются после MVP. Это исторический reference, не обязательный scope. Текущие решения — [ТЗ](scia-spec.md) и [MVP](scia-mvp-plan.md).

## 3. Желаемая совместимость с Serena API

Совместимость — отдельная продуктовая функция **SYS-08**, а не требование копировать внутреннее устройство Serena. Рассмотреть три уровня: **(A)** функциональный эквивалент, **(B)** совместимость классических имён инструментов и входных параметров, **(C)** drop-in совместимость схем, ответов, ошибок и побочных эффектов для конкретной версии Serena. Уровни B/C должны быть опциональными; основной CLI SCIA остаётся собственным.

Источники списка: [официальный Tools and APIs](https://oraios.github.io/serena/01-about/035_tools.html) и [symbol_tools.py](https://github.com/oraios/serena/blob/main/src/serena/tools/symbol_tools.py), просмотренные 24.12.2026. Список намеренно фиксирует известные публичные названия операций, но **не обещает точную совместимость исходных сигнатур без pin и conformance tests**. Для benchmark фиксируется версия Serena; pin drop-in contract и conformance fixtures — после MVP перед разработкой B/C.

### 3.1. Матрица классического MCP API

| Tool Serena | Желаемая функция SCIA | ID |
|---|---|---|
| `find_symbol` | `find`, с `depth`, kind filters, include body/info, relative/absolute paths, overload index | SYM-01…04 |
| `get_symbols_overview` | `outline` | SYM-03 |
| `find_declaration` | `definition` / `declaration`, occurrence selector | SYM-05 |
| `find_implementations` | `implementations` | SYM-07 |
| `find_referencing_symbols` | `refs --group-by symbol --include-source` | SYM-08 |
| `find_type_hierarchy` | `types` | SYM-10 |
| `get_diagnostics_for_file` | `diagnostics --file` | DIA-01 |
| `get_diagnostics_for_symbol` | `diagnostics --symbol` / include referencing symbols | DIA-02 |
| `rename_symbol` | `rename` | EDIT-01 |
| `replace_symbol_body` | `replace` (full definition) | EDIT-02 |
| `insert_before_symbol` | `insert --before` | EDIT-03 |
| `insert_after_symbol` | `insert --after` | EDIT-03 |
| `safe_delete_symbol` | `delete --safe` | EDIT-04 |
| `restart_language_server` | `session restart` | SYS-05 |
| `find_file`, `list_dir` | `find-file`, `list-dir` | FS-01 |
| `read_file` | `read-file` | FS-02 |
| `search_for_pattern` | `search` | FS-03 |
| `create_text_file`, `replace_content`, `replace_lines`, `insert_at_line`, `delete_lines` | Проверяемые file edits | FS-04 |
| `replace_in_files` | Совместный patch/preview | FS-05 |
| `activate_project`, `get_current_config`, `remove_project` | `workspace select/status/remove` | WF-01 |
| `list_queryable_projects`, `query_project` | `project list/query` (read-only) | WF-02 |
| `onboarding` | `init/doctor/onboard` | WF-03 |
| `list_memories`, `read_memory`, `write_memory`, `edit_memory`, `rename_memory`, `delete_memory` | Opt-in Markdown notes/import | WF-04 |
| `execute_shell_command` | Agent shell integration | WF-05 |
| `initial_instructions`, `serena_info` | `help/schema/skill`, progressive disclosure | WF-06 |
| `open_dashboard` | `session status/list/logs` + external observability | WF-07 |
| `serena_repl` | `repl` в `scia mcp --repl`: Python, но со своими функциями | SYS-01, SYS-09 |
| `jet_brains_*` / REPL `jb` / `ide` | Backend-specific capabilities, отдельный профиль (если потребуется) | EDIT-07, IDE-01 |

### 3.2. Требования к compatibility profile

Целевой запуск: `scia mcp --stdio --profile serena-classic`. Нативный режим: `scia mcp --stdio --profile native` либо основной CLI. Набор инструментов определяется явно и объявляется только если он доступен, иначе structured unsupported. Не выставлять заглушки, которые возвращают успешный результат без выполнения операции.

- Сервер MCP должен публиковать совместимые `tools/list` и `tools/call` с именами, required/default parameters, типами и значениями для зафиксированного профиля Serena.
- Нормализация `name_path_pattern` / `name_path`, `relative_path`, `include_body`, `include_info`, `depth`, `include_kinds`, `exclude_kinds`, `substring_matching`, `max_matches`, `max_answer_chars` и server-specific overload notation. Числа LSP SymbolKind и значения `-1` должны интерпретироваться по фактическому контракту, но не отключать административный hard limit SCIA.
- Пример запроса классического клиента (API goal, не доказательство реализации):

```json
{
  "name": "find_symbol",
  "arguments": {
    "name_path_pattern": "UserService/create",
    "relative_path": "src/user/service.rs",
    "depth": 0,
    "include_body": true,
    "max_matches": 1
  }
}
```

- Идентичность name path в одном source file, suffix и absolute path patterns, overload index, matching rules, ambiguity. Не использовать fuzzy resolution там, где Serena ожидает exact unique target.
- Совместимый формат read results, обязательных полей, диапазонов и ошибок. Для уровня C проверить реальные response fixtures: некоторые операции могут возвращать JSON в text content MCP, а не произвольный структурированный объект SCIA. Не подменять один формат другим незаметно.
- Совместимый профиль write tools должен отдельно решить отличие побочных эффектов: Serena обычно изменяет файлы в рамках tool call; SCIA по умолчанию возвращает preview. Без opt-in commit mode следует честно называть это schema-level compatibility, а не drop-in replacement. Даже в opt-in режиме не ослаблять проверку preconditions, trust, lock/recovery и возвращать success только после подтверждённого apply.
- Не переименовывать native API в Serena и не копировать её GPL implementation. Использовать независимо написанный adapter к единому core.

### 3.3. Serena v2 / REPL

Функционально хочется получить экономию контекста, composability, filtering/aggregation и progressive disclosure, которые даёт REPL. Это не равно совместимости Python-кода. Сопоставление фасадов: `lsp` → symbols/navigation, `edit` → edit API, `fs` → файловые операции, `cfg` → workspace/config, `mem` → optional Markdown, `ext` → read-only projects, `shell` → harness. Фасады `jb`/`ide` относятся к другому backend. Для `s.info` нужен аналог discover/schema. Долгоживущие произвольные Python-объекты и `s.*` scripts — отдельная задача, решение §7. SCIA не должен утверждать поддержку Serena REPL, пока не пройдены тесты именно этого интерфейса.

### 3.4. Критерии совместимости (желаемый результат)

- Снимок API: точная версия Serena, полный `tools/list` для LSP profile, выбранные modes, schemas и representative responses; при изменении upstream — новая compatibility version, не silent drift.
- Таблица `supported / capability-limited / delegated / unsupported` публикуется для каждой операции, языка и тестированного клиента.
- Differential contract tests: одни и те же workspace/версия LSP, одинаковый вызов; сравнение канонических символов, ссылок, диапазонов, кодов/форматов ошибок, результата мутации и состояния файлов.
- Тест миграции клиента: смена MCP executable/config с Serena на SCIA, без изменения исходного проекта; уровень C отдельно проверить на клиенте, ожидающем немедленную запись. Не заявлять 100% parity при поддержке только подмножества инструментов.

### 7.2. Глубина совместимости с Serena: решение не принимать вслепую

| Уровень | Ценность | Стоимость / риск | Предложение |
|---|---|---|---|
| A — функциональный parity | Claude/OpenCode/любые агенты с shell; независимый API | Низкая, качественное тестирование всё равно нужно | Обязательная цель P0/P1 |
| B — classic MCP names & inputs | Существующие клиенты и prompts, меньше миграционных изменений | Schema adapter, name matching, MCP protocol conformance | P2, после MVP и проверки contract snapshot |
| C — drop-in responses and behavior | Автоматические клиенты не требуется переписывать | Высокая: exact schemas, formatting, versions, mutation semantics, memory/files/config | P2 при реальном use case. Заявлять только для pin/version и проверенных tools; ограниченная совместимость по умолчанию |
| Python REPL API | Исполнение существующего Python `s.*` code | Привносит Python/runtime, execution security и persistent state; не соответствует заданной архитектуре | X: код `s.*` от Serena не исполняется. Свой REPL (`scia mcp --repl`) сделан по решению владельца 28.12.2026, выключен по умолчанию |
| JetBrains/Oraios IDE API | Advanced IDE refactor и debugging | Другой уровень backend и зависимости | X как обязательное требование; plugin/backend extension только при отдельном обосновании |

**Предпочтительный compatibility target:** core API как независимая библиотека + `serena-classic` optional MCP profile. Для текущего T3 Code workflow проще CLI + skill; MCP adapter имеет смысл для клиентов, у которых нет shell или уже автоматизированы MCP tool calls. Не разрабатывать Python runtime для формального matching одной фичи. Не требовать копировать все memory/file/shell/dashboard операции ради названия «замена Serena»; явно фиксировать поддерживаемый профиль.

Принципиальный конфликт write API: native `preview → apply` не совпадает с немедленным изменением Serena. Для совместимого профиля составить ADR: либо вернуть preview-required и изменить workflow (B), либо в явном доверенном opt-in режиме создать, проверить и применить preview за одну операцию (C). В последнем случае нельзя имитировать success, если receipt неоднозначен, операция stale или требуется человек/восстановление. **Уровень C не обещан до прохождения safety tests.**
