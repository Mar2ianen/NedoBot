use std::collections::HashSet;

use chrono::{Duration as ChronoDuration, Utc};
use sqlx::PgPool;
use teloxide::{
    prelude::*,
    types::{ChatFullInfoKind, ChatFullInfoPublicKind, ChatMemberKind, ChatPermissions},
};

use crate::{
    features::manual_moderation::{
        self, ActionRecord, UndoClaim,
        types::{
            BatchRequestSnapshot, BatchTarget, CommandKind, MAX_TARGETS_PER_BATCH, ParsedCommand,
            WARNING_MUTE_DURATION, parse_command,
        },
    },
    state::AppState,
    telegram::{html::Html, service_messages},
};

type Target = BatchTarget;

#[derive(Debug, Clone, Copy)]
enum ObservedRestriction {
    None,
    Restricted,
    Banned,
}

#[derive(Clone, Copy)]
struct BatchContext<'a> {
    bot: &'a teloxide::adaptors::DefaultParseMode<Bot>,
    pool: &'a PgPool,
    batch_id: i64,
    chat_id: ChatId,
    actor_id: i64,
}

/// A Telegram actor whose moderator status and operation-specific rights were
/// verified against the Bot API for this command's chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthorizedActor {
    pub(super) user_id: UserId,
}

pub async fn handle(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    kind: CommandKind,
    args: &str,
) -> ResponseResult<()> {
    let mut parsed = match parse_command(kind, args) {
        Ok(parsed) => parsed,
        Err(error) => {
            send_reply(bot, msg, state, &format!("{error}. Причина необязательна; используй `-- причина`, если нужно её записать.")).await?;
            return Ok(());
        }
    };
    let Some(actor) = msg.from.as_ref().filter(|user| !user.is_bot) else {
        send_reply(
            bot,
            msg,
            state,
            "Команда должна быть отправлена администратором от личного аккаунта.",
        )
        .await?;
        return Ok(());
    };
    let Some(actor) = authorize_actor(bot, msg.chat.id, actor.id, manual_kind(kind)).await else {
        send_reply(bot, msg, state, "Недостаточно прав: проверь права администратора и разрешение бота ограничивать участников.").await?;
        return Ok(());
    };
    let actor_id = actor.user_id.0 as i64;
    match super::manual_sender_chat::target(msg, &parsed) {
        Ok(Some((action, sender))) => {
            // Фаза 3: sender-команды теперь тоже создают batch-строку,
            // поэтому сам факт батча не означает пользовательскую команду;
            // повторную доставку разрешает reserve в execute().
            let sender_batch = manual_moderation::sender_chat::command_exists(
                &state.pool,
                msg.chat.id.0,
                msg.id.0,
            )
            .await
            .unwrap_or(false);
            let guard_blocks =
                match manual_moderation::find_batch(&state.pool, msg.chat.id.0, msg.id.0).await {
                    Ok(None) => false,
                    Ok(Some(_)) => !sender_batch,
                    Err(_) => true,
                };
            if guard_blocks {
                send_reply(bot,msg,state,"Эта команда уже зарегистрирована для пользователя; отправь новую команду канала.").await?;
                return Ok(());
            }

            if !state
                .config
                .chat_allows(msg.chat.id.0, |chat| chat.ingest && chat.moderation)
            {
                send_reply(bot, msg, state, "Модерация этого чата не включена.").await?;
                return Ok(());
            }
            let result = super::manual_sender_chat::execute(
                bot,
                &state.pool,
                msg,
                actor.user_id,
                action,
                &sender,
                parsed.reason.as_deref(),
            )
            .await;
            let text = match result {
                Ok(text) => text,
                Err(error) => {
                    tracing::error!(%error, "manual channel moderation failed");
                    "Не удалось завершить команду канала. Проверь журнал и ограничения Telegram; повтор автоматически не выполняется.".into()
                }
            };
            send_reply(bot, msg, state, &text).await?;
            return Ok(());
        }
        Err(error) => {
            send_reply(bot, msg, state, &error.to_string()).await?;
            return Ok(());
        }
        Ok(None) => {
            match manual_moderation::sender_chat::command_exists(
                &state.pool,
                msg.chat.id.0,
                msg.id.0,
            )
            .await
            {
                Ok(false) => {}
                _ => {
                    send_reply(bot,msg,state,"Команда канала не может быть изменена на пользовательскую; отправь новую команду.").await?;
                    return Ok(());
                }
            }
        }
    }

    if matches!(kind, CommandKind::Warns | CommandKind::Modlog) {
        let targets = match resolve_target_ids(&state.pool, msg, &parsed).await {
            Ok(targets) => targets,
            Err(error) => {
                send_reply(bot, msg, state, &user_facing_error(&error)).await?;
                return Ok(());
            }
        };
        let result = if kind == CommandKind::Warns {
            render_warnings(&state.pool, msg.chat.id.0, &targets).await
        } else {
            render_modlog(&state.pool, msg.chat.id.0, &targets, parsed.limit).await
        };
        match result {
            Ok(outcome) => {
                send_reply_html(bot, msg, state, &outcome.html(&state.render_time)).await?;
            }
            Err(error) => {
                tracing::error!(%error, command = kind.as_str(), "failed to read moderation history");
                send_reply(bot, msg, state, "Не удалось прочитать журнал модерации.").await?;
            }
        }
        return Ok(());
    }

    let existing = match manual_moderation::find_batch(&state.pool, msg.chat.id.0, msg.id.0).await {
        Ok(batch) => batch,
        Err(error) => {
            tracing::error!(%error, "failed to read moderation batch");
            send_reply(
                bot,
                msg,
                state,
                "Не удалось прочитать состояние команды модерации.",
            )
            .await?;
            return Ok(());
        }
    };
    let (targets, batch) = if let Some(batch) = existing {
        if batch.actor_user_id != actor_id || batch.command != kind.as_str() {
            send_reply(
                bot,
                msg,
                state,
                "Эта команда уже зарегистрирована с другим автором или типом.",
            )
            .await?;
            return Ok(());
        }
        if batch.status == "completed" {
            send_reply(
                bot,
                msg,
                state,
                batch
                    .result_text
                    .as_deref()
                    .unwrap_or("Команда уже завершена."),
            )
            .await?;
            return Ok(());
        }
        let Some(snapshot) = batch.request.as_ref() else {
            send_reply(
                bot,
                msg,
                state,
                batch.result_text.as_deref().unwrap_or(
                    "Старую команду нельзя безопасно продолжить; проверь /modlog и Telegram.",
                ),
            )
            .await?;
            return Ok(());
        };
        if snapshot.kind != kind {
            send_reply(
                bot,
                msg,
                state,
                "Сохранённый тип команды не совпадает; действие остановлено.",
            )
            .await?;
            return Ok(());
        }
        if let Err(error) =
            manual_moderation::recover_expired_batch_actions(&state.pool, batch.id).await
        {
            tracing::error!(%error, batch_id = batch.id, "failed to recover stale moderation operations");
            send_reply(
                bot,
                msg,
                state,
                "Не удалось восстановить состояние команды. Проверь Telegram и попробуй позже.",
            )
            .await?;
            return Ok(());
        }
        parsed = snapshot.parsed_command();
        let ids = match snapshot.resume_targets() {
            Ok(targets) => targets,
            Err(error) => {
                send_reply(bot, msg, state, &error).await?;
                return Ok(());
            }
        };
        let targets =
            match maybe_check_targets(bot, &state.pool, msg.chat.id, kind, ids, Some(batch.id))
                .await
            {
                Ok(targets) => targets,
                Err(error) => {
                    send_reply(bot, msg, state, &user_facing_error(&error)).await?;
                    return Ok(());
                }
            };
        (targets, batch)
    } else {
        let ids = match resolve_target_ids(&state.pool, msg, &parsed).await {
            Ok(ids) => ids,
            Err(error) => {
                send_reply(bot, msg, state, &user_facing_error(&error)).await?;
                return Ok(());
            }
        };
        let ids = if kind == CommandKind::Undo {
            Vec::new()
        } else {
            ids
        };
        if kind.mutates() && kind != CommandKind::Undo && ids.is_empty() {
            send_reply(
                bot,
                msg,
                state,
                "Укажи цель по reply, Telegram ID или известному @username.",
            )
            .await?;
            return Ok(());
        }
        let targets =
            match maybe_check_targets(bot, &state.pool, msg.chat.id, kind, ids, None).await {
                Ok(targets) => targets,
                Err(error) => {
                    send_reply(bot, msg, state, &user_facing_error(&error)).await?;
                    return Ok(());
                }
            };
        let request = BatchRequestSnapshot::from_parsed(&parsed, targets.clone());
        let batch = match manual_moderation::create_batch_with_request(
            &state.pool,
            msg.chat.id.0,
            actor_id,
            msg.id.0,
            kind.as_str(),
            &request,
        )
        .await
        {
            Ok(batch) => batch,
            Err(error) => {
                tracing::error!(%error, "failed to create manual moderation batch");
                send_reply(
                    bot,
                    msg,
                    state,
                    "Не удалось записать команду модерации. Попробуй позже.",
                )
                .await?;
                return Ok(());
            }
        };
        (targets, batch)
    };

    match manual_moderation::claim_batch(&state.pool, batch.id).await {
        Ok(manual_moderation::BatchClaim::Claimed) => {}
        Ok(manual_moderation::BatchClaim::Busy) => {
            send_reply(
                bot,
                msg,
                state,
                "Команда уже выполняется; повторно действие не запускалось.",
            )
            .await?;
            return Ok(());
        }
        Ok(manual_moderation::BatchClaim::Finished(result)) => {
            send_reply(
                bot,
                msg,
                state,
                result
                    .as_deref()
                    .unwrap_or("Команда завершена; повторно действие не запускалось."),
            )
            .await?;
            return Ok(());
        }
        Err(error) => {
            tracing::error!(%error, batch_id = batch.id, "failed to claim moderation batch");
            send_reply(
                bot,
                msg,
                state,
                "Не удалось получить команду для выполнения.",
            )
            .await?;
            return Ok(());
        }
    }
    let context = BatchContext {
        bot,
        pool: &state.pool,
        batch_id: batch.id,
        chat_id: msg.chat.id,
        actor_id,
    };

    let result = match kind {
        CommandKind::Mute | CommandKind::Ban => {
            apply_batch_restriction(
                context,
                &targets,
                kind,
                parsed.duration,
                parsed.reason.as_deref(),
                false,
            )
            .await
        }
        CommandKind::Warn => {
            apply_batch_warnings(
                context,
                &targets,
                parsed
                    .duration
                    .unwrap_or(crate::features::manual_moderation::types::WARNING_TTL),
                parsed.reason.as_deref(),
            )
            .await
        }
        CommandKind::Unmute | CommandKind::Unban => {
            revoke_restrictions(
                context,
                &targets,
                if kind == CommandKind::Unmute {
                    "mute"
                } else {
                    "ban"
                },
                parsed.reason.as_deref(),
            )
            .await
        }
        CommandKind::Unwarn => {
            revoke_warning_batch(
                &state.pool,
                batch.id,
                msg.chat.id.0,
                actor_id,
                &targets,
                if parsed.warn_all {
                    manual_moderation::WarningSelection::All
                } else if let Some(warn_id) = parsed.warn_id {
                    manual_moderation::WarningSelection::Id(warn_id)
                } else {
                    manual_moderation::WarningSelection::Latest
                },
                parsed.reason.as_deref(),
            )
            .await
        }
        CommandKind::Warns => render_warnings(&state.pool, msg.chat.id.0, &targets).await,
        CommandKind::Modlog => {
            render_modlog(&state.pool, msg.chat.id.0, &targets, parsed.limit).await
        }
        CommandKind::Undo => {
            undo_latest_batch(bot, &state.pool, batch.id, msg.chat.id, actor_id).await
        }
    };

    match result {
        Ok(outcome) => {
            // Plain-форма — в durable result_text батча (переигрывание
            // идёт через send_reply); HTML-форма — только свежая отправка.
            let plain = outcome.plain();
            if let Err(error) = manual_moderation::finish_batch(&state.pool, batch.id, &plain).await
            {
                tracing::error!(%error, batch_id = batch.id, "failed to save moderation batch result");
                send_reply(bot, msg, state, "Команда выполнена частично, но результат не удалось сохранить; проверь /modlog и Telegram.").await?;
                return Ok(());
            }
            send_reply_html(bot, msg, state, &outcome.html(&state.render_time)).await?;
            if matches!(
                kind,
                CommandKind::Mute | CommandKind::Ban | CommandKind::Warn
            ) {
                match manual_moderation::actions_in_batch(&state.pool, batch.id).await {
                    Ok(actions) if should_delete_moderation_messages(kind, &actions) => {
                        delete_configured_messages(bot, msg, state).await;
                    }
                    Ok(_) => {}
                    Err(error) => tracing::error!(
                        %error,
                        batch_id = batch.id,
                        "failed to check whether moderation message deletion is allowed"
                    ),
                }
            }
        }
        Err(error) => {
            tracing::error!(%error, command = kind.as_str(), "manual moderation command failed");
            send_reply(
                bot,
                msg,
                state,
                "Не удалось завершить команду модерации. Проверь /modlog и попробуй позже.",
            )
            .await?;
        }
    }
    Ok(())
}

fn should_delete_moderation_messages(kind: CommandKind, actions: &[ActionRecord]) -> bool {
    matches!(
        kind,
        CommandKind::Mute | CommandKind::Ban | CommandKind::Warn
    ) && actions.iter().any(|action| {
        action.status == "applied"
            && matches!(
                action.action.as_str(),
                "mute" | "ban" | "warn" | "auto_mute"
            )
    })
}

async fn delete_configured_messages(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
) {
    let Some(chat) = state.config.chat_by_id(msg.chat.id.0) else {
        return;
    };
    if chat.config.moderation_delete_target_message
        && let Some(target) = msg.reply_to_message()
        && let Err(error) = bot.delete_message(msg.chat.id, target.id).await
    {
        tracing::warn!(
            %error,
            chat_id = msg.chat.id.0,
            target_message_id = target.id.0,
            "failed to delete configured moderation target message"
        );
    }
    if chat.config.moderation_delete_command_message
        && let Err(error) = bot.delete_message(msg.chat.id, msg.id).await
    {
        tracing::warn!(
            %error,
            chat_id = msg.chat.id.0,
            command_message_id = msg.id.0,
            "failed to delete configured moderation command message"
        );
    }
}

fn manual_kind(kind: CommandKind) -> crate::features::permissions::ManualModerationKind {
    use crate::features::permissions::ManualModerationKind as K;
    match kind {
        CommandKind::Warn => K::Warn,
        CommandKind::Mute => K::Mute,
        CommandKind::Ban => K::Ban,
        CommandKind::Unmute => K::Unmute,
        CommandKind::Unban => K::Unban,
        CommandKind::Unwarn => K::Unwarn,
        CommandKind::Undo => K::Undo,
        CommandKind::Warns | CommandKind::Modlog => K::ReadLog,
    }
}

pub(super) async fn authorize_actor(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    chat_id: ChatId,
    actor_id: UserId,
    kind: crate::features::permissions::ManualModerationKind,
) -> Option<AuthorizedActor> {
    use crate::features::permissions::{
        Action, AuthenticatedSubject, DenyReason, PolicyDecision, PolicyFacts, Resource, Scope,
        decide,
    };

    let Ok(actor_member) = bot.get_chat_member(chat_id, actor_id).await else {
        return None;
    };
    let subject = AuthenticatedSubject::TelegramUser {
        user_id: actor_id.0 as i64,
        is_bot: false,
    };
    let action = Action::ManualModerate { kind };
    let resource = Resource::ManualModerationBatch;
    let scope = Scope::Chat { chat_id: chat_id.0 };
    let facts = |bot_can_restrict: bool| PolicyFacts {
        owner_id: None,
        reviewer_ids: &[],
        live_admin: crate::features::permissions::LiveAdminStatus::NotFetched,
        actor_privileged: actor_member.kind.is_privileged(),
        actor_can_restrict: actor_member.kind.can_restrict_members(),
        bot_can_restrict,
        mcp_scope_matches: false,
        mcp_public_enabled: false,
        ask: crate::features::permissions::AskFacts::default(),
    };
    // Phase 1: actor facts only. The bot's rights are fetched lazily,
    // exactly when the first decision says they are the missing piece —
    // preserving the historical Bot API call pattern (1 call for
    // non-restrict actions and actor-side denials, +2 otherwise).
    let first = decide(subject, action, &resource, &scope, &facts(false));
    if first.is_allow() {
        return Some(AuthorizedActor { user_id: actor_id });
    }
    if !matches!(
        first,
        PolicyDecision::Deny {
            reason: DenyReason::MissingBotRestrictRight,
            ..
        }
    ) {
        return None;
    }
    let Ok(bot_user) = bot.get_me().await else {
        return None;
    };
    let bot_can_restrict = bot
        .get_chat_member(chat_id, bot_user.id)
        .await
        .map(|member| member.kind.can_restrict_members())
        .unwrap_or(false);
    match decide(subject, action, &resource, &scope, &facts(bot_can_restrict)) {
        decision if decision.is_allow() => Some(AuthorizedActor { user_id: actor_id }),
        _ => None,
    }
}

/// Resolve/check failures mix user-authored validation texts (sent
/// as-is) with internal DB failures, whose raw messages must not reach
/// the user. Internal errors are logged with the full chain and
/// collapsed to one generic text.
fn user_facing_error(error: &anyhow::Error) -> String {
    let internal = error
        .chain()
        .any(|cause| cause.downcast_ref::<sqlx::Error>().is_some());
    if internal {
        tracing::error!(
            ?error,
            "manual moderation target resolution failed internally"
        );
        "Не удалось выполнить команду из-за внутренней ошибки. Попробуйте позже.".to_string()
    } else {
        error.to_string()
    }
}

async fn resolve_target_ids(
    pool: &PgPool,
    msg: &Message,
    parsed: &ParsedCommand,
) -> anyhow::Result<Vec<Target>> {
    let reply_user_id = if let Some(reply) = msg.reply_to_message() {
        if reply.chat.id != msg.chat.id {
            anyhow::bail!("reply должен быть из этого же чата");
        }
        let user = reply
            .from
            .as_ref()
            .filter(|user| !user.is_bot)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "не удалось определить автора reply; анонимные sender_chat не поддерживаются"
                )
            })?;
        Some(user.id.0 as i64)
    } else {
        None
    };
    resolve_target_requests(pool, msg.chat.id.0, &parsed.targets, reply_user_id).await
}

async fn resolve_target_requests(
    pool: &PgPool,
    chat_id: i64,
    candidates: &[String],
    reply_user_id: Option<i64>,
) -> anyhow::Result<Vec<Target>> {
    use crate::features::manual_moderation::target_resolution::ResolvedTargetInput;
    // Адаптер только разрешает входы (PG lookup username); валидация,
    // дедупликация и лимит — чистый target_resolution::build_targets.
    let mut inputs = Vec::with_capacity(candidates.len() + 1);
    for candidate in candidates {
        if let Some(username) = candidate.strip_prefix('@') {
            let username = username.to_ascii_lowercase();
            let user_id = manual_moderation::find_username(pool, chat_id, &username)
                .await?
                .ok_or_else(|| {
                    anyhow::anyhow!("@{username} не найден среди известных участников этого чата")
                })?;
            inputs.push(ResolvedTargetInput::Username { username, user_id });
        } else {
            let user_id = candidate
                .parse::<i64>()
                .map_err(|_| anyhow::anyhow!("цель должна быть Telegram ID или @username"))?;
            inputs.push(ResolvedTargetInput::Numeric(user_id));
        }
    }
    if let Some(user_id) = reply_user_id {
        inputs.push(ResolvedTargetInput::Reply(user_id));
    }
    crate::features::manual_moderation::target_resolution::build_targets(
        inputs,
        MAX_TARGETS_PER_BATCH,
        crate::telegram::identity::is_channel_sender_proxy,
    )
    .map_err(anyhow::Error::msg)
}

async fn checked_targets(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    pool: &PgPool,
    chat_id: ChatId,
    kind: CommandKind,
    target_ids: &[Target],
    batch_id: Option<i64>,
) -> anyhow::Result<Vec<Target>> {
    let mut targets = Vec::with_capacity(target_ids.len());
    for candidate in target_ids {
        let member = bot
            .get_chat_member(chat_id, UserId(candidate.user_id as u64))
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "не удалось проверить статус пользователя {} в чате",
                    candidate.user_id
                )
            })?;
        if member.user.is_bot || member.kind.is_privileged() {
            anyhow::bail!("ботов и администраторов нельзя включать в ручное наказание");
        }
        verify_live_username(&member.user, candidate)?;
        let local_restriction =
            manual_moderation::active_restriction_action(pool, chat_id.0, candidate.user_id)
                .await?;
        let observed_restriction = observed_restriction(&member.kind);
        let uncertain_for_this_batch = if let Some(batch_id) = batch_id {
            manual_moderation::batch_has_uncertain_target(pool, batch_id, candidate.user_id).await?
        } else {
            false
        };
        if !uncertain_for_this_batch {
            validate_observed_restriction(
                observed_restriction,
                local_restriction.as_deref(),
                candidate.user_id,
            )?;
        }
        let is_member = member.kind.is_present();
        let is_banned = member.kind.is_banned();
        if matches!(kind, CommandKind::Mute | CommandKind::Warn) && (!is_member || is_banned) {
            anyhow::bail!(
                "mute и warn доступны только текущим участникам чата; id {} не участник",
                candidate.user_id
            );
        }
        if kind == CommandKind::Ban && !is_member && !is_banned {
            let known =
                manual_moderation::known_chat_user(pool, chat_id.0, candidate.user_id).await?;
            if !known {
                anyhow::bail!(
                    "нельзя забанить неизвестный чату ID {}; нужен известный участник",
                    candidate.user_id
                );
            }
        }
        targets.push(candidate.clone());
    }
    Ok(targets)
}

/// A username target is only the candidate lookup key. The effect boundary
/// requires Telegram itself to still report that exact current username for the
/// resolved numeric ID; missing, reassigned, or unavailable names fail closed.
fn verify_live_username(member: &teloxide::types::User, target: &Target) -> anyhow::Result<()> {
    let Some(requested) = target.requested_username() else {
        return Ok(());
    };
    let live = member.username.as_deref().map(str::to_ascii_lowercase);
    if member.id.0 != target.user_id as u64 || live.as_deref() != Some(requested) {
        anyhow::bail!(
            "@{requested} больше не подтверждается Telegram для пользователя {}; укажи reply или Telegram ID, если нужен именно этот участник",
            target.user_id
        );
    }
    Ok(())
}

/// Re-checks username provenance immediately before a Telegram effect. The
/// earlier preflight is not enough: a warn escalation or a resumed batch can
/// reach the effect boundary after an arbitrary delay.
async fn reverify_live_usernames(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    chat_id: ChatId,
    targets: &[Target],
) -> anyhow::Result<()> {
    for target in targets {
        if target.requested_username().is_none() {
            continue;
        }
        let member = bot
            .get_chat_member(chat_id, UserId(target.user_id as u64))
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "не удалось повторно проверить @{} для пользователя {}; действие остановлено",
                    target.requested_username().unwrap_or(""),
                    target.user_id
                )
            })?;
        verify_live_username(&member.user, target)?;
        if member.user.is_bot || member.kind.is_privileged() {
            anyhow::bail!("ботов и администраторов нельзя включать в ручное наказание");
        }
    }
    Ok(())
}

fn validate_observed_restriction(
    observed: ObservedRestriction,
    local_restriction: Option<&str>,
    user_id: i64,
) -> anyhow::Result<()> {
    match observed {
        ObservedRestriction::Restricted
            if !matches!(local_restriction, Some("mute" | "auto_mute")) =>
        {
            anyhow::bail!(
                "у пользователя {user_id} есть ограничение Telegram, которого нет в журнале бота; действие остановлено"
            );
        }
        ObservedRestriction::Banned if local_restriction != Some("ban") => {
            anyhow::bail!(
                "у пользователя {user_id} есть внешний бан, которого нет в журнале бота; действие остановлено"
            );
        }
        _ => {}
    }
    Ok(())
}

fn observed_restriction(kind: &ChatMemberKind) -> ObservedRestriction {
    match kind {
        ChatMemberKind::Restricted(_) => ObservedRestriction::Restricted,
        ChatMemberKind::Banned(_) => ObservedRestriction::Banned,
        _ => ObservedRestriction::None,
    }
}

async fn maybe_check_targets(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    pool: &PgPool,
    chat_id: ChatId,
    kind: CommandKind,
    targets: Vec<Target>,
    batch_id: Option<i64>,
) -> anyhow::Result<Vec<Target>> {
    if matches!(
        kind,
        CommandKind::Mute
            | CommandKind::Ban
            | CommandKind::Warn
            | CommandKind::Unmute
            | CommandKind::Unban
    ) {
        checked_targets(bot, pool, chat_id, kind, &targets, batch_id).await
    } else if kind == CommandKind::Unwarn {
        reverify_live_usernames(bot, chat_id, &targets).await?;
        Ok(targets)
    } else {
        Ok(targets)
    }
}

async fn apply_batch_restriction(
    context: BatchContext<'_>,
    targets: &[Target],
    kind: CommandKind,
    duration: Option<std::time::Duration>,
    reason: Option<&str>,
    automatic: bool,
) -> anyhow::Result<BatchOutcome> {
    let BatchContext {
        bot,
        pool,
        batch_id,
        chat_id,
        actor_id,
    } = context;
    let action = if automatic {
        "auto_mute"
    } else {
        match kind {
            CommandKind::Mute => "mute",
            CommandKind::Ban => "ban",
            _ => "auto_mute",
        }
    };
    reverify_live_usernames(bot, chat_id, targets).await?;
    let expires_at = duration.map(|duration| {
        Utc::now() + ChronoDuration::from_std(duration).expect("validated moderation duration")
    });
    let preparations = targets
        .iter()
        .map(|target| manual_moderation::ActionPreparation {
            batch_id,
            chat_id: chat_id.0,
            target_user_id: target.user_id,
            actor_user_id: actor_id,
            action,
            reason,
            expires_at,
            automatic,
        })
        .collect::<Vec<_>>();
    // Reserve and validate every target in one transaction before making the
    // first Telegram call, so a later DB conflict cannot produce a partial batch.
    // Execution itself goes through the shared moderation executor; this
    // adapter only formats its per-target outcomes.
    let store = manual_moderation::PgModerationStore::new(pool.clone());
    let telegram =
        crate::telegram::restriction_port::TeloxideRestrictionPort::new(bot.inner(), chat_id);
    // Automatic escalation is always a restrict (auto_mute), even if a
    // future caller passes kind=Ban with automatic=true; the historical
    // Ban+automatic combination is unreachable from current callers.
    let sanction_kind = if action == "ban" {
        manual_moderation::types::SanctionKind::Ban
    } else if automatic {
        manual_moderation::types::SanctionKind::AutoMute
    } else {
        manual_moderation::types::SanctionKind::Mute
    };
    let target_ids: Vec<i64> = targets.iter().map(|target| target.user_id).collect();
    let executed = manual_moderation::execute_restriction_batch(
        &store,
        &telegram,
        &preparations,
        &target_ids,
        sanction_kind,
    )
    .await?;
    let outcomes: Vec<OutcomeLine> = executed
        .into_iter()
        .map(|outcome| match outcome {
            manual_moderation::TargetOutcome::AlreadyLimited { user_id } => {
                OutcomeLine::person_suffix(
                    user_id,
                    target_username(targets, user_id),
                    " — ограничен уже".to_string(),
                )
            }
            manual_moderation::TargetOutcome::AlreadyApplied {
                user_id,
                expires_at,
            } => restriction_outcome_line(
                user_id,
                target_username(targets, user_id),
                action,
                expires_at,
                " уже применено",
            ),
            manual_moderation::TargetOutcome::PreviouslyFailed { user_id } => {
                OutcomeLine::person_suffix(
                    user_id,
                    target_username(targets, user_id),
                    " — предыдущее действие Telegram отклонил".to_string(),
                )
            }
            manual_moderation::TargetOutcome::Uncertain { user_id } => OutcomeLine::person_suffix(
                user_id,
                target_username(targets, user_id),
                " — исход действия не подтверждён; повтор запрещён".to_string(),
            ),
            manual_moderation::TargetOutcome::UnsupportedStatus { user_id, status } => {
                OutcomeLine::person_suffix(
                    user_id,
                    target_username(targets, user_id),
                    format!(" — неподдерживаемое состояние действия {status}"),
                )
            }
            manual_moderation::TargetOutcome::AlreadyRunning { user_id } => {
                OutcomeLine::person_suffix(
                    user_id,
                    target_username(targets, user_id),
                    " — действие уже запущено другим обработчиком".to_string(),
                )
            }
            manual_moderation::TargetOutcome::Applied {
                user_id,
                expires_at,
            } => restriction_outcome_line(
                user_id,
                target_username(targets, user_id),
                action,
                expires_at,
                "",
            ),
            manual_moderation::TargetOutcome::AppliedUnrecorded { user_id } => {
                OutcomeLine::person_suffix(
                    user_id,
                    target_username(targets, user_id),
                    " — применено в Telegram, запись требует сверки".to_string(),
                )
            }
            manual_moderation::TargetOutcome::Rejected { user_id } => OutcomeLine::person_suffix(
                user_id,
                target_username(targets, user_id),
                " — Telegram отклонил действие".to_string(),
            ),
            manual_moderation::TargetOutcome::Unknown { user_id } => OutcomeLine::person_suffix(
                user_id,
                target_username(targets, user_id),
                " — результат Telegram неизвестен".to_string(),
            ),
        })
        .collect();
    Ok(BatchOutcome(outcomes))
}

async fn apply_batch_warnings(
    context: BatchContext<'_>,
    targets: &[Target],
    ttl: std::time::Duration,
    reason: Option<&str>,
) -> anyhow::Result<BatchOutcome> {
    let BatchContext {
        pool,
        batch_id,
        chat_id,
        actor_id,
        ..
    } = context;
    let warn_store = manual_moderation::PgModerationStore::new(pool.clone());
    let target_ids: Vec<i64> = targets.iter().map(|target| target.user_id).collect();
    let warning_results = manual_moderation::execute_warn_batch(
        &warn_store,
        batch_id,
        chat_id.0,
        &target_ids,
        actor_id,
        ttl,
        reason,
    )
    .await?;
    let mut outcomes = Vec::new();
    let mut escalation_targets = Vec::new();
    for (target, warning) in targets.iter().zip(warning_results) {
        if warning.should_escalate {
            escalation_targets.push(target.clone());
        }
        outcomes.push(OutcomeLine::person_suffix(
            target.user_id,
            target.requested_username().map(str::to_owned),
            format!(
                " — предупреждение №{} ({}/3 активных)",
                warning.action_id, warning.active_count
            ),
        ));
    }
    if !escalation_targets.is_empty() {
        let mutes = apply_batch_restriction(
            context,
            &escalation_targets,
            CommandKind::Mute,
            Some(WARNING_MUTE_DURATION),
            Some("автоматически: три активных предупреждения"),
            true,
        )
        .await?;
        outcomes.push(OutcomeLine::text(
            "Автомут по порогу трёх предупреждений:".to_string(),
        ));
        outcomes.extend(mutes.0);
    }
    Ok(BatchOutcome(outcomes))
}

/// Telegram-эффекты revoke-пути: ban снимается unban-вызовом, mute —
/// восстановлением chat-default прав (снимок получает из бота перед
/// батчем, как раньше). Классификация — единый `telegram_outcome_unknown`.
struct RevokeEffectPort<'a> {
    bot: &'a teloxide::adaptors::DefaultParseMode<Bot>,
    chat_id: ChatId,
    default_permissions: Option<ChatPermissions>,
}

#[async_trait::async_trait]
impl crate::features::manual_moderation::TelegramEffectPort for RevokeEffectPort<'_> {
    async fn apply_mute(
        &self,
        target_user_id: i64,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> crate::features::manual_moderation::EffectOutcome {
        let inner = crate::telegram::restriction_port::TeloxideRestrictionPort::new(
            self.bot.inner(),
            self.chat_id,
        );
        crate::features::manual_moderation::TelegramEffectPort::apply_mute(
            &inner,
            target_user_id,
            expires_at,
        )
        .await
    }

    async fn apply_ban(
        &self,
        target_user_id: i64,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> crate::features::manual_moderation::EffectOutcome {
        let inner = crate::telegram::restriction_port::TeloxideRestrictionPort::new(
            self.bot.inner(),
            self.chat_id,
        );
        crate::features::manual_moderation::TelegramEffectPort::apply_ban(
            &inner,
            target_user_id,
            expires_at,
        )
        .await
    }

    async fn restore_restriction(
        &self,
        target_user_id: i64,
        current_action: &str,
        previous: Option<&crate::features::manual_moderation::PreviousAction>,
    ) -> crate::features::manual_moderation::EffectOutcome {
        use crate::features::manual_moderation::EffectOutcome;
        let previous = previous.map(|prev| (prev.action.as_str(), prev.expires_at));
        match restore_action(
            self.bot,
            self.chat_id,
            target_user_id,
            current_action,
            previous,
            self.default_permissions.clone(),
        )
        .await
        {
            Ok(()) => EffectOutcome::Applied,
            Err(true) => EffectOutcome::Unknown,
            Err(false) => EffectOutcome::Rejected,
        }
    }

    async fn reapply_restriction(
        &self,
        target_user_id: i64,
        action: &str,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> crate::features::manual_moderation::EffectOutcome {
        let inner = crate::telegram::restriction_port::TeloxideRestrictionPort::new(
            self.bot.inner(),
            self.chat_id,
        );
        if action == "ban" {
            crate::features::manual_moderation::TelegramEffectPort::apply_ban(
                &inner,
                target_user_id,
                expires_at,
            )
            .await
        } else {
            crate::features::manual_moderation::TelegramEffectPort::apply_mute(
                &inner,
                target_user_id,
                expires_at,
            )
            .await
        }
    }

    async fn clear_restriction(
        &self,
        target_user_id: i64,
        action: &str,
    ) -> crate::features::manual_moderation::EffectOutcome {
        use crate::features::manual_moderation::EffectOutcome;
        match clear_restriction(
            self.bot,
            self.chat_id,
            target_user_id,
            action,
            self.default_permissions.clone(),
        )
        .await
        {
            Ok(()) => EffectOutcome::Applied,
            Err(error) => {
                if telegram_outcome_unknown(&error) {
                    EffectOutcome::Unknown
                } else {
                    EffectOutcome::Rejected
                }
            }
        }
    }
}

async fn revoke_restrictions(
    context: BatchContext<'_>,
    targets: &[Target],
    expected_action: &str,
    reason: Option<&str>,
) -> anyhow::Result<BatchOutcome> {
    let BatchContext {
        bot,
        pool,
        batch_id,
        chat_id,
        actor_id,
    } = context;
    let default_permissions = if expected_action == "mute" {
        match default_chat_permissions(bot, chat_id).await {
            Ok(permissions) => Some(permissions),
            Err(_) => {
                return Ok(BatchOutcome::text(
                    "Снятие не выполнено: не удалось получить права чата; действий не изменено."
                        .to_string(),
                ));
            }
        }
    } else {
        None
    };
    reverify_live_usernames(bot, chat_id, targets).await?;
    let target_user_ids: Vec<i64> = targets.iter().map(|target| target.user_id).collect();
    let store = manual_moderation::PgModerationStore::new(pool.clone());
    let telegram = RevokeEffectPort {
        bot,
        chat_id,
        default_permissions: default_permissions.clone(),
    };
    let executed = manual_moderation::execute_revoke_batch(
        &store,
        &telegram,
        batch_id,
        chat_id.0,
        &target_user_ids,
        actor_id,
        expected_action,
        reason,
    )
    .await?;
    let username_of = |user_id: i64| target_username(targets, user_id);
    let outcomes: Vec<OutcomeLine> = executed
        .into_iter()
        .map(|outcome| match outcome {
            manual_moderation::RevokeOutcome::NoActiveMeasure { user_id } => {
                OutcomeLine::person_suffix(
                    user_id,
                    username_of(user_id),
                    " — активная мера бота не найдена".to_string(),
                )
            }
            manual_moderation::RevokeOutcome::AlreadyRevoked { user_id } => {
                OutcomeLine::person_suffix(
                    user_id,
                    username_of(user_id),
                    " — ограничение уже снято".to_string(),
                )
            }
            manual_moderation::RevokeOutcome::PreviouslyFailed { user_id } => {
                OutcomeLine::person_suffix(
                    user_id,
                    username_of(user_id),
                    " — Telegram отклонил снятие".to_string(),
                )
            }
            manual_moderation::RevokeOutcome::Uncertain { user_id } => OutcomeLine::person_suffix(
                user_id,
                username_of(user_id),
                " — исход Telegram неизвестен; повтор запрещён".to_string(),
            ),
            manual_moderation::RevokeOutcome::UnsupportedStatus { user_id, status } => {
                OutcomeLine::person_suffix(
                    user_id,
                    username_of(user_id),
                    format!(" — неподдерживаемое состояние операции {status}"),
                )
            }
            manual_moderation::RevokeOutcome::AlreadyRunning { user_id } => {
                OutcomeLine::person_suffix(
                    user_id,
                    username_of(user_id),
                    " — снятие уже запущено другим обработчиком".to_string(),
                )
            }
            manual_moderation::RevokeOutcome::Revoked { user_id } => OutcomeLine::person_suffix(
                user_id,
                username_of(user_id),
                " — ограничение снято".to_string(),
            ),
            manual_moderation::RevokeOutcome::Rejected { user_id } => OutcomeLine::person_suffix(
                user_id,
                username_of(user_id),
                " — Telegram отклонил снятие".to_string(),
            ),
            manual_moderation::RevokeOutcome::Unknown { user_id } => OutcomeLine::person_suffix(
                user_id,
                username_of(user_id),
                " — результат Telegram неизвестен".to_string(),
            ),
        })
        .collect();
    Ok(BatchOutcome(outcomes))
}

async fn revoke_warning_batch(
    pool: &PgPool,
    batch_id: i64,
    chat_id: i64,
    actor_id: i64,
    targets: &[Target],
    selection: manual_moderation::WarningSelection,
    reason: Option<&str>,
) -> anyhow::Result<BatchOutcome> {
    let mut outcomes = Vec::new();
    for target in targets {
        let revoked = manual_moderation::revoke_warnings(
            pool,
            batch_id,
            chat_id,
            target.user_id,
            actor_id,
            selection,
            reason,
        )
        .await?;
        outcomes.push(OutcomeLine::person_suffix(
            target.user_id,
            target.requested_username().map(str::to_owned),
            if revoked.is_empty() {
                " — активных предупреждений не найдено".to_string()
            } else {
                format!(
                    " — отозваны предупреждения {}",
                    revoked
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
        ));
    }
    Ok(BatchOutcome(outcomes))
}

async fn render_warnings(
    pool: &PgPool,
    chat_id: i64,
    targets: &[Target],
) -> anyhow::Result<BatchOutcome> {
    let mut lines = Vec::new();
    for target in targets {
        let warnings = manual_moderation::list_warnings(pool, chat_id, target.user_id, 20).await?;
        lines.push(OutcomeLine::person_suffix(
            target.user_id,
            target.requested_username().map(str::to_owned),
            format!(
                " — активных: {}",
                manual_moderation::active_warning_count(pool, chat_id, target.user_id).await?
            ),
        ));
        for warning in warnings {
            lines.push(format_action_line(&warning));
        }
    }
    Ok(if lines.is_empty() {
        BatchOutcome::text("Укажи цель reply, ID или известным @username.".to_string())
    } else {
        BatchOutcome(lines)
    })
}

async fn render_modlog(
    pool: &PgPool,
    chat_id: i64,
    targets: &[Target],
    limit: i64,
) -> anyhow::Result<BatchOutcome> {
    let target = targets.first().map(|target| target.user_id);
    let actions = manual_moderation::list_actions(pool, chat_id, target, limit).await?;
    Ok(if actions.is_empty() {
        BatchOutcome::text("Записей модерации нет.".to_string())
    } else {
        BatchOutcome(actions.iter().map(format_action_line).collect::<Vec<_>>())
    })
}

async fn undo_latest_batch(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    pool: &PgPool,
    undo_batch_id: i64,
    chat_id: ChatId,
    actor_id: i64,
) -> anyhow::Result<BatchOutcome> {
    let Some(batch_id) = manual_moderation::latest_batch(pool, chat_id.0, actor_id).await? else {
        return Ok(BatchOutcome::text(
            "Нет ранее применённых команд модерации для отмены.".to_string(),
        ));
    };
    let actions = manual_moderation::actions_in_batch(pool, batch_id).await?;
    let needs_default_permissions = actions.iter().any(|action| {
        matches!(action.action.as_str(), "mute" | "auto_mute")
            && matches!(action.status.as_str(), "applied" | "revoked")
    });
    let default_permissions = if needs_default_permissions {
        match default_chat_permissions(bot, chat_id).await {
            Ok(permissions) => Some(permissions),
            Err(_) => {
                return Ok(BatchOutcome::text(
                    "Отмена не выполнена: не удалось получить права чата; действий не изменено."
                        .to_string(),
                ));
            }
        }
    } else {
        None
    };
    let mut outcomes = Vec::new();
    let mut checked_targets = HashSet::new();
    for action in &actions {
        if !checked_targets.insert(action.target_user_id) {
            continue;
        }
        let member = match bot
            .get_chat_member(chat_id, UserId(action.target_user_id as u64))
            .await
        {
            Ok(member) => member,
            Err(_) => {
                return Ok(BatchOutcome(vec![OutcomeLine(vec![
                    Segment::Text(
                        "Отмена не выполнена: не удалось проверить пользователя ".to_string(),
                    ),
                    Segment::Person {
                        user_id: action.target_user_id,
                        username: None,
                    },
                    Segment::Text("; ни одно действие не изменено.".to_string()),
                ])]));
            }
        };
        if member.user.is_bot || member.kind.is_privileged() {
            return Ok(BatchOutcome(vec![OutcomeLine(vec![
                Segment::Text("Отмена не выполнена: пользователь ".to_string()),
                Segment::Person {
                    user_id: action.target_user_id,
                    username: None,
                },
                Segment::Text(
                    " теперь бот или администратор; ни одно действие не изменено.".to_string(),
                ),
            ])]));
        }
        // Сверяем все видимые ограничения до первого изменения Telegram.
        let has_restriction_action = actions.iter().any(|candidate| {
            candidate.target_user_id == action.target_user_id
                && matches!(candidate.action.as_str(), "mute" | "ban" | "auto_mute")
                && matches!(candidate.status.as_str(), "applied" | "revoked")
        });
        if has_restriction_action {
            let local_restriction = manual_moderation::active_restriction_action(
                pool,
                chat_id.0,
                action.target_user_id,
            )
            .await?;
            if let Err(error) = validate_observed_restriction(
                observed_restriction(&member.kind),
                local_restriction.as_deref(),
                action.target_user_id,
            ) {
                return Ok(BatchOutcome::text(format!(
                    "Отмена не выполнена: {error}; ни одно действие не изменено."
                )));
            }
        }
    }
    for action in actions {
        match manual_moderation::claim_undo_action(
            pool,
            undo_batch_id,
            batch_id,
            action.id,
            actor_id,
        )
        .await?
        {
            UndoClaim::WarningRevoked => outcomes.push(OutcomeLine::person_suffix(
                action.target_user_id,
                None,
                format!(" — предупреждение #{} отменено", action.id),
            )),
            UndoClaim::WarningRestored => outcomes.push(OutcomeLine::person_suffix(
                action.target_user_id,
                None,
                format!(" — предупреждение #{} восстановлено", action.id),
            )),
            UndoClaim::Conflict => outcomes.push(OutcomeLine::person_suffix(
                action.target_user_id,
                None,
                " — пропуск: после команды появилось более новое действие или исход не подтверждён"
                    .to_string(),
            )),
            UndoClaim::Expired => outcomes.push(OutcomeLine::person_suffix(
                action.target_user_id,
                None,
                " — пропуск: мера уже истекла".to_string(),
            )),
            claim @ (UndoClaim::RestrictionClaimed | UndoClaim::RestrictionReapplyClaimed) => {
                let reapply = claim == UndoClaim::RestrictionReapplyClaimed;
                let claimed = crate::features::manual_moderation::ClaimedUndo {
                    action_id: action.id,
                    user_id: action.target_user_id,
                    action: action.action.clone(),
                    expires_at: action.expires_at,
                    reapply,
                };
                let undo_store = manual_moderation::PgModerationStore::new(pool.clone());
                let undo_telegram = RevokeEffectPort {
                    bot,
                    chat_id,
                    default_permissions: default_permissions.clone(),
                };
                let executed = manual_moderation::execute_undo_claimed(
                    &undo_store,
                    &undo_telegram,
                    undo_batch_id,
                    actor_id,
                    std::slice::from_ref(&claimed),
                )
                .await?;
                let suffix = match &executed[0] {
                    manual_moderation::UndoExecutionOutcome::AlreadyRunning { .. } => {
                        " — отмена уже запущена другим обработчиком".to_string()
                    }
                    manual_moderation::UndoExecutionOutcome::Restored {
                        previous_action, ..
                    } => format!(
                        " — {}",
                        previous_action.as_deref().map_or(
                            "ограничение снято",
                            |old| {
                                if old == "ban" {
                                    "предыдущий бан восстановлен"
                                } else {
                                    "предыдущий mute восстановлен"
                                }
                            }
                        )
                    ),
                    manual_moderation::UndoExecutionOutcome::Reapplied { action, .. } => {
                        format!(
                            " — {}",
                            if action == "ban" {
                                "бан восстановлен"
                            } else {
                                "мут восстановлен"
                            }
                        )
                    }
                    manual_moderation::UndoExecutionOutcome::Rejected { reapply, .. } => {
                        format!(
                            " — {}",
                            if *reapply {
                                "Telegram отклонил восстановление"
                            } else {
                                "Telegram отклонил отмену"
                            }
                        )
                    }
                    manual_moderation::UndoExecutionOutcome::Unknown { .. } => {
                        " — результат Telegram неизвестен".to_string()
                    }
                };
                outcomes.push(OutcomeLine::person_suffix(
                    action.target_user_id,
                    None,
                    suffix,
                ));
            }
        }
    }
    Ok(if outcomes.is_empty() {
        BatchOutcome::text("В отменяемой команде не осталось активных действий.".to_string())
    } else {
        BatchOutcome(outcomes)
    })
}

/// Teloxide implementation of the shared executor's Telegram port.
/// Error classification lives exactly here (single point for sanctions):
/// network/invalid-JSON transport failures are `Unknown`, everything
/// else (including local validation errors) is a definitive `Rejected`.
async fn clear_restriction(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    chat_id: ChatId,
    user_id: i64,
    action: &str,
    default_permissions: Option<ChatPermissions>,
) -> Result<(), teloxide::RequestError> {
    if action == "ban" {
        bot.unban_chat_member(chat_id, UserId(user_id as u64))
            .only_if_banned(true)
            .await
            .map(|_| ())
    } else {
        let permissions = default_permissions.ok_or_else(|| {
            teloxide::RequestError::Io(
                std::io::Error::other("chat permissions were not preflighted").into(),
            )
        })?;
        bot.restrict_chat_member(chat_id, UserId(user_id as u64), permissions)
            .use_independent_chat_permissions(true)
            .await
            .map(|_| ())
    }
}

async fn restore_action(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    chat_id: ChatId,
    user_id: i64,
    current_action: &str,
    previous: Option<(&str, Option<chrono::DateTime<Utc>>)>,
    default_permissions: Option<ChatPermissions>,
) -> Result<(), bool> {
    let Some((previous_action, previous_expires_at)) = previous else {
        return clear_restriction(bot, chat_id, user_id, current_action, default_permissions)
            .await
            .map_err(|error| telegram_outcome_unknown(&error));
    };
    if current_action == "ban" && previous_action != "ban" {
        bot.unban_chat_member(chat_id, UserId(user_id as u64))
            .only_if_banned(true)
            .await
            .map_err(|error| telegram_outcome_unknown(&error))?;
    }
    if previous_action == "ban" {
        let request = bot.ban_chat_member(chat_id, UserId(user_id as u64));
        match previous_expires_at {
            Some(expires_at) => request
                .until_date(
                    crate::telegram::restriction_port::safe_telegram_until_date(expires_at)
                        .map_err(|_| true)?,
                )
                .await
                .map(|_| ())
                .map_err(|error| telegram_outcome_unknown(&error)),
            None => request
                .await
                .map(|_| ())
                .map_err(|error| telegram_outcome_unknown(&error)),
        }
    } else {
        bot.restrict_chat_member(chat_id, UserId(user_id as u64), ChatPermissions::empty())
            .use_independent_chat_permissions(true)
            .until_date(
                crate::telegram::restriction_port::safe_telegram_until_date(
                    previous_expires_at.ok_or(true)?,
                )
                .map_err(|_| true)?,
            )
            .await
            .map(|_| ())
            // A failed restore after unbanning has already changed Telegram state.
            .map_err(|_| true)
    }
}

async fn default_chat_permissions(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    chat_id: ChatId,
) -> Result<ChatPermissions, teloxide::RequestError> {
    let info = bot.get_chat(chat_id).await?;
    match info.kind {
        ChatFullInfoKind::Public(public) => match public.kind {
            ChatFullInfoPublicKind::Group(group) => group.permissions,
            ChatFullInfoPublicKind::Supergroup(supergroup) => supergroup.permissions,
            ChatFullInfoPublicKind::Channel(_) => None,
        },
        ChatFullInfoKind::Private(_) => None,
    }
    .ok_or_else(|| {
        teloxide::RequestError::Io(
            std::io::Error::other("chat default permissions unavailable").into(),
        )
    })
}

/// D15/D16: исход команды модерации как сегменты. Plain-форма хранится в
/// `result_text` батча и переигрывается как есть; HTML-форма отправляется
/// при свежем выполнении (Person — кликабельная ссылка на профиль).
#[derive(Debug, Clone)]
enum Segment {
    Text(String),
    Person {
        user_id: i64,
        username: Option<String>,
    },
    /// D6: native tg-time в HTML-форме; plain-форма хранит прежний
    /// UTC-текст для durable result_text.
    Time {
        unix: i64,
        plain: String,
    },
}

#[derive(Debug, Clone)]
struct OutcomeLine(Vec<Segment>);

impl OutcomeLine {
    fn text(text: String) -> Self {
        Self(vec![Segment::Text(text)])
    }

    fn person_suffix(user_id: i64, username: Option<String>, suffix: String) -> Self {
        Self(vec![
            Segment::Person { user_id, username },
            Segment::Text(suffix),
        ])
    }

    fn plain(&self) -> String {
        self.0
            .iter()
            .map(|segment| match segment {
                Segment::Text(text) => text.clone(),
                Segment::Person { user_id, .. } => user_id.to_string(),
                Segment::Time { plain, .. } => plain.clone(),
            })
            .collect()
    }

    fn html(&self, time: &teloxide::utils::time::TimeContext) -> String {
        self.0
            .iter()
            .map(|segment| match segment {
                Segment::Text(text) => Html::text(text).into_string(),
                Segment::Time { unix, .. } => {
                    teloxide::utils::time::DateTimeToken::instant_in_unix(
                        time,
                        *unix,
                        teloxide::utils::time::DateTimeFormat::DateTime,
                    )
                    .expect("recorded timestamp must fit into a Telegram timestamp")
                    .to_html()
                }
                Segment::Person { user_id, username } => {
                    let label = username.as_deref().map_or_else(
                        || user_id.to_string(),
                        |name| {
                            let name = name.trim();
                            if name.starts_with('@') {
                                name.to_owned()
                            } else {
                                format!("@{name}")
                            }
                        },
                    );
                    Html::link(
                        label,
                        crate::features::stats::types::profile_url_for(
                            *user_id,
                            username.as_deref(),
                        ),
                    )
                    .into_string()
                }
            })
            .collect()
    }
}

#[derive(Debug, Clone, Default)]
struct BatchOutcome(Vec<OutcomeLine>);

impl BatchOutcome {
    fn text(text: String) -> Self {
        Self(vec![OutcomeLine::text(text)])
    }

    fn plain(&self) -> String {
        self.0
            .iter()
            .map(OutcomeLine::plain)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn html(&self, time: &teloxide::utils::time::TimeContext) -> String {
        self.0
            .iter()
            .map(|line| line.html(time))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn target_username(targets: &[Target], user_id: i64) -> Option<String> {
    targets
        .iter()
        .find(|target| target.user_id == user_id)
        .and_then(|target| target.requested_username().map(str::to_owned))
}

fn human_action_label(action: &str) -> &'static str {
    match action {
        "mute" => "мут",
        "ban" => "бан",
        "warn" => "предупреждение",
        "auto_mute" => "автомут",
        _ => "действие",
    }
}

fn human_action_status(status: &str) -> &'static str {
    match status {
        "pending" => "ожидает",
        "processing" => "выполняется",
        "applied" => "применено",
        "failed" => "не удалось",
        "unknown" => "исход не подтверждён",
        "revoked" => "снято",
        "superseded" => "заменено",
        "expired" => "истекло",
        _ => "статус неизвестен",
    }
}

fn telegram_outcome_unknown(error: &teloxide::RequestError) -> bool {
    crate::telegram::restriction_port::classify_telegram_error(error)
        == manual_moderation::EffectOutcome::Unknown
}

/// D6: срок меры — Time-сегмент (native tg-time в HTML, UTC-текст в plain).
fn restriction_outcome_line(
    user_id: i64,
    username: Option<String>,
    action: &str,
    expires_at: Option<chrono::DateTime<Utc>>,
    tail: &str,
) -> OutcomeLine {
    let label = if action == "ban" {
        "бан"
    } else if action == "auto_mute" {
        "автомут"
    } else {
        "мут"
    };
    let mut segments = vec![Segment::Person { user_id, username }];
    match expires_at {
        Some(expires_at) => {
            segments.push(Segment::Text(format!(" — {label} до ")));
            segments.push(Segment::Time {
                unix: expires_at.timestamp(),
                plain: expires_at.format("%d.%m.%Y %H:%M UTC").to_string(),
            });
            segments.push(Segment::Text(tail.to_string()));
        }
        None => segments.push(Segment::Text(format!(" — {label} навсегда{tail}"))),
    }
    OutcomeLine(segments)
}

fn format_action_line(action: &ActionRecord) -> OutcomeLine {
    let reason = action
        .reason
        .as_deref()
        .map(|reason| format!(" — {}", reason))
        .unwrap_or_default();
    let source = if action.automatic {
        "авто"
    } else {
        "ручн."
    };
    let until = action.expires_at.map_or_else(
        || Segment::Text("навсегда".to_string()),
        |expires_at| Segment::Time {
            unix: expires_at.timestamp(),
            plain: expires_at.format("%d.%m.%Y %H:%M UTC").to_string(),
        },
    );
    OutcomeLine(vec![
        Segment::Text(format!("#{} ", action.id)),
        Segment::Person {
            user_id: action.target_user_id,
            username: None,
        },
        Segment::Text(format!(
            " — {} ({source}) → {} · ",
            human_action_label(&action.action),
            human_action_status(&action.status),
        )),
        Segment::Time {
            unix: action.created_at.timestamp(),
            plain: action.created_at.format("%d.%m.%Y %H:%M UTC").to_string(),
        },
        Segment::Text(" · до ".to_string()),
        until,
        Segment::Text(format!("{reason} · actor ")),
        Segment::Person {
            user_id: action.actor_user_id,
            username: None,
        },
    ])
}

pub(super) async fn send_reply(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    text: &str,
) -> ResponseResult<()> {
    send_reply_html(bot, msg, state, &Html::text(text).into_string()).await
}

/// Отправка уже построенного HTML (сегменты экранированы вызывающим;
/// сырая разметка допустима только из генераторов fork time API).
pub(super) async fn send_reply_html(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    html: &str,
) -> ResponseResult<()> {
    let ephemeral_enabled = state
        .config
        .chat_allows(msg.chat.id.0, |chat| chat.ephemeral_command_replies);
    let Some(audience) = service_messages::command_audience(msg, ephemeral_enabled) else {
        tracing::warn!(
            chat_id = msg.chat.id.0,
            message_id = msg.id.0,
            "suppressed manual moderation reply because the message has no eligible user sender"
        );
        return Ok(());
    };
    service_messages::send_html_reply(bot, msg.chat.id, msg.id, html.to_owned(), audience).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    fn test_time() -> teloxide::utils::time::TimeContext {
        teloxide::utils::time::TimeContext::from_name("Europe/Moscow")
            .expect("test time zone must be valid")
    }

    use super::*;
    use axum::{Json, Router, body::Bytes, extract::State, http::Uri, routing::post};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct MemberStub {
        calls: Mutex<Vec<String>>,
        replies: Mutex<Vec<Value>>,
        effects: Mutex<Vec<(String, i64)>>,
        username: Mutex<Option<String>>,
        api_error: Mutex<bool>,
        ack_false: Mutex<bool>,
    }

    async fn member_api(State(stub): State<Arc<MemberStub>>, uri: Uri, body: Bytes) -> Json<Value> {
        let method = uri
            .path()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_lowercase();
        stub.calls.lock().unwrap().push(method.clone());
        if method == "getme" {
            return Json(
                json!({"ok":true,"result":{"id":9001,"is_bot":true,"first_name":"Fake","username":"fixture_bot",
                    "can_join_groups":true,"can_read_all_group_messages":false,
                    "supports_inline_queries":false,"needs_inline_query_location":false,
                    "can_connect_to_business":false,"supports_guest_queries":false,
                    "supports_join_request_queries":false,"has_topics_enabled":false,
                    "allows_users_to_create_topics":false,"has_topic_sidebar":false,
                    "can_manage_bots":false,"has_main_web_app":false}}),
            );
        }
        let payload: Value = serde_json::from_slice(&body).unwrap();
        if method == "sendmessage" {
            stub.replies.lock().unwrap().push(payload["text"].clone());
            return Json(
                json!({"ok":true,"result":{"message_id": 700,"date":1700000000,
                "chat":{"id":payload["chat_id"],"type":"supergroup","title":"Fixture"},
                "text":payload["text"]}}),
            );
        }
        if matches!(method.as_str(), "banchatsenderchat" | "unbanchatsenderchat") {
            assert!(payload.get("user_id").is_none());
            stub.effects
                .lock()
                .unwrap()
                .push((method, payload["sender_chat_id"].as_i64().unwrap()));
            if *stub.api_error.lock().unwrap() {
                return Json(
                    json!({"ok":false,"error_code":400,"description":"synthetic ambiguous effect"}),
                );
            }
            if *stub.ack_false.lock().unwrap() {
                return Json(json!({"ok":true,"result":false}));
            }
            return Json(json!({"ok":true,"result":true}));
        }
        let user_id = payload["user_id"].as_i64().expect("user id");
        if matches!(method.as_str(), "banchatmember" | "restrictchatmember") {
            stub.effects.lock().unwrap().push((method, user_id));
            return Json(json!({"ok":true,"result":true}));
        }
        if matches!(user_id, 9001 | 9002) {
            return Json(
                json!({"ok":true,"result":{"status":"creator","is_anonymous":false,
                "user":{"id":user_id,"is_bot":user_id==9001,"first_name":"Fixture"}}}),
            );
        }
        if *stub.api_error.lock().unwrap() {
            return Json(json!({"ok": false, "error_code": 400, "description": "fixture failure"}));
        }
        assert_eq!(method, "getchatmember");
        let mut user = json!({"id": user_id, "is_bot": false, "first_name": "Fixture"});
        if let Some(username) = stub.username.lock().unwrap().clone() {
            user["username"] = json!(username);
        }
        Json(json!({"ok": true, "result": {"status": "member", "user": user}}))
    }

    async fn fake_member_bot(stub: Arc<MemberStub>) -> teloxide::adaptors::DefaultParseMode<Bot> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = Router::new().fallback(post(member_api)).with_state(stub);
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Bot::new("fixture-token")
            .set_api_url(format!("http://{address}/").parse().unwrap())
            .parse_mode(teloxide::types::ParseMode::Html)
    }

    async fn assert_manual_channel_path(pool: &PgPool) {
        use crate::features::manual_moderation::sender_chat::{self, Action, Request, Reservation};
        let mut config = crate::config::test_config();
        let chat_id = -1_009_900_000_101i64;
        let sender_id = -1_009_900_000_102i64;
        let chat = config.community.chats.get_mut("main").unwrap();
        chat.id = chat_id;
        chat.ingest = true;
        chat.moderation = true;
        config.chat_registry = crate::community::ChatRegistry::new(&config.community).unwrap();
        let state = AppState::new(pool.clone(), config);
        let stub = Arc::new(MemberStub::default());
        let bot = fake_member_bot(stub.clone()).await;
        let base = (Utc::now().timestamp_micros().unsigned_abs() % 500_000_000) as i32;
        let message = |id, actor, sender, auto_forward| -> Message {
            serde_json::from_value(json!({"message_id":id,"date":1700000000,
              "chat":{"id":chat_id,"type":"supergroup","title":"Synthetic"},
              "from":{"id":actor,"is_bot":false,"first_name":"Actor"},"text":"synthetic command",
              "reply_to_message":{"message_id":1,"date":1700000000,
                "chat":{"id":chat_id,"type":"supergroup","title":"Synthetic"},
                "sender_chat":{"id":sender,"type":"channel","title":"Synthetic"},
                "is_automatic_forward":auto_forward,"text":"Synthetic channel comment"}}))
            .unwrap()
        };
        let ban = message(base, 9002, sender_id, false);
        handle(&bot, &ban, &state, CommandKind::Ban, "")
            .await
            .unwrap();
        handle(&bot, &ban, &state, CommandKind::Ban, "")
            .await
            .unwrap();
        assert_eq!(
            stub.effects.lock().unwrap().as_slice(),
            &[("banchatsenderchat".into(), sender_id)]
        );
        handle(
            &bot,
            &message(base + 1, 9002, sender_id, false),
            &state,
            CommandKind::Unban,
            "",
        )
        .await
        .unwrap();
        assert_eq!(
            stub.effects.lock().unwrap()[1],
            ("unbanchatsenderchat".into(), sender_id)
        );
        for (offset, actor, sender, auto_forward, args) in [
            (2, 9003, sender_id, false, ""),
            (3, 9002, sender_id, true, ""),
            (4, 9002, chat_id, false, ""),
            (5, 9002, sender_id, false, "1h"),
            (0, 9002, sender_id - 1, false, ""),
        ] {
            handle(
                &bot,
                &message(base + offset, actor, sender, auto_forward),
                &state,
                CommandKind::Ban,
                args,
            )
            .await
            .unwrap();
        }
        assert_eq!(stub.effects.lock().unwrap().len(), 2);
        *stub.api_error.lock().unwrap() = true;
        let uncertain = message(base + 6, 9002, sender_id, false);
        handle(&bot, &uncertain, &state, CommandKind::Ban, "")
            .await
            .unwrap();
        handle(&bot, &uncertain, &state, CommandKind::Ban, "")
            .await
            .unwrap();
        handle(
            &bot,
            &message(base + 7, 9002, sender_id, false),
            &state,
            CommandKind::Unban,
            "",
        )
        .await
        .unwrap();
        assert_eq!(stub.effects.lock().unwrap().len(), 3);
        assert!(
            stub.replies
                .lock()
                .unwrap()
                .iter()
                .any(|v| v.as_str().unwrap_or("").contains("не подтвердил"))
        );
        // Два конкурентных claims и crash сразу после durable reserve.
        let a = Request {
            chat_id,
            command_message_id: base + 8,
            sender_chat_id: sender_id - 5,
            actor_user_id: 9002,
            action: Action::Ban,
            reason: None,
        };
        let b = Request {
            command_message_id: base + 9,
            action: Action::Unban,
            ..a
        };
        let (x, y) = tokio::join!(
            sender_chat::reserve(pool, &a),
            sender_chat::reserve(pool, &b)
        );
        let results = [x.unwrap(), y.unwrap()];
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Reservation::Started(_)))
                .count(),
            1
        );
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Reservation::Busy(_)))
                .count(),
            1
        );
        let id = results
            .iter()
            .find_map(|r| {
                if let Reservation::Started(id) = r {
                    Some(*id)
                } else {
                    None
                }
            })
            .unwrap();
        let c = Request {
            command_message_id: base + 10,
            sender_chat_id: sender_id - 6,
            ..a
        };
        let (channel, user) = tokio::join!(
            sender_chat::reserve(pool, &c),
            manual_moderation::create_batch(pool, chat_id, 9002, base + 10, "ban")
        );
        assert_ne!(
            channel.is_ok(),
            user.is_ok(),
            "one command cannot reserve both target types"
        );
        assert!(
            resolve_target_requests(
                pool,
                chat_id,
                &[crate::telegram::identity::CHANNEL_SENDER_PROXY_ID.to_string()],
                None
            )
            .await
            .is_err()
        );
        sender_chat::finish(pool, id, false).await.unwrap();
        assert!(matches!(
            sender_chat::reserve(pool, &a).await.unwrap(),
            Reservation::Uncertain(_) | Reservation::Busy(_)
        ));
        let readable: bool = sqlx::query_scalar(
            "select has_table_privilege('nedobot_mcp_ro','manual_sender_chat_operations','SELECT')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(!readable);
        sqlx::query("delete from manual_moderation_events where chat_id=$1")
            .bind(chat_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("delete from manual_moderation_actions where chat_id=$1")
            .bind(chat_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("delete from manual_moderation_batches where chat_id=$1")
            .bind(chat_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("delete from manual_sender_chat_operations where chat_id=$1")
            .bind(chat_id)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn assert_channel_reconciliation(pool: &PgPool) {
        use crate::features::manual_moderation::sender_chat::{
            self, Action, ReconcileOutcome, Request, Reservation, Resolution,
        };
        let mut config = crate::config::test_config();
        let chat_id = -1_009_900_000_201i64;
        let first_channel = -1_009_900_000_202i64;
        let second_channel = -1_009_900_000_203i64;
        let third_channel = -1_009_900_000_204i64;
        let chat = config.community.chats.get_mut("main").unwrap();
        chat.id = chat_id;
        chat.ingest = true;
        chat.moderation = true;
        config.chat_registry = crate::community::ChatRegistry::new(&config.community).unwrap();
        let state = AppState::new(pool.clone(), config);
        let stub = Arc::new(MemberStub::default());
        let bot = fake_member_bot(stub.clone()).await;
        let base = (Utc::now().timestamp_micros().unsigned_abs() % 400_000_000) as i32;
        let message = |id: i32, sender: i64, reply_from: Option<i64>| -> Message {
            let mut reply = json!({
                "message_id": 1,
                "date": 1700000000,
                "chat": {"id": chat_id, "type": "supergroup", "title": "Synthetic"},
                "sender_chat": {"id": sender, "type": "channel", "title": "Одинаковый канал"},
                "is_automatic_forward": false,
                "text": "Synthetic channel comment"
            });
            if let Some(reply_from) = reply_from {
                reply["from"] = json!({
                    "id": reply_from,
                    "is_bot": true,
                    "first_name": "Channel"
                });
            }
            serde_json::from_value(json!({
                "message_id": id,
                "date": 1700000000,
                "chat": {"id": chat_id, "type": "supergroup", "title": "Synthetic"},
                "from": {"id": 9002, "is_bot": false, "first_name": "Actor"},
                "text": "synthetic command",
                "reply_to_message": reply
            }))
            .unwrap()
        };

        // Одинаковый title не объединяет каналы: identity — только sender_chat.id.
        handle(
            &bot,
            &message(base, first_channel, None),
            &state,
            CommandKind::Ban,
            "",
        )
        .await
        .unwrap();
        handle(
            &bot,
            &message(base + 1, second_channel, None),
            &state,
            CommandKind::Ban,
            "",
        )
        .await
        .unwrap();
        assert_eq!(
            stub.effects.lock().unwrap().as_slice(),
            &[
                ("banchatsenderchat".into(), first_channel),
                ("banchatsenderchat".into(), second_channel),
            ]
        );

        // Технический Channel_Bot в from не подменяет identity канала.
        handle(
            &bot,
            &message(base + 2, third_channel, Some(136817688)),
            &state,
            CommandKind::Ban,
            "",
        )
        .await
        .unwrap();
        assert_eq!(
            stub.effects.lock().unwrap().as_slice(),
            &[
                ("banchatsenderchat".into(), first_channel),
                ("banchatsenderchat".into(), second_channel),
                ("banchatsenderchat".into(), third_channel),
            ]
        );

        // Неопределённый исход можно подтвердить вручную без Telegram-вызова.
        *stub.api_error.lock().unwrap() = true;
        let uncertain = message(base + 3, first_channel, None);
        handle(&bot, &uncertain, &state, CommandKind::Ban, "")
            .await
            .unwrap();
        assert_eq!(stub.effects.lock().unwrap().len(), 4);
        let operation_id: i64 = sqlx::query_scalar(
            "select id from manual_moderation_actions where chat_id=$1 and target_kind='sender_chat' and target_user_id=$2 and status='unknown' order by id desc limit 1",
        )
        .bind(chat_id)
        .bind(first_channel)
        .fetch_one(pool)
        .await
        .unwrap();
        crate::telegram::manual_sender_chat::handle_reconcile(
            &bot,
            &message(base + 4, first_channel, None),
            &state,
            "",
        )
        .await
        .unwrap();
        assert!(
            stub.replies.lock().unwrap().iter().any(|value| {
                let text = value.as_str().unwrap_or("");
                text.contains(&format!("#{operation_id}"))
                    && text.contains(&first_channel.to_string())
            }),
            "replies={:?}",
            stub.replies.lock().unwrap()
        );

        crate::telegram::manual_sender_chat::handle_reconcile(
            &bot,
            &message(base + 5, first_channel, None),
            &state,
            &format!("{operation_id} not_applied -- проверил Telegram"),
        )
        .await
        .unwrap();
        let reconciled: (String, i64, String, Option<String>) = sqlx::query_as(
            "select a.status,o.reconciled_by,o.resolution,o.reconciliation_note from manual_moderation_actions a join manual_moderation_operations o on o.action_id=a.id where a.id=$1",
        )
        .bind(operation_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(reconciled.0, "failed");
        assert_eq!(reconciled.1, 9002);
        assert_eq!(reconciled.2, "not_applied");
        assert_eq!(reconciled.3.as_deref(), Some("проверил Telegram"));
        assert_eq!(
            stub.effects.lock().unwrap().len(),
            4,
            "reconciliation must not call Telegram"
        );
        assert_eq!(
            sender_chat::reconcile(pool, chat_id, operation_id, 9002, Resolution::Applied, None)
                .await
                .unwrap(),
            ReconcileOutcome::AlreadyResolved {
                status: "failed".to_string()
            }
        );

        // Повтор того же update не выполняет API-вызов после подтверждения.
        handle(&bot, &uncertain, &state, CommandKind::Ban, "")
            .await
            .unwrap();
        assert_eq!(stub.effects.lock().unwrap().len(), 4);
        assert!(stub.replies.lock().unwrap().iter().any(|value| {
            value
                .as_str()
                .unwrap_or("")
                .contains("подтверждена как невыполненная")
        }));

        // Новая команда той же цели снова разрешена.
        *stub.api_error.lock().unwrap() = false;
        handle(
            &bot,
            &message(base + 6, first_channel, None),
            &state,
            CommandKind::Ban,
            "",
        )
        .await
        .unwrap();
        assert_eq!(stub.effects.lock().unwrap().len(), 5);

        // Bot API false — не подтверждение успеха, операция остаётся unknown.
        *stub.ack_false.lock().unwrap() = true;
        handle(
            &bot,
            &message(base + 7, second_channel, None),
            &state,
            CommandKind::Ban,
            "",
        )
        .await
        .unwrap();
        *stub.ack_false.lock().unwrap() = false;
        let status: String = sqlx::query_scalar(
            "select status from manual_moderation_actions where chat_id=$1 and target_kind='sender_chat' and target_user_id=$2 order by id desc limit 1",
        )
        .bind(chat_id)
        .bind(second_channel)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(status, "unknown");
        assert!(
            stub.replies
                .lock()
                .unwrap()
                .iter()
                .any(|value| value.as_str().unwrap_or("").contains("не подтвердил"))
        );
        let operation_id: i64 = sqlx::query_scalar(
            "select id from manual_moderation_actions where chat_id=$1 and target_kind='sender_chat' and target_user_id=$2 and status='unknown' order by id desc limit 1",
        )
        .bind(chat_id)
        .bind(second_channel)
        .fetch_one(pool)
        .await
        .unwrap();
        crate::telegram::manual_sender_chat::handle_reconcile(
            &bot,
            &message(base + 8, second_channel, None),
            &state,
            &format!("{operation_id} applied -- бан действительно стоит"),
        )
        .await
        .unwrap();
        let status: String = sqlx::query_scalar(
            "select case status when 'processing' then 'started' else status end from manual_moderation_actions where id=$1",
        )
                .bind(operation_id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(status, "applied");

        // Crash сразу после reserve: started подтверждается только после grace.
        let request = Request {
            chat_id,
            command_message_id: base + 9,
            sender_chat_id: third_channel,
            actor_user_id: 9002,
            action: Action::Unban,
            reason: None,
        };
        let Reservation::Started(started_id) = sender_chat::reserve(pool, &request).await.unwrap()
        else {
            panic!("fresh channel operation must start");
        };
        crate::telegram::manual_sender_chat::handle_reconcile(
            &bot,
            &message(base + 10, third_channel, None),
            &state,
            &format!("{started_id} applied"),
        )
        .await
        .unwrap();
        let status: String =
            sqlx::query_scalar(
                "select case status when 'processing' then 'started' else status end from manual_moderation_actions where id=$1",
            )
                .bind(started_id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(status, "started");
        assert!(stub.replies.lock().unwrap().iter().any(|value| {
            value
                .as_str()
                .unwrap_or("")
                .contains("ещё может выполняться")
        }));
        sqlx::query(
            "update manual_moderation_actions set created_at=now()-interval '3 minutes' where id=$1",
        )
        .bind(started_id)
        .execute(pool)
        .await
        .unwrap();
        crate::telegram::manual_sender_chat::handle_reconcile(
            &bot,
            &message(base + 11, third_channel, None),
            &state,
            &format!("{started_id} applied -- разбан выполнен"),
        )
        .await
        .unwrap();
        let resolved: (String, String) = sqlx::query_as(
            "select a.status,o.resolution from manual_moderation_actions a join manual_moderation_operations o on o.action_id=a.id where a.id=$1",
        )
        .bind(started_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(resolved.0, "applied");
        assert_eq!(resolved.1, "applied");
        assert_eq!(
            sender_chat::reserve(pool, &request).await.unwrap(),
            Reservation::Succeeded
        );
        assert_eq!(
            sender_chat::reconcile(pool, chat_id, 999_999_999, 9002, Resolution::Applied, None)
                .await
                .unwrap(),
            ReconcileOutcome::NotFound
        );

        // 50 записей с длинными причинами не помещаются в одно сообщение:
        // список обязан оставаться постраничным и ограниченным по длине.
        let pagination_channel = -1_009_900_000_300i64;
        for index in 0..50 {
            let long_reason = "длинная причина ".repeat(100);
            let seeded = sender_chat::reserve(
                pool,
                &Request {
                    chat_id,
                    command_message_id: base + 20 + index,
                    sender_chat_id: pagination_channel - i64::from(index),
                    actor_user_id: 9002,
                    action: Action::Ban,
                    reason: Some(&long_reason),
                },
            )
            .await
            .unwrap();
            let Reservation::Started(seeded_id) = seeded else {
                panic!("pagination seed must reserve: {seeded:?}");
            };
            sender_chat::finish(pool, seeded_id, false).await.unwrap();
        }
        let replies_before = stub.replies.lock().unwrap().len();
        for (offset, args) in [(40, ""), (41, "7"), (42, "8")] {
            crate::telegram::manual_sender_chat::handle_reconcile(
                &bot,
                &message(base + offset, pagination_channel, None),
                &state,
                args,
            )
            .await
            .unwrap();
        }
        let (page1, page7, page8) = {
            let replies = stub.replies.lock().unwrap();
            (
                replies[replies_before].as_str().unwrap().to_string(),
                replies[replies_before + 1].as_str().unwrap().to_string(),
                replies[replies_before + 2].as_str().unwrap().to_string(),
            )
        };
        assert!(page1.contains("страница 1 из 7"), "{page1}");
        assert!(page1.contains("/channelops 2 — следующая"), "{page1}");
        assert!(page7.contains("страница 7 из 7"), "{page7}");
        assert!(page7.contains("/channelops 6 — предыдущая"), "{page7}");
        assert!(!page7.contains("следующая"), "{page7}");
        assert!(page8.contains("На странице 8 незавершённых операций нет"));
        assert!(page8.contains("доступны страницы 1..=7"));
        for page in [&page1, &page7, &page8] {
            assert!(page.encode_utf16().count() <= 4096);
        }

        sqlx::query("delete from manual_moderation_events where chat_id=$1")
            .bind(chat_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("delete from manual_moderation_actions where chat_id=$1")
            .bind(chat_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("delete from manual_moderation_batches where chat_id=$1")
            .bind(chat_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("delete from manual_sender_chat_operations where chat_id=$1")
            .bind(chat_id)
            .execute(pool)
            .await
            .unwrap();
    }

    fn parsed_ban(username: &str) -> ParsedCommand {
        parse_command(CommandKind::Ban, username).expect("synthetic ban command")
    }

    #[tokio::test]
    #[ignore = "run against the disposable local test database"]
    async fn username_sanctions_require_live_ownership_and_resume_preserves_provenance() {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .expect("TEST_DATABASE_URL must point to the disposable test database");
        let pool = PgPool::connect(&database_url).await.unwrap();
        crate::db::migrate(&pool).await.unwrap();
        assert_manual_channel_path(&pool).await;
        assert_channel_reconciliation(&pool).await;
        let suffix = (Utc::now().timestamp_micros().unsigned_abs() % 900_000_000) as i64;
        let chat_id = -1_008_970_032_163;
        let user_id = 9_320_000_000_000 + suffix;
        let username = format!("a{suffix:08x}");
        sqlx::query("insert into telegram_user_profiles(telegram_user_id, username) values($1,$2) on conflict (telegram_user_id) do update set username=excluded.username")
            .bind(user_id).bind(&username).execute(&pool).await.unwrap();
        sqlx::query("insert into telegram_chat_users(chat_id, telegram_user_id) values($1,$2) on conflict do nothing")
            .bind(chat_id).bind(user_id).execute(&pool).await.unwrap();
        sqlx::query("insert into telegram_username_aliases(username_normalized,telegram_peer_id,peer_type,source) values($1,$2,'user','profile_refresh')")
            .bind(&username).bind(user_id).execute(&pool).await.unwrap();

        let stub = Arc::new(MemberStub::default());
        *stub.username.lock().unwrap() = Some("renamed_away".to_string());
        let bot = fake_member_bot(stub.clone()).await;

        let resolved = resolve_target_requests(&pool, chat_id, &[format!("@{username}")], None)
            .await
            .unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].user_id, user_id);
        assert_eq!(resolved[0].requested_username(), Some(username.as_str()));

        let error = checked_targets(
            &bot,
            &pool,
            ChatId(chat_id),
            CommandKind::Ban,
            &resolved,
            None,
        )
        .await
        .expect_err("a reassigned username must fail closed");
        assert!(error.to_string().contains("больше не подтверждается"));
        assert_eq!(
            stub.calls.lock().unwrap().as_slice(),
            ["getchatmember"],
            "the mismatch must stop before any sanction API call"
        );

        // Reply and explicit numeric ID keep their normal policy.
        let reply = resolve_target_requests(&pool, chat_id, &[], Some(user_id))
            .await
            .unwrap();
        assert_eq!(
            reply[0].resolution_source,
            crate::features::manual_moderation::types::TargetResolutionSource::Reply
        );
        assert!(
            checked_targets(&bot, &pool, ChatId(chat_id), CommandKind::Ban, &reply, None)
                .await
                .is_ok()
        );
        let numeric = vec![Target::numeric(user_id)];
        assert!(
            checked_targets(
                &bot,
                &pool,
                ChatId(chat_id),
                CommandKind::Ban,
                &numeric,
                None
            )
            .await
            .is_ok()
        );

        // Resume rebuilds the same live-ownership obligation from the snapshot.
        let parsed = parsed_ban(&format!("@{username}"));
        let snapshot = BatchRequestSnapshot::from_parsed(&parsed, resolved.clone());
        let resumed = snapshot.resume_targets().unwrap();
        assert!(
            checked_targets(
                &bot,
                &pool,
                ChatId(chat_id),
                CommandKind::Ban,
                &resumed,
                None
            )
            .await
            .is_err()
        );
        let legacy = BatchRequestSnapshot {
            kind: CommandKind::Ban,
            target_user_ids: vec![user_id],
            targets: Vec::new(),
            duration_seconds: None,
            reason: None,
            warn_id: None,
            warn_all: false,
            limit: 20,
        };
        assert!(
            legacy.resume_targets().is_err(),
            "legacy snapshots fail closed"
        );

        // Missing username and API errors also fail closed.
        *stub.username.lock().unwrap() = None;
        assert!(
            checked_targets(
                &bot,
                &pool,
                ChatId(chat_id),
                CommandKind::Ban,
                &resolved,
                None
            )
            .await
            .is_err()
        );
        *stub.api_error.lock().unwrap() = true;
        assert!(
            checked_targets(
                &bot,
                &pool,
                ChatId(chat_id),
                CommandKind::Ban,
                &resolved,
                None
            )
            .await
            .is_err()
        );
        assert!(
            stub.calls
                .lock()
                .unwrap()
                .iter()
                .all(|method| method == "getchatmember"),
            "no sanction API method may be reached while ownership is unconfirmed"
        );

        let state = AppState::new(pool.clone(), crate::config::test_config());
        let message = |message_id, reply| {
            let chat = json!({"id":chat_id,"type":"supergroup","title":"Fixture"});
            let mut msg = json!({"message_id":message_id,"date":1700000000,"chat":chat,
                "from":{"id":9002,"is_bot":false,"first_name":"Fixture"},"text":"synthetic command"});
            if reply {
                msg["reply_to_message"] = json!({"message_id":44,"date":1700000000,"chat":chat,
                    "from":{"id":user_id,"is_bot":false,"first_name":"Fixture"},"text":"synthetic reply"});
            }
            serde_json::from_value::<Message>(msg).unwrap()
        };
        let first_message_id = (suffix as i32) * 2;
        let target = format!("@{}", username.to_ascii_uppercase());
        *stub.api_error.lock().unwrap() = false;
        *stub.username.lock().unwrap() = Some("renamed_away".into());
        for (index, kind) in [CommandKind::Ban, CommandKind::Mute, CommandKind::Warn]
            .into_iter()
            .enumerate()
        {
            let msg = message(first_message_id + index as i32, false);
            handle(&bot, &msg, &state, kind, &target).await.unwrap();
            assert!(
                manual_moderation::find_batch(&pool, chat_id, msg.id.0)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        let resume_msg = message(first_message_id + 3, false);
        manual_moderation::create_batch_with_request(
            &pool,
            chat_id,
            9002,
            resume_msg.id.0,
            "ban",
            &snapshot,
        )
        .await
        .unwrap();
        handle(&bot, &resume_msg, &state, CommandKind::Ban, &target)
            .await
            .unwrap();
        assert!(stub.effects.lock().unwrap().is_empty());
        handle(
            &bot,
            &message(first_message_id + 4, true),
            &state,
            CommandKind::Mute,
            "",
        )
        .await
        .unwrap();
        handle(
            &bot,
            &message(first_message_id + 5, false),
            &state,
            CommandKind::Ban,
            &user_id.to_string(),
        )
        .await
        .unwrap();
        assert_eq!(
            stub.effects.lock().unwrap().as_slice(),
            [
                ("restrictchatmember".into(), user_id),
                ("banchatmember".into(), user_id)
            ],
            "methods={:?}, replies={:?}",
            stub.calls.lock().unwrap(),
            stub.replies.lock().unwrap(),
        );

        sqlx::query("delete from telegram_username_aliases where username_normalized=$1")
            .bind(&username)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("delete from telegram_chat_users where chat_id=$1 and telegram_user_id=$2")
            .bind(chat_id)
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("delete from telegram_user_profiles where telegram_user_id=$1")
            .bind(user_id)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    #[test]
    fn escalation_action_uses_fixed_five_day_expiration() {
        assert_eq!(
            WARNING_MUTE_DURATION,
            std::time::Duration::from_secs(5 * 24 * 60 * 60)
        );
    }

    #[test]
    fn classify_telegram_error_matches_legacy_unknown_predicate() {
        use crate::features::manual_moderation::EffectOutcome;

        let io = teloxide::RequestError::Io(std::sync::Arc::new(std::io::Error::other("test")));
        assert_eq!(
            crate::telegram::restriction_port::classify_telegram_error(&io),
            EffectOutcome::Rejected
        );
        assert!(!telegram_outcome_unknown(&io));

        let invalid_json = teloxide::RequestError::InvalidJson {
            source: std::sync::Arc::new(
                serde_json::from_str::<serde_json::Value>("{").unwrap_err(),
            ),
            raw: "{".into(),
        };
        assert_eq!(
            crate::telegram::restriction_port::classify_telegram_error(&invalid_json),
            EffectOutcome::Unknown
        );
        assert!(telegram_outcome_unknown(&invalid_json));

        let api = teloxide::RequestError::Api(teloxide::ApiError::Unknown(
            "Bad Request: test".to_string(),
        ));
        assert_eq!(
            crate::telegram::restriction_port::classify_telegram_error(&api),
            EffectOutcome::Rejected
        );
        assert!(!telegram_outcome_unknown(&api));
    }

    #[test]
    fn temporary_telegram_restrictions_keep_a_margin_above_the_api_30_second_boundary() {
        assert!(
            crate::telegram::restriction_port::safe_telegram_until_date(
                Utc::now() + ChronoDuration::seconds(44)
            )
            .is_err()
        );
        assert!(
            crate::telegram::restriction_port::safe_telegram_until_date(
                Utc::now() + ChronoDuration::seconds(60)
            )
            .is_ok()
        );
    }

    #[test]
    fn moderation_messages_are_deleted_only_after_applied_negative_actions() {
        let action = |action: &str, status: &str| ActionRecord {
            id: 1,
            batch_id: 1,
            chat_id: -1001,
            target_user_id: 2,
            actor_user_id: 3,
            action: action.to_string(),
            reason: None,
            status: status.to_string(),
            created_at: Utc::now(),
            expires_at: None,
            supersedes_action_id: None,
            automatic: false,
        };

        assert!(should_delete_moderation_messages(
            CommandKind::Ban,
            &[action("ban", "applied")]
        ));
        assert!(should_delete_moderation_messages(
            CommandKind::Mute,
            &[action("mute", "applied")]
        ));
        assert!(should_delete_moderation_messages(
            CommandKind::Warn,
            &[action("warn", "applied")]
        ));
        assert!(!should_delete_moderation_messages(
            CommandKind::Ban,
            &[action("ban", "failed")]
        ));
        assert!(!should_delete_moderation_messages(
            CommandKind::Unban,
            &[action("ban", "applied")]
        ));
    }

    #[test]
    fn external_telegram_restrictions_fail_closed_without_matching_local_action() {
        assert!(validate_observed_restriction(ObservedRestriction::Restricted, None, 10).is_err());
        assert!(
            validate_observed_restriction(ObservedRestriction::Restricted, Some("mute"), 10)
                .is_ok()
        );
        assert!(
            validate_observed_restriction(ObservedRestriction::Restricted, Some("auto_mute"), 10)
                .is_ok()
        );
        assert!(
            validate_observed_restriction(ObservedRestriction::Restricted, Some("ban"), 10)
                .is_err()
        );
        assert!(validate_observed_restriction(ObservedRestriction::Banned, None, 10).is_err());
        assert!(
            validate_observed_restriction(ObservedRestriction::Banned, Some("ban"), 10).is_ok()
        );
        assert!(
            validate_observed_restriction(ObservedRestriction::Banned, Some("mute"), 10).is_err()
        );
        assert!(validate_observed_restriction(ObservedRestriction::None, None, 10).is_ok());
    }

    #[test]
    fn restriction_outcome_line_plain_matches_legacy_and_html_has_tg_time() {
        let expires = chrono::DateTime::from_timestamp(1_765_401_600, 0).unwrap();
        let applied = restriction_outcome_line(42, None, "mute", Some(expires), "");
        assert_eq!(applied.plain(), "42 — мут до 10.12.2025 21:20 UTC");
        let already = restriction_outcome_line(42, None, "ban", Some(expires), " уже применено");
        assert_eq!(
            already.plain(),
            "42 — бан до 10.12.2025 21:20 UTC уже применено"
        );
        let forever = restriction_outcome_line(42, None, "auto_mute", None, "");
        let forever_applied = restriction_outcome_line(42, None, "mute", None, " уже применено");
        assert_eq!(forever_applied.plain(), "42 — мут навсегда уже применено");
        assert_eq!(forever.plain(), "42 — автомут навсегда");
        let html = applied.html(&test_time());
        assert!(html.contains(r#"<tg-time unix="1765401600""#), "{html}");
        assert!(html.contains("tg://user?id=42"), "{html}");
        assert!(!html.contains("11.12.2025"), "{html}");
    }

    #[test]
    fn user_facing_error_hides_internal_db_errors() {
        let validation = anyhow::anyhow!("цель должна быть Telegram ID или @username");
        assert_eq!(
            user_facing_error(&validation),
            "цель должна быть Telegram ID или @username"
        );
        let internal: anyhow::Error = sqlx::Error::PoolClosed.into();
        let wrapped = internal.context("resolve username");
        let shown = user_facing_error(&wrapped);
        assert!(
            shown.contains("внутренней ошибки"),
            "internal error text leaked: {shown}"
        );
        assert!(!shown.contains("PoolClosed"), "{shown}");
        assert!(!shown.contains("closed"), "{shown}");
    }

    #[test]
    fn outcome_line_renders_plain_for_storage_and_html_for_send() {
        let line = OutcomeLine::person_suffix(
            42,
            Some("@artem".to_string()),
            " — применено <b>".to_string(),
        );
        assert_eq!(line.plain(), "42 — применено <b>");
        let html = line.html(&test_time());
        assert!(
            html.contains(r#"<a href="https://t.me/artem">@artem</a>"#),
            "{html}"
        );
        assert!(html.contains("&lt;b&gt;"), "{html}");

        let anonymous = OutcomeLine::person_suffix(7, None, " — ограничение снято".to_string());
        assert_eq!(anonymous.plain(), "7 — ограничение снято");
        assert!(
            anonymous
                .html(&test_time())
                .contains(r#"<a href="tg://user?id=7">7</a>"#),
            "{}",
            anonymous.html(&test_time())
        );

        let batch = BatchOutcome(vec![line, anonymous]);
        assert_eq!(batch.plain(), "42 — применено <b>\n7 — ограничение снято");
    }

    #[test]
    fn reason_output_is_escaped_before_telegram_html() {
        let action = ActionRecord {
            id: 1,
            batch_id: 1,
            chat_id: -1001,
            target_user_id: 2,
            actor_user_id: 3,
            action: "warn".to_string(),
            reason: Some("<script>".to_string()),
            status: "applied".to_string(),
            created_at: Utc::now(),
            expires_at: None,
            supersedes_action_id: None,
            automatic: false,
        };
        let line = format_action_line(&action);
        assert!(Html::text(line.plain()).as_str().contains("&lt;script&gt;"));
        // D16: человекочитаемые подписи вместо raw action/status.
        let plain = line.plain();
        assert!(plain.contains("предупреждение"), "{plain}");
        assert!(plain.contains("применено"), "{plain}");
        assert!(!plain.contains("warn"), "{plain}");
        assert!(!plain.contains("applied"), "{plain}");
        let html = line.html(&test_time());
        assert!(html.contains("<tg-time unix="), "{html}");
        assert!(html.contains("tg://user?id=2"), "{html}");
        assert!(html.contains("tg://user?id=3"), "{html}");
    }
    #[test]
    fn manual_kind_mapping_matches_legacy_restrict_table() {
        use crate::features::permissions::ManualModerationKind as K;
        for (command, expected_kind, expected_restrict) in [
            (CommandKind::Warn, K::Warn, true),
            (CommandKind::Mute, K::Mute, true),
            (CommandKind::Ban, K::Ban, true),
            (CommandKind::Unmute, K::Unmute, true),
            (CommandKind::Unban, K::Unban, true),
            (CommandKind::Undo, K::Undo, true),
            (CommandKind::Unwarn, K::Unwarn, false),
            (CommandKind::Warns, K::ReadLog, false),
            (CommandKind::Modlog, K::ReadLog, false),
        ] {
            let kind = manual_kind(command);
            assert_eq!(kind, expected_kind, "{command:?}");
            assert_eq!(
                kind.requires_restrict_right(),
                expected_restrict,
                "{command:?}"
            );
        }
    }
}
