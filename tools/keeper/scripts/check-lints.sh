#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

# Lints that still have hits in older keeper code; remove one per cleanup PR.
PENDING=(
  missing_docs missing_debug_implementations
  clippy::missing_errors_doc clippy::missing_panics_doc clippy::doc_markdown
  clippy::doc_comment_double_space_linebreaks clippy::map_unwrap_or clippy::unwrap_used
  clippy::print_stdout clippy::print_stderr clippy::as_conversions clippy::redundant_clone
  clippy::exhaustive_enums clippy::fn_params_excessive_bools clippy::cast_possible_truncation
  clippy::cast_lossless clippy::unnecessary_debug_formatting
  clippy::redundant_closure_for_method_calls clippy::redundant_closure
  clippy::multiple_unsafe_ops_per_block clippy::undocumented_unsafe_blocks
  clippy::too_many_lines clippy::uninlined_format_args clippy::manual_inspect
  clippy::needless_pass_by_value clippy::assert_is_empty clippy::unnested_or_patterns
  clippy::case_sensitive_file_extension_comparisons clippy::needless_range_loop
  clippy::match_same_arms clippy::if_not_else clippy::ref_option clippy::single_match_else
  clippy::manual_assert_eq clippy::single_char_pattern clippy::similar_names
)
allow=()
for l in "${PENDING[@]}"; do allow+=(-A "$l"); done

cargo clippy --all-targets --all-features -- -D warnings "${allow[@]}"

if grep -rnE '#!?\[allow\((dead_code|unused)' src tests; then
  echo "error: dead_code and unused must be fixed, not allowed" >&2
  exit 1
fi

cargo machete
