use chrono::{Duration, Utc};
use sqlx::PgPool;
use std::sync::atomic::{AtomicI32, Ordering};
use tg_ai_bot_teloxide::features::manual_moderation::{
    ActionPreparation, BatchClaim, PgModerationStore, UndoClaim, WarningSelection, add_warning,
    claim_batch, claim_restriction_revokes_batch, claim_undo_action, create_batch,
    create_batch_with_request, execute_warn_batch, finish_batch, finish_undo, latest_batch,
    list_actions, lock_automatic_restriction_restore, mark_action_failed, mark_action_succeeded,
    prepare_action, prepare_actions_batch, recover_expired_batch_actions, revoke_warnings,
    start_prepared_action, start_undo_operation,
    types::{BatchRequestSnapshot, BatchTarget, CommandKind},
};

const CHAT_ID: i64 = -1001932061163;
static MESSAGE_ID: AtomicI32 = AtomicI32::new(1_400_000_000);

#[tokio::test]
#[ignore = "run against the disposable local test database"]
async fn warning_threshold_escalates_once_and_failed_replacement_keeps_existing_restriction() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must point to the disposable test database");
    let pool = PgPool::connect(&database_url)
        .await
        .expect("test PostgreSQL must be reachable");
    let user_id = Utc::now().timestamp_micros() + 2_000_000_000;
    let actor_id = user_id + 1;
    let mut batch_ids = Vec::new();

    for warning_number in 1..=3 {
        let batch = create_batch(
            &pool,
            CHAT_ID,
            actor_id,
            MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
            "warn",
        )
        .await
        .expect("warning batch must be recorded");
        batch_ids.push(batch.id);
        let warning = add_warning(
            &pool,
            batch.id,
            CHAT_ID,
            user_id,
            actor_id,
            std::time::Duration::from_secs(30 * 24 * 60 * 60),
            None,
        )
        .await
        .expect("warning must be appended");
        assert_eq!(warning.active_count, warning_number);
        assert_eq!(warning.should_escalate, warning_number == 3);

        if warning.should_escalate {
            let action_id = prepare_action(
                &pool,
                ActionPreparation {
                    batch_id: batch.id,
                    chat_id: CHAT_ID,
                    target_user_id: user_id,
                    actor_user_id: actor_id,
                    action: "auto_mute",
                    reason: Some("автоматически: три активных предупреждения"),
                    expires_at: Some(Utc::now() + Duration::days(5)),
                    automatic: true,
                },
            )
            .await
            .expect("automatic mute must be claimable")
            .expect("automatic mute is required exactly at threshold");
            mark_action_succeeded(&pool, action_id)
                .await
                .expect("automatic mute must become active");
        }
    }

    let fourth_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "warn",
    )
    .await
    .expect("fourth warning batch must be recorded");
    batch_ids.push(fourth_batch.id);
    let fourth = add_warning(
        &pool,
        fourth_batch.id,
        CHAT_ID,
        user_id,
        actor_id,
        std::time::Duration::from_secs(30 * 24 * 60 * 60),
        None,
    )
    .await
    .expect("fourth warning must be appended");
    assert_eq!(fourth.active_count, 4);
    assert!(
        !fourth.should_escalate,
        "an active five-day mute is not extended by later warns"
    );

    let restrictions = list_actions(&pool, CHAT_ID, Some(user_id), 20)
        .await
        .expect("moderation history must be queryable");
    assert_eq!(
        restrictions
            .iter()
            .filter(|action| action.action == "auto_mute" && action.status == "applied")
            .count(),
        1
    );

    let replacement_user_id = user_id + 10;
    let mute_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "mute",
    )
    .await
    .expect("mute batch must be recorded");
    batch_ids.push(mute_batch.id);
    let mute_action_id = prepare_action(
        &pool,
        ActionPreparation {
            batch_id: mute_batch.id,
            chat_id: CHAT_ID,
            target_user_id: replacement_user_id,
            actor_user_id: actor_id,
            action: "mute",
            reason: None,
            expires_at: Some(Utc::now() + Duration::days(1)),
            automatic: false,
        },
    )
    .await
    .expect("mute must be claimable")
    .expect("mute action must be created");
    mark_action_succeeded(&pool, mute_action_id)
        .await
        .expect("mute must become active");

    let ban_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "ban",
    )
    .await
    .expect("ban batch must be recorded");
    batch_ids.push(ban_batch.id);
    let ban_action_id = prepare_action(
        &pool,
        ActionPreparation {
            batch_id: ban_batch.id,
            chat_id: CHAT_ID,
            target_user_id: replacement_user_id,
            actor_user_id: actor_id,
            action: "ban",
            reason: None,
            expires_at: None,
            automatic: false,
        },
    )
    .await
    .expect("ban must be claimable");
    let Some(ban_action_id) = ban_action_id else {
        panic!("ban action must be created")
    };
    mark_action_failed(&pool, ban_action_id, false, "simulated API rejection")
        .await
        .expect("ban failure must be recorded");

    let replacement_history = list_actions(&pool, CHAT_ID, Some(replacement_user_id), 20)
        .await
        .expect("replacement history must be queryable");
    assert!(
        replacement_history
            .iter()
            .any(|action| action.id == mute_action_id && action.status == "applied")
    );
    assert!(
        replacement_history
            .iter()
            .any(|action| action.id == ban_action_id && action.status == "failed")
    );

    let undo_user_id = user_id + 20;
    let warning_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "warn",
    )
    .await
    .expect("warning batch must be recorded");
    batch_ids.push(warning_batch.id);
    let warning = add_warning(
        &pool,
        warning_batch.id,
        CHAT_ID,
        undo_user_id,
        actor_id,
        std::time::Duration::from_secs(30 * 24 * 60 * 60),
        None,
    )
    .await
    .expect("warning must be appended");
    let unwarn_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "unwarn",
    )
    .await
    .expect("unwarn batch must be recorded");
    batch_ids.push(unwarn_batch.id);
    assert_eq!(
        revoke_warnings(
            &pool,
            unwarn_batch.id,
            CHAT_ID,
            undo_user_id,
            actor_id,
            WarningSelection::Latest,
            None,
        )
        .await
        .expect("warning must be revocable"),
        [warning.action_id]
    );
    assert_eq!(
        latest_batch(&pool, CHAT_ID, actor_id)
            .await
            .expect("latest batch must be queryable"),
        Some(unwarn_batch.id)
    );
    let undo_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "undo",
    )
    .await
    .expect("undo batch must be recorded");
    batch_ids.push(undo_batch.id);
    assert_eq!(
        claim_undo_action(
            &pool,
            undo_batch.id,
            unwarn_batch.id,
            warning.action_id,
            actor_id,
        )
        .await
        .expect("undo must restore the warning"),
        UndoClaim::WarningRestored
    );
    assert_eq!(
        claim_undo_action(
            &pool,
            undo_batch.id,
            unwarn_batch.id,
            warning.action_id,
            actor_id,
        )
        .await
        .expect("repeated undo must be safe"),
        UndoClaim::Conflict
    );

    cleanup(
        &pool,
        &[user_id, replacement_user_id, undo_user_id],
        &batch_ids,
    )
    .await;
}

async fn cleanup(pool: &PgPool, user_ids: &[i64], batch_ids: &[i64]) {
    sqlx::query("delete from manual_moderation_events where batch_id = any($1)")
        .bind(batch_ids)
        .execute(pool)
        .await
        .expect("test events must be removed");
    sqlx::query("delete from manual_moderation_actions where batch_id = any($1)")
        .bind(batch_ids)
        .execute(pool)
        .await
        .expect("test actions must be removed");
    sqlx::query("delete from manual_moderation_batches where id = any($1)")
        .bind(batch_ids)
        .execute(pool)
        .await
        .expect("test batches must be removed");
    let _ = user_ids;
}

#[tokio::test]
#[ignore = "run against the disposable local test database"]
async fn concurrent_sanctions_for_one_target_are_serialized_by_postgres() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must point to the disposable test database");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(3)
        .connect(&database_url)
        .await
        .expect("test PostgreSQL must be reachable");
    let target_user_id = Utc::now().timestamp_micros() + 7_000_000_000;
    let actor_id = target_user_id + 1;
    let locked_target_id = target_user_id + 10;
    let locked_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "mute-lock-oracle",
    )
    .await
    .expect("advisory-lock fixture batch must be created");
    let mut lock_owner = pool
        .begin()
        .await
        .expect("advisory-lock owner transaction must start");
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text || ':' || $2::text, 0))")
        .bind(CHAT_ID)
        .bind(locked_target_id)
        .execute(&mut *lock_owner)
        .await
        .expect("test transaction must acquire the target advisory lock");
    let claimant_pool = pool.clone();
    let claimant = tokio::spawn(async move {
        prepare_action(
            &claimant_pool,
            ActionPreparation {
                batch_id: locked_batch.id,
                chat_id: CHAT_ID,
                target_user_id: locked_target_id,
                actor_user_id: actor_id,
                action: "mute",
                reason: Some("advisory lock oracle"),
                expires_at: Some(Utc::now() + Duration::days(1)),
                automatic: false,
            },
        )
        .await
    });
    let observed_target_lock = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if claimant.is_finished() {
                return Ok::<bool, sqlx::Error>(false);
            }
            let blocked: bool = sqlx::query_scalar(
                "select exists(select 1 from pg_stat_activity where datname=current_database() and wait_event_type='Lock' and query ilike '%pg_advisory_xact_lock%')",
            )
            .fetch_one(&pool)
            .await?;
            if blocked {
                return Ok::<bool, sqlx::Error>(true);
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    lock_owner
        .commit()
        .await
        .expect("target advisory lock must be released");
    let lock_claim_result = claimant
        .await
        .expect("action preparation must finish after releasing the lock");
    cleanup(&pool, &[locked_target_id], &[locked_batch.id]).await;
    let lock_claim = lock_claim_result
        .expect("action preparation must succeed after acquiring the lock")
        .expect("first action must be prepared");
    assert!(
        observed_target_lock
            .expect("lock observation must finish within liveness bound")
            .expect("PostgreSQL lock-state query must succeed"),
        "PostgreSQL must show the competing moderation transaction waiting on the target lock"
    );
    assert!(
        sqlx::query_scalar::<_, bool>(
            "select not exists(select 1 from manual_moderation_actions where id=$1)"
        )
        .bind(lock_claim)
        .fetch_one(&pool)
        .await
        .expect("advisory-lock fixture cleanup must complete")
    );

    let mute_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "mute",
    )
    .await
    .expect("first synthetic moderation batch must be created");
    let ban_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "ban",
    )
    .await
    .expect("second synthetic moderation batch must be created");
    let (mute, ban) = tokio::join!(
        prepare_action(
            &pool,
            ActionPreparation {
                batch_id: mute_batch.id,
                chat_id: CHAT_ID,
                target_user_id,
                actor_user_id: actor_id,
                action: "mute",
                reason: Some("synthetic race"),
                expires_at: Some(Utc::now() + Duration::days(1)),
                automatic: false,
            }
        ),
        prepare_action(
            &pool,
            ActionPreparation {
                batch_id: ban_batch.id,
                chat_id: CHAT_ID,
                target_user_id,
                actor_user_id: actor_id,
                action: "ban",
                reason: Some("synthetic race"),
                expires_at: None,
                automatic: false,
            }
        )
    );
    let outcomes = [mute, ban];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Ok(Some(_))))
            .count(),
        1,
        "the target advisory lock must let exactly one concurrent sanction prepare"
    );
    assert_eq!(
        outcomes.iter().filter(|outcome| outcome.is_err()).count(),
        1,
        "the second transaction must observe the first processing action"
    );
    let processing: i64 = sqlx::query_scalar(
        "select count(*) from manual_moderation_actions where chat_id=$1 and target_user_id=$2 and status='processing'",
    )
    .bind(CHAT_ID)
    .bind(target_user_id)
    .fetch_one(&pool)
    .await
    .expect("race result must be readable from PostgreSQL");
    assert_eq!(processing, 1);
    cleanup(&pool, &[target_user_id], &[mute_batch.id, ban_batch.id]).await;

    // Exercise the same transactional API with a single-connection pool. The
    // worker must not try to acquire a second connection while holding its tx.
    let single = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await
        .expect("single-connection test pool must connect");
    let single_target = target_user_id + 10;
    let single_batch = create_batch(
        &single,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "mute",
    )
    .await
    .expect("single-connection moderation batch must be created");
    let action_id = prepare_action(
        &single,
        ActionPreparation {
            batch_id: single_batch.id,
            chat_id: CHAT_ID,
            target_user_id: single_target,
            actor_user_id: actor_id,
            action: "mute",
            reason: Some("single connection"),
            expires_at: Some(Utc::now() + Duration::days(1)),
            automatic: false,
        },
    )
    .await
    .expect("single-connection action preparation must not deadlock")
    .expect("single-connection action must be prepared");
    cleanup(&single, &[single_target], &[single_batch.id]).await;
    assert!(
        sqlx::query_scalar::<_, bool>(
            "select not exists(select 1 from manual_moderation_actions where id=$1)"
        )
        .bind(action_id)
        .fetch_one(&single)
        .await
        .expect("single-connection fixture cleanup must complete")
    );
}

#[tokio::test]
#[ignore = "run against the disposable local test database"]
async fn moderation_batch_db_preflight_is_atomic_and_duplicate_updates_resume_safely() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must point to the disposable test database");
    let pool = PgPool::connect(&database_url)
        .await
        .expect("test PostgreSQL must be reachable");
    let user_id = Utc::now().timestamp_micros() + 3_000_000_000;
    let actor_id = user_id + 1;
    let first_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "mute",
    )
    .await
    .unwrap();
    let blocker_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "mute",
    )
    .await
    .unwrap();
    let warning_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "warn",
    )
    .await
    .unwrap();
    let recoverable_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "ban",
    )
    .await
    .unwrap();
    let mut batch_ids = vec![
        first_batch.id,
        blocker_batch.id,
        warning_batch.id,
        recoverable_batch.id,
    ];

    let blocker_id = prepare_action(
        &pool,
        ActionPreparation {
            batch_id: blocker_batch.id,
            chat_id: CHAT_ID,
            target_user_id: user_id + 1,
            actor_user_id: actor_id,
            action: "mute",
            reason: None,
            expires_at: Some(Utc::now() + Duration::days(1)),
            automatic: false,
        },
    )
    .await
    .unwrap()
    .unwrap();

    let batch_preflight = prepare_actions_batch(
        &pool,
        &[
            ActionPreparation {
                batch_id: first_batch.id,
                chat_id: CHAT_ID,
                target_user_id: user_id,
                actor_user_id: actor_id,
                action: "mute",
                reason: None,
                expires_at: Some(Utc::now() + Duration::days(1)),
                automatic: false,
            },
            ActionPreparation {
                batch_id: first_batch.id,
                chat_id: CHAT_ID,
                target_user_id: user_id + 1,
                actor_user_id: actor_id,
                action: "mute",
                reason: None,
                expires_at: Some(Utc::now() + Duration::days(1)),
                automatic: false,
            },
        ],
    )
    .await;
    assert!(
        batch_preflight.is_err(),
        "the conflicting second target rejects the full DB preflight"
    );
    let first_target_action_count: i64 = sqlx::query_scalar(
        "select count(*) from manual_moderation_actions where batch_id = $1 and target_user_id = $2",
    )
    .bind(first_batch.id)
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        first_target_action_count, 0,
        "transaction rollback must leave no first-target intent"
    );
    // Through the executor wrapper + Pg adapter (not the repo fn directly).
    let warn_store = PgModerationStore::new(pool.clone());
    assert!(
        execute_warn_batch(
            &warn_store,
            warning_batch.id,
            CHAT_ID,
            &[user_id, user_id + 1],
            actor_id,
            std::time::Duration::from_secs(30 * 24 * 60 * 60),
            None,
        )
        .await
        .is_err(),
        "a warning batch must reject every target before committing any warning"
    );
    let first_target_warning_count: i64 = sqlx::query_scalar(
        "select count(*) from manual_moderation_actions where batch_id = $1 and target_user_id = $2 and action = 'warn'",
    )
    .bind(warning_batch.id)
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(first_target_warning_count, 0);
    assert!(
        claim_restriction_revokes_batch(
            &pool,
            first_batch.id,
            CHAT_ID,
            &[user_id, user_id + 1],
            actor_id,
            "mute",
        )
        .await
        .is_err(),
        "unmute must claim every database target before any Telegram call"
    );

    mark_action_failed(&pool, blocker_id, false, "test cleanup")
        .await
        .unwrap();
    let request = BatchRequestSnapshot {
        kind: CommandKind::Ban,
        target_user_ids: vec![user_id + 2],
        targets: vec![BatchTarget::numeric(user_id + 2)],
        duration_seconds: None,
        reason: Some("retry snapshot".to_string()),
        warn_id: None,
        warn_all: false,
        limit: 20,
    };
    let saved_message_id = MESSAGE_ID.fetch_add(1, Ordering::Relaxed);
    let saved =
        create_batch_with_request(&pool, CHAT_ID, actor_id, saved_message_id, "ban", &request)
            .await
            .unwrap();
    batch_ids.push(saved.id);
    let retry =
        create_batch_with_request(&pool, CHAT_ID, actor_id, saved_message_id, "ban", &request)
            .await;
    let retry = retry.unwrap();
    assert_eq!(retry.id, saved.id);
    assert_eq!(retry.request.as_ref(), Some(&request));

    assert_eq!(
        claim_batch(&pool, saved.id).await.unwrap(),
        BatchClaim::Claimed
    );
    let prepared = prepare_actions_batch(
        &pool,
        &[ActionPreparation {
            batch_id: saved.id,
            chat_id: CHAT_ID,
            target_user_id: user_id + 2,
            actor_user_id: actor_id,
            action: "ban",
            reason: Some("retry snapshot"),
            expires_at: None,
            automatic: false,
        }],
    )
    .await
    .unwrap()
    .pop()
    .unwrap()
    .unwrap();
    assert_eq!(prepared.status, "pending");
    assert!(start_prepared_action(&pool, prepared.id).await.unwrap());
    sqlx::query("update manual_moderation_actions set processing_lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(prepared.id)
        .execute(&pool)
        .await
        .unwrap();
    recover_expired_batch_actions(&pool, saved.id)
        .await
        .unwrap();
    let uncertain_status: String =
        sqlx::query_scalar("select status from manual_moderation_actions where id = $1")
            .bind(prepared.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(uncertain_status, "unknown");
    assert!(
        !start_prepared_action(&pool, prepared.id).await.unwrap(),
        "unknown Telegram outcomes must never be replayed"
    );
    sqlx::query("update manual_moderation_batches set processing_lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(saved.id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        claim_batch(&pool, saved.id).await.unwrap(),
        BatchClaim::Claimed
    );
    assert_eq!(
        finish_batch(&pool, saved.id, "manual reconciliation required")
            .await
            .unwrap(),
        "unknown"
    );
    assert_eq!(
        claim_batch(&pool, saved.id).await.unwrap(),
        BatchClaim::Finished(Some("manual reconciliation required".to_string()))
    );

    assert_eq!(
        claim_batch(&pool, recoverable_batch.id).await.unwrap(),
        BatchClaim::Claimed
    );
    assert_eq!(
        claim_batch(&pool, recoverable_batch.id).await.unwrap(),
        BatchClaim::Busy
    );
    sqlx::query("update manual_moderation_batches set processing_lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(recoverable_batch.id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        claim_batch(&pool, recoverable_batch.id).await.unwrap(),
        BatchClaim::Claimed
    );

    cleanup(&pool, &[user_id, user_id + 1, user_id + 2], &batch_ids).await;
}

#[tokio::test]
#[ignore = "run against the disposable local test database"]
async fn captcha_restore_lock_serializes_manual_restriction_and_parallel_undo() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must point to the disposable test database");
    let pool = PgPool::connect(&database_url)
        .await
        .expect("test PostgreSQL must be reachable");
    let user_id = Utc::now().timestamp_micros() + 4_000_000_000;
    let actor_id = user_id + 1;
    let restore_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "captcha_restore_race",
    )
    .await
    .expect("captcha restore test batch must exist");

    // Captcha restore owns the same per-target transaction lock as manual
    // moderation. A manual restriction that starts during the Telegram effect
    // waits, then applies after captcha's passed state has committed.
    let mut captcha_tx = pool.begin().await.unwrap();
    assert!(
        !lock_automatic_restriction_restore(&mut captcha_tx, CHAT_ID, user_id)
            .await
            .unwrap()
    );
    let manual_pool = pool.clone();
    let manual_batch_id = restore_batch.id;
    let manual = tokio::spawn(async move {
        prepare_actions_batch(
            &manual_pool,
            &[ActionPreparation {
                batch_id: manual_batch_id,
                chat_id: CHAT_ID,
                target_user_id: user_id,
                actor_user_id: actor_id,
                action: "mute",
                reason: Some("manual race"),
                expires_at: Some(Utc::now() + Duration::days(1)),
                automatic: false,
            }],
        )
        .await
    });
    let lock_waiting = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                r#"with target_lock as (
                       select hashtextextended($1::text || ':' || $2::text, 0) as key
                   )
                   select exists (
                       select 1 from pg_locks l, target_lock k
                       where l.locktype = 'advisory' and not l.granted
                         and l.database = (select oid from pg_database where datname = current_database())
                         and l.classid = ((k.key >> 32) & 4294967295)::oid
                         and l.objid = (k.key & 4294967295)::oid
                         and l.objsubid = 1
                   )"#,
            )
            .bind(CHAT_ID)
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .expect("PostgreSQL must expose the blocked advisory lock");
            if waiting {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        lock_waiting.is_ok(),
        "manual restriction must reach PostgreSQL's waiter queue while captcha owns the target lock"
    );
    captcha_tx.commit().await.unwrap();
    let prepared = manual
        .await
        .expect("manual action task must not panic")
        .expect("manual action reservation must complete")
        .into_iter()
        .next()
        .unwrap()
        .expect("manual action reservation must be created");

    let mut captcha_tx = pool.begin().await.unwrap();
    assert!(
        lock_automatic_restriction_restore(&mut captcha_tx, CHAT_ID, user_id)
            .await
            .unwrap(),
        "a pending manual restriction blocks captcha permission restoration"
    );
    captcha_tx.commit().await.unwrap();
    assert!(start_prepared_action(&pool, prepared.id).await.unwrap());
    let mut captcha_tx = pool.begin().await.unwrap();
    assert!(
        lock_automatic_restriction_restore(&mut captcha_tx, CHAT_ID, user_id)
            .await
            .unwrap(),
        "a processing manual restriction also blocks restoration"
    );
    captcha_tx.commit().await.unwrap();
    mark_action_failed(&pool, prepared.id, false, "test cleanup")
        .await
        .unwrap();

    // Two reviewers may both observe the same batch, but only one wins its
    // claim. This is the database boundary before any Telegram action.
    let reviewer_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "mute",
    )
    .await
    .unwrap();
    let (first_claim, second_claim) = tokio::join!(
        claim_batch(&pool, reviewer_batch.id),
        claim_batch(&pool, reviewer_batch.id)
    );
    let claims = [first_claim.unwrap(), second_claim.unwrap()];
    assert_eq!(
        claims
            .iter()
            .filter(|claim| **claim == BatchClaim::Claimed)
            .count(),
        1
    );
    assert_eq!(
        claims
            .iter()
            .filter(|claim| **claim == BatchClaim::Busy)
            .count(),
        1
    );

    // An undo and a replacement action contend on the same target lock. The
    // old restriction remains authoritative until undo is claimed/finalized.
    let original_action = prepare_action(
        &pool,
        ActionPreparation {
            batch_id: reviewer_batch.id,
            chat_id: CHAT_ID,
            target_user_id: user_id + 10,
            actor_user_id: actor_id,
            action: "mute",
            reason: None,
            expires_at: Some(Utc::now() + Duration::days(1)),
            automatic: false,
        },
    )
    .await
    .unwrap()
    .unwrap();
    mark_action_succeeded(&pool, original_action).await.unwrap();
    let undo_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "undo",
    )
    .await
    .unwrap();
    let (replacement, undo) = tokio::join!(
        prepare_action(
            &pool,
            ActionPreparation {
                batch_id: undo_batch.id,
                chat_id: CHAT_ID,
                target_user_id: user_id + 10,
                actor_user_id: actor_id,
                action: "mute",
                reason: None,
                expires_at: Some(Utc::now() + Duration::days(1)),
                automatic: false,
            }
        ),
        claim_undo_action(
            &pool,
            undo_batch.id,
            reviewer_batch.id,
            original_action,
            actor_id
        )
    );
    let undo = undo.unwrap();
    match (replacement, undo) {
        (Ok(Some(replacement)), UndoClaim::Conflict) => {
            mark_action_failed(&pool, replacement, false, "concurrent undo won")
                .await
                .unwrap();
            assert_eq!(
                claim_undo_action(
                    &pool,
                    undo_batch.id,
                    reviewer_batch.id,
                    original_action,
                    actor_id
                )
                .await
                .unwrap(),
                UndoClaim::RestrictionClaimed
            );
        }
        (Err(_), UndoClaim::RestrictionClaimed) => {}
        result => panic!("parallel action/undo must serialize safely: {result:?}"),
    }
    assert!(
        start_undo_operation(&pool, undo_batch.id, original_action)
            .await
            .unwrap()
    );
    finish_undo(
        &pool,
        undo_batch.id,
        original_action,
        actor_id,
        true,
        false,
        false,
    )
    .await
    .unwrap();

    cleanup(
        &pool,
        &[user_id, user_id + 10],
        &[restore_batch.id, reviewer_batch.id, undo_batch.id],
    )
    .await;
}

#[tokio::test]
#[ignore = "run against the disposable local test database"]
async fn unwarn_defaults_to_latest_and_only_explicit_all_revokes_every_warning() {
    let database_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must point to the disposable test database");
    let pool = PgPool::connect(&database_url)
        .await
        .expect("test PostgreSQL must be reachable");
    let user_id = Utc::now().timestamp_micros() + 5_000_000_000;
    let actor_id = user_id + 1;
    let mut batch_ids = Vec::new();
    let mut warning_ids = Vec::new();
    for _ in 0..3 {
        let batch = create_batch(
            &pool,
            CHAT_ID,
            actor_id,
            MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
            "warn",
        )
        .await
        .unwrap();
        batch_ids.push(batch.id);
        let warning = add_warning(
            &pool,
            batch.id,
            CHAT_ID,
            user_id,
            actor_id,
            std::time::Duration::from_secs(30 * 24 * 60 * 60),
            None,
        )
        .await
        .unwrap();
        warning_ids.push(warning.action_id);
    }
    let unwarn_batch = create_batch(
        &pool,
        CHAT_ID,
        actor_id,
        MESSAGE_ID.fetch_add(1, Ordering::Relaxed),
        "unwarn",
    )
    .await
    .unwrap();
    batch_ids.push(unwarn_batch.id);

    assert_eq!(
        revoke_warnings(
            &pool,
            unwarn_batch.id,
            CHAT_ID,
            user_id,
            actor_id,
            WarningSelection::Latest,
            None
        )
        .await
        .unwrap(),
        [*warning_ids.last().unwrap()],
        "plain /unwarn revokes only the latest active warning"
    );
    let mut revoked_all = revoke_warnings(
        &pool,
        unwarn_batch.id,
        CHAT_ID,
        user_id,
        actor_id,
        WarningSelection::All,
        None,
    )
    .await
    .unwrap();
    revoked_all.sort_unstable();
    let mut expected_remaining = warning_ids[..2].to_vec();
    expected_remaining.sort_unstable();
    assert_eq!(
        revoked_all, expected_remaining,
        "all must be explicit to revoke the remaining warnings"
    );

    cleanup(&pool, &[user_id], &batch_ids).await;
}
