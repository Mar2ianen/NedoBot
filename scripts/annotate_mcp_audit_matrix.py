#!/usr/bin/env python3
"""Annotate the archived MCP checklist without converting missing evidence to pass."""

from __future__ import annotations

import csv
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "docs/MCP_AUDIT_MATRIX_SOURCE.csv"
SUPPLEMENT = ROOT / "docs/MCP_AUDIT_SUPPLEMENTAL_MATRIX.csv"
SECURITY_SUPPLEMENT = ROOT / "docs/MCP_AUDIT_MCP10_MATRIX.csv"
OUTPUT = ROOT / "docs/MCP_AUDIT_MATRIX.csv"
EXTERNAL_MISSING = {"db.read_text", "chat.count_word_occurrences"}


def result(row: dict[str, str]) -> tuple[str, str, str]:
    scope, target, scenario = row["scope"], row["target"], row["scenario"]
    if scope == "security":
        security_cases = {
            "M1001": ("VERIFIED", "src/features/chat_read_api/catalog.rs; src/mcp/tools/catalog.rs; tests/chat_db_mcp.rs::public_snapshot_schema_generated_invalid_filter_values_are_rejected", "The reviewed manifest controls the public view catalog; unknown table/column/filter values are rejected. Live snapshot-generated invalid filters exercise each described PostgreSQL type."),
            "M1002": ("VERIFIED", "tests/postgres_migrations.rs::assert_mcp_readonly_role_permissions", "The MCP role can select reviewed public views and execute the scope check, but cannot read base/private tables or delete from a base table."),
            "M1003": ("VERIFIED", "tests/chat_db_mcp.rs::mcp_readonly_pool_rejects_writes_and_serves_reads_afterward; src/mcp/bootstrap.rs::build_readonly_pool", "On an explicitly allowlisted disposable database, the production pool builder sets default_transaction_read_only, rejects temporary-table DDL, and remains usable for subsequent reads."),
            "M1004": ("VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Two disposable community instances contain cross-scope hostile rows; chat and generic DB tool routes return only configured-scope records across direct, context, thread, search, count, joins, and pagination cases."),
            "M1005": ("VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Two isolated MCP instances prove scope-local behavior for semantic lists, notes, and voice transcripts; existing foreign-scope markers are absent."),
            "M1006": ("VERIFIED", "src/mcp/server.rs::tests::get_media_tool_keeps_hidden_and_foreign_files_out_of_mcp", "Official MCP integration returns media only for the visible scoped message; hidden and foreign IDs fail without calling Telegram."),
            "M1007": ("VERIFIED", "tests/chat_db_mcp.rs::disposable_mcp_sensitive_structured_content_stays_private; tests/chat_db_mcp.rs::public_snapshot_service_event_payload_stays_private_across_mcp_reads; tests/chat_db_mcp.rs::public_snapshot_link_preview_metadata_stays_private_but_message_text_is_searchable", "Typed private payloads, service-event fields, preview metadata, raw JSON, file IDs, and hostile cross-scope content remain excluded from public projections while allowed text stays readable."),
            "M1008": ("VERIFIED", "src/mcp/rmcp_http.rs::tests::malformed_and_oversized_jsonrpc_http_bodies_are_rejected_and_service_recovers", "Malformed, deeply nested, and over-64-KiB JSON-RPC bodies are rejected, and the HTTP service accepts a subsequent valid request."),
            "M1009": ("VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp; docs/MCP_AUDIT_EXECUTION_2026-11-28.md", "Read-only before/after fingerprints and independent SQL oracles cover every exposed snapshot view and selected public/private projections; no source-snapshot writes are part of the audit."),
            "M1010": ("VERIFIED", "tests/chat_db_mcp.rs::postgres_pool_acquire_timeout_recovers_after_saturation; tests/chat_db_mcp.rs::timed_out_postgres_statement_recovers_readonly_pool; tests/chat_db_mcp.rs::timed_out_postgres_statement_does_not_starve_parallel_read_pool", "Disposable PostgreSQL tests cover acquire timeout, server-side statement timeout, pool recovery, and a concurrent fast read. These are bounded local tests, not a production load claim."),
            "M1011": ("PARTIAL", "src/mcp/tools/youtube_subtitles.rs::tests::isolated_provider_subprocess_cannot_reach_private_metadata_address; scripts/test_mcp_egress_sandbox.sh; deploy/nedonews-mcp/nedonews-mcp.service; src/mcp/tools/youtube_subtitles.rs::tests::rejects_invalid_hosts_before_starting_the_provider", "The reproducible bwrap network-namespace test invokes a provider subprocess for a valid YouTube URL and confirms its simulated redirect cannot reach 169.254.169.254; the tool returns only the generic redacted provider error. The checked-in systemd unit now denies IPv4 link-local, IPv6 link-local, and the IPv6 cloud metadata address while preserving loopback for the local embedding service. This policy is not deployed or runtime-tested; other private ranges remain deployment-specific, so full provider egress isolation remains partial."),
        }
        return security_cases.get(row["case_id"], ("NOT_RUN", "", "No security evidence mapped to this case."))
    if scope == "rich_block" and scenario == "canonical_roundtrip_and_projection":
        return (
            "VERIFIED",
            "src/telegram/rich_content.rs::tests::every_known_rich_block_has_a_canonical_fixture_and_safe_public_projection",
            "This pinned known RichBlock variant has a canonical typed serde round-trip and safe public projection fixture; sensitive payload redaction is asserted where applicable.",
        )
    if scope == "media_kind" and scenario == "typed_roundtrip_and_inventory_disposition":
        return (
            "VERIFIED",
            "src/telegram/type_inventory_tests.rs::every_pinned_media_kind_has_a_canonical_wire_fixture; docs/MCP_TELEGRAM_CONTENT_INVENTORY.csv",
            "This pinned MediaKind has a Bot API-shaped canonical typed round-trip fixture, both directly and nested in a full Message; its public/private disposition is recorded in the machine-readable inventory.",
        )
    if scope == "update_kind" and scenario == "typed_roundtrip_and_router_disposition":
        return (
            "VERIFIED",
            "src/telegram/type_inventory_tests.rs::every_pinned_update_kind_has_a_canonical_wire_fixture; src/telegram/router/mod.rs::tests::every_pinned_update_kind_matches_its_explicit_router_disposition",
            "This pinned UpdateKind has a Bot API-shaped typed canonical round-trip fixture and actual production-router dispatch/no-op coverage against its explicit disposition.",
        )
    if scope == "tool":
        if scenario == "schema_registry_parity":
            if target in EXTERNAL_MISSING:
                return (
                    "BLOCKED_EXTERNAL",
                    "docs/MCP_EXTERNAL_SCHEMA_AUDIT_2026-11-28.md",
                    "Missing from connected 27-tool client; local server has 29 tools.",
                )
            return (
                "PARTIAL",
                "src/mcp/rmcp_http.rs::official_rmcp_client_lists_and_calls_tools_through_http_adapter; docs/MCP_EXTERNAL_SCHEMA_AUDIT_2026-11-28.md",
                "Local registry/schema checked; connected client schema parity is not verified.",
            )
        if scenario == "valid_request":
            if target in {"ask.list_runs", "llm.list_generations", "memory.list_notes", "moderation.list_spammers", "search.list_runs"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Valid read-only calls return their community-scoped fixture rows through the official MCP client in two isolated disposable databases."
            if target == "chat.get_media":
                return "VERIFIED", "src/mcp/server.rs::get_media_tool_keeps_hidden_and_foreign_files_out_of_mcp", "The official RMCP client successfully retrieves a public photo as an image block through the real MCP handler and a fake Bot API; hidden and foreign message IDs remain inaccessible."
            if target == "youtube.get_subtitles":
                return "VERIFIED", "tests/chat_db_mcp.rs::assert_youtube_child", "The official MCP client retrieves a complete fake-provider transcript through the configured child process and reconstructs it across all bounded pages."
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp", "Valid read-only seed call exercised against the local snapshot."
        if scenario == "invalid_request":
            return "VERIFIED", "src/mcp/rmcp_http.rs::official_rmcp_client_lists_and_calls_tools_through_http_adapter", "Unknown fields and schema-derived wrong-type inputs rejected for each registered local tool."
        if scenario == "boundary_input":
            if target in {"ask.list_runs", "llm.list_generations", "moderation.list_spammers", "search.list_runs"}:
                return "NOT_APPLICABLE", "src/mcp/server.rs::list_spammers; src/mcp/server.rs::list_ask_runs; src/mcp/server.rs::list_search_runs; src/mcp/server.rs::list_generations", "These fixed-argument tools accept only an empty object and expose no user-controlled boundary parameters."
            if target == "memory.list_notes":
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers; src/mcp/tools/semantic.rs::list_content", "Disposable MCP calls reject blank and overlong queries, an invalid message_id for this content type, out-of-range page size, and malformed cursor."
            if target == "voice.list_transcripts":
                return "VERIFIED", "src/mcp/tools/semantic.rs::tests::content_list_inputs_accept_exact_query_and_page_boundaries_only; tests/chat_db_mcp.rs::disposable_voice_list_caps_dense_results_at_200", "The production validator rejects empty/whitespace/257-character queries, non-positive or unsupported message IDs, page sizes outside 1..=200, and malformed cursors; exact query/page endpoints and a valid cursor are accepted. A disposable official-MCP fixture returns the exact 200-row cap and has_more."
            if target == "chat.search_messages_batch":
                return "VERIFIED", "src/mcp/tools/chat.rs::tests::batch_search_rejects_more_than_six_queries_before_database_access; src/mcp/tools/chat.rs::tests::batch_search_normalizes_and_rejects_empty_or_duplicate_queries; src/mcp/tools/chat.rs::tests::batch_search_page_limit_clamps_at_each_boundary; src/mcp/tools/chat.rs::tests::search_offset_is_bounded; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "The batch accepts 1..=6 distinct nonblank queries, rejects empty/duplicate/seventh inputs, clamps per-query limits to 1..=5 including i64 extremes, and enforces offset 0..=10000. Disposable official-MCP checks exercise a very large requested page limit."
            if target == "chat.search_messages":
                return "VERIFIED", "src/mcp/tools/chat.rs::tests::search_input_rejects_unknown_fields; src/mcp/tools/chat.rs::tests::invalid_search_is_a_tool_error_before_database_access; src/mcp/tools/chat.rs::tests::search_offset_is_bounded; src/mcp/tools/chat.rs::tests::search_page_limit_clamps_at_each_boundary; src/mcp/tools/chat.rs::tests::date_only_filters_cover_the_requested_local_day_in_utc; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Search rejects blank queries, invalid timestamps, and offsets outside 0..=10000; limit clamps to 1..=50 including i64 extremes. Disposable official-MCP tests exercise invalid search inputs and maximum result pages; optional filters are type-checked by the registered schema."
            if target == "chat.get_message_context":
                return "VERIFIED", "src/features/chat_read_api/service.rs::tests::message_context_window_clamps_negative_and_extreme_values; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Both before/after context windows clamp to 0..=5 for negative, zero, exact, over-limit, and i64 extreme inputs; the disposable official-MCP call confirms the combined output never exceeds 11 messages."
            if target == "db.read_text":
                return "VERIFIED", "src/features/chat_read_api/query.rs::tests::text_page_character_and_offset_boundaries_are_explicit; src/features/chat_read_api/query.rs::tests::text_pages_cannot_bypass_sensitive_field_redaction; tests/chat_db_mcp.rs::db_read_text_jsonb_limit_accepts_exact_boundary_and_rejects_one_byte_over; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "The production validator covers offsets 0 and 999,999,999 versus negative/1,000,000,000, page sizes 1 and 12,000 versus 0/12,001, full-key and reviewed-column rules, and sensitive-column rejection. Disposable MCP fixtures accept exact 1 MiB JSONB, reject 1 MiB+1, and exercise malformed offset input."
            if target == "chat.get_media":
                return "VERIFIED", "src/mcp/tools/media.rs::tests::retrieves_every_photo_in_a_large_album_without_an_aggregate_cap; src/mcp/tools/media.rs::tests::declared_and_provider_reported_boundary_limits_are_downloadable; src/mcp/tools/media.rs::tests::bounded_media_writer_enforces_the_five_mib_boundary; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "The fake Bot API returns all 2,048 album photos with no attachment-count or aggregate-byte cap. Message ID zero is rejected; individual file sizes at 5 MiB−1 and 5 MiB succeed, 5 MiB+1 and streamed overages fail, and provider timeouts/errors are covered. Live Telegram behavior is not claimed."
            if target in {"notes.list_chat", "notes.list_user"}:
                return "VERIFIED", "src/mcp/tools/semantic.rs::note_pages_validate_bounds_and_decode_cursors; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Note page sizes 1 and 20 are accepted, 0 and 21 are rejected, malformed cursors fail, and the disposable two-instance test follows cursors through full and final pages."
            if target in {"chat.count_messages", "chat.get_message", "chat.get_recent_messages", "chat.get_reply_thread", "chat.get_user_interactions", "chat.get_user_profile", "chat.resolve_user", "chat.count_word_occurrences"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers; src/mcp/tools/chat.rs::tests", "The disposable official MCP client checks invalid dates/empty queries, i32 minimum/maximum message IDs, identical interaction users, missing/empty user resolution, and count-word validation."
            if target in {"db.select", "db.count", "db.aggregate", "db.search_text", "db.fetch_row", "db.describe_table"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers; src/features/chat_read_api/query.rs::tests; src/mcp/tools/db.rs::tests::fetch_row_requires_exact_composite_primary_key", "Disposable MCP calls reject out-of-range limits, excessive filter/group counts, an unknown view, and an incomplete composite key; validator tests pin exact limit, column, order, filter, group, text-page, and offset boundaries."
            if target == "db.list_tables":
                return "NOT_APPLICABLE", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp", "This no-argument tool only returns the finite reviewed manifest catalog; it has no user-controlled input boundary."
            if target in {"chat.get_media", "chat.get_message_context", "chat.search_messages", "chat.search_messages_batch", "db.read_text", "db.select", "voice.list_transcripts", "youtube.get_subtitles"}:
                if target == "youtube.get_subtitles":
                    return "VERIFIED", "src/mcp/tools/youtube_subtitles.rs::tests::subtitle_input_page_and_offset_boundaries_are_explicit; src/mcp/tools/youtube_subtitles.rs::tests::accepts_only_direct_youtube_video_urls; src/mcp/tools/youtube_subtitles.rs::tests::complete_long_video_roundtrips_without_gaps_and_fetches_once", "Local fake-provider tests cover empty/maximum/excess URL counts, page-size minimum/maximum and rejected values, transcript ID shape, Unicode offsets at the end and beyond the transcript, direct YouTube URL acceptance/rejection, and complete multi-page round-trip without gaps. Live provider behavior is not claimed."
                evidence = "src/mcp/tools/media.rs::retrieves_every_photo_in_a_large_album_without_an_aggregate_cap; tests/chat_db_mcp.rs; src/features/chat_read_api/query.rs" if target == "chat.get_media" else "tests/chat_db_mcp.rs; src/features/chat_read_api/query.rs"
                note = "The fake local Bot API retrieves 2048 photos without an aggregate count/byte cap; selected input boundaries are covered, while live Telegram behavior and every input boundary remain unverified." if target == "chat.get_media" else "Selected boundary cases are covered; not an exhaustive per-parameter boundary corpus."
                return "PARTIAL", evidence, note
            return "NOT_RUN", "", "No tool-specific boundary corpus executed."
        if scenario == "response_schema":
            if target == "youtube.get_subtitles":
                return "VERIFIED", "src/mcp/tools/youtube_subtitles.rs::tests::subtitle_output_serializes_every_pagination_field_with_stable_types; src/mcp/rmcp_http.rs::tests::official_rmcp_client_lists_and_calls_tools_through_http_adapter", "A dedicated serialization contract pins every per-video transcript and pagination field, its JSON type, and nullable fields; the official RMCP HTTP client exercises the tool response envelope."
            if target in {"db.select", "db.search_text"}:
                return "VERIFIED", "src/features/chat_read_api/query.rs::tests::page_json_pins_complete_envelope_and_nullable_cursor; tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp", "The exact shared rows/next_cursor/has_more envelope and nullable cursor are pinned; exhaustive snapshot MCP pagination checks row key sets, cell types, redactions, and truncation against the reviewed catalog and SQL oracle."
            if target in {"db.aggregate", "db.count", "db.fetch_row"}:
                return "VERIFIED", "src/mcp/tools/db.rs::tests::scalar_and_dynamic_db_outputs_keep_stable_shapes; src/mcp/rmcp_http.rs::tests::official_rmcp_client_lists_and_calls_tools_through_http_adapter", "Exact scalar/count, nullable-or-object row, and dynamic aggregate rows envelopes are pinned by serializer tests; official RMCP output checks the registered tool result root and JSON types."
            if target == "db.read_text":
                return "VERIFIED", "src/features/chat_read_api/query.rs::tests::text_read_outputs_pin_missing_and_paginated_value_shapes; tests/chat_db_mcp.rs::db_read_text_jsonb_limit_accepts_exact_boundary_and_rejects_one_byte_over", "Exact missing-record and paginated-text envelopes pin all keys, nullable values, JSON types, Unicode character count, revision, and next offset; a disposable MCP test covers the JSONB representation and exact size boundary."
            if target in {"ask.list_runs", "llm.list_generations", "memory.list_notes", "moderation.list_spammers", "search.list_runs", "voice.list_transcripts"}:
                return "VERIFIED", "src/features/chat_read_api/query.rs::tests::page_json_pins_complete_envelope_and_nullable_cursor; tests/chat_db_mcp.rs::public_snapshot_all_mcp_tool_outputs_are_client_deserializable_objects; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "The shared serialized page envelope is exact; official MCP tests verify every result is a rows/next_cursor/has_more object with object rows, and two-instance fixtures exercise each enabled handler against manifest-described, scoped rows."
            if target in {"notes.list_chat", "notes.list_user"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "The official RMCP client parses every note page as JSON; the fixture asserts `notes`, boolean `has_more`, nullable/string `next_cursor`, full-page sizing, and final-page behavior."
            if target in {"chat.count_messages", "chat.count_word_occurrences", "chat.get_message", "chat.get_message_context", "chat.get_recent_messages", "chat.get_reply_thread", "chat.get_user_interactions", "chat.get_user_profile", "chat.resolve_user", "chat.search_messages", "chat.search_messages_batch"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_all_mcp_tool_outputs_are_client_deserializable_objects; src/features/chat_read_api/types.rs::response_schema_tests; tests/chat_db_mcp.rs::assert_chat_message_json; tests/chat_db_mcp.rs::disposable_mcp_rich_message_suppresses_legacy_entity_coordinates", "The official RMCP output audit checks each tool's envelope and nested field types, including every ChatMessage/media flag, batch result, interaction, profile, and resolved-user field. DTO serialization tests pin exact ChatMessage, ChatInteraction, and ChatUserProfile key sets and optional RichMessage behavior; separate MCP tests cover the paged RichMessage schema and redactions."
            if target in {"db.list_tables", "db.describe_table"}:
                return "VERIFIED", "src/features/chat_read_api/catalog.rs::tests::list_tables_mcp_output_has_a_stable_nested_shape; src/features/chat_read_api/catalog.rs::tests::describe_table_mcp_output_has_a_stable_column_contract", "The serialized catalog MCP outputs assert exact top-level/table/column key sets, element counts, string/boolean/nullable types, primary keys, filter-operator arrays, and the 200-row limit."
            if target == "chat.get_media":
                return "VERIFIED", "src/mcp/server.rs::tests::get_media_tool_keeps_hidden_and_foreign_files_out_of_mcp; src/mcp/tools/media.rs::retrieves_every_photo_in_a_large_album_without_an_aggregate_cap", "The official RMCP client receives 2,048 ordered text/image pairs from a fake Bot API; all image blocks have image/jpeg MIME and nonempty bytes, validating the complete response schema."
            if target == "chat.get_message":
                return "PARTIAL", "tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag; tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript", "Media booleans compared with independent SQL for eight file kinds present in the read-only snapshot; photo/live-photo checked in a disposable fixture. Full output schema remains partial."
            return "PARTIAL", "tests/chat_db_mcp.rs::public_snapshot_all_mcp_tool_outputs_are_client_deserializable_objects", "An official RMCP client checks required top-level keys and JSON types for 27 enabled tools, plus nested message, batch-result, and DB-row shapes; exhaustive nested field contracts and all content-block variants remain incomplete."
        if scenario == "public_scope":
            if target in {"ask.list_runs", "llm.list_generations", "memory.list_notes", "moderation.list_spammers", "search.list_runs"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Scope-local and hostile cross-scope fixture rows are planted in both disposable databases; each semantic MCP tool returns its own row and hides the already-present foreign row."
            if target in {"notes.list_chat", "notes.list_user"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Each disposable instance returns only its own active chat/user note and hides the hostile cross-scope note planted in the same database."
            if target == "chat.get_media":
                return "VERIFIED", "src/mcp/server.rs::get_media_tool_keeps_hidden_and_foreign_files_out_of_mcp", "Official RMCP calls return an image only for the public scoped message; spam-hidden and foreign-chat message IDs return errors without calling Telegram."
            if target == "voice.list_transcripts":
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Official MCP clients see the transcript fixture for their configured chat and receive an empty result for an existing transcript from the other chat; forbidden marker is absent from output."
            if target.startswith("chat."):
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Hostile records for the other community exist in each disposable database; the official MCP client verifies chat-local filtering for search, counts, recent messages, direct/context/thread lookups, profiles, resolution, batch search, word counts, and interactions."
            if target in {"db.list_tables", "db.describe_table"}:
                return "NOT_APPLICABLE", "src/mcp/tools/db.rs::list_tables; src/mcp/tools/db.rs::describe_table", "These tools expose the public view catalog and column metadata, not scoped row contents; row-level visibility is tested on the data-reading DB tools."
            if target.startswith("db."):
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Hostile foreign-chat message rows exist in the same disposable database; raw public MCP calls verify select, count, aggregate, fetch_row, read_text, and search_text reject or return no foreign row."
            if target == "youtube.get_subtitles":
                return "NOT_APPLICABLE", "src/mcp/tools/youtube_subtitles.rs", "Subtitle retrieval is based on a caller-provided public YouTube video URL and does not read community-scoped database content."
            return "NOT_RUN", "", "No tool-specific public-scope case executed."
        if scenario == "error_contract":
            if target == "chat.get_media":
                return "VERIFIED", "src/mcp/tools/media.rs::tests; src/mcp/server.rs::tests::get_media_tool_keeps_hidden_and_foreign_files_out_of_mcp", "The fake Telegram API tests cover declared/provider-reported and streamed oversize files, provider errors/timeouts, zero-byte files, and successful typed media responses. The official MCP integration verifies hidden/foreign IDs fail without provider calls, and the album path returns every available image. Error text omits local paths and provider diagnostics. Live Telegram error responses are not claimed."
            if target == "voice.list_transcripts":
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers; migrations/20261129210000_mcp_voice_error_redaction.sql", "Pending/failed statuses remain explicit, transcript fields stay null, and a planted internal diagnostic is redacted from MCP output and message search."
            return "VERIFIED", "src/mcp/rmcp_http.rs::tests::official_rmcp_client_lists_and_calls_tools_through_http_adapter; src/mcp/tools/chat.rs::tests; src/mcp/tools/db.rs::tests; src/mcp/tools/semantic.rs::tests; src/mcp/tools/media.rs::tests; src/mcp/tools/youtube_subtitles.rs::tests; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "For all 29 registered tools, schema-derived unknown-field and wrong-type requests are rejected, and every valid typed request is pinned to its exact success, MCP INTERNAL_ERROR message, or isError content under a deterministic no-database/disabled-service test setup. Every serialized outcome is checked for private input and DSN leakage. Tool-specific validation and media/subtitle provider failure paths are also covered by unit, fuzz, and disposable PostgreSQL tests; live external provider errors are not claimed."
        if scenario == "resource_limits":
            if target == "db.read_text":
                return "VERIFIED", "src/features/chat_read_api/query.rs::tests::text_page_character_and_offset_boundaries_are_explicit; tests/chat_db_mcp.rs::db_read_text_jsonb_limit_accepts_exact_boundary_and_rejects_one_byte_over; docs/MCP_LONG_TEXT.md", "Each text page is limited to 12,000 Unicode characters, offsets are bounded, and JSONB is capped at 1 MiB before pagination. The disposable official-MCP test reconstructs an exact 1 MiB JSONB value and rejects one byte over; no production writes are involved."
            if target in {"chat.search_messages", "chat.search_messages_batch"}:
                return "VERIFIED", "src/mcp/tools/chat.rs::tests::search_page_limit_clamps_at_each_boundary; src/mcp/tools/chat.rs::tests::batch_search_page_limit_clamps_at_each_boundary; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Single search pages clamp to 1..=50 rows and batch queries clamp to 1..=5 rows, including i64 extremes; batch count is capped at six and search offset at 10,000. Disposable official-MCP calls request i64::MAX and verify each result stays within its response cap. This is output-bound verification, not a stress SLA."
            if target == "youtube.get_subtitles":
                return "VERIFIED", "src/mcp/tools/youtube_subtitles.rs::tests::validates_the_whole_batch_before_any_download_and_bounds_concurrency; src/mcp/tools/youtube_subtitles.rs::tests::timed_out_provider_process_is_killed_and_not_cached; src/mcp/tools/youtube_subtitles.rs::tests::provider_subtitle_file_over_eight_mib_is_rejected_before_reading; src/mcp/tools/youtube_subtitles.rs::tests::subtitle_input_page_and_offset_boundaries_are_explicit", "Configured pages/videos are bounded; one provider-fetch permit rejects concurrent work as busy; timed-out subprocesses are killed; VTT files over 8 MiB are rejected before reading; and output page sizes and batch cardinality are tested. No live YouTube request or throughput SLA is claimed."
            if target in {"ask.list_runs", "llm.list_generations", "moderation.list_spammers", "search.list_runs"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::disposable_semantic_list_endpoints_cap_dense_results_at_100", "A disposable official-MCP regression inserts 101 rows per fixed list, checks the exact first 100 rows and deterministic ordering against independent SQL oracles, verifies has_more, and removes all fixtures."
            if target == "memory.list_notes":
                return "VERIFIED", "tests/chat_db_mcp.rs::disposable_memory_list_caps_dense_results_at_200", "A disposable official-MCP regression inserts 201 scoped memory rows, checks the exact first 200 against an independent SQL oracle, verifies has_more, and confirms all rows cascade-delete during cleanup."
            if target == "voice.list_transcripts":
                return "VERIFIED", "tests/chat_db_mcp.rs::disposable_voice_list_caps_dense_results_at_200", "A disposable official-MCP regression inserts 201 visible source messages and sent transcripts, compares the exact first 200 transcript IDs with SQL, verifies has_more, and removes all message/job fixtures."
            if target in {"notes.list_chat", "notes.list_user"}:
                return "VERIFIED", "src/features/chat_read_api/semantic.rs::notes; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Each response is bounded to 20 rows and exposes a continuation cursor; disposable fixtures verify retrieval of all 20 marker rows on further pages with no repeated primary keys."
            if target in {"chat.count_messages", "chat.count_word_occurrences"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Both tools return scalar counts rather than unbounded row arrays; the disposable MCP client exercises the typed response and verifies nonnegative results."
            if target in {"chat.get_message", "chat.get_message_context", "chat.get_recent_messages", "chat.get_reply_thread", "chat.get_user_interactions", "chat.get_user_profile", "chat.resolve_user"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers; src/features/chat_read_api/service.rs::transcription_preview_tests", "The disposable official MCP client verifies the 50-row search/recent/interaction caps, 11-row context cap, 20-row thread cap, ten-user resolution cap, and single-profile/message contracts; message/transcript previews have a 4096-character Unicode-aware bound."
            if target in {"db.select", "db.count", "db.search_text", "db.fetch_row"}:
                return "VERIFIED", "src/features/chat_read_api/query.rs::tests; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "Generic queries enforce 200-row pages, 40 selected columns, 12 filters, a 480 KiB logical response budget, and bounded text continuation; fetch_row is constrained to one primary-key-selected row. Disposable MCP checks confirm a maximum-size select page never exceeds 200 rows."
            if target == "db.aggregate":
                return "VERIFIED", "tests/chat_db_mcp.rs::disposable_mcp_aggregate_caps_dense_group_results_at_500; src/features/chat_read_api/query.rs::tests::generic_query_filter_and_group_limits_accept_exact_boundary_only", "A disposable official-MCP regression creates 501 distinct public groups, independently queries their SQL order, then confirms the MCP result contains the exact first 500 groups with value 1 and removes all fixtures."
            if target in {"db.describe_table", "db.list_tables"}:
                return "NOT_APPLICABLE", "config/mcp_db_manifest.toml; src/mcp/tools/catalog.rs", "These tools return one reviewed table description or the finite reviewed catalog; they do not scan arbitrary rows or accept a user-selected page size."
            if target in {"chat.get_media", "chat.search_messages", "chat.search_messages_batch", "db.select", "db.read_text", "youtube.get_subtitles"}:
                note = "A local fake Bot API delivers all 2048 test photos (4096 MCP blocks) with no aggregate album cap; a middleware regression proves chat.get_media bypasses the unrelated aggregate MCP deadline while ordinary calls retain it. Each individual file remains bounded to 5 MiB and each Telegram operation to 15 seconds. Live provider behavior and a multi-minute real transport are not tested." if target == "chat.get_media" else "Relevant per-file, page, output, or timeout bounds tested; not a per-tool stress budget."
                if target == "chat.get_media":
                    return "VERIFIED", "src/mcp/server.rs::tests::get_media_tool_keeps_hidden_and_foreign_files_out_of_mcp; src/mcp/tools/media.rs::retrieves_every_photo_in_a_large_album_without_an_aggregate_cap; src/mcp/tools/media.rs::declared_and_provider_reported_boundary_limits_are_downloadable", note
                return "PARTIAL", "src/mcp/tools/media.rs; src/features/chat_read_api/query.rs; docs/MCP_LONG_TEXT.md", note
            return "NOT_RUN", "", "No per-tool resource exhaustion case executed."
        if scenario == "structured_fuzz":
            if target in {"ask.list_runs", "llm.list_generations", "moderation.list_spammers", "search.list_runs"}:
                return "NOT_APPLICABLE", "src/mcp/tools/semantic.rs::EmptyInput; fuzz/fuzz_targets/mcp_tool_args.rs", "These tools accept only an empty JSON object and have no user-controlled structured fields or nested payloads. The shared typed-argument target includes EmptyInput; malformed-field rejection and endpoint behavior are covered by the HTTP contract and resource tests."
            if target in {"db.select", "db.count", "db.aggregate", "db.read_text", "db.fetch_row", "db.search_text", "db.list_tables", "db.describe_table"}:
                return "VERIFIED", "fuzz/fuzz_targets/mcp_db_validation.rs; fuzz/fuzz_targets/mcp_tool_args.rs; src/mcp/tools/db.rs::tests; src/mcp/tools/catalog.rs::tests; src/mcp/server.rs::tests::catalog_tool_call_returns_invalid_params_for_unknown_table; docs/MCP_FUZZ_2026-11-28.md", "Coverage-guided fuzz dispatches the six data-query validators against the reviewed catalog and asserts their structural invariants; all registered DB input structs also receive typed parse/round-trip fuzzing. No-argument listing and table-description inputs have catalog and unknown-table contract tests. This does not replace live SQL execution or response-schema checks."
            if target in {"chat.count_messages", "chat.count_word_occurrences", "chat.get_message", "chat.get_recent_messages", "chat.get_user_interactions", "chat.search_messages", "chat.search_messages_batch"}:
                return "VERIFIED", "fuzz/fuzz_targets/mcp_chat_validation.rs; fuzz/corpus/mcp_chat_validation; src/mcp/tools/chat.rs::fuzz_support; src/mcp/tools/chat.rs::tests; docs/MCP_FUZZ_2026-11-28.md", "Coverage-guided inputs reach the production chat preflights for timestamp parsing, query validation/normalization, batch cardinality and deduplication, paging clamps, rich-message bounds, interaction identities, and stable INVALID_PARAMS errors. Fixed-seed smoke reached 1,127 coverage counters in 1,000 executions; this does not fuzz SQL execution or message-result serialization."
            if target == "chat.get_message_context":
                return "VERIFIED", "fuzz/fuzz_targets/mcp_chat_validation.rs; fuzz/corpus/mcp_chat_validation; src/features/chat_read_api/service.rs::fuzz_bounded_context_window; src/features/chat_read_api/service.rs::tests::message_context_window_clamps_negative_and_extreme_values", "Coverage-guided signed/extreme before/after values enter the same clamp function as production and assert each window stays in 0..=5; boundary unit tests also pin negative, exact, over-limit, and i64 extremes."
            if target in {"chat.get_media", "chat.get_reply_thread", "chat.get_user_profile"}:
                return "NOT_APPLICABLE", "fuzz/fuzz_targets/mcp_tool_args.rs; src/mcp/tools/media.rs::tests; tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers", "These contracts contain only a primitive message/user ID and no nested structured business payload. Typed DTO parsing is fuzzed; ID validity, scoped lookup, hidden/foreign media, provider behavior, and response paths have dedicated boundary/resource/integration tests."
            if target in {"chat.resolve_user", "memory.list_notes", "notes.list_chat", "notes.list_user", "voice.list_transcripts", "youtube.get_subtitles"}:
                return "VERIFIED", "fuzz/fuzz_targets/mcp_semantic_validation.rs; fuzz/corpus/mcp_semantic_validation; src/mcp/tools/semantic.rs::fuzz_support; src/mcp/tools/youtube_subtitles.rs::fuzz_support; docs/MCP_FUZZ_2026-11-28.md", "Coverage-guided inputs enter the production semantic pagination/filter/resolve preflights and YouTube URL, batch-budget, transcript-version, and Unicode page functions; rejected arguments assert INVALID_PARAMS except the intentional stale-version internal error. Fixed-seed smoke reached 1,721 coverage counters in 1,000 executions. DB/provider execution and response transport remain covered separately."
            return "PARTIAL", "src/mcp/rmcp_http.rs::schema_invalid_type_cases; src/mcp/rmcp_http.rs::official_rmcp_client_lists_and_calls_tools_through_http_adapter; src/mcp/tools/chat.rs::tests::user_id_inputs_preserve_exact_i64_values_beyond_javascript_safe_integer; src/mcp/tools/db.rs::tests::fetch_row_json_key_preserves_i64_values_beyond_javascript_safe_integer; scripts/run_quality_nightly.sh; fuzz/fuzz_targets/mcp_jsonrpc.rs; fuzz/fuzz_targets/mcp_tool_args.rs; docs/MCP_FUZZ_2026-11-28.md", "Schema-derived valid-structure seeds reach all 29 HTTP tool handlers and wrong-type inputs are rejected; coverage-guided parsing covers all 24 unique input structs, with every selector seeded, and successful parses assert canonical JSON serialize/deserialize idempotence. A 10-second run completed 537,691 executions (5,301 counters, 578 MiB RSS); the corpus also includes 256-level nesting, max-size JSON, and exact large i64 seeds. JavaScript client serialization and handler business-branch fuzzing remain incomplete."
    if scope == "view":
        if scenario == "describe":
            if target in {"telegram_messages", "telegram_profile_identity_observations"}:
                return "PARTIAL", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp; docs/MCP_EXTERNAL_SCHEMA_AUDIT_2026-11-28.md", "Local description verified; connected external view schema is stale for these columns/key."
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp", "Local view description and primary-key schema exercised."
        if scenario == "count":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp", "MCP db.count matched independent SQL count for all 20 views."
        if scenario == "fixture_oracle":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp", "Complete ordered key sets and counts matched independent SQL oracles."
        if scenario == "select_all_fixture_pages":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp; tests/chat_db_mcp.rs::local_production_large_jsonb_cells_are_fully_retrievable_via_mcp", "Every public row and selected column was read through MCP and compared with an independent SQL projection using the same truncation/redaction rules; row keys and explicit truncation markers matched across all 20 views. Long text and the observed oversized JSONB cells are retrievable through bounded, revision-checked continuation; arbitrary JSONB above 1 MiB is rejected."
        if scenario == "pk_fetch":
            if target in {"admin_events", "telegram_chat_member_events", "telegram_chat_notes", "telegram_profile_identity_observations"}:
                return "NOT_APPLICABLE", "tests/chat_db_mcp.rs::public_snapshot_primary_key_fetch_and_rejections_cover_every_view", "The fixed local production snapshot contains no rows for this view, so a row-level fetch has no applicable key; all its public query and rejection contracts are still exercised."
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_primary_key_fetch_and_rejections_cover_every_view; tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp", "For every non-empty archived view, an independent SQL primary key was fetched through db.fetch_row and matched; the exhaustive select oracle separately retrieves every row key and allowed column."
        if scenario == "allowed_columns":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp", "Every column advertised by db.describe_table was fetched through paginated db.select for every row in all 20 public views; each requested column was present, with independent ordered primary-key and count oracles. Non-key cell values are separately marked under fixture_oracle/select_all_fixture_pages."
        if scenario == "forbidden_column":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_primary_key_fetch_and_rejections_cover_every_view", "The official MCP client attempted private raw_json selection against every local public view; all 21 views rejected the unreviewed column."
        if scenario == "cursor_boundary":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_primary_key_fetch_and_rejections_cover_every_view", "The official MCP client sent malformed pagination cursors to all 21 public views; each was rejected, complementing successful exhaustive keyset pagination and representative limit boundaries."
    if scope == "content":
        standard_file_media = {"photo", "video", "document", "audio", "voice", "sticker", "animation", "video_note", "live_photo"}
        private_structured_content = {"contact", "location", "venue", "dice", "game"}
        if target == "voice" and scenario in {"get_message", "recent", "context", "thread", "search_if_applicable"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript", "A sent voice transcript is verified separately from Telegram text through search, recent, direct get, context, reply thread, and interactions on the disposable MCP fixture."
        if target in {"caption", "custom_emoji"} and scenario in {"get_message", "recent", "context", "thread", "search_if_applicable"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_custom_emoji_entities_are_typed_and_redacted", "A read-only real-message fixture verifies the searchable text/caption projection through get, recent, context, reply-thread, and literal search; safe UTF-16 entity metadata and custom_emoji_id are independently checked through db.fetch_row."
        if target == "rich_message" and scenario == "get_message":
            return "VERIFIED", "tests/chat_db_mcp.rs::disposable_mcp_rich_message_suppresses_legacy_entity_coordinates; tests/chat_db_mcp.rs::public_snapshot_custom_emoji_entities_are_typed_and_redacted; src/telegram/rich_content.rs::tests::public_rich_projection_keeps_tree_and_visible_text_but_redacts_private_payloads; src/telegram/rich_content.rs::tests::public_rich_projection_paginates_top_level_blocks_and_marks_budget_truncation; src/telegram/rich_content.rs::tests::public_rich_projection_bounds_unknown_type_markers", "Direct chat.get_message returns a paged allowlisted RichMessage tree with visible text/formatting preserved, action/user/location/media payloads redacted, unknown blocks represented only by a bounded type marker, and explicit node/text/depth truncation markers. Disposable tests cover paging boundaries and foreign-chat isolation; a snapshot-derived clone verifies page metadata against an actual stored RichMessage. Top-level paging is bounded to 20 blocks."
        if target == "rich_message" and scenario in {"recent", "context", "thread", "search_if_applicable"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::disposable_mcp_rich_message_suppresses_legacy_entity_coordinates; tests/chat_db_mcp.rs::public_snapshot_custom_emoji_entities_are_typed_and_redacted; src/features/chat_read_api/mod.rs::rich_message_projections", "Official MCP tests on both a disposable fixture and an actual local production-snapshot message verify the safe first page in recent, context, thread, and search results. The disposable fixture also covers nested formatting, attachment metadata without file IDs, bounded unknown-block markers, and opaque-payload omission; each page signals continuation and direct get supports further paging."
        if target == "rich_message" and scenario == "media_retrieval_if_applicable":
            return "NOT_APPLICABLE", "tests/chat_db_mcp.rs::disposable_mcp_rich_message_suppresses_legacy_entity_coordinates; docs/MCP_TELEGRAM_CONTENT_INVENTORY.md", "RichMessage block media remains preserved only in private raw_json by explicit contract; a disposable media block confirms no file ID or media attachment is exported through public chat/media tools."
        if target == "rich_message" and scenario == "ingest":
            return "VERIFIED", "tests/support/ingress_persistence.rs::assert_message_persistence_effects; tests/postgres_migrations.rs::clean_test_database_applies_migrations_and_preserves_comment_job_lifecycle", "A typed RichMessage with text, photo block, and opaque future block is ingested; flattened text is projected while original private blocks and file metadata remain in raw_json."
        if target == "rich_message" and scenario == "client_roundtrip":
            return "VERIFIED", "tests/chat_db_mcp.rs::disposable_mcp_rich_message_suppresses_legacy_entity_coordinates; tests/chat_db_mcp.rs::public_snapshot_custom_emoji_entities_are_typed_and_redacted", "The official MCP client round-trips direct chat.get_message with the safe paged RichMessage tree; disposable tests check nested formatting, redaction, top-level page metadata, unknown-block handling, and foreign-chat isolation, while a snapshot-derived clone verifies page metadata on an actual stored RichMessage."
        if target in standard_file_media and scenario in {"ingest", "db_projection"}:
            return "VERIFIED", "tests/support/ingress_persistence.rs::assert_message_persistence_effects", "Typed message deserializes, persists in private raw_json, and produces the expected scoped internal media projection on the disposable PostgreSQL fixture."
        if target in standard_file_media and scenario in {"get_message", "recent", "context", "thread"}:
            if target == "live_photo":
                return "PARTIAL", "tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag; docs/MCP_TELEGRAM_CONTENT_INVENTORY.md", "Eight observed file kinds are checked across get/recent/context/thread against the read-only production snapshot; no production live-photo row exists, and its disposable fixture currently checks only selected projection paths."
            return "VERIFIED", "tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag", "Per-kind flag output is matched to independent SQL and checked through get, recent, context, and reply-thread tools on real rows from the read-only production snapshot. The corresponding count filter is also compared to SQL."
        if target in standard_file_media and scenario == "client_roundtrip":
            if target == "live_photo":
                return "PARTIAL", "tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag; tests/support/ingress_persistence.rs", "Eight observed media flags round-trip through the official RMCP client; live-photo is tested in a disposable projection fixture because no such message exists in the production snapshot."
            return "VERIFIED", "tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag", "Official RMCP client results for each observed file-kind message are deserialized as JSON and checked against the independent SQL media flag object."
        if target in {"photo", "video", "document", "audio", "voice", "animation"} and scenario == "search_if_applicable":
            return "VERIFIED", "tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag", "On the read-only snapshot, an independent query selects each media kind with searchable caption text and MCP literal search returns that same message ID under the matching media filter."
        if target in {"sticker", "video_note"} and scenario == "search_if_applicable":
            return "NOT_APPLICABLE", "tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag", "The read-only snapshot has no text-bearing public messages for these media kinds; their binary payloads are not a text-search source, while captions on text-bearing media are tested separately."
        if target in {"photo", "album"} and scenario == "media_retrieval_if_applicable":
            return "VERIFIED", "src/mcp/tools/media.rs::retrieves_every_photo_in_a_large_album_without_an_aggregate_cap; tests/chat_db_mcp.rs::fixture_media_lookup_returns_all_photos_from_an_album; local_production_media_lookup_returns_the_complete_album", "Fake local Bot API confirms all 2048 photo attachments become MCP image blocks and the full result serializes without an aggregate cap; disposable fixture and read-only production snapshot confirm complete album metadata lookup."
        if target in standard_file_media and scenario == "media_retrieval_if_applicable":
            return "VERIFIED", "src/mcp/tools/media.rs::fake_telegram_api_retrieves_each_supported_media_kind; tests/support/ingress_persistence.rs::assert_message_persistence_effects", "Fake local Bot API successfully returns every supported file-bearing type; photos use MCP image blocks and other files use blob resources with verified MIME types. This is an isolated mock, not a live Telegram smoke test."
        if target == "poll" and scenario == "media_retrieval_if_applicable":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_poll_projection_exposes_only_safe_aggregate_data; tests/support/ingress_persistence.rs::assert_message_persistence_effects; src/mcp/tools/media.rs::fake_telegram_api_retrieves_each_supported_media_kind", "Real snapshot Poll photos are selected by the internal message-media lookup; disposable Poll/option photo and video metadata persists privately, and the bounded fake Bot API path covers every file-bearing PollMedia kind. Quiz-explanation media is intentionally excluded."
        if scenario == "media_retrieval_if_applicable" and target in {"text", "caption", "custom_emoji", "poll", "contact", "location", "venue", "dice", "game", "service_event", "link_preview", "unknown_future_variant"}:
            return "NOT_APPLICABLE", "docs/MCP_TELEGRAM_CONTENT_INVENTORY.csv", "No independent binary media retrieval applies to this content class under the reviewed surface."
        if target == "text":
            if scenario in {"ingest", "db_projection", "get_message", "recent", "context", "thread", "search_if_applicable"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::disposable_update_ingress_roundtrips_through_official_mcp_client; tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript; tests/support/ingress_persistence.rs", "A typed Bot API UpdateKind::Message passes neutral ingest, PostgreSQL, and official RMCP get_message/db.fetch_row; a subsequent typed UpdateKind::EditedMessage updates the same record, moves literal-search visibility to the new text, records one edit, and is cleaned up. Author, text, and entity projections match."
            if scenario == "client_roundtrip":
                return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_all_mcp_tool_outputs_are_client_deserializable_objects", "The official RMCP client receives chat.get_message as the documented object and preserves its public text field as a non-empty string."
        if target == "caption":
            if scenario == "ingest":
                return "VERIFIED", "tests/support/ingress_persistence.rs::assert_message_persistence_effects; tests/telegram_entity_adapter.rs", "A typed Bot API photo caption with a custom-emoji entity passes persistence; stored UTF-16 offsets/ID match the safe public caption projection."
            if scenario in {"db_projection", "client_roundtrip"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_custom_emoji_entities_are_typed_and_redacted", "Read-only local production MCP oracle matched actual caption entities to stored Telegram payload and verified that private URL and mentioned-user fields are omitted."
        if target == "voice" and scenario in {"search_if_applicable", "get_message", "recent"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript; tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag", "Sent transcripts are available through MCP message/search projection, and literal caption search finds the selected voice-bearing message under its media filter."
        if target == "custom_emoji" and scenario == "ingest":
            return "VERIFIED", "tests/support/ingress_persistence.rs::assert_message_persistence_effects", "A typed photo caption custom-emoji entity is preserved through Bot API deserialize/persistence with its UTF-16 range and custom_emoji_id intact in the reviewed public projection."
        if target == "custom_emoji" and scenario in {"db_projection", "client_roundtrip"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_custom_emoji_entities_are_typed_and_redacted", "Official RMCP client output for an actual local production custom-emoji message matches the safe stored-payload projection and retains custom_emoji_id without unrelated entity payloads."
        if target == "custom_emoji" and scenario == "search_if_applicable":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_custom_emoji_entities_are_typed_and_redacted", "Literal text search returns actual public messages carrying custom emoji using their visible fallback text; custom_emoji_id remains safe metadata and is not treated as a search key."
        if target == "rich_message" and scenario == "db_projection":
            return "VERIFIED", "migrations/20261130100000_mcp_private_rich_message_content.sql; src/features/chat_read_api/mod.rs::rich_message_projections; tests/chat_db_mcp.rs::disposable_mcp_rich_message_suppresses_legacy_entity_coordinates", "Typed RichMessage stays in private raw storage and an instance-scoped private view; the shared chat read API allowlists the first block page for message routes. Generic mcp_public DB views deliberately expose neither the raw block tree nor private payloads; the disposable official-client regression covers the boundary and pagination path."
        if target == "poll" and scenario in {"db_projection", "client_roundtrip"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_poll_projection_exposes_only_safe_aggregate_data; migrations/20261129160000_mcp_public_telegram_poll_legacy_shape.sql", "Read-only local snapshot oracle compared all current and legacy Poll rows through the official RMCP client; question, option order, and aggregate counts matched, while poll IDs, selections, quiz answers, explanations, and user-level data stayed omitted."
        if target == "poll" and scenario == "search_if_applicable":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_poll_projection_exposes_only_safe_aggregate_data", "The official RMCP db.search_text tool finds both Poll questions and option text for current and legacy Poll shapes in the read-only local production snapshot."
        if target == "poll" and scenario == "ingest":
            return "VERIFIED", "tests/postgres_migrations.rs::clean_test_database_applies_migrations_and_preserves_comment_job_lifecycle; tests/support/ingress_persistence.rs::assert_message_persistence_effects", "A disposable current Bot API Poll quiz message passes typed deserialize, persistence, and safe public aggregate/option projection checks; private poll ID, quiz answer, explanation, option ID, and contributor identity remain only in internal raw_json."
        if target == "poll" and scenario in {"get_message", "recent", "context", "thread"}:
            return "NOT_APPLICABLE", "tests/chat_db_mcp.rs::public_snapshot_poll_projection_exposes_only_safe_aggregate_data; docs/MCP_TELEGRAM_CONTENT_INVENTORY.md", "Poll-specific data is exposed through the dedicated telegram_messages/telegram_poll_options DB projections and verified via the official MCP client; generic chat-message tools intentionally do not model Poll fields."
        if target == "album" and scenario == "db_projection":
            return "VERIFIED", "tests/chat_db_mcp.rs::fixture_media_lookup_returns_all_photos_from_an_album; tests/chat_db_mcp.rs::local_production_media_lookup_returns_the_complete_album", "Disposable and read-only snapshot oracles confirm the private media-group projection returns every file-bearing album member, including LivePhoto components."
        if target == "album" and scenario == "ingest":
            return "VERIFIED", "tests/support/ingress_persistence.rs::assert_message_persistence_effects; tests/postgres_migrations.rs::clean_test_database_applies_migrations_and_preserves_comment_job_lifecycle", "Two typed Bot API photo Messages with the same media_group_id are independently ingested and both file IDs/message IDs remain linked in the private media projection."
        if target == "album" and scenario in {"get_message", "recent", "context", "thread", "search_if_applicable"}:
            return "NOT_APPLICABLE", "tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag; docs/MCP_TELEGRAM_CONTENT_INVENTORY.md", "Telegram albums are groups of independent Message objects, not a separate message payload; chat read/search tools remain per-message, while full album membership is deliberately retrieved by chat.get_media and tested separately."
        if target == "album" and scenario == "client_roundtrip":
            return "VERIFIED", "src/mcp/tools/media.rs::retrieves_every_photo_in_a_large_album_without_an_aggregate_cap", "The MCP media handler emits and serializes one image content block per photo for a 2048-photo album without an aggregate cap."
        if target in private_structured_content and scenario in {"ingest", "db_projection"}:
            return "VERIFIED", "tests/postgres_migrations.rs::clean_test_database_applies_migrations_and_preserves_comment_job_lifecycle; tests/support/ingress_persistence.rs::assert_message_persistence_effects", "Typed disposable Bot API messages pass ingress, retain each complete payload in internal raw_json, and keep all five explicitly private_raw_only families out of the generic public view."
        if target in private_structured_content and scenario in {"get_message", "recent", "context", "thread", "client_roundtrip"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::disposable_mcp_sensitive_structured_content_stays_private", "The official MCP client preserves each generic scoped message through get/recent/context/thread while excluding the explicitly private_raw_only Contact/Location/Venue/Dice/Game payloads, private markers, and raw_json."
        if target in private_structured_content and scenario == "search_if_applicable":
            return "NOT_APPLICABLE", "tests/chat_db_mcp.rs::disposable_mcp_sensitive_structured_content_stays_private", "Fixtures are deliberately textless and their structured private fields are not public search columns."
        if target == "service_event" and scenario in {"get_message", "context", "thread", "client_roundtrip", "db_projection"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::disposable_service_event_variants_remain_typed_and_private; tests/chat_db_mcp.rs::public_snapshot_service_event_payload_stays_private_across_mcp_reads", "All 58 pinned service-event variants pass Update deserialization and production ingest in a disposable database; each is checked through official MCP get, context, reply-thread, and db.fetch_row, with private payload markers and raw_json absent. A real snapshot event independently verifies the read projection."
        if target == "service_event" and scenario == "recent":
            return "VERIFIED", "tests/chat_db_mcp.rs::disposable_service_event_variants_remain_typed_and_private; tests/chat_db_mcp.rs::public_snapshot_service_event_payload_stays_private_across_mcp_reads", "All 58 variants pass production ingest and official MCP get/recent/context/thread/db.fetch_row privacy checks. Each recent-message request uses a separate disposable created_at window, so the 50-row page cap does not hide any fixture."
        if target == "service_event" and scenario == "search_if_applicable":
            return "NOT_APPLICABLE", "tests/chat_db_mcp.rs::public_snapshot_service_event_payload_stays_private_across_mcp_reads", "The selected public service event has no searchable text; private event payload fields are intentionally not search columns."
        if target == "link_preview" and scenario == "ingest":
            return "VERIFIED", "tests/postgres_migrations.rs::clean_test_database_applies_migrations_and_preserves_comment_job_lifecycle; tests/support/ingress_persistence.rs::assert_message_persistence_effects", "A typed disposable Message with link_preview_options passes ingress and retains preview metadata internally; the explicit privacy contract keeps generated preview data outside public projection."
        if target == "link_preview" and scenario in {"db_projection", "get_message", "recent", "context", "thread", "search_if_applicable", "client_roundtrip"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_link_preview_metadata_stays_private_but_message_text_is_searchable", "The official MCP client preserves an actual public link-preview message through fetch/get/recent/context/thread/search while keeping preview metadata and raw_json private, as specified by the inventory contract."
        if target == "service_event" and scenario == "ingest":
            return "VERIFIED", "tests/chat_db_mcp.rs::disposable_service_event_variants_remain_typed_and_private", "Every one of the 58 pinned service-event payloads is wrapped in a Bot API Update, deserialized to its exact MessageKind, and persisted through the production ingest service on the disposable database; fixture cleanup is asserted."
        if target == "unknown_future_variant":
            if scenario == "media_retrieval_if_applicable":
                return "NOT_APPLICABLE", "docs/MCP_TELEGRAM_CONTENT_INVENTORY.md", "An unknown nested block has no reviewed media schema; opaque block data is preserved privately and no file is guessed or fetched."
            if scenario in {"ingest", "db_projection", "get_message", "recent", "context", "thread", "search_if_applicable", "client_roundtrip"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::disposable_mcp_rich_message_suppresses_legacy_entity_coordinates; tests/chat_db_mcp.rs::disposable_unknown_message_kind_ingests_and_stays_private; tests/chat_db_mcp.rs::disposable_mcp_sensitive_structured_content_stays_private; src/telegram/type_inventory_tests.rs", "Unknown nested RichBlocks remain opaque and are projected only as bounded type markers; a new unknown top-level content discriminator and an additive field on known text both survive typed serialization/private ingest. Official MCP get/recent/context/thread/db.fetch_row/search outputs omit opaque markers, while known text remains typed. Unknown media is not guessed or fetched."
        return "NOT_RUN", "", "No content-specific fixture/oracle executed for this case."
    if scope == "author":
        if target == "via_bot":
            return "PARTIAL", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript; tests/chat_db_mcp.rs::local_production_chat_messages_project_each_file_media_flag; docs/MCP_EXTERNAL_SCHEMA_AUDIT_2026-11-28.md", "Local MCP and disposable SQL oracle preserve user_id separately from via_bot_id across count/search/recent/get/context/thread, and a production-snapshot get matches SQL. The connected client get_message omits via_bot_id, so end-to-end client parity is not met."
        if target == "other_bot":
            if scenario in {"count", "search", "recent", "get", "context", "thread", "db_comparison"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript", "A disposable second-bot fixture is checked through count/search/recent/get/context/thread; author identity and null via_bot_id are also compared with the independent SQL view."
        if target == "self_bot" and scenario in {"count", "search", "recent", "get"}:
            return "PARTIAL", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp; docs/MCP_EXTERNAL_SCHEMA_AUDIT_2026-11-28.md", "Local MCP matched the snapshot oracle; the connected client still returns zero for the known bot account, so end-to-end client acceptance fails."
        if target == "self_bot" and scenario in {"context", "thread"}:
            return "PARTIAL", "tests/chat_db_mcp.rs::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp; tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript", "Context/thread include the same deployed-bot row selected by the independent snapshot SQL oracle, and disposable fixture coverage remains; connected client parity is still external."
        if target == "self_bot" and scenario == "db_comparison":
            return "VERIFIED", "tests/chat_db_mcp.rs::public_snapshot_bot_author_count_matches_read_only_sql_oracle", "The local MCP bot-author count matches an independent count over public bot-authored snapshot rows; the database pool enforces default_transaction_read_only."
        if target == "sender_chat" and scenario in {"count", "search", "recent", "get", "context", "thread", "db_comparison"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript", "A disposable anonymous sender_chat fixture stays without user_id through search/recent/get/context/thread; literal count and sender_chat_id are checked against expected fixture values and the independent SQL view."
        if target == "auto_forward" and scenario in {"count", "search", "recent", "get", "context", "thread", "db_comparison"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript", "Automatic-forward inclusion is checked for search/count/recent with include_forwards disabled and enabled; direct get/context/thread preserve the row, and the independent SQL view confirms it is both forwarded and automatic."
        if target == "manual_forward" and scenario in {"count", "search", "recent", "get", "context", "thread", "db_comparison"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript", "A disposable human manual-forward fixture is hidden from default count/search/recent and exposed when include_forwards is enabled; direct get/context/thread retain is_forwarded, which is confirmed separately in the SQL view."
        if target == "missing_profile":
            if scenario in {"count", "search", "recent", "get", "context", "thread", "db_comparison"}:
                return "VERIFIED", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript", "A disposable message whose user_id has no profile is checked through count/search/recent/get/context/thread against the independent public SQL row/count oracle; author identity and text are preserved."
        if target == "human" and scenario in {"count", "search", "recent", "get", "context", "thread", "db_comparison"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript", "A human-authored via_bot message is checked through count/search/recent/get/context/thread; independent SQL confirms the author is a human, keeps user_id distinct from via_bot_id, and matches the message count."
        return "NOT_RUN", "", "No author-specific case oracle executed."
    if scope == "voice":
        if scenario in {"pending", "failed"}:
            return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers; migrations/20261129210000_mcp_voice_error_redaction.sql", "Disposable MCP fixtures verify each lifecycle status remains explicit, pending/failed transcript text is null, and internal worker diagnostics are withheld from the public view."
        if scenario == "duplicate_jobs":
            return "VERIFIED", "tests/postgres_migrations.rs::assert_voice_transcription_job_lifecycle", "Duplicate enqueues for one (chat_id, message_id) return no second job and independent SQL confirms exactly one stored job."
        if scenario == "long_text":
            return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers; src/features/chat_read_api/query.rs::read_text", "A long Unicode transcript is explicitly marked truncated in voice.list_transcripts, remains searchable by a unique suffix, and is reconstructed exactly through revision-checked db.read_text pages."
        if scenario == "edited_or_deleted":
            return "VERIFIED", "tests/chat_db_mcp.rs::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers; migrations/20261129220000_mcp_voice_source_visibility.sql", "An edited voice caption stays linked to its sent transcript; spam-hidden and bot-deleted source messages disappear from voice.list_transcripts, db.select, and chat search."
        if scenario in {"sent_transcript", "unique_phrase_search"}:
            return "PARTIAL", "tests/chat_db_mcp.rs::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript; docs/MCP_EXTERNAL_SCHEMA_AUDIT_2026-11-28.md", "Local transcript projection and exact phrase search pass; connected client does not expose transcription on chat.get_message and its transcript-list schema has no filters."
        if scenario in {"pending", "failed", "duplicate_jobs", "long_text", "edited_or_deleted"}:
            return "PARTIAL", "tests/postgres_migrations.rs::assert_voice_transcription_job_lifecycle; docs/MCP_LONG_TEXT.md", "Lifecycle or continuation contract has targeted coverage; full MCP round-trip state matrix is incomplete."
    if scope == "media":
        if scenario == "5MiB_exact":
            return "VERIFIED", "src/mcp/tools/media.rs::declared_and_provider_reported_boundary_limits_are_downloadable", "Declared and provider-reported exact per-file boundaries are accepted through the full download path."
        if scenario == "5MiB_minus_1":
            return "VERIFIED", "src/mcp/tools/media.rs::declared_and_provider_reported_boundary_limits_are_downloadable", "A declared and provider-reported file one byte below the limit downloads successfully through the full path."
        if scenario == "5MiB_plus_1":
            return "VERIFIED", "src/mcp/tools/media.rs::declared_oversize_is_rejected_before_calling_telegram; provider_reported_oversize_is_rejected_before_file_download", "Declared oversize is rejected before network access and provider-reported oversize before binary download."
        if scenario == "unsupported_type":
            return "VERIFIED", "tests/chat_db_mcp.rs::fixture_media_lookup_returns_all_photos_from_an_album", "A non-file location message yields no media attachment through the scoped private media view."
        if scenario == "forbidden_message":
            return "VERIFIED", "tests/chat_db_mcp.rs::fixture_media_lookup_returns_all_photos_from_an_album", "Spam-marked and deleted messages yield no media attachment through the scoped private media view."
        if scenario == "upstream_timeout":
            return "VERIFIED", "src/mcp/tools/media.rs::provider_timeout_is_reported_without_returning_partial_media", "A delayed fake Telegram API triggers the timeout path and does not return partial bytes."
    return "NOT_RUN", "", "No authoritative execution evidence mapped to this archived case."


def main() -> None:
    with SOURCE.open(newline="", encoding="utf-8") as source:
        archived_rows = list(csv.DictReader(source))
    with SUPPLEMENT.open(newline="", encoding="utf-8") as supplement:
        supplemental_rows = list(csv.DictReader(supplement))
    with SECURITY_SUPPLEMENT.open(newline="", encoding="utf-8") as security_supplement:
        security_rows = list(csv.DictReader(security_supplement))
    if len(archived_rows) != 688:
        raise SystemExit(f"expected the archived 688-case matrix, found {len(archived_rows)}")
    if len(supplemental_rows) != 75:
        raise SystemExit(f"expected 75 supplemental Telegram fixture cases, found {len(supplemental_rows)}")
    expected_scopes = {"update_kind": 30, "media_kind": 21, "rich_block": 24}
    actual_scopes = {scope: sum(row["scope"] == scope for row in supplemental_rows) for scope in expected_scopes}
    if actual_scopes != expected_scopes:
        raise SystemExit(f"unexpected supplemental fixture inventory: {actual_scopes}")
    expected_security_ids = {f"M10{index:02}" for index in range(1, 12)}
    actual_security_ids = {row["case_id"] for row in security_rows}
    if actual_security_ids != expected_security_ids or len(security_rows) != len(expected_security_ids):
        raise SystemExit(f"unexpected MCP-10 security inventory: {sorted(actual_security_ids)}")
    rows = archived_rows + supplemental_rows + security_rows
    identifiers = [row["case_id"] for row in rows]
    if len(set(identifiers)) != len(identifiers):
        raise SystemExit("archived and supplemental matrix case IDs must be unique")
    fields = list(rows[0]) + ["execution_status", "evidence", "notes"]
    with OUTPUT.open("w", newline="", encoding="utf-8") as output:
        writer = csv.DictWriter(output, fieldnames=fields)
        writer.writeheader()
        for row in rows:
            row["execution_status"], row["evidence"], row["notes"] = result(row)
            writer.writerow(row)
    print(f"annotated {len(archived_rows)} archived + {len(supplemental_rows)} typed-variant + {len(security_rows)} MCP-10 security cases into {OUTPUT.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
