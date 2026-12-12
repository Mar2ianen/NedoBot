use teloxide::{
    prelude::*,
    types::{ChatMemberUpdated, MessageReactionCountUpdated, MessageReactionUpdated},
};

use crate::{
    db::telegram::{
        save_chat_member_event, save_edited_telegram_message, save_message_reaction,
        save_message_reaction_count,
    },
    features::{
        ingest::{IngressOutcome, ingest_message, is_managed_chat, managed_chat_allows},
        member_greetings::handle_chat_member_update,
        service_message_cleanup::maybe_delete_join_leave_message,
        user_profiles::enrichment::{ProfileRefreshEnqueueResult, ProfileRefreshQueue},
    },
    state::AppState,
    telegram::command_handler::handle_reply_user_stats_command,
};

#[cfg(feature = "auto-comment")]
use crate::features::first_comment::pipeline::maybe_comment_post;
#[cfg(feature = "voice")]
use crate::features::voice::pipeline::maybe_transcribe_voice;
#[cfg(feature = "ask")]
use teloxide::types::BotFullInfo;

pub async fn handle_message_reaction(
    reaction: MessageReactionUpdated,
    state: AppState,
) -> ResponseResult<()> {
    if !managed_chat_allows(&state.config, reaction.chat.id.0, |chat| chat.ingest) {
        return Ok(());
    }
    if let Err(err) = save_message_reaction(&state.pool, &reaction).await {
        tracing::error!(%err, "failed to save message reaction");
    }

    Ok(())
}

pub async fn handle_message_reaction_count(
    reaction_count: MessageReactionCountUpdated,
    state: AppState,
) -> ResponseResult<()> {
    if !managed_chat_allows(&state.config, reaction_count.chat.id.0, |chat| chat.ingest) {
        return Ok(());
    }
    if let Err(err) = save_message_reaction_count(&state.pool, &reaction_count).await {
        tracing::error!(%err, "failed to save message reaction count");
    }

    Ok(())
}

pub async fn handle_chat_member(
    bot: teloxide::adaptors::DefaultParseMode<Bot>,
    member: ChatMemberUpdated,
    state: AppState,
) -> ResponseResult<()> {
    if !is_managed_chat(&state.config, member.chat.id.0) {
        return Ok(());
    }
    if managed_chat_allows(&state.config, member.chat.id.0, |chat| chat.ingest)
        && let Err(err) = save_chat_member_event(&state.pool, &member).await
    {
        tracing::error!(%err, "failed to save chat member event");
    }
    if let Err(err) = handle_chat_member_update(&bot, &member, &state.config).await {
        tracing::warn!(%err, chat_id = member.chat.id.0, "failed to send configured welcome or farewell message");
    }

    Ok(())
}

pub async fn handle_message(
    bot: teloxide::adaptors::DefaultParseMode<Bot>,
    msg: Message,
    state: AppState,
    profile_refresh_queue: ProfileRefreshQueue,
    #[cfg(feature = "ask")] me: BotFullInfo,
) -> ResponseResult<()> {
    let private_gateway_allowed = {
        use crate::features::permissions::{
            Action, AskFacts, AuthenticatedSubject, PolicyFacts, Resource, Scope, decide,
        };
        let subject = msg
            .from
            .as_ref()
            .map(|user| AuthenticatedSubject::TelegramUser {
                user_id: user.id.0 as i64,
                is_bot: user.is_bot,
            })
            .unwrap_or(AuthenticatedSubject::Missing);
        let facts = PolicyFacts {
            owner_id: state.config.owner_telegram_id,
            reviewer_ids: &[],
            live_admin: crate::features::permissions::LiveAdminStatus::NotFetched,
            actor_privileged: false,
            actor_can_restrict: false,
            bot_can_restrict: false,
            mcp_scope_matches: false,
            mcp_public_enabled: false,
            ask: AskFacts {
                enabled: state.config.ask_enabled,
                chat_allowed: false,
                is_private: msg.chat.is_private(),
                private_gateway_enabled: state
                    .config
                    .community
                    .ask
                    .gateway
                    .private_messages_enabled,
                default_chat_resolves: false,
                private_user_ids: &state.config.ask_private_user_ids,
                allow_chat_admins: false,
            },
        };
        decide(
            subject,
            Action::PrivateGatewayAccess,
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
    if !is_managed_chat(&state.config, msg.chat.id.0) && !private_gateway_allowed {
        tracing::debug!(chat_id = msg.chat.id.0, "ignored message from unknown chat");
        return Ok(());
    }
    let mut message_ingested = false;
    if !msg.chat.is_private() {
        maybe_delete_join_leave_message(&bot, &msg, &state.config).await;
        match ingest_message(&state.pool, &msg, &state.config).await {
            Ok(IngressOutcome::Persisted(_)) => message_ingested = true,
            // Ask activation is independently gated by ask_enabled and
            // chats.<key>.ask, so ingest=false must not suppress an explicit
            // mention or direct reply trigger.
            Ok(IngressOutcome::Ignored { .. }) => {}
            Err(err) => {
                tracing::error!(%err, chat_id = msg.chat.id.0, "failed to ingest message");
                return Ok(());
            }
        }
        if message_ingested {
            enqueue_message_author_profile_refresh(&msg, &state, &profile_refresh_queue);
        }
    }

    #[cfg(feature = "ask")]
    if !msg.chat.is_private() || private_gateway_allowed {
        let gateway = &state.config.community.ask.gateway;
        let chat_gateway_allowed = {
            use crate::features::permissions::{
                Action, AskFacts, AuthenticatedSubject, PolicyFacts, Resource, Scope, decide,
            };
            let subject = msg
                .from
                .as_ref()
                .map(|user| AuthenticatedSubject::TelegramUser {
                    user_id: user.id.0 as i64,
                    is_bot: user.is_bot,
                })
                .unwrap_or(AuthenticatedSubject::Missing);
            let facts = PolicyFacts {
                owner_id: state.config.owner_telegram_id,
                reviewer_ids: &[],
                live_admin: crate::features::permissions::LiveAdminStatus::NotFetched,
                actor_privileged: false,
                actor_can_restrict: false,
                bot_can_restrict: false,
                mcp_scope_matches: false,
                mcp_public_enabled: false,
                ask: AskFacts {
                    enabled: state.config.ask_enabled,
                    chat_allowed: managed_chat_allows(&state.config, msg.chat.id.0, |chat| {
                        chat.ask
                    }),
                    is_private: msg.chat.is_private(),
                    private_gateway_enabled: gateway.private_messages_enabled,
                    default_chat_resolves: false,
                    private_user_ids: &state.config.ask_private_user_ids,
                    allow_chat_admins: false,
                },
            };
            decide(
                subject,
                Action::AskChatGateway,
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
        if (chat_gateway_allowed || private_gateway_allowed)
            && let Some(question) = crate::features::ask::gateway::invocation_question_with_aliases(
                &msg,
                state
                    .telegram_bot_identity
                    .as_ref()
                    .filter(|identity| identity.user_id == me.id.0 as i64),
                me.active_usernames.as_deref().unwrap_or_default(),
                gateway.mention_enabled,
                gateway.reply_to_bot_enabled,
                private_gateway_allowed && gateway.private_messages_enabled,
            )
        {
            if !msg.chat.is_private()
                && state.config.mcp_read_scope_for_chat(msg.chat.id.0).is_err()
            {
                return Ok(());
            }
            crate::telegram::command_handler::handle_gateway_ask(&bot, &msg, &state, &question)
                .await?;
            return Ok(());
        }
    }

    if !message_ingested {
        return Ok(());
    }

    if handle_reply_user_stats_command(bot.clone(), msg.clone(), state.clone()).await? {
        return Ok(());
    }

    #[cfg(feature = "voice")]
    match maybe_transcribe_voice(&msg, &state).await {
        Ok(outcome) => {
            if outcome.consumes_update() {
                return Ok(());
            }
        }
        Err(err) => tracing::error!(%err, "failed to process voice transcription"),
    }

    #[cfg(feature = "auto-comment")]
    if let Err(err) = maybe_comment_post(&msg, &state).await {
        tracing::error!(%err, "failed to process message");
    }

    Ok(())
}

fn enqueue_message_author_profile_refresh(
    msg: &Message,
    state: &AppState,
    profile_refresh_queue: &ProfileRefreshQueue,
) {
    if !managed_chat_allows(&state.config, msg.chat.id.0, |chat| chat.ingest)
        || msg.is_automatic_forward()
    {
        return;
    }

    let Some(user) = msg.from.as_ref() else {
        return;
    };
    if user.is_bot {
        return;
    }

    let user_id = user.id.0 as i64;
    match profile_refresh_queue.try_enqueue(msg.chat.id.0, user_id) {
        ProfileRefreshEnqueueResult::Queued => {}
        ProfileRefreshEnqueueResult::Coalesced => {
            tracing::debug!(user_id, "coalesced duplicate profile refresh event");
        }
        ProfileRefreshEnqueueResult::Full => {
            tracing::warn!(
                user_id,
                chat_id = msg.chat.id.0,
                queue_full = profile_refresh_queue.full_events(),
                "bounded profile refresh queue is full"
            );
        }
        ProfileRefreshEnqueueResult::Closed => {
            tracing::warn!(user_id, "skipped profile refresh because queue is closed");
        }
    }
}

pub async fn handle_edited_message(msg: Message, state: AppState) -> ResponseResult<()> {
    if !managed_chat_allows(&state.config, msg.chat.id.0, |chat| chat.ingest) {
        return Ok(());
    }
    match save_edited_telegram_message(&state.pool, &msg, &state.config).await {
        Ok(_) => {
            #[cfg(feature = "flood")]
            if state.config.flood_shadow_enabled
                && let Err(error) = crate::features::flood_shadow::observe_chat(
                    &state.pool,
                    msg.chat.id.0,
                    msg.thread_id.as_ref().map(|thread| thread.0.0),
                )
                .await
            {
                tracing::warn!(
                    chat_id = msg.chat.id.0,
                    message_id = msg.id.0,
                    %error,
                    "flood shadow observation after edit failed"
                );
            }
            #[cfg(feature = "moderation")]
            if state
                .config
                .chat_allows(msg.chat.id.0, |chat| chat.moderation)
                && let Some(user) = msg.from.as_ref().filter(|user| !user.is_bot)
            {
                let url_feed = state.url_feed_snapshot.read().await.clone();
                if let Err(error) =
                    crate::features::new_user_analysis::refresh_url_shadow_observation_from_links(
                        &state.pool,
                        &state.config,
                        msg.chat.id.0,
                        user.id.0 as i64,
                        url_feed.as_deref(),
                    )
                    .await
                {
                    tracing::warn!(%error, chat_id = msg.chat.id.0, user_id = user.id.0, "failed to refresh URL shadow after message edit");
                }
            }
        }
        Err(err) => tracing::error!(%err, "failed to save edited message"),
    }

    Ok(())
}

pub async fn handle_bot_membership_change(
    member: ChatMemberUpdated,
    state: AppState,
) -> ResponseResult<()> {
    let chat_id = member.chat.id.0;
    if !is_managed_chat(&state.config, chat_id) {
        return Ok(());
    }
    let old = &member.old_chat_member.kind;
    let new = &member.new_chat_member.kind;
    tracing::info!(
        chat_id,
        previous_status = ?old.status(),
        status = ?new.status(),
        is_present = new.is_present(),
        is_admin = new.is_privileged(),
        can_delete_messages = new.can_delete_messages(),
        can_restrict_members = new.can_restrict_members(),
        "Telegram bot membership changed"
    );
    if bot_membership_lost_capabilities(&member) {
        tracing::warn!(
            chat_id,
            "Telegram bot lost capabilities; ingestion or moderation may be unavailable"
        );
    }
    Ok(())
}

fn bot_membership_lost_capabilities(member: &ChatMemberUpdated) -> bool {
    let old = &member.old_chat_member.kind;
    let new = &member.new_chat_member.kind;
    (old.is_present() && !new.is_present())
        || (old.is_privileged() && !new.is_privileged())
        || (old.can_delete_messages() && !new.can_delete_messages())
        || (old.can_restrict_members() && !new.can_restrict_members())
}

#[cfg(test)]
mod tests {
    use super::*;
    use teloxide::types::UpdateKind;

    fn bot_membership_update(old: serde_json::Value, new: serde_json::Value) -> ChatMemberUpdated {
        let update: Update = serde_json::from_value(serde_json::json!({
            "update_id": 9001,
            "my_chat_member": {
                "chat": {"id": -1001000000001_i64, "type": "supergroup"},
                "from": {"id": 900000001, "is_bot": false, "first_name": "Fixture"},
                "date": 1700000000,
                "old_chat_member": old,
                "new_chat_member": new
            }
        }))
        .unwrap();
        let UpdateKind::MyChatMember(member) = update.kind else {
            panic!("expected MyChatMember update fixture")
        };
        member
    }

    fn member_status(status: &str) -> serde_json::Value {
        serde_json::json!({
            "status": status,
            "user": {"id": 900000002, "is_bot": true, "first_name": "Bot"}
        })
    }

    fn administrator(can_delete_messages: bool, can_restrict_members: bool) -> serde_json::Value {
        serde_json::json!({
            "status": "administrator",
            "user": {"id": 900000002, "is_bot": true, "first_name": "Bot"},
            "can_be_edited": false,
            "is_anonymous": false,
            "can_manage_chat": true,
            "can_delete_messages": can_delete_messages,
            "can_manage_video_chats": false,
            "can_restrict_members": can_restrict_members,
            "can_promote_members": false,
            "can_change_info": false,
            "can_invite_users": false,
            "can_post_stories": false,
            "can_edit_stories": false,
            "can_delete_stories": false,
            "can_post_messages": false,
            "can_edit_messages": false,
            "can_pin_messages": false,
            "can_manage_topics": false
        })
    }

    #[test]
    fn my_chat_member_warning_tracks_each_lost_bot_capability() {
        let transitions = [
            (member_status("member"), member_status("left"), true),
            (administrator(true, true), member_status("member"), true),
            (administrator(true, true), administrator(false, true), true),
            (administrator(true, true), administrator(true, false), true),
            (member_status("member"), administrator(true, true), false),
            (administrator(true, true), administrator(true, true), false),
        ];

        for (old, new, expected) in transitions {
            let update = bot_membership_update(old, new);
            assert_eq!(bot_membership_lost_capabilities(&update), expected);
        }
    }
}
