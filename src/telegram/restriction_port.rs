//! Teloxide restriction effects and their outcome classification.
//!
//! Shared by manual moderation (via the moderation executor) and
//! automatic enforcement. Gated to builds carrying either caller
//! (`moderation` or `manual-moderation`); see `telegram/mod.rs`.

use chrono::{Duration as ChronoDuration, Utc};
use teloxide::{
    prelude::*,
    types::{ChatPermissions, UserId},
};

use crate::features::manual_moderation::{EffectOutcome, TelegramEffectPort};

/// Error classification lives exactly here (single point for sanctions):
/// network/invalid-JSON transport failures are `Unknown`, everything
/// else (including local validation errors) is a definitive `Rejected`.
pub(crate) fn classify_telegram_error(error: &teloxide::RequestError) -> EffectOutcome {
    match error {
        teloxide::RequestError::Network(_) | teloxide::RequestError::InvalidJson { .. } => {
            EffectOutcome::Unknown
        }
        _ => EffectOutcome::Rejected,
    }
}

/// Teloxide implementation of the shared executor's Telegram port.
pub(crate) struct TeloxideRestrictionPort<'a> {
    bot: &'a Bot,
    chat_id: ChatId,
}

impl<'a> TeloxideRestrictionPort<'a> {
    pub(crate) fn new(bot: &'a Bot, chat_id: ChatId) -> Self {
        Self { bot, chat_id }
    }
}

#[async_trait::async_trait]
impl TelegramEffectPort for TeloxideRestrictionPort<'_> {
    async fn apply_mute(
        &self,
        target_user_id: i64,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> EffectOutcome {
        apply_mute(self.bot, self.chat_id, target_user_id, expires_at)
            .await
            .map(|_| EffectOutcome::Applied)
            .unwrap_or_else(|error| classify_telegram_error(&error))
    }

    async fn apply_ban(
        &self,
        target_user_id: i64,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> EffectOutcome {
        apply_ban(self.bot, self.chat_id, target_user_id, expires_at)
            .await
            .map(|_| EffectOutcome::Applied)
            .unwrap_or_else(|error| classify_telegram_error(&error))
    }
}

pub(crate) async fn apply_mute(
    bot: &Bot,
    chat_id: ChatId,
    user_id: i64,
    expires_at: Option<chrono::DateTime<Utc>>,
) -> Result<(), teloxide::RequestError> {
    let request = bot
        .restrict_chat_member(chat_id, UserId(user_id as u64), ChatPermissions::empty())
        .use_independent_chat_permissions(true);
    match expires_at {
        Some(expires_at) => request
            .until_date(safe_telegram_until_date(expires_at)?)
            .await
            .map(|_| ()),
        None => request.await.map(|_| ()),
    }
}

pub(crate) async fn apply_ban(
    bot: &Bot,
    chat_id: ChatId,
    user_id: i64,
    expires_at: Option<chrono::DateTime<Utc>>,
) -> Result<(), teloxide::RequestError> {
    let request = bot.ban_chat_member(chat_id, UserId(user_id as u64));
    match expires_at {
        Some(expires_at) => request
            .until_date(safe_telegram_until_date(expires_at)?)
            .await
            .map(|_| ()),
        None => request.await.map(|_| ()),
    }
}

pub(crate) fn safe_telegram_until_date(
    expires_at: chrono::DateTime<Utc>,
) -> Result<chrono::DateTime<Utc>, teloxide::RequestError> {
    const MIN_REMAINING: ChronoDuration = ChronoDuration::seconds(45);
    if expires_at.signed_duration_since(Utc::now()) < MIN_REMAINING {
        return Err(teloxide::RequestError::Io(
            std::io::Error::other(
                "temporary Telegram restriction is too close to expiry".to_string(),
            )
            .into(),
        ));
    }
    Ok(expires_at)
}
