//! Host adapter for the shared sanction executor (crate
//! `teloxide-moderation`): PostgreSQL store over the existing repo
//! functions plus type mapping between repo preparations and the
//! crate's owned `Preparation` shape.

use async_trait::async_trait;
use sqlx::PgPool;

use super::repo::{self, ActionPreparation};
use super::types::SanctionKind;

pub use teloxide_moderation::{EffectOutcome, ModerationStore, TargetOutcome, TelegramEffectPort};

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
    ) -> anyhow::Result<Vec<Option<teloxide_moderation::PreparedAction>>> {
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
        let prepared = repo::prepare_actions_batch(&self.pool, &mapped).await?;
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

    async fn start_prepared(&self, action_id: i64) -> anyhow::Result<bool> {
        repo::start_prepared_action(&self.pool, action_id).await
    }

    async fn mark_succeeded(&self, action_id: i64) -> anyhow::Result<()> {
        repo::mark_action_succeeded(&self.pool, action_id).await
    }

    async fn mark_failed(
        &self,
        action_id: i64,
        outcome: EffectOutcome,
        details: &'static str,
    ) -> anyhow::Result<()> {
        let unknown = outcome == EffectOutcome::Unknown;
        repo::mark_action_failed(&self.pool, action_id, unknown, details).await
    }
}

/// Host-facing wrapper preserving the historical call shape (borrowed
/// repo preparations, bot `SanctionKind`): converts to the crate's
/// owned preparation and kind, then delegates to the shared executor.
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
    let crate_kind = match kind {
        SanctionKind::Ban => teloxide_moderation::SanctionKind::Ban,
        SanctionKind::AutoMute => teloxide_moderation::SanctionKind::AutoMute,
        SanctionKind::Mute | SanctionKind::Warn => teloxide_moderation::SanctionKind::Mute,
    };
    teloxide_moderation::execute_restriction_batch(
        store,
        telegram,
        &converted,
        target_user_ids,
        crate_kind,
    )
    .await
}
