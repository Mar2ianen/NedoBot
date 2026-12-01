#!/bin/sh
set -eu

# The single PostgreSQL lifecycle test retains a large async future on its test
# thread. 8 MiB passes locally and in CI; 2 MiB overflows, so keep a bounded 4x
# margin without reserving the old 32 MiB per test thread.
export RUST_MIN_STACK=${RUST_MIN_STACK:-8388608}
# Limit simultaneous full-feature binary links on developer workstations.
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}

TEST_DATABASE_URL=postgres://tg_ai_bot_dev:tg_ai_bot_dev@127.0.0.1:5433/tg_ai_bot_test
TEST_DATABASE_URL_B=postgres://tg_ai_bot_dev:tg_ai_bot_dev@127.0.0.1:5433/tg_ai_bot_test_b
TEST_PRODUCTION_SNAPSHOT_URL=${TEST_PRODUCTION_SNAPSHOT_URL:-}

./scripts/dev_db.sh reset-test
DATABASE_URL="$TEST_DATABASE_URL" cargo run --quiet --locked --bin migrate
DATABASE_URL="$TEST_DATABASE_URL_B" cargo run --quiet --locked --bin migrate
python3 scripts/run_cargo_test_checked.py cargo test --workspace --all-targets --locked
run_test() {
    python3 scripts/run_cargo_test_checked.py cargo test --locked "$@"
}
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --features flood --lib features::flood_shadow::tests::observer_reads_only_the_requested_chat_and_topic -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test postgres_migrations -- --ignored
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test adversarial_harness post_comment_sql_matches_reference_lease_and_delivery_trace -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test adversarial_harness generated_post_comment_claims_reject_stale_and_duplicate_delivery -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::user_profiles::enrichment::tests::saturated_and_closed_queue_preserves_ingested_audit_intents -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::user_profiles::enrichment::tests::two_chats_share_profile_fetch_but_keep_both_audits -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::user_profiles::enrichment::tests::fast_audit_ack_fences_revisions_and_reclaims -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::qr_url::tests::qr_worker_persists_fresh_alias_relation_and_rejects_superseded_media -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib telegram::manual_moderation::tests::username_sanctions_require_live_ownership_and_resume_preserves_provenance -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::voice::pipeline::tests::voice_partial_delivery_is_persisted_and_never_replayed_after_restart -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib db::url_evidence::tests::database_evidence_is_redacted_replaceable_and_backfillable -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::new_user_analysis::tests::url_shadow_observations_are_separate_and_private -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::new_user_analysis::tests::url_shadow_lock_serializes_same_user_without_blocking_other_users -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::new_user_analysis::tests::cancelled_url_shadow_refresh_releases_its_session_lock -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::new_user_analysis::tests::qr_only_evidence_refreshes_shadow_and_removed_links_clear_positive_state -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --bin export_url_inventory tests::export_separates_current_flags_from_latest_operator_labels -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib features::url_relations::tests::current_username_aliases_resolve_only_fresh_unique_owners -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --features manual-moderation --test manual_moderation -- --ignored
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp transport::ask_mcp_client_starts_canonical_rmcp_child_with_env_clear_allowlist -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp visibility::public_mcp_projects_bot_sender_chat_and_sent_voice_transcript -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp ingress::disposable_update_ingress_roundtrips_through_official_mcp_client -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp rich_message::disposable_mcp_rich_message_suppresses_legacy_entity_coordinates -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp visibility::disposable_mcp_sensitive_structured_content_stays_private -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp media::fixture_media_lookup_returns_all_photos_from_an_album -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp limits::db_read_text_jsonb_limit_accepts_exact_boundary_and_rejects_one_byte_over -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --lib mcp::server::tests::get_media_tool_keeps_hidden_and_foreign_files_out_of_mcp -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp concurrency::postgres_pool_acquire_timeout_recovers_after_saturation -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp isolation::mcp_readonly_pool_rejects_writes_and_serves_reads_afterward -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp concurrency::timed_out_postgres_statement_recovers_readonly_pool -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp concurrency::timed_out_postgres_statement_does_not_starve_parallel_read_pool -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp load::latency::bounded_public_snapshot_mcp_reads_report_latency_percentiles -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp pagination::db_select_offset_cursor_observes_inserts_between_pages -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" run_test --test chat_db_mcp pagination::db_select_pages_survive_concurrent_edits_and_inserts -- --ignored --exact
TEST_DATABASE_URL="$TEST_DATABASE_URL" TEST_DATABASE_URL_B="$TEST_DATABASE_URL_B" run_test --test chat_db_mcp isolation::independent_community_databases_generate_manifests_and_start_isolated_mcp_servers -- --ignored --exact
TEST_PRIVATE_HISTORY_DATABASE_URL_A="$TEST_DATABASE_URL" TEST_PRIVATE_HISTORY_DATABASE_URL_B="$TEST_DATABASE_URL_B" run_test --test private_url_history two_synthetic_databases_extract_only_their_scoped_messages_and_qr_hashes -- --ignored --exact
if [ -n "$TEST_PRODUCTION_SNAPSHOT_URL" ]; then
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::projections::public_snapshot_bot_author_count_matches_read_only_sql_oracle -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::catalog::public_snapshot_identity_observation_keys_match_mcp -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::roundtrip::public_snapshot_all_mcp_tool_outputs_are_client_deserializable_objects -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::projections::public_snapshot_custom_emoji_entities_are_typed_and_redacted -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::projections::public_snapshot_poll_projection_exposes_only_safe_aggregate_data -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::projections::public_snapshot_service_event_payload_stays_private_across_mcp_reads -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::projections::public_snapshot_link_preview_metadata_stays_private_but_message_text_is_searchable -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp schema::public_snapshot_schema_generated_invalid_filter_values_are_rejected -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::roundtrip::public_snapshot_all_canonical_messages_deserialize_and_roundtrip -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::catalog::public_snapshot_catalog_and_message_keys_are_exhaustively_retrievable_over_mcp -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::roundtrip::local_production_long_llm_prompt_is_fully_retrievable_via_mcp -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp snapshot::roundtrip::local_production_large_jsonb_cells_are_fully_retrievable_via_mcp -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp media::local_production_chat_messages_project_each_file_media_flag -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp media::local_production_media_lookup_returns_the_complete_album -- --ignored --exact
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp load::latency::bounded_public_snapshot_mcp_reads_report_latency_percentiles -- --ignored --exact --nocapture
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --test chat_db_mcp load::contention::public_snapshot_shared_mcp_pool_reports_pending_request_pressure -- --ignored --exact --nocapture
    TEST_DATABASE_URL="$TEST_PRODUCTION_SNAPSHOT_URL" run_test --lib mcp::server::tests::public_snapshot_media_download_handles_concurrent_clients -- --ignored --exact --nocapture
else
    echo "Skipping full local production snapshot reads; set TEST_PRODUCTION_SNAPSHOT_URL to enable them"
fi
