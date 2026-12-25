# What scia took from CodeScout

Cases to test, and no code. [CodeScout](https://github.com/mareurs/codescout) is under the MIT licence, which asks for
its notice only with copies of its code, so scia owes none and ships none, and `Cargo.lock` has none of its crates.

The list C01 to C09 is that of the [task](scia-codescout-integration.md), made on CodeScout 0.15.0, commit
`f7695708e093868d59ba32de04648d6994a76568`. The files and functions it names exist there. The tests were written from the
words of the task, not from CodeScout's source; scia and its backend had the algorithms already, so each task
began with the missing test, and the code changed only where one failed.

| Task | Status | New regression tests | What they found |
|---|---|---|---|
| C01, names and ambiguity | algorithm only | `the_order_of_the_servers_answers_changes_nothing`, `two_symbols_of_one_name_without_ranges_stay_two` | **a defect**: of two symbols of one name in one place, or without ranges, `find` dropped one, and the server's order decided which |
| C02, trustworthy ranges | algorithm only | `a_symbol_known_by_its_location_is_found_but_not_read_or_edited`, `a_range_that_is_not_in_the_file_refuses_the_whole_command` | nothing |
| C03, search and filters | algorithm only | `find_filters_and_cuts_before_it_opens_a_file`, `an_outline_asks_the_server_once`, `a_search_that_failed_is_no_empty_list` | nothing |
| C04, references with context | algorithm only | `many_references_in_one_file_cost_no_more_than_one`, `a_cut_list_of_references_tells_the_total_or_that_it_is_unknown` | nothing |
| C05, bounded output | algorithm only | `each_part_of_inspect_fails_alone`, `no_answer_is_longer_than_its_limit`, `no_refusal_is_longer_than_its_limit` | **two defects**: a refusal ignored `--max-output-bytes` (28 KB at a limit of 1024), and a place gone from a changed file was called the caller's mistake (`invalid_source_position`, exit code 2) instead of `source_changed`, 5 |
| C06, edits | algorithm only | `edits_reach_the_named_one_of_methods_with_the_same_name`, `neighbours_in_a_windows_file_with_wide_characters_keep_their_bytes`, `an_apply_killed_between_two_files_is_rolled_back`; lspctl: `preview_edit_refuses_ranges_the_text_does_not_have`, `expired_preview_is_refused_at_apply` | nothing |
| C07, clients that share an Owner | algorithm only | `a_client_sees_what_another_client_or_program_wrote`, `what_a_client_prepared_before_another_clients_apply_is_refused`, `a_write_to_a_file_nobody_opened_is_found_or_not_ruled_out`, `answers_during_applies_are_about_one_state_of_the_file` | nothing new; the last but one pins the known limit of [files nobody opened](acceptance.md#files-changed-behind-the-servers-back) |
| C08, references the server left out | skipped | a probe of rust-analyzer 1.102.0-nightly (2026-12-05), no test | nothing to verify with: `references` and `incomingCalls` gave the same places for a function used in 8, and both left out the call inside a macro's body. A `refs --verify` would confirm a list with its own source |
| C09, call graph | algorithm only | `callers_are_listed_by_level_and_each_is_asked_about_once`, `a_wide_call_graph_costs_a_bounded_number_of_questions`, `a_caller_that_a_macro_names_is_listed_and_not_followed`, `a_function_that_took_the_place_of_a_caller_is_not_taken_for_it`, `callers_are_not_followed_into_a_file_that_changed`, `calls_go_up_to_the_callers_and_down_to_what_is_called`; lspctl: `a_call_hierarchy_item_goes_back_to_the_server_as_it_came` | a gap in lspctl: it had no call hierarchy. Added to its library, and the command is `scia calls` |

## Never

| Of CodeScout | Why not |
|---|---|
| `apply_text_edits`, `do_rename` | tolerant offsets, lost CRLF, and files written one after another with a best-effort way back; in scia only lspctl writes |
| the multiplexer, the server manager, the daemon | lspctl's Owner does this work |
| the walk over all files and the Tree-sitter fallback | cost what scia is there to save, and guess what the server knows |
