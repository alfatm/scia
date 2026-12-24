# What scia took from Leta

Ideas, and no code. [Leta](https://github.com/andreasjansson/leta) is under the MIT licence, which asks for its notice
only with copies of its code, so scia owes none and ships none.

## What this rests on

The list of algorithms, L01 to L11, is that of the [audit](scia-audit-leta.md), made on Leta 0.13.0, commit
`28d236635ccc1e8a5e3b62d7840f99e8288879c2`. Here scia's source was compared with what the audit says of each one.

It was **not** compared with Leta's own source: the audit names no copy on the build machine. That no code was copied
therefore rests on three things: scia's types and results differ from what the audit describes, as the tables say; none
of the Leta functions it names is in scia; and neither the source nor the history mentions a copy. A comparison of the
two texts is still to be made by someone with Leta 0.13.0 at hand. If it finds copied code, the notice goes to
`third_party/leta-LICENSE` and into the release archive.

## In the MVP

"Algorithm only" means that scia does what the audit recommends, in code of its own.

| Audit | Decision | In scia | Regression tests | Reason |
|---|---|---|---|---|
| L01, nested and flat symbols in one list | algorithm only | `src/symbols.rs` | `nested_symbols_come_in_pre_order_with_their_ancestors`, `flat_symbols_are_locations_only`, `an_unreadable_symbol_refuses_the_whole_answer` | Leta keeps lines and the direct container; an edit needs exact ranges and every ancestor. A flat symbol is never taken for a definition. |
| L02, qualified names | algorithm only | `src/symbols.rs`, `src/resolve.rs` | `one_method_name_in_two_impls_needs_its_type`, `inherent_and_trait_impls_of_one_type_stay_ambiguous`, `impl_blocks_name_their_implementing_type`, `an_ambiguous_name_is_refused_with_its_candidates` | Leta prefers some kinds when several symbols match; scia refuses, because a guess could edit the wrong one. |
| L02, the shortest unambiguous name | skipped | | | The refusal lists each candidate with its full path, file and line, and `read` gives a locator; a shorter name would have to be proven unique in the whole workspace. |
| L03, filter, remove duplicates, limit | algorithm only | `src/commands.rs`, `src/symbols.rs` | `rank_orders_exact_before_prefix_before_substring`, `find_keeps_symbols_of_the_same_name_apart`, `find_in_one_file_is_complete` | The candidates come from the language server's own search. |
| L03, regular expressions, text prefilter, files by language | skipped | | | A prefilter misses names that are not in the text, such as those a macro makes, and a walk over all files costs what scia is there to save. |
| L04, the source of a definition; the definition around a place | algorithm only | `src/text.rs`, `src/commands.rs`, `src/navigation.rs` | `read_gives_the_exact_bytes`, `a_crlf_line_ends_before_its_carriage_return`, `the_enclosing_symbol_is_the_innermost_one_that_holds_the_whole_range` | Leta cuts whole lines and guesses an end by counting brackets; a replacement needs the exact bytes. |
| L04, lines of context around a definition | skipped | | | `read` answers with the definition alone, whose bytes its locator stands for. |
| L05, locations, their order and limit | algorithm only | `src/navigation.rs` | `every_location_shape_is_read_and_nothing_is_guessed`, `refs_give_the_exact_places_of_one_symbol_only`, `grouping_stops_at_twenty_files_and_says_so`, `a_definition_outside_the_workspace_is_named_and_not_opened` | The questions go through lspctl. Files outside the workspace are named and not read, and what could not be read is marked. |
| L06, compact output, known and unknown totals | algorithm only | `src/output.rs` | `compact_is_one_line_per_item_and_marks_what_is_missing`, `compact_references_have_a_count_and_a_line_each`, `a_list_is_cut_to_the_most_entries_that_fit` | Bytes are limited as well as items, neither can be unlimited, and a cut is always named. |

## After the MVP

| Audit | Decision | Reason |
|---|---|---|
| L07 call hierarchy, L08 type hierarchy, L09 call graph | skipped | Not in the MVP. |
| L10 moving files | skipped | Not in the MVP, and Leta writes the files itself; in scia only lspctl writes. |
| L11 settings of single language servers | skipped | Not in the MVP; servers are configured in lspctl. |

## Never

Leta's daemon, LSP client, cache, index and edit engine, and its crates as dependencies: lspctl does this work, and the
audit gives the reasons in its section 20.4. None of Leta's crates is in `Cargo.lock`.
