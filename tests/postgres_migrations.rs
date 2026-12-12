use std::{
    io::{ErrorKind, Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::sync_channel,
    },
};

use axum::{Json, Router, routing::post};
use chrono::{DateTime, Duration, TimeZone, Utc};
use sqlx::{
    PgPool, Row,
    postgres::{PgConnectOptions, PgPoolOptions},
    query, query_as, query_scalar,
};
use teloxide::utils::time::TimeContext;
use teloxide::{
    Bot,
    prelude::ChatId,
    types::{InputRichMessage, Message, MessageId},
};
use teloxide_antispam::policy::AutoAction;
use teloxide_antispam::scoring::ScoreComponents;
use uuid::Uuid;

use tg_ai_bot_teloxide::{
    community::ChatRegistry,
    config::Config,
    db::telegram::{
        UserProfileDetails, mark_user_profile_refresh_error, update_user_profile_details,
        upsert_user_profile, user_profile_needs_refresh,
    },
    features::{
        ask::{
            conversation_memory::{self, ConversationScope, ConversationTurn},
            notes::{
                AgentNoteScope, add_user_note_from_explicit_request, add_user_note_from_search,
            },
            profile::AgentProfile,
        },
        ask::{
            repo::{CreateAskRunParams, RenderAudit, finish_delivery, finish_run},
            types::AskRunStatus,
        },
        auto_moderation::decide_enforcement_for_audit,
        chat_read_api::{
            service as chat_read_service,
            types::{MessageMatch, MessageSearchRequest, MessageSort, SemanticSearchConfig},
        },
        chat_retrieval::{
            EmbeddingJob, claim_embedding_jobs, enqueue_message_embedding_if_enabled,
            mark_embedding_failed, mark_embedding_ready,
        },
        first_comment::repo::{
            CommentErrorKind, CreatePostCommentJobParams, FinalizePostCommentSent,
            LlmGenerationInsert, OperatorAuditParams, begin_post_comment_delivery,
            claim_delivery_unknown_post_comment_for_operator_retry, claim_next_post_comment_job,
            create_post_comment_job, finalize_post_comment_sent, load_recent_bot_comments,
            mark_delivery_unknown_post_comment_delivered,
            mark_delivery_unknown_post_comment_failed,
            mark_operator_retry_post_comment_terminal_failed, mark_post_comment_delivery_unknown,
            mark_post_comment_pre_send_failed, mark_post_comment_send_rejected,
        },
        ingest::ingest_message,
        jobs::{claim::CasResult, observability::load_job_lifecycle_report},
        labels::{LabelSource, SpamLabel, read_journal, record_not_spam, record_spam},
        memory::embedding::EMBEDDINGGEMMA2_MODEL_ID,
        memory::service::{
            HistoryEntryCompletion, claim_next_history_entry, finalize_history_entry,
            finalize_history_failed, finalize_history_retry, load_relevant_memory_notes,
        },
        new_user_audit::repo::{
            NewUserAuditJobParams, NewUserAuditStatus, claim_next_new_user_audit_job,
            enqueue_new_user_audit_job, finalize_new_user_audit_job,
            has_materialized_audit_for_first_message, latest_audit_trigger_fingerprint,
            mark_new_user_audit_failed, mark_new_user_audit_materialization_retry,
            mark_new_user_audit_materialization_stale, mark_new_user_audit_retry,
            materialize_new_user_audit_job, reopen_obsolete_materialization_in_transaction,
            supersede_unneeded_new_user_audit_jobs_in_transaction,
            sync_spam_review_from_audit_in_transaction,
        },
        new_user_audit::service::process_next_new_user_audit_job,
        reports::{ReportCreation, ReportTarget, create_report, load_report},
        risk_captcha::{CaptchaCallbackOutcome, mark_solving, record_wrong_answer, set_passed},
        spam_review::{
            apply_callback, claim_next_review_delivery, create_review,
            mark_review_delivery_succeeded, send_review, suppress_pending_review_deliveries,
        },
        stats::{
            render_html, render_rich, repo as stats_repo,
            types::{AttractionMetrics, ChatStatsReportData, ReportWindow, StatsPeriod},
        },
        user_profiles::service::{RefreshUserProfilesQuery, load_user_ids},
        voice::{
            repo::{
                VoiceJobPhase, VoiceTransition, claim_next_voice_job, claim_voice_job,
                enqueue_voice_job, mark_voice_job_delivery_unknown, mark_voice_job_phase,
                mark_voice_job_retry_or_failed, recover_expired_voice_deliveries,
                save_progress_message,
            },
            types::{VoiceMedia, VoiceMediaKind},
        },
    },
    telegram::delivery::{DeliveryEffect, TelegramSendPort},
};

#[path = "support/local_cascade.rs"]
mod local_cascade;

#[path = "support/mcp_text_pages.rs"]
mod mcp_text_pages;
#[path = "support/membership_history.rs"]
mod membership_history;

#[path = "support/decision_shadow.rs"]
mod decision_shadow;

#[path = "support/ingress_persistence.rs"]
mod ingress_persistence;

type ReviewDeliveryPauseState = (i64, String, Option<String>, bool, Option<i32>);

struct AcknowledgingSendPort {
    calls: AtomicUsize,
    message: Message,
}

impl AcknowledgingSendPort {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            message: serde_json::from_value(serde_json::json!({
                "message_id": 9_400_201,
                "date": 1_700_000_000,
                "chat": {"id": -1001932061163_i64, "type": "supergroup", "title": "Test"},
                "text": "acknowledged test comment"
            }))
            .expect("test Telegram response must deserialize"),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn acknowledged(&self) -> DeliveryEffect<Message> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        DeliveryEffect::Confirmed(self.message.clone())
    }
}

#[async_trait::async_trait]
impl TelegramSendPort for AcknowledgingSendPort {
    async fn send_html_reply(&self, _: ChatId, _: MessageId, _: String) -> DeliveryEffect<Message> {
        self.acknowledged()
    }

    async fn send_rich_message_reply(
        &self,
        _: ChatId,
        _: MessageId,
        _: InputRichMessage,
    ) -> DeliveryEffect<Message> {
        self.acknowledged()
    }

    async fn send_document_reply(
        &self,
        _: ChatId,
        _: MessageId,
        _: String,
        _: String,
    ) -> DeliveryEffect<Message> {
        self.acknowledged()
    }
}

#[path = "support/risk_captcha_cleanup.rs"]
mod risk_captcha_cleanup;

#[path = "support/known_spammer_risk.rs"]
mod known_spammer_risk;

#[path = "support/url_alias_churn.rs"]
mod url_alias_churn;

#[tokio::test]
#[ignore = "run with ./scripts/test.sh against the local test database"]
async fn clean_test_database_applies_migrations_and_preserves_comment_job_lifecycle() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must be set by scripts/test.sh");
    let pool = PgPool::connect(&database_url)
        .await
        .expect("local test database must be reachable");

    assert_lols_mirror_retirement_upgrade(&pool).await;
    assert_clean_database_migrations(&pool).await;
    assert_ingest_disabled_is_noop(&pool).await;
    membership_history::assert_membership_history(&pool).await;
    decision_shadow::assert_decision_shadow(&pool).await;
    local_cascade::assert_local_cascade(&pool).await;
    assert_userstatus_post_comment_count_backfill(&pool).await;
    assert_userstatus_totals_covering_index(&pool).await;
    assert_report_outbox_lifecycle(&pool).await;
    assert_report_contract(&pool).await;
    assert_report_deduplication_and_card_query(&pool).await;
    assert_spam_label_events(&pool).await;
    assert_auto_moderation_evidence_gate(&pool).await;
    assert_risk_captcha_state_transitions(&pool).await;
    risk_captcha_cleanup::assert_cleanup(&pool).await;
    known_spammer_risk::assert_known_spammer_is_rechecked(&pool).await;
    url_alias_churn::assert_current_alias_resolution(&pool).await;
    assert_review_decisions_write_spam_label_events(&pool).await;
    assert_ask_time_render_audit(&pool).await;
    assert_spam_review_safety_backfill_upgrade(&pool).await;
    assert_post_comment_delivery_lifecycle_upgrade(&pool).await;
    assert_sent_comment_requires_sent_at(&pool).await;
    assert_comment_job_lifecycle(&pool).await;
    assert_public_mcp_scope(&pool).await;
    assert_mcp_instance_scope_isolation(&pool).await;
    assert_chat_search_quality_path(&pool).await;
    assert_rich_backfill_and_exact_word_counts(&pool).await;
    assert_retention_keeps_true_first_seen(&pool).await;
    assert_stats_renderers_share_period_data(&pool).await;
    assert_export_reaction_backfill_is_gap_only(&pool).await;
    assert_stats_rank_ties_follow_the_reference_order(&pool).await;
    assert_user_stats_username_uses_fresh_unique_alias(&pool).await;
    assert_feature_gated_jobs(&pool).await;
    assert_agent_note_contract(&pool).await;
    assert_ask_conversation_memory(&pool).await;
    assert_review_deduplication(&pool).await;
    assert_review_delivery_tolerates_missing_profile_rows(&pool).await;
    assert_low_risk_review_delivery_is_blocked_by_database(&pool).await;
    assert_paused_review_delivery_suppresses_unsent_cards(&pool).await;
    assert_new_user_audit_job_lifecycle(&pool).await;
    assert_unneeded_new_user_audit_preserves_local_review(&pool).await;
    assert_first_message_audit_requires_matching_materialization(&pool).await;
    assert_new_user_audit_text_change_reopens_completed_generation(&pool).await;
    assert_new_user_audit_generation_cas_requires_live_lease_and_current_version(&pool).await;
    assert_new_user_audit_enqueue_version_bump_reopens_completed_materialization(&pool).await;
    assert_local_only_refresh_reopens_obsolete_materialization(&pool).await;
    assert_audit_trigger_fingerprint_tracks_pending_and_in_flight_jobs(&pool).await;
    assert_stale_deterministic_audit_does_not_write_spam_label(&pool).await;
    assert_stale_materialization_result_is_distinct(&pool).await;
    assert_reputation_feature_order_upgrade(&pool).await;
    assert_new_user_audit_generation_finalizer_retries_real_transient_sqlstate(&database_url).await;
    assert_unified_enqueue_and_finalizer_share_lock_order(&pool).await;
    assert_successful_audit_replays_for_materialization(&pool).await;
    assert_audit_generation_is_durable_before_materialization(&pool).await;
    assert_new_user_audit_materialization_lifecycle(&pool).await;
    assert_text_observations_materialize_without_promoting_review_risk(&pool).await;
    assert_new_user_audit_generation_materialization_upgrade(&pool).await;
    assert_review_delivery_finalization_requires_current_claim(&pool).await;
    assert_review_delivery_payload_cas_blocks_replaced_and_lowered_risk(&pool).await;
    assert_stale_review_delivery_failure_does_not_finalize_replaced_payload(&pool).await;
    assert_review_delivery_retry_uses_consecutive_failures(&pool).await;
    assert_terminal_review_delivery_stays_closed(&pool).await;
    assert_post_comment_claim_skips_locked_oldest_row(&pool).await;
    assert_label_writer_roundtrip(&pool).await;
    assert_system_spam_label_transition(&pool).await;
    assert_spammer_avatar_embedding_label_gate(&pool).await;
    assert_comment_reconciliation_requires_operator_claim(&pool).await;
    assert_embedding_job_finalization_requires_current_claim(&pool).await;
    assert_post_history_entry_lease_lifecycle(&pool).await;
    assert_job_lifecycle_observability(&pool).await;
    assert_voice_transcription_job_lifecycle(&pool).await;
    assert_channel_scoring_migration_requeues_exhausted_materializations(&pool).await;
    ingress_persistence::assert_message_persistence_effects(&pool).await;
}

#[tokio::test]
#[ignore = "run with ./scripts/test.sh against the local test database"]
async fn post_comment_claim_skips_a_locked_oldest_ready_job() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must be set by scripts/test.sh");
    let pool = PgPool::connect(&database_url)
        .await
        .expect("local test database must be reachable");
    assert_post_comment_claim_skips_locked_oldest_row(&pool).await;
}

#[tokio::test]
#[ignore = "run with ./scripts/test.sh against the local test database"]
async fn captcha_wrong_answers_are_atomic_with_one_database_connection() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must be set by scripts/test.sh");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await
        .expect("local test database must be reachable");
    let id = Uuid::new_v4();
    let chat_id = -1_009_876_543_210_i64;
    let user_id = 9_876_543_210_i64;
    query(
        r#"insert into telegram_risk_captcha_challenges
               (id, chat_id, telegram_user_id, audit_job_id, risk_score, question,
                options, correct_option, restore_permissions, status, expires_at)
           values ($1, $2, $3, 1, 90, '1 + 1 = ?', '["2","3","4","5"]', 0,
                   '{}', 'pending', now() + interval '1 hour')"#,
    )
    .bind(id)
    .bind(chat_id)
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("synthetic pending captcha must be created");

    let (first, second, third) = tokio::join!(
        record_wrong_answer(&pool, id),
        record_wrong_answer(&pool, id),
        record_wrong_answer(&pool, id),
    );
    let outcomes = [
        first.expect("first wrong answer must commit"),
        second.expect("second wrong answer must commit"),
        third.expect("third wrong answer must commit"),
    ];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == CaptchaCallbackOutcome::Wrong { attempts_left: 2 })
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == CaptchaCallbackOutcome::Wrong { attempts_left: 1 })
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == CaptchaCallbackOutcome::Failed)
            .count(),
        1
    );
    let state: (i32, String) =
        query_as("select attempts, status from telegram_risk_captcha_challenges where id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("concurrent captcha state must remain readable");
    assert_eq!(state, (3, "failed".to_owned()));
    assert_eq!(
        record_wrong_answer(&pool, id)
            .await
            .expect("closed captcha must reject a late callback"),
        CaptchaCallbackOutcome::Stale
    );
    query("delete from telegram_risk_captcha_challenges where id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .expect("synthetic captcha must be removed");
}

fn synthetic_profile_user(id: i64, username: &str) -> teloxide::types::User {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "is_bot": false,
        "first_name": "Synthetic",
        "username": username
    }))
    .expect("synthetic Telegram profile must deserialize")
}

fn synthetic_profile_details(telegram_user_id: i64) -> UserProfileDetails {
    UserProfileDetails {
        telegram_user_id,
        chat_fetched: false,
        photos_fetched: false,
        username: None,
        active_usernames: None,
        first_name: None,
        last_name: None,
        bio: None,
        small_photo_file_id: None,
        small_photo_file_unique_id: None,
        big_photo_file_id: None,
        big_photo_file_unique_id: None,
        profile_photo_file_id: None,
        profile_photo_file_unique_id: None,
        profile_photo_width: None,
        profile_photo_height: None,
        profile_photo_count: None,
        emoji_status_custom_emoji_id: None,
        profile_accent_color_id: None,
        personal_channel_chat_id: None,
        personal_channel_title: None,
        personal_channel_username: None,
        personal_channel_message_count: None,
        personal_channel_last_message_id: None,
        personal_channel_last_message_at: None,
        personal_channel_last_text: None,
        personal_channel_has_adult_links: false,
        personal_channel_raw_json: None,
        personal_channel_refreshed_at: None,
        personal_channel_fetch_error: None,
        raw_json: serde_json::json!({}),
        profile_refresh_error: None,
    }
}

type PreservedProfileSnapshot = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    DateTime<Utc>,
    Option<String>,
);

type ProfileRetryState = (
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    i32,
    Option<String>,
);

fn synthetic_partial_profile_details(telegram_user_id: i64) -> UserProfileDetails {
    let mut details = synthetic_profile_details(telegram_user_id);
    details.photos_fetched = true;
    details.profile_photo_file_id = Some("retry-profile-file".to_owned());
    details.profile_photo_file_unique_id = Some("retry-profile-unique".to_owned());
    details.profile_photo_count = Some(3);
    // The reviewer counterexample: only `getChat` failed; photos and the
    // personal channel succeeded, so both snapshot timestamps stay non-null.
    details.personal_channel_refreshed_at = Some(Utc::now());
    details.profile_refresh_error = Some("getChat failed: synthetic timeout".to_owned());
    details
}

async fn load_profile_retry_state(pool: &PgPool, user_id: i64) -> ProfileRetryState {
    query_as(
        r#"
        select profile_refreshed_at, profile_refresh_retry_at,
               profile_refresh_failure_count, profile_refresh_error
        from telegram_user_profiles
        where telegram_user_id = $1
        "#,
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("profile retry state must be readable")
}

fn synthetic_profile_suffix() -> i64 {
    (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .as_nanos()
        % 900_000_000) as i64
}

#[tokio::test]
#[ignore = "run with ./scripts/test.sh against the local test database"]
async fn partial_profile_refresh_preserves_confirmed_username_and_aliases() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must be set by scripts/test.sh");
    let pool = PgPool::connect(&database_url)
        .await
        .expect("local test database must be reachable");
    let suffix = synthetic_profile_suffix();
    let user_id = 9_310_000_000_000 + suffix;
    let username = format!("a{suffix:08x}");

    upsert_user_profile(&pool, &synthetic_profile_user(user_id, &username))
        .await
        .expect("synthetic profile must be created");
    query(
        r#"
        update telegram_user_profiles
        set first_name = 'Confirmed',
            bio = 'confirmed bio',
            profile_photo_small_file_id = 'old-small-file',
            profile_photo_small_file_unique_id = 'old-small-unique',
            profile_photo_file_id = 'old-profile-file',
            profile_photo_file_unique_id = 'old-profile-unique',
            profile_photo_count = 1,
            profile_refreshed_at = '2020-01-01 00:00:00+00',
            profile_refresh_error = null
        where telegram_user_id = $1
        "#,
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("confirmed synthetic profile snapshot must be stored");
    let refreshed_before: DateTime<Utc> = query_scalar(
        "select profile_refreshed_at from telegram_user_profiles where telegram_user_id = $1",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("confirmed profile timestamp must be readable");

    // `getChat` failed while `getUserProfilePhotos` succeeded. This must not
    // turn the missing username into a confirmed username removal.
    let mut partial = synthetic_profile_details(user_id);
    partial.photos_fetched = true;
    partial.profile_photo_file_id = Some("new-profile-file".to_owned());
    partial.profile_photo_file_unique_id = Some("new-profile-unique".to_owned());
    partial.profile_photo_width = Some(64);
    partial.profile_photo_height = Some(64);
    partial.profile_photo_count = Some(2);
    partial.profile_refresh_error = Some("getChat failed: synthetic timeout".to_owned());
    update_user_profile_details(&pool, partial)
        .await
        .expect("partial profile refresh must commit");

    let preserved: PreservedProfileSnapshot = query_as(
        r#"
        select username, first_name, bio, profile_photo_small_file_id,
               profile_refreshed_at, profile_refresh_error
        from telegram_user_profiles
        where telegram_user_id = $1
        "#,
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("partially refreshed profile must be readable");
    assert_eq!(preserved.0.as_deref(), Some(username.as_str()));
    assert_eq!(preserved.1.as_deref(), Some("Confirmed"));
    assert_eq!(preserved.2.as_deref(), Some("confirmed bio"));
    assert_eq!(preserved.3.as_deref(), Some("old-small-file"));
    assert_eq!(
        preserved.4, refreshed_before,
        "a failed getChat must not claim a fresher profile snapshot"
    );
    assert_eq!(
        preserved.5.as_deref(),
        Some("getChat failed: synthetic timeout")
    );
    let updated_photo: Option<String> = query_scalar(
        "select profile_photo_file_id from telegram_user_profiles where telegram_user_id = $1",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("independently fetched profile photo must be stored");
    assert_eq!(updated_photo.as_deref(), Some("new-profile-file"));
    let alias_active: bool = query_scalar(
        r#"
        select is_active
        from telegram_username_aliases
        where telegram_peer_id = $1
          and peer_type = 'user'
          and source = 'user_update'
          and username_normalized = $2
        "#,
    )
    .bind(user_id)
    .bind(&username)
    .fetch_one(&pool)
    .await
    .expect("confirmed username alias must remain present");
    assert!(
        alias_active,
        "a failed getChat must not deactivate the last confirmed alias"
    );

    // A successful getChat without a username is authoritative and must clear
    // the alias, unlike the failed call above.
    let mut confirmed_removal = synthetic_profile_details(user_id);
    confirmed_removal.chat_fetched = true;
    confirmed_removal.photos_fetched = true;
    confirmed_removal.first_name = Some("Alice".to_owned());
    confirmed_removal.profile_photo_file_id = Some("new-profile-file".to_owned());
    confirmed_removal.profile_photo_file_unique_id = Some("new-profile-unique".to_owned());
    confirmed_removal.profile_photo_count = Some(2);
    update_user_profile_details(&pool, confirmed_removal)
        .await
        .expect("confirmed username removal must commit");

    let removed: (Option<String>, DateTime<Utc>, Option<String>) = query_as(
        "select username, profile_refreshed_at, profile_refresh_error from telegram_user_profiles where telegram_user_id = $1",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("confirmed removal must be readable");
    assert_eq!(removed.0, None);
    assert!(removed.1 > refreshed_before);
    assert_eq!(removed.2, None);
    let alias_active: bool = query_scalar(
        r#"
        select is_active
        from telegram_username_aliases
        where telegram_peer_id = $1
          and peer_type = 'user'
          and source = 'user_update'
          and username_normalized = $2
        "#,
    )
    .bind(user_id)
    .bind(&username)
    .fetch_one(&pool)
    .await
    .expect("historically confirmed alias must remain readable");
    assert!(
        !alias_active,
        "a successful getChat without a username must clear the alias"
    );

    query("delete from telegram_username_aliases where telegram_peer_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("synthetic alias fixture must be removed");
    query("delete from telegram_user_profiles where telegram_user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("synthetic profile fixture must be removed");
}

async fn wait_for_profile_observation_pause(pool: &PgPool, application_name: &str) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let paused: bool = query_scalar(
            r#"
            select exists(
                select 1
                from pg_stat_activity
                where datname = current_database()
                  and application_name = $1
                  and wait_event = 'PgSleep'
                  and query like '%telegram_profile_identity_observations%'
            )
            "#,
        )
        .bind(application_name)
        .fetch_one(pool)
        .await
        .expect("profile pause state must be readable");
        if paused {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "profile detail transaction did not reach the observation insert pause"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
#[ignore = "run with ./scripts/test.sh against the local test database"]
async fn concurrent_profile_refreshes_share_one_lock_order() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must be set by scripts/test.sh");
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&database_url)
        .await
        .expect("local test database must be reachable");
    let suffix = synthetic_profile_suffix();
    let user_id = 9_320_000_001_i64;
    let initial_username = format!("l{suffix:08x}");
    query("delete from telegram_username_aliases where telegram_peer_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("previous synthetic aliases must be removed");
    query("delete from telegram_user_profiles where telegram_user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("previous synthetic profile must be removed");
    upsert_user_profile(&pool, &synthetic_profile_user(user_id, &initial_username))
        .await
        .expect("synthetic profile must be created");

    let application_name = format!("synthetic-profile-lock-{suffix}");
    let details_pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(
            database_url
                .parse::<PgConnectOptions>()
                .expect("test database URL must parse")
                .application_name(&application_name),
        )
        .await
        .expect("profile detail pool must connect");

    query(
        "drop trigger if exists synthetic_profile_pause on telegram_profile_identity_observations",
    )
    .execute(&pool)
    .await
    .expect("previous profile pause trigger must be removable");
    query("drop function if exists synthetic_profile_pause()")
        .execute(&pool)
        .await
        .expect("previous profile pause function must be removable");
    query(
        "create function synthetic_profile_pause() returns trigger language plpgsql as $$ begin perform pg_sleep(1.0); return new; end; $$",
    )
    .execute(&pool)
    .await
    .expect("profile pause trigger function must be created");
    query(
        "create trigger synthetic_profile_pause before insert on telegram_profile_identity_observations for each row when (new.telegram_user_id = 9320000001) execute function synthetic_profile_pause()",
    )
    .execute(&pool)
    .await
    .expect("profile pause trigger must be created");

    let mut details = synthetic_profile_details(user_id);
    details.chat_fetched = true;
    details.photos_fetched = true;
    details.username = Some(format!("d{suffix:08x}"));
    details.first_name = Some("Refresh".to_owned());
    let details_task =
        tokio::spawn(async move { update_user_profile_details(&details_pool, details).await });
    wait_for_profile_observation_pause(&pool, &application_name).await;

    let upsert_pool = pool.clone();
    let upsert_task = tokio::spawn(async move {
        upsert_user_profile(
            &upsert_pool,
            &synthetic_profile_user(user_id, &format!("u{suffix:08x}")),
        )
        .await
    });

    let joined = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        (
            details_task.await.expect("detail writer task must join"),
            upsert_task.await.expect("upsert writer task must join"),
        )
    })
    .await
    .expect("concurrent profile writers must not hang");

    query("drop trigger synthetic_profile_pause on telegram_profile_identity_observations")
        .execute(&pool)
        .await
        .expect("profile pause trigger must be removed");
    query("drop function synthetic_profile_pause()")
        .execute(&pool)
        .await
        .expect("profile pause trigger function must be removed");

    joined
        .0
        .expect("profile detail writer must not be a deadlock victim");
    joined
        .1
        .expect("profile upsert writer must not be a deadlock victim");
    let active_aliases: i64 = query_scalar(
        r#"
        select count(*)
        from telegram_username_aliases
        where telegram_peer_id = $1
          and peer_type = 'user'
          and is_active
        "#,
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("active alias count must be readable");
    assert_eq!(
        active_aliases, 1,
        "one serialized profile writer must leave one current alias"
    );

    query("delete from telegram_username_aliases where telegram_peer_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("synthetic alias fixture must be removed");
    query("delete from telegram_user_profiles where telegram_user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("synthetic profile fixture must be removed");
}

#[tokio::test]
#[ignore = "run with ./scripts/test.sh against the local test database"]
async fn partial_profile_refresh_retries_after_bounded_cooldown() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must be set by scripts/test.sh");
    let pool = PgPool::connect(&database_url)
        .await
        .expect("local test database must be reachable");
    let suffix = synthetic_profile_suffix();
    let user_id = 9_330_000_000_000 + suffix;
    let chat_id = -1_009_330_000_000 - suffix;
    let username = format!("r{suffix:08x}");

    query("delete from telegram_username_aliases where telegram_peer_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("previous synthetic aliases must be removed");
    query("delete from telegram_chat_users where chat_id = $1 and telegram_user_id = $2")
        .bind(chat_id)
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("previous synthetic chat user must be removed");
    query("delete from telegram_user_profiles where telegram_user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("previous synthetic profile must be removed");

    upsert_user_profile(&pool, &synthetic_profile_user(user_id, &username))
        .await
        .expect("synthetic profile must be created");
    // Both snapshots are already confirmed. Only `getChat` will fail, so the
    // scheduler must use `profile_refresh_error`, not a missing timestamp.
    query(
        r#"
        update telegram_user_profiles
        set profile_refreshed_at = '2020-01-01 00:00:00+00',
            personal_channel_refreshed_at = '2020-01-02 00:00:00+00',
            profile_refresh_error = null,
            profile_refresh_failure_count = 0,
            profile_refresh_retry_at = null
        where telegram_user_id = $1
        "#,
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("confirmed synthetic profile snapshots must be stored");
    query(
        "insert into telegram_chat_users (chat_id, telegram_user_id, first_message_id) values ($1, $2, 301)",
    )
    .bind(chat_id)
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("synthetic chat user must be created");
    let refreshed_before: DateTime<Utc> = query_scalar(
        "select profile_refreshed_at from telegram_user_profiles where telegram_user_id = $1",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("confirmed profile timestamp must be readable");

    update_user_profile_details(&pool, synthetic_partial_profile_details(user_id))
        .await
        .expect("partial profile refresh must commit");

    let state = load_profile_retry_state(&pool, user_id).await;
    assert_eq!(
        state.0,
        Some(refreshed_before),
        "a partial failure must keep the last successful profile snapshot"
    );
    assert_eq!(
        state.2, 1,
        "a partial failure must start the retry backoff counter"
    );
    assert_eq!(
        state.3.as_deref(),
        Some("getChat failed: synthetic timeout")
    );
    let first_retry_at = state.1.expect("a partial failure must schedule a retry");
    let now = Utc::now();
    assert!(
        first_retry_at > now,
        "the first retry must not be due immediately"
    );
    assert!(
        first_retry_at <= now + Duration::minutes(2),
        "the first retry must stay inside the bounded first cooldown"
    );

    let preserved_username: Option<String> =
        query_scalar("select username from telegram_user_profiles where telegram_user_id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .expect("partially refreshed username must be readable");
    assert_eq!(preserved_username.as_deref(), Some(username.as_str()));
    let alias_active: bool = query_scalar(
        r#"
        select is_active
        from telegram_username_aliases
        where telegram_peer_id = $1
          and peer_type = 'user'
          and source = 'user_update'
          and username_normalized = $2
        "#,
    )
    .bind(user_id)
    .bind(&username)
    .fetch_one(&pool)
    .await
    .expect("confirmed username alias must remain present");
    assert!(
        alias_active,
        "a partial failure must not deactivate the last confirmed alias"
    );

    assert!(
        !user_profile_needs_refresh(&pool, user_id)
            .await
            .expect("profile refresh state must be readable"),
        "the scheduler must not retry before the cooldown expires"
    );
    let selection = RefreshUserProfilesQuery {
        chat_id,
        limit: 10,
        include_refreshed: false,
        only_spammers: false,
    };
    assert!(
        load_user_ids(&pool, &selection)
            .await
            .expect("batch profile selection must execute")
            .is_empty(),
        "the batch refresher must also respect the cooldown"
    );

    query(
        "update telegram_user_profiles set profile_refresh_retry_at = now() - interval '1 second' where telegram_user_id = $1",
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("synthetic cooldown must be rewound");
    assert!(
        user_profile_needs_refresh(&pool, user_id)
            .await
            .expect("profile refresh state must be readable"),
        "the scheduler must retry a partial failure once the cooldown expires"
    );
    assert_eq!(
        load_user_ids(&pool, &selection)
            .await
            .expect("batch profile selection must execute"),
        vec![user_id],
        "the batch refresher must pick the profile up when the cooldown expires"
    );

    // A second failure must increase, not reset, the backoff delay.
    update_user_profile_details(&pool, synthetic_partial_profile_details(user_id))
        .await
        .expect("second partial profile refresh must commit");
    let state = load_profile_retry_state(&pool, user_id).await;
    assert_eq!(state.2, 2);
    let second_retry_at = state
        .1
        .expect("second partial failure must schedule a retry");
    let now = Utc::now();
    assert!(
        second_retry_at > now + Duration::seconds(60),
        "the second retry must use the exponential step, not the base delay"
    );
    assert!(
        second_retry_at < now + Duration::minutes(3),
        "the second retry must stay inside the exponential step"
    );

    // A corrupted or very large counter must not produce an unbounded delay.
    query(
        r#"
        update telegram_user_profiles
        set profile_refresh_failure_count = 100,
            profile_refresh_retry_at = now() - interval '1 second'
        where telegram_user_id = $1
        "#,
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("synthetic backoff counter must be seeded");
    update_user_profile_details(&pool, synthetic_partial_profile_details(user_id))
        .await
        .expect("capped partial profile refresh must commit");
    let state = load_profile_retry_state(&pool, user_id).await;
    assert_eq!(state.2, 101);
    let capped_retry_at = state.1.expect("capped failure must schedule a retry");
    let now = Utc::now();
    assert!(
        capped_retry_at > now + Duration::hours(5) + Duration::minutes(58),
        "the retry delay must remain close to the six-hour cap"
    );
    assert!(
        capped_retry_at < now + Duration::hours(6) + Duration::minutes(2),
        "the retry delay must never exceed the six-hour cap"
    );
    assert!(
        !user_profile_needs_refresh(&pool, user_id)
            .await
            .expect("profile refresh state must be readable"),
        "the capped retry must still respect the cooldown"
    );

    // A total failure must schedule a retry without pretending the profile
    // snapshot is fresh.
    mark_user_profile_refresh_error(&pool, user_id, "all profile APIs failed")
        .await
        .expect("total profile refresh error must be stored");
    let state = load_profile_retry_state(&pool, user_id).await;
    assert_eq!(
        state.0,
        Some(refreshed_before),
        "a total failure must keep the last successful profile snapshot"
    );
    assert_eq!(state.2, 102);
    assert_eq!(state.3.as_deref(), Some("all profile APIs failed"));
    assert!(
        state.1.expect("total failure must schedule a retry") > Utc::now(),
        "a total failure must schedule a future retry"
    );
    assert!(
        !user_profile_needs_refresh(&pool, user_id)
            .await
            .expect("profile refresh state must be readable")
    );

    // A successful refresh must clear the whole retry state.
    let mut success = synthetic_profile_details(user_id);
    success.chat_fetched = true;
    success.photos_fetched = true;
    success.username = Some(username.clone());
    success.active_usernames = Some(vec![username.clone()]);
    success.first_name = Some("Retried".to_owned());
    success.personal_channel_refreshed_at = Some(Utc::now());
    update_user_profile_details(&pool, success)
        .await
        .expect("successful profile refresh must commit");
    let state = load_profile_retry_state(&pool, user_id).await;
    assert_eq!(state.1, None, "success must clear the scheduled retry");
    assert_eq!(state.2, 0, "success must reset the backoff counter");
    assert_eq!(state.3, None, "success must clear the refresh error");
    assert!(
        state
            .0
            .expect("successful refresh must set the snapshot time")
            > refreshed_before
    );
    assert!(
        !user_profile_needs_refresh(&pool, user_id)
            .await
            .expect("profile refresh state must be readable")
    );

    query("delete from telegram_username_aliases where telegram_peer_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("synthetic alias fixture must be removed");
    query("delete from telegram_chat_users where chat_id = $1 and telegram_user_id = $2")
        .bind(chat_id)
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("synthetic chat user must be removed");
    query("delete from telegram_user_profiles where telegram_user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("synthetic profile fixture must be removed");
}

async fn assert_ingest_disabled_is_noop(pool: &PgPool) {
    const CHAT_ID: i64 = -100_900_333;
    const MESSAGE_ID: i32 = 900_333;
    const USER_ID: i64 = 900_333;

    query("delete from telegram_messages where chat_id = $1 and message_id = $2")
        .bind(CHAT_ID)
        .bind(MESSAGE_ID)
        .execute(pool)
        .await
        .expect("synthetic ingress fixture cleanup must succeed");
    query("delete from telegram_user_profiles where telegram_user_id = $1")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("synthetic profile fixture cleanup must succeed");

    let example_profile = format!(
        "{}/config/llm_profiles.toml.example",
        env!("CARGO_MANIFEST_DIR")
    );
    let previous_profile_path = std::env::var_os("LLM_PROFILES_PATH");
    unsafe { std::env::set_var("LLM_PROFILES_PATH", &example_profile) };
    let config_result = Config::from_env();
    unsafe {
        if let Some(previous_profile_path) = previous_profile_path {
            std::env::set_var("LLM_PROFILES_PATH", previous_profile_path);
        } else {
            std::env::remove_var("LLM_PROFILES_PATH");
        }
    }
    let mut config = config_result.expect("committed example runtime config must load");
    let chat = config
        .community
        .chats
        .get_mut("main")
        .expect("committed test config must include main chat");
    chat.id = CHAT_ID;
    chat.ingest = false;
    config.discussion_chat_id = CHAT_ID;
    config.chat_registry = ChatRegistry::new(&config.community)
        .expect("synthetic disabled-ingest chat registry must build");

    let message: Message = serde_json::from_value(serde_json::json!({
        "message_id": MESSAGE_ID,
        "date": 1_700_000_000,
        "chat": {"id": CHAT_ID, "type": "supergroup", "title": "Synthetic"},
        "from": {"id": USER_ID, "is_bot": false, "first_name": "Synthetic"},
        "text": "synthetic https://example.invalid/disabled-ingest"
    }))
    .expect("synthetic Message must decode");

    assert!(matches!(
        ingest_message(pool, &message, &config)
            .await
            .expect("disabled ingest must return without an error"),
        tg_ai_bot_teloxide::features::ingest::IngressOutcome::Ignored {
            reason: tg_ai_bot_teloxide::features::ingest::IngressSkipReason::IngestDisabled,
            ..
        }
    ));
    let message_rows: i64 = query_scalar(
        "select count(*) from telegram_messages where chat_id = $1 and message_id = $2",
    )
    .bind(CHAT_ID)
    .bind(MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("synthetic message row count must be queryable");
    let profile_rows: i64 =
        query_scalar("select count(*) from telegram_user_profiles where telegram_user_id = $1")
            .bind(USER_ID)
            .fetch_one(pool)
            .await
            .expect("synthetic profile row count must be queryable");
    let evidence_rows: i64 = query_scalar(
        "select count(*) from telegram_message_url_evidence where chat_id = $1 and message_id = $2",
    )
    .bind(CHAT_ID)
    .bind(MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("synthetic evidence row count must be queryable");
    assert_eq!(message_rows, 0, "ingest=false must not persist the message");
    assert_eq!(profile_rows, 0, "ingest=false must not persist its profile");
    assert_eq!(
        evidence_rows, 0,
        "ingest=false must not persist URL evidence"
    );
}

async fn assert_channel_scoring_migration_requeues_exhausted_materializations(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_120;
    let input = serde_json::json!({"schema_version": "stale-requeue-fixture"});
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "stale-requeue-snapshot",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("stale materialization fixture must be enqueued");
    query(
        "update new_user_audit_jobs set status = 'succeeded', assessment_json = '{\"fixture\": \"assessment\"}'::jsonb, materialization_version = 'unified-audit-materialization-v2', materialization_status = 'stale', materialization_attempts = 6, materialization_next_attempt_at = now() + interval '1 day', materialization_processing_started_at = null, materialization_lease_expires_at = null, materialization_error_kind = 'retry_exhausted', materialized_at = null where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("old exhausted materialization must be represented");

    sqlx::raw_sql(include_str!(
        "../migrations/20260926150000_new_user_channel_content_scoring.sql"
    ))
    .execute(pool)
    .await
    .expect("channel scoring migration must requeue exhausted materializations");

    let state: (String, String, String, i32, bool, bool, Option<String>, bool) = query_as(
        "select status, materialization_status, materialization_version, materialization_attempts, materialization_next_attempt_at <= now(), materialization_processing_started_at is null and materialization_lease_expires_at is null, materialization_error_kind, materialized_at is null from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("requeued materialization state must be queryable");
    assert_eq!(
        state,
        (
            "succeeded".into(),
            "retry_wait".into(),
            "unified-audit-materialization-v3".into(),
            0,
            true,
            true,
            None,
            true
        )
    );

    query("delete from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("stale materialization fixture must be removed");
}

async fn assert_ask_time_render_audit(pool: &PgPool) {
    #[derive(sqlx::FromRow)]
    struct AskTimeAuditRow {
        status: String,
        error_kind: Option<String>,
        render_captured_now: Option<DateTime<Utc>>,
        render_dialect: Option<String>,
        render_timezone: Option<String>,
        renderer_revision: Option<String>,
        rendered_markdown: Option<String>,
        render_version: Option<String>,
        delivery_certainty: Option<String>,
        delivery_outcome: Option<String>,
        answer_markdown: Option<String>,
    }

    let columns: Vec<String> = query_scalar(
        "select column_name from information_schema.columns where table_schema = 'public' and table_name = 'ask_runs' and column_name in ('render_captured_now', 'render_dialect', 'render_timezone', 'renderer_revision', 'rendered_markdown', 'render_version', 'delivery_certainty', 'delivery_outcome') order by column_name",
    )
    .fetch_all(pool)
    .await
    .expect("ask time render audit columns must be queryable");
    assert_eq!(
        columns,
        vec![
            "delivery_certainty".to_string(),
            "delivery_outcome".to_string(),
            "render_captured_now".to_string(),
            "render_dialect".to_string(),
            "render_timezone".to_string(),
            "render_version".to_string(),
            "rendered_markdown".to_string(),
            "renderer_revision".to_string(),
        ]
    );

    let suffix = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .as_millis()
        % 1_000_000) as i32;
    let captured_now = Utc
        .with_ymd_and_hms(2026, 8, 2, 12, 34, 56)
        .single()
        .unwrap();
    let success_id = CreateAskRunParams {
        chat_id: -1001932061163,
        command_message_id: 9_800_000 + suffix,
        requester_user_id: 9_800_000 + i64::from(suffix),
        question: "time audit success",
        reply_to_message_id: None,
        provider: "test-provider",
        model: Some("test-model"),
    };
    let success_id = tg_ai_bot_teloxide::features::ask::repo::create_run(pool, success_id)
        .await
        .expect("success ask run must be created through the production repo");
    tg_ai_bot_teloxide::features::ask::repo::record_model_turn(
        pool,
        success_id,
        3,
        "actual-fallback",
        "actual-model",
    )
    .await
    .unwrap();
    finish_run(
        pool,
        success_id,
        AskRunStatus::DeliveryPending,
        Some("source now/"),
        RenderAudit {
            captured_now: Some(captured_now),
            dialect: Some("llm-v1".to_owned()),
            timezone: Some("Europe/Moscow".to_owned()),
            renderer_revision: Some("time-rendering-v2".to_owned()),
            rendered_markdown: Some("compiled markdown".to_owned()),
            version: Some("test-app".to_owned()),
            delivery_certainty: None,
            delivery_outcome: Some("rich_delivered".to_owned()),
        },
        None,
    )
    .await
    .expect("success render audit must be written through finish_run");
    let actual: (String, Option<String>, i32) =
        query_as("select provider,model,step_count from ask_runs where id=$1")
            .bind(success_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        actual,
        ("actual-fallback".into(), Some("actual-model".into()), 3)
    );
    finish_delivery(
        pool,
        success_id,
        AskRunStatus::Completed,
        "rich_delivered",
        None,
    )
    .await
    .expect("success delivery outcome must be finalized through the repo");
    let success: AskTimeAuditRow = query_as(
        "select status, error_kind, render_captured_now, render_dialect, render_timezone, renderer_revision, rendered_markdown, render_version, delivery_certainty, delivery_outcome, answer_markdown from ask_runs where id = $1",
    )
    .bind(success_id)
    .fetch_one(pool)
    .await
    .expect("success render audit must round-trip");
    assert_eq!(success.status, "completed");
    assert_eq!(success.error_kind, None);
    assert_eq!(success.render_captured_now, Some(captured_now));
    assert_eq!(success.render_dialect.as_deref(), Some("llm-v1"));
    assert_eq!(success.render_timezone.as_deref(), Some("Europe/Moscow"));
    assert_eq!(
        success.renderer_revision.as_deref(),
        Some("time-rendering-v2")
    );
    assert_eq!(
        success.rendered_markdown.as_deref(),
        Some("compiled markdown")
    );
    assert_eq!(success.render_version.as_deref(), Some("test-app"));
    assert_eq!(success.delivery_certainty, None);
    assert_eq!(success.delivery_outcome.as_deref(), Some("rich_delivered"));
    assert_eq!(success.answer_markdown.as_deref(), Some("source now/"));

    let error_id = tg_ai_bot_teloxide::features::ask::repo::create_run(
        pool,
        CreateAskRunParams {
            chat_id: -1001932061163,
            command_message_id: 9_900_000 + suffix,
            requester_user_id: 9_900_000 + i64::from(suffix),
            question: "time audit error",
            reply_to_message_id: None,
            provider: "test-provider",
            model: None,
        },
    )
    .await
    .expect("error ask run must be created through the production repo");
    finish_run(
        pool,
        error_id,
        AskRunStatus::Failed,
        Some("source now+3hours/"),
        RenderAudit {
            captured_now: Some(captured_now),
            dialect: Some("llm-v1".to_owned()),
            timezone: Some("Europe/Moscow".to_owned()),
            renderer_revision: Some("time-rendering-v2".to_owned()),
            rendered_markdown: None,
            version: Some("test-app".to_owned()),
            delivery_certainty: Some(teloxide::drafter::DeliveryCertainty::NotAttempted),
            delivery_outcome: Some("render_failed".to_owned()),
        },
        Some("render_validation"),
    )
    .await
    .expect("failed render audit must be written through finish_run");
    let error: AskTimeAuditRow = query_as(
        "select status, error_kind, render_captured_now, render_dialect, render_timezone, renderer_revision, rendered_markdown, render_version, delivery_certainty, delivery_outcome, answer_markdown from ask_runs where id = $1",
    )
    .bind(error_id)
    .fetch_one(pool)
    .await
    .expect("failed render audit must round-trip");
    assert_eq!(error.status, "failed");
    assert_eq!(error.error_kind.as_deref(), Some("render_validation"));
    assert_eq!(error.render_captured_now, Some(captured_now));
    assert_eq!(error.render_dialect.as_deref(), Some("llm-v1"));
    assert_eq!(error.render_timezone.as_deref(), Some("Europe/Moscow"));
    assert_eq!(
        error.renderer_revision.as_deref(),
        Some("time-rendering-v2")
    );
    assert_eq!(error.rendered_markdown, None);
    assert_eq!(error.render_version.as_deref(), Some("test-app"));
    assert_eq!(error.delivery_certainty.as_deref(), Some("not_attempted"));
    assert_eq!(error.delivery_outcome.as_deref(), Some("render_failed"));
    assert_eq!(error.answer_markdown.as_deref(), Some("source now+3hours/"));
}

async fn assert_job_lifecycle_observability(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const MESSAGE_ID: i32 = 9_300_003;
    const HIGH_RISK_USER_ID: i64 = 9_000_101;
    const LOW_RISK_USER_ID: i64 = 9_000_102;
    const EXPIRED_REVIEW_USER_ID: i64 = 9_000_103;
    query(
        "update telegram_message_embeddings_gemma2 set error_kind = 'embedding_batch_cardinality' where chat_id = $1 and message_id = $2",
    )
    .bind(CHAT_ID)
    .bind(MESSAGE_ID)
    .execute(pool)
    .await
    .expect("embedding cardinality fixture must be recorded");
    query(
        r#"
        insert into spam_review_requests
            (chat_id, telegram_user_id, risk_score, notification_status, notification_next_attempt_at,
             notification_processing_started_at, notification_lease_expires_at)
        values
            ($1, $2, 80, 'pending', now() - interval '1 minute', null, null),
            ($1, $3, 65, 'pending', now() - interval '1 day', null, null),
            ($1, $4, 85, 'processing', now(), now() - interval '3 minutes', now() - interval '1 second')
        "#,
    )
    .bind(CHAT_ID)
    .bind(HIGH_RISK_USER_ID)
    .bind(LOW_RISK_USER_ID)
    .bind(EXPIRED_REVIEW_USER_ID)
    .execute(pool)
    .await
    .expect("high- and low-risk ready review fixtures must be inserted");

    let report = load_job_lifecycle_report(pool)
        .await
        .expect("read-only lifecycle report query must succeed");
    assert_eq!(
        report.iter().map(|queue| queue.queue).collect::<Vec<_>>(),
        vec!["first-comments", "embeddings", "post-history", "reviews"]
    );
    let embeddings = report
        .iter()
        .find(|queue| queue.queue == "embeddings")
        .expect("embeddings queue must be reported");
    assert_eq!(embeddings.embedding_batch_cardinality_failures, Some(1));
    assert!(embeddings.lease_reclaim_count >= 1);
    assert!(embeddings.errors.iter().any(|metric| {
        metric.error_kind == "embedding_batch_cardinality"
            && metric.jobs == 1
            && metric.terminal_failures == 1
    }));
    let first_comments = report
        .iter()
        .find(|queue| queue.queue == "first-comments")
        .expect("first-comments queue must be reported");
    assert!(first_comments.lease_reclaim_count >= 1);
    assert!(first_comments.errors.iter().any(|metric| {
        metric.error_kind == "operator_marked_failed"
            && metric.jobs == 1
            && metric.terminal_failures == 1
    }));
    let history = report
        .iter()
        .find(|queue| queue.queue == "post-history")
        .expect("post-history queue must be reported");
    assert!(history.lease_reclaim_count >= 1);

    let reviews = report
        .iter()
        .find(|queue| queue.queue == "reviews")
        .expect("reviews queue must be reported");
    assert!(reviews.lease_reclaim_count >= 1);
    assert!(reviews.expired_lease_count >= 1);
    assert!(
        reviews
            .oldest_processing_age_seconds
            .is_some_and(|age| age >= 120.0)
    );
    let oldest_ready_age = reviews
        .oldest_ready_age_seconds
        .expect("due high-risk review must contribute to oldest_ready_age");
    assert!(
        oldest_ready_age < 3_600.0,
        "an old low-risk review must be excluded from oldest_ready_age: {oldest_ready_age}"
    );
}

async fn assert_voice_transcription_job_lifecycle(pool: &PgPool) {
    let suffix = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .as_millis()
        % 1_000_000) as i32;
    let chat_id = -1001932061163;
    let message_id = 9_700_000 + suffix;
    let media = VoiceMedia {
        chat_id,
        message_id,
        user_id: Some(9_700_000 + i64::from(suffix)),
        kind: VoiceMediaKind::Voice,
        file_id: format!("voice-file-{suffix}"),
        file_unique_id: Some(format!("voice-unique-{suffix}")),
        duration_sec: Some(42),
        file_size: Some(1_024),
        mime_type: Some("audio/ogg".to_owned()),
    };
    let job_id = enqueue_voice_job(pool, &media)
        .await
        .expect("voice job must be created")
        .expect("new voice job must return its id");
    assert_eq!(
        enqueue_voice_job(pool, &media)
            .await
            .expect("duplicate voice enqueue must succeed"),
        None,
        "duplicate update must leave the existing job to the worker"
    );
    let duplicate_count: i64 = query_scalar(
        "select count(*) from voice_transcription_jobs where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(message_id)
    .fetch_one(pool)
    .await
    .expect("duplicate voice count must be readable");
    assert_eq!(duplicate_count, 1);
    let queued_state: (String, i32, Option<i32>, bool) = query_as(
        "select status, attempts, progress_message_id, lease_expires_at is null from voice_transcription_jobs where id = $1",
    )
    .bind(job_id)
    .fetch_one(pool)
    .await
    .expect("new voice job must remain unclaimed until the worker runs");
    assert_eq!(queued_state, ("pending".to_owned(), 0, None, true));

    let (first_result, second_result) =
        tokio::join!(claim_voice_job(pool, job_id), claim_voice_job(pool, job_id));
    let first_claim = first_result.expect("first concurrent voice claim must succeed");
    let second_claim = second_result.expect("second concurrent voice claim must succeed");
    assert_eq!(
        first_claim.is_some() as u8 + second_claim.is_some() as u8,
        1
    );
    let mut job = first_claim
        .or(second_claim)
        .expect("the winning voice claim must be present");

    assert!(
        save_progress_message(pool, &job, 9_800_001)
            .await
            .expect("progress message must be persisted")
    );
    assert!(
        mark_voice_job_phase(pool, &job, VoiceJobPhase::Downloading)
            .await
            .expect("voice phase transition must succeed")
    );
    assert!(
        mark_voice_job_phase(pool, &job, VoiceJobPhase::Transcribing)
            .await
            .expect("voice phase transition must refresh the lease")
    );

    query(
        "update voice_transcription_jobs set lease_expires_at = now() - interval '1 second' where id = $1",
    )
    .bind(job.id)
    .execute(pool)
    .await
    .expect("voice lease must be made stale for recovery test");
    job = claim_voice_job(pool, job.id)
        .await
        .expect("expired voice lease must be reclaimable")
        .expect("expired voice lease must produce a recovery claim");
    assert_eq!(job.attempts, 2);
    assert_eq!(job.progress_message_id, Some(9_800_001));

    mark_voice_job_retry_or_failed(pool, &job, "transient", "temporary ASR outage")
        .await
        .expect("transient voice failure must be scheduled for retry");
    let retry_status: String =
        query_scalar("select status from voice_transcription_jobs where id = $1")
            .bind(job.id)
            .fetch_one(pool)
            .await
            .expect("voice retry status must be readable");
    assert_eq!(retry_status, "retry_wait");
    assert!(
        claim_voice_job(pool, job.id)
            .await
            .expect("future voice retry must be queryable")
            .is_none(),
        "a voice retry must wait until next_attempt_at"
    );
    query("update voice_transcription_jobs set next_attempt_at = now() where id = $1")
        .bind(job.id)
        .execute(pool)
        .await
        .expect("voice retry must be made due for the next claim");
    let retry_claim = claim_next_voice_job(pool)
        .await
        .expect("voice worker claim must succeed")
        .expect("due voice retry must be claimed");
    assert_eq!(retry_claim.id, job.id);

    query("update voice_transcription_jobs set attempts = attempts + 1 where id = $1")
        .bind(job.id)
        .execute(pool)
        .await
        .expect("stale voice lease fixture must update attempts");
    assert_eq!(
        mark_voice_job_retry_or_failed(pool, &job, "stale", "stale lease")
            .await
            .expect("stale voice transition must be classified"),
        VoiceTransition::LeaseLost,
        "a CAS miss must not be reported as a successful retry"
    );

    let unknown_media = VoiceMedia {
        message_id: message_id + 3,
        file_id: format!("unknown-file-{suffix}"),
        file_unique_id: Some(format!("unknown-unique-{suffix}")),
        ..media.clone()
    };
    let unknown_id = enqueue_voice_job(pool, &unknown_media)
        .await
        .expect("delivery-unknown voice job must be created")
        .expect("delivery-unknown voice job id must be returned");
    let unknown_job = claim_voice_job(pool, unknown_id)
        .await
        .expect("delivery-unknown voice job must be claimable")
        .expect("delivery-unknown voice claim must be present");
    assert!(
        mark_voice_job_phase(pool, &unknown_job, VoiceJobPhase::Delivering)
            .await
            .expect("voice delivering phase must be persisted")
    );
    assert_eq!(
        mark_voice_job_delivery_unknown(pool, &unknown_job, "ambiguous Telegram response")
            .await
            .expect("delivery-unknown transition must succeed"),
        VoiceTransition::DeliveryUnknown
    );
    let unknown_status: String =
        query_scalar("select status from voice_transcription_jobs where id = $1")
            .bind(unknown_id)
            .fetch_one(pool)
            .await
            .expect("delivery-unknown status must be readable");
    assert_eq!(unknown_status, "delivery_unknown");
    assert!(
        claim_voice_job(pool, unknown_id)
            .await
            .expect("delivery-unknown job must be queryable")
            .is_none(),
        "a fresh worker after restart must not replay an unknown Telegram outcome"
    );
    assert_eq!(
        enqueue_voice_job(pool, &unknown_media)
            .await
            .expect("terminal duplicate voice enqueue must succeed"),
        None,
        "delivery_unknown is terminal and cannot silently create another job"
    );

    let active_delivery_media = VoiceMedia {
        message_id: message_id + 4,
        file_id: format!("active-delivery-file-{suffix}"),
        file_unique_id: Some(format!("active-delivery-unique-{suffix}")),
        ..media.clone()
    };
    let active_delivery_id = enqueue_voice_job(pool, &active_delivery_media)
        .await
        .expect("active-delivery voice job must be created")
        .expect("active-delivery voice job id must be returned");
    let active_delivery_job = claim_voice_job(pool, active_delivery_id)
        .await
        .expect("active-delivery voice job must be claimable")
        .expect("active-delivery voice claim must be present");
    assert!(
        mark_voice_job_phase(pool, &active_delivery_job, VoiceJobPhase::Delivering)
            .await
            .expect("active delivering phase must be persisted")
    );
    assert_eq!(
        recover_expired_voice_deliveries(pool)
            .await
            .expect("active delivery recovery must succeed"),
        0,
        "an active delivering lease must not be recovered"
    );
    assert!(
        claim_voice_job(pool, active_delivery_id)
            .await
            .expect("active delivering job must be queryable")
            .is_none(),
        "an active delivering lease must not be claimed as processing"
    );

    let expired_delivery_media = VoiceMedia {
        message_id: message_id + 5,
        file_id: format!("expired-delivery-file-{suffix}"),
        file_unique_id: Some(format!("expired-delivery-unique-{suffix}")),
        ..media.clone()
    };
    let expired_delivery_id = enqueue_voice_job(pool, &expired_delivery_media)
        .await
        .expect("expired-delivery voice job must be created")
        .expect("expired-delivery voice job id must be returned");
    let expired_delivery_job = claim_voice_job(pool, expired_delivery_id)
        .await
        .expect("expired-delivery voice job must be claimable")
        .expect("expired-delivery voice claim must be present");
    assert!(
        mark_voice_job_phase(pool, &expired_delivery_job, VoiceJobPhase::Delivering)
            .await
            .expect("expired delivering phase must be persisted")
    );
    query(
        "update voice_transcription_jobs set lease_expires_at = now() - interval '1 second' where id = $1",
    )
    .bind(expired_delivery_id)
    .execute(pool)
    .await
    .expect("expired delivery lease must be made stale");
    assert_eq!(
        recover_expired_voice_deliveries(pool)
            .await
            .expect("expired delivery recovery must succeed"),
        1
    );
    let expired_status: String =
        query_scalar("select status from voice_transcription_jobs where id = $1")
            .bind(expired_delivery_id)
            .fetch_one(pool)
            .await
            .expect("expired delivery status must be readable");
    assert_eq!(expired_status, "delivery_unknown");
    assert!(
        claim_voice_job(pool, expired_delivery_id)
            .await
            .expect("expired delivery job must be queryable")
            .is_none(),
        "an expired delivering job must not be replayed"
    );

    let terminal_media = VoiceMedia {
        message_id: message_id + 1,
        file_id: format!("terminal-file-{suffix}"),
        file_unique_id: Some(format!("terminal-unique-{suffix}")),
        ..media.clone()
    };
    let terminal_id = enqueue_voice_job(pool, &terminal_media)
        .await
        .expect("terminal voice job must be created")
        .expect("terminal voice job id must be returned");
    let mut terminal_job = claim_voice_job(pool, terminal_id)
        .await
        .expect("terminal voice job must be claimable")
        .expect("terminal voice claim must be present");
    query("update voice_transcription_jobs set attempts = 6 where id = $1")
        .bind(terminal_id)
        .execute(pool)
        .await
        .expect("terminal retry fixture must update attempts");
    terminal_job.attempts = 6;
    mark_voice_job_retry_or_failed(pool, &terminal_job, "transient", "retry budget exhausted")
        .await
        .expect("exhausted voice retry budget must be finalized");
    let terminal_status: String =
        query_scalar("select status from voice_transcription_jobs where id = $1")
            .bind(terminal_id)
            .fetch_one(pool)
            .await
            .expect("terminal voice status must be readable");
    assert_eq!(terminal_status, "failed");

    let sent_media = VoiceMedia {
        message_id: message_id + 2,
        file_id: format!("sent-file-{suffix}"),
        file_unique_id: Some(format!("sent-unique-{suffix}")),
        ..media
    };
    let sent_id = enqueue_voice_job(pool, &sent_media)
        .await
        .expect("sent voice job must be created")
        .expect("sent voice job id must be returned");
    query("update voice_transcription_jobs set status = 'sent' where id = $1")
        .bind(sent_id)
        .execute(pool)
        .await
        .expect("sent voice fixture must be finalized");
    assert!(
        claim_voice_job(pool, sent_id)
            .await
            .expect("sent voice job must be queryable")
            .is_none(),
        "sent voice jobs must not be processed again"
    );

    query("delete from voice_transcription_jobs where id in ($1, $2, $3, $4, $5, $6)")
        .bind(job.id)
        .bind(terminal_id)
        .bind(sent_id)
        .bind(unknown_id)
        .bind(active_delivery_id)
        .bind(expired_delivery_id)
        .execute(pool)
        .await
        .expect("voice lifecycle fixtures must be cleaned up");
}

async fn assert_post_history_entry_lease_lifecycle(pool: &PgPool) {
    const STAGED_JOB: i32 = 9_500_001;
    const SUCCESS_JOB: i32 = 9_500_002;
    const RETRY_JOB: i32 = 9_500_003;
    const FAILED_JOB: i32 = 9_500_004;
    const RECLAIM_JOB: i32 = 9_500_005;

    let staged_id = create_job(pool, STAGED_JOB).await;
    query(
        "insert into post_history_entries (post_comment_job_id, source_channel_id, source_message_id, post_text, bot_comment, status, attempts, processing_started_at, lease_expires_at) values ($1, -1001575496091, $2, 'lease lifecycle post', 'lease lifecycle comment', 'processing', 1, null, null)",
    )
    .bind(staged_id)
    .bind(STAGED_JOB)
    .execute(pool)
    .await
    .expect("staged processing history row must be inserted");
    query("drop index if exists public.post_history_entries_processing_lease_idx")
        .execute(pool)
        .await
        .expect("processing lease index must be removable for staged upgrade");
    sqlx::raw_sql(include_str!(
        "../migrations/20260729111000_post_history_entry_leases.sql"
    ))
    .execute(pool)
    .await
    .expect("post history lease migration must upgrade staged processing rows");
    let staged_lease_expired: bool = query_scalar(
        "select lease_expires_at < now() from post_history_entries where post_comment_job_id = $1 and processing_started_at is null",
    )
    .bind(staged_id)
    .fetch_one(pool)
    .await
    .expect("legacy row without processing start must receive an expired lease");
    assert!(staged_lease_expired);
    let lease_index: Option<String> = query_scalar(
        "select indexname from pg_indexes where schemaname = 'public' and tablename = 'post_history_entries' and indexname = 'post_history_entries_processing_lease_idx'",
    )
    .fetch_one(pool)
    .await
    .expect("processing lease index lookup must succeed");
    assert_eq!(
        lease_index.as_deref(),
        Some("post_history_entries_processing_lease_idx")
    );
    query("update post_history_entries set status = 'failed' where id = $1")
        .bind(staged_id)
        .execute(pool)
        .await
        .expect("staged migration fixture must be closed");

    let success_id = create_history_fixture(pool, SUCCESS_JOB).await;
    let success_claim = claim_history_entry(pool, success_id, 1).await;
    expire_history_lease(pool, success_id).await;
    assert_eq!(
        finalize_history_entry(pool, &success_claim, ready_history_completion())
            .await
            .expect("expired, unreclaimed success finalizer must execute"),
        CasResult::Applied
    );
    assert_history_state(pool, success_id, "ready", false).await;

    let retry_id = create_history_fixture(pool, RETRY_JOB).await;
    let retry_claim = claim_history_entry(pool, retry_id, 1).await;
    expire_history_lease(pool, retry_id).await;
    assert_eq!(
        finalize_history_retry(pool, &retry_claim, "test_retry")
            .await
            .expect("expired, unreclaimed retry finalizer must execute"),
        CasResult::Applied
    );
    assert_history_state(pool, retry_id, "retry", true).await;

    let failed_id = create_history_fixture(pool, FAILED_JOB).await;
    let failed_claim = claim_history_entry(pool, failed_id, 1).await;
    expire_history_lease(pool, failed_id).await;
    assert_eq!(
        finalize_history_failed(pool, &failed_claim, "test_failure")
            .await
            .expect("expired, unreclaimed failed finalizer must execute"),
        CasResult::Applied
    );
    assert_history_state(pool, failed_id, "failed", false).await;

    let reclaim_id = create_history_fixture(pool, RECLAIM_JOB).await;
    let first_claim = claim_history_entry(pool, reclaim_id, 1).await;
    expire_history_lease(pool, reclaim_id).await;
    let second_claim = claim_history_entry(pool, reclaim_id, 2).await;
    assert_eq!(second_claim.id, first_claim.id);
    assert_eq!(
        finalize_history_entry(pool, &first_claim, ready_history_completion())
            .await
            .expect("stale history finalizer must execute"),
        CasResult::LeaseLost
    );
    assert_eq!(
        finalize_history_entry(pool, &second_claim, ready_history_completion())
            .await
            .expect("current reclaimed history finalizer must execute"),
        CasResult::Applied
    );
    assert_history_state(pool, reclaim_id, "ready", false).await;
    let reclaim_count: i32 =
        query_scalar("select lease_reclaim_count from post_history_entries where id = $1")
            .bind(reclaim_id)
            .fetch_one(pool)
            .await
            .expect("reclaimed history row must expose its reclaim count");
    assert_eq!(reclaim_count, 1);
}

async fn create_history_fixture(pool: &PgPool, sequence: i32) -> i64 {
    let post_comment_job_id = create_job(pool, sequence).await;
    let id: i64 = query_scalar(
        "insert into post_history_entries (post_comment_job_id, source_channel_id, source_message_id, post_text, bot_comment, next_attempt_at) values ($1, -1001575496091, $2, 'lease lifecycle post', 'lease lifecycle comment', now() - interval '1 day') returning id",
    )
    .bind(post_comment_job_id)
    .bind(sequence)
    .fetch_one(pool)
    .await
    .expect("post history lifecycle fixture must be inserted");
    id
}

async fn claim_history_entry(
    pool: &PgPool,
    expected_id: i64,
    expected_attempts: i32,
) -> tg_ai_bot_teloxide::features::memory::service::HistoryEntryClaim {
    let claim = claim_next_history_entry(pool)
        .await
        .expect("history claim must execute")
        .expect("history fixture must be claimable");
    assert_eq!(claim.id, expected_id);
    assert_eq!(claim.attempts, expected_attempts);
    claim
}

async fn expire_history_lease(pool: &PgPool, id: i64) {
    query("update post_history_entries set lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(id)
        .execute(pool)
        .await
        .expect("history lease must expire for lifecycle test");
}

fn ready_history_completion() -> HistoryEntryCompletion {
    HistoryEntryCompletion {
        summary: Some("A reusable post history summary for lifecycle tests.".to_string()),
        entities: vec!["fixture".to_string()],
        used_angle: Some("lifecycle".to_string()),
        external_fact: None,
        skip_reason: None,
        provider: "test".to_string(),
        model: "test".to_string(),
        embedding: Some(vec![0.0; 512]),
        embedding_model: "test".to_string(),
    }
}

async fn assert_history_state(pool: &PgPool, id: i64, expected_status: &str, retry: bool) {
    let state: (String, bool, bool, bool) = query_as(
        "select status, processing_started_at is not null, lease_expires_at is not null, next_attempt_at > now() from post_history_entries where id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("finalized history row must remain queryable");
    assert_eq!(state, (expected_status.to_string(), false, false, retry));
}

async fn assert_embedding_job_finalization_requires_current_claim(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const STALE_MESSAGE_ID: i32 = 9_300_001;
    const RETRY_MESSAGE_ID: i32 = 9_300_002;
    const FAILED_MESSAGE_ID: i32 = 9_300_003;
    const TEXT: &str = "embedding finalization CAS";
    const USER_ID: i64 = 9_300_000;

    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Embedding CAS')")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("embedding source profile must be inserted");
    for message_id in [STALE_MESSAGE_ID, RETRY_MESSAGE_ID, FAILED_MESSAGE_ID] {
        query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)")
            .bind(CHAT_ID)
            .bind(message_id)
            .bind(USER_ID)
            .bind(TEXT)
            .execute(pool)
            .await
            .expect("embedding source message must be inserted");
    }
    query(
        "insert into telegram_message_embeddings_gemma2 (chat_id, message_id, status, attempts, processing_started_at, lease_expires_at) values ($1, $2, 'processing', 1, now(), now() - interval '1 second')",
    )
    .bind(CHAT_ID)
    .bind(STALE_MESSAGE_ID)
    .execute(pool)
    .await
    .expect("reclaimed embedding job must be inserted");

    let stale_claim = EmbeddingJob {
        chat_id: CHAT_ID,
        message_id: STALE_MESSAGE_ID,
        text: TEXT.to_string(),
        attempts: 1,
    };
    query(
        "update telegram_message_embeddings_gemma2 set status = 'ignored' where status in ('pending', 'retry_wait') and (chat_id, message_id) <> ($1, $2)",
    )
    .bind(CHAT_ID)
    .bind(STALE_MESSAGE_ID)
    .execute(pool)
    .await
    .expect("unrelated pending embedding fixtures must not affect the reclaim regression");
    let reclaimed_jobs = claim_embedding_jobs(pool, 1)
        .await
        .expect("expired embedding claim must execute");
    assert_eq!(reclaimed_jobs.len(), 1);
    let current_claim = &reclaimed_jobs[0];
    assert_eq!(current_claim.chat_id, CHAT_ID);
    assert_eq!(current_claim.message_id, STALE_MESSAGE_ID);
    assert_eq!(current_claim.attempts, 2);
    assert_eq!(
        mark_embedding_ready(pool, &stale_claim, &vec![0.0; 512], "test-model")
            .await
            .expect("stale ready finalization must execute"),
        tg_ai_bot_teloxide::features::jobs::claim::CasResult::LeaseLost
    );
    assert_eq!(
        mark_embedding_failed(pool, &stale_claim, "test_failure")
            .await
            .expect("stale failure finalization must execute"),
        tg_ai_bot_teloxide::features::jobs::claim::CasResult::LeaseLost
    );
    let reclaimed_state: (String, i32, bool, bool) = query_as(
        "select status, attempts, processing_started_at is not null, lease_expires_at is not null from telegram_message_embeddings_gemma2 where chat_id = $1 and message_id = $2",
    )
    .bind(CHAT_ID)
    .bind(STALE_MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("reclaimed embedding job must remain stored");
    assert_eq!(reclaimed_state, ("processing".to_string(), 2, true, true));

    assert_eq!(
        mark_embedding_ready(pool, current_claim, &vec![0.0; 512], "test-model")
            .await
            .expect("current ready finalization must execute"),
        tg_ai_bot_teloxide::features::jobs::claim::CasResult::Applied
    );
    let ready_state: (String, bool, bool) = query_as(
        "select status, processing_started_at is not null, lease_expires_at is not null from telegram_message_embeddings_gemma2 where chat_id = $1 and message_id = $2",
    )
    .bind(CHAT_ID)
    .bind(STALE_MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("ready embedding job must remain stored");
    assert_eq!(ready_state, ("ready".to_string(), false, false));

    assert_embedding_failure_clears_claim(pool, CHAT_ID, RETRY_MESSAGE_ID, 1, "retry_wait").await;
    assert_embedding_failure_clears_claim(pool, CHAT_ID, FAILED_MESSAGE_ID, 5, "failed").await;
}

async fn assert_embedding_failure_clears_claim(
    pool: &PgPool,
    chat_id: i64,
    message_id: i32,
    attempts: i32,
    expected_status: &str,
) {
    query(
        "insert into telegram_message_embeddings_gemma2 (chat_id, message_id, status, attempts, processing_started_at, lease_expires_at) values ($1, $2, 'processing', $3, now(), now() + interval '10 minutes')",
    )
    .bind(chat_id)
    .bind(message_id)
    .bind(attempts)
    .execute(pool)
    .await
    .expect("processing embedding job must be inserted");
    let job = EmbeddingJob {
        chat_id,
        message_id,
        text: "embedding finalization CAS".to_string(),
        attempts,
    };
    assert_eq!(
        mark_embedding_failed(pool, &job, "test_failure")
            .await
            .expect("current failure finalization must execute"),
        tg_ai_bot_teloxide::features::jobs::claim::CasResult::Applied
    );
    let state: (String, Option<String>, bool, bool) = query_as(
        "select status, error_kind, processing_started_at is not null, lease_expires_at is not null from telegram_message_embeddings_gemma2 where chat_id = $1 and message_id = $2",
    )
    .bind(chat_id)
    .bind(message_id)
    .fetch_one(pool)
    .await
    .expect("failed embedding job must remain stored");
    assert_eq!(
        state,
        (
            expected_status.to_string(),
            Some("test_failure".to_string()),
            false,
            false
        )
    );
}

async fn assert_spam_review_safety_backfill_upgrade(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .subsec_nanos() as i64;
    let historical_user_id = 9_000_000_000 + suffix * 2;
    let current_user_id = historical_user_id + 1;
    let lifecycle_installed_on: chrono::DateTime<Utc> =
        query_scalar("select installed_on from _sqlx_migrations where version = 20260729100000")
            .fetch_one(pool)
            .await
            .expect("lifecycle migration timestamp must exist");
    for (user_id, notified_at) in [
        (
            historical_user_id,
            lifecycle_installed_on - Duration::seconds(1),
        ),
        (
            current_user_id,
            lifecycle_installed_on + Duration::seconds(1),
        ),
    ] {
        query("insert into spam_review_requests (chat_id, telegram_user_id, risk_score, risk_signals, notified_at, notification_status, notification_attempts, notified_risk_score, notified_risk_signals) values ($1, $2, 80, '[{\"label\": \"fixture\"}]'::jsonb, $3, 'pending', 0, null, null)")
            .bind(CHAT_ID)
            .bind(user_id)
            .bind(notified_at)
            .execute(pool)
            .await
            .expect("review upgrade fixture must be inserted");
    }
    query("update spam_review_requests set risk_score = 65 where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(current_user_id)
        .execute(pool)
        .await
        .expect("post-lifecycle fixture must not be claimable by high-risk delivery worker");
    sqlx::raw_sql(include_str!(
        "../migrations/20260729102000_spam_review_delivery_safety.sql"
    ))
    .execute(pool)
    .await
    .expect("safety migration must backfill the staged upgrade fixture");
    let historical: (String, Option<i32>, Option<serde_json::Value>) = query_as(
        "select notification_status, notified_risk_score, notified_risk_signals from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(historical_user_id)
    .fetch_one(pool)
    .await
    .expect("historical review fixture must remain queryable");
    assert_eq!(historical.0, "sent");
    assert_eq!(historical.1, Some(80));
    assert_eq!(
        historical.2,
        Some(serde_json::json!([{"label": "fixture"}]))
    );
    let current: (String, Option<i32>) = query_as(
        "select notification_status, notified_risk_score from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(current_user_id)
    .fetch_one(pool)
    .await
    .expect("post-lifecycle review fixture must remain queryable");
    assert_eq!(current, ("pending".into(), None));
    query("delete from spam_review_requests where chat_id = $1 and telegram_user_id in ($2, $3)")
        .bind(CHAT_ID)
        .bind(historical_user_id)
        .bind(current_user_id)
        .execute(pool)
        .await
        .expect("review upgrade fixtures must be removable");
}

async fn assert_post_comment_delivery_lifecycle_upgrade(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const SOURCE_CHANNEL_ID: i64 = -1001575496091;
    const PROCESSING_MESSAGE_ID: i32 = 9_400_001;
    const PENDING_MESSAGE_ID: i32 = 9_400_002;
    const RETRY_WAIT_MESSAGE_ID: i32 = 9_400_003;
    const SENT_MESSAGE_ID: i32 = 9_400_004;
    const FAILED_MESSAGE_ID: i32 = 9_400_005;

    for (message_id, status) in [
        (PROCESSING_MESSAGE_ID, "processing"),
        (PENDING_MESSAGE_ID, "pending"),
        (RETRY_WAIT_MESSAGE_ID, "retry_wait"),
        (SENT_MESSAGE_ID, "sent"),
        (FAILED_MESSAGE_ID, "failed"),
    ] {
        query(
            r#"
            insert into post_comment_jobs
                (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id,
                 cleaned_post_text, status, sent_at)
            values ($1, $2, $3, $2, 'delivery lifecycle upgrade fixture', $4,
                    case when $4 = 'sent' then now() else null end)
            "#,
        )
        .bind(CHAT_ID)
        .bind(message_id)
        .bind(SOURCE_CHANNEL_ID)
        .bind(status)
        .execute(pool)
        .await
        .expect("staged delivery lifecycle fixture must be inserted");
    }

    query("drop index if exists public.post_comment_jobs_sending_lease_idx")
        .execute(pool)
        .await
        .expect("sending lease index must be removable for staged upgrade");
    query("drop index if exists public.post_comment_jobs_delivery_unknown_idx")
        .execute(pool)
        .await
        .expect("delivery unknown index must be removable for staged upgrade");
    query("drop index if exists public.llm_generations_post_comment_job_id_unique")
        .execute(pool)
        .await
        .expect("generation idempotency index must be removable for staged upgrade");
    sqlx::raw_sql(include_str!(
        "../migrations/20260729110000_post_comment_delivery_lifecycle.sql"
    ))
    .execute(pool)
    .await
    .expect("delivery lifecycle migration must upgrade staged legacy rows");

    let statuses: Vec<(i32, String)> = query_as(
        r#"
        select discussion_message_id, status
        from post_comment_jobs
        where discussion_chat_id = $1
          and discussion_message_id = any($2)
        order by discussion_message_id
        "#,
    )
    .bind(CHAT_ID)
    .bind([
        PROCESSING_MESSAGE_ID,
        PENDING_MESSAGE_ID,
        RETRY_WAIT_MESSAGE_ID,
        SENT_MESSAGE_ID,
        FAILED_MESSAGE_ID,
    ])
    .fetch_all(pool)
    .await
    .expect("upgraded delivery lifecycle fixtures must remain queryable");
    assert_eq!(
        statuses,
        vec![
            (PROCESSING_MESSAGE_ID, "delivery_unknown".to_string()),
            (PENDING_MESSAGE_ID, "pending".to_string()),
            (RETRY_WAIT_MESSAGE_ID, "retry_wait".to_string()),
            (SENT_MESSAGE_ID, "sent".to_string()),
            (FAILED_MESSAGE_ID, "failed".to_string()),
        ]
    );
    query(
        "delete from post_comment_jobs where discussion_chat_id = $1 and discussion_message_id = any($2)",
    )
    .bind(CHAT_ID)
    .bind([
        PROCESSING_MESSAGE_ID,
        PENDING_MESSAGE_ID,
        RETRY_WAIT_MESSAGE_ID,
        SENT_MESSAGE_ID,
        FAILED_MESSAGE_ID,
    ])
    .execute(pool)
    .await
    .expect("staged delivery lifecycle fixtures must be cleaned up");
}

async fn assert_low_risk_review_delivery_is_blocked_by_database(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_099;
    query(
        "insert into spam_review_requests (chat_id, telegram_user_id, risk_score, risk_signals) values ($1, $2, 69, '[]'::jsonb)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("low-risk audit snapshot must be stored");

    let error = query(
        "update spam_review_requests set notification_attempts = 1, notification_status = 'processing' where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect_err("database must reject a low-risk delivery claim");
    assert!(
        error.to_string().contains(
            "cannot transition spam review request into processing below its review threshold"
        ),
        "unexpected database error: {error}"
    );
}

async fn assert_paused_review_delivery_suppresses_unsent_cards(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_IDS: [i64; 4] = [9_100_001, 9_100_002, 9_100_003, 9_100_004];
    let fixtures = [
        ("pending", None),
        ("retry_wait", None),
        ("processing", None),
        ("sent", Some(9_100_099)),
    ];

    for (user_id, (notification_status, message_id)) in USER_IDS.into_iter().zip(fixtures) {
        query(
            "insert into spam_review_requests (chat_id, telegram_user_id, risk_score, risk_signals, notification_status, notification_message_id, notification_processing_started_at, notification_lease_expires_at) values ($1, $2, 85, '[]'::jsonb, $3, $4, case when $3 = 'processing' then now() else null end, case when $3 = 'processing' then now() + interval '10 minutes' else null end)",
        )
        .bind(CHAT_ID)
        .bind(user_id)
        .bind(notification_status)
        .bind(message_id)
        .execute(pool)
        .await
        .expect("review delivery pause fixture must be inserted");
    }

    assert!(
        suppress_pending_review_deliveries(pool)
            .await
            .expect("paused review deliveries must be suppressed")
    );

    let states: Vec<ReviewDeliveryPauseState> = query_as(
        "select telegram_user_id, notification_status, notification_error_kind, notification_lease_expires_at is null, notification_message_id from spam_review_requests where chat_id = $1 and telegram_user_id = any($2) order by telegram_user_id",
    )
    .bind(CHAT_ID)
    .bind(USER_IDS.as_slice())
    .fetch_all(pool)
    .await
    .expect("suppressed review delivery states must be queryable");

    assert_eq!(states.len(), USER_IDS.len());
    for (user_id, notification_status, error_kind, lease_cleared, message_id) in
        states.iter().take(3)
    {
        assert!(USER_IDS[..3].contains(user_id));
        assert_eq!(notification_status, "failed");
        assert_eq!(error_kind.as_deref(), Some("delivery_disabled"));
        assert!(*lease_cleared);
        assert_eq!(*message_id, None);
    }
    assert_eq!(
        states[3],
        (USER_IDS[3], "sent".to_string(), None, true, Some(9_100_099))
    );

    query("delete from spam_review_requests where chat_id = $1 and telegram_user_id = any($2)")
        .bind(CHAT_ID)
        .bind(USER_IDS.as_slice())
        .execute(pool)
        .await
        .expect("review delivery pause fixtures must be removed");
}

async fn assert_new_user_audit_job_lifecycle(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_098;
    let input = serde_json::json!({"schema_version": "fixture-v1"});

    let params = NewUserAuditJobParams {
        chat_id: CHAT_ID,
        telegram_user_id: USER_ID,
        snapshot_hash: "snapshot-a",
        prompt_version: "prompt-v1",
        input_json: &input,
        avatar_file_id: None,
        avatar_file_unique_id: None,
        review_threshold: 70,
    };
    enqueue_new_user_audit_job(pool, params)
        .await
        .expect("new audit job enqueue must succeed");
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "snapshot-a",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("identical audit job enqueue must be idempotent");

    let count: i64 = query_scalar(
        "select count(*) from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("audit job dedup count must be queryable");
    assert_eq!(count, 1);

    let first_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("first audit claim must execute")
        .expect("audit job must be claimed");
    query("update new_user_audit_jobs set lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(first_claim.id)
        .execute(pool)
        .await
        .expect("audit lease must expire");

    let second_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("reclaimed audit claim must execute")
        .expect("expired audit job must be reclaimed");
    assert!(second_claim.attempts > first_claim.attempts);
    assert_eq!(
        mark_new_user_audit_failed(pool, &first_claim, "fixture_stale")
            .await
            .expect("stale audit finalizer must execute"),
        CasResult::LeaseLost
    );
    assert_eq!(
        mark_new_user_audit_retry(pool, &second_claim, "fixture_retry", None)
            .await
            .expect("current audit retry finalizer must execute"),
        CasResult::Applied
    );

    let retry_state: (String, i32) =
        query_as("select status, attempts from new_user_audit_jobs where id = $1")
            .bind(second_claim.id)
            .fetch_one(pool)
            .await
            .expect("audit retry state must be stored");
    assert_eq!(
        retry_state,
        ("retry_wait".to_string(), second_claim.attempts)
    );

    query("update new_user_audit_jobs set next_attempt_at = now() where id = $1")
        .bind(second_claim.id)
        .execute(pool)
        .await
        .expect("audit retry must be made due");
    let final_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("final audit claim must execute")
        .expect("audit retry must be claimed");
    assert_eq!(
        mark_new_user_audit_failed(pool, &final_claim, "fixture_terminal")
            .await
            .expect("terminal audit finalizer must execute"),
        CasResult::Applied
    );
    let terminal_status: String =
        query_scalar("select status from new_user_audit_jobs where id = $1")
            .bind(final_claim.id)
            .fetch_one(pool)
            .await
            .expect("terminal audit status must be stored");
    assert_eq!(terminal_status, "failed");
}

async fn assert_unneeded_new_user_audit_preserves_local_review(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_201;
    let combined_signals = serde_json::json!([
        {"label": "baseline_campaign_signal", "score": 34},
        {"label": "first_message_promo", "score": 42}
    ]);
    let input = serde_json::json!({"schema_version": "audit-not-required-fixture"});

    query(
        "insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, risk_baseline_score, risk_first_message_score, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, 34, 42, 76, 'high', $3)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .bind(&combined_signals)
    .execute(pool)
    .await
    .expect("combined baseline audit must be inserted");

    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "audit-not-required-snapshot",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("pending LLM job must be enqueued");

    let mut tx = pool.begin().await.expect("fixture transaction must begin");
    supersede_unneeded_new_user_audit_jobs_in_transaction(&mut tx, CHAT_ID, USER_ID)
        .await
        .expect("unneeded pending job must be superseded");
    sync_spam_review_from_audit_in_transaction(&mut tx, CHAT_ID, USER_ID, 70)
        .await
        .expect("local combined audit must be synced to review");
    tx.commit().await.expect("fixture state must commit");

    let job_state: (String, Option<String>, bool, bool) = query_as(
        "select status, error_kind, processing_started_at is null, lease_expires_at is null from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("superseded job state must be queryable");
    assert_eq!(
        job_state,
        (
            "failed".to_string(),
            Some("audit_not_required".to_string()),
            true,
            true
        )
    );

    let review: (i32, serde_json::Value) = query_as(
        "select risk_score, risk_signals from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("local spam review must be queryable");
    assert_eq!(review, (76, combined_signals));

    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "audit-not-required-snapshot",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("a later-required identical snapshot must be re-enqueued");
    let reopened_status: String = query_scalar(
        "select status from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("reopened job state must be queryable");
    assert_eq!(reopened_status, "pending");

    query("delete from spam_review_requests where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("fixture review must be removed");
    query("delete from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("fixture audit job must be removed");
    query(
        "delete from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("fixture profile audit must be removed");
}

async fn assert_first_message_audit_requires_matching_materialization(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_202;
    let profile_only_input = serde_json::json!({
        "text": {"first_message_preview": null}
    });
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "first-text-audit-snapshot",
            prompt_version: "prompt-v1",
            input_json: &profile_only_input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("profile-only generation must enqueue");
    query(
        "update new_user_audit_jobs set status = 'succeeded', assessment_json = '{\"first_message_assessment\":null}'::jsonb, materialization_status = 'succeeded' where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("profile-only assessment must be materialized");

    assert!(
        has_materialized_audit_for_first_message(pool, CHAT_ID, USER_ID, None)
            .await
            .expect("profile-only completion must be recognized")
    );
    assert!(
        !has_materialized_audit_for_first_message(
            pool,
            CHAT_ID,
            USER_ID,
            Some("Пиши за подробностями в личку"),
        )
        .await
        .expect("new text must not match profile-only completion")
    );

    let text_input = serde_json::json!({
        "text": {"first_message_preview": "Пиши за подробностями в личку"}
    });
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "first-text-audit-snapshot-v2",
            prompt_version: "prompt-v1",
            input_json: &text_input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("text generation must enqueue");
    query(
        "update new_user_audit_jobs set status = 'succeeded', assessment_json = '{\"first_message_assessment\":{}}'::jsonb, materialization_status = 'pending' where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("text assessment must finish generation");
    assert!(
        !has_materialized_audit_for_first_message(
            pool,
            CHAT_ID,
            USER_ID,
            Some("Пиши за подробностями в личку"),
        )
        .await
        .expect("generation alone must not count before materialization")
    );
    query("update new_user_audit_jobs set materialization_status = 'succeeded' where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("text assessment materialization must finish");
    assert!(
        has_materialized_audit_for_first_message(
            pool,
            CHAT_ID,
            USER_ID,
            Some("Пиши за подробностями в личку"),
        )
        .await
        .expect("matching text completion must be recognized")
    );

    query("delete from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("first-text audit fixtures must be removed");
}

async fn assert_new_user_audit_text_change_reopens_completed_generation(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_100_020;
    let first_input = serde_json::json!({
        "text": {"first_message_preview": null, "recent_message_previews": ["Привет"]},
        "risk": {"score": 12}
    });
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "stable-fixture-hash",
            prompt_version: "prompt-v1",
            input_json: &first_input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("initial audit snapshot must enqueue");
    query(
        "update new_user_audit_jobs set status = 'succeeded', attempts = 1, assessment_json = '{\"first_message_assessment\":null}'::jsonb, provider = 'fixture', model = 'fixture', completed_at = now(), materialization_status = 'succeeded', materialized_at = now() where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("completed audit fixture must be stored");

    let changed_input = serde_json::json!({
        "text": {"first_message_preview": "Оплата за простые задания", "recent_message_previews": ["Оплата за простые задания"]},
        "risk": {"score": 42}
    });
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "stable-fixture-hash",
            prompt_version: "prompt-v1",
            input_json: &changed_input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("changed message input with a reused hash must be re-enqueued");

    let state: (String, i32, Option<serde_json::Value>, Option<String>, bool, bool) = query_as(
        "select status, attempts, assessment_json, error_kind, materialization_status = 'pending', materialized_at is null from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("changed text audit state must be queryable");
    assert_eq!(state, ("pending".to_string(), 0, None, None, true, true));

    query("delete from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("audit text-change fixture must be removed");
}

/// Regression coverage for the authoritative `job → audit → review` lock order.
/// The first transaction deliberately holds the job lock while the second begins;
/// a reversed audit-first enqueue would form a deadlock cycle with a finalizer.
async fn assert_new_user_audit_generation_cas_requires_live_lease_and_current_version(
    pool: &PgPool,
) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_091;
    let input = serde_json::json!({"schema_version": "generation-cas-fixture"});
    let params = NewUserAuditJobParams {
        chat_id: CHAT_ID,
        telegram_user_id: USER_ID,
        snapshot_hash: "generation-cas-snapshot",
        prompt_version: "prompt-v1",
        input_json: &input,
        avatar_file_id: None,
        avatar_file_unique_id: None,
        review_threshold: 70,
    };
    let assessment = serde_json::json!({"fixture": "assessment"});

    enqueue_new_user_audit_job(pool, params)
        .await
        .expect("generation CAS fixture must be enqueued");
    let job_id: i64 = query_scalar(
        "select id from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("generation CAS fixture id must be queryable");
    query(
        "update new_user_audit_jobs set materialization_version = 'obsolete-version' where id = $1",
    )
    .bind(job_id)
    .execute(pool)
    .await
    .expect("obsolete materialization version must be set");
    enqueue_new_user_audit_job(pool, params)
        .await
        .expect("conflicting enqueue must restore the current materialization version");
    let enqueued_version: String =
        query_scalar("select materialization_version from new_user_audit_jobs where id = $1")
            .bind(job_id)
            .fetch_one(pool)
            .await
            .expect("enqueued materialization version must be queryable");
    assert_eq!(
        enqueued_version,
        tg_ai_bot_teloxide::features::new_user_audit::repo::CURRENT_MATERIALIZATION_VERSION
    );

    let expired_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("generation CAS expired claim must execute")
        .expect("generation CAS fixture must be claimable");
    query("update new_user_audit_jobs set lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(expired_claim.id)
        .execute(pool)
        .await
        .expect("generation CAS lease must expire");
    assert_eq!(
        finalize_new_user_audit_job(
            pool,
            &expired_claim,
            tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditOutcome {
                assessment_json: &assessment,
                provider: "fixture",
                model: "fixture",
            },
        )
        .await
        .expect("expired generation finalizer must execute"),
        CasResult::LeaseLost
    );

    let current_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("reclaimed generation CAS claim must execute")
        .expect("expired generation CAS fixture must be reclaimable");
    query(
        "update new_user_audit_jobs set materialization_version = 'obsolete-version' where id = $1",
    )
    .bind(current_claim.id)
    .execute(pool)
    .await
    .expect("obsolete finalizer materialization version must be set");
    assert_eq!(
        finalize_new_user_audit_job(
            pool,
            &current_claim,
            tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditOutcome {
                assessment_json: &assessment,
                provider: "fixture",
                model: "fixture",
            },
        )
        .await
        .expect("current generation finalizer must execute"),
        CasResult::Applied
    );
    let finalized_version: String =
        query_scalar("select materialization_version from new_user_audit_jobs where id = $1")
            .bind(current_claim.id)
            .fetch_one(pool)
            .await
            .expect("finalized materialization version must be queryable");
    assert_eq!(
        finalized_version,
        tg_ai_bot_teloxide::features::new_user_audit::repo::CURRENT_MATERIALIZATION_VERSION
    );
    query(
        "update new_user_audit_jobs set materialization_status = 'succeeded', materialized_at = now(), materialization_next_attempt_at = now() + interval '1 day' where id = $1",
    )
    .bind(current_claim.id)
    .execute(pool)
    .await
    .expect("generation CAS replay fixture must be closed");
}

async fn assert_new_user_audit_enqueue_version_bump_reopens_completed_materialization(
    pool: &PgPool,
) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_110;
    let input = serde_json::json!({"schema_version": "version-bump-fixture"});
    let params = NewUserAuditJobParams {
        chat_id: CHAT_ID,
        telegram_user_id: USER_ID,
        snapshot_hash: "version-bump-snapshot",
        prompt_version: "prompt-v1",
        input_json: &input,
        avatar_file_id: None,
        avatar_file_unique_id: None,
        review_threshold: 70,
    };

    enqueue_new_user_audit_job(pool, params)
        .await
        .expect("version bump fixture must be enqueued");
    query(
        "update new_user_audit_jobs set status = 'succeeded', assessment_json = '{\"fixture\": \"assessment\"}'::jsonb, materialization_version = 'obsolete-version', materialization_status = 'succeeded', materialization_attempts = 5, materialization_next_attempt_at = now() + interval '1 day', materialization_processing_started_at = now(), materialization_lease_expires_at = now() + interval '1 hour', materialization_error_kind = 'obsolete_failure', materialized_at = now() where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("completed obsolete materialization fixture must be stored");

    enqueue_new_user_audit_job(pool, params)
        .await
        .expect("conflicting enqueue must reopen obsolete materialization");
    let state: (String, i32, bool, bool, bool, Option<String>, bool) = query_as(
        "select materialization_status, materialization_attempts, materialization_next_attempt_at <= now(), materialization_processing_started_at is null, materialization_lease_expires_at is null, materialization_error_kind, materialized_at is null from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("reopened materialization state must be queryable");
    assert_eq!(
        state,
        ("pending".into(), 0, true, true, true, None, true),
        "a materialization version bump must reset the completed replay lifecycle"
    );
    let job_id: i64 = query_scalar(
        "select id from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("version bump fixture id must be queryable");
    query(
        "update new_user_audit_jobs set materialization_status = 'succeeded', materialized_at = now(), materialization_next_attempt_at = now() + interval '1 day' where id = $1",
    )
    .bind(job_id)
    .execute(pool)
    .await
    .expect("version bump replay fixture must be closed");
}

async fn assert_local_only_refresh_reopens_obsolete_materialization(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_112;
    let input = serde_json::json!({"fixture": "local-only-materialization-replay"});
    let params = NewUserAuditJobParams {
        chat_id: CHAT_ID,
        telegram_user_id: USER_ID,
        snapshot_hash: "local-only-materialization-snapshot",
        prompt_version: "prompt-v1",
        input_json: &input,
        avatar_file_id: None,
        avatar_file_unique_id: None,
        review_threshold: 70,
    };
    enqueue_new_user_audit_job(pool, params)
        .await
        .expect("local-only materialization fixture must be enqueued");
    query(
        "update new_user_audit_jobs set status = 'succeeded', assessment_json = '{\"fixture\": \"saved\"}'::jsonb, materialization_version = 'obsolete-version', materialization_status = 'succeeded', materialized_at = now() where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("saved assessment with obsolete materializer must be stored");

    let mut tx = pool
        .begin()
        .await
        .expect("local-only refresh transaction must start");
    reopen_obsolete_materialization_in_transaction(&mut tx, params)
        .await
        .expect("local-only refresh must reopen only the materializer");
    tx.commit()
        .await
        .expect("local-only materializer replay must commit");

    let state: (String, String, String, bool, bool) = query_as(
        "select status, materialization_status, materialization_version, assessment_json is not null, materialization_next_attempt_at <= now() from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("local-only materialization state must be queryable");
    assert_eq!(
        state,
        (
            "succeeded".into(),
            "pending".into(),
            tg_ai_bot_teloxide::features::new_user_audit::repo::CURRENT_MATERIALIZATION_VERSION
                .into(),
            true,
            true
        )
    );
    query(
        "update new_user_audit_jobs set materialization_status = 'retry_wait', materialization_attempts = 3, materialization_next_attempt_at = now() + interval '1 hour', materialization_error_kind = 'retry_backoff', materialized_at = null where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("current-version retry backoff fixture must be stored");
    let mut tx = pool
        .begin()
        .await
        .expect("current-version materializer transaction must start");
    reopen_obsolete_materialization_in_transaction(&mut tx, params)
        .await
        .expect("current-version materializer must remain untouched");
    tx.commit()
        .await
        .expect("current-version materializer state must commit");
    let current_version_retry: (String, i32, bool, Option<String>) = query_as(
        "select materialization_status, materialization_attempts, materialization_next_attempt_at > now(), materialization_error_kind from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("current-version retry state must be queryable");
    assert_eq!(
        current_version_retry,
        ("retry_wait".into(), 3, true, Some("retry_backoff".into()))
    );
    query("delete from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("local-only materialization fixture must be removed from the ready queue");
}

async fn assert_audit_trigger_fingerprint_tracks_pending_and_in_flight_jobs(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_202;
    let input = serde_json::json!({
        "audit_trigger_fingerprint": "hidden-link-message-21",
        "deterministic_campaign_rule": "fresh_money_work_private_contact"
    });
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "trigger-fingerprint-snapshot-a",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("pending trigger-fingerprint audit must be enqueued");

    let job_id: i64 = query_scalar(
        "select id from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2 and snapshot_hash = $3",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .bind("trigger-fingerprint-snapshot-a")
    .fetch_one(pool)
    .await
    .expect("trigger-fingerprint job id must be queryable");

    assert_eq!(
        latest_audit_trigger_fingerprint(pool, CHAT_ID, USER_ID)
            .await
            .expect("pending trigger fingerprint must be readable"),
        Some((
            "hidden-link-message-21".to_string(),
            NewUserAuditStatus::Pending,
            false
        ))
    );

    let worker_a = claim_next_new_user_audit_job(pool)
        .await
        .expect("worker A claim must execute")
        .expect("trigger-fingerprint job must enter in-flight state");
    assert_eq!(worker_a.id, job_id);
    assert_eq!(
        latest_audit_trigger_fingerprint(pool, CHAT_ID, USER_ID)
            .await
            .expect("in-flight trigger fingerprint must be readable"),
        Some((
            "hidden-link-message-21".to_string(),
            NewUserAuditStatus::Processing,
            false
        ))
    );

    let changed_input = serde_json::json!({
        "audit_trigger_fingerprint": "hidden-link-message-22",
        "deterministic_campaign_rule": null
    });
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "trigger-fingerprint-snapshot-a",
            prompt_version: "prompt-v1",
            input_json: &changed_input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("changed exact-link evidence must reopen the same-key generation");
    assert_eq!(
        latest_audit_trigger_fingerprint(pool, CHAT_ID, USER_ID)
            .await
            .expect("latest changed trigger fingerprint must be readable"),
        Some((
            "hidden-link-message-22".to_string(),
            NewUserAuditStatus::Pending,
            false
        ))
    );
    let generation_state: (String, i32, bool, Option<String>) = query_as(
        "select status, attempts, lease_expires_at is null, input_json->>'deterministic_campaign_rule' from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2 and snapshot_hash = $3",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .bind("trigger-fingerprint-snapshot-a")
    .fetch_one(pool)
    .await
    .expect("changed trigger generation state must be queryable");
    assert_eq!(
        generation_state,
        (
            "pending".into(),
            0,
            true,
            Some("fresh_money_work_private_contact".into())
        ),
        "changing exact link evidence must revoke the old lease and preserve the verdict frozen for this generation"
    );

    let worker_b = claim_next_new_user_audit_job(pool)
        .await
        .expect("worker B claim must execute")
        .expect("reopened same-key generation must be claimable");
    assert_eq!(worker_b.id, job_id);
    let stale_deterministic_assessment = serde_json::json!({
        "first_message_assessment": null,
        "avatar_observation": null,
        "profile_assessment": {
            "risk_patterns": ["money_dm_bait"], "evidence": [],
            "contradictions": [], "review_priority": "high",
            "confidence": 0.99, "summary": "Stale worker A result."
        }
    });
    assert_eq!(
        finalize_new_user_audit_job(
            pool,
            &worker_a,
            tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditOutcome {
                assessment_json: &stale_deterministic_assessment,
                provider: "deterministic_rules",
                model: "fixture",
            },
        )
        .await
        .expect("stale worker A finalizer must execute"),
        CasResult::LeaseLost,
        "same-key fingerprint replacement must fence worker A from finalizing worker B's generation"
    );
    let current_assessment = serde_json::json!({
        "first_message_assessment": null,
        "avatar_observation": null,
        "profile_assessment": {
            "risk_patterns": ["no_material_risk_pattern"], "evidence": [],
            "contradictions": [], "review_priority": "low",
            "confidence": 0.5, "summary": "Worker B snapshot."
        }
    });
    assert_eq!(
        finalize_new_user_audit_job(
            pool,
            &worker_b,
            tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditOutcome {
                assessment_json: &current_assessment,
                provider: "fixture",
                model: "fixture",
            },
        )
        .await
        .expect("current worker B finalizer must execute"),
        CasResult::Applied
    );
    let persisted_assessment: serde_json::Value =
        query_scalar("select assessment_json from new_user_audit_jobs where id = $1")
            .bind(job_id)
            .fetch_one(pool)
            .await
            .expect("current worker B assessment must remain stored");
    assert_eq!(persisted_assessment, current_assessment);

    query("delete from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("trigger-fingerprint fixtures must be removed");
}

async fn assert_stale_deterministic_audit_does_not_write_spam_label(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_203;
    const MESSAGE_ID: i32 = 9_000_203;
    let input = serde_json::json!({
        "schema_version": "stale-deterministic-snapshot",
        "audit_trigger_fingerprint": "old-campaign-link",
        "deterministic_campaign_rule": "fresh_money_work_private_contact",
        "text": {"first_message_preview": "Оплачу задание, пишите в личку"}
    });
    let snapshot_hash = "stale-deterministic-snapshot-a";
    query(
        "insert into telegram_chat_users (chat_id, telegram_user_id, first_seen_at, member_status, is_present) values ($1, $2, now(), 'member', true)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("stale deterministic fixture user must exist");
    query(
        "insert into telegram_messages (chat_id, message_id, user_id, text, raw_json) values ($1, $2, $3, 'Оплачу за задание, пишите в личку', jsonb_build_object('date', extract(epoch from now())::bigint))",
    )
    .bind(CHAT_ID)
    .bind(MESSAGE_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("stale deterministic fixture message must exist");
    query(
        "insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, 0, 'low', '[]'::jsonb)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("stale deterministic fixture audit must exist");
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash,
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("stale deterministic fixture job must be enqueued");
    query(
        "update telegram_new_user_profile_audits set unified_audit_snapshot_hash = 'newer-snapshot' where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("audit must advance beyond the queued deterministic snapshot");

    let mut config = Config::from_env().expect("test runtime config must load");
    config.community.chats.get_mut("main").unwrap().id = CHAT_ID;
    config.community.chats.get_mut("main").unwrap().moderation = true;
    config.community.moderation.enabled = true;
    config.llm_profiles = None;
    config.chat_registry =
        ChatRegistry::new(&config.community).expect("fixture chat registry must build");
    process_next_new_user_audit_job(&Bot::new("fixture-token"), pool, &config)
        .await
        .expect("stale deterministic job processing must finish without API calls");

    let is_spammer: bool = query_scalar(
        "select is_spammer from telegram_chat_users where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("fixture spam status must be queryable");
    let system_spam_labels: i64 = query_scalar(
        "select count(*) from spam_label_events where chat_id = $1 and telegram_user_id = $2 and label = 'spam' and source = 'system'",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("system spam-label count must be queryable");

    query("delete from spam_label_events where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("stale deterministic label events must be removed");
    query("delete from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("stale deterministic audit job must be removed");
    query(
        "delete from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("stale deterministic audit must be removed");
    query("delete from telegram_messages where chat_id = $1 and user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("stale deterministic message must be removed");
    query("delete from telegram_chat_users where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("stale deterministic user must be removed");

    assert!(
        !is_spammer,
        "stale campaign snapshot must not label the user spam"
    );
    assert_eq!(
        system_spam_labels, 0,
        "stale campaign must not write a system label"
    );
}

async fn assert_stale_materialization_result_is_distinct(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_204;
    let input = serde_json::json!({"text": {"first_message_preview": null}});
    query(
        "insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, 12, 'low', '[]'::jsonb)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("stale materialization audit fixture must exist");
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "materialization-snapshot-old",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("stale materialization fixture job must be enqueued");
    query(
        "update new_user_audit_jobs set status = 'succeeded', assessment_json = '{\"fixture\": \"saved\"}'::jsonb, materialization_status = 'pending', materialization_version = $3 where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .bind(tg_ai_bot_teloxide::features::new_user_audit::repo::CURRENT_MATERIALIZATION_VERSION)
    .execute(pool)
    .await
    .expect("stored assessment must be ready for materialization replay");
    query(
        "update telegram_new_user_profile_audits set unified_audit_snapshot_hash = 'materialization-snapshot-current' where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("baseline must advance beyond the saved assessment");

    let replay = claim_next_new_user_audit_job(pool)
        .await
        .expect("stale materialization claim must execute")
        .expect("saved assessment must be claimable for replay");
    assert!(replay.is_materialization_replay);
    let result = materialize_new_user_audit_job(
        pool,
        &replay,
        &ScoreComponents {
            baseline_score: 80,
            baseline_signals: serde_json::json!([{"label": "stale_fixture"}]),
            first_message_score: 0,
            first_message_signals: serde_json::json!([]),
            avatar_score: 0,
            avatar_signals: serde_json::json!([]),
            personal_channel_score: 0,
            personal_channel_signals: serde_json::json!([]),
            review_threshold: 70,
            first_message_embedding: None,
            external_score: 0,
            external_signals: serde_json::json!([]),
        },
        "fixture-embedding-model",
        None,
    )
    .await
    .expect("stale materialization must return a classified CAS result");

    let (materialization_status, error_kind): (String, Option<String>) = query_as(
        "select materialization_status, materialization_error_kind from new_user_audit_jobs where id = $1",
    )
    .bind(replay.id)
    .fetch_one(pool)
    .await
    .expect("stale materialization terminal state must be queryable");
    let review_count: i64 = query_scalar(
        "select count(*) from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("stale materialization must not create a review request");
    query("delete from spam_review_requests where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("stale materialization review fixture must be removed");
    query("delete from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("stale materialization job must be removed");
    query(
        "delete from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("stale materialization audit must be removed");

    assert_eq!(result, CasResult::Stale);
    assert_eq!(materialization_status, "stale");
    assert_eq!(error_kind.as_deref(), Some("snapshot_stale"));
    assert_eq!(
        review_count, 0,
        "stale score must not enter moderator review"
    );
}

async fn assert_new_user_audit_generation_finalizer_retries_real_transient_sqlstate(
    database_url: &str,
) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_111;

    let retry_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database_url)
        .await
        .expect("retry test database pool must connect");
    let input = serde_json::json!({"schema_version": "generation-retry-fixture"});
    let assessment = serde_json::json!({"fixture": "retry-assessment"});

    enqueue_new_user_audit_job(
        &retry_pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "generation-retry-snapshot",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("generation retry fixture must be enqueued");
    let claim = claim_next_new_user_audit_job(&retry_pool)
        .await
        .expect("generation retry claim must execute")
        .expect("generation retry job must be claimable");

    query("drop trigger if exists new_user_audit_generation_retry_timeout on new_user_audit_jobs")
        .execute(&retry_pool)
        .await
        .expect("previous retry trigger must be removable");
    query("drop function if exists new_user_audit_generation_retry_timeout()")
        .execute(&retry_pool)
        .await
        .expect("previous retry trigger function must be removable");
    query("drop sequence if exists new_user_audit_generation_retry_calls")
        .execute(&retry_pool)
        .await
        .expect("previous retry sequence must be removable");
    query("create sequence new_user_audit_generation_retry_calls")
        .execute(&retry_pool)
        .await
        .expect("retry sequence must be created");
    query(
        "create function new_user_audit_generation_retry_timeout() returns trigger language plpgsql as $$ begin perform nextval('new_user_audit_generation_retry_calls'); perform pg_sleep(0.2); return new; end; $$",
    )
    .execute(&retry_pool)
    .await
    .expect("retry trigger function must be created");
    query(
        "create trigger new_user_audit_generation_retry_timeout before update on new_user_audit_jobs for each row execute function new_user_audit_generation_retry_timeout()",
    )
    .execute(&retry_pool)
    .await
    .expect("retry trigger must be created");

    let mut connection = retry_pool
        .acquire()
        .await
        .expect("retry pool connection must be acquired");
    query("set statement_timeout = '50ms'")
        .execute(&mut *connection)
        .await
        .expect("retry connection timeout must be configured");
    drop(connection);

    let error = finalize_new_user_audit_job(
        &retry_pool,
        &claim,
        tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditOutcome {
            assessment_json: &assessment,
            provider: "fixture",
            model: "fixture",
        },
    )
    .await
    .expect_err("cancelled finalization must exhaust its local transient retries");
    assert!(
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(|error| error.as_database_error())
            .and_then(|error| error.code())
            .is_some_and(|code| code.as_ref() == "57014"),
        "expected PostgreSQL query-cancel SQLSTATE after transient retries: {error:#}"
    );
    let retry_attempts: i64 =
        query_scalar("select last_value from new_user_audit_generation_retry_calls")
            .fetch_one(&retry_pool)
            .await
            .expect("retry sequence must be readable");
    assert_eq!(
        retry_attempts, 4,
        "initial attempt plus three local retries"
    );

    query("drop trigger new_user_audit_generation_retry_timeout on new_user_audit_jobs")
        .execute(&retry_pool)
        .await
        .expect("retry trigger must be removed");
    query("drop function new_user_audit_generation_retry_timeout()")
        .execute(&retry_pool)
        .await
        .expect("retry trigger function must be removed");
    query("drop sequence new_user_audit_generation_retry_calls")
        .execute(&retry_pool)
        .await
        .expect("retry sequence must be removed");
}

async fn assert_unified_enqueue_and_finalizer_share_lock_order(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_095;
    let input = serde_json::json!({"schema_version": "lock-order-fixture"});

    query(
        "insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, 0, 'low', '[]'::jsonb)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("lock-order audit fixture must be inserted");
    let job_id: i64 = query_scalar(
        "insert into new_user_audit_jobs (chat_id, telegram_user_id, snapshot_hash, prompt_version, input_json) values ($1, $2, 'lock-order-snapshot', 'prompt-v1', $3) returning id",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .bind(&input)
    .fetch_one(pool)
    .await
    .expect("lock-order job fixture must be inserted");

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let enqueue_pool = pool.clone();
    let enqueue_barrier = Arc::clone(&barrier);
    let enqueue = async move {
        let mut tx = enqueue_pool.begin().await?;
        query("update new_user_audit_jobs set updated_at = now() where id = $1")
            .bind(job_id)
            .execute(&mut *tx)
            .await?;
        enqueue_barrier.wait().await;
        query("select pg_sleep(0.1)").execute(&mut *tx).await?;
        query("update telegram_new_user_profile_audits set unified_audit_snapshot_hash = 'lock-order-snapshot' where chat_id = $1 and telegram_user_id = $2")
            .bind(CHAT_ID)
            .bind(USER_ID)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    };
    let finalizer_pool = pool.clone();
    let finalizer_barrier = Arc::clone(&barrier);
    let finalizer = async move {
        finalizer_barrier.wait().await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let mut tx = finalizer_pool.begin().await?;
        query("update new_user_audit_jobs set status = 'succeeded' where id = $1")
            .bind(job_id)
            .execute(&mut *tx)
            .await?;
        query("update telegram_new_user_profile_audits set risk_score = 80 where chat_id = $1 and telegram_user_id = $2")
            .bind(CHAT_ID)
            .bind(USER_ID)
            .execute(&mut *tx)
            .await?;
        query("insert into spam_review_requests (chat_id, telegram_user_id, risk_score, risk_signals) values ($1, $2, 80, '[]'::jsonb)")
            .bind(CHAT_ID)
            .bind(USER_ID)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    };

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::try_join!(enqueue, finalizer)
    })
    .await
    .expect("canonical lock order must not deadlock")
    .expect("concurrent enqueue and finalizer transactions must commit");

    query("delete from spam_review_requests where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("lock-order review fixture must be removed");
}

async fn assert_successful_audit_replays_for_materialization(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_097;
    let input = serde_json::json!({"schema_version": "fixture-v1"});
    query(
        "insert into telegram_chat_users (chat_id, telegram_user_id, first_message_id) values ($1, $2, 301)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("materialization delivery chat user must exist");
    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Replay Review')")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("materialization delivery profile must exist");
    query(
        "insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, 0, 'low', '[]'::jsonb)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("shadow replay audit baseline must be inserted");
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "shadow-replay-snapshot",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("shadow replay audit job must be enqueued");

    let shadow_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("shadow audit claim must execute")
        .expect("shadow audit job must be claimable");
    let assessment = serde_json::json!({
        "avatar_observation": null,
        "first_message_assessment": null,
        "profile_assessment": {
            "risk_patterns": ["no_material_risk_pattern"],
            "evidence": [], "contradictions": ["Нет признаков."],
            "review_priority": "low", "confidence": 0.5, "summary": "Нейтрально."
        }
    });
    assert_eq!(
        finalize_new_user_audit_job(
            pool,
            &shadow_claim,
            tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditOutcome {
                assessment_json: &assessment,
                provider: "fixture",
                model: "fixture",
            },
        )
        .await
        .expect("shadow audit success must finalize"),
        CasResult::Applied
    );
    query(
        "update new_user_audit_jobs set materialization_status = 'pending', materialization_lease_expires_at = null where id = $1",
    )
    .bind(shadow_claim.id)
    .execute(pool)
    .await
    .expect("stored replay fixture must be restored for materialization");

    let replay_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("replay claim must execute")
        .expect("successful assessment must be replayable");
    assert!(replay_claim.is_materialization_replay);
    let current_snapshot_hash: Option<String> = query_scalar(
        "select unified_audit_snapshot_hash from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("materialization snapshot must be queryable");
    assert_eq!(
        current_snapshot_hash.as_deref(),
        Some(replay_claim.snapshot_hash.as_str())
    );
    assert_eq!(
        materialize_new_user_audit_job(
            pool,
            &replay_claim,
            &ScoreComponents {
                baseline_score: 96,
                baseline_signals: serde_json::json!([]),
                first_message_score: -6,
                first_message_signals: serde_json::json!([]),
                avatar_score: 0,
                avatar_signals: serde_json::json!([]),
                personal_channel_score: 0,
                personal_channel_signals: serde_json::json!([]),
                review_threshold: 70,
                first_message_embedding: None,
                external_score: 0,
                external_signals: serde_json::json!([]),
            },
            "fixture-embedding-model",
            None,
        )
        .await
        .expect("stored assessment materialization must finalize"),
        CasResult::Applied
    );
    let state: (String, String) =
        query_as("select status, materialization_status from new_user_audit_jobs where id = $1")
            .bind(replay_claim.id)
            .fetch_one(pool)
            .await
            .expect("materialized replay state must be stored");
    assert_eq!(state, ("succeeded".to_string(), "succeeded".to_string()));

    let persisted_scores: (i32, i32, String) = query_as(
        "select risk_baseline_score, risk_first_message_score, risk_level from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("bounded score components must persist without violating checks");
    assert_eq!(persisted_scores, (96, 0, "high".to_string()));

    let review_score: i32 = query_scalar(
        "select risk_score from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("high-risk audit must create its review request");
    assert_eq!(review_score, 96);

    let review_count: i64 = query_scalar(
        "select count(*) from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("materialized audit must create exactly one review request");
    assert_eq!(review_count, 1);

    let claimable_review = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("materialized high-risk review must be claimable for delivery")
        .expect("materialized high-risk review must enter the delivery worker");
    assert_eq!(claimable_review.risk_score, 96);
    assert_eq!(claimable_review.first_message_id, Some(301));

    let listener =
        TcpListener::bind("127.0.0.1:0").expect("materialization delivery listener must bind");
    let address = listener
        .local_addr()
        .expect("materialization delivery listener must have an address");
    let response_task = std::thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("materialization delivery listener must accept the card");
        let mut request = Vec::new();
        let mut chunk = [0; 1_024];
        let request_body = loop {
            let bytes_read = stream
                .read(&mut chunk)
                .expect("materialization delivery request must be readable");
            assert!(bytes_read > 0, "Telegram request must include a JSON body");
            request.extend_from_slice(&chunk[..bytes_read]);
            let Some(headers_end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n")
            else {
                continue;
            };
            let headers = String::from_utf8_lossy(&request[..headers_end]);
            let content_length = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .expect("Telegram request must declare its JSON body length");
            let body_start = headers_end + 4;
            if request.len() >= body_start + content_length {
                break request[body_start..body_start + content_length].to_vec();
            }
        };
        let telegram_payload: serde_json::Value = serde_json::from_slice(&request_body)
            .expect("Telegram review request must contain valid JSON");
        assert_eq!(
            telegram_payload["link_preview_options"]["is_disabled"], true,
            "review cards must not advertise links with a generated preview"
        );
        let body = format!(
            r#"{{"ok":true,"result":{{"message_id":1004,"date":1700000000,"chat":{{"id":{CHAT_ID},"type":"supergroup"}},"text":"review"}}}}"#
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .expect("materialization delivery response must be written");
    });
    let bot = Bot::new("test-token").set_api_url(
        format!("http://{address}/")
            .parse()
            .expect("materialization Telegram API URL must parse"),
    );
    send_review(&bot, pool, &claimable_review)
        .await
        .expect("materialized high-risk review must reach Telegram delivery");
    response_task
        .join()
        .expect("materialization delivery response task must finish");
    let delivery_state: (String, Option<i32>) = query_as(
        "select notification_status, notification_message_id from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("completed review delivery state must be readable");
    assert_eq!(delivery_state, ("sent".into(), Some(1004)));

    query("delete from spam_review_requests where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("materialization review fixture must not affect later delivery claims");
    query(
        "delete from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("materialization audit fixture must be cleaned up");
    query("delete from telegram_chat_users where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("materialization chat-user fixture must be cleaned up");
    query("delete from telegram_user_profiles where telegram_user_id = $1")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("materialization user profile fixture must be cleaned up");
}

async fn assert_audit_generation_is_durable_before_materialization(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_094;
    let input = serde_json::json!({"schema_version": "authoritative-boundary-fixture"});
    let assessment = serde_json::json!({
        "avatar_observation": null,
        "first_message_assessment": null,
        "profile_assessment": {
            "risk_patterns": ["no_material_risk_pattern"],
            "evidence": [], "contradictions": ["Нет признаков."],
            "review_priority": "low", "confidence": 0.5, "summary": "Нейтрально."
        }
    });
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "authoritative-boundary-snapshot",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("authoritative boundary job must be enqueued");
    let generation_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("authoritative generation claim must execute")
        .expect("authoritative generation job must be claimable");
    assert_eq!(
        finalize_new_user_audit_job(
            pool,
            &generation_claim,
            tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditOutcome {
                assessment_json: &assessment,
                provider: "fixture",
                model: "fixture",
            },
        )
        .await
        .expect("authoritative generation must persist before materialization"),
        CasResult::Applied
    );
    let generation_state: (String, serde_json::Value, String, i32, bool) = query_as(
        "select status, assessment_json, materialization_status, materialization_attempts, lease_expires_at is null from new_user_audit_jobs where id = $1",
    )
    .bind(generation_claim.id)
    .fetch_one(pool)
    .await
    .expect("durable authoritative generation state must be stored");
    assert_eq!(
        generation_state,
        (
            "succeeded".into(),
            assessment.clone(),
            "pending".into(),
            0,
            true
        )
    );

    query("update new_user_audit_jobs set materialization_status = 'stale' where id <> $1 and assessment_json is not null")
        .bind(generation_claim.id)
        .execute(pool)
        .await
        .expect("other replay fixtures must not affect authoritative boundary assertion");

    let materialization_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("materialization replay claim must execute")
        .expect("stored authoritative assessment must be replayable");
    assert_eq!(materialization_claim.id, generation_claim.id);
    assert!(materialization_claim.is_materialization_replay);
    assert_eq!(materialization_claim.attempts, generation_claim.attempts);
    assert_eq!(
        mark_new_user_audit_materialization_retry(pool, &materialization_claim, "sql_transient",)
            .await
            .expect("transient materialization failure must schedule replay"),
        CasResult::Applied
    );
    assert!(
        claim_next_new_user_audit_job(pool)
            .await
            .expect("generation queue check must execute")
            .is_none(),
        "a materialization retry must never reopen authoritative LLM generation"
    );
}

async fn assert_new_user_audit_generation_materialization_upgrade(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const PROCESSING_USER_ID: i64 = 9_000_092;
    const RETRY_USER_ID: i64 = 9_000_093;
    let assessment = serde_json::json!({"legacy": "assessment"});
    for (user_id, status) in [
        (PROCESSING_USER_ID, "processing"),
        (RETRY_USER_ID, "retry_wait"),
    ] {
        query(
            "insert into new_user_audit_jobs (chat_id, telegram_user_id, snapshot_hash, prompt_version, input_json, status, attempts, next_attempt_at, assessment_json, error_kind) values ($1, $2, $3, 'prompt-v1', '{}'::jsonb, $4, 1, now() + interval '10 minutes', $5, 'legacy_error')",
        )
        .bind(CHAT_ID)
        .bind(user_id)
        .bind(format!("generation-materialization-upgrade-{user_id}"))
        .bind(status)
        .bind(&assessment)
        .execute(pool)
        .await
        .expect("legacy assessment fixture must be inserted");
    }

    sqlx::raw_sql(include_str!(
        "../migrations/20260730122000_new_user_audit_generation_materialization_boundary.sql"
    ))
    .execute(pool)
    .await
    .expect("generation/materialization boundary migration must normalize legacy rows");

    let rows: Vec<(i64, String, String, bool, Option<String>)> = query_as(
        "select telegram_user_id, status, materialization_status, materialization_next_attempt_at > now(), materialization_error_kind from new_user_audit_jobs where chat_id = $1 and telegram_user_id = any($2) order by telegram_user_id",
    )
    .bind(CHAT_ID)
    .bind([PROCESSING_USER_ID, RETRY_USER_ID])
    .fetch_all(pool)
    .await
    .expect("normalized legacy assessment rows must be queryable");
    assert_eq!(
        rows,
        vec![
            (
                PROCESSING_USER_ID,
                "succeeded".into(),
                "pending".into(),
                false,
                None
            ),
            (
                RETRY_USER_ID,
                "succeeded".into(),
                "retry_wait".into(),
                true,
                Some("legacy_error".into())
            ),
        ]
    );
}

async fn assert_new_user_audit_materialization_lifecycle(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_096;
    let input = serde_json::json!({"schema_version": "fixture-v1"});
    query(
        "insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, 0, 'low', '[]'::jsonb)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("materialization lifecycle baseline must be inserted");
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "materialization-lifecycle-snapshot",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .expect("materialization lifecycle job must be enqueued");
    let generation_claim = claim_next_new_user_audit_job(pool)
        .await
        .expect("generation claim must execute")
        .expect("generation job must be claimable");
    let assessment = serde_json::json!({
        "avatar_observation": null,
        "first_message_assessment": null,
        "profile_assessment": {
            "risk_patterns": ["no_material_risk_pattern"],
            "evidence": [], "contradictions": ["Нет признаков."],
            "review_priority": "low", "confidence": 0.5, "summary": "Нейтрально."
        }
    });
    assert_eq!(
        finalize_new_user_audit_job(
            pool,
            &generation_claim,
            tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditOutcome {
                assessment_json: &assessment,
                provider: "fixture",
                model: "fixture",
            },
        )
        .await
        .expect("generation must succeed before replay"),
        CasResult::Applied
    );

    let first_replay = claim_next_new_user_audit_job(pool)
        .await
        .expect("first replay claim must execute")
        .expect("successful generation must be replayable");
    assert!(first_replay.is_materialization_replay);
    assert_eq!(first_replay.attempts, generation_claim.attempts);
    assert_eq!(first_replay.materialization_attempts, 1);
    assert_eq!(
        mark_new_user_audit_materialization_retry(pool, &first_replay, "sql_transient")
            .await
            .expect("replay retry finalizer must execute"),
        CasResult::Applied
    );
    let retry_state: (String, String, i32, bool, bool) = query_as(
        "select status, materialization_status, materialization_attempts, materialization_processing_started_at is null, materialization_lease_expires_at is null from new_user_audit_jobs where id = $1",
    )
    .bind(first_replay.id)
    .fetch_one(pool)
    .await
    .expect("replay retry state must be stored");
    assert_eq!(
        retry_state,
        ("succeeded".into(), "retry_wait".into(), 1, true, true)
    );

    query("update new_user_audit_jobs set materialization_next_attempt_at = now() - interval '1 second' where id = $1")
        .bind(first_replay.id)
        .execute(pool)
        .await
        .expect("replay retry must be made due");
    let stale_replay = claim_next_new_user_audit_job(pool)
        .await
        .expect("retry replay claim must execute")
        .expect("retry replay must be claimable");
    query("update new_user_audit_jobs set materialization_lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(stale_replay.id)
        .execute(pool)
        .await
        .expect("replay lease must expire");
    let current_replay = claim_next_new_user_audit_job(pool)
        .await
        .expect("expired replay claim must execute")
        .expect("expired replay must be reclaimed");
    assert_eq!(
        current_replay.materialization_attempts,
        stale_replay.materialization_attempts + 1
    );
    assert_eq!(
        mark_new_user_audit_materialization_stale(pool, &stale_replay, "malformed_assessment")
            .await
            .expect("stale replay finalizer must execute"),
        CasResult::LeaseLost
    );
    assert_eq!(
        mark_new_user_audit_materialization_stale(pool, &current_replay, "malformed_assessment")
            .await
            .expect("current replay stale finalizer must execute"),
        CasResult::Applied
    );
    let terminal_state: (String, String, String) = query_as(
        "select status, materialization_status, materialization_error_kind from new_user_audit_jobs where id = $1",
    )
    .bind(current_replay.id)
    .fetch_one(pool)
    .await
    .expect("stale replay state must be stored");
    assert_eq!(
        terminal_state,
        (
            "succeeded".into(),
            "stale".into(),
            "malformed_assessment".into()
        )
    );

    query("update new_user_audit_jobs set materialization_status = 'processing', materialization_attempts = 6, materialization_lease_expires_at = now() + interval '10 minutes' where id = $1")
        .bind(current_replay.id)
        .execute(pool)
        .await
        .expect("materialization exhaustion fixture must be stored");
    let exhausted_replay = tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditJob {
        materialization_attempts: 6,
        ..current_replay.clone()
    };
    assert_eq!(
        mark_new_user_audit_materialization_retry(pool, &exhausted_replay, "sql_transient")
            .await
            .expect("exhausted replay finalizer must execute"),
        CasResult::Applied
    );
    let exhaustion_state: (String, String, String) = query_as(
        "select status, materialization_status, materialization_error_kind from new_user_audit_jobs where id = $1",
    )
    .bind(current_replay.id)
    .fetch_one(pool)
    .await
    .expect("exhausted replay state must be stored");
    assert_eq!(
        exhaustion_state,
        ("succeeded".into(), "stale".into(), "retry_exhausted".into())
    );

    query("update new_user_audit_jobs set materialization_status = 'pending', materialization_version = 'obsolete-version' where id = $1")
        .bind(current_replay.id)
        .execute(pool)
        .await
        .expect("obsolete replay version fixture must be stored");
    assert!(
        claim_next_new_user_audit_job(pool)
            .await
            .expect("version-gated replay claim must execute")
            .is_none(),
        "authoritative replay must require the current materialization version"
    );
}

async fn assert_text_observations_materialize_without_promoting_review_risk(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_103;
    let input = serde_json::json!({"schema_version": "fixture-v1"});
    query("insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, 0, 'low', '[]'::jsonb)")
        .bind(CHAT_ID).bind(USER_ID).execute(pool).await.unwrap();
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT_ID,
            telegram_user_id: USER_ID,
            snapshot_hash: "text-observation-snapshot",
            prompt_version: "prompt-v1",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .unwrap();
    let claim = claim_next_new_user_audit_job(pool).await.unwrap().unwrap();
    assert_eq!(claim.telegram_user_id, USER_ID);
    let assessment_json = serde_json::json!({
        "avatar_observation": null,
        "first_message_assessment": {
            "relation_to_chat": "on_topic", "direct_dm_offer": false,
            "offtopic_promo": false, "template_campaign": false,
            "self_reference_grammar": "none_or_unclear",
            "profile_name_grammar_relation": "not_applicable",
            "risk_markers": [], "evidence": [], "summary": "Обычный вопрос.", "confidence": 0.9,
        },
        "profile_assessment": {
            "risk_patterns": ["no_material_risk_pattern"], "evidence": [],
            "contradictions": [], "review_priority": "low", "confidence": 0.5, "summary": "Нейтрально.",
        },
    });
    assert_eq!(
        finalize_new_user_audit_job(
            pool,
            &claim,
            tg_ai_bot_teloxide::features::new_user_audit::repo::NewUserAuditOutcome {
                assessment_json: &assessment_json,
                provider: "fixture",
                model: "fixture",
            }
        )
        .await
        .unwrap(),
        CasResult::Applied
    );
    let replay = claim_next_new_user_audit_job(pool).await.unwrap().unwrap();
    assert_eq!(replay.id, claim.id);
    let assessment =
        teloxide_antispam::assessment::NewUserAuditAssessment::parse(&assessment_json.to_string())
            .unwrap();
    let components = teloxide_antispam::scoring::score_assessment(
        69,
        serde_json::json!([]),
        &assessment,
        teloxide_antispam::scoring::FirstMessageScoreContext {
            linear_spam_probability: Some(0.2),
            linear_spam_model_version: Some("synthetic-v2".into()),
            linear_spam_calibration: Some(teloxide_antispam::calibration::LinearScoreCalibration {
                version: "synthetic-calibration-v2".into(),
                supporting_threshold: 0.9,
                strong_threshold: 0.975,
                supporting_score: 10,
                strong_score: 18,
            }),
            text_observations: Some(teloxide_antispam::preprocess::prepare_text("#Тeлeфoны").flags),
            ..Default::default()
        },
        70,
    );
    assert_eq!(
        materialize_new_user_audit_job(pool, &replay, &components, "fixture-embedding", None)
            .await
            .unwrap(),
        CasResult::Applied
    );
    let stored: (i32, String, i32, serde_json::Value) = query_as(
        "select risk_score, risk_level, risk_first_message_score, risk_first_message_signals from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    ).bind(CHAT_ID).bind(USER_ID).fetch_one(pool).await.unwrap();
    assert_eq!((stored.0, stored.1.as_str(), stored.2), (69, "medium", 0));
    assert_eq!(stored.3[0]["decision"], "observation_only");
    assert_eq!(stored.3[0]["linear_spam_probability"], 0.2);
    assert_eq!(stored.3[0]["linear_spam_model_version"], "synthetic-v2");
    assert_eq!(
        stored.3[0]["linear_spam_calibration"]["version"],
        "synthetic-calibration-v2"
    );
    assert_eq!(
        stored.3[0]["linear_spam_calibration"]["strong_threshold"],
        0.975
    );
    assert!(
        stored.3[0]["text_observations"]["homoglyph_chars"]
            .as_u64()
            .unwrap()
            > 0
    );
    let review: (i32, serde_json::Value) = query_as(
        "select risk_score, risk_signals from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    ).bind(CHAT_ID).bind(USER_ID).fetch_one(pool).await.unwrap();
    assert_eq!(review.0, 69);
    assert_eq!(review.1, stored.3);
    assert!(claim_next_review_delivery(pool).await.unwrap().is_none());
    for sql in [
        "delete from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
        "delete from new_user_audit_jobs where chat_id = $1 and telegram_user_id = $2",
        "delete from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    ] {
        query(sql)
            .bind(CHAT_ID)
            .bind(USER_ID)
            .execute(pool)
            .await
            .unwrap();
    }
}

async fn assert_review_delivery_finalization_requires_current_claim(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_002;
    const FIRST_MESSAGE_ID: i32 = 9_000_002;
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'review fixture')")
        .bind(CHAT_ID)
        .bind(FIRST_MESSAGE_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("review CAS first message must exist");
    query("insert into telegram_chat_users (chat_id, telegram_user_id, first_message_id) values ($1, $2, $3)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("review CAS chat user must exist");
    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Review CAS')")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("review CAS profile must exist");
    query("insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, first_message_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, $3, 80, 'high', '[]'::jsonb)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("high-risk audit must exist");
    let first_claim = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("review creation must succeed")
        .expect("high-risk review must be claimed");
    query("update spam_review_requests set notification_lease_expires_at = now() - interval '1 hour' where id = $1")
        .bind(first_claim.id)
        .execute(pool)
        .await
        .expect("review lease must expire");
    let second_claim = claim_next_review_delivery(pool)
        .await
        .expect("reclaimed review must be claimable")
        .expect("review must be reclaimed");
    assert!(second_claim.notification_attempts > first_claim.notification_attempts);
    assert_eq!(
        mark_review_delivery_succeeded(pool, &first_claim, 1001)
            .await
            .expect("stale review finalization must execute"),
        tg_ai_bot_teloxide::features::jobs::claim::CasResult::LeaseLost
    );
    assert_eq!(
        mark_review_delivery_succeeded(pool, &second_claim, 1002)
            .await
            .expect("current review finalization must execute"),
        tg_ai_bot_teloxide::features::jobs::claim::CasResult::Applied
    );
    let state: (String, i32, Option<i32>) = query_as(
        "select notification_status, notification_attempts, notification_message_id from spam_review_requests where id = $1",
    )
    .bind(second_claim.id)
    .fetch_one(pool)
    .await
    .expect("finalized review must be stored");
    assert_eq!(
        state,
        (
            "sent".into(),
            second_claim.notification_attempts,
            Some(1002)
        )
    );
}

async fn assert_review_delivery_payload_cas_blocks_replaced_and_lowered_risk(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_006;
    const FIRST_MESSAGE_ID: i32 = 9_000_006;
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'review fixture')")
        .bind(CHAT_ID)
        .bind(FIRST_MESSAGE_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("review payload CAS first message must exist");
    query("insert into telegram_chat_users (chat_id, telegram_user_id, first_message_id) values ($1, $2, $3)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("review payload CAS chat user must exist");
    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Payload CAS')")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("review payload CAS profile must exist");
    query("insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, first_message_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, $3, 80, 'high', '[{\"label\": \"single_message_account\"}]'::jsonb)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("high-risk payload CAS audit must exist");

    let replaced_claim = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("payload CAS review creation must succeed")
        .expect("high-risk payload CAS review must be claimed");
    query("update spam_review_requests set risk_signals = '[{\"label\": \"personal_channel_attached\"}]'::jsonb where id = $1")
        .bind(replaced_claim.id)
        .execute(pool)
        .await
        .expect("review payload must be replaceable while claimed");
    let listener = TcpListener::bind("127.0.0.1:0").expect("Telegram stub listener must bind");
    listener
        .set_nonblocking(true)
        .expect("Telegram stub listener must be nonblocking");
    let bot = Bot::new("test-token").set_api_url(
        format!(
            "http://{}/",
            listener
                .local_addr()
                .expect("Telegram stub address must exist")
        )
        .parse()
        .expect("Telegram stub API URL must parse"),
    );
    send_review(&bot, pool, &replaced_claim)
        .await
        .expect("replaced payload must be skipped before Telegram delivery");
    assert_eq!(
        listener
            .accept()
            .expect_err("replaced payload must not open a Telegram connection")
            .kind(),
        ErrorKind::WouldBlock
    );

    query("update spam_review_requests set notification_status = 'pending', notification_lease_expires_at = null where id = $1")
        .bind(replaced_claim.id)
        .execute(pool)
        .await
        .expect("replaced payload fixture must be returned to pending");
    let lowered_claim = claim_next_review_delivery(pool)
        .await
        .expect("replaced high-risk review must be reclaimable")
        .expect("replaced high-risk review must be claimed again");
    query("update spam_review_requests set risk_score = 69 where id = $1")
        .bind(lowered_claim.id)
        .execute(pool)
        .await
        .expect("review risk must be lowerable while claimed");
    send_review(&bot, pool, &lowered_claim)
        .await
        .expect("lowered-risk payload must be skipped before Telegram delivery");
    assert_eq!(
        listener
            .accept()
            .expect_err("lowered-risk payload must not open a Telegram connection")
            .kind(),
        ErrorKind::WouldBlock
    );

    query("update spam_review_requests set notification_status = 'pending', notification_lease_expires_at = null, risk_score = 80 where id = $1")
        .bind(lowered_claim.id)
        .execute(pool)
        .await
        .expect("threshold CAS fixture must be returned to pending");
    let threshold_claim = claim_next_review_delivery(pool)
        .await
        .expect("threshold-changed review must be claimable")
        .expect("threshold-changed review must be claimed");
    query("update spam_review_requests set review_threshold = 90 where id = $1")
        .bind(threshold_claim.id)
        .execute(pool)
        .await
        .expect("review threshold must be changeable while claimed");
    send_review(&bot, pool, &threshold_claim)
        .await
        .expect("threshold-changed payload must be skipped before Telegram delivery");
    assert_eq!(
        listener
            .accept()
            .expect_err("threshold-changed payload must not open a Telegram connection")
            .kind(),
        ErrorKind::WouldBlock
    );
    let threshold_state: (String, bool, i32) = query_as(
        "select notification_status, notification_lease_expires_at is null, review_threshold from spam_review_requests where id = $1",
    )
    .bind(threshold_claim.id)
    .fetch_one(pool)
    .await
    .expect("threshold-changed review state must be readable");
    assert_eq!(threshold_state, ("pending".into(), true, 90));
}

async fn assert_stale_review_delivery_failure_does_not_finalize_replaced_payload(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_007;
    const FIRST_MESSAGE_ID: i32 = 9_000_007;
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'review fixture')")
        .bind(CHAT_ID)
        .bind(FIRST_MESSAGE_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("stale failure first message must exist");
    query("insert into telegram_chat_users (chat_id, telegram_user_id, first_message_id) values ($1, $2, $3)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("stale failure chat user must exist");
    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Stale failure')")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("stale failure profile must exist");
    query("insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, first_message_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, $3, 80, 'high', '[{\"label\": \"single_message_account\"}]'::jsonb)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("stale failure audit must exist");
    let review = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("stale failure review creation must succeed")
        .expect("stale failure review must be claimed");
    let review_id = review.id;

    let listener = TcpListener::bind("127.0.0.1:0").expect("stale failure listener must bind");
    let address = listener
        .local_addr()
        .expect("stale failure listener must have an address");
    let (request_received, request_received_wait) = sync_channel(1);
    let (send_response, send_response_wait) = sync_channel(1);
    let response_task = std::thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("stale failure listener must accept the request");
        let mut request = [0; 1_024];
        let _ = stream.read(&mut request);
        request_received
            .send(())
            .expect("stale failure request receipt must be reported");
        send_response_wait
            .recv()
            .expect("stale failure response must be released");
        stream
            .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .expect("stale failure response must be written");
    });
    let bot = Bot::new("test-token").set_api_url(
        format!("http://{address}/")
            .parse()
            .expect("stale failure Telegram API URL must parse"),
    );
    let delivery_pool = pool.clone();
    let delivery = tokio::spawn(async move { send_review(&bot, &delivery_pool, &review).await });
    tokio::task::spawn_blocking(move || {
        request_received_wait
            .recv()
            .expect("stale failure request must reach Telegram")
    })
    .await
    .expect("stale failure request wait must not panic");

    query("update spam_review_requests set risk_signals = '[{\"label\": \"personal_channel_attached\"}]'::jsonb where id = $1")
        .bind(review_id)
        .execute(pool)
        .await
        .expect("review payload must change while the HTTP request is in flight");
    send_response
        .send(())
        .expect("stale failure response must be released");
    assert!(
        delivery
            .await
            .expect("stale failure delivery task must not panic")
            .is_err(),
        "HTTP 500 must reach the failure finalizer"
    );
    response_task
        .join()
        .expect("stale failure response task must complete");

    let state: (String, i32, Option<String>, serde_json::Value) = query_as(
        "select notification_status, notification_consecutive_failures, notification_error_kind, risk_signals from spam_review_requests where id = $1",
    )
    .bind(review_id)
    .fetch_one(pool)
    .await
    .expect("stale failure state must be readable");
    assert_eq!(state.0, "processing");
    assert_eq!(state.1, 0);
    assert_eq!(state.2, None);
    assert_eq!(
        state.3,
        serde_json::json!([{"label": "personal_channel_attached"}])
    );
}

async fn assert_review_delivery_retry_uses_consecutive_failures(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_004;
    const FIRST_MESSAGE_ID: i32 = 9_000_004;

    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'review fixture')")
        .bind(CHAT_ID)
        .bind(FIRST_MESSAGE_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("review retry first message must exist");
    query("insert into telegram_chat_users (chat_id, telegram_user_id, first_message_id) values ($1, $2, $3)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("review retry chat user must exist");
    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Review retry')")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("review retry profile must exist");
    query("insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, first_message_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, $3, 80, 'high', '[]'::jsonb)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("high-risk retry audit must exist");

    let initial_claim = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("review creation must succeed")
        .expect("high-risk review must be claimed");
    query(
        "update spam_review_requests set notification_status = 'retry_wait', notification_attempts = 20, notification_consecutive_failures = 0, notification_next_attempt_at = now(), notification_processing_started_at = null, notification_lease_expires_at = null where id = $1",
    )
    .bind(initial_claim.id)
    .execute(pool)
    .await
    .expect("high claim sequence fixture must be stored");

    let retry_claim = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("specific retry claim must succeed")
        .expect("retryable high-risk review must be claimed");
    assert_eq!(retry_claim.notification_attempts, 21);
    assert_eq!(retry_claim.notification_consecutive_failures, 0);

    let listener =
        TcpListener::bind("127.0.0.1:0").expect("local transient failure listener must bind");
    let address = listener
        .local_addr()
        .expect("local transient failure listener must have an address");
    let response_task = std::thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("local transient failure listener must accept the request");
        let mut request = [0; 1_024];
        let _ = stream.read(&mut request);
        let body = br#"{"ok":false,"error_code":500,"description":"Internal Server Error"}"#;
        stream
            .write_all(
                format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .and_then(|()| stream.write_all(body))
            .expect("local transient failure response must be written");
    });
    let bot = Bot::new("test-token").set_api_url(
        format!("http://{address}/")
            .parse()
            .expect("local Telegram API URL must parse"),
    );
    assert!(
        send_review(&bot, pool, &retry_claim).await.is_err(),
        "HTTP 500 must exercise production transient failure handling"
    );
    response_task
        .join()
        .expect("local transient failure response task must complete");

    let failed_state: (String, i32, i32) = query_as(
        "select notification_status, notification_attempts, notification_consecutive_failures from spam_review_requests where id = $1",
    )
    .bind(retry_claim.id)
    .fetch_one(pool)
    .await
    .expect("transient failure state must be stored");
    assert_eq!(failed_state, ("retry_wait".into(), 21, 1));

    query("update spam_review_requests set notification_next_attempt_at = now() where id = $1")
        .bind(retry_claim.id)
        .execute(pool)
        .await
        .expect("retry must be made due");
    let success_claim = claim_next_review_delivery(pool)
        .await
        .expect("retry claim query must succeed")
        .expect("failed review must be claimable again");
    assert_eq!(success_claim.id, retry_claim.id);
    assert_eq!(success_claim.notification_attempts, 22);
    assert_eq!(success_claim.notification_consecutive_failures, 1);
    assert_eq!(
        mark_review_delivery_succeeded(pool, &success_claim, 1_003)
            .await
            .expect("production success finalizer must execute"),
        CasResult::Applied
    );
    let success_state: (String, i32) = query_as(
        "select notification_status, notification_consecutive_failures from spam_review_requests where id = $1",
    )
    .bind(success_claim.id)
    .fetch_one(pool)
    .await
    .expect("successful retry state must be stored");
    assert_eq!(success_state, ("sent".into(), 0));
}

async fn assert_terminal_review_delivery_stays_closed(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_003;
    const FIRST_MESSAGE_ID: i32 = 9_000_003;
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'review fixture')")
        .bind(CHAT_ID)
        .bind(FIRST_MESSAGE_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("terminal review first message must exist");
    query("insert into telegram_chat_users (chat_id, telegram_user_id, first_message_id) values ($1, $2, $3)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("terminal review chat user must exist");
    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Terminal review')")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("terminal review profile must exist");
    query("insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, first_message_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, $3, 80, 'high', '[]'::jsonb)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .bind(FIRST_MESSAGE_ID)
        .execute(pool)
        .await
        .expect("terminal high-risk audit must exist");
    let review = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("terminal review creation must succeed")
        .expect("high-risk review must be claimed");
    query("update spam_review_requests set notification_status = 'failed', notification_consecutive_failures = 5, notified_risk_score = null, notified_risk_signals = null where id = $1")
        .bind(review.id)
        .execute(pool)
        .await
        .expect("terminal delivery state must be writable");
    query("update telegram_new_user_profile_audits set risk_score = 90, risk_signal_breakdown = '[{\"label\": \"late_signal\"}]'::jsonb where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("late audit signal must be writable");
    assert!(
        create_review(pool, CHAT_ID, USER_ID)
            .await
            .expect("terminal review refresh must succeed")
            .is_none(),
        "terminal delivery must not be reopened by enrichment"
    );
    let state: (String, i32) = query_as(
        "select notification_status, notification_consecutive_failures from spam_review_requests where id = $1",
    )
    .bind(review.id)
    .fetch_one(pool)
    .await
    .expect("terminal delivery state must remain stored");
    assert_eq!(state, ("failed".into(), 5));
}

async fn assert_clean_database_migrations(pool: &PgPool) {
    let migration_count: i64 = query_scalar("select count(*) from _sqlx_migrations")
        .fetch_one(pool)
        .await
        .expect("migration ledger must exist");
    assert!(migration_count > 0, "all migrations must be applied");

    let lols_table: Option<String> =
        query_scalar("select to_regclass('public.lols_spam_users')::text")
            .fetch_one(pool)
            .await
            .expect("retired LOLS mirror lookup must succeed");
    assert_eq!(
        lols_table, None,
        "the unused LOLS mirror table must be removed"
    );

    let captcha_table: Option<String> =
        query_scalar("select to_regclass('public.telegram_risk_captcha_challenges')::text")
            .fetch_one(pool)
            .await
            .expect("risk captcha migration must be applied");
    assert_eq!(
        captcha_table.as_deref(),
        Some("telegram_risk_captcha_challenges")
    );
    let captcha_restriction_state_column: Option<String> = query_scalar(
        "select column_name from information_schema.columns where table_schema = 'public' and table_name = 'telegram_risk_captcha_challenges' and column_name = 'restriction_applied_at'",
    )
    .fetch_optional(pool)
    .await
    .expect("captcha restriction state column must be queryable");
    assert_eq!(
        captcha_restriction_state_column.as_deref(),
        Some("restriction_applied_at")
    );
    let captcha_expiry_column: Option<String> = query_scalar(
        "select column_name from information_schema.columns where table_schema = 'public' and table_name = 'telegram_risk_captcha_challenges' and column_name = 'expires_at'",
    )
    .fetch_optional(pool)
    .await
    .expect("captcha expiry column must be queryable");
    assert_eq!(captcha_expiry_column.as_deref(), Some("expires_at"));

    let post_comment_jobs: Option<String> =
        query_scalar("select to_regclass('public.post_comment_jobs')::text")
            .fetch_one(pool)
            .await
            .expect("post_comment_jobs lookup must succeed");
    assert_eq!(post_comment_jobs.as_deref(), Some("post_comment_jobs"));

    let thread_root_index_ready: bool = query_scalar(
        r#"
        select exists (
            select 1 from pg_index
            where indexrelid = to_regclass('public.telegram_messages_source_channel_root_idx')
              and indisvalid and indisready
        )
        "#,
    )
    .fetch_one(pool)
    .await
    .expect("userstatus thread-root index lookup must succeed");
    assert!(
        thread_root_index_ready,
        "userstatus thread-root partial index must be valid and ready"
    );

    let post_comment_count_backfill_applied: bool = query_scalar(
        "select exists (select 1 from _sqlx_migrations where version = 20261009183000 and success)",
    )
    .fetch_one(pool)
    .await
    .expect("userstatus post-comment count backfill lookup must succeed");
    assert!(
        post_comment_count_backfill_applied,
        "userstatus post-comment count backfill migration must be applied"
    );

    let sent_at_column: bool = query_scalar(
        r#"
        select exists (
            select 1 from information_schema.columns
            where table_schema = 'public' and table_name = 'post_comment_jobs' and column_name = 'sent_at'
        )
        "#,
    )
    .fetch_one(pool)
    .await
    .expect("sent_at column lookup must succeed");
    assert!(
        sent_at_column,
        "sent comment timestamp migration must be applied"
    );

    let voice_alternatives_column: bool = query_scalar(
        r#"
        select exists (
            select 1 from information_schema.columns
            where table_schema = 'public'
              and table_name = 'voice_transcription_jobs'
              and column_name = 'asr_alternatives_json'
        )
        "#,
    )
    .fetch_one(pool)
    .await
    .expect("voice ASR alternatives column lookup must succeed");
    assert!(
        voice_alternatives_column,
        "voice ASR alternatives migration must be applied"
    );

    let avatar_dataset_reference_column: bool = query_scalar(
        r#"
        select exists (
            select 1 from information_schema.columns
            where table_schema = 'public'
              and table_name = 'spammer_avatar_embeddings'
              and column_name = 'dataset_avatar_file_id'
              and is_nullable = 'YES'
        )
        "#,
    )
    .fetch_one(pool)
    .await
    .expect("spammer avatar dataset reference column lookup must succeed");
    assert!(
        avatar_dataset_reference_column,
        "spammer avatar dataset reference migration must be applied"
    );

    let public_messages_view: Option<String> =
        query_scalar("select to_regclass('mcp_public.telegram_messages')::text")
            .fetch_one(pool)
            .await
            .expect("public MCP view lookup must succeed");
    assert_eq!(
        public_messages_view.as_deref(),
        Some("mcp_public.telegram_messages")
    );

    let public_message_media_flags: Vec<String> = query_scalar(
        r#"
        select column_name
        from information_schema.columns
        where table_schema = 'mcp_public'
          and table_name = 'telegram_messages'
          and column_name = any($1)
        order by column_name
        "#,
    )
    .bind(vec!["has_live_photo", "has_video_note"])
    .fetch_all(pool)
    .await
    .expect("public media-kind flag lookup must succeed");
    assert_eq!(
        public_message_media_flags,
        vec!["has_live_photo", "has_video_note"],
        "reviewed video-note and LivePhoto flags must be public"
    );

    let identity_observation_key_contract: bool = query_scalar(
        r#"
        select exists (
            select 1
            from information_schema.columns c
            where c.table_schema = 'public'
              and c.table_name = 'telegram_profile_identity_observations'
              and c.column_name = 'observation_id'
              and c.is_identity = 'YES'
        ) and exists (
            select 1
            from pg_index i
            join pg_class t on t.oid = i.indrelid
            join pg_attribute a on a.attrelid = t.oid and a.attnum = any(i.indkey)
            where t.oid = 'public.telegram_profile_identity_observations'::regclass
              and i.indisunique
              and a.attname = 'observation_id'
        ) and exists (
            select 1
            from information_schema.columns
            where table_schema = 'mcp_public'
              and table_name = 'telegram_profile_identity_observations'
              and column_name = 'observation_id'
        )
        "#,
    )
    .fetch_one(pool)
    .await
    .expect("public identity observation key contract lookup must succeed");
    assert!(
        identity_observation_key_contract,
        "sensitive snapshot_key must not be the only public pagination key"
    );

    let spam_reputation_table: Option<String> =
        query_scalar("select to_regclass('public.shared_spam_reputation')::text")
            .fetch_one(pool)
            .await
            .expect("shared spam reputation table lookup must succeed");
    assert_eq!(
        spam_reputation_table.as_deref(),
        Some("shared_spam_reputation")
    );
}

async fn assert_lols_mirror_retirement_upgrade(pool: &PgPool) {
    query(
        r#"
        create table lols_spam_users (
            telegram_user_id bigint primary key,
            first_seen_at timestamptz not null default now(),
            last_seen_at timestamptz not null default now()
        )
        "#,
    )
    .execute(pool)
    .await
    .expect("legacy LOLS mirror fixture must be created");
    query("insert into lols_spam_users (telegram_user_id) values (42)")
        .execute(pool)
        .await
        .expect("legacy LOLS row must be stored");

    let migration_row = query("delete from _sqlx_migrations where version = $1")
        .bind(20261127140000_i64)
        .execute(pool)
        .await
        .expect("retirement migration fixture must be staged");
    assert_eq!(
        migration_row.rows_affected(),
        1,
        "the retirement migration must already be present before simulating upgrade"
    );

    tg_ai_bot_teloxide::db::migrate(pool)
        .await
        .expect("retirement migration must upgrade a populated legacy mirror");

    let lols_table: Option<String> =
        query_scalar("select to_regclass('public.lols_spam_users')::text")
            .fetch_one(pool)
            .await
            .expect("retired LOLS mirror lookup must succeed");
    assert_eq!(
        lols_table, None,
        "the upgrade must remove the legacy table and its rows"
    );
}

async fn assert_ask_conversation_memory(pool: &PgPool) {
    let invocation_instance = format!("gateway-test-{}", Uuid::new_v4());
    let (first_claim, duplicate_claim) = tokio::join!(
        tg_ai_bot_teloxide::features::ask::gateway::claim_update(
            pool,
            &invocation_instance,
            -7001,
            501
        ),
        tg_ai_bot_teloxide::features::ask::gateway::claim_update(
            pool,
            &invocation_instance,
            -7001,
            501
        ),
    );
    let claims = [first_claim.unwrap(), duplicate_claim.unwrap()];
    assert_eq!(
        claims.iter().filter(|claimed| claimed.is_some()).count(),
        1,
        "concurrent duplicate Telegram updates must have exactly one claimant"
    );
    let token = claims.into_iter().flatten().next().unwrap();
    assert!(
        tg_ai_bot_teloxide::features::ask::gateway::renew_update(
            pool,
            &invocation_instance,
            -7001,
            501,
            token,
        )
        .await
        .unwrap()
    );
    assert!(
        tg_ai_bot_teloxide::features::ask::gateway::claim_update(
            pool,
            &invocation_instance,
            -7001,
            501
        )
        .await
        .unwrap()
        .is_none(),
        "an in-flight update must not be claimed twice"
    );
    tg_ai_bot_teloxide::features::ask::gateway::complete_update(
        pool,
        &invocation_instance,
        -7001,
        501,
        token,
    )
    .await
    .unwrap();
    assert!(
        tg_ai_bot_teloxide::features::ask::gateway::claim_update(
            pool,
            &invocation_instance,
            -7001,
            501
        )
        .await
        .unwrap()
        .is_none(),
        "a completed update must remain idempotent"
    );
    let retry_token = tg_ai_bot_teloxide::features::ask::gateway::claim_update(
        pool,
        &invocation_instance,
        -7001,
        502,
    )
    .await
    .unwrap()
    .unwrap();
    tg_ai_bot_teloxide::features::ask::gateway::release_update(
        pool,
        &invocation_instance,
        -7001,
        502,
        retry_token,
    )
    .await
    .unwrap();
    assert!(
        tg_ai_bot_teloxide::features::ask::gateway::claim_update(
            pool,
            &invocation_instance,
            -7001,
            502
        )
        .await
        .unwrap()
        .is_some(),
        "released failed work must be retryable"
    );
    let expired_owner = tg_ai_bot_teloxide::features::ask::gateway::claim_update(
        pool,
        &invocation_instance,
        -7001,
        503,
    )
    .await
    .unwrap()
    .unwrap();
    query("update ask_gateway_invocations set lease_until = now() - interval '1 second' where instance_id = $1 and chat_id = $2 and message_id = $3")
        .bind(&invocation_instance).bind(-7001_i64).bind(503_i32)
        .execute(pool).await.unwrap();
    let replacement_owner = tg_ai_bot_teloxide::features::ask::gateway::claim_update(
        pool,
        &invocation_instance,
        -7001,
        503,
    )
    .await
    .unwrap()
    .unwrap();
    assert_ne!(expired_owner, replacement_owner);
    assert!(
        !tg_ai_bot_teloxide::features::ask::gateway::renew_update(
            pool,
            &invocation_instance,
            -7001,
            503,
            expired_owner,
        )
        .await
        .unwrap()
    );
    assert!(
        tg_ai_bot_teloxide::features::ask::gateway::renew_update(
            pool,
            &invocation_instance,
            -7001,
            503,
            replacement_owner,
        )
        .await
        .unwrap()
    );
    tg_ai_bot_teloxide::features::ask::gateway::release_update(
        pool,
        &invocation_instance,
        -7001,
        503,
        replacement_owner,
    )
    .await
    .unwrap();

    let instance_a = format!("memory-test-{}", Uuid::new_v4());
    let instance_b = format!("memory-test-b-{}", Uuid::new_v4());
    let scope_a = ConversationScope {
        instance_id: instance_a.clone(),
        profile_key: "agent_test".to_owned(),
        chat_id: -7_001,
        thread_root_message_id: 0,
        participant_user_id: 7_001,
        memory_epoch: 0,
    };
    let scope_other_thread = ConversationScope {
        thread_root_message_id: 91,
        ..scope_a.clone()
    };
    let scope_other_profile = ConversationScope {
        profile_key: "agent_other".to_owned(),
        ..scope_a.clone()
    };
    let scope_other_chat = ConversationScope {
        chat_id: -7_002,
        ..scope_a.clone()
    };
    let scope_private_dm = ConversationScope {
        chat_id: 7_001,
        ..scope_a.clone()
    };
    let scope_other_instance = ConversationScope {
        instance_id: instance_b,
        ..scope_a.clone()
    };
    let mut profile = AgentProfile {
        key: "agent_test".to_owned(),
        identity: "Test agent".to_owned(),
        display_name: "Test agent".to_owned(),
        community_context: "Synthetic".to_owned(),
        system_prompt: String::new(),
        response_style: String::new(),
        capability_document: None,
        model_route: "test".to_owned(),
        tool_allowlist: Vec::new(),
        budgets: tg_ai_bot_teloxide::llm::profiles::AgentBudgets {
            max_steps: 1,
            max_tool_calls: 1,
            action_timeout_sec: 1,
            total_timeout_sec: 1,
            max_output_tokens: 1,
        },
        memory: tg_ai_bot_teloxide::llm::profiles::AgentMemoryConfig::default(),
    };
    profile.memory.enabled = true;
    profile.memory.max_turns = 10;
    profile.memory.max_context_chars = 8_000;
    profile.memory.retention_days = 30;

    let first = ConversationTurn {
        request_message_id: 71_001,
        reply_to_message_id: None,
        user_text: "Remembered question".to_owned(),
        assistant_text: "Answer with provenance".to_owned(),
        source_message_ids: vec![70_999],
        source_urls: vec!["https://example.test/source".to_owned()],
    };
    let (first_write, duplicate_write) = tokio::join!(
        conversation_memory::append_turn(pool, &scope_a, &first, 30, 10),
        conversation_memory::append_turn(pool, &scope_a, &first, 30, 10),
    );
    let writes = [first_write.unwrap(), duplicate_write.unwrap()];
    assert_eq!(writes.into_iter().filter(|inserted| *inserted).count(), 1);

    let thread_turn = ConversationTurn {
        request_message_id: 71_002,
        user_text: "Other reply branch".to_owned(),
        assistant_text: "Other thread answer".to_owned(),
        ..first.clone()
    };
    conversation_memory::append_turn(pool, &scope_other_thread, &thread_turn, 30, 10)
        .await
        .unwrap();
    let instance_turn = ConversationTurn {
        request_message_id: 71_003,
        user_text: "Other instance".to_owned(),
        assistant_text: "Private answer".to_owned(),
        ..first.clone()
    };
    conversation_memory::append_turn(pool, &scope_other_instance, &instance_turn, 30, 10)
        .await
        .unwrap();
    let other_profile_turn = ConversationTurn {
        request_message_id: 71_004,
        user_text: "Other profile memory".to_owned(),
        assistant_text: "isolated".to_owned(),
        ..first.clone()
    };
    conversation_memory::append_turn(pool, &scope_other_profile, &other_profile_turn, 30, 10)
        .await
        .unwrap();
    let other_chat_turn = ConversationTurn {
        request_message_id: 71_005,
        user_text: "Other chat memory".to_owned(),
        assistant_text: "separate chat".to_owned(),
        ..first.clone()
    };
    conversation_memory::append_turn(pool, &scope_other_chat, &other_chat_turn, 30, 10)
        .await
        .unwrap();
    let private_dm_turn = ConversationTurn {
        request_message_id: 71_006,
        user_text: "Private DM memory only".to_owned(),
        assistant_text: "Private DM answer".to_owned(),
        ..first.clone()
    };
    conversation_memory::append_turn(pool, &scope_private_dm, &private_dm_turn, 30, 10)
        .await
        .unwrap();

    // A new connection models process restart: the turn and provenance remain available.
    let database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let restarted_pool = PgPool::connect(&database_url).await.unwrap();
    let own = conversation_memory::load_recent(&restarted_pool, &scope_a, 71_004, &profile, None)
        .await
        .unwrap();
    assert_eq!(own.len(), 1);
    assert!(own[0].user_text.contains("Remembered question"));
    assert_eq!(own[0].source_message_ids, [70_999]);
    assert_eq!(own[0].source_urls, ["https://example.test/source"]);
    assert!(
        conversation_memory::load_recent(
            &restarted_pool,
            &scope_other_profile,
            71_005,
            &profile,
            None
        )
        .await
        .unwrap()[0]
            .user_text
            .contains("Other profile")
    );
    assert!(
        conversation_memory::load_recent(
            &restarted_pool,
            &scope_other_chat,
            71_006,
            &profile,
            None
        )
        .await
        .unwrap()[0]
            .user_text
            .contains("Other chat")
    );
    let private_dm = conversation_memory::load_recent(
        &restarted_pool,
        &scope_private_dm,
        71_007,
        &profile,
        None,
    )
    .await
    .unwrap();
    assert_eq!(private_dm.len(), 1);
    assert!(private_dm[0].user_text.contains("Private DM memory"));
    conversation_memory::forget_conversation(&restarted_pool, &scope_private_dm)
        .await
        .unwrap();
    assert!(
        conversation_memory::load_recent(&restarted_pool, &scope_a, 71_008, &profile, None,)
            .await
            .unwrap()[0]
            .user_text
            .contains("Remembered question")
    );
    assert!(
        conversation_memory::load_recent(
            &restarted_pool,
            &scope_other_thread,
            71_004,
            &profile,
            None
        )
        .await
        .unwrap()[0]
            .user_text
            .contains("Other reply branch")
    );
    assert!(
        conversation_memory::load_recent(
            &restarted_pool,
            &scope_other_instance,
            71_004,
            &profile,
            None
        )
        .await
        .unwrap()[0]
            .user_text
            .contains("Other instance")
    );

    profile.memory.max_turns = 1;
    let bounded_scope = ConversationScope {
        thread_root_message_id: 92,
        ..scope_a.clone()
    };
    for id in [71_010, 71_011] {
        let turn = ConversationTurn {
            request_message_id: id,
            user_text: format!("bounded question {id}"),
            assistant_text: "bounded answer".to_owned(),
            ..first.clone()
        };
        conversation_memory::append_turn(&restarted_pool, &bounded_scope, &turn, 30, 1)
            .await
            .unwrap();
    }
    let bounded =
        conversation_memory::load_recent(&restarted_pool, &bounded_scope, 71_012, &profile, None)
            .await
            .unwrap();
    assert_eq!(bounded.len(), 1);
    assert_eq!(bounded[0].request_message_id, 71_011);
    profile.memory.max_turns = 10;

    let aged = query(
        "update ask_conversation_memory set expires_at = now() - interval '1 second' where instance_id = $1 and command_message_id = $2",
    )
    .bind(&instance_a)
    .bind(first.request_message_id)
    .execute(&restarted_pool)
    .await
    .unwrap()
    ;
    assert_eq!(aged.rows_affected(), 1);
    assert_eq!(
        conversation_memory::purge_expired(&restarted_pool)
            .await
            .unwrap(),
        1
    );
    let expired_count: i64 = query_scalar(
        "select count(*) from ask_conversation_memory where instance_id = $1 and command_message_id = $2",
    )
    .bind(&instance_a)
    .bind(first.request_message_id)
    .fetch_one(&restarted_pool)
    .await
    .unwrap();
    assert_eq!(
        expired_count, 0,
        "expiry cleanup physically deletes idle rows"
    );

    let forgotten = conversation_memory::forget_conversation(&restarted_pool, &scope_other_thread)
        .await
        .unwrap();
    assert_eq!(forgotten, 1);
    assert_eq!(
        conversation_memory::load_recent(
            &restarted_pool,
            &scope_other_instance,
            71_004,
            &profile,
            None,
        )
        .await
        .unwrap()
        .len(),
        1,
        "forget only removes the exact instance/chat/thread/participant scope"
    );
    conversation_memory::forget_conversation(&restarted_pool, &scope_other_instance)
        .await
        .unwrap();
    conversation_memory::forget_conversation(&restarted_pool, &scope_other_profile)
        .await
        .unwrap();
    conversation_memory::forget_conversation(&restarted_pool, &scope_other_chat)
        .await
        .unwrap();
    conversation_memory::forget_conversation(&restarted_pool, &scope_a)
        .await
        .unwrap();
    conversation_memory::forget_conversation(&restarted_pool, &bounded_scope)
        .await
        .unwrap();

    let reply_scope = ConversationScope {
        thread_root_message_id: 90,
        ..scope_a.clone()
    };
    for (id, reply_to, text) in [
        (71_020, 12, "nested branch A"),
        (71_021, 13, "nested branch B"),
    ] {
        let turn = ConversationTurn {
            request_message_id: id,
            reply_to_message_id: Some(reply_to),
            user_text: text.to_owned(),
            assistant_text: format!("answer {text}"),
            source_message_ids: Vec::new(),
            source_urls: Vec::new(),
        };
        conversation_memory::append_turn(&restarted_pool, &reply_scope, &turn, 30, 10)
            .await
            .unwrap();
    }
    let ancestry_a = [90, 11, 12, 71_020].into_iter().collect();
    let history_a = conversation_memory::load_recent(
        &restarted_pool,
        &reply_scope,
        71_022,
        &profile,
        Some(&ancestry_a),
    )
    .await
    .unwrap();
    assert_eq!(history_a.len(), 1);
    assert!(history_a[0].user_text.contains("branch A"));
    let ancestry_b = [90, 11, 13, 71_021].into_iter().collect();
    let history_b = conversation_memory::load_recent(
        &restarted_pool,
        &reply_scope,
        71_023,
        &profile,
        Some(&ancestry_b),
    )
    .await
    .unwrap();
    assert_eq!(history_b.len(), 1);
    assert!(history_b[0].user_text.contains("branch B"));

    // Distinct /ask commands that reply to the same parent are not each
    // other's ancestors; the command ID itself must be present in the chain.
    for (id, text) in [
        (71_024, "same-parent command A"),
        (71_025, "same-parent command B"),
    ] {
        let turn = ConversationTurn {
            request_message_id: id,
            reply_to_message_id: Some(11),
            user_text: text.to_owned(),
            assistant_text: format!("answer {text}"),
            source_message_ids: Vec::new(),
            source_urls: Vec::new(),
        };
        conversation_memory::append_turn(&restarted_pool, &reply_scope, &turn, 30, 10)
            .await
            .unwrap();
    }
    let ancestry_command_a = [90, 11, 71_024].into_iter().collect();
    let history_command_a = conversation_memory::load_recent(
        &restarted_pool,
        &reply_scope,
        71_026,
        &profile,
        Some(&ancestry_command_a),
    )
    .await
    .unwrap();
    assert_eq!(history_command_a.len(), 1);
    assert!(history_command_a[0].user_text.contains("command A"));
    let ancestry_command_b = [90, 11, 71_025].into_iter().collect();
    let history_command_b = conversation_memory::load_recent(
        &restarted_pool,
        &reply_scope,
        71_027,
        &profile,
        Some(&ancestry_command_b),
    )
    .await
    .unwrap();
    assert_eq!(history_command_b.len(), 1);
    assert!(history_command_b[0].user_text.contains("command B"));

    let stale_turn = ConversationTurn {
        request_message_id: 71_030,
        user_text: "started before forget".to_owned(),
        assistant_text: "must not return after forget".to_owned(),
        ..first.clone()
    };
    let mut stale_scope = scope_a.clone();
    stale_scope.memory_epoch = conversation_memory::capture_epoch(&restarted_pool, &scope_a)
        .await
        .unwrap();
    assert!(
        conversation_memory::append_turn(&restarted_pool, &stale_scope, &stale_turn, 30, 10,)
            .await
            .unwrap()
    );
    conversation_memory::forget_conversation(&restarted_pool, &scope_a)
        .await
        .unwrap();
    assert!(
        !conversation_memory::append_turn(&restarted_pool, &stale_scope, &stale_turn, 30, 10,)
            .await
            .unwrap()
    );
    assert!(
        conversation_memory::load_recent(&restarted_pool, &scope_a, 71_031, &profile, None,)
            .await
            .unwrap()
            .is_empty()
    );
    let mut post_forget_scope = scope_a.clone();
    post_forget_scope.memory_epoch = conversation_memory::capture_epoch(&restarted_pool, &scope_a)
        .await
        .unwrap();
    assert_eq!(post_forget_scope.memory_epoch, 2);
    assert!(
        conversation_memory::append_turn(
            &restarted_pool,
            &post_forget_scope,
            &ConversationTurn {
                request_message_id: 71_032,
                user_text: "new request after forget".to_owned(),
                assistant_text: "newly delivered answer".to_owned(),
                ..first.clone()
            },
            30,
            10,
        )
        .await
        .unwrap()
    );
    conversation_memory::forget_conversation(&restarted_pool, &reply_scope)
        .await
        .unwrap();
    conversation_memory::forget_conversation(&restarted_pool, &post_forget_scope)
        .await
        .unwrap();

    let explicit_request_id = 71_099;
    let note_user_id = 700_000_000_000 + (Uuid::new_v4().as_u128() % 1_000_000_000) as i64;
    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Explicit note test')")
        .bind(note_user_id)
        .execute(&restarted_pool)
        .await
        .unwrap();
    add_user_note_from_explicit_request(
        &restarted_pool,
        &AgentNoteScope {
            conversation_chat_id: scope_a.chat_id,
            retrieval_scope_chat_id: scope_a.chat_id,
        },
        note_user_id,
        note_user_id,
        "предпочитаю короткие ответы",
        "Запомни: я предпочитаю короткие ответы",
        explicit_request_id,
    )
    .await
    .unwrap();
    let explicit_source: serde_json::Value = query_scalar(
        "select source_message_ids from telegram_user_notes where chat_id = $1 and telegram_user_id = $2 and note = $3",
    )
    .bind(scope_a.chat_id)
    .bind(note_user_id)
    .bind("предпочитаю короткие ответы")
    .fetch_one(&restarted_pool)
    .await
    .unwrap();
    assert_eq!(explicit_source, serde_json::json!([explicit_request_id]));
    query("delete from telegram_user_notes where chat_id = $1 and telegram_user_id = $2 and note = $3")
        .bind(scope_a.chat_id)
        .bind(note_user_id)
        .bind("предпочитаю короткие ответы")
        .execute(&restarted_pool)
        .await
        .unwrap();
    query("delete from telegram_user_profiles where telegram_user_id = $1")
        .bind(note_user_id)
        .execute(&restarted_pool)
        .await
        .unwrap();
    restarted_pool.close().await;
}

async fn assert_userstatus_post_comment_count_backfill(pool: &PgPool) {
    const CHAT_ID: i64 = -900_000_000_000_001;
    const SOURCE_CHANNEL_ID: i64 = -900_000_000_000_002;
    const ROOT_MESSAGE_ID: i32 = 9_100_001;

    let user_id = 8_000_000_000_i64 + Utc::now().timestamp();
    let direct_replier_id = user_id;
    let nested_replier_id = user_id + 1;
    let unrelated_replier_id = user_id + 2;
    let mut tx = pool
        .begin()
        .await
        .expect("post-comment count fixture transaction must start");

    query(
        r#"
        insert into telegram_messages (chat_id, message_id, user_id, source_channel_id, reply_to_message_id)
        values
            ($1, $2, null, $3, null),
            ($1, $2 + 1, $4, null, $2),
            ($1, $2 + 2, $5, null, $2 + 1),
            ($1, $2 + 3, $5, null, $2 + 2),
            ($1, $2 + 4, $6, null, $2 + 99)
        "#,
    )
    .bind(CHAT_ID)
    .bind(ROOT_MESSAGE_ID)
    .bind(SOURCE_CHANNEL_ID)
    .bind(direct_replier_id)
    .bind(nested_replier_id)
    .bind(unrelated_replier_id)
    .execute(&mut *tx)
    .await
    .expect("post-comment thread fixture messages must be stored");

    query(
        r#"
        insert into telegram_chat_users (chat_id, telegram_user_id, reply_to_channel_post_count)
        values ($1, $2, 1), ($1, $3, 0), ($1, $4, 0)
        "#,
    )
    .bind(CHAT_ID)
    .bind(direct_replier_id)
    .bind(nested_replier_id)
    .bind(unrelated_replier_id)
    .execute(&mut *tx)
    .await
    .expect("post-comment thread fixture users must be stored");

    sqlx::raw_sql(include_str!(
        "../migrations/20261009183000_userstatus_post_comment_count_backfill.sql"
    ))
    .execute(&mut *tx)
    .await
    .expect("post-comment count backfill must include nested replies");

    let counts: Vec<(i64, i64)> = query_as(
        "select telegram_user_id, reply_to_channel_post_count from telegram_chat_users where chat_id = $1 order by telegram_user_id",
    )
    .bind(CHAT_ID)
    .fetch_all(&mut *tx)
    .await
    .expect("backfilled post-comment counts must be queryable");
    assert_eq!(
        counts,
        vec![
            (direct_replier_id, 1),
            (nested_replier_id, 2),
            (unrelated_replier_id, 0),
        ]
    );

    tx.commit()
        .await
        .expect("post-comment count fixture must be committed for repository checks");

    let nested_count = stats_repo::user_post_comment_count(pool, CHAT_ID, nested_replier_id)
        .await
        .expect("missing-cache post-comment fallback must query nested replies");
    assert_eq!(nested_count, 2);

    query("delete from telegram_messages where chat_id = $1")
        .bind(CHAT_ID)
        .execute(pool)
        .await
        .expect("post-comment fixture messages must be removed");
    query("delete from telegram_chat_users where chat_id = $1")
        .bind(CHAT_ID)
        .execute(pool)
        .await
        .expect("post-comment fixture users must be removed");
}

async fn assert_userstatus_totals_covering_index(pool: &PgPool) {
    let index_definition: Option<String> = query_scalar(
        "select indexdef from pg_indexes where schemaname = 'public' and indexname = 'telegram_messages_userstatus_totals_idx'",
    )
    .fetch_optional(pool)
    .await
    .expect("userstatus totals index definition must be queryable");
    let index_definition =
        index_definition.expect("userstatus totals covering index migration must be applied");

    assert!(index_definition.contains("(chat_id, user_id, created_at)"));
    assert!(index_definition.contains("INCLUDE"));
    assert!(index_definition.contains("reply_to_message_id"));
    assert!(index_definition.contains("has_animation"));
    assert!(index_definition.contains("WHERE (source_channel_id IS NULL)"));
}

async fn assert_report_outbox_lifecycle(pool: &PgPool) {
    let now = Utc::now();
    let message_id = now.timestamp() as i32;
    let reporter_user_id = 5_000_000_000_i64 + now.timestamp();
    let target = ReportTarget {
        chat_id: -1001932061163,
        message_id,
        reporter_user_id,
        reported_user_id: reporter_user_id + 1,
        reason: "регрессионная проверка".to_owned(),
        target_text: Some("fixture".to_owned()),
        target_media: "текст".to_owned(),
        target_reply_to_message_id: None,
        target_created_at: now,
        reporter_snapshot: serde_json::json!({"id": reporter_user_id}),
        target_snapshot: serde_json::json!({"id": reporter_user_id + 1}),
    };

    let created = create_report(pool, &target, &[reporter_user_id + 2])
        .await
        .expect("/report must persist the report and queue its delivery");
    let ReportCreation::Created(report_id) = created else {
        panic!("first report attempt must create a report, got {created:?}");
    };
    let deliveries: i64 =
        query_scalar("select count(*) from telegram_report_deliveries where report_id = $1")
            .bind(report_id)
            .fetch_one(pool)
            .await
            .expect("report delivery row must be stored");
    assert_eq!(deliveries, 1);

    assert_eq!(
        create_report(pool, &target, &[reporter_user_id + 2])
            .await
            .expect("duplicate /report must be handled"),
        ReportCreation::AlreadyExists(report_id)
    );
    query("delete from telegram_reports where id = $1")
        .bind(report_id)
        .execute(pool)
        .await
        .expect("regression fixture must be cleaned up");
}

async fn assert_report_contract(pool: &PgPool) {
    for table in ["telegram_reports", "telegram_report_deliveries"] {
        let relation: Option<String> = query_scalar("select to_regclass($1)::text")
            .bind(format!("public.{table}"))
            .fetch_one(pool)
            .await
            .expect("report table lookup must succeed");
        assert_eq!(relation, Some(table.to_owned()));
    }

    let unique_target: bool = query_scalar(
        r#"
        select exists (
            select 1
            from pg_constraint constraint_row
            join pg_class table_row on table_row.oid = constraint_row.conrelid
            where table_row.relname = 'telegram_reports'
              and constraint_row.contype = 'u'
              and pg_get_constraintdef(constraint_row.oid) = 'UNIQUE (chat_id, message_id)'
        )
        "#,
    )
    .fetch_one(pool)
    .await
    .expect("report deduplication constraint lookup must succeed");
    assert!(unique_target, "reports must be unique per chat message");

    let delivery_columns: Vec<String> = query_scalar(
        "select column_name from information_schema.columns where table_schema = 'public' and table_name = 'telegram_report_deliveries' order by ordinal_position",
    )
    .fetch_all(pool)
    .await
    .expect("report delivery columns must be queryable");
    assert_eq!(
        delivery_columns,
        vec![
            "report_id",
            "admin_user_id",
            "status",
            "attempt_count",
            "next_attempt_at",
            "lease_expires_at",
            "telegram_message_id",
            "error_kind",
            "created_at",
            "updated_at",
        ]
    );
}

async fn assert_report_deduplication_and_card_query(pool: &PgPool) {
    let target = ReportTarget {
        chat_id: -1001932061163,
        message_id: 9_700_001,
        reporter_user_id: 9_700_002,
        reported_user_id: 9_700_003,
        reason: "integration fixture".to_owned(),
        target_text: Some("reported message".to_owned()),
        target_media: "текст".to_owned(),
        target_reply_to_message_id: None,
        target_created_at: Utc::now(),
        reporter_snapshot: serde_json::json!({"first_name": "Reporter"}),
        target_snapshot: serde_json::json!({"first_name": "Target"}),
    };

    let report_id = match create_report(pool, &target, &[])
        .await
        .expect("report fixture must be created")
    {
        ReportCreation::Created(report_id) => report_id,
        other => panic!("unexpected report creation result: {other:?}"),
    };
    let duplicate = create_report(pool, &target, &[])
        .await
        .expect("duplicate report fixture must be queryable");
    assert_eq!(duplicate, ReportCreation::AlreadyExists(report_id));

    let different_message = ReportTarget {
        message_id: target.message_id + 1,
        ..target.clone()
    };
    assert_eq!(
        create_report(pool, &different_message, &[])
            .await
            .expect("rate-limit fixture must be queryable"),
        ReportCreation::RateLimited
    );

    let card = load_report(
        pool,
        report_id,
        &teloxide::utils::time::TimeContext::from_name("Europe/Moscow")
            .expect("test time zone must be valid"),
    )
    .await
    .expect("report card query must work against migrated schema");
    assert_eq!(card.id, report_id);
    assert_eq!(card.target_text.as_deref(), Some("reported message"));

    query("delete from telegram_reports where id = $1")
        .bind(report_id)
        .execute(pool)
        .await
        .expect("report fixture cleanup must succeed");
}

async fn assert_auto_moderation_evidence_gate(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const SCORE_ONLY_USER_ID: i64 = 9_000_009_101;
    const SIMILARITY_ONLY_USER_ID: i64 = 9_000_009_102;
    const TEMPLATE_MATCH_USER_ID: i64 = 9_000_009_103;
    const CHANNEL_FUNNEL_USER_ID: i64 = 9_000_009_104;
    const USER_IDS: [i64; 4] = [
        SCORE_ONLY_USER_ID,
        SIMILARITY_ONLY_USER_ID,
        TEMPLATE_MATCH_USER_ID,
        CHANNEL_FUNNEL_USER_ID,
    ];

    for sql in [
        "delete from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = any($2)",
    ] {
        query(sql)
            .bind(CHAT_ID)
            .bind(USER_IDS.as_slice())
            .execute(pool)
            .await
            .expect("auto moderation audit fixtures must be reset");
    }
    for (user_id, signals) in [
        (
            SCORE_ONLY_USER_ID,
            serde_json::json!([{"label": "telegram_id_spam_probability", "coefficient": 13}]),
        ),
        (
            SIMILARITY_ONLY_USER_ID,
            serde_json::json!([{
                "label": "known_spam_campaign_match",
                "template_matches": 0,
                "spam_similarity": 0.99
            }]),
        ),
        (
            TEMPLATE_MATCH_USER_ID,
            serde_json::json!([{
                "label": "known_spam_campaign_match",
                "template_matches": 1,
                "spam_similarity": 0.99
            }]),
        ),
        (
            CHANNEL_FUNNEL_USER_ID,
            serde_json::json!([{"label": "tree_personal_channel_invite_funnel"}]),
        ),
    ] {
        query(
            "insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, risk_signal_breakdown) values ($1, $2, $3) on conflict (chat_id, telegram_user_id) do update set risk_signal_breakdown = excluded.risk_signal_breakdown",
        )
        .bind(CHAT_ID)
        .bind(user_id)
        .bind(signals)
        .execute(pool)
        .await
        .expect("auto moderation audit fixture must be stored");
    }

    let score_only =
        decide_enforcement_for_audit(pool, CHAT_ID, SCORE_ONLY_USER_ID, AutoAction::Ban, false)
            .await
            .expect("score-only ban decision must load its audit");
    assert_eq!(score_only.action, AutoAction::None);
    assert_eq!(
        score_only.safety_gate,
        "ban_evidence_missing_and_review_disabled"
    );

    let score_only_review =
        decide_enforcement_for_audit(pool, CHAT_ID, SCORE_ONLY_USER_ID, AutoAction::Ban, true)
            .await
            .expect("score-only review fallback must load its audit");
    assert_eq!(score_only_review.action, AutoAction::DeleteMessages);
    assert_eq!(
        score_only_review.safety_gate,
        "ban_evidence_missing_review_fallback"
    );

    let similarity_only = decide_enforcement_for_audit(
        pool,
        CHAT_ID,
        SIMILARITY_ONLY_USER_ID,
        AutoAction::Ban,
        false,
    )
    .await
    .expect("similarity-only ban decision must load its audit");
    assert_eq!(similarity_only.action, AutoAction::None);
    assert!(similarity_only.auto_ban_evidence.is_empty());

    let template_match = decide_enforcement_for_audit(
        pool,
        CHAT_ID,
        TEMPLATE_MATCH_USER_ID,
        AutoAction::Ban,
        false,
    )
    .await
    .expect("confirmed template ban decision must load its audit");
    assert_eq!(template_match.action, AutoAction::Ban);
    assert_eq!(
        template_match.auto_ban_evidence,
        vec!["known_spam_campaign_match"]
    );

    let channel_funnel = decide_enforcement_for_audit(
        pool,
        CHAT_ID,
        CHANNEL_FUNNEL_USER_ID,
        AutoAction::Ban,
        false,
    )
    .await
    .expect("explicit channel funnel ban decision must load its audit");
    assert_eq!(channel_funnel.action, AutoAction::Ban);
    assert_eq!(
        channel_funnel.auto_ban_evidence,
        vec!["tree_personal_channel_invite_funnel"]
    );

    let review_without_delivery = decide_enforcement_for_audit(
        pool,
        CHAT_ID,
        SCORE_ONLY_USER_ID,
        AutoAction::DeleteMessages,
        false,
    )
    .await
    .expect("review safety gate must not require evidence lookup");
    assert_eq!(review_without_delivery.action, AutoAction::None);
    assert_eq!(
        review_without_delivery.safety_gate,
        "review_delivery_disabled"
    );

    query("delete from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = any($2)")
        .bind(CHAT_ID)
        .bind(USER_IDS.as_slice())
        .execute(pool)
        .await
        .expect("auto moderation audit fixtures must be removable");
}

async fn assert_risk_captcha_state_transitions(pool: &PgPool) {
    let chat_id = -1_001_932_061_163_i64;
    let user_id = 9_000_009_901_i64;
    let failed_id = Uuid::new_v4();
    let expired_id = Uuid::new_v4();
    query(
        r#"insert into telegram_risk_captcha_challenges
               (id, chat_id, telegram_user_id, audit_job_id, risk_score, question,
                options, correct_option, restore_permissions)
           values ($1, $2, $3, 1, 80, '2 + 2 = ?', '["3", "4", "5", "6"]', 1,
                   '{"can_send_messages": true}')"#,
    )
    .bind(failed_id)
    .bind(chat_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("captcha failure fixture must be created");

    assert_eq!(
        record_wrong_answer(pool, failed_id)
            .await
            .expect("first wrong answer must be recorded"),
        CaptchaCallbackOutcome::Wrong { attempts_left: 2 }
    );
    assert_eq!(
        record_wrong_answer(pool, failed_id)
            .await
            .expect("second wrong answer must be recorded"),
        CaptchaCallbackOutcome::Wrong { attempts_left: 1 }
    );
    assert_eq!(
        record_wrong_answer(pool, failed_id)
            .await
            .expect("third wrong answer must close the challenge"),
        CaptchaCallbackOutcome::Failed
    );
    let failed_status: String =
        query_scalar("select status from telegram_risk_captcha_challenges where id = $1")
            .bind(failed_id)
            .fetch_one(pool)
            .await
            .expect("failed captcha state must be readable");
    assert_eq!(failed_status, "failed");

    query(
        r#"insert into telegram_risk_captcha_challenges
               (id, chat_id, telegram_user_id, audit_job_id, risk_score, question,
                options, correct_option, restore_permissions, status, expires_at)
           values ($1, $2, $3, 1, 80, '2 + 2 = ?', '["3", "4", "5", "6"]', 1,
                   '{"can_send_messages": true}', 'expired', now() - interval '1 second')"#,
    )
    .bind(expired_id)
    .bind(chat_id)
    .bind(user_id + 2)
    .execute(pool)
    .await
    .expect("expired captcha state must be valid");
    let expired: (String, bool) = query_as(
        "select status, expires_at <= now() from telegram_risk_captcha_challenges where id = $1",
    )
    .bind(expired_id)
    .fetch_one(pool)
    .await
    .expect("expired captcha state must be readable");
    assert_eq!(expired, ("expired".into(), true));

    let passed_id = Uuid::new_v4();
    query(
        r#"insert into telegram_risk_captcha_challenges
               (id, chat_id, telegram_user_id, audit_job_id, risk_score, question,
                options, correct_option, restore_permissions, message_id,
                ephemeral_message_id)
           values ($1, $2, $3, 1, 90, '1 + 1 = ?', '["2", "3", "4", "5"]', 0,
                   '{"can_send_messages": true}', 71, 9071)"#,
    )
    .bind(passed_id)
    .bind(chat_id)
    .bind(user_id + 1)
    .execute(pool)
    .await
    .expect("captcha success fixture must be created");
    assert!(
        mark_solving(pool, passed_id)
            .await
            .expect("valid answer must start the solve transition")
    );
    set_passed(pool, passed_id)
        .await
        .expect("restored permissions must finalize the challenge");
    let passed_status: String =
        query_scalar("select status from telegram_risk_captcha_challenges where id = $1")
            .bind(passed_id)
            .fetch_one(pool)
            .await
            .expect("passed captcha state must be readable");
    assert_eq!(passed_status, "passed");
    let message_ids: (Option<i32>, Option<i32>) = query_as(
        "select message_id, ephemeral_message_id from telegram_risk_captcha_challenges where id = $1",
    )
    .bind(passed_id)
    .fetch_one(pool)
    .await
    .expect("captcha message identifiers must be queryable");
    assert_eq!(message_ids, (Some(71), Some(9071)));

    query("delete from telegram_risk_captcha_challenges where id = any($1)")
        .bind(vec![failed_id, expired_id, passed_id])
        .execute(pool)
        .await
        .expect("captcha state fixtures must be cleaned");
}

async fn assert_spam_label_events(pool: &PgPool) {
    let columns: Vec<String> = query_scalar(
        "select column_name from information_schema.columns where table_schema = 'public' and table_name = 'spam_label_events' order by ordinal_position",
    )
    .fetch_all(pool)
    .await
    .expect("spam label event table must be queryable");
    assert_eq!(
        columns,
        vec![
            "id",
            "chat_id",
            "telegram_user_id",
            "label",
            "subtype",
            "source",
            "reason",
            "evidence",
            "operator_telegram_user_id",
            "created_at",
        ]
    );

    let legacy_spam_count: i64 =
        query_scalar("select count(*) from telegram_chat_users where is_spammer")
            .fetch_one(pool)
            .await
            .expect("legacy spammer count must be queryable");
    let event_count: i64 =
        query_scalar("select count(*) from spam_label_events where label = 'spam'")
            .fetch_one(pool)
            .await
            .expect("backfilled spam label count must be queryable");
    assert!(
        event_count >= legacy_spam_count,
        "every legacy spammer must have a durable label event"
    );

    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .subsec_nanos() as i64;
    let user_id = 9_700_000_000 + suffix;
    query(
        "insert into telegram_chat_users (chat_id, telegram_user_id, is_spammer, spam_score, spam_type, spam_reason, spam_last_marked_at) values (-1001932061163, $1, true, 100, 'promo_dm_bait', 'migration fixture', now())",
    )
    .bind(user_id)
    .execute(pool)
    .await
    .expect("legacy spammer fixture must be insertable");
    sqlx::raw_sql(include_str!(
        "../migrations/20260821100000_spam_label_events.sql"
    ))
    .execute(pool)
    .await
    .expect("spam label migration must preserve an idempotent backfill");
    let backfilled: (String, String, String) = query_as(
        "select label, subtype, source from spam_label_events where chat_id = -1001932061163 and telegram_user_id = $1 order by id desc limit 1",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("legacy fixture must receive a durable label event");
    assert_eq!(
        backfilled,
        (
            "spam".to_string(),
            "promo_dm_bait".to_string(),
            "legacy_backfill".to_string()
        )
    );
    query("delete from spam_label_events where chat_id = -1001932061163 and telegram_user_id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .expect("spam label fixture events must be removable");
    query(
        "delete from telegram_chat_users where chat_id = -1001932061163 and telegram_user_id = $1",
    )
    .bind(user_id)
    .execute(pool)
    .await
    .expect("spam label fixture user must be removable");
}

async fn assert_review_decisions_write_spam_label_events(pool: &PgPool) {
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .subsec_nanos() as i64;
    let spam_user_id = 9_800_000_000 + suffix;
    let normal_user_id = spam_user_id + 1;
    let owner_id = 5_939_287_960_i64;
    for user_id in [spam_user_id, normal_user_id] {
        query("insert into telegram_chat_users (chat_id, telegram_user_id) values (-1001932061163, $1)")
            .bind(user_id)
            .execute(pool)
            .await
            .expect("review decision fixture user must be insertable");
    }
    let spam_request_id: i64 = query_scalar(
        "insert into spam_review_requests (chat_id, telegram_user_id, risk_score, risk_signals) values (-1001932061163, $1, 90, $2::jsonb) returning id",
    )
    .bind(spam_user_id)
    .bind(serde_json::json!([{"label": "personal_channel_adult_links"}]))
    .fetch_one(pool)
    .await
    .expect("spam review fixture must be insertable");
    let normal_request_id: i64 = query_scalar(
        "insert into spam_review_requests (chat_id, telegram_user_id, risk_score, risk_signals) values (-1001932061163, $1, 80, '[]'::jsonb) returning id",
    )
    .bind(normal_user_id)
    .fetch_one(pool)
    .await
    .expect("normal review fixture must be insertable");

    assert_eq!(
        apply_callback(pool, spam_request_id, "spam", owner_id, false)
            .await
            .expect("spam review decision must succeed"),
        Some("Помечено как спамер.")
    );
    assert_eq!(
        apply_callback(pool, normal_request_id, "normal", owner_id, false)
            .await
            .expect("normal review decision must succeed"),
        Some("Помечено как не спамер.")
    );

    let spam_event: (String, String, String, i64) = query_as(
        "select label, subtype, source, operator_telegram_user_id from spam_label_events where chat_id = -1001932061163 and telegram_user_id = $1 order by id desc limit 1",
    )
    .bind(spam_user_id)
    .fetch_one(pool)
    .await
    .expect("spam review must write a durable label event");
    assert_eq!(
        spam_event,
        (
            "spam".to_string(),
            "adult_personal_channel_promo".to_string(),
            "owner_review".to_string(),
            owner_id
        )
    );
    let normal_event: (String, String, String, i64) = query_as(
        "select label, subtype, source, operator_telegram_user_id from spam_label_events where chat_id = -1001932061163 and telegram_user_id = $1 order by id desc limit 1",
    )
    .bind(normal_user_id)
    .fetch_one(pool)
    .await
    .expect("normal review must write a durable label event");
    assert_eq!(
        normal_event,
        (
            "not_spam".to_string(),
            "confirmed_normal".to_string(),
            "owner_review".to_string(),
            owner_id
        )
    );

    query("delete from spam_label_events where chat_id = -1001932061163 and telegram_user_id in ($1, $2)")
        .bind(spam_user_id)
        .bind(normal_user_id)
        .execute(pool)
        .await
        .expect("review decision fixture events must be removable");
    query("delete from spam_review_requests where chat_id = -1001932061163 and telegram_user_id in ($1, $2)")
        .bind(spam_user_id)
        .bind(normal_user_id)
        .execute(pool)
        .await
        .expect("review decision fixtures must be removable");
    query("delete from telegram_chat_users where chat_id = -1001932061163 and telegram_user_id in ($1, $2)")
        .bind(spam_user_id)
        .bind(normal_user_id)
        .execute(pool)
        .await
        .expect("review decision fixture users must be removable");
}

async fn assert_sent_comment_requires_sent_at(pool: &PgPool) {
    let error = query(
        r#"
        insert into post_comment_jobs
            (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id,
             cleaned_post_text, status)
        values
            (-1001932061163, 990001, -1001575496091, 990001, 'invalid sent comment', 'sent')
        "#,
    )
    .execute(pool)
    .await
    .expect_err("sent comment without sent_at must violate the database constraint");

    assert!(
        error.as_database_error().is_some_and(|database_error| {
            database_error.constraint() == Some("post_comment_jobs_sent_requires_sent_at")
        }),
        "sent comment must fail the sent_at constraint: {error}"
    );
}

async fn assert_public_mcp_scope(pool: &PgPool) {
    query(
        r#"
        insert into telegram_messages
            (chat_id, message_id, source_channel_id, source_message_id, is_automatic_forward, text)
        values
            (-1001932061163, 100, -1001575496091, 100, true, 'discussion message'),
            (123456789, 100, -1001575496091, 100, true, 'private forward')
        "#,
    )
    .execute(pool)
    .await
    .expect("test messages must be inserted");

    let public_messages: Vec<String> = query_scalar(
        r#"
        select text
        from mcp_public.telegram_messages
        where source_channel_id = -1001575496091 and source_message_id = 100
        order by chat_id
        "#,
    )
    .fetch_all(pool)
    .await
    .expect("public MCP view query must succeed");

    assert_eq!(public_messages, vec!["discussion message"]);
}

async fn assert_mcp_instance_scope_isolation(pool: &PgPool) {
    use tg_ai_bot_teloxide::features::chat_read_api::types::{
        ChatReadScope, MCP_INSTANCE_SCOPE_LOCK_KEY,
    };

    let old_scope = query(
        "select instance_id, discussion_chat_id, source_channel_id from mcp_private.instance_scope where scope_key = true",
    )
    .fetch_one(pool)
    .await
    .expect("the additive MCP scope migration must provision a singleton row");
    let old_instance: String = old_scope.get("instance_id");
    let old_chat: i64 = old_scope.get("discussion_chat_id");
    let old_source: Option<i64> = old_scope.get("source_channel_id");

    assert_mcp_readonly_role_permissions(pool, &old_instance, old_chat, old_source).await;

    tg_ai_bot_teloxide::features::chat_read_api::catalog::validate_public_view_scope(
        pool,
        "avatar_image_analyses",
    )
    .await
    .expect("the reviewed inherited scope edge must validate through PostgreSQL dependencies");
    query("create view mcp_public.mcp_scope_unscoped_fixture as select 1::bigint as id")
        .execute(pool)
        .await
        .expect("scope validator fixture must be created");
    assert!(
        tg_ai_bot_teloxide::features::chat_read_api::catalog::validate_public_view_scope(
            pool,
            "mcp_scope_unscoped_fixture",
        )
        .await
        .is_err(),
        "an unscoped view must not pass startup validation"
    );
    query("drop view mcp_public.mcp_scope_unscoped_fixture")
        .execute(pool)
        .await
        .expect("scope validator fixture must be removed");

    let mut running_mcp = pool
        .acquire()
        .await
        .expect("synthetic running MCP lease connection must be available");
    query("select pg_advisory_lock_shared($1)")
        .bind(MCP_INSTANCE_SCOPE_LOCK_KEY)
        .execute(&mut *running_mcp)
        .await
        .expect("running MCP must acquire a shared scope lease");
    let provision_lock_available: bool = query_scalar("select pg_try_advisory_lock($1)")
        .bind(MCP_INSTANCE_SCOPE_LOCK_KEY)
        .fetch_one(pool)
        .await
        .expect("provisioning lock check must run");
    assert!(
        !provision_lock_available,
        "scope provisioning must fail while an MCP server is live"
    );
    query("select pg_advisory_unlock_shared($1)")
        .bind(MCP_INSTANCE_SCOPE_LOCK_KEY)
        .execute(&mut *running_mcp)
        .await
        .expect("test MCP lease must be released");
    drop(running_mcp);
    let unguarded_update =
        query("update mcp_private.instance_scope set instance_id = $1 where scope_key = true")
            .bind(&old_instance)
            .execute(pool)
            .await;
    assert!(
        unguarded_update.is_err(),
        "scope mutation without the provisioner lock must be rejected by PostgreSQL"
    );
    let mut provisioner = pool
        .acquire()
        .await
        .expect("scope provisioner connection must be available");
    query("select pg_advisory_lock($1)")
        .bind(MCP_INSTANCE_SCOPE_LOCK_KEY)
        .execute(&mut *provisioner)
        .await
        .expect("test provisioner must acquire exclusive scope lock");

    let suffix = Uuid::new_v4().simple().to_string();
    let unique = i64::from_str_radix(&suffix[..12], 16).unwrap();
    let chat_a = -800_000_000_000_000_000_i64 - unique;
    let chat_b = chat_a - 1;
    let source_a = chat_a - 2;
    let user_a = 8_000_000_000_000_000_i64 + unique * 2;
    let user_b = user_a + 1;
    let marker_a = format!("scope-a-{suffix}");
    let marker_b = format!("scope-b-{suffix}");

    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, $2), ($3, $4)")
        .bind(user_a)
        .bind(&marker_a)
        .bind(user_b)
        .bind(&marker_b)
        .execute(pool)
        .await
        .expect("synthetic instance profiles must be inserted");
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, 880001, $2, $3), ($4, 880002, $5, $6)")
        .bind(chat_a)
        .bind(user_a)
        .bind(&marker_a)
        .bind(chat_b)
        .bind(user_b)
        .bind(&marker_b)
        .execute(pool)
        .await
        .expect("synthetic instance messages must be inserted");
    query("insert into telegram_chat_notes (chat_id, note, created_by_user_id) values ($1, $2, 1), ($3, $4, 1)")
        .bind(chat_a)
        .bind(format!("chat-note-{suffix}-a"))
        .bind(chat_b)
        .bind(format!("chat-note-{suffix}-b"))
        .execute(pool)
        .await
        .expect("synthetic chat notes must be inserted");
    query("insert into telegram_user_notes (chat_id, telegram_user_id, note, created_by_user_id) values ($1, $2, $3, 1), ($4, $5, $6, 1)")
        .bind(chat_a)
        .bind(user_a)
        .bind(format!("user-note-{suffix}-a"))
        .bind(chat_b)
        .bind(user_b)
        .bind(format!("user-note-{suffix}-b"))
        .execute(pool)
        .await
        .expect("synthetic user notes must be inserted");

    let scope_a = ChatReadScope::new("synthetic-a", chat_a, Some(source_a)).unwrap();
    let scope_b = ChatReadScope::new("synthetic-b", chat_b, None).unwrap();
    for (scope, own_marker, foreign_marker, own_user, foreign_user) in [
        (
            &scope_a,
            marker_a.as_str(),
            marker_b.as_str(),
            user_a,
            user_b,
        ),
        (
            &scope_b,
            marker_b.as_str(),
            marker_a.as_str(),
            user_b,
            user_a,
        ),
    ] {
        query("update mcp_private.instance_scope set instance_id = $1, discussion_chat_id = $2, source_channel_id = $3 where scope_key = true")
            .bind(scope.instance_id())
            .bind(scope.discussion_chat_id())
            .bind(scope.source_channel_id())
            .execute(&mut *provisioner)
            .await
            .expect("test owner must switch the synthetic instance scope");

        let configured_scope_matches: bool =
            query_scalar("select mcp_private.matches_instance_scope($1, $2, $3)")
                .bind(scope.instance_id())
                .bind(scope.discussion_chat_id())
                .bind(scope.source_channel_id())
                .fetch_one(pool)
                .await
                .expect("read-only scope validator must be executable");
        assert!(configured_scope_matches);
        mcp_text_pages::assert_text_pages(
            pool,
            scope,
            if scope == &scope_a { chat_b } else { chat_a },
            own_user,
        )
        .await;
        let forged_scope_matches: bool =
            query_scalar("select mcp_private.matches_instance_scope('forged', $1, null)")
                .bind(scope.discussion_chat_id() - 1)
                .fetch_one(pool)
                .await
                .expect("forged scope validation must return a boolean");
        assert!(!forged_scope_matches);

        let messages: Vec<String> = query_scalar(
            "select text from mcp_public.telegram_messages where text in ($1, $2) order by text",
        )
        .bind(&marker_a)
        .bind(&marker_b)
        .fetch_all(pool)
        .await
        .expect("messages must be readable through the scoped view");
        assert_eq!(messages, vec![own_marker.to_owned()]);

        let profiles: Vec<i64> = query_scalar("select telegram_user_id from mcp_public.telegram_user_profiles where telegram_user_id in ($1, $2) order by telegram_user_id")
            .bind(own_user.min(foreign_user))
            .bind(own_user.max(foreign_user))
            .fetch_all(pool)
            .await
            .expect("profiles must be readable through the scoped view");
        assert_eq!(profiles, vec![own_user]);

        let chat_notes: Vec<String> =
            query_scalar("select note from mcp_public.telegram_chat_notes where note like $1")
                .bind(format!("chat-note-{suffix}-%"))
                .fetch_all(pool)
                .await
                .expect("chat notes must be readable through the scoped view");
        assert_eq!(
            chat_notes,
            vec![format!(
                "chat-note-{suffix}-{}",
                if own_marker == marker_a { "a" } else { "b" }
            )]
        );

        let user_notes: Vec<String> =
            query_scalar("select note from mcp_public.telegram_user_notes where note like $1")
                .bind(format!("user-note-{suffix}-%"))
                .fetch_all(pool)
                .await
                .expect("user notes must be readable through the scoped view");
        assert_eq!(user_notes.len(), 1);
        assert!(user_notes[0].contains(if own_marker == marker_a { "-a" } else { "-b" }));
        assert!(!messages.iter().any(|message| message == foreign_marker));
    }

    query("update mcp_private.instance_scope set instance_id = $1, discussion_chat_id = $2, source_channel_id = $3 where scope_key = true")
        .bind(old_instance)
        .bind(old_chat)
        .bind(old_source)
        .execute(&mut *provisioner)
        .await
        .expect("the production-compatible NedoNews test scope must be restored");
    query("delete from telegram_messages where chat_id = any($1)")
        .bind(vec![chat_a, chat_b])
        .execute(pool)
        .await
        .expect("synthetic messages must be removed");
    query("delete from telegram_chat_notes where note like $1")
        .bind(format!("chat-note-{suffix}-%"))
        .execute(pool)
        .await
        .expect("synthetic chat notes must be removed");
    query("delete from telegram_user_notes where note like $1")
        .bind(format!("user-note-{suffix}-%"))
        .execute(pool)
        .await
        .expect("synthetic user notes must be removed");
    query("delete from telegram_user_profiles where telegram_user_id = any($1)")
        .bind(vec![user_a, user_b])
        .execute(pool)
        .await
        .expect("synthetic profiles must be removed");
    query("select pg_advisory_unlock($1)")
        .bind(MCP_INSTANCE_SCOPE_LOCK_KEY)
        .execute(&mut *provisioner)
        .await
        .expect("test provisioner lock must be released");
}

async fn assert_mcp_readonly_role_permissions(
    pool: &PgPool,
    instance_id: &str,
    discussion_chat_id: i64,
    source_channel_id: Option<i64>,
) {
    let role_exists: bool =
        query_scalar("select exists (select 1 from pg_roles where rolname = 'nedobot_mcp_ro')")
            .fetch_one(pool)
            .await
            .expect("MCP read-only role lookup must succeed");
    assert!(
        role_exists,
        "test setup must create nedobot_mcp_ro before migrations"
    );

    let mut connection = pool
        .acquire()
        .await
        .expect("MCP ACL test connection must be available");
    query("set role nedobot_mcp_ro")
        .execute(&mut *connection)
        .await
        .expect("test database owner must be allowed to assume MCP read-only role");
    query_scalar::<_, i64>("select count(*) from mcp_public.telegram_messages")
        .fetch_one(&mut *connection)
        .await
        .expect("read-only MCP role must SELECT reviewed public views");
    let scope_match: bool = query_scalar("select mcp_private.matches_instance_scope($1, $2, $3)")
        .bind(instance_id)
        .bind(discussion_chat_id)
        .bind(source_channel_id)
        .fetch_one(&mut *connection)
        .await
        .expect("read-only MCP role must execute the scope-check function");
    assert!(
        scope_match,
        "scope-check function must match configured scope"
    );
    let media_lookup_granted: bool = query_scalar(
        "select has_function_privilege('nedobot_mcp_ro', 'mcp_private.telegram_media_for_message(bigint,integer)', 'EXECUTE')",
    )
    .fetch_one(&mut *connection)
    .await
    .expect("media lookup function privilege check must succeed");
    assert!(
        media_lookup_granted,
        "read-only MCP role must execute the scoped media lookup function"
    );
    let _: i64 =
        query_scalar("select count(*) from mcp_private.telegram_media_for_message($1, -1)")
            .bind(discussion_chat_id)
            .fetch_one(&mut *connection)
            .await
            .expect("read-only MCP role must resolve media through the private view");

    let base_table_read = query_scalar::<_, i64>("select count(*) from public.telegram_messages")
        .fetch_one(&mut *connection)
        .await;
    assert!(
        base_table_read.is_err(),
        "read-only MCP role must not read base tables"
    );
    let scope_table_read =
        query_scalar::<_, i64>("select count(*) from mcp_private.instance_scope")
            .fetch_one(&mut *connection)
            .await;
    assert!(
        scope_table_read.is_err(),
        "read-only MCP role must not read the scope table"
    );
    let conversation_memory_read =
        query_scalar::<_, i64>("select count(*) from public.ask_conversation_memory")
            .fetch_one(&mut *connection)
            .await;
    assert!(
        conversation_memory_read.is_err(),
        "read-only MCP role must not read private conversational memory"
    );
    let conversation_epoch_read =
        query_scalar::<_, i64>("select count(*) from public.ask_conversation_memory_epochs")
            .fetch_one(&mut *connection)
            .await;
    assert!(
        conversation_epoch_read.is_err(),
        "read-only MCP role must not read private conversation forget epochs"
    );
    let gateway_idempotency_read =
        query_scalar::<_, i64>("select count(*) from public.ask_gateway_invocations")
            .fetch_one(&mut *connection)
            .await;
    assert!(
        gateway_idempotency_read.is_err(),
        "read-only MCP role must not read private gateway idempotency records"
    );
    let base_table_write = query("delete from public.telegram_messages where false")
        .execute(&mut *connection)
        .await;
    assert!(
        base_table_write.is_err(),
        "read-only MCP role must not write base tables"
    );
    query("reset role")
        .execute(&mut *connection)
        .await
        .expect("MCP ACL test connection must return to owner role");
}

async fn assert_chat_search_quality_path(pool: &PgPool) {
    let extension: Option<String> =
        query_scalar("select extname from pg_extension where extname = 'pg_trgm'")
            .fetch_optional(pool)
            .await
            .expect("pg_trgm extension lookup must succeed");
    assert_eq!(extension.as_deref(), Some("pg_trgm"));

    let index_exists: bool = query_scalar(
        "select exists (select 1 from pg_indexes where schemaname = 'public' and indexname = 'telegram_messages_ask_trgm_idx')",
    )
    .fetch_one(pool)
    .await
    .expect("chat search index lookup must succeed");
    assert!(index_exists, "hybrid chat search index must be installed");

    let suffix = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .as_millis()
        % 1_000_000) as i32;
    let message_id = 9_600_000 + suffix;
    let user_id = 9_600_000 + i64::from(suffix);
    query(
        r#"
        insert into telegram_messages
            (chat_id, message_id, user_id, is_automatic_forward, is_forwarded, text)
        values
            ($1, $2, $3, false, false, 'hybrid quality marker alpha'),
            ($1, $2 + 1, $3 + 1, false, true, 'hybrid quality marker alpha forwarded'),
            ($1, $2 + 2, null, true, true, 'hybrid quality marker alpha nedobot quality anonymous forwarded marker'),
            ($1, $2 + 3, null, false, false, 'hybrid quality marker alpha anonymous normal')
        "#,
    )
    .bind(-1001932061163_i64)
    .bind(message_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("chat search fixtures must be inserted");
    query(
        r#"
        update telegram_messages
        set raw_json = jsonb_build_object(
            'forward_origin', jsonb_build_object(
                'sender_user', jsonb_build_object('username', 'forwarded_user')
            )
        )
        where chat_id = $1 and message_id = $2 + 1
        "#,
    )
    .bind(-1001932061163_i64)
    .bind(message_id)
    .execute(pool)
    .await
    .expect("manual forward metadata fixture must be updated");
    query(
        r#"
        insert into telegram_messages
            (chat_id, message_id, user_id, is_automatic_forward, text, has_photo, has_document)
        values
            ($1, $2 + 4, $3 + 4, false, 'exact media marker', true, false),
            ($1, $2 + 5, $3 + 5, false, 'exact media marker', false, true)
        "#,
    )
    .bind(-1001932061163_i64)
    .bind(message_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("exact media fixtures must be inserted");
    query(
        r#"
        insert into telegram_messages
            (chat_id, message_id, user_id, is_automatic_forward, reply_to_message_id, text)
        values
            ($1, $2 + 6, $3 + 6, false, $2, 'exact scope marker replied'),
            ($1, $2 + 7, null, true, $2 + 6, 'exact scope marker forwarded reply')
        "#,
    )
    .bind(-1001932061163_i64)
    .bind(message_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("exact message scope fixtures must be inserted");

    let request = MessageSearchRequest {
        query: "hybrid quality marker alpha".into(),
        user_id: None,
        date_from: None,
        date_to: None,
        reply_to_message_id: None,
        is_automatic_forward: None,
        is_forwarded: None,
        has_reply: None,
        has_links: None,
        has_media: None,
        has_photo: None,
        has_video: None,
        has_document: None,
        has_audio: None,
        has_voice: None,
        has_sticker: None,
        has_animation: None,
        has_video_note: None,
        has_live_photo: None,
        match_mode: MessageMatch::Hybrid,
        sort: MessageSort::Relevance,
        limit: 10,
        offset: 0,
        include_forwards: false,
    };
    let page = chat_read_service::search_messages(pool, -1001932061163, &request)
        .await
        .expect("hybrid search must execute through the production read service");
    assert_eq!(page.total_count, 1);
    assert!(!page.has_more);
    assert!(!page.scan_limit_reached);
    assert_eq!(page.messages[0].message_id, message_id);

    let exact_scope_page = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: "exact scope marker".into(),
            is_automatic_forward: Some(true),
            has_reply: Some(true),
            include_forwards: true,
            ..request.clone()
        },
    )
    .await
    .expect("exact message scope search must execute through the production read service");
    assert_eq!(exact_scope_page.total_count, 1);
    assert_eq!(exact_scope_page.messages[0].message_id, message_id + 7);

    let exact_non_forward_reply_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: "exact scope marker".into(),
            is_automatic_forward: Some(false),
            has_reply: Some(true),
            include_forwards: true,
            ..request.clone()
        },
    )
    .await
    .expect("exact non-forward count must execute through the production read service");
    assert_eq!(exact_non_forward_reply_count, 1);

    let exact_forward_reply_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: "exact scope marker".into(),
            is_automatic_forward: Some(true),
            has_reply: Some(true),
            include_forwards: true,
            ..request.clone()
        },
    )
    .await
    .expect("exact forward count must execute through the production read service");
    assert_eq!(exact_forward_reply_count, 1);

    let top_level_scope_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: "exact scope marker".into(),
            has_reply: Some(false),
            include_forwards: true,
            ..request.clone()
        },
    )
    .await
    .expect("exact top-level count must execute through the production read service");
    assert_eq!(top_level_scope_count, 0);

    let excluded_forward_scope_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: "exact scope marker".into(),
            is_automatic_forward: Some(true),
            has_reply: Some(true),
            include_forwards: false,
            ..request.clone()
        },
    )
    .await
    .expect("include_forwards must remain an exclusion boundary");
    assert_eq!(excluded_forward_scope_count, 0);

    let photo_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: "exact media marker".into(),
            has_photo: Some(true),
            ..request.clone()
        },
    )
    .await
    .expect("exact photo count must execute through the production read service");
    assert_eq!(photo_count, 1);
    let document_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: "exact media marker".into(),
            has_document: Some(true),
            ..request.clone()
        },
    )
    .await
    .expect("exact document count must execute through the production read service");
    assert_eq!(document_count, 1);
    let any_media_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: "exact media marker".into(),
            has_media: Some(true),
            ..request.clone()
        },
    )
    .await
    .expect("generic media count must execute through the production read service");
    assert_eq!(any_media_count, 2);

    // Exhaustively compare the production query path with an in-memory oracle
    // over every tri-state combination of visibility, reply, and media filters.
    // These rows exist only in the disposable integration database.
    let oracle_marker = format!("mcp differential oracle {suffix}");
    let oracle_base_id = 9_800_000 + suffix;
    let oracle_user_base = 19_800_000 + i64::from(suffix);
    let mut oracle_rows = Vec::with_capacity(32);
    for bits in 0_u8..32 {
        let is_automatic_forward = bits & 1 != 0;
        let is_forwarded = bits & 2 != 0;
        let has_reply = bits & 4 != 0;
        let has_photo = bits & 8 != 0;
        let has_video_note = bits & 16 != 0;
        let message_id = oracle_base_id + i32::from(bits);
        let reply_to_message_id = has_reply.then_some(message_id - 1);
        query(
            r#"
            insert into telegram_messages
                (chat_id, message_id, user_id, is_automatic_forward, is_forwarded,
                 reply_to_message_id, has_photo, raw_json, text)
            values (
                $1, $2, $3, $4, $5, $6, $7,
                case when $8 then jsonb_build_object('video_note', '{}'::jsonb) else '{}'::jsonb end,
                $9
            )
            "#,
        )
        .bind(-1001932061163_i64)
        .bind(message_id)
        .bind(oracle_user_base + i64::from(bits))
        .bind(is_automatic_forward)
        .bind(is_forwarded)
        .bind(reply_to_message_id)
        .bind(has_photo)
        .bind(has_video_note)
        .bind(&oracle_marker)
        .execute(pool)
        .await
        .expect("differential MCP fixture must be inserted into the disposable database");
        oracle_rows.push((
            message_id,
            is_automatic_forward,
            is_forwarded,
            has_reply,
            has_photo || has_video_note,
            has_photo,
            has_video_note,
        ));
    }

    let tri_state = |digit: usize| match digit {
        0 => None,
        1 => Some(false),
        _ => Some(true),
    };
    for combination in 0..3_usize.pow(6) {
        let mut digits = combination;
        let mut next_filter = || {
            let value = tri_state(digits % 3);
            digits /= 3;
            value
        };
        let is_automatic_forward = next_filter();
        let is_forwarded = next_filter();
        let has_reply = next_filter();
        let has_media = next_filter();
        let has_photo = next_filter();
        let has_video_note = next_filter();
        for include_forwards in [false, true] {
            let request = MessageSearchRequest {
                query: oracle_marker.clone(),
                user_id: None,
                date_from: None,
                date_to: None,
                reply_to_message_id: None,
                is_automatic_forward,
                is_forwarded,
                has_reply,
                has_links: None,
                has_media,
                has_photo,
                has_video: None,
                has_document: None,
                has_audio: None,
                has_voice: None,
                has_sticker: None,
                has_animation: None,
                has_video_note,
                has_live_photo: None,
                match_mode: MessageMatch::Literal,
                sort: MessageSort::Oldest,
                limit: 100,
                offset: 0,
                include_forwards,
            };
            let expected = oracle_rows
                .iter()
                .filter(|(_, automatic, forwarded, ..)| {
                    include_forwards || (!automatic && !forwarded)
                })
                .filter(|(_, automatic, _, _, _, _, _)| {
                    is_automatic_forward.is_none_or(|value| *automatic == value)
                })
                .filter(|(_, _, forwarded, _, _, _, _)| {
                    is_forwarded.is_none_or(|value| *forwarded == value)
                })
                .filter(|(_, _, _, replied, _, _, _)| {
                    has_reply.is_none_or(|value| *replied == value)
                })
                .filter(|(_, _, _, _, media, _, _)| has_media.is_none_or(|value| *media == value))
                .filter(|(_, _, _, _, _, photo, _)| has_photo.is_none_or(|value| *photo == value))
                .filter(|(_, _, _, _, _, _, video_note)| {
                    has_video_note.is_none_or(|value| *video_note == value)
                })
                .map(|(message_id, ..)| *message_id)
                .collect::<std::collections::BTreeSet<_>>();
            let page = chat_read_service::search_messages(pool, -1001932061163, &request)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "generated MCP search case {combination}, include_forwards={include_forwards} failed: {error}"
                    )
                });
            let actual = page
                .messages
                .iter()
                .map(|message| message.message_id)
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(
                actual, expected,
                "search result diverged from independent oracle for generated MCP case {combination}, include_forwards={include_forwards}"
            );
            assert_eq!(
                page.total_count,
                expected.len() as i64,
                "search count diverged from independent oracle for generated MCP case {combination}, include_forwards={include_forwards}"
            );
            if combination % 17 == 0 {
                let count = chat_read_service::count_messages(
                    pool,
                    -1001932061163,
                    &request,
                )
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "generated MCP count case {combination}, include_forwards={include_forwards} failed: {error}"
                    )
                });
                assert_eq!(
                    count,
                    expected.len() as i64,
                    "chat.count_messages diverged from independent oracle for generated MCP case {combination}, include_forwards={include_forwards}"
                );
            }
        }
    }

    // Keep Unicode literal-search semantics separate from the SQL predicate:
    // Rust's case-folded substring oracle is evaluated over the fixture values.
    let unicode_cases = [
        ("accent_casefold", "CAFÉ", "café"),
        ("nfd_exact", "cafe\u{301}", "cafe\u{301}"),
        ("nfd_vs_nfc", "cafe\u{301}", "café"),
        ("zwj_emoji", "👩‍💻", "👩‍💻"),
        ("zero_width", "alpha\u{200b}omega", "\u{200b}"),
        ("bidi_control", "left\u{202e}right", "\u{202e}"),
        ("variation_selector", "❤️", "❤️"),
        ("non_bmp", "𝄞", "𝄞"),
    ];
    let mut unicode_rows = Vec::with_capacity(unicode_cases.len());
    for (index, (label, stored_fragment, query_fragment)) in unicode_cases.into_iter().enumerate() {
        let message_id = oracle_base_id + 1_000 + index as i32;
        let marker = format!("mcp-unicode-{suffix}-{label}");
        let text = format!("{marker} {stored_fragment}");
        query(
            "insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)",
        )
        .bind(-1001932061163_i64)
        .bind(message_id)
        .bind(oracle_user_base + 1_000 + index as i64)
        .bind(&text)
        .execute(pool)
        .await
        .expect("Unicode differential fixture must be inserted into the disposable database");
        unicode_rows.push((message_id, text, format!("{marker} {query_fragment}")));
    }
    for (message_id, _text, search_query) in &unicode_rows {
        let expected = unicode_rows
            .iter()
            .filter(|(_, body, _)| body.to_lowercase().contains(&search_query.to_lowercase()))
            .map(|(message_id, _, _)| *message_id)
            .collect::<std::collections::BTreeSet<_>>();
        let request = MessageSearchRequest {
            query: search_query.clone(),
            match_mode: MessageMatch::Literal,
            sort: MessageSort::Oldest,
            include_forwards: false,
            limit: 20,
            ..request.clone()
        };
        let page = chat_read_service::search_messages(pool, -1001932061163, &request)
            .await
            .unwrap_or_else(|error| {
                panic!("Unicode literal search for {message_id} failed: {error}")
            });
        let actual = page
            .messages
            .iter()
            .map(|message| message.message_id)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            actual, expected,
            "Unicode literal search must match the independent case-folded substring oracle for fixture message {message_id}"
        );
        assert_eq!(page.total_count, expected.len() as i64);
        let count = chat_read_service::count_messages(pool, -1001932061163, &request)
            .await
            .unwrap_or_else(|error| {
                panic!("Unicode literal count for {message_id} failed: {error}")
            });
        assert_eq!(count, expected.len() as i64);
    }

    // Telegram entities annotate the original text; they must not replace it
    // with markup or make private text-link/user payloads searchable.
    let entity_cases = [
        (
            "custom_emoji",
            format!("mcp-entity-{suffix} 🚀 launch now"),
            "🚀",
            serde_json::json!({"type": "custom_emoji", "custom_emoji_id": "987654321"}),
        ),
        (
            "text_link",
            format!("mcp-entity-{suffix} docs open today"),
            "docs",
            serde_json::json!({"type": "text_link", "url": "https://private.invalid/hidden-target"}),
        ),
        (
            "text_mention",
            format!("mcp-entity-{suffix} Alice joined"),
            "Alice",
            serde_json::json!({"type": "text_mention", "user": {"id": oracle_user_base + 2_000, "is_bot": false, "first_name": "Alice"}}),
        ),
        (
            "bold",
            format!("mcp-entity-{suffix} visibleword remains"),
            "visibleword",
            serde_json::json!({"type": "bold"}),
        ),
    ];
    let mut entity_rows = Vec::with_capacity(entity_cases.len());
    for (index, (label, text, target, mut entity)) in entity_cases.into_iter().enumerate() {
        let start = text
            .find(target)
            .expect("entity target must occur in its source text");
        let entity_object = entity
            .as_object_mut()
            .expect("generated entity metadata must be an object");
        entity_object.insert(
            "offset".into(),
            serde_json::json!(text[..start].encode_utf16().count()),
        );
        entity_object.insert(
            "length".into(),
            serde_json::json!(target.encode_utf16().count()),
        );
        let message_id = oracle_base_id + 2_000 + index as i32;
        query(
            "insert into telegram_messages (chat_id, message_id, user_id, text, raw_json) values ($1, $2, $3, $4, $5)",
        )
        .bind(-1001932061163_i64)
        .bind(message_id)
        .bind(oracle_user_base + 2_000 + index as i64)
        .bind(&text)
        .bind(serde_json::json!({"entities": [entity]}))
        .execute(pool)
        .await
        .expect("entity search fixture must be inserted");
        entity_rows.push((label, message_id, text, target.to_owned()));
    }

    for (label, message_id, text, target) in &entity_rows {
        let query_text = format!("mcp-entity-{suffix} {target}");
        let expected = entity_rows
            .iter()
            .filter(|(_, _, body, _)| body.to_lowercase().contains(&query_text.to_lowercase()))
            .map(|(_, id, _, _)| *id)
            .collect::<std::collections::BTreeSet<_>>();
        let entity_request = MessageSearchRequest {
            query: query_text.clone(),
            match_mode: MessageMatch::Literal,
            sort: MessageSort::Oldest,
            include_forwards: false,
            limit: 20,
            ..request.clone()
        };
        let page = chat_read_service::search_messages(pool, -1001932061163, &entity_request)
            .await
            .unwrap_or_else(|error| panic!("{label} entity search failed: {error}"));
        let actual = page
            .messages
            .iter()
            .map(|message| message.message_id)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            actual, expected,
            "{label} search must match the source-text oracle"
        );
        assert_eq!(page.total_count, expected.len() as i64);
        assert_eq!(
            page.messages
                .iter()
                .find(|message| message.message_id == *message_id)
                .map(|message| message.text.as_str()),
            Some(text.as_str()),
            "{label} must remain plain source text in chat results"
        );
    }

    let whole_word_request = MessageSearchRequest {
        query: "visibleword".into(),
        match_mode: MessageMatch::WholeWord,
        sort: MessageSort::Oldest,
        include_forwards: false,
        limit: 20,
        ..request.clone()
    };
    let whole_word_page =
        chat_read_service::search_messages(pool, -1001932061163, &whole_word_request)
            .await
            .expect("whole-word search across a bold entity must execute");
    assert_eq!(
        whole_word_page
            .messages
            .iter()
            .map(|message| message.message_id)
            .collect::<std::collections::BTreeSet<_>>(),
        [entity_rows[3].1].into_iter().collect()
    );

    let private_link_query = format!("mcp-entity-{suffix} https://private.invalid/hidden-target");
    let private_link_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: private_link_query,
            match_mode: MessageMatch::Literal,
            ..request.clone()
        },
    )
    .await
    .expect("private text-link target search must execute");
    assert_eq!(
        private_link_count, 0,
        "text-link target URL is not message text"
    );

    let projected_link_entities: serde_json::Value = query_scalar(
        "select telegram_text_entities from mcp_public.telegram_messages where chat_id = $1 and message_id = $2",
    )
    .bind(-1001932061163_i64)
    .bind(entity_rows[1].1)
    .fetch_one(pool)
    .await
    .expect("public text-link entity projection must be queryable");
    let link_text = &entity_rows[1].2;
    let docs_start = link_text
        .find("docs")
        .expect("text_link target must occur in its source text");
    assert_eq!(projected_link_entities[0]["type"], "text_link");
    assert_eq!(
        projected_link_entities[0]["offset"].as_u64(),
        Some(link_text[..docs_start].encode_utf16().count() as u64)
    );
    assert_eq!(projected_link_entities[0]["length"].as_u64(), Some(4));
    assert!(
        projected_link_entities[0].get("url").is_none(),
        "private text-link target must not be in the public entity projection"
    );

    let edited_message_id = oracle_base_id + 3_000;
    let edited_user_id = oracle_user_base + 3_000;
    let before_edit = format!("mcp-live-edit-{suffix} before");
    let after_edit = format!("mcp-live-edit-{suffix} after");
    query(
        "insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, $4)",
    )
    .bind(-1001932061163_i64)
    .bind(edited_message_id)
    .bind(edited_user_id)
    .bind(&before_edit)
    .execute(pool)
    .await
    .expect("message edit fixture must be inserted");
    let before_edit_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: before_edit.clone(),
            match_mode: MessageMatch::Literal,
            ..request.clone()
        },
    )
    .await
    .expect("pre-edit search must execute");
    assert_eq!(before_edit_count, 1);
    query("update telegram_messages set text = $3 where chat_id = $1 and message_id = $2")
        .bind(-1001932061163_i64)
        .bind(edited_message_id)
        .bind(&after_edit)
        .execute(pool)
        .await
        .expect("message edit must be applied between reads");
    let after_edit_page = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: after_edit.clone(),
            match_mode: MessageMatch::Literal,
            ..request.clone()
        },
    )
    .await
    .expect("post-edit search must execute");
    assert_eq!(after_edit_page.total_count, 1);
    assert_eq!(after_edit_page.messages[0].message_id, edited_message_id);
    assert_eq!(after_edit_page.messages[0].text, after_edit);

    let voice_message_id = oracle_base_id + 3_001;
    let voice_user_id = oracle_user_base + 3_001;
    let transcript = format!("mcp-live-transcription-{suffix}");
    query(
        "insert into telegram_messages (chat_id, message_id, user_id, has_voice) values ($1, $2, $3, true)",
    )
    .bind(-1001932061163_i64)
    .bind(voice_message_id)
    .bind(voice_user_id)
    .execute(pool)
    .await
    .expect("voice message fixture must be inserted");
    query(
        "insert into voice_transcription_jobs (chat_id, message_id, user_id, file_id, media_kind, status) values ($1, $2, $3, $4, 'voice', 'pending')",
    )
    .bind(-1001932061163_i64)
    .bind(voice_message_id)
    .bind(voice_user_id)
    .bind(format!("mcp-live-file-{suffix}"))
    .execute(pool)
    .await
    .expect("pending transcription fixture must be inserted");
    let pending_transcript_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: transcript.clone(),
            match_mode: MessageMatch::Literal,
            ..request.clone()
        },
    )
    .await
    .expect("pending transcription search must execute");
    assert_eq!(pending_transcript_count, 0);
    query(
        "update voice_transcription_jobs set status = 'sent', raw_transcript = $3, cleaned_text = $3 where chat_id = $1 and message_id = $2",
    )
    .bind(-1001932061163_i64)
    .bind(voice_message_id)
    .bind(&transcript)
    .execute(pool)
    .await
    .expect("sent transcription must become visible between reads");
    let sent_transcript_page = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: transcript.clone(),
            match_mode: MessageMatch::Literal,
            ..request.clone()
        },
    )
    .await
    .expect("sent transcription search must execute");
    assert_eq!(sent_transcript_page.total_count, 1);
    assert_eq!(
        sent_transcript_page.messages[0].message_id,
        voice_message_id
    );
    assert_eq!(sent_transcript_page.messages[0].text, "[медиа без текста]");
    assert_eq!(
        sent_transcript_page.messages[0].transcription.as_deref(),
        Some(transcript.as_str())
    );

    let fuzzy_page = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: "hybrid quality marker alphx".into(),
            ..request.clone()
        },
    )
    .await
    .expect("hybrid fuzzy search must execute through the production read service");
    assert_eq!(fuzzy_page.total_count, 1);
    assert_eq!(fuzzy_page.messages[0].message_id, message_id);

    let with_forwards = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            include_forwards: true,
            ..request.clone()
        },
    )
    .await
    .expect("count search must execute through the production read service");
    assert_eq!(with_forwards, 3);
    let forwarded_page = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            include_forwards: true,
            limit: 10,
            ..request.clone()
        },
    )
    .await
    .expect("forward metadata search must execute through the production read service");
    let manual_forward = forwarded_page
        .messages
        .iter()
        .find(|message| message.message_id == message_id + 1)
        .expect("manual forwarded fixture must be visible with opt-in");
    assert!(manual_forward.is_forwarded);
    assert_eq!(
        manual_forward.forwarded_from.as_deref(),
        Some("forwarded_user")
    );
    let user_message_count = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            query: String::new(),
            user_id: Some(user_id),
            include_forwards: false,
            ..request.clone()
        },
    )
    .await
    .expect("filter-only count must execute through the production read service");
    assert_eq!(user_message_count, 1);
    let oldest_page = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            include_forwards: true,
            sort: MessageSort::Oldest,
            limit: 3,
            ..request.clone()
        },
    )
    .await
    .expect("oldest search page must preserve its declared order");
    assert_eq!(
        oldest_page
            .messages
            .iter()
            .map(|message| message.message_id)
            .collect::<Vec<_>>(),
        vec![message_id + 2, message_id + 1, message_id]
    );
    let first_page = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            include_forwards: true,
            limit: 1,
            offset: 0,
            ..request.clone()
        },
    )
    .await
    .expect("first search page must execute through the production read service");
    assert!(first_page.has_more);
    assert_eq!(first_page.next_offset, Some(1));

    let second_page = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            include_forwards: true,
            limit: 1,
            offset: 1,
            ..request.clone()
        },
    )
    .await
    .expect("second search page must execute through the production read service");
    assert_eq!(second_page.total_count, 3);
    assert_eq!(second_page.next_offset, Some(2));

    let at_total = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            include_forwards: true,
            limit: 1,
            offset: 3,
            ..request.clone()
        },
    )
    .await
    .expect("empty terminal search page must execute through the production read service");
    assert!(at_total.messages.is_empty());
    assert_eq!(at_total.total_count, 3);
    assert!(!at_total.has_more);
    assert_eq!(at_total.next_offset, None);

    let beyond_total = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            include_forwards: true,
            limit: 1,
            offset: 4,
            ..request.clone()
        },
    )
    .await
    .expect("out-of-range search page must execute through the production read service");
    assert!(beyond_total.messages.is_empty());
    assert_eq!(beyond_total.total_count, 3);
    assert!(!beyond_total.has_more);
    assert_eq!(beyond_total.next_offset, None);

    let with_anonymous_forward = chat_read_service::search_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            include_forwards: true,
            ..request.clone()
        },
    )
    .await
    .expect("forwarded rows without authors must be searchable when opted in");
    assert_eq!(with_anonymous_forward.total_count, 3);

    let without_forward_opt_in = chat_read_service::count_messages(
        pool,
        -1001932061163,
        &MessageSearchRequest {
            include_forwards: false,
            ..request
        },
    )
    .await
    .expect("default search count must exclude anonymous non-forward rows");
    assert_eq!(without_forward_opt_in, 1);

    assert_semantic_search_uses_embeddings_without_freshness_decay(pool).await;
}

async fn assert_rich_backfill_and_exact_word_counts(pool: &PgPool) {
    use tg_ai_bot_teloxide::db::rich_backfill::backfill_rich_messages;
    const CHAT: i64 = -1001932061163;
    const FOREIGN: i64 = -1009876543210;
    let raw = serde_json::json!({"message_id":880001,"date":1,"chat":{"id":CHAT,"type":"supergroup","title":"Тест"},
        "rich_message":{"blocks":[{"type":"paragraph","text":"auditword AuditWord auditword"}]}});
    for (chat, id, payload) in [
        (CHAT, 880001, raw.clone()),
        (FOREIGN, 880001, serde_json::json!({"private":"ignored"})),
        (
            CHAT,
            880002,
            serde_json::json!({"rich_message":{"blocks":[]}}),
        ),
        (
            CHAT,
            880006,
            serde_json::json!({"id":880006,"type":"message","date_unixtime":"1",
            "rich_message":{"blocks":[{"type":"paragraph","text":{"type":"text_link","href":"https://example.com","text":{"type":"plain","text":"Desktop rich"}}}]}}),
        ),
    ] {
        query("insert into telegram_messages (chat_id, message_id, user_id, text, raw_json) values ($1,$2,880000,null,$3)")
            .bind(chat).bind(id).bind(payload).execute(pool).await.unwrap();
    }
    let dry = backfill_rich_messages(pool, CHAT, false).await.unwrap();
    assert_eq!(dry.repaired, 2);
    assert_eq!(dry.unreadable, 1);
    let text: Option<String> =
        query_scalar("select text from telegram_messages where chat_id=$1 and message_id=880001")
            .bind(CHAT)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(text.is_none());
    assert_eq!(
        backfill_rich_messages(pool, CHAT, true)
            .await
            .unwrap()
            .repaired,
        2
    );
    assert_eq!(
        backfill_rich_messages(pool, CHAT, true)
            .await
            .unwrap()
            .repaired,
        0
    );
    let messages = chat_read_service::message_context(pool, CHAT, 880001, 0, 0)
        .await
        .unwrap();
    let message = messages.first().unwrap();
    assert_eq!(message.text, "auditword AuditWord auditword");
    let text: Option<String> =
        query_scalar("select text from telegram_messages where chat_id=$1 and message_id=880001")
            .bind(FOREIGN)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(text.is_none());
    let repaired: (String, bool) = sqlx::query_as(
        "select text, has_links from telegram_messages where chat_id=$1 and message_id=880006",
    )
    .bind(CHAT)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(repaired, ("Desktop rich".into(), true));
    query("insert into telegram_messages(chat_id,message_id,user_id,text,is_forwarded) values ($1,880003,880000,'auditword',true), ($1,880004,880000,'auditwordish',false), ($2,880005,880000,'auditword',false)")
        .bind(CHAT).bind(FOREIGN).execute(pool).await.unwrap();
    let mut request = MessageSearchRequest {
        query: "auditword".into(),
        user_id: Some(880000),
        date_from: None,
        date_to: None,
        reply_to_message_id: None,
        is_automatic_forward: None,
        is_forwarded: None,
        has_reply: None,
        has_links: None,
        has_media: None,
        has_photo: None,
        has_video: None,
        has_document: None,
        has_audio: None,
        has_voice: None,
        has_sticker: None,
        has_animation: None,
        has_video_note: None,
        has_live_photo: None,
        match_mode: MessageMatch::WholeWord,
        sort: MessageSort::Relevance,
        limit: 10,
        offset: 0,
        include_forwards: false,
    };
    assert_eq!(
        chat_read_service::count_messages(pool, CHAT, &request)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        chat_read_service::count_word_occurrences(pool, CHAT, &request)
            .await
            .unwrap(),
        (1, 3)
    );
    request.include_forwards = true;
    assert_eq!(
        chat_read_service::count_word_occurrences(pool, CHAT, &request)
            .await
            .unwrap(),
        (2, 4)
    );
    request.query = "auditword|.*".into();
    assert_eq!(
        chat_read_service::count_word_occurrences(pool, CHAT, &request)
            .await
            .unwrap(),
        (0, 0)
    );
    let command: teloxide::types::Message =
        serde_json::from_value(serde_json::json!({"message_id":880004,"date":1,
        "chat":{"id":CHAT,"type":"supergroup","title":"Тест"},"text":"/ask вопрос"}))
        .unwrap();
    tg_ai_bot_teloxide::db::telegram::record_bot_reply(pool, CHAT, 880001, &command, None)
        .await
        .unwrap();
    let parent: Option<i32> = query_scalar(
        "select reply_to_message_id from telegram_messages where chat_id=$1 and message_id=880001",
    )
    .bind(CHAT)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(parent, Some(880004));
    assert!(
        tg_ai_bot_teloxide::db::telegram::record_bot_reply(pool, FOREIGN, 880001, &command, None)
            .await
            .is_err()
    );
    query("delete from telegram_messages where message_id between 880001 and 880005 and chat_id in ($1,$2)")
        .bind(CHAT).bind(FOREIGN).execute(pool).await.unwrap();
}

async fn assert_retention_keeps_true_first_seen(pool: &PgPool) {
    const CHAT: i64 = -1001932061163;
    let since = Utc::now() - Duration::days(60);
    query("insert into telegram_messages (chat_id,message_id,user_id,text,created_at) values ($1,880011,880010,'old',$2),($1,880012,880010,'recent',$3),($1,880013,880011,'new',$3)")
        .bind(CHAT).bind(since-Duration::days(100)).bind(since+Duration::days(1)).execute(pool).await.unwrap();
    let activity = stats_repo::cohort_activity(pool, CHAT, since)
        .await
        .unwrap();
    assert!(!activity.iter().any(|(user, _)| *user == 880010));
    assert!(activity.iter().any(|(user, _)| *user == 880011));
    query(
        "delete from telegram_messages where chat_id=$1 and message_id between 880011 and 880013",
    )
    .bind(CHAT)
    .execute(pool)
    .await
    .unwrap();
}

async fn assert_reputation_feature_order_upgrade(pool: &PgPool) {
    const CHAT: i64 = -1001932061163;
    const USER: i64 = 880099;
    let input = serde_json::json!({"fixture":"reputation upgrade"});
    enqueue_new_user_audit_job(
        pool,
        NewUserAuditJobParams {
            chat_id: CHAT,
            telegram_user_id: USER,
            snapshot_hash: "rep-snapshot",
            prompt_version: "rep-prompt",
            input_json: &input,
            avatar_file_id: None,
            avatar_file_unique_id: None,
            review_threshold: 70,
        },
    )
    .await
    .unwrap();
    query("update new_user_audit_jobs set status='succeeded', assessment_json='{}'::jsonb, materialization_version='unified-audit-materialization-v7', materialization_status='processing', materialization_attempts=2, materialization_lease_expires_at=now()+interval '1 minute' where chat_id=$1 and telegram_user_id=$2")
        .bind(CHAT).bind(USER).execute(pool).await.unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261006000000_reputation_feature_order.sql"
    ))
    .execute(pool)
    .await
    .unwrap();
    let state: (String,String,i32,bool,bool) = query_as("select materialization_version,materialization_status,materialization_attempts,materialization_lease_expires_at is null, assessment_json is not null from new_user_audit_jobs where chat_id=$1 and telegram_user_id=$2")
        .bind(CHAT).bind(USER).fetch_one(pool).await.unwrap();
    assert_eq!(
        state,
        (
            "unified-audit-materialization-v8".into(),
            "retry_wait".into(),
            0,
            true,
            true
        )
    );
    query("delete from new_user_audit_jobs where chat_id=$1 and telegram_user_id=$2")
        .bind(CHAT)
        .bind(USER)
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_semantic_search_uses_embeddings_without_freshness_decay(pool: &PgPool) {
    let suffix = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .as_millis()
        % 1_000_000) as i32;
    let message_id = 9_700_000 + suffix;
    let user_id = 9_700_000 + i64::from(suffix);
    let embedding = std::iter::once(1.0_f32)
        .chain(std::iter::repeat_n(0.0_f32, 511))
        .collect::<Vec<_>>();
    let embedding_literal = format!(
        "[{}]",
        embedding
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );

    query(
        r#"
        insert into telegram_messages
            (chat_id, message_id, user_id, is_automatic_forward, is_forwarded, text, created_at)
        values ($1, $2, $3, false, false, 'semantic vector fixture without lexical overlap', '1999-01-01T00:00:00Z')
        "#,
    )
    .bind(-1001932061163_i64)
    .bind(message_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("semantic search message fixture must be inserted");
    query(
        r#"
        insert into telegram_message_embeddings_gemma2
            (chat_id, message_id, embedding, embedding_model, status)
        values ($1, $2, $3::vector, $4, 'ready')
        "#,
    )
    .bind(-1001932061163_i64)
    .bind(message_id)
    .bind(&embedding_literal)
    .bind(EMBEDDINGGEMMA2_MODEL_ID)
    .execute(pool)
    .await
    .expect("semantic search embedding fixture must be inserted");
    query(
        r#"
        insert into telegram_messages
            (chat_id, message_id, user_id, text, has_voice, has_sticker, has_animation)
        values
            ($1, $2 + 1, $3 + 1, 'semantic voice filter fixture', true, false, false),
            ($1, $2 + 2, $3 + 2, 'semantic sticker filter fixture', false, true, false),
            ($1, $2 + 3, $3 + 3, 'semantic animation filter fixture', false, false, true)
        "#,
    )
    .bind(-1001932061163_i64)
    .bind(message_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("semantic media-filter fixtures must be inserted");
    query(
        r#"
        insert into telegram_messages (chat_id, message_id, user_id, text, raw_json)
        values
            ($1, $2 + 4, $3 + 4, 'semantic video note filter fixture', '{"video_note":{"file_id":"fixture-video-note"}}'::jsonb),
            ($1, $2 + 5, $3 + 5, 'semantic live photo filter fixture', '{"live_photo":{"file_id":"fixture-live-photo"}}'::jsonb)
        "#,
    )
    .bind(-1001932061163_i64)
    .bind(message_id)
    .bind(user_id)
    .execute(pool)
    .await
    .expect("video-note and live-photo filter fixtures must be inserted");
    query(
        r#"
        insert into telegram_message_embeddings_gemma2
            (chat_id, message_id, embedding, embedding_model, status)
        values
            ($1, $2 + 1, $3::vector, $4, 'ready'),
            ($1, $2 + 2, $3::vector, $4, 'ready'),
            ($1, $2 + 3, $3::vector, $4, 'ready')
        "#,
    )
    .bind(-1001932061163_i64)
    .bind(message_id)
    .bind(&embedding_literal)
    .bind(EMBEDDINGGEMMA2_MODEL_ID)
    .execute(pool)
    .await
    .expect("semantic media-filter vectors must be inserted");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("embedding fixture listener must bind");
    let address = listener
        .local_addr()
        .expect("embedding fixture listener must have an address");
    let embedding_server = tokio::spawn(async move {
        let vector = embedding;
        let app = Router::new().route(
            "/embed",
            post(move || {
                let vector = vector.clone();
                async move { Json(serde_json::json!(vector)) }
            }),
        );
        axum::serve(listener, app)
            .await
            .expect("embedding fixture server must run");
    });

    let request = MessageSearchRequest {
        query: "term_without_lexical_match".into(),
        user_id: Some(user_id),
        date_from: None,
        date_to: None,
        reply_to_message_id: None,
        is_automatic_forward: None,
        is_forwarded: None,
        has_reply: None,
        has_links: None,
        has_media: None,
        has_photo: None,
        has_video: None,
        has_document: None,
        has_audio: None,
        has_voice: None,
        has_sticker: None,
        has_animation: None,
        has_video_note: None,
        has_live_photo: None,
        match_mode: MessageMatch::Hybrid,
        sort: MessageSort::Relevance,
        limit: 10,
        offset: 0,
        include_forwards: false,
    };
    let semantic_config = SemanticSearchConfig {
        embedding_url: format!("http://{address}"),
        embedding_model: EMBEDDINGGEMMA2_MODEL_ID.into(),
        timeout_sec: 5,
        query_prefix: "task: search result | query: ".into(),
    };
    let page = chat_read_service::search_messages_with_semantic(
        pool,
        -1001932061163,
        &request,
        Some(&semantic_config),
    )
    .await
    .expect("semantic chat search must execute through the production read service");

    assert_eq!(page.total_count, 1);
    assert_eq!(page.messages[0].message_id, message_id);
    assert_eq!(page.messages[0].relevance, 550);

    for (user_offset, flags, expected_count) in [
        (1_i64, (Some(true), None, None), 1_i64),
        (2_i64, (None, Some(true), None), 1_i64),
        (3_i64, (None, None, Some(false)), 0_i64),
        (1_i64, (None, None, Some(true)), 0_i64),
    ] {
        let scoped_request = MessageSearchRequest {
            user_id: Some(user_id + user_offset),
            has_voice: flags.0,
            has_sticker: flags.1,
            has_animation: flags.2,
            has_video_note: None,
            has_live_photo: None,
            ..request.clone()
        };
        let scoped_page = chat_read_service::search_messages_with_semantic(
            pool,
            -1001932061163,
            &scoped_request,
            Some(&semantic_config),
        )
        .await
        .expect("semantic media filters must match their own columns");
        assert_eq!(scoped_page.total_count, expected_count);
        if expected_count == 1 {
            assert_eq!(scoped_page.messages[0].user_id, Some(user_id + user_offset));
        }
    }
    for (user_offset, query_text, request_flag, expected_message_id) in [
        (
            4_i64,
            "semantic video note filter fixture",
            (Some(true), None),
            message_id + 4,
        ),
        (
            5_i64,
            "semantic live photo filter fixture",
            (None, Some(true)),
            message_id + 5,
        ),
    ] {
        let typed_request = MessageSearchRequest {
            query: query_text.into(),
            user_id: Some(user_id + user_offset),
            has_media: Some(true),
            has_video_note: request_flag.0,
            has_live_photo: request_flag.1,
            match_mode: MessageMatch::Literal,
            ..request.clone()
        };
        let page = chat_read_service::search_messages(pool, -1001932061163, &typed_request)
            .await
            .expect("new file media kinds must participate in exact search filters");
        assert_eq!(page.total_count, 1);
        assert_eq!(page.messages[0].message_id, expected_message_id);
        assert_eq!(
            chat_read_service::count_messages(pool, -1001932061163, &typed_request)
                .await
                .expect("new file media kinds must participate in count filters"),
            1
        );
    }
    assert_first_comment_context_isolated(
        pool,
        &format!("http://{address}"),
        &embedding_literal,
        message_id,
    )
    .await;
    embedding_server.abort();
}

async fn assert_first_comment_context_isolated(
    pool: &PgPool,
    embedding_url: &str,
    embedding_literal: &str,
    suffix: i32,
) {
    const DISCUSSION_CHAT_ID: i64 = -1001932061163;
    const OTHER_DISCUSSION_CHAT_ID: i64 = -1001932061164;
    const SOURCE_CHANNEL_ID: i64 = -1001575496091;
    const OTHER_SOURCE_CHANNEL_ID: i64 = -1001575496092;
    let source_message_id = suffix + 10_000;
    let target_job_id = create_post_comment_job(
        pool,
        CreatePostCommentJobParams {
            discussion_chat_id: DISCUSSION_CHAT_ID,
            discussion_message_id: suffix + 20_000,
            source_channel_id: SOURCE_CHANNEL_ID,
            source_message_id,
            cleaned_post_text: "target post",
            image_file_id: None,
            image_file_unique_id: None,
        },
    )
    .await
    .expect("target post job must be created")
    .expect("target post job must be unique");
    let other_channel_job_id = create_post_comment_job(
        pool,
        CreatePostCommentJobParams {
            discussion_chat_id: DISCUSSION_CHAT_ID,
            discussion_message_id: suffix + 20_001,
            source_channel_id: OTHER_SOURCE_CHANNEL_ID,
            source_message_id: source_message_id + 1,
            cleaned_post_text: "other channel post",
            image_file_id: None,
            image_file_unique_id: None,
        },
    )
    .await
    .expect("other-channel post job must be created")
    .expect("other-channel post job must be unique");
    let other_discussion_job_id = create_post_comment_job(
        pool,
        CreatePostCommentJobParams {
            discussion_chat_id: OTHER_DISCUSSION_CHAT_ID,
            discussion_message_id: suffix + 20_002,
            source_channel_id: SOURCE_CHANNEL_ID,
            source_message_id: source_message_id + 2,
            cleaned_post_text: "other discussion post",
            image_file_id: None,
            image_file_unique_id: None,
        },
    )
    .await
    .expect("other-discussion post job must be created")
    .expect("other-discussion post job must be unique");
    let same_scope_tie_job_id = create_post_comment_job(
        pool,
        CreatePostCommentJobParams {
            discussion_chat_id: DISCUSSION_CHAT_ID,
            discussion_message_id: suffix + 20_003,
            source_channel_id: SOURCE_CHANNEL_ID,
            source_message_id: source_message_id + 3,
            cleaned_post_text: "same-score tie post",
            image_file_id: None,
            image_file_unique_id: None,
        },
    )
    .await
    .expect("same-scope tie job must be created")
    .expect("same-scope tie job must be unique");
    query("update post_comment_jobs set status = 'failed', error = 'context isolation fixture' where id = any($1)")
        .bind(vec![target_job_id, other_channel_job_id, other_discussion_job_id, same_scope_tie_job_id])
        .execute(pool)
        .await
        .expect("context fixture jobs must not enter the pending delivery queue");

    for (job_id, response) in [
        (target_job_id, "target recent comment"),
        (other_channel_job_id, "foreign source comment"),
        (other_discussion_job_id, "foreign discussion comment"),
    ] {
        query(
            r#"
            insert into llm_generations
                (post_comment_job_id, provider, model, prompt, response, final_html)
            values ($1, 'fixture', 'fixture', 'fixture prompt', $2, $2)
            "#,
        )
        .bind(job_id)
        .bind(response)
        .execute(pool)
        .await
        .expect("scoped recent-comment fixture must be inserted");
    }

    for (job_id, channel_id, message_offset, summary) in [
        (
            target_job_id,
            SOURCE_CHANNEL_ID,
            0,
            "target history summary",
        ),
        (
            other_channel_job_id,
            OTHER_SOURCE_CHANNEL_ID,
            1,
            "foreign source summary",
        ),
        (
            other_discussion_job_id,
            SOURCE_CHANNEL_ID,
            2,
            "foreign discussion summary",
        ),
        (
            same_scope_tie_job_id,
            SOURCE_CHANNEL_ID,
            3,
            "same-score tie summary",
        ),
    ] {
        query(
            r#"
            insert into post_history_entries
                (post_comment_job_id, source_channel_id, source_message_id, post_text,
                 bot_comment, status, summary, embedding_gemma2, embedding_gemma2_model, created_at)
            values ($1, $2, $3, 'fixture post', 'fixture comment', 'ready', $4,
                    $5::vector, $6, '2020-01-01 00:00:00+00'::timestamptz)
            "#,
        )
        .bind(job_id)
        .bind(channel_id)
        .bind(source_message_id + message_offset)
        .bind(summary)
        .bind(embedding_literal)
        .bind(EMBEDDINGGEMMA2_MODEL_ID)
        .execute(pool)
        .await
        .expect("scoped RAG fixture must be inserted");
    }

    let recent_comments = load_recent_bot_comments(pool, DISCUSSION_CHAT_ID, SOURCE_CHANNEL_ID)
        .await
        .expect("recent bot comments must use the current source route");
    assert!(
        recent_comments
            .iter()
            .any(|comment| comment == "target recent comment")
    );
    assert!(!recent_comments.iter().any(
        |comment| comment.contains("foreign source") || comment.contains("foreign discussion")
    ));

    let mut config = Config::from_env().expect("test runtime config must load");
    config.rag_enabled = true;
    config.rag_embedding_url = embedding_url.to_owned();
    config.rag_embedding_model = EMBEDDINGGEMMA2_MODEL_ID.to_owned();
    config.rag_embedding_timeout_sec = 5;
    config.rag_top_k = 6;
    config.rag_min_similarity = 0.6;
    config.rag_temporal_half_life_days = 180.0;
    let memory_notes = load_relevant_memory_notes(
        pool,
        &config,
        DISCUSSION_CHAT_ID,
        SOURCE_CHANNEL_ID,
        "semantic memory scope query",
    )
    .await
    .expect("history retrieval must stay inside the current discussion and source");
    assert!(
        memory_notes
            .iter()
            .any(|note| note.summary == "target history summary")
    );
    assert!(!memory_notes.iter().any(|note| {
        note.summary == "foreign source summary" || note.summary == "foreign discussion summary"
    }));
    assert_eq!(
        memory_notes
            .iter()
            .map(|note| note.source_message_id)
            .collect::<Vec<_>>(),
        vec![source_message_id + 3, source_message_id],
        "independent tie oracle orders equal rank by descending source_message_id"
    );
    assert_eq!(
        memory_notes[0].rank_score, memory_notes[1].rank_score,
        "synthetic equal-vector rows at the same timestamp must tie"
    );

    config.rag_top_k = 1;
    let top_one = load_relevant_memory_notes(
        pool,
        &config,
        DISCUSSION_CHAT_ID,
        SOURCE_CHANNEL_ID,
        "semantic memory scope query",
    )
    .await
    .expect("top-k retrieval must use deterministic tie order");
    assert_eq!(top_one.len(), 1);
    assert_eq!(top_one[0].source_message_id, source_message_id + 3);
}

async fn assert_export_reaction_backfill_is_gap_only(pool: &PgPool) {
    use teloxide::types::{CustomEmojiId, ReactionCount, ReactionType};
    use tg_ai_bot_teloxide::export_reactions::{ReactionSnapshot, backfill_missing_counts};

    const CHAT: i64 = -1009900710001;
    let observed_at = Utc.with_ymd_and_hms(2026, 10, 4, 15, 0, 0).unwrap();
    query(
        "insert into telegram_messages (chat_id, message_id, text) values ($1, 1, 'existing'), ($1, 2, 'gap')",
    )
    .bind(CHAT)
    .execute(pool)
    .await
    .unwrap();
    query(
        "insert into telegram_message_reaction_counts (chat_id,message_id,reactions,total_count,raw_json,event_at) values ($1,1,'[]',7,'{\"source\":\"live_fixture\"}', $2)",
    )
    .bind(CHAT)
    .bind(observed_at - Duration::days(1))
    .execute(pool)
    .await
    .unwrap();
    let existing: serde_json::Value = query_scalar(
        "select to_jsonb(rc) from telegram_message_reaction_counts rc where chat_id = $1 and message_id = 1",
    )
    .bind(CHAT)
    .fetch_one(pool)
    .await
    .unwrap();
    let snapshots = [
        ReactionSnapshot::new(
            1,
            vec![ReactionCount {
                r#type: ReactionType::Emoji {
                    emoji: "👍".into()
                },
                total_count: 99,
            }],
        )
        .unwrap(),
        ReactionSnapshot::with_unidentified_custom(
            2,
            vec![
                ReactionCount {
                    r#type: ReactionType::CustomEmoji {
                        custom_emoji_id: CustomEmojiId("123456".into()),
                    },
                    total_count: 3,
                },
                ReactionCount {
                    r#type: ReactionType::Paid,
                    total_count: 2,
                },
            ],
            4,
        )
        .unwrap(),
        ReactionSnapshot::new(
            3,
            vec![ReactionCount {
                r#type: ReactionType::Paid,
                total_count: 1,
            }],
        )
        .unwrap(),
    ];
    let hash = "a".repeat(64);
    let dry = backfill_missing_counts(pool, CHAT, &snapshots, observed_at, &hash, true)
        .await
        .unwrap();
    assert_eq!(
        (
            dry.candidates,
            dry.existing,
            dry.missing_messages,
            dry.inserted
        ),
        (1, 1, 1, 0)
    );
    let count: i64 =
        query_scalar("select count(*) from telegram_message_reaction_counts where chat_id = $1")
            .bind(CHAT)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    let applied = backfill_missing_counts(pool, CHAT, &snapshots, observed_at, &hash, false)
        .await
        .unwrap();
    assert_eq!(applied.inserted, 1);
    let replay = backfill_missing_counts(pool, CHAT, &snapshots, observed_at, &hash, false)
        .await
        .unwrap();
    assert_eq!(replay.inserted, 0);
    let wrong_chat = backfill_missing_counts(pool, CHAT - 1, &snapshots, observed_at, &hash, false)
        .await
        .unwrap();
    assert_eq!(wrong_chat.inserted, 0);
    let after: serde_json::Value = query_scalar(
        "select to_jsonb(rc) from telegram_message_reaction_counts rc where chat_id = $1 and message_id = 1",
    )
    .bind(CHAT)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        after, existing,
        "existing count/provenance/timestamps must not change"
    );
    let (total, at, raw, reactions): (i64, DateTime<Utc>, serde_json::Value, serde_json::Value) =
        query_as("select total_count,event_at,raw_json,reactions from telegram_message_reaction_counts where chat_id = $1 and message_id = 2")
            .bind(CHAT)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(total, 9);
    assert_eq!(at, observed_at);
    assert_eq!(raw["event_time_known"], false);
    assert_eq!(raw["unidentified_custom_emoji_count"], 4);
    assert_eq!(raw["export_sha256"], hash);
    assert_eq!(reactions[0]["type"]["custom_emoji_id"], "123456");
    let events: i64 =
        query_scalar("select count(*) from telegram_message_reactions where chat_id = $1")
            .bind(CHAT)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(events, 0, "snapshot must not fabricate reaction events");
    query("delete from telegram_message_reaction_counts where chat_id = $1")
        .bind(CHAT)
        .execute(pool)
        .await
        .unwrap();
    query("delete from telegram_messages where chat_id = $1")
        .bind(CHAT)
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_stats_renderers_share_period_data(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    let window = ReportWindow::new(
        Utc.with_ymd_and_hms(2000, 1, 1, 0, 0, 0)
            .single()
            .expect("test start timestamp must be valid"),
        Utc.with_ymd_and_hms(2000, 1, 2, 0, 0, 0)
            .single()
            .expect("test end timestamp must be valid"),
        10_958,
    );
    let inside_at = Utc
        .with_ymd_and_hms(2000, 1, 1, 12, 0, 0)
        .single()
        .expect("test inside timestamp must be valid");
    let comment_at = window.end_at - Duration::minutes(5);
    let job_created_at = comment_at - Duration::minutes(1);
    let message_before_comment_was_sent = comment_at - Duration::seconds(30);
    let reply_after_window = window.end_at + Duration::minutes(1);
    query(
        r#"
        insert into telegram_messages
            (chat_id, message_id, user_id, source_channel_id, reply_to_message_id, text, created_at)
        values
            ($1, 901, 901, null, null, 'inside report window', $2),
            ($1, 902, 902, -1001575496091, null, 'outside report window', $3),
            ($1, 903, 903, null, 1911, 'cohort reply after report window', $4),
            ($1, 904, 904, null, null, 'message before comment was sent', $5)
        "#,
    )
    .bind(CHAT_ID)
    .bind(inside_at)
    .bind(window.end_at)
    .bind(reply_after_window)
    .bind(message_before_comment_was_sent)
    .execute(pool)
    .await
    .expect("windowed stats messages must be inserted");
    query(
        r#"
        insert into telegram_messages (chat_id, message_id, user_id, source_channel_id, text)
        values
            ($1, 2000000001, 1900000001, null, 'Амудятел, амудятелом амудятел!'),
            ($1, 2000000002, 1900000002, null, 'АМУДЯТЕЛ амудятел'),
            ($1, 2000000003, 1900000003, null, 'суперамудятел'),
            ($1, 2000000004, 1900000004, -1001575496091, 'амудятел амудятел')
        "#,
    )
    .bind(CHAT_ID)
    .execute(pool)
    .await
    .expect("top word test messages must be inserted");
    let top_word = stats_repo::top_word_users(pool, CHAT_ID, "амудятел", 20)
        .await
        .expect("top word query must succeed");
    assert_eq!(
        top_word
            .iter()
            .map(|row| (row.user_id, row.occurrences))
            .collect::<Vec<_>>(),
        vec![(1_900_000_001, 2), (1_900_000_002, 2)],
        "top word counts case-insensitive whole-token occurrences and excludes substrings and channel posts"
    );
    query(
        r#"
        insert into post_comment_jobs
            (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id,
             cleaned_post_text, status, bot_comment_message_id, created_at, sent_at)
        values
            ($1, 911, -1001575496091, 911, 'inside comment', 'sent', 1911, $4, $2),
            ($1, 912, -1001575496091, 912, 'not yet sent at report end', 'sent', 1912, $4, $3)
        "#,
    )
    .bind(CHAT_ID)
    .bind(comment_at)
    .bind(window.end_at)
    .bind(job_created_at)
    .execute(pool)
    .await
    .expect("windowed comment jobs must be inserted");

    let summary = stats_repo::chat_stats_summary(pool, CHAT_ID, window)
        .await
        .expect("period summary query must succeed");
    let attraction = stats_repo::chat_attraction_metrics(pool, CHAT_ID, window)
        .await
        .expect("attraction query must succeed");
    let top_users = stats_repo::period_top_users(pool, CHAT_ID, window, 10)
        .await
        .expect("period top users query must succeed");
    let bot_comments = stats_repo::bot_comments_for_period(pool, CHAT_ID, window, 10)
        .await
        .expect("period bot comments query must succeed");
    assert_eq!(summary.messages, 2, "summary must use the fixed window");
    assert_eq!(
        summary.bot_comments, 1,
        "summary must include only comments sent inside the fixed window"
    );
    assert_eq!(top_users.len(), 2, "top users must use the fixed window");
    assert_eq!(
        bot_comments.len(),
        1,
        "bot comments must use the fixed window"
    );
    assert_eq!(bot_comments[0].source_message_id, 911);
    assert_eq!(
        attraction.messages_5m, "0.00",
        "the mature five-minute cohort must start when the comment was sent"
    );
    assert_eq!(
        attraction.messages_30m, "-",
        "an incomplete 30-minute cohort must not be reported as zero"
    );
    assert_eq!(
        attraction.messages_24h, "-",
        "an incomplete 24-hour cohort must not be reported as zero"
    );
    assert_eq!(
        attraction.users_30m, "-",
        "an incomplete 30-minute user cohort must be unavailable"
    );
    assert_eq!(
        bot_comments[0].messages_30m, None,
        "per-comment engagement must stay unavailable while its 30-minute window is incomplete"
    );
    assert_eq!(bot_comments[0].direct_replies, None);

    let mature_comment_at = Utc
        .with_ymd_and_hms(2000, 1, 1, 12, 10, 0)
        .single()
        .expect("mature comment timestamp must be valid");
    let mature_window = ReportWindow::new(
        mature_comment_at - Duration::minutes(1),
        mature_comment_at + Duration::minutes(31),
        10_957,
    );
    query(
        r#"
        insert into telegram_messages
            (chat_id, message_id, user_id, source_channel_id, reply_to_message_id, text, created_at)
        values
            ($1, 905, 905, null, null, 'before bot comment', $2),
            ($1, 906, 906, null, 1914, 'after bot comment', $3)
        "#,
    )
    .bind(CHAT_ID)
    .bind(mature_comment_at - Duration::seconds(30))
    .bind(mature_comment_at + Duration::seconds(30))
    .execute(pool)
    .await
    .expect("mature comment engagement messages must be inserted");
    query(
        r#"
        insert into post_comment_jobs
            (discussion_chat_id, discussion_message_id, source_channel_id, source_message_id,
             cleaned_post_text, status, bot_comment_message_id, created_at, sent_at)
        values
            ($1, 914, -1001575496091, 914, 'mature comment', 'sent', 1914, $2, $3)
        "#,
    )
    .bind(CHAT_ID)
    .bind(mature_comment_at - Duration::minutes(1))
    .bind(mature_comment_at)
    .execute(pool)
    .await
    .expect("mature comment job must be inserted");
    let mature_comments = stats_repo::bot_comments_for_period(pool, CHAT_ID, mature_window, 10)
        .await
        .expect("mature comment engagement query must succeed");
    assert_eq!(mature_comments.len(), 1);
    assert_eq!(mature_comments[0].messages_30m, Some(1));
    assert_eq!(mature_comments[0].direct_replies, Some(1));

    let data = ChatStatsReportData {
        period: StatsPeriod::Day,
        summary: summary.clone(),
        attraction: AttractionMetrics {
            messages_5m: attraction.messages_5m,
            messages_30m: attraction.messages_30m,
            messages_24h: attraction.messages_24h,
            users_30m: attraction.users_30m,
        },
        top_users: Vec::new(),
        bot_comments: Vec::new(),
        reaction_sentiment: teloxide_statistics::sentiment::SentimentCounts {
            positive: 3,
            negative: 1,
            undefined: 0,
            unknown: 0,
        },
        daily_active: Vec::new(),
        daily_activity_summary: None,
        retention: Default::default(),
        member_count: Some(100),
    };

    let time = TimeContext::from_name("Europe/Moscow").expect("test time zone must be valid");
    let strings = tg_ai_bot_teloxide::features::stats::strings::StatsStrings::russian();
    let html = render_html::chat_stats(&data, CHAT_ID, &time, &strings);
    let rich = render_rich::chat_stats(&data, CHAT_ID, &time, &strings);
    let messages = format!("{}", summary.messages);
    let active_users = format!("{}", summary.active_users);
    assert!(html.contains(&messages));
    assert!(rich.contains(&messages));
    assert!(html.contains(&active_users));
    assert!(rich.contains(&active_users));
    assert!(html.contains(strings.sentiment_mood));
    assert!(rich.contains(strings.sentiment_mood));
    assert!(html.contains("позитив"));
}

async fn assert_stats_rank_ties_follow_the_reference_order(pool: &PgPool) {
    const CHAT_ID: i64 = -1_009_876_543_201;
    const USERS: [(i64, i64); 3] = [(30_003, 2), (30_001, 2), (30_002, 1)];

    for (user_index, (user_id, message_count)) in USERS.iter().copied().enumerate() {
        for offset in 0..usize::try_from(message_count).unwrap() {
            query(
                r#"
                insert into telegram_messages
                    (chat_id, message_id, user_id, text, created_at)
                values ($1, $2, $3, 'synthetic stats ledger', '2026-01-01 12:00:00+00')
                "#,
            )
            .bind(CHAT_ID)
            .bind(900_000_i32 + i32::try_from(user_index * 10 + offset).unwrap())
            .bind(user_id)
            .execute(pool)
            .await
            .expect("synthetic equal-count ledger row must insert");
        }
    }

    // Independent ledger oracle: activity descending for top-N, ascending for
    // bottom-N, and stable user ID ascending for every equal-count group.
    let mut expected_top = USERS.to_vec();
    expected_top.sort_by(|(left_id, left_count), (right_id, right_count)| {
        right_count.cmp(left_count).then(left_id.cmp(right_id))
    });
    let top = stats_repo::top_message_users(pool, CHAT_ID, 3)
        .await
        .expect("top user query must use deterministic ordering");
    assert_eq!(
        top.iter()
            .map(|row| (row.user_id, row.messages))
            .collect::<Vec<_>>(),
        expected_top
    );

    let mut expected_bottom = USERS.to_vec();
    expected_bottom.sort_by(|(left_id, left_count), (right_id, right_count)| {
        left_count.cmp(right_count).then(left_id.cmp(right_id))
    });
    let bottom = stats_repo::bottom_message_users(pool, CHAT_ID, 3)
        .await
        .expect("bottom user query must use deterministic ordering");
    assert_eq!(
        bottom
            .iter()
            .map(|row| (row.user_id, row.messages))
            .collect::<Vec<_>>(),
        expected_bottom
    );

    let top_report =
        tg_ai_bot_teloxide::features::stats::service::top_messages_report_data(pool, CHAT_ID, 3)
            .await
            .expect("top report projection must succeed");
    assert_eq!(
        top_report
            .users
            .iter()
            .map(|row| (row.user.user_id, row.activity.messages))
            .collect::<Vec<_>>(),
        expected_top
    );
    let bottom_report =
        tg_ai_bot_teloxide::features::stats::service::bottom_messages_report_data(pool, CHAT_ID, 3)
            .await
            .expect("bottom report projection must succeed");
    assert_eq!(
        bottom_report
            .users
            .iter()
            .map(|row| (row.user.user_id, row.activity.messages))
            .collect::<Vec<_>>(),
        expected_bottom
    );

    let top_ids = stats_repo::top_message_user_ids(pool, CHAT_ID, 2)
        .await
        .expect("top message user IDs must preserve the same tie rule");
    assert_eq!(
        top_ids,
        expected_top[..2]
            .iter()
            .map(|row| row.0)
            .collect::<Vec<_>>()
    );

    query(
        "insert into telegram_messages (chat_id, message_id, user_id, source_channel_id, text) values ($1, 900099, 30004, -1001575496091, 'channel post')",
    )
    .bind(CHAT_ID)
    .execute(pool)
    .await
    .expect("channel post fixture must insert");
    for (message_id, count) in [
        (900_000_i32, 0_i64),
        (900_001, 9),
        (900_010, 9),
        (900_011, 4),
        (900_020, 1),
        (900_099, 99),
    ] {
        query(
            "insert into telegram_message_reaction_counts (chat_id, message_id, reactions, total_count, raw_json, event_at) values ($1, $2, '[]', $3, '{}', now())",
        )
        .bind(CHAT_ID)
        .bind(message_id)
        .bind(count)
        .execute(pool)
        .await
        .expect("reaction count fixture must insert");
    }
    let reacted =
        tg_ai_bot_teloxide::features::stats::service::top_reacted_report_data(pool, CHAT_ID, 20)
            .await
            .expect("top reaction report projection must succeed");
    assert_eq!(
        reacted
            .messages
            .iter()
            .map(|row| (row.message_id, row.user.user_id, row.total_count))
            .collect::<Vec<_>>(),
        vec![
            (900_010, 30_001, 9),
            (900_001, 30_003, 9),
            (900_011, 30_001, 4),
            (900_020, 30_002, 1),
        ],
        "positive human message counts must be ranked with deterministic tie breaking"
    );
}

async fn assert_feature_gated_jobs(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 1001;
    const MESSAGE_ID: i32 = 300;

    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Gate')")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("embedding author profile must be inserted");
    query(
        "insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'обычное сообщение')",
    )
    .bind(CHAT_ID)
    .bind(MESSAGE_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("embedding source message must be inserted");

    enqueue_message_embedding_if_enabled(pool, false, CHAT_ID, MESSAGE_ID)
        .await
        .expect("disabled embedding gate must succeed");
    let embedding_jobs: i64 = query_scalar(
        "select count(*) from telegram_message_embeddings_gemma2 where chat_id = $1 and message_id = $2",
    )
    .bind(CHAT_ID)
    .bind(MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("embedding job count query must succeed");
    assert_eq!(embedding_jobs, 0);

    enqueue_message_embedding_if_enabled(pool, true, CHAT_ID, MESSAGE_ID)
        .await
        .expect("enabled embedding gate must succeed");
    let embedding_jobs: i64 = query_scalar(
        "select count(*) from telegram_message_embeddings_gemma2 where chat_id = $1 and message_id = $2",
    )
    .bind(CHAT_ID)
    .bind(MESSAGE_ID)
    .fetch_one(pool)
    .await
    .expect("enabled embedding job count query must succeed");
    assert_eq!(embedding_jobs, 1);
}

async fn assert_agent_note_contract(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 2001;
    const AUTHOR_ID: i64 = 3001;
    let note_scope = AgentNoteScope {
        conversation_chat_id: CHAT_ID,
        retrieval_scope_chat_id: CHAT_ID,
    };
    let private_scope = AgentNoteScope {
        conversation_chat_id: USER_ID,
        retrieval_scope_chat_id: CHAT_ID,
    };

    query("insert into telegram_user_profiles (telegram_user_id, first_name) values ($1, 'Notes')")
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("note target profile must be inserted");

    for scope in [
        private_scope,
        AgentNoteScope {
            conversation_chat_id: -2002,
            retrieval_scope_chat_id: CHAT_ID,
        },
    ] {
        assert!(
            add_user_note_from_explicit_request(
                pool,
                &scope,
                USER_ID,
                AUTHOR_ID,
                "люблю Rust",
                "Запомни: я люблю Rust",
                401,
            )
            .await
            .is_err(),
            "a private or foreign conversation must not publish an explicit note"
        );
        assert!(
            add_user_note_from_search(
                pool,
                &scope,
                USER_ID,
                AUTHOR_ID,
                "приватный факт",
                &[401, 402],
            )
            .await
            .is_err(),
            "borrowed group message IDs must not authorize a private note"
        );
    }
    let rejected_count: i64 =
        query_scalar("select count(*) from telegram_user_notes where telegram_user_id = $1")
            .bind(USER_ID)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        rejected_count, 0,
        "rejected writes must leave no public note rows"
    );

    let missing_sources =
        add_user_note_from_search(pool, &note_scope, USER_ID, AUTHOR_ID, "факт", &[])
            .await
            .expect_err("automatic note without source messages must fail");
    assert!(
        missing_sources
            .to_string()
            .contains("automatic user notes require message sources")
    );

    add_user_note_from_search(
        pool,
        &note_scope,
        USER_ID,
        AUTHOR_ID,
        "  важный\nфакт ",
        &[401, 402],
    )
    .await
    .expect("sourced note must be inserted");
    add_user_note_from_search(pool, &note_scope, USER_ID, 9999, "важный факт", &[403])
        .await
        .expect("identical sourced note must deduplicate");

    let (note, created_by_user_id, source_message_ids): (String, i64, serde_json::Value) = query_as(
        "select note, created_by_user_id, source_message_ids from telegram_user_notes where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("deduplicated note must exist");
    assert_eq!(note, "важный факт");
    assert_eq!(created_by_user_id, AUTHOR_ID);
    assert_eq!(source_message_ids, serde_json::json!([401, 402]));

    let note_count: i64 = query_scalar(
        "select count(*) from telegram_user_notes where chat_id = $1 and telegram_user_id = $2 and status = 'active'",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("note count query must succeed");
    assert_eq!(note_count, 1);
}

async fn assert_review_deduplication(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 42;
    const STALE_USER_ID: i64 = 43;

    query(
        "insert into telegram_messages (chat_id, message_id, user_id, text, created_at) values ($1, 200, $2, 'fresh fixture', now())",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("fresh first message must be inserted");
    query(
        "insert into telegram_chat_users (chat_id, telegram_user_id, first_message_id) values ($1, $2, 200)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("chat user must be inserted");
    query(
        "insert into telegram_user_profiles (telegram_user_id, first_name, profile_photo_file_unique_id) values ($1, 'Тест', 'photo-42')",
    )
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("user profile must be inserted");
    query(
        r#"
        insert into telegram_new_user_profile_audits
            (
                chat_id, telegram_user_id, first_message_id, risk_baseline_score,
                risk_baseline_signals, risk_score, risk_level, risk_signal_breakdown
            )
        values ($1, $2, 200, 65, '[]'::jsonb, 65, 'medium', '[]'::jsonb)
        "#,
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("medium-risk audit must be inserted");

    let first_review = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("review creation must succeed");
    assert!(
        first_review.is_none(),
        "medium-risk audit must be recorded without queuing a Telegram card"
    );
    let review_count: i64 = query_scalar(
        "select count(*) from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("medium-risk review record must be queryable");
    assert_eq!(review_count, 1);

    query(
        "update telegram_new_user_profile_audits set risk_score = 73, risk_level = 'high', risk_signal_breakdown = '[{\"label\": \"unified_signal\"}]'::jsonb where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("unified risk snapshot must be applied");
    let updated_review = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("unified risk must refresh review delivery")
        .expect("high-risk review must be claimed for its first delivery");
    assert_eq!(updated_review.notification_message_id, None);

    let (risk_score, risk_level): (i32, String) = query_as(
        "select risk_score, risk_level from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
        .expect("updated unified risk audit must exist");
    assert_eq!(risk_score, 73);
    assert_eq!(risk_level, "high");

    let (review_score, review_signals): (i32, serde_json::Value) = query_as(
        "select risk_score, risk_signals from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
        .expect("review snapshot must be refreshed after a unified risk signal");
    assert_eq!(review_score, 73);
    assert!(
        review_signals
            .as_array()
            .is_some_and(|signals| signals.iter().any(|signal| {
                signal.get("label").and_then(serde_json::Value::as_str) == Some("unified_signal")
            })),
        "review snapshot must include the later unified signal: {review_signals}"
    );

    let (notification_status, notification_attempts, notification_message_id): (String, i32, Option<i32>) = query_as(
        "select notification_status, notification_attempts, notification_message_id from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("high-risk review must be queued for its first delivery");
    assert_eq!(notification_status, "processing");
    assert_eq!(notification_attempts, 1);
    assert_eq!(notification_message_id, None);

    query(
        "update spam_review_requests set notification_status = 'retry_wait', notification_next_attempt_at = now(), notification_lease_expires_at = null where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("failed review edit must remain retryable");
    let retried_review = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("retryable review delivery claim must succeed");
    assert!(
        retried_review.is_some(),
        "a pending failed notification must be claimable again"
    );
    let (notification_status, notification_attempts, notification_message_id): (String, i32, Option<i32>) = query_as(
        "select notification_status, notification_attempts, notification_message_id from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("review delivery lifecycle must be persisted");
    assert_eq!(notification_status, "processing");
    assert_eq!(notification_attempts, 2);
    assert_eq!(notification_message_id, None);

    query(
        "update spam_review_requests set status = 'confirmed_not_spam', notification_status = 'sent' where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("review must be confirmable");
    query(
        "update telegram_new_user_profile_audits set risk_score = 90, risk_signal_breakdown = '[{\"label\": \"later_signal\"}]'::jsonb where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("later audit snapshot must be writable");
    let confirmed_review = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("confirmed review snapshot refresh must succeed");
    assert!(confirmed_review.is_none());
    let (confirmed_status, confirmed_notification_status, confirmed_score): (String, String, i32) =
        query_as(
            "select status, notification_status, risk_score from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
        )
        .bind(CHAT_ID)
        .bind(USER_ID)
        .fetch_one(pool)
        .await
        .expect("confirmed review must remain stored");
    assert_eq!(confirmed_status, "confirmed_not_spam");
    assert_eq!(confirmed_notification_status, "sent");
    assert_eq!(confirmed_score, 90);

    let review_count: i64 = query_scalar(
        "select count(*) from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("review count query must succeed");
    assert_eq!(review_count, 1);

    query(
        "insert into telegram_messages (chat_id, message_id, user_id, text, created_at) values ($1, 201, $2, 'stale fixture', now() - interval '6 minutes')",
    )
    .bind(CHAT_ID)
    .bind(STALE_USER_ID)
    .execute(pool)
    .await
    .expect("stale first message must be inserted");
    query(
        "insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, first_message_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, 201, 80, 'high', '[]'::jsonb)",
    )
    .bind(CHAT_ID)
    .bind(STALE_USER_ID)
    .execute(pool)
    .await
    .expect("stale audit must be inserted");
    let stale_review = create_review(pool, CHAT_ID, STALE_USER_ID)
        .await
        .expect("stale review check must succeed");
    assert!(
        stale_review.is_none(),
        "stale first message must not create or claim a Telegram review"
    );
    let stale_review_count: i64 = query_scalar(
        "select count(*) from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(STALE_USER_ID)
    .fetch_one(pool)
    .await
    .expect("stale review count must be queryable");
    assert_eq!(stale_review_count, 1);

    query(
        "update spam_review_requests set notification_next_attempt_at = now() where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(STALE_USER_ID)
    .execute(pool)
    .await
    .expect("stale review delivery fixture must be made due");
    let stale_claim = claim_next_review_delivery(pool)
        .await
        .expect("stale review delivery claim must succeed");
    assert!(
        stale_claim.is_none(),
        "stale review must not be claimed for Telegram delivery"
    );
    let stale_notification_status: String = query_scalar(
        "select notification_status from spam_review_requests where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(STALE_USER_ID)
    .fetch_one(pool)
    .await
    .expect("stale notification status must be queryable");
    assert_eq!(stale_notification_status, "pending");
}

async fn assert_review_delivery_tolerates_missing_profile_rows(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_098;
    query(
        "insert into telegram_new_user_profile_audits (chat_id, telegram_user_id, risk_score, risk_level, risk_signal_breakdown) values ($1, $2, 80, 'high', '[]'::jsonb)",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("orphan review audit must exist");

    let review = create_review(pool, CHAT_ID, USER_ID)
        .await
        .expect("review delivery must not require a current profile row")
        .expect("high-risk orphan audit must still produce a card payload");
    assert_eq!(review.first_message_id, None);
    assert!(review.text.contains("Без имени"));
    assert!(review.text.contains(&USER_ID.to_string()));
    assert_eq!(
        mark_review_delivery_succeeded(pool, &review, 1003)
            .await
            .expect("orphan review delivery finalization must succeed"),
        CasResult::Applied
    );

    query("delete from spam_review_requests where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("orphan review fixture must be removed");
    query(
        "delete from telegram_new_user_profile_audits where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .execute(pool)
    .await
    .expect("orphan audit fixture must be removed");
}

async fn assert_comment_job_lifecycle(pool: &PgPool) {
    let retry_job = claim_created_job(pool, 1).await;
    assert_eq!(
        mark_post_comment_pre_send_failed(pool, &retry_job, CommentErrorKind::Transient)
            .await
            .expect("pre-send failure must execute"),
        CasResult::Applied
    );
    assert_job_state(pool, retry_job.id, "retry_wait", Some("transient"), true).await;

    make_ready_for_retry(pool, retry_job.id).await;
    let retry_job = claim_next_post_comment_job(pool)
        .await
        .expect("second claim must succeed")
        .expect("retry job must be claimable");
    assert_eq!(
        mark_post_comment_pre_send_failed(pool, &retry_job, CommentErrorKind::RateLimited)
            .await
            .expect("rate limit failure must execute"),
        CasResult::Applied
    );
    assert_job_state(pool, retry_job.id, "retry_wait", Some("rate_limited"), true).await;

    let stale_job = claim_created_job(pool, 2).await;
    query(
        "update post_comment_jobs set lease_expires_at = now() - interval '1 second' where id = $1",
    )
    .bind(stale_job.id)
    .execute(pool)
    .await
    .expect("processing lease must expire");
    let current_job = claim_next_post_comment_job(pool)
        .await
        .expect("reclaim must succeed")
        .expect("expired processing job must be reclaimed");
    assert_eq!(current_job.id, stale_job.id);
    let reclaim_count: i32 =
        query_scalar("select lease_reclaim_count from post_comment_jobs where id = $1")
            .bind(current_job.id)
            .fetch_one(pool)
            .await
            .expect("reclaimed comment job must expose its reclaim count");
    assert_eq!(reclaim_count, 1);
    assert_eq!(
        begin_post_comment_delivery(pool, &stale_job)
            .await
            .expect("stale delivery transition must execute"),
        CasResult::LeaseLost
    );
    assert_eq!(
        mark_post_comment_pre_send_failed(pool, &stale_job, CommentErrorKind::Transient)
            .await
            .expect("stale pre-send finalizer must execute"),
        CasResult::LeaseLost
    );
    assert_eq!(
        begin_post_comment_delivery(pool, &current_job)
            .await
            .expect("current delivery transition must execute"),
        CasResult::Applied
    );
    assert_eq!(
        finalize_test_comment(pool, &stale_job, 9001).await,
        CasResult::LeaseLost,
        "stale claim cannot finalize the newer delivery attempt"
    );
    let sending_state: (String, bool, bool) = query_as(
        "select status, sending_started_at is not null, lease_expires_at > now() from post_comment_jobs where id = $1",
    )
    .bind(current_job.id)
    .fetch_one(pool)
    .await
    .expect("sending job state must exist");
    assert_eq!(sending_state, ("sending".into(), true, true));

    query(
        "update post_comment_jobs set lease_expires_at = now() - interval '1 second' where id = $1",
    )
    .bind(current_job.id)
    .execute(pool)
    .await
    .expect("sending lease must expire");
    assert!(
        claim_next_post_comment_job(pool)
            .await
            .expect("claim after expired send must execute")
            .is_none(),
        "expired sending must become delivery_unknown rather than be reclaimed"
    );
    assert_job_state(
        pool,
        current_job.id,
        "delivery_unknown",
        Some("delivery_unknown"),
        false,
    )
    .await;

    let rejected_job = claim_created_job(pool, 3).await;
    assert_eq!(
        begin_post_comment_delivery(pool, &rejected_job)
            .await
            .unwrap(),
        CasResult::Applied
    );
    assert_eq!(
        mark_post_comment_send_rejected(
            pool,
            &rejected_job,
            CommentErrorKind::RateLimited,
            Some(120),
        )
        .await
        .expect("confirmed rejection must execute"),
        CasResult::Applied
    );
    let rejection_state: (String, bool) = query_as(
        "select status, next_attempt_at >= now() + interval '119 seconds' from post_comment_jobs where id = $1",
    )
    .bind(rejected_job.id)
    .fetch_one(pool)
    .await
    .expect("retry-after state must exist");
    assert_eq!(rejection_state, ("retry_wait".into(), true));

    let unknown_job = claim_created_job(pool, 4).await;
    assert_eq!(
        begin_post_comment_delivery(pool, &unknown_job)
            .await
            .unwrap(),
        CasResult::Applied
    );
    assert_eq!(
        mark_post_comment_delivery_unknown(pool, &unknown_job)
            .await
            .expect("ambiguous delivery finalizer must execute"),
        CasResult::Applied
    );
    assert_job_state(
        pool,
        unknown_job.id,
        "delivery_unknown",
        Some("delivery_unknown"),
        false,
    )
    .await;

    assert_comment_finalization_rolls_back_on_database_error(pool).await;
    assert_comment_finalization_is_idempotent_when_audit_rows_exist(pool).await;

    let sent_job = claim_created_job(pool, 5).await;
    assert_eq!(
        begin_post_comment_delivery(pool, &sent_job).await.unwrap(),
        CasResult::Applied
    );
    assert_eq!(
        finalize_test_comment(pool, &sent_job, 9002).await,
        CasResult::Applied
    );
    let final_counts: (String, Option<i32>, i64, i64) = query_as(
        "select j.status, j.bot_comment_message_id, (select count(*) from llm_generations where post_comment_job_id = j.id), (select count(*) from post_history_entries where post_comment_job_id = j.id) from post_comment_jobs j where j.id = $1",
    )
    .bind(sent_job.id)
    .fetch_one(pool)
    .await
    .expect("sent transaction effects must exist");
    assert_eq!(final_counts, ("sent".into(), Some(9002), 1, 1));
    assert_eq!(
        finalize_test_comment(pool, &sent_job, 9003).await,
        CasResult::LeaseLost,
        "a completed send cannot be finalized twice"
    );

    let expired_job_id = create_job(pool, 6).await;
    query(
        "update post_comment_jobs set status = 'processing', attempts = 1, lease_expires_at = now() - interval '1 second' where id = $1",
    )
    .bind(expired_job_id)
    .execute(pool)
    .await
    .expect("expired-before-reclaim fixture must be prepared");
    let expired_job = tg_ai_bot_teloxide::features::first_comment::repo::PostCommentJob {
        id: expired_job_id,
        discussion_chat_id: -1001932061163,
        discussion_message_id: 6,
        source_channel_id: -1001575496091,
        source_message_id: 6,
        cleaned_post_text: "Тестовый пост".to_string(),
        image_file_id: None,
        attempts: 1,
        operator_retry_only: false,
    };
    let before: (String, i32, bool) = query_as(
        "select status, attempts, lease_expires_at <= now() from post_comment_jobs where id = $1",
    )
    .bind(expired_job_id)
    .fetch_one(pool)
    .await
    .expect("expired job state must exist");
    assert_eq!(
        mark_post_comment_pre_send_failed(pool, &expired_job, CommentErrorKind::Transient)
            .await
            .expect("expired pre-send finalizer must execute"),
        CasResult::LeaseLost,
        "pre-send failure without a live processing lease must not mutate the job"
    );
    let after: (String, i32, bool) = query_as(
        "select status, attempts, lease_expires_at <= now() from post_comment_jobs where id = $1",
    )
    .bind(expired_job_id)
    .fetch_one(pool)
    .await
    .expect("expired job state must remain readable");
    assert_eq!(
        after, before,
        "lost lease must leave status and attempts unchanged"
    );
    let reclaimed = claim_next_post_comment_job(pool)
        .await
        .expect("reclaim after lost pre-send finalizer must execute")
        .expect("another worker must be able to claim the expired job");
    assert_eq!(reclaimed.id, expired_job_id);
    assert_eq!(reclaimed.attempts, 2);
}

async fn assert_user_stats_username_uses_fresh_unique_alias(pool: &PgPool) {
    use tg_ai_bot_teloxide::features::stats::service::user_stats_report_data;

    let chat = -1_009_876_540_000;
    let old_owner = 8_976_540_001_i64;
    let current_owner = old_owner + 1;
    let name = "fixture_stats_alias";
    query("insert into telegram_user_profiles (telegram_user_id, username, updated_at) values ($1,$3,now()), ($2,$3,now()-interval '1 hour')")
        .bind(old_owner).bind(current_owner).bind(name).execute(pool).await.unwrap();
    query("insert into telegram_chat_users (chat_id, telegram_user_id) values ($1,$2), ($3,$4)")
        .bind(chat)
        .bind(old_owner)
        .bind(chat - 1)
        .bind(current_owner)
        .execute(pool)
        .await
        .unwrap();
    query("insert into public.telegram_username_aliases (username_normalized,telegram_peer_id,peer_type,source,observed_at) values ($1,$2,'user','profile_refresh',now()-interval '25 hours'), ($1,$3,'user','profile_refresh',now())")
        .bind(name).bind(old_owner).bind(current_owner).execute(pool).await.unwrap();
    let target = "@FIXTURE_STATS_ALIAS";
    let resolve = |chat_id, target, reply| async move {
        user_stats_report_data(pool, chat_id, target, reply, 0)
            .await
            .unwrap()
            .map(|data| data.user.user_id)
    };
    assert_eq!(resolve(chat, Some(target), None).await, None);
    assert_eq!(
        resolve(chat - 1, Some(target), None).await,
        Some(current_owner)
    );
    assert_eq!(
        resolve(chat, Some("8976540001"), None).await,
        Some(old_owner)
    );
    assert_eq!(resolve(chat, None, Some(old_owner)).await, Some(old_owner));
    assert_eq!(
        resolve(chat, Some("@fixture_stats_unknown"), None).await,
        None
    );
    query("update public.telegram_username_aliases set observed_at=now() where username_normalized=$1")
        .bind(name).execute(pool).await.unwrap();
    assert_eq!(resolve(chat - 1, Some(target), None).await, None);
    query("update public.telegram_username_aliases set observed_at=now()-interval '25 hours' where username_normalized=$1")
        .bind(name).execute(pool).await.unwrap();
    assert_eq!(resolve(chat - 1, Some(target), None).await, None);
}

#[tokio::test]
#[ignore = "run against the disposable local test database"]
async fn concurrent_duplicate_post_comment_events_create_one_semantic_job() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must point to the disposable test database");
    let pool = PgPool::connect(&database_url)
        .await
        .expect("test PostgreSQL must be reachable");
    let discussion_chat_id = -1_001_888_000_123;
    let discussion_message_id =
        (Utc::now().timestamp_micros().unsigned_abs() % 1_000_000_000) as i32 + 1;
    let mut workers = Vec::new();
    for _ in 0..16 {
        let worker_pool = pool.clone();
        workers.push(tokio::spawn(async move {
            create_post_comment_job(
                &worker_pool,
                CreatePostCommentJobParams {
                    discussion_chat_id,
                    discussion_message_id,
                    source_channel_id: -1_001_888_000_124,
                    source_message_id: discussion_message_id,
                    cleaned_post_text: "synthetic duplicate post event",
                    image_file_id: None,
                    image_file_unique_id: None,
                },
            )
            .await
        }));
    }
    let mut results = Vec::with_capacity(workers.len());
    for worker in workers {
        results.push(worker.await.expect("duplicate enqueue worker must finish"));
    }
    let row_count: i64 = query_scalar(
        "select count(*) from post_comment_jobs where discussion_chat_id=$1 and discussion_message_id=$2",
    )
    .bind(discussion_chat_id)
    .bind(discussion_message_id)
    .fetch_one(&pool)
    .await
    .expect("duplicate job row count must be readable");
    query("delete from post_comment_jobs where discussion_chat_id=$1 and discussion_message_id=$2")
        .bind(discussion_chat_id)
        .bind(discussion_message_id)
        .execute(&pool)
        .await
        .expect("synthetic post jobs must be cleaned before assertions");

    let ids = results
        .into_iter()
        .map(|result| result.expect("duplicate enqueue must not fail"))
        .collect::<Vec<_>>();
    assert_eq!(row_count, 1, "one semantic post must persist one job");
    assert_eq!(
        ids.iter().filter(|id| id.is_some()).count(),
        1,
        "exactly one concurrent duplicate event may create the job"
    );
}

async fn assert_post_comment_claim_skips_locked_oldest_row(pool: &PgPool) {
    let suffix = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .as_millis()
        % 900_000) as i32;
    let first_message_id = 8_000_000 + suffix;
    let second_message_id = first_message_id + 1;
    let first_id = create_job(pool, first_message_id).await;
    let second_id = create_job(pool, second_message_id).await;

    // Equalize the due time so the deterministic `id` ordering picks first_id.
    query("update post_comment_jobs set next_attempt_at = '2000-01-01 00:00:00+00' where id = any($1)")
        .bind(vec![first_id, second_id])
        .execute(pool)
        .await
        .expect("two ready jobs must receive the same due timestamp");
    let oldest_id: i64 = query_scalar(
        "select id from post_comment_jobs where id = any($1) order by next_attempt_at, id limit 1",
    )
    .bind(vec![first_id, second_id])
    .fetch_one(pool)
    .await
    .expect("oldest ready fixture must exist");
    let expected_unlocked_id = if oldest_id == first_id {
        second_id
    } else {
        first_id
    };

    let mut owner = pool
        .begin()
        .await
        .expect("row-lock owner transaction must start");
    let locked_id: i64 = query_scalar("select id from post_comment_jobs where id = $1 for update")
        .bind(oldest_id)
        .fetch_one(&mut *owner)
        .await
        .expect("oldest ready row must be locked by the test transaction");
    assert_eq!(locked_id, oldest_id);

    let claim_pool = pool.clone();
    let claim = tokio::spawn(async move { claim_next_post_comment_job(&claim_pool).await });
    // Poll PostgreSQL's actual wait state. The short sleeps only pace these
    // observations; a timeout is a liveness guard and is never treated as
    // evidence that the competing worker is blocked on this lock.
    let observed_lock_wait = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if claim.is_finished() {
                return Ok::<bool, sqlx::Error>(false);
            }
            let waiting_on_row_lock: bool = query_scalar(
                "select exists(select 1 from pg_stat_activity where datname = current_database() and wait_event_type = 'Lock' and query ilike '%with expired_sends as%')",
            )
            .fetch_one(pool)
            .await?;
            if waiting_on_row_lock {
                return Ok::<bool, sqlx::Error>(true);
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;

    owner
        .commit()
        .await
        .expect("test row lock must be released cleanly");
    query("delete from post_comment_jobs where id = any($1)")
        .bind(vec![first_id, second_id])
        .execute(pool)
        .await
        .expect("synthetic locked-claim fixtures must be removed");

    let claim_result = claim
        .await
        .expect("claim task must complete after the test releases its lock");
    query("delete from post_comment_jobs where id = any($1)")
        .bind(vec![first_id, second_id])
        .execute(pool)
        .await
        .expect("synthetic locked-claim fixtures must be removed");
    let observed_lock_wait = observed_lock_wait
        .expect("claim lock-state observation must complete within the liveness bound")
        .expect("PostgreSQL lock-state query must succeed");
    assert!(
        !observed_lock_wait,
        "claim query waited on a row another worker already locked"
    );
    let claimed = claim_result
        .expect("concurrent claim query must succeed")
        .expect("second ready fixture must remain claimable");
    assert_eq!(claimed.id, expected_unlocked_id);
    assert_eq!(claimed.attempts, 1);
}

async fn assert_comment_reconciliation_requires_operator_claim(pool: &PgPool) {
    let unknown_id = create_job(pool, 9_400_301).await;
    query("update post_comment_jobs set status = 'delivery_unknown', error_kind = 'delivery_unknown' where id = $1")
        .bind(unknown_id)
        .execute(pool).await.expect("ambiguous fixture must be created");
    assert!(
        claim_next_post_comment_job(pool)
            .await
            .expect("normal claim must execute")
            .is_none(),
        "normal worker must never automatically claim delivery_unknown"
    );

    let audit = OperatorAuditParams {
        actor: "postgres-test",
        reason: "confirmed delivery reconciliation",
    };
    assert_eq!(
        mark_delivery_unknown_post_comment_delivered(pool, unknown_id, 9_400_401, audit)
            .await
            .expect("operator delivered transition must execute"),
        CasResult::Applied
    );
    let delivered: (String, Option<i32>, i64) = query_as(
        "select status, bot_comment_message_id, (select count(*) from post_comment_job_operator_audit where post_comment_job_id = $1 and action = 'mark_delivered') from post_comment_jobs where id = $1",
    ).bind(unknown_id).fetch_one(pool).await.expect("delivered reconciliation must persist");
    assert_eq!(delivered, ("sent".to_string(), Some(9_400_401), 1));

    let retry_id = create_job(pool, 9_400_302).await;
    query("update post_comment_jobs set status = 'delivery_unknown', error_kind = 'delivery_unknown' where id = $1")
        .bind(retry_id).execute(pool).await.expect("retry fixture must be ambiguous");
    let retry = claim_delivery_unknown_post_comment_for_operator_retry(
        pool,
        retry_id,
        OperatorAuditParams {
            actor: "postgres-test",
            reason: "manual duplicate-risk retry",
        },
    )
    .await
    .expect("operator retry claim must execute")
    .expect("exact ambiguous job must be claimed");
    assert!(retry.operator_retry_only);
    assert!(
        claim_next_post_comment_job(pool)
            .await
            .expect("normal claim after operator claim must execute")
            .is_none(),
        "operator retry processing lease must remain outside automatic worker"
    );
    query(
        "update post_comment_jobs set lease_expires_at = now() - interval '1 second' where id = $1",
    )
    .bind(retry.id)
    .execute(pool)
    .await
    .expect("operator retry processing lease must be expirable");
    let recovered_retry = claim_next_post_comment_job(pool)
        .await
        .expect("expired operator retry must be safely recoverable before send")
        .expect("operator retry must be reclaimed after expiry");
    assert!(recovered_retry.operator_retry_only);
    assert!(recovered_retry.attempts > retry.attempts);
    assert_eq!(
        mark_operator_retry_post_comment_terminal_failed(
            pool,
            &recovered_retry,
            CommentErrorKind::Transient,
        )
        .await
        .expect("operator retry failure must execute"),
        CasResult::Applied
    );
    assert_job_state(pool, retry_id, "failed", Some("transient"), false).await;
    let retry_failure: (bool, i64) = query_as(
        "select operator_retry_only, (select count(*) from post_comment_job_operator_audit where post_comment_job_id = $1 and action = 'retry' and resulting_status = 'failed') from post_comment_jobs where id = $1",
    )
    .bind(retry_id)
    .fetch_one(pool)
    .await
    .expect("operator retry failure must clear its flag and persist an outcome audit");
    assert_eq!(retry_failure, (false, 1));

    let sent_id = create_job(pool, 9_400_304).await;
    query("update post_comment_jobs set status = 'delivery_unknown', error_kind = 'delivery_unknown' where id = $1")
        .bind(sent_id)
        .execute(pool)
        .await
        .expect("sent retry fixture must be ambiguous");
    let sent_retry = claim_delivery_unknown_post_comment_for_operator_retry(
        pool,
        sent_id,
        OperatorAuditParams {
            actor: "postgres-test",
            reason: "manual retry expected to send",
        },
    )
    .await
    .expect("operator sent retry claim must execute")
    .expect("ambiguous sent retry must be claimed");
    assert_eq!(
        begin_post_comment_delivery(pool, &sent_retry)
            .await
            .unwrap(),
        CasResult::Applied
    );
    assert_eq!(
        finalize_test_comment(pool, &sent_retry, 9_400_404).await,
        CasResult::Applied
    );
    let retry_success: (String, bool, i64) = query_as(
        "select status, operator_retry_only, (select count(*) from post_comment_job_operator_audit where post_comment_job_id = $1 and action = 'retry' and resulting_status = 'sent') from post_comment_jobs where id = $1",
    )
    .bind(sent_id)
    .fetch_one(pool)
    .await
    .expect("operator retry success must clear its flag and persist an outcome audit");
    assert_eq!(retry_success, ("sent".to_string(), false, 1));

    let unknown_retry_id = create_job(pool, 9_400_305).await;
    query("update post_comment_jobs set status = 'delivery_unknown', error_kind = 'delivery_unknown' where id = $1")
        .bind(unknown_retry_id)
        .execute(pool)
        .await
        .expect("unknown retry fixture must be ambiguous");
    let unknown_retry = claim_delivery_unknown_post_comment_for_operator_retry(
        pool,
        unknown_retry_id,
        OperatorAuditParams {
            actor: "postgres-test",
            reason: "manual retry may remain ambiguous",
        },
    )
    .await
    .expect("operator unknown retry claim must execute")
    .expect("ambiguous unknown retry must be claimed");
    assert_eq!(
        begin_post_comment_delivery(pool, &unknown_retry)
            .await
            .unwrap(),
        CasResult::Applied
    );
    assert_eq!(
        mark_post_comment_delivery_unknown(pool, &unknown_retry)
            .await
            .expect("operator retry ambiguity finalizer must execute"),
        CasResult::Applied
    );
    let retry_unknown: (String, bool, i64) = query_as(
        "select status, operator_retry_only, (select count(*) from post_comment_job_operator_audit where post_comment_job_id = $1 and action = 'retry' and resulting_status = 'delivery_unknown') from post_comment_jobs where id = $1",
    )
    .bind(unknown_retry_id)
    .fetch_one(pool)
    .await
    .expect("operator retry ambiguity must retain its flag and persist an outcome audit");
    assert_eq!(retry_unknown, ("delivery_unknown".to_string(), true, 1));

    let expired_send_id = create_job(pool, 9_400_306).await;
    query("update post_comment_jobs set status = 'delivery_unknown', error_kind = 'delivery_unknown' where id = $1")
        .bind(expired_send_id)
        .execute(pool)
        .await
        .expect("expired send retry fixture must be ambiguous");
    let expired_send_retry = claim_delivery_unknown_post_comment_for_operator_retry(
        pool,
        expired_send_id,
        OperatorAuditParams {
            actor: "postgres-test",
            reason: "manual retry whose send lease expires",
        },
    )
    .await
    .expect("operator expired-send retry claim must execute")
    .expect("ambiguous expired-send retry must be claimed");
    assert_eq!(
        begin_post_comment_delivery(pool, &expired_send_retry)
            .await
            .expect("operator retry must enter sending"),
        CasResult::Applied
    );
    query(
        "update post_comment_jobs set lease_expires_at = now() - interval '1 second' where id = $1",
    )
    .bind(expired_send_id)
    .execute(pool)
    .await
    .expect("operator retry sending lease must expire");
    assert!(
        claim_next_post_comment_job(pool)
            .await
            .expect("normal claim must expire sending operator retry")
            .is_none(),
        "expired sending operator retry must become delivery_unknown rather than be reclaimed"
    );
    let expired_send_outcome: (String, Option<String>, bool, i64) = query_as(
        "select status, error_kind, operator_retry_only, (select count(*) from post_comment_job_operator_audit where post_comment_job_id = $1 and action = 'retry' and previous_status = 'sending' and resulting_status = 'delivery_unknown') from post_comment_jobs where id = $1",
    )
    .bind(expired_send_id)
    .fetch_one(pool)
    .await
    .expect("expired sending operator retry must persist one outcome audit");
    assert_eq!(
        expired_send_outcome,
        (
            "delivery_unknown".to_string(),
            Some("delivery_unknown".to_string()),
            true,
            1
        )
    );

    let failed_id = create_job(pool, 9_400_303).await;
    query("update post_comment_jobs set status = 'delivery_unknown', error_kind = 'delivery_unknown' where id = $1")
        .bind(failed_id).execute(pool).await.expect("failed fixture must be ambiguous");
    assert_eq!(
        mark_delivery_unknown_post_comment_failed(
            pool,
            failed_id,
            OperatorAuditParams {
                actor: "postgres-test",
                reason: "confirmed not delivered"
            }
        )
        .await
        .expect("operator failed transition must execute"),
        CasResult::Applied
    );
    assert_job_state(
        pool,
        failed_id,
        "failed",
        Some("operator_marked_failed"),
        false,
    )
    .await;
}

async fn assert_comment_finalization_rolls_back_on_database_error(pool: &PgPool) {
    let job = claim_created_job(pool, 9_400_101).await;
    assert_eq!(
        begin_post_comment_delivery(pool, &job)
            .await
            .expect("delivery transition must execute"),
        CasResult::Applied
    );

    let send_port = AcknowledgingSendPort::new();
    let send_result = send_port
        .send_html_reply(
            ChatId(job.discussion_chat_id),
            MessageId(job.discussion_message_id),
            "test comment".to_owned(),
        )
        .await;
    assert!(matches!(send_result, DeliveryEffect::Confirmed(_)));
    assert_eq!(
        send_port.calls(),
        1,
        "fake Telegram accepted exactly one send"
    );

    query("drop trigger if exists post_comment_history_failure_trigger on post_history_entries")
        .execute(pool)
        .await
        .expect("previous test trigger must be removable");
    query("drop function if exists post_comment_history_failure()")
        .execute(pool)
        .await
        .expect("previous test trigger function must be removable");
    query(
        r#"
        create function post_comment_history_failure()
        returns trigger
        language plpgsql
        as $$
        begin
            raise exception 'forced post history persistence failure';
        end;
        $$
        "#,
    )
    .execute(pool)
    .await
    .expect("failure trigger function must be created");
    query(
        r#"
        create trigger post_comment_history_failure_trigger
        before insert on post_history_entries
        for each row execute function post_comment_history_failure()
        "#,
    )
    .execute(pool)
    .await
    .expect("failure trigger must be created");

    let attempts = serde_json::json!([]);
    let result = finalize_post_comment_sent(
        pool,
        &job,
        FinalizePostCommentSent {
            bot_comment_message_id: 9_400_201,
            generation: LlmGenerationInsert {
                job_id: job.id,
                provider: "test",
                model: "test",
                prompt: "test prompt",
                image_used: false,
                response: "test comment",
                final_html: "test comment",
                attempts: &attempts,
                used_search_result_id: None,
                used_chat_message_ids: &[],
            },
            history_used_search_result: None,
            source_channel_id: job.source_channel_id,
            source_message_id: job.source_message_id,
            cleaned_post_text: &job.cleaned_post_text,
            bot_comment: "test comment",
        },
    )
    .await;

    query("drop trigger post_comment_history_failure_trigger on post_history_entries")
        .execute(pool)
        .await
        .expect("failure trigger must be cleaned up");
    query("drop function post_comment_history_failure()")
        .execute(pool)
        .await
        .expect("failure trigger function must be cleaned up");

    assert!(
        result.is_err(),
        "a true database persistence failure must fail finalization"
    );
    let status: String = query_scalar("select status from post_comment_jobs where id = $1")
        .bind(job.id)
        .fetch_one(pool)
        .await
        .expect("sending job must remain queryable after rollback");
    assert_eq!(status, "sending");

    query(
        "update post_comment_jobs set lease_expires_at = now() - interval '1 second' where id = $1",
    )
    .bind(job.id)
    .execute(pool)
    .await
    .expect("delivery lease can be expired after the simulated acknowledgement");
    assert!(
        claim_next_post_comment_job(pool)
            .await
            .expect("expired sending recovery must execute")
            .is_none(),
        "an acknowledged send whose finalization rolled back must not be reclaimed for sending"
    );
    assert_eq!(
        send_port.calls(),
        1,
        "the failed DB finalization must not resend"
    );
    let recovered_status: String =
        query_scalar("select status from post_comment_jobs where id = $1")
            .bind(job.id)
            .fetch_one(pool)
            .await
            .expect("expired acknowledged job must remain queryable");
    assert_eq!(recovered_status, "delivery_unknown");
}

async fn assert_comment_finalization_is_idempotent_when_audit_rows_exist(pool: &PgPool) {
    let job = claim_created_job(pool, 9_400_102).await;
    assert_eq!(
        begin_post_comment_delivery(pool, &job)
            .await
            .expect("delivery transition must execute"),
        CasResult::Applied
    );
    query(
        r#"
        insert into llm_generations
            (post_comment_job_id, provider, model, prompt, image_used, response, final_html)
        values ($1, 'preexisting', 'test', 'test prompt', false, 'test comment', 'test comment')
        "#,
    )
    .bind(job.id)
    .execute(pool)
    .await
    .expect("matching preexisting generation must be inserted");
    query(
        r#"
        insert into post_history_entries
            (post_comment_job_id, source_channel_id, source_message_id, post_text, bot_comment)
        values ($1, $2, $3, 'Тестовый пост', 'test comment')
        "#,
    )
    .bind(job.id)
    .bind(job.source_channel_id)
    .bind(job.source_message_id)
    .execute(pool)
    .await
    .expect("matching preexisting history row must be inserted");

    assert_eq!(
        finalize_test_comment(pool, &job, 9_400_202).await,
        CasResult::Applied
    );
    let state: (String, i64, i64) = query_as(
        r#"
        select j.status,
               (select count(*) from llm_generations where post_comment_job_id = j.id),
               (select count(*) from post_history_entries where post_comment_job_id = j.id)
        from post_comment_jobs j
        where j.id = $1
        "#,
    )
    .bind(job.id)
    .fetch_one(pool)
    .await
    .expect("idempotently finalized job must be queryable");
    assert_eq!(state, ("sent".to_string(), 1, 1));
}

async fn claim_created_job(
    pool: &PgPool,
    sequence: i32,
) -> tg_ai_bot_teloxide::features::first_comment::repo::PostCommentJob {
    let id = create_job(pool, sequence).await;
    let job = claim_next_post_comment_job(pool)
        .await
        .expect("claim must succeed")
        .expect("created job must be claimable");
    assert_eq!(job.id, id);
    job
}

async fn finalize_test_comment(
    pool: &PgPool,
    job: &tg_ai_bot_teloxide::features::first_comment::repo::PostCommentJob,
    message_id: i32,
) -> CasResult {
    let attempts = serde_json::json!([]);
    finalize_post_comment_sent(
        pool,
        job,
        FinalizePostCommentSent {
            bot_comment_message_id: message_id,
            generation: LlmGenerationInsert {
                job_id: job.id,
                provider: "test",
                model: "test",
                prompt: "test prompt",
                image_used: false,
                response: "test comment",
                final_html: "test comment",
                attempts: &attempts,
                used_search_result_id: None,
                used_chat_message_ids: &[],
            },
            history_used_search_result: None,
            source_channel_id: job.source_channel_id,
            source_message_id: job.source_message_id,
            cleaned_post_text: &job.cleaned_post_text,
            bot_comment: "test comment",
        },
    )
    .await
    .expect("confirmed send finalization must execute")
}

async fn create_job(pool: &PgPool, sequence: i32) -> i64 {
    create_post_comment_job(
        pool,
        CreatePostCommentJobParams {
            discussion_chat_id: -1001932061163,
            discussion_message_id: sequence,
            source_channel_id: -1001575496091,
            source_message_id: sequence,
            cleaned_post_text: "Тестовый пост",
            image_file_id: None,
            image_file_unique_id: None,
        },
    )
    .await
    .expect("job insert must succeed")
    .expect("unique test job must be inserted")
}

async fn make_ready_for_retry(pool: &PgPool, job_id: i64) {
    query(
        "update post_comment_jobs set next_attempt_at = now() - interval '1 second' where id = $1",
    )
    .bind(job_id)
    .execute(pool)
    .await
    .expect("retry scheduling setup must succeed");
}

async fn assert_job_state(
    pool: &PgPool,
    job_id: i64,
    expected_status: &str,
    expected_error_kind: Option<&str>,
    expected_next_attempt_is_future: bool,
) {
    let (status, error_kind, next_attempt_is_future): (String, Option<String>, bool) = query_as(
        "select status, error_kind, next_attempt_at > now() from post_comment_jobs where id = $1",
    )
    .bind(job_id)
    .fetch_one(pool)
    .await
    .expect("job state must exist");

    assert_eq!(status, expected_status);
    assert_eq!(error_kind.as_deref(), expected_error_kind);
    assert_eq!(next_attempt_is_future, expected_next_attempt_is_future);
}

async fn assert_label_writer_roundtrip(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    const USER_ID: i64 = 9_000_013;
    query("insert into telegram_chat_users (chat_id, telegram_user_id) values ($1, $2)")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("label fixture user must exist");
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, 501, $2, 'fixture promo')")
        .bind(CHAT_ID)
        .bind(USER_ID)
        .execute(pool)
        .await
        .expect("label fixture message must exist");
    record_spam(
        pool,
        CHAT_ID,
        USER_ID,
        &SpamLabel {
            subtype: "promo_dm_bait".to_string(),
            source: LabelSource::OwnerReview,
            reason: "fixture".to_string(),
            evidence: serde_json::json!({"fixture": true}),
            operator_id: Some(1),
        },
        false,
    )
    .await
    .expect("spam label must record");
    let flagged: (bool, i32, Option<String>) = query_as(
        "select is_spammer, spam_score, spam_type from telegram_chat_users where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("flagged user must exist");
    assert_eq!(flagged, (true, 100, Some("promo_dm_bait".to_string())));
    let stamped: i64 = query_scalar(
        "select count(*) from telegram_messages where chat_id = $1 and user_id = $2 and spam_marked_at is not null",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("stamp count must exist");
    assert_eq!(stamped, 1);
    let events: i64 = query_scalar(
        "select count(*) from spam_label_events where chat_id = $1 and telegram_user_id = $2 and label = 'spam'",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("spam events must exist");
    assert_eq!(events, 1);
    record_not_spam(
        pool,
        CHAT_ID,
        USER_ID,
        "fixture correction",
        &serde_json::json!({"fixture": true}),
        Some(1),
    )
    .await
    .expect("not-spam label must record");
    let cleared: (bool, i32) = query_as(
        "select is_spammer, spam_score from telegram_chat_users where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("cleared user must exist");
    assert_eq!(cleared, (false, 0));
    let ham_events: i64 = query_scalar(
        "select count(*) from spam_label_events where chat_id = $1 and telegram_user_id = $2 and label = 'not_spam'",
    )
    .bind(CHAT_ID)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .expect("ham events must exist");
    assert_eq!(ham_events, 1);
    let journal = read_journal(pool, CHAT_ID, Some(USER_ID), 10)
        .await
        .expect("journal must read");
    assert_eq!(journal.len(), 2);
    assert!(journal.iter().any(|entry| entry.kind == "label:spam"));
    assert!(journal.iter().any(|entry| entry.kind == "label:not_spam"));
}

async fn assert_system_spam_label_transition(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .subsec_nanos() as i64;
    let user_id = 9_000_000_000 + suffix;
    let message_id = 9000 + suffix as i32;
    query("insert into telegram_chat_users (chat_id, telegram_user_id) values ($1, $2)")
        .bind(CHAT_ID)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("system-label fixture user must exist");
    query("insert into telegram_messages (chat_id, message_id, user_id, text) values ($1, $2, $3, 'fixture money offer')")
        .bind(CHAT_ID)
        .bind(message_id)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("system-label fixture message must exist");
    query("insert into telegram_user_profiles (telegram_user_id, profile_photo_file_id, profile_photo_file_unique_id) values ($1, 'system-avatar-file', 'system-avatar-unique')")
        .bind(user_id)
        .execute(pool)
        .await
        .expect("system-label avatar fixture must exist");

    record_spam(
        pool,
        CHAT_ID,
        user_id,
        &SpamLabel {
            subtype: "money_dm_bait".to_string(),
            source: LabelSource::System,
            reason: "deterministic campaign fixture".to_string(),
            evidence: serde_json::json!({
                "rule": "fresh_money_work_private_contact",
                "rule_version": "new-user-campaign-v2"
            }),
            operator_id: None,
        },
        true,
    )
    .await
    .expect("deterministic system label must be recorded");

    let state: (bool, i32, Option<String>) = query_as(
        "select is_spammer, spam_score, spam_type from telegram_chat_users where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("system-labeled user must exist");
    assert_eq!(state, (true, 100, Some("money_dm_bait".to_string())));

    let event: (String, Option<i64>, serde_json::Value) = query_as(
        "select source, operator_telegram_user_id, evidence from spam_label_events where chat_id = $1 and telegram_user_id = $2 and label = 'spam' order by id desc limit 1",
    )
    .bind(CHAT_ID)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("system spam label event must exist");
    assert_eq!(event.0, "system");
    assert_eq!(event.1, None);
    assert_eq!(event.2["rule_version"], "new-user-campaign-v2");

    let stamped: (i64, Option<String>) = query_as(
        "select count(*), min(spam_source) from telegram_messages where chat_id = $1 and user_id = $2 and spam_marked_at is not null",
    )
    .bind(CHAT_ID)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("system label must stamp its evidence message");
    assert_eq!(stamped, (1, Some("system_automatic".to_string())));

    let avatar_rows: i64 = query_scalar(
        "select count(*) from spammer_avatar_embeddings where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("system labels must not enter the confirmed avatar dataset");
    assert_eq!(avatar_rows, 0);

    record_not_spam(
        pool,
        CHAT_ID,
        user_id,
        "system-label fixture cleanup",
        &serde_json::json!({"fixture": true}),
        Some(1),
    )
    .await
    .expect("system-label fixture must be cleanable");
    let remaining_marks: i64 = query_scalar(
        "select count(*) from telegram_messages where chat_id = $1 and user_id = $2 and spam_marked_at is not null",
    )
    .bind(CHAT_ID)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("not-spam decision must remove system-only template marks");
    assert_eq!(remaining_marks, 0);
    query("delete from spam_label_events where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("system-label fixture events must be removable");
    query("delete from telegram_messages where chat_id = $1 and user_id = $2")
        .bind(CHAT_ID)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("system-label fixture messages must be removable");
    query("delete from telegram_user_profiles where telegram_user_id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .expect("system-label fixture profile must be removable");
    query("delete from telegram_chat_users where chat_id = $1 and telegram_user_id = $2")
        .bind(CHAT_ID)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("system-label fixture user must be removable");
}

async fn assert_spammer_avatar_embedding_label_gate(pool: &PgPool) {
    const CHAT_ID: i64 = -1001932061163;
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after unix epoch")
        .subsec_nanos() as i64;
    let enabled_user_id = 9_500_000_000 + suffix;
    let disabled_user_id = enabled_user_id + 1;
    for user_id in [enabled_user_id, disabled_user_id] {
        query("insert into telegram_chat_users (chat_id, telegram_user_id) values ($1, $2)")
            .bind(CHAT_ID)
            .bind(user_id)
            .execute(pool)
            .await
            .expect("avatar dataset fixture user must be insertable");
        query(
            "insert into telegram_user_profiles (telegram_user_id, profile_photo_file_id, profile_photo_file_unique_id) values ($1, $2, $3)",
        )
        .bind(user_id)
        .bind(format!("downloadable-file-{user_id}"))
        .bind(format!("unique-file-{user_id}"))
        .execute(pool)
        .await
        .expect("avatar dataset fixture profile must be insertable");
    }

    record_spam(
        pool,
        CHAT_ID,
        enabled_user_id,
        &SpamLabel {
            subtype: "fixture_manual_spam".to_string(),
            source: LabelSource::OwnerReview,
            reason: "avatar dataset gate fixture".to_string(),
            evidence: serde_json::json!({"fixture": true}),
            operator_id: Some(1),
        },
        true,
    )
    .await
    .expect("enabled avatar dataset should enqueue a manually confirmed spammer");
    let queued: (String, String, String) = query_as(
        "select status, avatar_file_id, avatar_file_unique_id from spammer_avatar_embeddings where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(enabled_user_id)
    .fetch_one(pool)
    .await
    .expect("manual spam confirmation must enqueue its cached avatar");
    assert_eq!(
        queued,
        (
            "pending".to_string(),
            format!("downloadable-file-{enabled_user_id}"),
            format!("unique-file-{enabled_user_id}"),
        )
    );

    record_spam(
        pool,
        CHAT_ID,
        disabled_user_id,
        &SpamLabel {
            subtype: "fixture_manual_spam".to_string(),
            source: LabelSource::OwnerReview,
            reason: "avatar dataset disabled fixture".to_string(),
            evidence: serde_json::json!({"fixture": true}),
            operator_id: Some(1),
        },
        false,
    )
    .await
    .expect("disabled avatar dataset should not affect manual labels");
    let disabled_count: i64 = query_scalar(
        "select count(*) from spammer_avatar_embeddings where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(disabled_user_id)
    .fetch_one(pool)
    .await
    .expect("disabled avatar dataset query must succeed");
    assert_eq!(disabled_count, 0);

    for user_id in [enabled_user_id, disabled_user_id] {
        record_not_spam(
            pool,
            CHAT_ID,
            user_id,
            "avatar dataset gate fixture cleanup",
            &serde_json::json!({"fixture": true}),
            Some(1),
        )
        .await
        .expect("removing a spam label must succeed");
    }
    let removed_count: i64 = query_scalar(
        "select count(*) from spammer_avatar_embeddings where chat_id = $1 and telegram_user_id = $2",
    )
    .bind(CHAT_ID)
    .bind(enabled_user_id)
    .fetch_one(pool)
    .await
    .expect("avatar dataset removal query must succeed");
    assert_eq!(removed_count, 0);

    query("delete from spam_label_events where chat_id = $1 and telegram_user_id in ($2, $3)")
        .bind(CHAT_ID)
        .bind(enabled_user_id)
        .bind(disabled_user_id)
        .execute(pool)
        .await
        .expect("avatar dataset fixture events must be removable");
    query("delete from telegram_chat_users where chat_id = $1 and telegram_user_id in ($2, $3)")
        .bind(CHAT_ID)
        .bind(enabled_user_id)
        .bind(disabled_user_id)
        .execute(pool)
        .await
        .expect("avatar dataset fixture users must be removable");
    query("delete from telegram_user_profiles where telegram_user_id in ($1, $2)")
        .bind(enabled_user_id)
        .bind(disabled_user_id)
        .execute(pool)
        .await
        .expect("avatar dataset fixture profiles must be removable");
}
