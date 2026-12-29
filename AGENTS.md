# SCIA — Agent Instructions

SCIA — локальный Rust CLI для coding agents: меньше вызовов, токенов и времени при сохранении корректности.

## Документация

- [Где ошибаются агенты](docs/scia-agent-errors-todo.md) — список ошибок и лишних шагов, с которыми сейчас работаем.
- [MVP](docs/scia-mvp-plan.md) — scope, порядок задач и acceptance; [ТЗ](docs/scia-spec.md) — требования и контракты.
- [User stories](docs/scia-user-story.md) — мотивация. [Исследования](docs/) — только релевантные задаче части lspctl/Leta/Serena, не обязательное чтение целиком.

## Правила

- Один crate SCIA, один бинарник `scia`, pinned Rust library форка lspctl; Owner self-spawn, LSP отдельно. Сохраняй standalone CLI lspctl, не дублируй transport/sync/trust/lifecycle/planner и не обращайся к private IPC.
- KISS/YAGNI: конкретный backend module, reuse типов/capabilities, одна range-edit функция и общий planner для LSP edits. Нет framework/DI/plugin API, второй конфигурации, global index/cache, БД, sidecar или daemon SCIA.
- SourceLocator: workspace/file/range/digest; свежая SessionEvidence отдельно. Изменённый digest или ambiguous/unknown target → отказ; после restart снова проверь target. Не обходи trust/worktree isolation.
- SCIA не пишет source напрямую: verified backend-owned preview → exact apply → receipt/recovery. Не повторяй write при unknown outcome.
- `inspect` resolve один раз, refs locations по умолчанию, enrichment bounded; показывай partial/stale/unsupported/truncation. Doctor + skills; `scia setup` — весь happy path одной командой, без вопросов: ставит серверы, пишет user config backend, не трогая чужой, подключает MCP; DAG — после MVP. MCP (`scia mcp`) — те же команды без собственной логики: каждый вызов запускает `scia`, новых зависимостей нет. Исключение по решению владельца — `scia mcp --repl`: код агента в Monty (Python на Rust, часть бинарника), по процессу scia на сессию, живёт вместе с сервером MCP; функции — те же инструменты, файлов и сети код не видит, по умолчанию выключен. Выпуск scia — только на стабильной Monty.
- Leta: адаптируй только нужные алгоритмы из [аудита](docs/scia-audit-leta.md); provenance/MIT notices и regression tests при переносе. Без Leta runtime/crates/LMDB/direct writes. Не копируй Serena.

- Вне скопа по решению владельца: CI и новые языки. Не предлагай, не учитывай в оценках, не упоминай.
- Linux, macOS и Windows: путь — через `paths::canonical` и `paths::shown`, программа из npm — через `paths::command`. `just build-others` должен собираться.

## Workflow

1. Выбери задачу MVP, проверь зависимость от backend и существующий код.
2. Минимальный вертикальный diff + fixture; backend gaps сначала воспроизведи, исправь в форке и обнови pin.
3. fmt/clippy/tests/release + `just answers` + применимые perf gates (включая Owner/LSP). Ответ scia изменился — `just answers accept`, и каждую строку `git diff tests/snapshots` надо уметь объяснить: пропавшая строка списка — потерянное использование. Обнови контракт при изменении; сообщи фактические результаты/ограничения.

Не расширяй scope без согласования. Мутации только в disposable test worktrees; не уничтожай изменения и не пушь/публикуй без разрешения.
