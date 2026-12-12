#[cfg(feature = "ask")]
use std::future::Future;
#[cfg(feature = "ask")]
use teloxide::drafter::{DeliveryCertainty, DraftConfig, DraftFinishError, Drafter};
#[cfg(feature = "ask")]
use teloxide::types::{
    InputFile, InputRichBlock, InputRichBlockParagraph, InputRichBlockSectionHeading,
    InputRichBlockThinking, InputRichMessage, ReplyParameters, RichText,
};
use teloxide::{prelude::*, utils::command::BotCommands};
#[cfg(feature = "ask")]
use tokio::sync::mpsc;

#[cfg(feature = "ask")]
use crate::features::ask::chat_search::message_url;
#[cfg(feature = "ask")]
use crate::features::ask::conversation_memory::append_turn as append_conversation_turn;
#[cfg(feature = "ask")]
use crate::features::ask::notes::{add_chat_note, add_user_note};
#[cfg(feature = "ask")]
use crate::features::ask::repo;
#[cfg(feature = "ask")]
use crate::features::ask::service::AskService;
#[cfg(feature = "ask")]
use crate::features::ask::types::{
    AskCommandInput, AskFailureKind, AskProgress, AskRunStatus, AskSandboxFile,
    PendingConversationMemory,
};
#[cfg(feature = "auto-comment")]
use crate::features::first_comment::clean::{clean_post_for_llm, should_generate_comment};
#[cfg(feature = "auto-comment")]
use crate::features::first_comment::render::build_comment_html;
use crate::features::ingest::{ingest_message, is_managed_chat, managed_chat_allows};
use crate::features::stats::report::send_user_stats;
use crate::features::stats::strings::StatsStrings;
use crate::features::stats::types::{StatsPeriod, StatsRender};
#[cfg(feature = "moderation")]
use crate::features::{
    labels,
    reports::{self, ReportCreation},
    spam_review::is_chat_admin,
};
use crate::state::AppState;
#[cfg(feature = "ask")]
use crate::telegram::ask_drafter::AskDrafterBackend;
use crate::telegram::commands::Command;
use crate::telegram::custom_emoji::send_custom_emoji_ids;
#[cfg(feature = "ask")]
use crate::telegram::html::TELEGRAM_TEXT_LIMIT;
#[cfg(feature = "ask")]
use crate::telegram::media::{download_ask_sandbox_document, download_largest_photo_base64};
#[cfg(feature = "ask")]
use crate::telegram::render::escape_html;
use crate::telegram::service_messages::{self, MessageAudience};

mod actions;
mod read_only;

pub async fn handle_command(
    bot: teloxide::adaptors::DefaultParseMode<Bot>,
    msg: Message,
    cmd: Command,
    state: AppState,
) -> ResponseResult<()> {
    let pool = &state.pool;
    let config = &state.config;
    if !msg.chat.is_private() && !is_managed_chat(config, msg.chat.id.0) {
        tracing::debug!(chat_id = msg.chat.id.0, "ignored command from unknown chat");
        return Ok(());
    }
    // Health must still reply when PostgreSQL is unavailable: ordinary
    // command ingestion precedes routing and would otherwise swallow /ping.
    if let Command::Ping(args) = &cmd {
        return crate::telegram::ping::handle(&bot, &msg, &state, args).await;
    }
    #[cfg(feature = "manual-moderation")]
    if is_manual_moderation_command(&cmd)
        && !config.manual_moderation_enabled_for_chat(msg.chat.id.0)
    {
        return Ok(());
    }
    if is_managed_chat(config, msg.chat.id.0)
        && let Err(err) = ingest_message(pool, &msg, config).await
    {
        tracing::error!(%err, "failed to ingest command message");
        return Ok(());
    }
    let is_stats_command = matches!(
        &cmd,
        Command::StatsDay(_)
            | Command::StatsWeek(_)
            | Command::StatsMonth(_)
            | Command::Status(_)
            | Command::TopMsg(_)
            | Command::TopWord(_)
            | Command::TopReact(_)
            | Command::BottomMsg(_)
            | Command::UserStats(_)
            | Command::UserStatus(_)
            | Command::Me(_)
    );
    if is_stats_command && !stats_available(config, msg.chat.id.0, msg.chat.is_private()) {
        return Ok(());
    }
    #[cfg(feature = "moderation")]
    if matches!(&cmd, Command::Report(_))
        && !managed_chat_allows(config, msg.chat.id.0, |chat| chat.reports)
    {
        return Ok(());
    }

    let Some(cmd) = read_only::dispatch(&bot, &msg, &state, cmd).await? else {
        return Ok(());
    };
    let Some(cmd) = actions::dispatch(&bot, &msg, &state, cmd).await? else {
        return Ok(());
    };

    match cmd {
        Command::EmojiIds => {
            send_custom_emoji_ids(&bot, &msg, command_audience(&msg, &state)).await?;
        }
        #[cfg(feature = "emoji")]
        Command::Emoji => {
            crate::telegram::custom_emoji::send_custom_emojis(
                &bot,
                &msg,
                command_audience(&msg, &state),
            )
            .await?;
        }
        #[cfg(feature = "moderation")]
        Command::Qr => {
            crate::features::qr_url::handle_qr_command(
                &bot,
                &msg,
                &state,
                command_audience(&msg, &state),
            )
            .await?;
        }
        #[cfg(feature = "auto-comment")]
        Command::FormatTest(post_text) => {
            if !should_generate_comment(&post_text, config) {
                send_command_html(
                    &bot,
                    &msg,
                    &state,
                    "Пропускаю: в посте нет сигнатуры обычного поста, похоже на рекламу или служебный пост.",
                )
                .await?;
                return Ok(());
            }

            let clean_post = clean_post_for_llm(&post_text, config);
            let text = build_comment_html(&clean_post, config);
            send_command_html(&bot, &msg, &state, text).await?;
        }
        _ => unreachable!("all command routes were handled by the read-only or action adapters"),
    }

    Ok(())
}

fn command_audience(msg: &Message, state: &AppState) -> Option<MessageAudience> {
    command_audience_with_ephemeral_override(msg, state, false)
}

fn command_audience_for_args(
    msg: &Message,
    state: &AppState,
    args: &str,
) -> Option<MessageAudience> {
    let request_ephemeral = args.split_whitespace().any(is_ephemeral_flag);
    command_audience_with_ephemeral_override(msg, state, request_ephemeral)
}

fn command_audience_with_ephemeral_override(
    msg: &Message,
    state: &AppState,
    request_ephemeral: bool,
) -> Option<MessageAudience> {
    let ephemeral_enabled = request_ephemeral
        || state
            .config
            .chat_allows(msg.chat.id.0, |chat| chat.ephemeral_command_replies);
    let audience = service_messages::command_audience(msg, ephemeral_enabled);
    if audience.is_none() {
        tracing::warn!(
            chat_id = msg.chat.id.0,
            message_id = msg.id.0,
            "suppressed ephemeral command reply because the message has no eligible user sender"
        );
    }
    audience
}

async fn send_command_html(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    text: impl Into<String>,
) -> ResponseResult<Option<Message>> {
    let Some(audience) = command_audience(msg, state) else {
        return Ok(None);
    };
    service_messages::send_html(bot, msg.chat.id, text, audience)
        .await
        .map(Some)
}

#[cfg(feature = "moderation")]
async fn send_command_reply_html(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    text: impl Into<String>,
) -> ResponseResult<Option<Message>> {
    let Some(audience) = command_audience(msg, state) else {
        return Ok(None);
    };
    service_messages::send_html_reply(bot, msg.chat.id, msg.id, text, audience)
        .await
        .map(Some)
}

async fn send_command_reply_html_for_args(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    args: &str,
    text: impl Into<String>,
) -> ResponseResult<Option<Message>> {
    let Some(audience) = command_audience_for_args(msg, state, args) else {
        return Ok(None);
    };
    service_messages::send_html_reply(bot, msg.chat.id, msg.id, text, audience)
        .await
        .map(Some)
}

fn stats_available(config: &crate::config::Config, chat_id: i64, is_private: bool) -> bool {
    let source_chat =
        read_only::stats_scope_chat_id(config.discussion_chat_id, chat_id, is_private);
    managed_chat_allows(config, source_chat, |chat| chat.stats)
}

fn command_descriptions(config: &crate::config::Config, chat_id: i64, is_private: bool) -> String {
    let descriptions = Command::descriptions().to_string();
    let hidden = hidden_help_commands(config, chat_id, is_private);
    if hidden.is_empty() {
        return descriptions;
    }
    descriptions
        .lines()
        .filter(|line| {
            let command = line.split_whitespace().next().unwrap_or_default();
            let command = command.split('@').next().unwrap_or(command);
            !hidden.contains(&command)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Commands whose dispatch gate rejects this chat/instance, so `/help` must
/// not advertise them. Mirrors the gates in the command handlers; visibility
/// here never grants authorization.
fn hidden_help_commands(
    config: &crate::config::Config,
    chat_id: i64,
    is_private: bool,
) -> Vec<&'static str> {
    let mut hidden = Vec::new();

    // Never advertise pure diagnostics.
    hidden.extend(["/db", "/emoji_ids"]);
    if !stats_available(config, chat_id, is_private) {
        hidden.extend([
            "/stats_day",
            "/stats_week",
            "/stats_month",
            "/status",
            "/topmsg",
            "/topword",
            "/topreact",
            "/bottommsg",
            "/userstats",
            "/userstatus",
            "/me",
        ]);
    }
    #[cfg(feature = "ask")]
    {
        if !(config.ask_enabled && (is_private || config.chat_allows(chat_id, |chat| chat.ask))) {
            hidden.extend(["/ask", "/forget"]);
        }
        if !config.chat_allows(chat_id, |chat| chat.ask) {
            hidden.extend(["/chat_note", "/user_note"]);
        }
    }
    #[cfg(feature = "voice")]
    if !(config.voice.enabled
        && ((is_private && config.community.voice.private_enabled)
            || config.chat_allows(chat_id, |chat| chat.voice)))
    {
        hidden.push("/transcribe");
    }
    #[cfg(feature = "auto-comment")]
    if !config.community.first_comment.enabled {
        hidden.push("/format_test");
    }
    #[cfg(feature = "moderation")]
    {
        if !config.chat_allows(chat_id, |chat| chat.reports) {
            hidden.push("/report");
        }
        if !(config.community.moderation.enabled
            && config.chat_allows(chat_id, |chat| chat.moderation))
        {
            hidden.push("/notspam");
        }
        if !config.community.moderation.qr_evidence_enabled {
            hidden.push("/qr");
        }
    }
    #[cfg(feature = "manual-moderation")]
    if !config.manual_moderation_enabled_for_chat(chat_id) {
        hidden.extend([
            "/mute",
            "/ban",
            "/warn",
            "/unmute",
            "/unban",
            "/unwarn",
            "/warns",
            "/modlog",
            "/undo",
            "/channelops",
        ]);
    }
    hidden
}

#[cfg(feature = "manual-moderation")]
fn is_manual_moderation_command(command: &Command) -> bool {
    matches!(
        command,
        Command::Mute(_)
            | Command::Ban(_)
            | Command::Warn(_)
            | Command::Unmute(_)
            | Command::Unban(_)
            | Command::Unwarn(_)
            | Command::Warns(_)
            | Command::Modlog(_)
            | Command::Undo
            | Command::ChannelOps(_)
    )
}

#[cfg(feature = "moderation")]
async fn handle_report_command(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    reason: &str,
) -> ResponseResult<()> {
    if let Err(err) = reports::report_target_context(msg, &state.config) {
        tracing::debug!(%err, "rejected /report command");
        send_command_reply_html(
            bot,
            msg,
            state,
            "Репорт можно отправить только ответом на сообщение участника в этом чате.",
        )
        .await?;
        return Ok(());
    }

    let Some(target) = reports::target_from_reply(msg, reason) else {
        send_command_reply_html(
            bot,
            msg,
            state,
            "Не удалось определить автора сообщения для репорта.",
        )
        .await?;
        return Ok(());
    };

    let admin_ids = match reports::resolve_admin_ids(bot.inner(), &state.pool, &state.config).await
    {
        Ok(admin_ids) => admin_ids,
        Err(err) => {
            tracing::error!(%err, "failed to resolve report admins");
            send_command_reply_html(
                bot,
                msg,
                state,
                "Не удалось подготовить доставку репорта администраторам. Попробуй позже.",
            )
            .await?;
            return Ok(());
        }
    };

    let creation = match reports::create_report(&state.pool, &target, &admin_ids).await {
        Ok(ReportCreation::RateLimited) => {
            send_command_reply_html(
                bot,
                msg,
                state,
                "Ты уже отправлял репорт в последние 10 минут. Повтори позже.",
            )
            .await?;
            return Ok(());
        }
        Ok(creation) => creation,
        Err(err) => {
            tracing::error!(%err, "failed to save report");
            send_command_reply_html(
                bot,
                msg,
                state,
                "Не удалось сохранить репорт. Попробуй позже.",
            )
            .await?;
            return Ok(());
        }
    };

    let text = match creation {
        ReportCreation::Created(_) if admin_ids.is_empty() => {
            "Репорт сохранён, но администратор для доставки не найден."
        }
        ReportCreation::Created(_) => "Репорт принят и поставлен в очередь для администраторов.",
        ReportCreation::AlreadyExists(_) => "Это сообщение уже отправляли на рассмотрение.",
        ReportCreation::RateLimited => unreachable!("rate limit handled above"),
    };
    send_command_reply_html(bot, msg, state, text).await?;
    Ok(())
}

#[cfg(feature = "moderation")]
async fn handle_notspam_command(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    reason: &str,
    actor: actions::ActorIdentity,
) -> ResponseResult<()> {
    let subject = match actor {
        actions::ActorIdentity::Human { user_id } => {
            crate::features::permissions::AuthenticatedSubject::TelegramUser {
                user_id,
                is_bot: false,
            }
        }
        actions::ActorIdentity::Bot { user_id } => {
            crate::features::permissions::AuthenticatedSubject::BotSelf { user_id }
        }
        actions::ActorIdentity::AnonymousChat { chat_id } => {
            crate::features::permissions::AuthenticatedSubject::TelegramAnonymousChat { chat_id }
        }
        actions::ActorIdentity::Missing => {
            crate::features::permissions::AuthenticatedSubject::Missing
        }
    };
    let Some(author_id) = subject.telegram_user_id() else {
        return Ok(());
    };
    let facts = |live_admin| crate::features::permissions::PolicyFacts {
        owner_id: state.config.owner_telegram_id,
        reviewer_ids: state.config.reviewer_user_ids(),
        live_admin,
        actor_privileged: false,
        actor_can_restrict: false,
        bot_can_restrict: false,
        mcp_scope_matches: false,
        mcp_public_enabled: false,
        ask: crate::features::permissions::AskFacts::default(),
    };
    use crate::features::permissions::LiveAdminStatus;
    let resource = crate::features::permissions::Resource::NotSpamTarget {
        chat_id: msg.chat.id.0,
        user_id: author_id,
    };
    let scope = crate::features::permissions::Scope::Chat {
        chat_id: msg.chat.id.0,
    };
    let mut decision = crate::features::permissions::decide(
        subject,
        crate::features::permissions::Action::RecordNotSpam,
        &resource,
        &scope,
        &facts(LiveAdminStatus::NotFetched),
    );
    if !decision.is_allow() && decision.evidence_unavailable() {
        let live = match is_chat_admin(bot.inner(), msg.chat.id.0, author_id).await {
            Ok(true) => LiveAdminStatus::Admin,
            Ok(false) => LiveAdminStatus::NotAdmin,
            Err(err) => {
                tracing::error!(%err, "failed to verify /notspam actor");
                LiveAdminStatus::Unavailable
            }
        };
        decision = crate::features::permissions::decide(
            subject,
            crate::features::permissions::Action::RecordNotSpam,
            &resource,
            &scope,
            &facts(live),
        );
        if decision.evidence_unavailable() {
            send_command_reply_html(bot, msg, state, "Не удалось проверить права.").await?;
            return Ok(());
        }
    }
    if !decision.is_allow() {
        send_command_reply_html(bot, msg, state, "Недостаточно прав.").await?;
        return Ok(());
    }
    if reports::report_target_context(msg, &state.config).is_err() {
        send_command_reply_html(
            bot,
            msg,
            state,
            "Пометить можно только ответом на сообщение участника в этом чате.",
        )
        .await?;
        return Ok(());
    }
    let Some(target) = reports::target_from_reply(msg, reason) else {
        send_command_reply_html(bot, msg, state, "Не удалось определить автора сообщения.").await?;
        return Ok(());
    };
    let note = if reason.trim().is_empty() {
        "Reviewer rejected spam suspicion".to_string()
    } else {
        format!("Reviewer rejected spam suspicion: {}", reason.trim())
    };
    if let Err(err) = labels::record_not_spam(
        &state.pool,
        target.chat_id,
        target.reported_user_id,
        &note,
        &serde_json::json!({"command": "notspam", "reporter_user_id": author_id}),
        Some(author_id),
    )
    .await
    {
        tracing::error!(%err, "failed to record /notspam label");
        send_command_reply_html(bot, msg, state, "Не удалось сохранить пометку.").await?;
        return Ok(());
    }
    send_command_reply_html(bot, msg, state, "Помечено как не спам.").await?;
    Ok(())
}

#[cfg(feature = "ask")]
async fn handle_note_command(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    note: &str,
    target_user_id: Option<i64>,
) -> ResponseResult<()> {
    let Some(author) = msg.from.as_ref() else {
        return Ok(());
    };
    if !managed_chat_allows(&state.config, msg.chat.id.0, |chat| chat.ask) {
        return Ok(());
    }
    let subject = crate::features::permissions::AuthenticatedSubject::TelegramUser {
        user_id: author.id.0 as i64,
        is_bot: author.is_bot,
    };
    let facts = |live_admin| crate::features::permissions::PolicyFacts {
        owner_id: state.config.owner_telegram_id,
        reviewer_ids: &[],
        live_admin,
        actor_privileged: false,
        actor_can_restrict: false,
        bot_can_restrict: false,
        mcp_scope_matches: false,
        mcp_public_enabled: false,
        ask: crate::features::permissions::AskFacts {
            allow_chat_admins: state.config.ask_allow_chat_admins,
            ..crate::features::permissions::AskFacts::default()
        },
    };
    use crate::features::permissions::LiveAdminStatus;
    let mut decision = crate::features::permissions::decide(
        subject,
        crate::features::permissions::Action::WriteNote,
        &crate::features::permissions::Resource::AskConversation {
            chat_id: msg.chat.id.0,
        },
        &crate::features::permissions::Scope::Chat {
            chat_id: msg.chat.id.0,
        },
        &facts(LiveAdminStatus::NotFetched),
    );
    if !decision.is_allow() && decision.evidence_unavailable() && state.config.ask_allow_chat_admins
    {
        let live = bot
            .get_chat_member(msg.chat.id, author.id)
            .await
            .map(|member| {
                if member.kind.is_privileged() {
                    LiveAdminStatus::Admin
                } else {
                    LiveAdminStatus::NotAdmin
                }
            })
            .unwrap_or(LiveAdminStatus::NotAdmin);
        decision = crate::features::permissions::decide(
            subject,
            crate::features::permissions::Action::WriteNote,
            &crate::features::permissions::Resource::AskConversation {
                chat_id: msg.chat.id.0,
            },
            &crate::features::permissions::Scope::Chat {
                chat_id: msg.chat.id.0,
            },
            &facts(live),
        );
    }
    if !decision.is_allow() {
        return Ok(());
    }
    let result = match target_user_id {
        Some(target_user_id) => {
            add_user_note(
                &state.pool,
                msg.chat.id.0,
                target_user_id,
                author.id.0 as i64,
                note,
            )
            .await
        }
        None => add_chat_note(&state.pool, msg.chat.id.0, author.id.0 as i64, note).await,
    };
    match result {
        Ok(()) => send_command_html(bot, msg, state, "Заметка сохранена.")
            .await
            .map(|_| ()),
        Err(_) => send_command_html(
            bot,
            msg,
            state,
            "Не удалось сохранить заметку: проверь текст и reply для /user_note.",
        )
        .await
        .map(|_| ()),
    }
}

#[cfg(feature = "ask")]
async fn handle_ask_command(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    question: &str,
) -> ResponseResult<()> {
    let instance_id = &state.config.community.instance.id;
    let claim_token = crate::features::ask::gateway::claim_update(
        &state.pool,
        instance_id,
        msg.chat.id.0,
        msg.id.0,
    )
    .await
    .map_err(|error| {
        tracing::error!(%error, "failed to reserve ask update idempotently");
        teloxide::RequestError::Io(std::io::Error::other("ask update reservation failed").into())
    })?;
    let Some(claim_token) = claim_token else {
        tracing::debug!(
            chat_id = msg.chat.id.0,
            message_id = msg.id.0,
            "ignored duplicate ask update"
        );
        return Ok(());
    };
    let (stop_heartbeat, mut heartbeat_stop) = tokio::sync::oneshot::channel();
    let (lease_lost_tx, lease_lost_rx) = tokio::sync::oneshot::channel();
    let heartbeat_pool = state.pool.clone();
    let heartbeat_instance = instance_id.clone();
    let heartbeat_chat_id = msg.chat.id.0;
    let heartbeat_message_id = msg.id.0;
    let heartbeat = tokio::spawn(async move {
        let mut lease_lost_tx = Some(lease_lost_tx);
        loop {
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {
                    match crate::features::ask::gateway::renew_update(
                        &heartbeat_pool, &heartbeat_instance, heartbeat_chat_id, heartbeat_message_id, claim_token,
                    ).await {
                        Ok(true) => {}
                        Ok(false) => {
                            if let Some(sender) = lease_lost_tx.take() {
                                let _ = sender.send(());
                            }
                            break;
                        }
                        Err(error) => {
                            tracing::error!(%error, "failed to renew ask update idempotency lease");
                            if let Some(sender) = lease_lost_tx.take() {
                                let _ = sender.send(());
                            }
                            break;
                        }
                    }
                }
                _ = &mut heartbeat_stop => break,
            }
        }
    });
    let result = crate::features::ask::gateway::run_while_claimed(
        run_ask_command(bot, msg, state, question, claim_token),
        lease_lost_rx,
    )
    .await;
    let _ = stop_heartbeat.send(());
    let _ = heartbeat.await;
    let Some(result) = result else {
        tracing::error!(
            chat_id = msg.chat.id.0,
            message_id = msg.id.0,
            "cancelled ask generation after losing its idempotency lease"
        );
        if let Err(error) = crate::features::ask::gateway::release_update(
            &state.pool,
            instance_id,
            msg.chat.id.0,
            msg.id.0,
            claim_token,
        )
        .await
        {
            tracing::warn!(%error, "could not release lost ask lease after cancelling generation");
        }
        return Ok(());
    };
    let reservation_result = if result.is_ok() {
        crate::features::ask::gateway::complete_update(
            &state.pool,
            instance_id,
            msg.chat.id.0,
            msg.id.0,
            claim_token,
        )
        .await
    } else {
        crate::features::ask::gateway::release_update(
            &state.pool,
            instance_id,
            msg.chat.id.0,
            msg.id.0,
            claim_token,
        )
        .await
    };
    if let Err(error) = reservation_result {
        tracing::error!(%error, "failed to finalize ask update idempotency reservation");
    }
    result
}

#[cfg(feature = "ask")]
pub async fn handle_gateway_ask(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    question: &str,
) -> ResponseResult<()> {
    handle_ask_command(bot, msg, state, question).await
}

#[cfg(feature = "ask")]
async fn release_ask_update(state: &AppState, msg: &Message, claim_token: uuid::Uuid) {
    if let Err(error) = crate::features::ask::gateway::release_update(
        &state.pool,
        &state.config.community.instance.id,
        msg.chat.id.0,
        msg.id.0,
        claim_token,
    )
    .await
    {
        tracing::error!(%error, "failed to release unstarted ask update reservation");
    }
}

#[cfg(feature = "ask")]
async fn run_ask_command(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    question: &str,
    claim_token: uuid::Uuid,
) -> ResponseResult<()> {
    let config = &state.config;
    let Some(user) = msg.from.as_ref() else {
        release_ask_update(state, msg, claim_token).await;
        return Ok(());
    };
    let private_scope_chat_id = config
        .community
        .ask
        .default_chat
        .as_deref()
        .and_then(|key| config.chat_by_key(key))
        .map(|chat| chat.config.id);
    let is_authorized = {
        use crate::features::permissions::{
            Action, AskFacts, AuthenticatedSubject, PolicyFacts, Resource, Scope, decide,
        };
        let facts = PolicyFacts {
            owner_id: config.owner_telegram_id,
            reviewer_ids: &[],
            live_admin: crate::features::permissions::LiveAdminStatus::NotFetched,
            actor_privileged: false,
            actor_can_restrict: false,
            bot_can_restrict: false,
            mcp_scope_matches: false,
            mcp_public_enabled: false,
            ask: AskFacts {
                enabled: config.ask_enabled,
                chat_allowed: managed_chat_allows(config, msg.chat.id.0, |chat| chat.ask),
                is_private: msg.chat.is_private(),
                private_gateway_enabled: config.community.ask.gateway.private_messages_enabled,
                default_chat_resolves: private_scope_chat_id.is_some(),
                private_user_ids: &config.ask_private_user_ids,
                allow_chat_admins: false,
            },
        };
        decide(
            AuthenticatedSubject::TelegramUser {
                user_id: user.id.0 as i64,
                is_bot: user.is_bot,
            },
            Action::AskCommand,
            &Resource::AskConversation {
                chat_id: msg.chat.id.0,
            },
            &Scope::Chat {
                chat_id: msg.chat.id.0,
            },
            &facts,
        )
        .is_allow()
    };
    if !is_authorized {
        release_ask_update(state, msg, claim_token).await;
        return Ok(());
    }
    if question.trim().is_empty() {
        send_command_html(bot, msg, state, "Напиши вопрос: /ask &lt;вопрос&gt;.").await?;
        release_ask_update(state, msg, claim_token).await;
        return Ok(());
    }
    let retrieval_scope_chat_id =
        ask_retrieval_scope_chat_id(msg.chat.id.0, msg.chat.is_private(), private_scope_chat_id);
    if config
        .mcp_read_scope_for_chat(retrieval_scope_chat_id)
        .is_err()
    {
        tracing::warn!(
            retrieval_scope_chat_id,
            "rejected /ask outside the configured primary MCP scope"
        );
        send_command_html(
            bot,
            msg,
            state,
            "Помощник пока доступен только в основном чате.",
        )
        .await?;
        release_ask_update(state, msg, claim_token).await;
        return Ok(());
    }

    let use_native_draft = msg.chat.is_private();
    let Ok(permit) = state.ask_slots.clone().try_acquire_owned() else {
        send_command_html(
            bot,
            msg,
            state,
            "Сейчас отвечаю на другой вопрос. Попробуй /ask чуть позже.",
        )
        .await?;
        release_ask_update(state, msg, claim_token).await;
        return Ok(());
    };
    let backend = AskDrafterBackend::new(
        bot.clone(),
        msg.chat.id,
        user.id,
        use_native_draft,
        ReplyParameters::new(msg.id).allow_sending_without_reply(),
    );
    let (drafter, draft_sink) = Drafter::snapshots(
        backend,
        state.drafter_limiter.clone(),
        DraftConfig::default(),
    )
    .map_err(|err| {
        tracing::error!(%err, "failed to initialize /ask drafter");
        teloxide::RequestError::Io(std::io::Error::other("failed to initialize ask drafter").into())
    })?;
    if let Err(err) = draft_sink.update(ask_progress_preview(
        AskProgress::Preparing,
        use_native_draft,
        &ask_progress_title(&state.config),
    )) {
        tracing::debug!(%err, "failed to queue initial /ask progress preview");
    }
    if let Err(err) = drafter.flush().await {
        tracing::debug!(%err, "failed to deliver initial /ask progress preview");
    }
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
    let reply_image_base64 = match msg.reply_to_message() {
        Some(reply) => match download_largest_photo_base64(bot, reply, config).await {
            Ok(image) => image,
            Err(err) => {
                tracing::warn!(%err, "failed to download /ask reply image");
                None
            }
        },
        None => None,
    };
    let sandbox_files = if config.ask_python_sandbox_enabled {
        match msg.reply_to_message() {
            Some(reply) => match download_ask_sandbox_document(bot, reply).await {
                Ok(Some(file)) => vec![file],
                Ok(None) => Vec::new(),
                Err(_) => {
                    tracing::warn!("failed to load /ask reply document into Python sandbox");
                    Vec::new()
                }
            },
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let reply_context = build_ask_reply_context(msg, retrieval_scope_chat_id, &sandbox_files);
    let input = AskCommandInput {
        chat_id: msg.chat.id.0,
        scope_chat_id: retrieval_scope_chat_id,
        command_message_id: msg.id.0,
        requester_user_id: user.id.0 as i64,
        requester_identity: requester_identity(user),
        question: question.to_owned(),
        reply_to_message_id: msg.reply_to_message().map(|reply| reply.id.0),
        reply_context,
        reply_image_base64,
        sandbox_files,
        allow_mutations: true,
    };
    let ask_service = AskService::new(
        &state.pool,
        config,
        retrieval_scope_chat_id,
        &state.llm_formatter,
        &state.render_time,
    );
    let answer = ask_service.execute(input, Some(&progress_tx));
    tokio::pin!(answer);
    let mut progress_open = true;
    let mut last_progress = AskProgress::Preparing;
    let answer = loop {
        tokio::select! {
            answer = &mut answer => break answer,
            update = progress_rx.recv(), if progress_open => match update {
                Some(update) if update != last_progress => {
                    last_progress = update;
                    if let Err(err) = draft_sink.update(ask_progress_preview(
                        update,
                        use_native_draft,
                        &ask_progress_title(&state.config),
                    )) {
                        tracing::debug!(%err, "failed to update ask progress preview");
                    }
                }
                Some(_) => {}
                None => progress_open = false,
            }
        }
    };
    drop(permit);
    match crate::features::ask::gateway::renew_update(
        &state.pool,
        &state.config.community.instance.id,
        msg.chat.id.0,
        msg.id.0,
        claim_token,
    )
    .await
    {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(
                message_id = msg.id.0,
                "ask update lost its lease before delivery"
            );
            return Ok(());
        }
        Err(error) => {
            tracing::error!(%error, "failed to fence ask answer delivery by lease ownership");
            return Err(teloxide::RequestError::Io(
                std::io::Error::other("ask delivery lease check failed").into(),
            ));
        }
    }
    match answer {
        Ok(answer) => {
            let ask_run_id = answer.ask_run_id;
            let pending_conversation_memory = answer.pending_conversation_memory;
            let rendered = answer.rendered;
            match drafter
                .finish(rendered.rich_message.skip_entity_detection(true))
                .await
            {
                Ok(sent) => {
                    if let Err(err) = ingest_message(&state.pool, &sent, &state.config).await {
                        tracing::warn!(%err, message_id = sent.id.0, "failed to save /ask answer message");
                    }
                    if let Err(err) = crate::db::telegram::record_bot_reply(
                        &state.pool,
                        sent.chat.id.0,
                        sent.id.0,
                        msg,
                        None,
                    )
                    .await
                    {
                        tracing::warn!(%err, "failed to save /ask reply relationship");
                    }
                    record_ask_delivery(
                        state,
                        ask_run_id,
                        AskRunStatus::Completed,
                        "rich_delivered",
                        None,
                    )
                    .await;
                    commit_delivered_conversation_memory(state, pending_conversation_memory).await;
                    Ok(())
                }
                Err(err) => {
                    fallback_after_finish_error(
                        bot,
                        msg,
                        state,
                        ask_run_id,
                        AskFallback {
                            status: AskRunStatus::Completed,
                            text: rendered.fallback_text.clone(),
                            pending_conversation_memory,
                        },
                        err,
                    )
                    .await
                }
            }
        }
        Err(err) => {
            tracing::warn!(%err, error_kind = err.kind.as_str(), "ask assistant failed");
            let ask_run_id = err.ask_run_id;
            let failure_message = ask_failure_message(err.kind);
            match drafter
                .finish(InputRichMessage::markdown(failure_message).skip_entity_detection(true))
                .await
            {
                Ok(sent) => {
                    if let Err(err) = ingest_message(&state.pool, &sent, &state.config).await {
                        tracing::warn!(%err, message_id = sent.id.0, "failed to save /ask failure message");
                    }
                    record_ask_delivery(
                        state,
                        ask_run_id,
                        AskRunStatus::Failed,
                        "failure_message_delivered",
                        None,
                    )
                    .await;
                    Ok(())
                }
                Err(finish_err) => {
                    fallback_after_finish_error(
                        bot,
                        msg,
                        state,
                        ask_run_id,
                        AskFallback {
                            status: AskRunStatus::Failed,
                            text: failure_message.to_owned(),
                            pending_conversation_memory: None,
                        },
                        finish_err,
                    )
                    .await
                }
            }
        }
    }
}

#[cfg(feature = "ask")]
async fn handle_forget_command(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
) -> ResponseResult<()> {
    let Some(user) = msg.from.as_ref().filter(|user| !user.is_bot) else {
        return Ok(());
    };
    let config = &state.config;
    let default_chat = config
        .community
        .ask
        .default_chat
        .as_deref()
        .and_then(|key| config.chat_by_key(key))
        .map(|chat| chat.config.id);
    let is_authorized = {
        use crate::features::permissions::{
            Action, AskFacts, AuthenticatedSubject, PolicyFacts, Resource, Scope, decide,
        };
        let facts = PolicyFacts {
            owner_id: config.owner_telegram_id,
            reviewer_ids: &[],
            live_admin: crate::features::permissions::LiveAdminStatus::NotFetched,
            actor_privileged: false,
            actor_can_restrict: false,
            bot_can_restrict: false,
            mcp_scope_matches: false,
            mcp_public_enabled: false,
            ask: AskFacts {
                enabled: config.ask_enabled,
                chat_allowed: managed_chat_allows(config, msg.chat.id.0, |chat| chat.ask),
                is_private: msg.chat.is_private(),
                private_gateway_enabled: config.community.ask.gateway.private_messages_enabled,
                default_chat_resolves: default_chat.is_some(),
                private_user_ids: &config.ask_private_user_ids,
                allow_chat_admins: false,
            },
        };
        decide(
            AuthenticatedSubject::TelegramUser {
                user_id: user.id.0 as i64,
                is_bot: user.is_bot,
            },
            Action::ForgetMemory,
            &Resource::AskConversation {
                chat_id: msg.chat.id.0,
            },
            &Scope::Chat {
                chat_id: msg.chat.id.0,
            },
            &facts,
        )
        .is_allow()
    };
    if !is_authorized {
        return Ok(());
    }
    let retrieval_scope_chat_id =
        ask_retrieval_scope_chat_id(msg.chat.id.0, msg.chat.is_private(), default_chat);
    if !msg.chat.is_private()
        && config
            .mcp_read_scope_for_chat(retrieval_scope_chat_id)
            .is_err()
    {
        send_command_html(bot, msg, state, "Не могу проверить область этого диалога.").await?;
        return Ok(());
    }
    let Some(profile) = config.agent_profile.as_ref() else {
        return Ok(());
    };
    // Private messages are never ingested into the group read model. Their
    // memory is scoped to the actual DM chat with root 0, so /forget can never
    // resolve a coincidentally equal group message ID.
    let thread_root_message_id = if msg.chat.is_private() {
        0
    } else if let Some(reply) = msg.reply_to_message() {
        let root = sqlx::query_scalar::<_, i32>(
            r#"with recursive chain(message_id, reply_to_message_id, depth) as (
                   select message_id, reply_to_message_id, 0 from telegram_messages
                   where chat_id = $1 and message_id = $2 and not is_automatic_forward
                   union all
                   select parent.message_id, parent.reply_to_message_id, child.depth + 1
                   from telegram_messages parent join chain child
                     on parent.message_id = child.reply_to_message_id
                   where parent.chat_id = $1 and not parent.is_automatic_forward and child.depth < 100
               ) select message_id from chain where reply_to_message_id is null
                 order by depth desc limit 1"#,
        )
        .bind(retrieval_scope_chat_id)
        .bind(reply.id.0)
        .fetch_optional(&state.pool)
        .await;
        match root {
            Ok(Some(root)) => root,
            _ => {
                send_command_html(
                    bot,
                    msg,
                    state,
                    "Не могу подтвердить цепочку ответа; память не изменена.",
                )
                .await?;
                return Ok(());
            }
        }
    } else {
        0
    };
    let mut scope = crate::features::ask::conversation_memory::ConversationScope {
        instance_id: config.community.instance.id.clone(),
        profile_key: profile.key.clone(),
        chat_id: msg.chat.id.0,
        thread_root_message_id,
        participant_user_id: user.id.0 as i64,
        memory_epoch: 0,
    };
    scope.memory_epoch =
        crate::features::ask::conversation_memory::capture_epoch(&state.pool, &scope)
            .await
            .map_err(|error| {
                tracing::error!(%error, "failed to capture conversation memory epoch for /forget");
                teloxide::RequestError::Io(
                    std::io::Error::other("forget scope validation failed").into(),
                )
            })?;
    crate::features::ask::conversation_memory::forget_conversation(&state.pool, &scope)
        .await
        .map_err(|error| {
            tracing::error!(%error, "failed to forget conversation memory");
            teloxide::RequestError::Io(std::io::Error::other("forget failed").into())
        })?;
    send_command_html(bot, msg, state, "Память этого диалога забыта.").await?;
    Ok(())
}

#[cfg(feature = "ask")]
fn may_send_fallback(certainty: DeliveryCertainty) -> bool {
    matches!(
        certainty,
        DeliveryCertainty::NotAttempted | DeliveryCertainty::Rejected
    )
}

#[cfg(feature = "ask")]
fn finish_error_certainty<E>(error: &DraftFinishError<E>) -> DeliveryCertainty {
    match error {
        DraftFinishError::WorkerStoppedBeforeCommand | DraftFinishError::RateLimiter(_) => {
            DeliveryCertainty::NotAttempted
        }
        DraftFinishError::WorkerStoppedAfterCommand { delivery }
        | DraftFinishError::RequestTimeout { delivery }
        | DraftFinishError::DeadlineExceeded { delivery }
        | DraftFinishError::Backend { delivery, .. } => *delivery,
        _ => DeliveryCertainty::Unknown,
    }
}

#[cfg(feature = "ask")]
struct AskFallback {
    status: AskRunStatus,
    text: String,
    pending_conversation_memory: Option<PendingConversationMemory>,
}

#[cfg(feature = "ask")]
async fn fallback_after_finish_error(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    command: &Message,
    state: &AppState,
    ask_run_id: Option<i64>,
    fallback: AskFallback,
    error: DraftFinishError<teloxide::drafter::DrafterRequestError>,
) -> ResponseResult<()> {
    let certainty = finish_error_certainty(&error);
    if may_send_fallback(certainty) {
        tracing::warn!(?certainty, %error, "rich /ask delivery rejected; sending fallback");
    } else {
        tracing::error!(
            ?certainty,
            %error,
            ask_run_id,
            "rich /ask delivery is unknown; suppressing fallback"
        );
    }
    apply_finish_error_policy(
        certainty,
        fallback.status,
        || async {
            let sent = send_ask_fallback(bot, command, state, &fallback.text).await;
            if sent.is_ok() {
                commit_delivered_conversation_memory(state, fallback.pending_conversation_memory)
                    .await;
            }
            sent
        },
        || state.ask_delivery_metrics.record_unknown_delivery_failure(),
        |status, outcome, certainty| {
            record_ask_delivery(state, ask_run_id, status, outcome, certainty)
        },
    )
    .await
}

#[cfg(feature = "ask")]
async fn commit_delivered_conversation_memory(
    state: &AppState,
    pending: Option<PendingConversationMemory>,
) {
    let Some(pending) = pending else {
        return;
    };
    if let Err(error) = append_conversation_turn(
        &state.pool,
        &pending.scope,
        &pending.turn,
        pending.retention_days,
        pending.max_turns,
    )
    .await
    {
        tracing::error!(%error, "failed to persist delivered ask conversation turn");
    }
}

#[cfg(feature = "ask")]
async fn apply_finish_error_policy<SendFallback, SendFuture, RecordDelivery, RecordFuture>(
    certainty: DeliveryCertainty,
    fallback_status: AskRunStatus,
    send_fallback: SendFallback,
    record_unknown: impl FnOnce(),
    record_delivery: RecordDelivery,
) -> ResponseResult<()>
where
    SendFallback: FnOnce() -> SendFuture,
    SendFuture: Future<Output = ResponseResult<()>>,
    RecordDelivery: FnOnce(AskRunStatus, &'static str, Option<DeliveryCertainty>) -> RecordFuture,
    RecordFuture: Future<Output = ()>,
{
    if !may_send_fallback(certainty) {
        record_unknown();
        record_delivery(
            AskRunStatus::Failed,
            "rich_delivery_unknown",
            Some(certainty),
        )
        .await;
        return Ok(());
    }

    let result = send_fallback().await;
    let (status, outcome) = if result.is_ok() {
        (fallback_status, "fallback_delivered")
    } else {
        (AskRunStatus::Failed, "fallback_failed")
    };
    record_delivery(status, outcome, Some(certainty)).await;
    result
}

#[cfg(feature = "ask")]
async fn record_ask_delivery(
    state: &AppState,
    ask_run_id: Option<i64>,
    status: AskRunStatus,
    outcome: &str,
    certainty: Option<DeliveryCertainty>,
) {
    let Some(ask_run_id) = ask_run_id else {
        return;
    };
    if let Err(error) =
        repo::finish_delivery(&state.pool, ask_run_id, status, outcome, certainty).await
    {
        tracing::warn!(%error, ask_run_id, outcome, "failed to record ask delivery outcome");
    }
}

#[cfg(feature = "ask")]
async fn send_ask_fallback(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    command: &Message,
    state: &AppState,
    markdown: &str,
) -> ResponseResult<()> {
    let sent = if let Some(html) = ask_fallback_html(markdown) {
        crate::telegram::render::send_html_reply(bot, command.chat.id, command.id, html).await?
    } else {
        bot.send_document(
            InputFile::memory(markdown.as_bytes().to_vec()).file_name("ask-answer.md"),
        )
        .chat_id(command.chat.id)
        .reply_parameters(ReplyParameters::new(command.id).allow_sending_without_reply())
        .await?
    };
    if let Err(error) = ingest_message(&state.pool, &sent, &state.config).await {
        tracing::warn!(%error, "failed to save /ask fallback message");
    }
    if let Err(error) = crate::db::telegram::record_bot_reply(
        &state.pool,
        sent.chat.id.0,
        sent.id.0,
        command,
        Some(markdown),
    )
    .await
    {
        tracing::warn!(%error, "failed to save /ask fallback reply");
    }
    Ok(())
}

#[cfg(feature = "ask")]
fn ask_fallback_html(markdown: &str) -> Option<String> {
    let html = escape_html(markdown);
    (html.chars().count() <= TELEGRAM_TEXT_LIMIT).then_some(html)
}

#[cfg(feature = "ask")]
fn build_ask_reply_context(
    msg: &Message,
    discussion_chat_id: i64,
    sandbox_files: &[AskSandboxFile],
) -> Option<String> {
    msg.reply_to_message().map(|reply| {
        let author = reply
            .from
            .as_ref()
            .map(|user| {
                let name = format!(
                    "{}{}",
                    user.first_name,
                    user.last_name
                        .as_deref()
                        .map(|last_name| format!(" {last_name}"))
                        .unwrap_or_default()
                );
                format!(
                    "{name} (telegram_user_id={}, username={})",
                    user.id.0,
                    user.username.as_deref().unwrap_or("нет")
                )
            })
            .unwrap_or_else(|| "неизвестный автор".to_string());
        let media = [
            reply.photo().is_some().then_some("photo"),
            reply.video().is_some().then_some("video"),
            reply.document().is_some().then_some("document"),
            reply.voice().is_some().then_some("voice"),
            reply.audio().is_some().then_some("audio"),
            reply.sticker().is_some().then_some("sticker"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
        let sandbox_files = if sandbox_files.is_empty() {
            "нет".to_string()
        } else {
            sandbox_files
                .iter()
                .map(|file| file.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "message_id={}\nauthor={}\nmessage_url={}\nmedia={}\npython_sandbox_files={}\ntext={}",
            reply.id.0,
            author,
            (reply.chat.id.0 == discussion_chat_id)
                .then(|| message_url(discussion_chat_id, reply.id.0))
                .flatten()
                .as_deref()
                .unwrap_or("нет"),
            if media.is_empty() { "нет" } else { &media },
            sandbox_files,
            crate::telegram::entities::message_text(reply)
                .as_deref()
                .unwrap_or("[нет текста]")
        )
    })
}

#[cfg(feature = "ask")]
fn ask_retrieval_scope_chat_id(
    chat_id: i64,
    is_private: bool,
    default_chat_id: Option<i64>,
) -> i64 {
    if is_private {
        default_chat_id.unwrap_or(chat_id)
    } else {
        chat_id
    }
}

#[cfg(feature = "ask")]
fn ask_progress_message(progress: AskProgress) -> &'static str {
    match progress {
        AskProgress::Preparing => "⏳ Подготавливаю ответ…",
        AskProgress::ResolvingPerson => "🔎 Нахожу участника и проверяю профиль…",
        AskProgress::SearchingChat => "🔎 Ищу и сверяю сообщения в истории чата…",
        AskProgress::CheckingExternalSources => "🌐 Проверяю внешние источники…",
        AskProgress::CheckingNotes => "📝 Проверяю сохранённые заметки…",
        AskProgress::Computing => "🧮 Считаю в изолированной песочнице…",
        AskProgress::FormingAnswer => "✍️ Формирую ответ…",
    }
}

#[cfg(feature = "ask")]
fn ask_progress_title(config: &crate::config::Config) -> String {
    match config.agent_profile.as_ref() {
        Some(profile) if !profile.identity.trim().is_empty() => {
            format!("{} /ask", profile.identity.trim())
        }
        _ => "/ask".to_owned(),
    }
}

#[cfg(feature = "ask")]
fn ask_progress_preview(
    progress: AskProgress,
    use_native_draft: bool,
    title: &str,
) -> InputRichMessage {
    let message = ask_progress_message(progress);
    if !use_native_draft {
        return InputRichMessage::markdown(message);
    }

    InputRichMessage::blocks([
        InputRichBlock::Heading(InputRichBlockSectionHeading {
            text: RichText::from(title.to_owned()),
            size: 2,
        }),
        InputRichBlock::Thinking(InputRichBlockThinking {
            text: message.into(),
        }),
        InputRichBlock::Paragraph(InputRichBlockParagraph {
            text: "Исследование продолжается; финальный ответ появится в этом draft."
                .to_owned()
                .into(),
        }),
    ])
}

#[cfg(feature = "ask")]
fn requester_identity(user: &teloxide::types::User) -> String {
    let mut identity = user.first_name.clone();
    if let Some(last_name) = user.last_name.as_deref().filter(|value| !value.is_empty()) {
        identity.push(' ');
        identity.push_str(last_name);
    }
    if let Some(username) = user.username.as_deref().filter(|value| !value.is_empty()) {
        identity.push_str(" (@");
        identity.push_str(username);
        identity.push(')');
    }
    identity.chars().take(120).collect()
}

#[cfg(feature = "ask")]
fn ask_failure_message(kind: AskFailureKind) -> &'static str {
    match kind {
        AskFailureKind::Timeout => {
            "Помощник не уложился в таймаут. Попробуй сузить вопрос или повторить позже."
        }
        AskFailureKind::ToolError => {
            "Сейчас недоступен поиск по истории чата. Попробуй повторить запрос позже."
        }
        AskFailureKind::InvalidAction => {
            "Модель не смогла завершить агентный ответ. Запрос можно повторить без изменений."
        }
        AskFailureKind::InvalidOutput | AskFailureKind::GenerationError => {
            "Не смог подготовить ответ из-за временной ошибки модели или инструмента. Попробуй ещё раз чуть позже."
        }
    }
}

pub async fn handle_reply_user_stats_command(
    bot: teloxide::adaptors::DefaultParseMode<Bot>,
    msg: Message,
    state: AppState,
) -> ResponseResult<bool> {
    if !is_bare_userstats_command(&msg) {
        return Ok(false);
    }

    let pool = &state.pool;
    let config = &state.config;
    let strings = StatsStrings::for_locale(&config.stats_locale);

    if is_managed_chat(config, msg.chat.id.0)
        && let Err(err) = ingest_message(pool, &msg, config).await
    {
        tracing::error!(%err, "failed to ingest command message");
        return Ok(false);
    }

    let render = msg
        .text()
        .or_else(|| msg.caption())
        .map(render_from_args)
        .unwrap_or(StatsRender::Rich);

    send_user_stats(
        &bot,
        msg.chat.id,
        pool,
        config,
        msg.chat.id.0,
        None,
        reply_user_id(&msg).or_else(|| sender_user_id(&msg)),
        render,
        &strings,
        &state.render_time,
        command_audience(&msg, &state),
    )
    .await?;

    Ok(true)
}

fn reply_user_id(msg: &Message) -> Option<i64> {
    msg.reply_to_message()
        .and_then(|reply| reply.from.as_ref())
        .map(|user| user.id.0 as i64)
}

fn sender_user_id(msg: &Message) -> Option<i64> {
    msg.from.as_ref().map(|user| user.id.0 as i64)
}

fn is_bare_userstats_command(msg: &Message) -> bool {
    let Some(text) = msg.text().or_else(|| msg.caption()) else {
        return false;
    };

    let mut parts = text.split_whitespace();
    let command = parts.next().unwrap_or_default();
    if parts.next().is_some() {
        return false;
    }

    matches!(command, "/userstats" | "/userstatus")
        || command
            .strip_prefix("/userstats@")
            .or_else(|| command.strip_prefix("/userstatus@"))
            .is_some_and(|bot_name| !bot_name.is_empty())
}

fn render_from_message_or_args(msg: &Message, args: &str) -> StatsRender {
    raw_message_args(msg)
        .filter(|raw_args| has_render_flag(raw_args))
        .map(render_from_args)
        .unwrap_or_else(|| render_from_args(args))
}

fn raw_message_args(msg: &Message) -> Option<&str> {
    msg.text()
        .or_else(|| msg.caption())
        .and_then(raw_command_args)
}

struct UserStatsArgs {
    target: Option<String>,
    render: StatsRender,
}

fn parse_user_stats_args(args: &str) -> UserStatsArgs {
    let target = strip_output_flags(args);
    UserStatsArgs {
        target: (!target.is_empty()).then_some(target),
        render: render_from_args(args),
    }
}

fn render_from_args(args: &str) -> StatsRender {
    if args.split_whitespace().any(is_plain_render_flag) {
        StatsRender::Html
    } else {
        StatsRender::Rich
    }
}

struct TopWordArgs {
    word: String,
    render: StatsRender,
}

fn parse_top_word_args(args: &str) -> Option<TopWordArgs> {
    let word = strip_output_flags(args);
    let mut parts = word.split_whitespace();
    let word = parts.next()?;
    if parts.next().is_some()
        || word.chars().count() > 64
        || !word.chars().all(char::is_alphanumeric)
    {
        return None;
    }

    Some(TopWordArgs {
        word: word.to_string(),
        render: render_from_args(args),
    })
}

fn has_render_flag(args: &str) -> bool {
    args.split_whitespace()
        .any(|part| is_rich_render_flag(part) || is_plain_render_flag(part))
}

fn is_rich_render_flag(part: &str) -> bool {
    matches!(part, "-r" | "--rich")
}

fn is_plain_render_flag(part: &str) -> bool {
    matches!(part, "-p" | "--plain" | "--poor")
}

fn is_ephemeral_flag(part: &str) -> bool {
    part == "-e"
}

fn raw_command_args(text: &str) -> Option<&str> {
    let mut parts = text.trim().splitn(2, char::is_whitespace);
    parts.next()?;
    Some(parts.next().unwrap_or_default().trim())
}

fn strip_output_flags(args: &str) -> String {
    args.split_whitespace()
        .filter(|part| {
            !is_rich_render_flag(part) && !is_plain_render_flag(part) && !is_ephemeral_flag(part)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn status_period_from_args(args: &str) -> Option<StatsPeriod> {
    strip_output_flags(args)
        .split_whitespace()
        .next()
        .and_then(|period| match period.to_lowercase().as_str() {
            "day" | "daily" | "день" | "дня" => Some(StatsPeriod::Day),
            "week" | "weekly" | "неделя" | "неделю" => Some(StatsPeriod::Week),
            "month" | "monthly" | "месяц" => Some(StatsPeriod::Month),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "ask")]
    use super::ask_fallback_html;
    #[cfg(feature = "ask")]
    #[test]
    fn group_ask_uses_its_own_chat_and_rich_reply_is_visible() {
        assert_eq!(
            ask_retrieval_scope_chat_id(-100222, false, Some(-100111)),
            -100222
        );
        assert_eq!(
            ask_retrieval_scope_chat_id(42, true, Some(-100111)),
            -100111
        );
        let msg: Message = serde_json::from_value(serde_json::json!({
            "message_id":10,"date":1,"chat":{"id":-100111,"type":"supergroup","title":"Тест"},"text":"/ask и что?",
            "reply_to_message":{"message_id":9,"date":1,"chat":{"id":-100111,"type":"supergroup","title":"Тест"},
                "rich_message":{"blocks":[{"type":"paragraph","text":"Предыдущий ответ"}]}}
        })).unwrap();
        let sandbox_files = [AskSandboxFile {
            name: "upload_report.csv".to_string(),
            bytes: b"private table contents".to_vec(),
        }];
        let context = build_ask_reply_context(&msg, -100111, &sandbox_files).unwrap();
        assert!(context.contains("Предыдущий ответ"));
        assert!(context.contains("python_sandbox_files=upload_report.csv"));
        assert!(!context.contains("private table contents"));
        assert!(!context.contains("[нет текста]"));
    }
    use super::*;

    #[test]
    fn parses_rich_and_forced_plain_flags() {
        assert!(matches!(render_from_args("-r"), StatsRender::Rich));
        assert!(matches!(render_from_args("week --rich"), StatsRender::Rich));
        assert!(matches!(render_from_args("week"), StatsRender::Rich));
        assert!(matches!(render_from_args("week -p"), StatsRender::Html));
        assert!(matches!(
            render_from_args("--rich --poor"),
            StatsRender::Html
        ));
    }

    #[test]
    fn parses_topword_argument_and_render_flags() {
        let parsed = parse_top_word_args("амудятел -p").expect("valid word");
        assert_eq!(parsed.word, "амудятел");
        assert_eq!(parsed.render, StatsRender::Html);

        let parsed = parse_top_word_args("SpaceBunny --rich").expect("valid word");
        assert_eq!(parsed.word, "SpaceBunny");
        assert_eq!(parsed.render, StatsRender::Rich);
    }

    #[test]
    fn rejects_missing_multiword_and_non_word_topword_arguments() {
        assert!(parse_top_word_args("").is_none());
        assert!(parse_top_word_args("два слова").is_none());
        assert!(parse_top_word_args("слово!").is_none());
        assert!(parse_top_word_args(&"а".repeat(65)).is_none());
    }

    #[cfg(feature = "ask")]
    #[test]
    fn ask_fallback_uses_a_document_when_html_escaping_expands_the_text_past_limit() {
        assert!(ask_fallback_html(&"<&>".repeat(500)).is_none());
        assert_eq!(
            ask_fallback_html("short answer").as_deref(),
            Some("short answer")
        );
    }

    #[test]
    fn reads_raw_command_args_from_full_message_text() {
        assert_eq!(raw_command_args("/stats_day -r"), Some("-r"));
        assert_eq!(
            raw_command_args("/userstats 445144708 -r"),
            Some("445144708 -r")
        );
        assert_eq!(raw_command_args("/topmsg"), Some(""));
    }

    #[test]
    fn parses_user_stats_target_and_render_flags_in_any_position() {
        let cases = [
            ("@vasya -r", Some("@vasya"), StatsRender::Rich),
            ("--rich @vasya", Some("@vasya"), StatsRender::Rich),
            ("123 --plain", Some("123"), StatsRender::Html),
            ("--rich --plain 123", Some("123"), StatsRender::Html),
            ("-r", None, StatsRender::Rich),
            ("", None, StatsRender::Rich),
        ];

        for (input, expected_target, expected_render) in cases {
            let args = parse_user_stats_args(input);
            assert_eq!(args.target.as_deref(), expected_target, "input: {input}");
            assert_eq!(args.render, expected_render, "input: {input}");
        }
    }

    fn help_command_tokens(
        config: &crate::config::Config,
        chat_id: i64,
        is_private: bool,
    ) -> Vec<String> {
        command_descriptions(config, chat_id, is_private)
            .lines()
            .filter_map(|line| {
                line.split_whitespace()
                    .next()
                    .map(|token| token.split('@').next().unwrap_or(token).to_string())
            })
            .collect()
    }

    fn stats_only_config() -> crate::config::Config {
        let mut config = crate::config::test_config();
        let chat = config
            .community
            .chats
            .get_mut("main")
            .expect("test community must define main chat");
        chat.ask = false;
        chat.voice = false;
        chat.reports = false;
        chat.moderation = false;
        chat.manual_moderation = false;
        config.ask_enabled = false;
        config.voice.enabled = false;
        config.community.first_comment.enabled = false;
        config.community.manual_moderation.enabled = false;
        config.community.moderation.qr_evidence_enabled = false;
        config
    }

    #[test]
    fn help_for_stats_only_chat_lists_only_available_commands() {
        let config = stats_only_config();
        let tokens = help_command_tokens(&config, -1002, false);
        for expected in ["/help", "/me", "/userstats", "/stats_day", "/topmsg"] {
            assert!(tokens.iter().any(|token| token == expected), "{expected}");
        }
        for unexpected in [
            "/ask",
            "/forget",
            "/chat_note",
            "/user_note",
            "/transcribe",
            "/format_test",
            "/report",
            "/notspam",
            "/qr",
            "/mute",
            "/ban",
            "/warn",
            "/db",
            "/emoji_ids",
        ] {
            assert!(
                !tokens.iter().any(|token| token == unexpected),
                "{unexpected} must be hidden from a stats-only chat help"
            );
        }
    }

    #[test]
    fn help_hides_stats_commands_when_chat_stats_disabled() {
        let mut config = stats_only_config();
        config
            .community
            .chats
            .get_mut("main")
            .expect("test community must define main chat")
            .stats = false;
        let tokens = help_command_tokens(&config, -1002, false);
        assert!(tokens.iter().any(|token| token == "/help"));
        for unexpected in ["/me", "/userstats", "/stats_day"] {
            assert!(
                !tokens.iter().any(|token| token == unexpected),
                "{unexpected}"
            );
        }
    }

    #[test]
    fn help_lists_stats_commands_in_private_chat() {
        let config = stats_only_config();
        // Private chats read the enabled discussion scope, regardless of sender.
        assert!(stats_available(&config, 12345, true));
        assert!(!stats_available(&config, -1003, false));
        let tokens = help_command_tokens(&config, 12345, true);
        for expected in ["/me", "/userstats", "/stats_day", "/topmsg"] {
            assert!(tokens.iter().any(|token| token == expected), "{expected}");
        }
        for unexpected in [
            "/ask",
            "/transcribe",
            "/format_test",
            "/ban",
            "/db",
            "/emoji_ids",
        ] {
            assert!(
                !tokens.iter().any(|token| token == unexpected),
                "{unexpected} must stay hidden in a stats-only private help"
            );
        }
    }

    #[test]
    fn help_hides_private_stats_when_discussion_stats_are_disabled() {
        let mut config = stats_only_config();
        config.community.chats.get_mut("main").unwrap().stats = false;
        assert!(!stats_available(&config, 12345, true));
        let tokens = help_command_tokens(&config, 12345, true);
        assert!(tokens.iter().any(|token| token == "/help"));
        for command in ["/me", "/userstats", "/stats_day", "/topmsg"] {
            assert!(!tokens.iter().any(|token| token == command), "{command}");
        }
    }

    #[cfg(feature = "ask")]
    #[test]
    fn help_lists_ask_commands_when_ask_enabled_for_chat() {
        let mut config = stats_only_config();
        config.ask_enabled = true;
        config
            .community
            .chats
            .get_mut("main")
            .expect("test community must define main chat")
            .ask = true;
        let tokens = help_command_tokens(&config, -1002, false);
        assert!(tokens.iter().any(|token| token == "/ask"));
        assert!(tokens.iter().any(|token| token == "/chat_note"));
    }

    #[cfg(feature = "voice")]
    #[test]
    fn help_lists_transcribe_when_voice_enabled_for_chat() {
        let mut config = stats_only_config();
        config.voice.enabled = true;
        config
            .community
            .chats
            .get_mut("main")
            .expect("test community must define main chat")
            .voice = true;
        let tokens = help_command_tokens(&config, -1002, false);
        assert!(tokens.iter().any(|token| token == "/transcribe"));
    }

    #[test]
    fn parses_status_period() {
        assert!(matches!(
            status_period_from_args("week -r"),
            Some(StatsPeriod::Week)
        ));
        assert!(matches!(
            status_period_from_args("месяц"),
            Some(StatsPeriod::Month)
        ));
    }

    #[cfg(feature = "ask")]
    #[test]
    fn ask_progress_uses_thinking_only_for_native_drafts() {
        let native =
            serde_json::to_value(ask_progress_preview(AskProgress::Preparing, true, "/ask"))
                .expect("native progress should serialize");
        let native_blocks = native["blocks"].as_array().expect("native blocks");
        assert!(
            native_blocks
                .iter()
                .any(|block| { block["type"].as_str() == Some("thinking") })
        );

        let edit =
            serde_json::to_value(ask_progress_preview(AskProgress::Preparing, false, "/ask"))
                .expect("edit progress should serialize");
        assert!(edit["markdown"].is_string());
        assert!(edit["blocks"].is_null());
    }

    #[cfg(feature = "ask")]
    #[test]
    fn ask_progress_title_uses_agent_identity_without_brand_fallback() {
        let mut config = crate::config::test_config();
        assert_eq!(ask_progress_title(&config), "/ask");
        config.agent_profile = Some(crate::features::ask::profile::AgentProfile {
            key: "test".to_string(),
            identity: "Custom".to_string(),
            display_name: "Custom".to_string(),
            community_context: "Test".to_string(),
            system_prompt: "prompt".to_string(),
            response_style: String::new(),
            capability_document: None,
            model_route: "ask".to_string(),
            tool_allowlist: Vec::new(),
            budgets: crate::llm::profiles::AgentBudgets {
                max_steps: 1,
                max_tool_calls: 1,
                action_timeout_sec: 1,
                total_timeout_sec: 1,
                max_output_tokens: 1,
            },
            memory: crate::llm::profiles::AgentMemoryConfig {
                enabled: false,
                ..crate::llm::profiles::AgentMemoryConfig::default()
            },
        });
        assert_eq!(ask_progress_title(&config), "Custom /ask");
    }

    #[cfg(feature = "ask")]
    #[test]
    fn fallback_policy_allows_only_confirmed_non_delivery() {
        assert!(may_send_fallback(DeliveryCertainty::NotAttempted));
        assert!(may_send_fallback(DeliveryCertainty::Rejected));
        assert!(!may_send_fallback(DeliveryCertainty::Unknown));
    }

    #[cfg(feature = "ask")]
    #[test]
    fn finish_error_certainty_is_preserved_for_fallback_policy() {
        let before =
            DraftFinishError::<teloxide::drafter::DrafterRequestError>::WorkerStoppedBeforeCommand;
        assert_eq!(
            finish_error_certainty(&before),
            DeliveryCertainty::NotAttempted
        );

        let after =
            DraftFinishError::<teloxide::drafter::DrafterRequestError>::WorkerStoppedAfterCommand {
                delivery: DeliveryCertainty::Unknown,
            };
        assert_eq!(finish_error_certainty(&after), DeliveryCertainty::Unknown);

        let rejected = DraftFinishError::Backend {
            source: teloxide::drafter::DrafterRequestError::Inner(
                teloxide::RequestError::MigrateToChatId(ChatId(42)),
            ),
            class: teloxide::drafter::DrafterErrorClass::Permanent,
            delivery: DeliveryCertainty::Rejected,
        };
        assert_eq!(
            finish_error_certainty(&rejected),
            DeliveryCertainty::Rejected
        );
    }

    #[cfg(feature = "ask")]
    #[tokio::test]
    async fn unknown_backend_delivery_suppresses_fallback_in_real_finish_path() {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
        };

        use teloxide::drafter::{
            DrafterAcquireError, DrafterBackend, DrafterCapabilities, DrafterErrorClass,
            DrafterErrorDisposition, DrafterMode, DrafterOperation, DrafterPermit, DrafterPriority,
            DrafterRateLimitKey, DrafterRateLimitScope, DrafterRateLimiter, DrafterRequestClass,
            PreviewAck,
        };

        #[derive(Debug)]
        struct UnknownDeliveryError;

        impl std::fmt::Display for UnknownDeliveryError {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("connection lost after send")
            }
        }

        impl std::error::Error for UnknownDeliveryError {}

        #[derive(Clone, Copy)]
        struct TestLimiter;

        impl DrafterRateLimiter for TestLimiter {
            async fn acquire(
                &self,
                _key: DrafterRateLimitKey,
                _priority: DrafterPriority,
                _request_class: DrafterRequestClass,
            ) -> Result<DrafterPermit, DrafterAcquireError> {
                Ok(DrafterPermit::new())
            }

            fn penalize(&self, _scope: DrafterRateLimitScope, _retry_after: std::time::Duration) {}
        }

        struct UnknownDeliveryBackend {
            side_effect_started: Arc<AtomicBool>,
        }

        impl DrafterBackend for UnknownDeliveryBackend {
            type Preview = String;
            type Final = String;
            type SegmentOutput = String;
            type Output = String;
            type Error = UnknownDeliveryError;

            fn capabilities(&self) -> DrafterCapabilities {
                DrafterCapabilities {
                    mode: DrafterMode::EditInPlace,
                    expires_without_refresh: false,
                    supports_draft_thinking: false,
                    supports_rich_preview: false,
                }
            }

            async fn update(&mut self, _preview: String) -> Result<PreviewAck, Self::Error> {
                Ok(PreviewAck)
            }

            async fn commit_segment(
                &mut self,
                final_payload: &String,
            ) -> Result<String, Self::Error> {
                Ok(final_payload.clone())
            }

            async fn finish(&mut self, _final_payload: &String) -> Result<String, Self::Error> {
                self.side_effect_started.store(true, Ordering::Relaxed);
                Err(UnknownDeliveryError)
            }

            async fn abort(&mut self) -> Result<(), Self::Error> {
                Ok(())
            }

            fn classify_error(
                &self,
                _operation: DrafterOperation,
                _error: &Self::Error,
            ) -> DrafterErrorDisposition {
                DrafterErrorDisposition {
                    class: DrafterErrorClass::Ambiguous,
                    delivery: DeliveryCertainty::Unknown,
                }
            }
        }

        let side_effect_started = Arc::new(AtomicBool::new(false));
        let (drafter, _sink) = Drafter::snapshots(
            UnknownDeliveryBackend {
                side_effect_started: Arc::clone(&side_effect_started),
            },
            TestLimiter,
            DraftConfig::default(),
        )
        .expect("fake drafter should start");
        let finish_error = drafter
            .finish("final".to_owned())
            .await
            .expect_err("fake backend must lose delivery confirmation");

        let metrics = Arc::new(crate::features::ask::metrics::AskDeliveryMetrics::default());
        let fallback_calls = Arc::new(AtomicU64::new(0));
        let audit = Arc::new(Mutex::new(None));
        let fallback_calls_ref = Arc::clone(&fallback_calls);
        let metrics_ref = Arc::clone(&metrics);
        let audit_ref = Arc::clone(&audit);

        apply_finish_error_policy(
            finish_error_certainty(&finish_error),
            AskRunStatus::Completed,
            move || {
                fallback_calls_ref.fetch_add(1, Ordering::Relaxed);
                async { Ok(()) }
            },
            move || metrics_ref.record_unknown_delivery_failure(),
            move |status, outcome, certainty| async move {
                *audit_ref.lock().unwrap() = Some((status, outcome, certainty));
            },
        )
        .await
        .expect("unknown delivery is handled without a second response");

        assert!(side_effect_started.load(Ordering::Relaxed));
        assert_eq!(fallback_calls.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.snapshot().unknown_delivery_failures, 1);
        let (status, outcome, certainty) = audit
            .lock()
            .unwrap()
            .take()
            .expect("unknown delivery audit");
        assert_eq!(status.as_str(), "failed");
        assert_eq!(outcome, "rich_delivery_unknown");
        assert_eq!(certainty, Some(DeliveryCertainty::Unknown));
    }
}
