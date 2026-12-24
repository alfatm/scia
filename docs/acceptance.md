# Acceptance of the MVP

The state on 2026-12-24, at commit `7aa41f4` with lspctl `b357e43`, against sections 7.1 and 8 of the
[MVP plan](scia-mvp-plan.md).

The tests named here were read, to see that they exist and prove what is claimed; **they were not run for this document**.
"By hand" is a command that was run for it. A test of lspctl runs against that project's fake server, never against a
real one, and scia inherits what it proves only through the pin.

## T01 to T18

Tests without a prefix are in scia (`tests/cli.rs` against a real rust-analyzer, or the unit tests); "lspctl:" marks those
of the backend.

| ID | Demand | Proof | Gap |
|---|---|---|---|
| T01 | exact, nested and equal names; ambiguity is refused | `find_gives_the_whole_definition_of_an_exact_name`, `find_keeps_symbols_of_the_same_name_apart`, `outline_lists_paths_and_depths_in_source_order`, `an_ambiguous_name_is_refused_with_its_candidates`, `two_definitions_that_only_a_locator_tells_apart_can_both_be_named` | none |
| T02 | flat symbols, Unicode, CRLF, end of file; no edit without an exact range | `flat_symbols_are_locations_only`, `read_gives_the_exact_bytes`, `a_range_that_cannot_be_trusted_is_refused`, `columns_after_wide_characters_count_in_the_negotiated_encoding`, `the_end_of_file_is_on_a_new_line_only_after_a_final_newline`, `edits_keep_every_other_byte` | that `read`, `replace` and `insert` refuse a symbol known by its location only is in the code, in no test |
| T03 | definition and uses, equal names, the enclosing symbol, honest metadata | `refs_give_the_exact_places_of_one_symbol_only`, `refs_can_name_the_symbol_and_the_line_of_each_use`, `a_type_name_reads_the_struct_alone` | none |
| T04 | declaration, type definition, implementations | `navigation_goes_between_a_trait_and_its_implementations`, `a_position_names_the_occurrence_that_stands_there`, `every_location_shape_is_read_and_nothing_is_guessed` | none |
| T05 | diagnostics by symbol, before and after an edit; stale is never clean | `diagnostics_follow_the_file_on_disk`, `only_a_settled_server_that_saw_these_bytes_is_fresh`, `compact_never_shows_missing_diagnostics_as_none` | `stale` and `unknown` are proven for the function that decides, not in a whole command |
| T06 | a preview writes nothing, the apply writes exactly it | `a_replacement_is_previewed_then_written_exactly_once`, `insertions_stand_on_lines_of_their_own` | none |
| T07 | a rename over several files; an unknown target is refused | `a_rename_reaches_every_file_that_uses_the_symbol`, `a_rename_that_cannot_be_trusted_is_refused` | none |
| T08 | safe delete | | after the MVP |
| T09 | a file changed between read, preview and apply | `an_edit_of_a_text_that_was_not_read_is_refused`, `a_preview_does_not_outlive_its_files_or_its_server`, `a_rename_that_cannot_be_trusted_is_refused` | none |
| T10 | corrupt, expired or foreign preview; a repeated apply | `a_preview_of_another_workspace_is_refused`, `a_replacement_is_previewed_then_written_exactly_once`; lspctl: `tampered_preview_is_refused_at_apply`, `records_of_another_workspace_are_refused` | no test of an **expired** preview was found in either project |
| T11 | an interrupted apply, and the way out | `an_apply_killed_before_it_wrote_needs_only_a_new_preview`, `an_apply_killed_while_it_wrote_can_be_settled_as_it_advises`, `an_answer_that_cannot_be_written_is_not_lost_in_silence` | a rollback that succeeds is not run through scia |
| T12 | paths, symlinks, other workspaces, denied trust | `files_outside_the_workspace_are_refused`, `a_link_out_of_the_workspace_is_never_written_through`, `doctor_leaves_the_trust_in_a_project_to_the_user`; lspctl: `symlink_out_of_the_workspace_is_refused`, `trust_administration_preserves_all_grant_digest_and_denials` | that a query or an edit starts no server without trust is proven for `doctor --start` only; a **denied** trust only by a unit test of the advice, `a_trust_refusal_becomes_the_command_the_backend_asks_for` |
| T13 | a dead or silent Owner, oversized messages, scia as its own Owner | `a_command_that_writes_nothing_ends_at_its_time_limit`, `backend_failures_keep_their_class`; every test in `tests/cli.rs` runs without `lspctl` in `PATH`; lspctl: `killed_owner_ends_the_request_it_holds_with_uncertain_delivery`, `invalid_answers_end_a_dispatched_request_with_uncertain_delivery`, `oversized_answer_fails_its_query_and_keeps_the_owner`, `unregistered_program_starts_no_owner` | scia's own time limit is tested with a record that blocks, not with an Owner that hangs |
| T14 | 1, 4 and 8 clients, one or several worktrees | `clients_that_start_together_share_one_owner`, `a_git_worktree_is_its_own_workspace`; lspctl: `clients_arriving_together_are_all_answered_by_one_owner`, `cold_worktrees_are_answered_by_their_own_owners`, `client_that_is_not_admitted_waits_until_its_deadline`; measured: 1300 warm commands of 1, 4 and 8 clients and 400 in four worktrees, three times, with no failure ([performance.md](performance.md#several-clients)) | the first test does not check the answers: it looks at `result.symbols`, and `find` answers with `result.items`, so an empty answer passes |
| T15 | `inspect`: one resolution, partial and unsupported parts, limits | `inspect_answers_everything_with_one_resolution`, `inspect_gives_up_references_then_diagnostics_then_source`, `grouping_stops_at_twenty_files_and_says_so` | no test of a part that is `unsupported`, `stale` or `unavailable` |
| T16 | a real agent in a worktree, from find to the project's checks | none in the repository. Records of one trial outside it, on an earlier build: Claude Code and OpenCode each renamed a method in a clone of lspctl, and `cargo check` passed by their account; the log of OpenCode's calls shows `doctor`, `inspect`, `rename`, `apply` | **open.** One task in a clone, not in a git worktree. No use of `replace` or `insert` by an agent is on record, and none of T3 Code. Agent runs cost money and need the owner's go-ahead |
| T17 | the pin, and an Owner of another build | `version_needs_no_workspace_and_backend_takes_only_its_groups` (the binary's backend is the pinned commit), `an_owner_of_another_build_is_to_be_stopped`; lspctl: `owner_of_another_build_is_refused_until_it_is_restarted` | the refusal is not run through scia |
| T18 | another git commit, new and deleted files, a restarted Owner | `a_locator_is_stale_after_an_edit`, `a_preview_does_not_outlive_its_files_or_its_server` (the locator works again on the same bytes, the preview does not); by hand: after `git checkout` of a branch that changed the file, its locator is `stale_locator`, and works again back on the first branch | **a new or changed file that scia never opened can stay unknown to the server, without a warning** (below); no test covers it |

### Files changed behind the server's back

The backend shows the server the files it has opened, as they are on disk. For all others it relies on the server to
notice (decision 0003 in lspctl's `docs/adr`).
By hand: a use of `create` was appended to `src/api.rs`, which nobody had asked about, while the server was running.

| Workspace on | `src/` watched by rust-analyzer | The new function and use found, 3 seconds later |
|---|---|---|
| btrfs | in 10 of 10 starts | 10 of 10 |
| tmpfs (`/tmp`) | in 0 of 10 starts | 0 of 10 |

- In the misses `find` gave an empty list and `refs` the old three uses, with exit code 0, the usual completeness `unknown`
  and no warning. When lines had moved, `refs` marked the item `stale` instead.
- The cause of the difference is not known: in an earlier single start on the same tmpfs such an edit was noticed.
- Restarting the session finds everything, and so does a question about the changed files themselves. A rename opened the
  file that was tried and changed the new use in it too.
- `refs_after_an_edit_on_disk_have_the_new_positions` does not show this, because its first question opens the file.

## Definition of done

| Item of the plan | State |
|---|---|
| Formatting, clippy, release build with `--locked` | pass, run for this document |
| Tests with `--locked`; the tests of the original lspctl | **not run** for this document. CI runs scia's; whether it is green for this commit was not checked |
| Pinned dependency and protocol, one executable | yes: `scripts/release.sh` was run, its checksum holds, and the packed binary answers with `PATH=/usr/bin:/bin`, where there is no `lspctl` |
| A real Rust workflow | by hand with the packed binary on the fixture: `doctor --start`, `find`, `read`, `replace`, `apply`, `receipt show`, `rename`, `apply`, then `cargo check --tests` passes |
| Required fixtures; writes only by the backend, with recovery; unsupported and blocked made plain | yes, but for the gaps in the table above |
| Worktree isolation, trust, limits, warm reuse | yes: T12 to T15 and the measurements |
| Cancellation | a time limit ends every command but `apply`. A signal to scia itself is tested for `apply` only |
| Budgets checked | measured; **one is missed**, the building of an answer from 1000 references, and those that compare with Serena are **open** ([performance.md](performance.md)) |
| `backend-contract.md`, `reuse-leta.md`, skills | present; the contract names the pinned commit. Its section on files the server read by itself speaks only of an edit between a question and its answer, not of the case above |
| Compatibility matrix | **missing** as a document. The contract has the pin, the server version and what the server cannot do; platforms other than Linux are in neither |
| Licences, notices, licence audit, checksum | yes: the release script writes them, and refuses a crate with a licence it does not know |
| Offline start with server and dependencies installed | commands here ran with cargo offline; a machine without network was not tried for this document |
| Nothing pushed or published without the owner | nothing was, by this task |

## Known limitations

| What a user meets | What to do |
|---|---|
| A file created or changed by another program can be missing from `find` and `refs` (above) | `scia outline FILE` on it and on the file that declares it, or `scia backend session stop --workspace .`; do not take an empty list as proof |
| Only rust-analyzer has been tried, on Linux | other servers may work through lspctl; nothing here vouches for it |
| `refs` and `rename` reach what the server has loaded: no macro bodies, inactive `cfg`, doc links or strings | `rg -w NAME`, and the project's build after an apply |
| `diagnostics` are rust-analyzer's own checks, and `diagnostics --all` is refused | `cargo check` |
| The first command waits for the index: 2 s on a tiny crate, 3 to 6 s on lspctl | `scia doctor --start` first; raise `--timeout` on a large workspace |
| Each worktree, and each different environment, has an Owner and a language server of its own, of 0.7 to 1.5 GiB here | keep the environment the same; stop sessions that are done |
| A name without `--file` costs three more round trips, 6 to 8 ms | give `--file` when it is known |
| Files over 8 MiB, and those that are not UTF-8, are refused | an ordinary edit |
| An interrupted `apply` blocks every later one in the workspace | `scia recovery status` names the commands; the choice is the user's |
