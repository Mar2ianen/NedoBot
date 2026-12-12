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

use teloxide_moderation::{EffectOutcome, TelegramEffectPort};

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

    async fn reapply_restriction(
        &self,
        target_user_id: i64,
        action: &str,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> EffectOutcome {
        if action == "ban" {
            self.apply_ban(target_user_id, expires_at).await
        } else {
            self.apply_mute(target_user_id, expires_at).await
        }
    }

    async fn clear_restriction(&self, target_user_id: i64, action: &str) -> EffectOutcome {
        // Этот порт не несёт chat-default прав для mute-снятия: revoke-путь
        // использует выделенный адаптер с default_permissions. Для ban
        // снятие не требует прав чата.
        if action == "ban" {
            use teloxide::payloads::UnbanChatMemberSetters;
            match self
                .bot
                .unban_chat_member(self.chat_id, UserId(target_user_id as u64))
                .only_if_banned(true)
                .await
            {
                Ok(_) => EffectOutcome::Applied,
                Err(error) => classify_telegram_error(&error),
            }
        } else {
            EffectOutcome::Rejected
        }
    }
}

/// Restrict a member to an explicit permission set (captcha restore
/// passes its historical snapshot; sanctions pass the empty set via
/// `apply_mute`). Independent chat permissions are always used so the
/// set is absolute, matching every historical call site.
pub(crate) async fn restrict_member(
    bot: &Bot,
    chat_id: ChatId,
    user_id: i64,
    permissions: ChatPermissions,
    expires_at: Option<chrono::DateTime<Utc>>,
) -> Result<(), teloxide::RequestError> {
    let request = bot
        .restrict_chat_member(chat_id, UserId(user_id as u64), permissions)
        .use_independent_chat_permissions(true);
    match expires_at {
        Some(expires_at) => request
            .until_date(safe_telegram_until_date(expires_at)?)
            .await
            .map(|_| ()),
        None => request.await.map(|_| ()),
    }
}

#[cfg(feature = "moderation")]
pub(crate) async fn unban_member(
    bot: &Bot,
    chat_id: ChatId,
    user_id: i64,
    only_if_banned: bool,
) -> Result<(), teloxide::RequestError> {
    use teloxide::payloads::UnbanChatMemberSetters;
    bot.unban_chat_member(chat_id, UserId(user_id as u64))
        .only_if_banned(only_if_banned)
        .await
        .map(|_| ())
}

pub(crate) async fn apply_mute(
    bot: &Bot,
    chat_id: ChatId,
    user_id: i64,
    expires_at: Option<chrono::DateTime<Utc>>,
) -> Result<(), teloxide::RequestError> {
    restrict_member(bot, chat_id, user_id, ChatPermissions::empty(), expires_at).await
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
