#!/bin/sh
set -eu

if ! cargo mutants --version >/dev/null 2>&1; then
    echo "install cargo-mutants 27.1.0 before running targeted mutations" >&2
    exit 2
fi

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-0}"
export CARGO_PROFILE_TEST_DEBUG="${CARGO_PROFILE_TEST_DEBUG:-0}"
run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"

selected_mutations=" $* "
available_mutations=" url-policy mcp-scope mcp-table-allowlist mcp-response-budget mcp-cell-truncation telegram-entity-offsets memory-classification worker-supervision media-download media-attachments media-timeout http-timeout chat-read-contracts emoji-unicode router-order report-callback spam-review-callback risk-captcha-callback manual-moderation-parsing html-escape-truncate agent-runtime-scheduler "
for requested in "$@"; do
    case "$available_mutations" in
        *" $requested "*) ;;
        *)
            echo "unknown mutation group: $requested" >&2
            exit 2
            ;;
    esac
done

should_run() {
    name=$1
    if [ "$#" -eq 0 ] || [ "$selected_mutations" = "  " ]; then
        return 0
    fi
    case "$selected_mutations" in
        *" $name "*) return 0 ;;
        *) return 1 ;;
    esac
}

run_mutations() {
    name=$1
    file=$2
    pattern=$3
    timeout=$4
    shift 4
    if ! should_run "$name"; then
        return 0
    fi
    report_dir="target/mutants/${name}-${run_id}"
    if [ -e "$report_dir" ]; then
        echo "refusing to overwrite existing mutation report: $report_dir" >&2
        exit 2
    fi
    if [ -e mutants.out ]; then
        echo "refusing to overwrite existing cargo-mutants output: mutants.out" >&2
        exit 2
    fi
    echo "mutation area: $name"
    status=0
    cargo mutants \
        "$@" \
        --in-place \
        --file "$file" \
        --re "$pattern" \
        --baseline skip \
        --timeout "$timeout" \
        --cargo-test-arg=--lib || status=$?
    mkdir -p target/mutants
    if [ -d mutants.out ]; then
        mv mutants.out "$report_dir"
    else
        mkdir -p "$report_dir"
        printf '%s\n' "cargo mutants exited $status without mutants.out" > "$report_dir/runner-error.txt"
    fi
    if [ -f "$report_dir/outcomes.json" ]; then
        python3 - "$report_dir/outcomes.json" <<'PY'
import collections
import json
import sys

outcomes = json.load(open(sys.argv[1], encoding="utf-8"))["outcomes"]
counts = collections.Counter(item["summary"] for item in outcomes)
for status in ("CaughtMutant", "MissedMutant", "Timeout", "Unviable", "Skipped"):
    print(f"  {status}: {counts[status]}")
PY
    fi
    if [ "$status" -ne 0 ]; then
        echo "mutation area $name failed; see $report_dir" >&2
        exit "$status"
    fi
    if [ ! -s "$report_dir/caught.txt" ]; then
        echo "mutation area $name caught no mutants; see $report_dir" >&2
        exit 1
    fi
    echo "mutation area $name completed; outcome counts are listed above and retained in $report_dir"
}

# Each range has a production counterexample oracle in the lib test suite.
run_mutations url-policy src/features/search/mcp.rs \
    'replace is_safe_fetch_url -> bool with (true|false)' \
    120
run_mutations mcp-scope src/features/chat_read_api/query.rs \
    'validate_scope_filters' \
    120
run_mutations mcp-response-budget src/features/chat_read_api/query.rs \
    'sanitize_rows_within_budget' \
    120 \
    --cargo-test-arg=response_budget
run_mutations mcp-cell-truncation src/features/chat_read_api/query.rs \
    'selection' \
    120 \
    --cargo-test-arg=all_supported_selection_types_keep_truncation_rules
run_mutations telegram-entity-offsets src/telegram/entities.rs \
    'utf16_range' \
    120 \
    --cargo-test-arg=generated_utf16_entity_ranges_match_unicode_scalar_boundaries
run_mutations memory-classification src/features/memory/service.rs \
    'classify_error' \
    120
run_mutations worker-supervision src/features/jobs/worker.rs \
    'WorkerSupervisor::record_exit' \
    120
run_mutations media-download src/mcp/tools/media.rs \
    'download_bounded' \
    180
run_mutations media-attachments src/mcp/tools/media.rs \
    'retrieve_attachments' \
    180
run_mutations media-timeout src/mcp/tools/media.rs \
    'download_with_timeout' \
    180
run_mutations http-timeout src/mcp/rmcp_http.rs \
    'enforce_request_timeout_with' \
    120
run_mutations chat-read-contracts src/features/chat_read_api/service.rs \
    'page_metadata|map_search_page_rows|map_rows' \
    60 \
    --cargo-test-arg=chat_read_mapping_keeps_author_page_and_transcript_fields

# These emoji invariants only compile with the opt-in feature; keep their
# mutation run isolated from the default workspace feature set.
run_mutations emoji-unicode src/features/emoji_analysis.rs \
    'grapheme_indices|is_default_ignorable|canonical_emoji' \
    180 \
    --no-default-features \
    --features emoji

# Callback parsers are an auth-adjacent surface (moderator actions): the
# generated grammar properties above are their mutation oracle. Each parser
# is mutated in its own file/group so a timeout in one cannot mask another.
run_mutations report-callback src/features/reports/mod.rs \
    'parse_callback' \
    120 \
    --cargo-test-arg=generated_callback
run_mutations spam-review-callback src/features/spam_review.rs \
    'parse_callback' \
    120 \
    --cargo-test-arg=generated_callback
run_mutations risk-captcha-callback src/features/risk_captcha.rs \
    'parse_callback_data' \
    120
run_mutations manual-moderation-parsing src/features/manual_moderation/types.rs \
    'parse_compound_duration|parse_targets|parse_command' \
    120 \
    --cargo-test-arg=manual_moderation::types::tests
run_mutations html-escape-truncate src/telegram/html.rs \
    'escape|truncate_text|is_safe_len' \
    120 \
    --cargo-test-arg=generated_
run_mutations agent-runtime-scheduler crates/agent-runtime/src/scheduler.rs \
    'schedule_batches' \
    120 \
    --package agent-runtime

# cargo-mutants' generated replacement for the table lookup is unviable
# because CatalogTable intentionally has no Default. Test the semantic bypass
# with a reversible source mutation instead.
if should_run mcp-table-allowlist; then
    sh scripts/run_table_allowlist_mutation.sh
fi

# Handler has no Default, so cargo-mutants cannot build a branch-order mutant.
# The explicit script swaps the two production branches and requires failure.
if should_run router-order; then
    sh scripts/run_router_order_mutation.sh
fi
