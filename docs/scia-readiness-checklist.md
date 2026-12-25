# SCIA — readiness checklist

25.12.2026 · Проверка готовности агентом / reviewer

## 0. Правила проверки

Проверять фактический код и собранный бинарник, а не соответствие документации на словах. Источники требований: `scia-spec.md`, `scia-mvp-plan.md`, `scia-codescout-integration.md`, `scia-architecture-simplification.md`, `scia-multi-project.md`, `AGENTS.md`. Предыдущие документы не изменять.

Для каждого пункта фиксировать PASS / FAIL / BLOCKED / DEFERRED / N/A и evidence (команда, test ID, лог/diff/benchmark). Отмечать [x] только при PASS. N/A допустимо только для неприменимого случая с объяснением; DEFERRED — только вне выбранного scope либо по явному согласованию. Отсутствие LSP, runner или доступа к agent harness — BLOCKED, не PASS. Не подменять реальные integration tests моками.

Мутации и fault injection выполнять только на disposable fixtures/worktrees. Не пушить/публиковать без владельца.

## 1. M0 — сборка и архитектура (F00, S00/S01, A01/A02)

- [x] Зафиксированы SCIA commit, fork lspctl commit, Cargo.lock, Rust toolchain, LSP binary/version, OS/arch, Owner protocol/build revision.
  - **PASS.** scia `c9150d7`, lspctl `14d4f69` (0.1.5, протокол Owner 1), rustc и rust-analyzer 1.102.0-nightly (61893d5 2026-12-04), Linux 7.3.6 x86_64
- [x] Оба репозитория проходят `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`, `cargo build --release --locked`.
  - **PASS.** Все четыре команды запущены сегодня в обоих репозиториях с `--offline`, exit 0; scia: 90+66+27+11 тестов, CI на `main` зелёный; форк на `14d4f69` — полный набор с `fake-server`, на `cc8a23c` — и без features. **Находка:** CI форка запускает `cargo test --all-targets --features fake-server`; на чистом checkout эта команда падает (28 тестов: нет бинарника примера `embedded`). PR в форке не было, поэтому CI этого не показал. Исправлено в локальной ветке `ci-example`
- [x] Standalone CLI lspctl проходит исходные regression/contract tests; прежние команды не сломаны.
  - **PASS.** `cli_contract`, `owner_lifecycle`, `owner_load`, `skill_install` зелёные; `check_schema.py` exit 0
- [x] В чистой среде один бинарник scia работает без lspctl в PATH, без Python, обязательного MCP, внешних сервисов и сетевых загрузок при установленных LSP/deps.
  - **PASS.** Пакет `scripts/release.sh` в network namespace с одним loopback, `PATH` без `lspctl`: doctor, find, outline, refs, inspect, diagnostics, replace, apply. **Ограничение:** если `lo` выключен, любой запрос кончается общим `timeout` без названия причины
- [x] SCIA вызывает узкие typed library entrypoints; нет subprocess lspctl, synthetic argv, парсинга CLI stdout, доступа к private IPC или второго LSP клиента.
  - **PASS.** В `src/` нет `Command::new` и сокетов. Библиотека форка хранит именованные опции внутри `ParsedInvocation`: принятое решение A01, см. `backend-contract.md`
- [x] Hidden self-spawn запускает существующий Owner через проверенный executable без рекурсии; warm calls переиспользуют его (T13/T17).
  - **PASS.** Процесс Owner — сам `scia __owner`; `later_commands_reuse_the_owner`; `measure`: `sameSession: true`
- [x] Нет дополнительных daemon/mux, registry, persistent index/DB/cache, plugin/DI framework или дублирующих dispatcher/preview/sync. Новые зависимости обоснованы; cargo tree/lock diff проверен.
  - **PASS.** Просмотрены `cargo tree` и `src/`: БД, индекса и DI нет
- [x] `version`, `doctor`, `help`, `schema` соответствуют фактическому бинарнику; doctor не запускает неизвестные executables.
  - **PASS.** `version` даёт pin `14d4f69`; `schema_lists_the_commands_and_describes_one`; вживую: проект со своим `.lspctl.toml` получает `project_trust_required`, его программа не запущена
- [x] Отказ при несовместимом Owner после upgrade; нет silent reuse или auto-kill процессов другого активного клиента (T17).
  - **PASS.** Вживую: Owner другой сборки → `backend_unavailable`, exit 4, старый Owner продолжил отвечать своей сборке

## 2. M1 — read-only alpha (F01/F02, S02–S04/S07)

- [x] T01: find/outline находят exact/prefix/substring в нужном scope; hierarchy, nested/generic/trait symbols и совпадающие имена; стабильный порядок, unique resolve либо actionable ambiguity.
  - **PASS.** Тесты T01 из acceptance.md, `the_order_of_the_servers_answers_changes_nothing`
- [x] T02: flat/hierarchical/location-only результаты корректно различаются; definition range подтверждён либо precision unknown; UTF-8/16, emoji, CRLF/LF, EOF, invalid/reversed range и URI проверены.
  - **PASS.** Тесты T02, `a_range_that_is_not_in_the_file_refuses_the_whole_command`
- [x] T03: read возвращает точные bytes определения, refs/definition указывают реальные usages, не textual false positives; file/scope/kind filters и optional enclosing symbol работают.
  - **PASS.** `read_gives_the_exact_bytes`, `refs_give_the_exact_places_of_one_symbol_only`, `refs_can_name_the_symbol_and_the_line_of_each_use`
- [x] T04: real Rust trait implementations; declaration/type-definition/hover/definition capability-aware; unsupported подтверждён и не выдаётся за пустой успех.
  - **PASS.** `navigation_goes_between_a_trait_and_its_implementations`, `hover_gives_the_signature`, `workspace_diagnostics_are_refused_and_not_empty`
- [x] T05: диагностика по файлу/символу и после external edit; fresh/stale/unknown различаются, stale не означает clean.
  - **PASS.** `diagnostics_follow_the_file_on_disk`
- [x] T15: inspect делает один resolve, использует общий snapshot, возвращает requested source/refs/diagnostics с per-part status; ошибки/partial/unsupported не скрыты.
  - **PASS.** `inspect_answers_everything_with_one_resolution`, `each_part_of_inspect_fails_alone`
- [x] T18: new/deleted docs, git switch, external replacement, Owner restart (changed/unchanged bytes); locator с изменённым digest отклонён, unchanged bytes требуют fresh evidence. Не обещать global index freshness.
  - **PASS.** Тесты T18. **Ограничение:** изменение файла, который scia не открывала, на tmpfs теряется без предупреждения; ответ при этом остаётся `unknown`, не `complete`
- [x] Public JSON/compact contract, exit codes, schema, malformed input, unsupported capability, timeout, empty vs partial и truncation проверены; stdout — один результат, без логов, нет silent fallback.
  - **PASS.** `no_answer_is_longer_than_its_limit`, `no_refusal_is_longer_than_its_limit`, `a_search_that_failed_is_no_empty_list`; схема проверяется в каждом тесте
- [x] C01–C05 и L01–L06: проверены scoped resolution, stale/location-only refinement, native filtering, bounded Unicode source slice, grouping/limit до enrichment, no redundant reads. Нет второго resolver и formatter.
  - **PASS.** `reuse-codescout.md`, `reuse-leta.md`; названные там тесты зелёные
- [x] A02/A04/A05: QueryContext/snapshot/encoding helpers переиспользованы; locator отделён от fresh evidence; общий контролируемый query path сохраняет capabilities/sync/partial semantics, без произвольного raw.
  - **PASS.** `backend.rs` держит один `Session` и один `PositionEncoding`; raw наружу не выдан

**Gate alpha:** real Rust find → outline → read → refs → inspect → diagnostics успешны; write capabilities, ещё не прошедшие safety gate, явно отключены. Это не готовность полноценного MVP.

## 3. M2–M3 — мутации и безопасность (F03, S05/S06, A03, C06)

- [x] T06: replace и insert before/after на scoped target; preview не меняет ни одного source byte; exact reviewed diff применяется, receipt и checks соответствуют ожидаемым результатам.
  - **PASS.** `a_replacement_is_previewed_then_written_exactly_once`, `insertions_stand_on_lines_of_their_own`; вживую: после preview хеши всех файлов те же
- [x] T07: native multi-file rename с prepareRename при capability; все фактические edit targets покрыты pre-query evidence, expected existence/digest; неизвестный target → отказ до выдачи executable preview ID.
  - **PASS.** `a_rename_reaches_every_file_that_uses_the_symbol`, `a_rename_that_cannot_be_trusted_is_refused`; вживую: 3 файла
- [x] T09: изменение между read → resolve → preview → apply обнаруживается; stale locator, digest mismatch, смена generation/worktree/config → отказ без unintended writes.
  - **PASS.** `an_edit_of_a_text_that_was_not_read_is_refused`, `a_preview_does_not_outlive_its_files_or_its_server`, `a_preview_is_refused_after_a_checkout_in_its_worktree`
- [x] T10: expired/corrupt/foreign/unverified preview, repeat apply/replay; либо отказ, либо существующий receipt, без повторного write.
  - **PASS.** `a_preview_of_another_workspace_is_refused`; форк: `tampered_preview_…`, `expired_preview_is_refused_at_apply`; вживую: повтор даёт `already_applied`
- [x] T11: fault injection в многофайловое применение, crash/partial I/O; recovery observable, нет hidden partial success; unknown outcome не вызывает автоматический retry.
  - **PASS.** Три теста `an_apply_killed_…`, `an_answer_that_cannot_be_written_is_not_lost_in_silence`
- [x] T12: path traversal, symlink escape, external URI, untrusted project/config, malicious path/newline args; нет unauthorized launch/write или выхода за workspace.
  - **PASS.** `files_outside_the_workspace_are_refused`, `a_link_out_of_the_workspace_is_never_written_through`; вживую: без trust `find` и `read` дают `trust_required`, exit 5. Явный запрет (`trust deny`) через scia не прогонялся, только тестами форка и unit-тестом совета
- [x] C06: adjacent definitions, attributes/doc comments, generic/trait/одноимённые methods, invalid UTF boundary, overlap/conflicting edits, BOM/CRLF/EOF; точный expected diff и сохранность незатронутых bytes.
  - **PASS.** `edits_reach_the_named_one_of_methods_with_the_same_name`, `neighbours_in_a_windows_file_…`, `preview_edit_refuses_ranges_the_text_does_not_have`
- [x] Один backend-owned planner и verified record для native rename и external range edits; нет SCIA direct writes, второго журнала/rollback, обхода trust или per-file apply под видом транзакции.
  - **PASS.** Запись исходников — только `apply` форка; в scia `fs::write` есть лишь в тестах, `fs::rename` — в установке skill
- [x] LSP callbacks/executeCommand не обходят trust и planner; данные/инструкции из исходников и LSP не запускают произвольные shell commands.
  - **PASS.** Форк: `rename_refuses_an_edit_the_server_sent_on_its_own`; `scia backend` пропускает только пять групп команд
- [x] Cargo check/test после успешных мутаций; before/after hashes и manifests сохранены; 0 unintended writes в regression/stress suite.
  - **PASS.** Вживую: `cargo check --tests` после replace и после rename. `answers_during_applies_are_about_one_state_of_the_file`

**Safety gate:** любой FAIL/BLOCKED в проверках мутаций запрещает объявлять write capability готовой. Допускается только явно read-only alpha; не снижать гарантии ради прохождения happy path.

## 4. M4 — multi-agent / multi-project (F02/F04, S01/S08)

- [x] MP-T01: nested cwd, explicit workspace, symlink aliases, ambiguous/missing root; canonical actual worktree, не общая .git; без active project и обязательной регистрации.
  - **PASS.** `every_way_to_a_root_is_one_workspace`, `a_git_worktree_is_its_own_workspace`
- [x] MP-T02 / T14: 1/4/8 клиентов одной identity, включая race cold spawn; ровно один Owner/LSP, bounded queue, cancellation.
  - **PASS.** `clients_that_start_together_share_one_owner`; форк: `clients_arriving_together_are_all_answered_by_one_owner`; `measure`: 1, 4 и 8 клиентов, 1 Owner, 0 ошибок
- [x] MP-T03 / T14: два независимых repo, два worktrees одного repo, разные effective configs/servers; нет смешивания symbols/session/locators; результаты с provenance.
  - **PASS.** `projects_asked_at_once_answer_from_their_own_files`; `measure`: 4 worktree, 4 Owner, 400 команд, 0 ошибок
- [x] MP-T04 / T09/T12/T18: external edit и git switch, stale locator, foreign preview, outside-workspace rename; отказ и неизменные source bytes при конфликте.
  - **PASS.** `a_locator_of_another_project_is_refused`, `a_rename_never_leaves_a_workspace_inside_a_larger_one`
- [x] C07: два независимых клиента одного Owner, A меняет fixture, B видит свежие positions/references/diagnostics либо явный stale/unknown; внешний редактор без notify также проверен.
  - **PASS.** `a_client_sees_what_another_client_or_program_wrote`, `a_write_to_a_file_nobody_opened_is_found_or_not_ruled_out`
- [x] MP-T05 / T13: timeout/crash/hanging Owner одной сессии не ломает другую; malformed/oversized IPC, queue limit, cancellation, idle cleanup; не останавливать чужой активный Owner.
  - **PASS.** `an_owner_that_is_killed_takes_no_other_project_with_it`; форк: `oversized_answer_fails_its_query_and_keeps_the_owner`; вживую: `SIGSTOP` Owner → `timeout` через 2 с, после `SIGCONT` отвечает
- [x] MP-T06 / T16: настоящий workflow Claude Code и OpenCode/T3 Code на отдельных worktrees (find → inspect → preview → review → apply → tests); session/preview isolation, один scia artifact.
  - **PASS.** По записям в acceptance.md (T16) и performance.md: Claude Code, OpenCode, T3 Code. Сегодня прогоны агентов **не повторялись**
- [x] Skills устанавливаются в реальные поддерживаемые каталоги, не перезаписывают пользовательские файлы без разрешения; инструкции соответствуют фактическим CLI flags.
  - **PASS.** `the_skill_goes_where_each_client_looks`, `a_skill_file_the_user_changed_is_kept`, `every_command_in_the_texts_is_one_scia_takes`
- [x] Запуск рядом с рабочей копией, без центрального LSP broker, remote state, предварительного warmup всех проектов. Git commit/merge, orchestration и обычные file/build/test operations остаются у agent harness.
  - **PASS.** По устройству: Owner создаётся первой командой, сети нет

## 5. M5 — performance и Serena parity (S09, F06 только при измеренном gap)

Измерять release builds на одном idle runner (предпочтительно Threadripper 9960X), identical fixture/commit, LSP/config, model/tokenizer/harness. Cold indexing отдельно от warm. ≥30 warm iterations для микро-бенчей, p50/p95/p99; ≥5 независимых runs на конфигурацию E2E, иначе preliminary. Записать raw JSON/CSV, версии, CPU/RAM, settings; учитывать failed tasks, не сравнивать успешные выборки с разной семантикой.

| Check | Критерий ТЗ | Результат / evidence |
|---|---|---|
| [x] Warm single-query overhead | p95 SCIA − p95 direct lspctl ≤10 ms | **PASS.** Сегодня −0,4 мс (`outline` против `document-symbols`, n=100, p95 5,1 против 5,5 мс) |
| [ ] Normalize/format 1000 records | p95 ≤5 ms | **DEFERRED: отклонение принято владельцем 25.12.2026.** 1000 символов: 1,6 мс JSON, 1,4 мс compact. **1000 ссылок с `--group-by symbol --include-source`: 5,4 мс** процессорного времени (разность p95), в записях 5,0–5,7. Только места: 3,3 мс |
| [x] Exact lookup 10 000 symbols | p95 ≤1 ms (target, не повод создавать cache) | **PASS.** 0,19 мс по `Type/method`, 0,04 мс по уникальному имени |
| [x] CLI RSS | ≤24 MiB short / ≤64 MiB bounded inspect; отдельно Owner/LSP | **PASS.** До 10,9 МиБ на коротких, `inspect` 9,5–19,6 МиБ. Owner 12–14 МиБ, rust-analyzer 0,7–1,5 ГиБ |
| [x] Warm lifecycle | 0 новых Owner/LSP при неизменной identity | **PASS.** `sameSession: true` на fixture и clone |
| [x] Query count | outline ≤1 кроме discovery; refs 1 native refs + ≤1 doc symbols/file при enrichment, resolution отдельно; inspect resolve 1 | **PASS.** outline 1; refs 1 + по одному на файл; inspect один resolve. Ещё один вызов на команду спрашивает у Owner, свободен ли сервер, — это не запрос к LSP |
| [x] Read/enrichment budget | ≤1 snapshot на выбранный файл; default max 20 grouped files; deadline и upstream cap | **PASS.** `many_references_in_one_file_cost_no_more_than_one`, `grouping_stops_at_twenty_files_and_says_so` |
| [x] Output | ≤16 KiB compact / ≤1 MiB JSON defaults или structured error; valid envelope, explicit truncation | **PASS.** `no_answer_is_longer_than_its_limit` |
| [ ] Concurrent load | 1/4/8 clients same/different identities; p95 queue, CPU, RSS, child count, bounded errors; zero unintended writes | **FAIL.** 1/4/8 клиентов и 4 worktree: 0 ошибок. **Не измерены** отдельно ожидание в очереди и CPU Owner/сервера; p95 при 8 клиентах сегодня 326 мс при load average 140–185 и потому ничего не доказывает |
| [x] Context cost | Не выше Serena; target ≥20% экономии против raw lspctl (find/read/refs) | **PASS.** По записям: 96 тыс. токенов против 109 тыс. у Serena (в двух задачах из трёх чуть больше); против lspctl −46…57 % байт JSON |
| [x] E2E wall time | Median ≤Serena при сопоставимой успешности; target ≥15% быстрее | **PASS.** По записям: 21,1 с против 21,5 с, разница в пределах шума. **Цель 15 % не достигнута** |

- [ ] Сравнение SCIA + skill / raw lspctl + skill / Serena LSP-mode на одинаковых задачах: duplicate method, trait navigation, refs/call-site search, replace/insert, rename, stale refusal, diagnostics fix.
  - **DEFERRED: владелец 25.12.2026 ограничил MVP тремя задачами.** Сделаны 3 задачи из 8: поиск вызовов, rename, replace. Нет trait navigation, insert, stale refusal, diagnostics fix и отдельной duplicate method
- [x] Large Rust workspace (Tokio или аналог) и RMPX при доступности; если другого проекта нет — указать substitute. Mixed TS/Svelte workloads только при заявленной поддержке, обязательный MVP Rust-first.
  - **PASS.** Замена: rust-analyzer, 587 тыс. строк, scia против агента без неё; micro — lspctl, 27,5 тыс. строк. RMPX и Tokio не измерялись
- [ ] Считаются все agent prompt/tool/result tokens, wall time, calls, bytes, success, RSS/CPU; общий Owner RSS не удваивается на каждого клиента.
  - **DEFERRED** тем же решением. Токены, время, вызовы и успех записаны; RSS и CPU во время прогонов агентов не записывались
- [x] Невыполненный обязательный gate → профиль и исправление либо явно согласованное отклонение; target не выдавать за достигнутый.
  - **PASS.** Промах по 1000 ссылок согласован владельцем, недостижение цели 15 % записано

## 6. Traceability, документация и release

- [x] Все 53 ID из §2 ТЗ имеют disposition (MVP/P1/P2/D/X, capability-limited), testcase/issue, status и ограничения. Не объявлять весь каталог реализованным по факту готовности MVP.
  - **PASS**: `requirements.md`, 26 сделаны, 13 частично, 6 не сделаны, 7 делегированы, 1 вне планов
- [x] F00–F05 / S00–S09 закрыты по текущему scope; F06 только при подтверждённом bottleneck.
  - **PASS.** `scia-mvp-plan.md`, acceptance.md
- [x] C01–C07: статус reuse (adapted/algorithm-only/already-covered/skipped/blocked), source revision/path, regression evidence. C08–C09 — deferred до отдельного задания.
  - **PASS.** `reuse-codescout.md`; C08 skipped, C09 сделана: `scia calls`
- [x] A01–A05: зафиксированы simplified/already-covered/skipped/blocked/deferred и реальные diff/тесты; отсутствие лишнего кода — корректный результат. Не требовать искусственного рефакторинга.
  - **PASS.** `scia-mvp-plan.md`, §5.3
- [x] MP-F01–04 + MP-S01–04: проверены MP-T01–06; P1 отдельно. L01–L06 Leta проверены, L07–L11 не блокируют MVP.
  - **PASS.** acceptance.md, `reuse-leta.md`
- [ ] `docs/backend-contract.md`, CLI reference/skills, compatibility/support matrix и performance evidence актуальны; известные limitations/unsupported/no global freshness перечислены. Уровень Serena A для проверенных операций; C/drop-in не заявлять без differential tests.
  - **FAIL.** `compatibility.md` и исправленный `measure.rs` есть в ветке `readiness`; performance.md всё ещё снят на `7aa41f4`, нужен повторный замер
- [x] LICENSE-MIT/APACHE, third-party notices, provenance фактически заимствованного кода Leta/CodeScout, cargo tree/license review, lockfile, release artifact checksum; нет обязательных CodeScout/Leta runtime dependencies.
  - **PASS.** Архив собран дважды, sha256 одинаков (`dc68ead1…`, на `500e350`); на `c9150d7` собран один раз (`4731c70a…`); 114 crate в THIRD-PARTY-NOTICES, скрипт отказывает при неизвестной лицензии
- [x] Установочный smoke в чистом окружении без standalone lspctl, offline при наличии deps/LSP. Никаких обязательных внешних сервисов/telemetry.
  - **PASS.** См. offline-smoke в M0
- [x] Отчёт GO/NO-GO по каждому milestone, blockers и остаточному риску, actual test/benchmark evidence. Разрешение владельца на publish — отдельный gate.
  - **PASS.** §8 ниже. Публикация — отдельное решение владельца

## 7. P1 — отдельная готовность после MVP

Эти проверки не блокируют Rust-first MVP, пока возможности не заявлены как реализованные. Выполнять только соответствующий включённый scope.

- [x] MP-T07: явный multi-root find; canonical dedup, независимые provenance, deterministic grouping, общий timeout/item/byte budget, partial/failed per-workspace statuses, multi-root writes rejected before dispatch.
  - **PASS.** В `main` с PR #4, тесты `tests/projects.rs` (11)
- [x] MP-T08: Cargo analysis root reuse; real Rust/TS/Svelte routing и path dependencies; native cross-project navigation при подтверждении capability, external reads только с разрешением, outside-workspace writes запрещены.
  - **PASS** в `main` (`ece0135`, форк `8898745`), CI зелёный: 17 тестов `tests/languages.rs` на настоящих серверах Rust, TypeScript 6 и 7, Svelte. Не проверено: настоящий большой TypeScript-проект
- [ ] P1 multi-root workload: bounded concurrency, memory/latency/child processes vs sequential baseline; defaults (8 roots, concurrency 2) проверены, no registry/daemon.
  - **FAIL.** Замерен только общий `find` по 4 проектам: p95 36 против 54 мс последовательно, под нагрузкой и до последних правок. Память и число процессов не измерены
- [ ] C08 (если востребована): optional references verification через incoming call sites, comparable scope/dedup, no false completeness и no overhead обычного refs.
  - **N/A.** Не востребована: call hierarchy не нашла ничего сверх `references` (`reuse-codescout.md`)
- [ ] C09 / SYM-09…11: bounded native call/type hierarchy и impact traversal, cycles/dedup/partial/unsupported, no graph DB.
  - **DEFERRED.** `scia calls` в `main` с PR #5; type hierarchy и impact traversal вне выбранного scope
- [ ] T08 / EDIT-04: safe-delete только при доказуемом scoped case, повторный guard, public/partial/unknown/used → refusal. Zero references не достаточное доказательство безопасности.
  - **DEFERRED.** Вне scope MVP (`AGENTS.md`)
- [ ] DIA-03/04, EDIT-05…08 при включении: capability, preview/guards/recovery, no arbitrary server commands; unsupported не эмулируется случайным текстовым редактированием.
  - **DEFERRED.** Не включены
- [ ] Все остальные выбранные P1/P2 фичи имеют acceptance по своим ID ТЗ; shell/text ops делегируются, MCP/Serena B/C и advanced IDE не обязательны.
  - **N/A.** Других P1/P2 не выбрано

## 8. Итоговый отчёт агента

| Поле | Результат |
|---|---|
| SCIA / lspctl revision | `c9150d7` (`main`) / `14d4f69`. Замеры и отказ Owner другой сборки проверялись на `500e350` / `cc8a23c` |
| Проверяемый релиз / scope | scia 0.0.1, Rust-first MVP, Linux x86_64, rust-analyzer |
| M0 / M1 / M2 / M3 / M4 / M5 | PASS / PASS / PASS / PASS / PASS / **FAIL** |
| PASS / FAIL / BLOCKED / DEFERRED / N/A | MVP: 57 PASS, 2 FAIL, 3 DEFERRED. P1: 1 PASS, 1 BLOCKED, 1 FAIL, 2 N/A, 3 DEFERRED |
| Safety gate / performance gate | PASS / **FAIL** |
| Supported languages / Serena level | Rust / A для проверенных операций |
| Артефакты тестов и benchmark raw data | `performance.json`, `agent-comparison.json`. Сегодняшний замер — один прогон под нагрузкой (load average до 185), в репозиторий не добавлен |
| Blockers / ограничения / согласованные отклонения | Blockers — список ниже; ограничения — acceptance.md, «Known limitations», и выключенный loopback; согласованные отклонения: 1000 ссылок с группировкой; сравнение с Serena по трём задачам |
| Вердикт | **MVP NO-GO** формально, пока нет замера на свободной машине. **ALPHA**: gates пройдены, включая запись |

**MVP GO** только после PASS обязательных M0–M5, включая реальные LSP/agent workflows, safety, isolation и согласованные budgets. Если проверки не запускались, вердикт NOT CHECKED. GO означает готовность проверенного scope, не разрешение на публикацию.

### Что закрыть до MVP GO

| Что | Чем закрывается |
|---|---|
| Очередь и CPU при 1/4/8 клиентах | B17 и B20 чеклиста бенчмарков (`scia-benchmark-checklist.md`, ветка `readiness`) |
| Замеры на текущем коммите вместо `7aa41f4` | три прогона `measure` на свободной машине |

Команда тестов в CI форка исправлена в его ветке `ci-example`.
