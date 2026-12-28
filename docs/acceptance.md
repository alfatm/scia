# Acceptance of the MVP

The state on 2026-12-25, with lspctl `cc8a23c`, against sections 7.1 and 8 of the
[MVP plan](scia-mvp-plan.md).

The tests named here were read, to see that they exist and prove what is claimed; **they were not run one by one for this document**, but scia's whole suite is green at this commit and lspctl's at its own.
"By hand" is a command that was run for it. A test of lspctl runs against that project's fake server, never against a
real one, and scia inherits what it proves only through the pin.

## T01 to T18

Tests without a prefix are in scia (`tests/cli.rs` and `tests/projects.rs` against a real rust-analyzer, `tests/fake.rs` against a server that
answers what a test tells it, or the unit tests); "lspctl:" marks those
of the backend.

| ID | Demand | Proof | Gap |
|---|---|---|---|
| T01 | exact, nested and equal names; ambiguity is refused | `find_gives_the_whole_definition_of_an_exact_name`, `find_keeps_symbols_of_the_same_name_apart`, `outline_lists_paths_and_depths_in_source_order`, `an_ambiguous_name_is_refused_with_its_candidates`, `two_definitions_that_only_a_locator_tells_apart_can_both_be_named` | none |
| T02 | flat symbols, Unicode, CRLF, end of file; no edit without an exact range | `flat_symbols_are_locations_only`, `read_gives_the_exact_bytes`, `a_range_that_cannot_be_trusted_is_refused`, `columns_after_wide_characters_count_in_the_negotiated_encoding`, `the_end_of_file_is_on_a_new_line_only_after_a_final_newline`, `edits_keep_every_other_byte`, `a_symbol_known_by_its_location_is_found_but_not_read_or_edited`, `a_range_that_is_not_in_the_file_refuses_the_whole_command` | none |
| T03 | definition and uses, equal names, the enclosing symbol, honest metadata | `refs_give_the_exact_places_of_one_symbol_only`, `refs_can_name_the_symbol_and_the_line_of_each_use`, `a_type_name_reads_the_struct_alone` | none |
| T04 | declaration, type definition, implementations | `navigation_goes_between_a_trait_and_its_implementations`, `a_position_names_the_occurrence_that_stands_there`, `an_implementation_names_the_file_of_a_type_that_is_defined_elsewhere`, `every_location_shape_is_read_and_nothing_is_guessed` | none |
| T05 | diagnostics by symbol, before and after an edit; stale is never clean | `diagnostics_follow_the_file_on_disk`, `only_a_settled_server_that_saw_these_bytes_is_fresh`, `compact_never_shows_missing_diagnostics_as_none`, `each_part_of_inspect_fails_alone` (diagnostics `stale` and `unknown`, in `inspect`) | none |
| T06 | a preview writes nothing, the apply writes exactly it | `a_replacement_is_previewed_then_written_exactly_once`, `insertions_stand_on_lines_of_their_own` | none |
| T07 | a rename over several files; an unknown target is refused | `a_rename_reaches_every_file_that_uses_the_symbol`, `a_rename_that_cannot_be_trusted_is_refused` | none |
| T08 | safe delete | `an_unused_definition_is_deleted_with_its_lines`, `what_something_may_still_use_is_not_deleted`; for TypeScript and Svelte in `tests/languages.rs` | that nothing uses it is likely, not proven, and the answer says so (`delete_scope`) |
| T09 | a file changed between read, preview and apply | `an_edit_of_a_text_that_was_not_read_is_refused`, `a_preview_does_not_outlive_its_files_or_its_server`, `a_rename_that_cannot_be_trusted_is_refused` | none |
| T10 | corrupt, expired or foreign preview; a repeated apply | `a_preview_of_another_workspace_is_refused`, `a_replacement_is_previewed_then_written_exactly_once`; lspctl: `tampered_preview_is_refused_at_apply`, `records_of_another_workspace_are_refused`, `expired_preview_is_refused_at_apply` | none |
| T11 | an interrupted apply, and the way out | `an_apply_killed_before_it_wrote_needs_only_a_new_preview`, `an_apply_killed_while_it_wrote_can_be_settled_as_it_advises`, `an_apply_killed_between_two_files_is_rolled_back`, `an_answer_that_cannot_be_written_is_not_lost_in_silence` | none |
| T12 | paths, symlinks, other workspaces, denied trust | `files_outside_the_workspace_are_refused`, `a_link_out_of_the_workspace_is_never_written_through`, `doctor_leaves_the_trust_in_a_project_to_the_user`; lspctl: `symlink_out_of_the_workspace_is_refused`, `trust_administration_preserves_all_grant_digest_and_denials` | that a query or an edit starts no server without trust is proven for `doctor --start` only; a **denied** trust only by a unit test of the advice, `a_trust_refusal_becomes_the_command_the_backend_asks_for` |
| T13 | a dead or silent Owner, oversized messages, scia as its own Owner | `a_command_that_writes_nothing_ends_at_its_time_limit`, `backend_failures_keep_their_class`; every test in `tests/cli.rs` runs without `lspctl` in `PATH`; lspctl: `killed_owner_ends_the_request_it_holds_with_uncertain_delivery`, `invalid_answers_end_a_dispatched_request_with_uncertain_delivery`, `oversized_answer_fails_its_query_and_keeps_the_owner`, `unregistered_program_starts_no_owner` | scia's own time limit is tested with a record that blocks, not with an Owner that hangs |
| T14 | 1, 4 and 8 clients, one or several worktrees | `clients_that_start_together_share_one_owner`, `a_git_worktree_is_its_own_workspace`; lspctl: `clients_arriving_together_are_all_answered_by_one_owner`, `cold_worktrees_are_answered_by_their_own_owners`, `client_that_is_not_admitted_waits_until_its_deadline`; measured: 1300 warm commands of 1, 4 and 8 clients and 400 in four worktrees, three times, with no failure ([performance.md](performance.md#several-clients)) | none |
| T15 | `inspect`: one resolution, partial and unsupported parts, limits | `inspect_answers_everything_with_one_resolution`, `inspect_gives_up_references_then_diagnostics_then_source`, `grouping_stops_at_twenty_files_and_says_so`, `each_part_of_inspect_fails_alone`, `many_references_in_one_file_cost_no_more_than_one`, `no_answer_is_longer_than_its_limit`, `no_refusal_is_longer_than_its_limit` | none |
| T16 | a real agent in a worktree, from find to the project's checks | not a test, but trials on a clone of lspctl. Claude Code in a git worktree, on commit `ff2b7e2`: `doctor`, `find`, `inspect`, `rename` of one of several functions of the same name, `replace`, two applies, `cargo check` green, the diff read by hand and right; 10 turns, 32 s. On an earlier build Claude Code and OpenCode each did a rename and an insertion | the later 45 runs are in [performance.md](performance.md#agents-with-scia-lspctl-and-serena); two agents at once in two worktrees are [there](performance.md#two-agents-at-once-in-two-worktrees) too. Inside T3 Code, an agent in a worktree of its own: `inspect`, `rename` with a use inside `json!`, `replace`, two applies, `cargo check` green. The first try there failed and showed that a project that is not loaded was called ready, which is fixed |
| T17 | the pin, and an Owner of another build | `version_needs_no_workspace_and_backend_takes_only_its_groups` (the binary's backend is the pinned commit), `an_owner_of_another_build_is_to_be_stopped`; lspctl: `owner_of_another_build_is_refused_until_it_is_restarted` | the refusal is not run through scia |
| T18 | another git commit, new and deleted files, a restarted Owner | `a_locator_is_stale_after_an_edit`, `a_preview_does_not_outlive_its_files_or_its_server` (the locator works again on the same bytes, the preview does not); by hand: after `git checkout` of a branch that changed the file, its locator is `stale_locator`, and works again back on the first branch | **a new or changed file that scia never opened can stay unknown to the server, without a warning** (below); `a_write_to_a_file_nobody_opened_is_found_or_not_ruled_out` pins what is promised: such an answer never claims to be complete |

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

## Several projects and worktrees

MP-T01 to MP-T06 of the [task](scia-multi-project.md); the tests are in `tests/projects.rs`. MP-T07 and MP-T08 came after the MVP.

| ID | Proof | What it found |
|---|---|---|
| MP-T01 | `every_way_to_a_root_is_one_workspace`, `a_git_worktree_is_its_own_workspace` | nothing |
| MP-T02 | `clients_that_start_together_share_one_owner` | nothing |
| MP-T03, MP-T06 | `projects_asked_at_once_answer_from_their_own_files`; two Claude Code agents at once | **a defect**: a command on a server that had just started could answer "nothing found" without a warning. Fixed: [the server itself says when it is done](backend-contract.md#the-state-before-a-question) |
| MP-T04 | `a_locator_of_another_project_is_refused`, `a_rename_never_leaves_a_workspace_inside_a_larger_one`, `a_preview_is_refused_after_a_checkout_in_its_worktree` | nothing |
| MP-T05 | `an_owner_that_is_killed_takes_no_other_project_with_it`, `a_workspace_that_was_moved_or_deleted_is_not_found` | **a defect** in lspctl: a project put at the path of a moved one was answered from the files of the old. Fixed in the fork |
| MP-T07 | `one_find_answers_for_each_workspace_from_its_own_files`, `a_workspace_that_fails_costs_no_other_its_answer`, `only_find_takes_several_workspaces_and_none_is_dropped_in_silence`, `workspaces_share_a_limit_in_turn`, `several_workspaces_fit_one_budget` | that clap keeps only one side of `--workspace` when it stands both before and after the command's name; such a line is refused now. lspctl needed no change: its `Backend`s share no state |
| MP-T08, Rust | `a_dependency_in_another_repository_is_followed_and_never_changed`, `a_rename_never_leaves_a_workspace_inside_a_larger_one` (two crates of a Cargo workspace, one server) | nothing |
| MP-T08, TypeScript and Svelte | `tests/languages.rs`: one repository with Rust, two TypeScript projects and a component | **defects**: a name was looked for with the default server alone; TypeScript servers did not know projects nobody had opened, and one said that there is nothing; a rename could not reach into components. [All solved](backend-contract.md#typescript-and-svelte) in scia and the fork |

Two OpenCode agents at once are in [performance.md](performance.md#two-agents-at-once-in-two-worktrees).

## Definition of done

| Item of the plan | State |
|---|---|
| Formatting, clippy, release build with `--locked` | pass, run for this document |
| Tests with `--locked`; the tests of the original lspctl | pass here |
| Pinned dependency and protocol, one executable | yes: the binary answers with `PATH=/usr/bin:/bin`, where there is no `lspctl` |
| A real Rust workflow | by hand with the packed binary on the fixture: `doctor --start`, `find`, `read`, `replace`, `apply`, `receipt show`, `rename`, `apply`, then `cargo check --tests` passes |
| Required fixtures; writes only by the backend, with recovery; unsupported and blocked made plain | yes, but for the gaps in the table above |
| Worktree isolation, trust, limits, warm reuse | yes: T12 to T15 and the measurements |
| Cancellation | a time limit ends every command but `apply`. A signal to scia itself is tested for `apply` only |
| Budgets checked | measured; **one is missed**, the building of an answer from 1000 references, which the owner accepted, and those that compare with Serena are met over all runs but not in each task ([performance.md](performance.md#agents-with-scia-lspctl-and-serena)) |
| `backend-contract.md`, `reuse-leta.md`, skills | present; the contract names the pinned commit |
| Compatibility matrix | [compatibility.md](compatibility.md) |
| A status for every requirement, and a proof for what is built | [requirements.md](requirements.md) |
| Licences, notices, licence audit, checksum | yes: the release script writes them, and refuses a crate with a licence it does not know |
| Offline start with server and dependencies installed | commands here ran with cargo offline; the packed binary of an earlier commit found, read and edited in a network namespace with nothing but a loopback |
| Nothing pushed or published without the owner | the owner allowed the push of the two branches |

## Known limitations

| What a user meets | What to do |
|---|---|
| A file created or changed by another program can be missing from `find` and `refs` (above) | `scia outline FILE` on it and on the file that declares it, or `scia backend session stop --workspace . --server NAME`; do not take an empty list as proof |
| Only the servers for Rust, TypeScript and Svelte have been tried, on Linux, and on Windows only [under wine](compatibility.md#platforms) | others may work through lspctl; nothing here vouches for it |
| `refs` and `rename` reach what the server knows. For Rust the lines it does not know are shown apart (`unresolved_uses`); names in doc links and strings, which only `rename` lists (`old_name_in_text`), those a macro puts together, code a build script writes and doctests in Markdown are not | `rg -w NAME`, and the project's build after an apply |
| `diagnostics` are rust-analyzer's own checks, and `diagnostics --all` is refused | `cargo check` |
| The first command waits for the index: 2 s on a tiny crate, 3 to 6 s on lspctl | `scia doctor --start` first; raise `--timeout` on a large workspace |
| Each worktree, and each different environment, has an Owner and a language server of its own, of 0.7 to 1.5 GiB here | keep the environment the same; stop sessions that are done |
| A name without `--file` costs three more round trips, 6 to 8 ms | give `--file` when it is known |
| `--workspace DIR` takes `DIR` as the root, although its repository begins further up: another Owner and server, uses outside are `external`, and a rename that reaches them is refused | leave the option out to work on the whole repository |
| `project_not_loaded`: the server could not load the project, for example in a new worktree whose tool configuration is not trusted | make `cargo metadata` work there, then `scia backend session stop --workspace . --server NAME` |
| Files over 8 MiB, and those that are not UTF-8, are refused | an ordinary edit |
| An interrupted `apply` blocks every later one in the workspace | `scia recovery status` names the commands; the choice is the user's |
