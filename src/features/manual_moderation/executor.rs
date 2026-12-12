//! Host adapter for the shared sanction executor (crate
//! `teloxide-moderation`): PostgreSQL store over the existing repo
//! functions plus type mapping between repo preparations and the
//! crate's owned `Preparation` shape.

use async_trait::async_trait;
use sqlx::PgPool;

use super::repo::{self, ActionPreparation};
use super::types::SanctionKind;

pub use teloxide_moderation::{
    ClaimedUndo, EffectOutcome, ModerationStore, PreparedRevoke, PreviousAction, RecordedWarning,
    RevokeOutcome, RevokePreparation, RevokeStore, TargetOutcome, TelegramEffectPort,
    UndoExecutionOutcome, UndoStore, WarnOutcome, WarnPreparation, WarnStore,
};

/// PostgreSQL store adapter over the existing repo functions.
pub struct PgModerationStore {
    pool: PgPool,
}

impl PgModerationStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl ModerationStore for PgModerationStore {
    async fn prepare_batch(
        &self,
        preparations: &[teloxide_moderation::Preparation],
    ) -> Result<Vec<Option<teloxide_moderation::PreparedAction>>, teloxide_moderation::Error> {
        let mapped = preparations
            .iter()
            .map(|preparation| ActionPreparation {
                batch_id: preparation.batch_id,
                chat_id: preparation.chat_id,
                target_user_id: preparation.target_user_id,
                actor_user_id: preparation.actor_user_id,
                action: &preparation.action,
                reason: preparation.reason.as_deref(),
                expires_at: preparation.expires_at,
                automatic: preparation.automatic,
            })
            .collect::<Vec<_>>();
        let prepared = repo::prepare_actions_batch(&self.pool, &mapped)
            .await
            .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))?;
        Ok(prepared
            .into_iter()
            .map(|prepared| {
                prepared.map(|prepared| teloxide_moderation::PreparedAction {
                    id: prepared.id,
                    status: prepared.status,
                    expires_at: prepared.expires_at,
                })
            })
            .collect())
    }

    async fn start_prepared(&self, action_id: i64) -> Result<bool, teloxide_moderation::Error> {
        repo::start_prepared_action(&self.pool, action_id)
            .await
            .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))
    }

    async fn mark_succeeded(&self, action_id: i64) -> Result<(), teloxide_moderation::Error> {
        repo::mark_action_succeeded(&self.pool, action_id)
            .await
            .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))
    }

    async fn mark_failed(
        &self,
        action_id: i64,
        outcome: EffectOutcome,
        details: &'static str,
    ) -> Result<(), teloxide_moderation::Error> {
        let unknown = outcome == EffectOutcome::Unknown;
        repo::mark_action_failed(&self.pool, action_id, unknown, details)
            .await
            .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))
    }
}

#[async_trait]
impl RevokeStore for PgModerationStore {
    async fn claim_revokes(
        &self,
        preparation: &RevokePreparation,
    ) -> Result<Vec<Option<PreparedRevoke>>, teloxide_moderation::Error> {
        let claimed = repo::claim_restriction_revokes_batch(
            &self.pool,
            preparation.batch_id,
            preparation.chat_id,
            &preparation.target_user_ids,
            preparation.actor_user_id,
            &preparation.expected_action,
        )
        .await
        .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))?;
        Ok(claimed
            .into_iter()
            .map(|prepared| {
                prepared.map(|prepared| PreparedRevoke {
                    operation_id: prepared.operation_id,
                    action_id: prepared.action.id,
                    action: prepared.action.action,
                    operation_status: prepared.operation_status,
                })
            })
            .collect())
    }

    async fn start_revoke(&self, operation_id: i64) -> Result<bool, teloxide_moderation::Error> {
        repo::start_restriction_revoke(&self.pool, operation_id)
            .await
            .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))
    }

    async fn finish_revoke(
        &self,
        batch_id: i64,
        action_id: i64,
        actor_user_id: i64,
        applied: bool,
        unknown: bool,
        reason: Option<&str>,
    ) -> Result<(), teloxide_moderation::Error> {
        repo::finish_restriction_revoke(
            &self.pool,
            batch_id,
            action_id,
            actor_user_id,
            applied,
            unknown,
            reason,
        )
        .await
        .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))
    }
}

#[async_trait]
impl WarnStore for PgModerationStore {
    async fn add_warnings(
        &self,
        preparation: &WarnPreparation,
    ) -> Result<Vec<RecordedWarning>, teloxide_moderation::Error> {
        let recorded = repo::add_warnings_batch(
            &self.pool,
            preparation.batch_id,
            preparation.chat_id,
            &preparation.target_user_ids,
            preparation.actor_user_id,
            preparation.ttl,
            preparation.reason.as_deref(),
        )
        .await
        .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))?;
        Ok(recorded
            .into_iter()
            .map(|warning| RecordedWarning {
                action_id: warning.action_id,
                active_count: warning.active_count,
                should_escalate: warning.should_escalate,
            })
            .collect())
    }
}

/// Host-facing warn wrapper preserving the historical call shape.
pub async fn execute_warn_batch(
    store: &PgModerationStore,
    batch_id: i64,
    chat_id: i64,
    target_user_ids: &[i64],
    actor_user_id: i64,
    ttl: std::time::Duration,
    reason: Option<&str>,
) -> anyhow::Result<Vec<WarnOutcome>> {
    let preparation = WarnPreparation {
        batch_id,
        chat_id,
        target_user_ids: target_user_ids.to_vec(),
        actor_user_id,
        ttl,
        reason: reason.map(str::to_string),
    };
    teloxide_moderation::execute_warn_batch(store, &preparation, target_user_ids)
        .await
        .map_err(anyhow::Error::from)
}

#[async_trait]
impl UndoStore for PgModerationStore {
    async fn previous_action(
        &self,
        action_id: i64,
    ) -> Result<Option<PreviousAction>, teloxide_moderation::Error> {
        let previous = repo::undo_previous_action(&self.pool, action_id)
            .await
            .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))?;
        Ok(previous.map(|action| PreviousAction {
            action: action.action,
            expires_at: action.expires_at,
        }))
    }

    async fn start_undo(
        &self,
        undo_batch_id: i64,
        action_id: i64,
    ) -> Result<bool, teloxide_moderation::Error> {
        repo::start_undo_operation(&self.pool, undo_batch_id, action_id)
            .await
            .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))
    }

    async fn finish_undo(
        &self,
        undo_batch_id: i64,
        action_id: i64,
        actor_user_id: i64,
        succeeded: bool,
        unknown: bool,
        reapply: bool,
    ) -> Result<(), teloxide_moderation::Error> {
        repo::finish_undo(
            &self.pool,
            undo_batch_id,
            action_id,
            actor_user_id,
            succeeded,
            unknown,
            reapply,
        )
        .await
        .map_err(|error| teloxide_moderation::Error::Store(error.to_string()))
    }
}

/// Host-facing undo execution wrapper preserving the historical call
/// shape (claimed entries only; claiming stays in the repo).
pub async fn execute_undo_claimed<T>(
    store: &PgModerationStore,
    telegram: &T,
    undo_batch_id: i64,
    actor_user_id: i64,
    claimed: &[ClaimedUndo],
) -> anyhow::Result<Vec<UndoExecutionOutcome>>
where
    T: TelegramEffectPort,
{
    teloxide_moderation::execute_undo_claimed(
        store,
        telegram,
        undo_batch_id,
        actor_user_id,
        claimed,
    )
    .await
    .map_err(anyhow::Error::from)
}

/// Host-facing revoke wrapper preserving the historical call shape.
#[allow(clippy::too_many_arguments)]
pub async fn execute_revoke_batch<T>(
    store: &PgModerationStore,
    telegram: &T,
    batch_id: i64,
    chat_id: i64,
    target_user_ids: &[i64],
    actor_user_id: i64,
    expected_action: &str,
    reason: Option<&str>,
) -> anyhow::Result<Vec<RevokeOutcome>>
where
    T: TelegramEffectPort,
{
    let preparation = RevokePreparation {
        batch_id,
        chat_id,
        target_user_ids: target_user_ids.to_vec(),
        actor_user_id,
        expected_action: expected_action.to_string(),
    };
    teloxide_moderation::execute_revoke_batch(
        store,
        telegram,
        &preparation,
        target_user_ids,
        reason,
    )
    .await
    .map_err(anyhow::Error::from)
}

/// Host-facing wrapper preserving the historical call shape (borrowed
/// repo preparations): converts preparations to the crate's owned
/// shape, then delegates to the shared executor.
pub async fn execute_restriction_batch<T>(
    store: &PgModerationStore,
    telegram: &T,
    preparations: &[ActionPreparation<'_>],
    target_user_ids: &[i64],
    kind: SanctionKind,
) -> anyhow::Result<Vec<TargetOutcome>>
where
    T: TelegramEffectPort,
{
    let converted = preparations
        .iter()
        .map(|preparation| teloxide_moderation::Preparation {
            batch_id: preparation.batch_id,
            chat_id: preparation.chat_id,
            target_user_id: preparation.target_user_id,
            actor_user_id: preparation.actor_user_id,
            action: preparation.action.to_string(),
            reason: preparation.reason.map(str::to_string),
            expires_at: preparation.expires_at,
            automatic: preparation.automatic,
        })
        .collect::<Vec<_>>();
    teloxide_moderation::execute_restriction_batch(
        store,
        telegram,
        &converted,
        target_user_ids,
        kind,
    )
    .await
    .map_err(anyhow::Error::from)
}
