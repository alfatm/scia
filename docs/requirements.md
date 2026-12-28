# The 53 requirements

What became of each requirement of [section 2 of the specification](scia-spec.md), on 2026-12-25. Priorities are those of its
section 7. The MVP is not the whole catalogue: a P1 or P2 that is open does not block it.

| Status | Meaning |
|---|---|
| done | works for Rust, and unless [compatibility](compatibility.md) says otherwise for TypeScript and Svelte; and the proof named here passes |
| part | the part the MVP needs works; the last column says what is missing |
| open | not built |
| delegated | left to the agent or its tools on purpose |
| out | not planned |

## Reading and navigation

| ID | Priority | Status | Proof | What is missing |
|---|---|---|---|---|
| SYM-01 | P0 | done | `find_keeps_symbols_of_the_same_name_apart`, `find_filters_and_cuts_before_it_opens_a_file`, `rank_orders_exact_before_prefix_before_substring` | no filter by language |
| SYM-02 | P0 | done | `an_ambiguous_name_is_refused_with_its_candidates`, `a_locator_is_stale_after_an_edit` | |
| SYM-03 | P0 | done | `outline_lists_paths_and_depths_in_source_order` | |
| SYM-04 | P0 | part | `read_gives_the_exact_bytes` | no modes for the signature, the comments or the body alone; `hover` gives the signature |
| SYM-05 | P0 | part | `navigation_goes_between_a_trait_and_its_implementations`, `a_position_names_the_occurrence_that_stands_there`, `a_symbol_beside_a_position_must_stand_there` | no search by a text anchor, only `--position` |
| SYM-06 | P0 | done | `hover_gives_the_signature`, and the test of SYM-05 for `type-definition` | |
| SYM-07 | P0 | done | the test of SYM-05 | |
| SYM-08 | P0 | done | `refs_give_the_exact_places_of_one_symbol_only`, `refs_can_name_the_symbol_and_the_line_of_each_use` | reads, writes and calls are not told apart: the server does not say |
| SYM-09 | P1 | done | `calls_go_up_to_the_callers_and_down_to_what_is_called`, `callers_are_listed_by_level_and_each_is_asked_about_once` | calls in macro bodies and outside functions, which the server leaves out |
| SYM-10 | P1 | open | | type hierarchy |
| SYM-11 | P1 | open | | `calls --depth` and `refs` give the material |
| SYM-12 | P1 | part | `a_definition_outside_the_workspace_is_named_and_not_opened` | the file outside is named, not read |
| SYM-13 | P1 | done | `a_name_is_found_in_every_language_before_any_file_was_opened`, `uses_are_found_in_projects_that_were_not_opened`, `a_rename_in_typescript_reaches_into_svelte` | |

## Diagnostics and editing

| ID | Priority | Status | Proof | What is missing |
|---|---|---|---|---|
| DIA-01 | P0 | done | `diagnostics_follow_the_file_on_disk`, `workspace_diagnostics_are_refused_and_not_empty` | the whole workspace, which rust-analyzer does not support |
| DIA-02 | P0 | done | `inspect_answers_everything_with_one_resolution` | none in the symbols that use it |
| DIA-03 | P1 | done | `an_apply_tells_which_diagnostics_it_added_and_removed`, `an_apply_is_told_whatever_becomes_of_the_diagnostics`, `an_apply_names_the_errors_where_the_changed_symbol_is_used` | for Rust the files that the apply did not change; files that use a changed type by way of a third |
| DIA-04 | P1 | part | `an_offer_of_the_server_becomes_a_preview`, `an_action_is_done_only_when_all_it_does_is_shown` | actions that change several files |
| EDIT-01 | P0 | done | `a_rename_reaches_every_file_that_uses_the_symbol`, `a_rename_that_cannot_be_trusted_is_refused`, `a_rename_names_the_text_that_keeps_the_old_name` | |
| EDIT-02 | P0 | done | `a_replacement_is_previewed_then_written_exactly_once`, `edits_keep_every_other_byte` | |
| EDIT-03 | P0 | done | `insertions_stand_on_lines_of_their_own` | |
| EDIT-04 | P1 | part | `an_unused_definition_is_deleted_with_its_lines`, `what_something_may_still_use_is_not_deleted`; in scripts `an_unused_definition_of_a_script_is_deleted_with_its_comment`, `what_a_script_may_still_use_is_shown_before_it_is_deleted`, `what_is_used_out_of_sight_of_a_script_is_not_deleted`, `a_definition_in_a_component_is_deleted` | the uses are not looked for again at the apply, so one written after the preview is found by the build only; what is `pub` in Rust is always refused |
| EDIT-05 | P1 | open | | |
| EDIT-06 | P1/P2 | open | | |
| EDIT-07 | P2 | part | the first test of DIA-04 | extraction and inlining within one file only; no move, no change of a signature, no rename of files |
| EDIT-08 | P1 | open | | |
| SAFE-01 | P0 | done | `a_replacement_is_previewed_then_written_exactly_once`, `a_long_diff_is_cut_and_shown_whole_by_the_command_it_names` | |
| SAFE-02 | P0 | done | the same; lspctl: `apply_refuses_a_file_changed_after_the_preview` | |
| SAFE-03 | P0 | done | `an_apply_killed_between_two_files_is_rolled_back`, `an_apply_killed_while_it_wrote_can_be_settled_as_it_advises` | |
| SAFE-04 | P0 | done | `a_preview_does_not_outlive_its_files_or_its_server`, `a_link_out_of_the_workspace_is_never_written_through` | the guard covers the files of an edit, not the freshness of the whole index |

## Files and workflow

| ID | Priority | Status | Proof | What is missing |
|---|---|---|---|---|
| FS-01, FS-02, FS-03 | delegated, P2 | delegated | | `rg` and the agent's own tools |
| FS-04, FS-05 | delegated, P2 | delegated | | the agent's own edits |
| WF-01 | P1 | done | `every_way_to_a_root_is_one_workspace` | no active project on purpose: every command names its own |
| WF-02 | P2 | part | `one_find_answers_for_each_workspace_from_its_own_files` | `find` only; roots are given, not registered |
| WF-03 | P1 | part | `doctor_without_configuration_gives_the_text_to_write` | readiness only, nothing about builds or conventions |
| WF-04 | delegated | delegated | | |
| WF-05 | delegated | delegated | | |
| WF-06 | P1 | done | `schema_lists_the_commands_and_describes_one`, `every_command_in_the_texts_is_one_scia_takes` | |
| WF-07 | P1 | part | `later_commands_reuse_the_owner` | sessions through `scia backend session`, times with `--timings`; no resource figures |

## Composition and environment

| ID | Priority | Status | Proof | What is missing |
|---|---|---|---|---|
| SYS-01 | P0 for `inspect` | done | `inspect_answers_everything_with_one_resolution`, `each_part_of_inspect_fails_alone` | a graph of queries, P2 |
| SYS-02 | P0 | part | `no_answer_is_longer_than_its_limit`, `a_small_budget_gives_a_valid_answer_marked_as_cut`, `the_pages_of_a_long_answer_add_up_to_all_of_it` | no `--fields` |
| SYS-03 | P0 | done | `many_references_in_one_file_cost_no_more_than_one`, `later_commands_reuse_the_owner` | |
| SYS-04 | P0 | done | `clients_that_start_together_share_one_owner`, `answers_during_applies_are_about_one_state_of_the_file`; lspctl: `client_that_is_not_admitted_waits_until_its_deadline` | |
| SYS-05 | P1 | done | the tests of lspctl's `owner_lifecycle`; scia passes `backend session` on | |
| SYS-06 | P1 | done | `setup_makes_scia_ready_for_all_projects_in_one_step`, `what_setup_writes_is_all_that_the_three_languages_need`, `doctor_names_each_problem_of_a_server_and_starts_none`, `doctor_leaves_the_trust_in_a_project_to_the_user` | |
| SYS-07 | P1 | part | `the_skill_goes_where_each_client_looks` | no target for Pi |
| SYS-08 | P2 | part | `an_mcp_client_reads_renames_and_writes`, `a_client_is_told_of_the_mcp_server_by_its_own_command`, `code_in_the_repl_asks_scia_and_keeps_its_variables`, `an_edit_in_the_repl_is_written_only_after_it_was_shown` | the names and schemas of Serena (levels B, C) |
| SYS-09 | P1 | done | lspctl as a library; `every_command_defines_its_result_and_explains_its_arguments` | |
| SYS-10 | P1; Rust P0 | part | [compatibility](compatibility.md) | languages other than Rust, TypeScript and Svelte |
| SYS-11 | P1 | part | installed from the source by cargo and by mise, by hand | tested on Linux x86_64; Windows only under wine, macOS only built ([compatibility](compatibility.md#platforms)) |
| IDE-01 | P2 | out | | another backend |
